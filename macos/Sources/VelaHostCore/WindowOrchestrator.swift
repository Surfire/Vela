import AppKit
import CoreGraphics
import Foundation

/// Thread-safe per-window monotonic generation tracker cancelling overlapping async
/// `pullWindow` / `restoreWindow` / `refitPulledWindows` operations cleanly.
public final class WindowOperationGenerationTracker: @unchecked Sendable {
    private let lock = NSLock()
    private var generations: [UInt32: UInt64] = [:]

    public init() {}

    /// Advances and returns the next monotonic generation token for `windowId`.
    @discardableResult
    public func nextGeneration(for windowId: UInt32) -> UInt64 {
        lock.withLock {
            let next = (generations[windowId] ?? 0) &+ 1
            generations[windowId] = next
            return next
        }
    }

    /// Returns `true` only if `generation` is still the active generation token for `windowId`.
    public func isCurrent(_ generation: UInt64, for windowId: UInt32) -> Bool {
        lock.withLock {
            generations[windowId] == generation
        }
    }

    /// Cancels any active operation for `windowId` by advancing its token.
    public func invalidate(windowId: UInt32) {
        _ = nextGeneration(for: windowId)
    }

    /// Clears all tracked window generation tokens (e.g. on full disconnect).
    public func reset() {
        lock.withLock {
            generations.removeAll(keepingCapacity: true)
        }
    }
}

/// Cohesive owner for multi-display window enumeration, icon deduplication, pull/return
/// coordination, and PID-correlated auto-follow onto Vela's active virtual display.
/// Strictly obeys macOS Single-Seat OS Reality (`>= 1.5s` physical HID idle gate).
public final class WindowOrchestrator: @unchecked Sendable {
    public static let autoFollowRemoteInputWindowSec: TimeInterval = 4.0
    public static let autoFollowMinHidIdleSec: TimeInterval = 1.5
    public static let autoFollowMinWindowWidth: CGFloat = 200
    public static let autoFollowMinWindowHeight: CGFloat = 120

    private static let autoFollowExcludedBundleIds: Set<String> = [
        "app.vela.host",
        "com.apple.WindowManager",
        "com.apple.dock",
        "com.apple.controlcenter",
        "com.apple.notificationcenterui",
        "com.apple.Spotlight",
        "com.apple.systemuiserver",
        "com.apple.loginwindow",
        "com.apple.ScreenSaver.Engine",
    ]

    private let lock = NSLock()
    private var knownWindowIds: Set<UInt32> = []
    private var knownWindowIdsSeeded: Bool = false
    private var recentAutoFollowPids: Set<pid_t> = []
    private var sentIconBundleIds: Set<String> = []
    private var lastRemoteInputUptime: TimeInterval = 0

    public init() {}

    // MARK: - Pure Static Auto-Follow & Display Predicates

    /// Pure check verifying that Vela's dedicated virtual display is active (distinct from the
    /// primary Mac display and non-empty).
    public static func isVirtualDisplayActive(
        displayID: CGDirectDisplayID?,
        mainDisplayID: CGDirectDisplayID = CGMainDisplayID(),
        bounds: CGRect
    ) -> Bool {
        guard let id = displayID, id != kCGNullDirectDisplay, id != mainDisplayID else {
            return false
        }
        return bounds.width > 1 && bounds.height > 1
    }

    /// Returns true if a window belongs to Vela Host itself or non-user macOS system chrome
    /// that must never be auto-pulled onto the virtual display.
    public static func isExcludedAutoFollowWindow(
        pid: pid_t,
        hostPid: pid_t,
        bundleId: String,
        appName: String
    ) -> Bool {
        if hostPid > 0 && pid == hostPid {
            return true
        }
        let bidLower = bundleId.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if autoFollowExcludedBundleIds.contains(where: { $0.lowercased() == bidLower }) {
            return true
        }
        if bidLower.hasPrefix("app.vela.") || bidLower.hasPrefix("com.apple.wallpaper") {
            return true
        }
        let nameLower = appName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if nameLower == "vela-host" || nameLower == "velahost" || nameLower == "vela host" {
            return true
        }
        return false
    }

    /// Pure-Swift auto-follow filter obeying macOS single-seat HID safety:
    /// selects newly opened normal windows (`>= 200x120`) on non-virtual displays ONLY when
    /// Vela's virtual display is active, remote Android input occurred within 4.0s, local
    /// physical Mac HID has been idle for >= 1.5s, and (when `allowedPids` is provided) the
    /// window belongs to the active or just-launched PID.
    public static func selectAutoFollowWindowIds(
        candidates: [AutoFollowWindowCandidate],
        knownWindowIds: Set<UInt32>,
        isVirtualDisplayActive: Bool,
        remoteInputAgeSec: TimeInterval,
        localPhysicalHidIdleSec: TimeInterval,
        hostPid: pid_t = ProcessInfo.processInfo.processIdentifier,
        allowedPids: Set<pid_t>? = nil
    ) -> [UInt32] {
        guard isVirtualDisplayActive else { return [] }
        guard remoteInputAgeSec.isFinite,
              remoteInputAgeSec >= 0,
              remoteInputAgeSec <= autoFollowRemoteInputWindowSec else {
            return []
        }
        guard localPhysicalHidIdleSec.isFinite,
              localPhysicalHidIdleSec >= autoFollowMinHidIdleSec else {
            return []
        }

        var selected: [UInt32] = []
        var seen = Set<UInt32>()
        for w in candidates {
            guard w.windowId != 0, seen.insert(w.windowId).inserted else { continue }
            guard !knownWindowIds.contains(w.windowId) else { continue }
            guard !w.isOnVirtualDisplay else { continue }
            if let allowedPids, !allowedPids.contains(w.pid) {
                continue
            }
            guard !isExcludedAutoFollowWindow(
                pid: w.pid,
                hostPid: hostPid,
                bundleId: w.bundleId,
                appName: w.appName
            ) else {
                continue
            }
            guard w.bounds.width >= autoFollowMinWindowWidth
                    && w.bounds.height >= autoFollowMinWindowHeight else {
                continue
            }
            selected.append(w.windowId)
        }
        return selected
    }

    /// Captures a live snapshot of on-screen layer-0 windows across all displays.
    public static func captureOnScreenWindowCandidates(virtualBounds: CGRect) -> [AutoFollowWindowCandidate] {
        guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
            return []
        }
        var pidBundleCache: [pid_t: String] = [:]
        for app in NSWorkspace.shared.runningApplications where app.processIdentifier > 0 {
            if let bid = app.bundleIdentifier {
                pidBundleCache[app.processIdentifier] = bid
            }
        }
        var result: [AutoFollowWindowCandidate] = []
        result.reserveCapacity(list.count)
        for info in list {
            let layer = (info[kCGWindowLayer as String] as? Int) ?? -1
            guard layer == 0 else { continue }
            guard let wid = info[kCGWindowNumber as String] as? UInt32,
                  let pid = info[kCGWindowOwnerPID as String] as? pid_t,
                  let boundsDict = info[kCGWindowBounds as String] as? [String: CGFloat] else { continue }
            let rect = CGRect(
                x: boundsDict["X"] ?? 0,
                y: boundsDict["Y"] ?? 0,
                width: boundsDict["Width"] ?? 0,
                height: boundsDict["Height"] ?? 0
            )
            let ownerName = (info[kCGWindowOwnerName as String] as? String) ?? ""
            let bundleId = pidBundleCache[pid] ?? ""
            let onVirtual = InputAndAXEngine.isWindowFrameOnDisplay(rect, displayBounds: virtualBounds)
            result.append(AutoFollowWindowCandidate(
                windowId: wid,
                pid: pid,
                appName: ownerName,
                bundleId: bundleId,
                bounds: rect,
                isOnVirtualDisplay: onVirtual
            ))
        }
        return result
    }

    /// Captures all normal on-screen layer-0 user windows currently located on physical displays
    /// (excluding `virtualBounds` when provided, VelaHost itself, and macOS system chrome).
    public static func capturePhysicalWindowFrames(
        excludingVirtualBounds virtualBounds: CGRect? = nil,
        hostPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> [UInt32: (pid: pid_t, frame: CGRect)] {
        let exclude = virtualBounds ?? .zero
        let candidates = captureOnScreenWindowCandidates(virtualBounds: exclude)
        var frames: [UInt32: (pid: pid_t, frame: CGRect)] = [:]
        frames.reserveCapacity(candidates.count)
        for candidate in candidates {
            guard candidate.windowId != 0,
                  !candidate.isOnVirtualDisplay,
                  candidate.bounds.width >= 120,
                  candidate.bounds.height >= 80,
                  !isExcludedAutoFollowWindow(
                      pid: candidate.pid,
                      hostPid: hostPid,
                      bundleId: candidate.bundleId,
                      appName: candidate.appName
                  ) else {
                continue
            }
            frames[candidate.windowId] = (candidate.pid, candidate.bounds)
        }
        return frames
    }

    /// Pure detector identifying pre-existing physical-display windows that macOS WindowServer
    /// silently auto-migrated ("snatched") onto a newly created virtual display due to remembered
    /// display UUID persistence (`vendorID/productID/serialNum`), without the user having
    /// explicitly pulled them via Vela.
    public static func selectMacOSSnatchedWindowsToRestore(
        preConnectPhysicalFrames: [UInt32: (pid: pid_t, frame: CGRect)],
        currentCandidates: [AutoFollowWindowCandidate],
        explicitlyPulledWindowIds: Set<UInt32>,
        hostPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> [(windowId: UInt32, pid: pid_t, originalFrame: CGRect)] {
        guard !preConnectPhysicalFrames.isEmpty else { return [] }
        var toRestore: [(windowId: UInt32, pid: pid_t, originalFrame: CGRect)] = []
        var seen = Set<UInt32>()
        for candidate in currentCandidates {
            guard candidate.windowId != 0,
                  candidate.isOnVirtualDisplay,
                  seen.insert(candidate.windowId).inserted,
                  !explicitlyPulledWindowIds.contains(candidate.windowId),
                  !isExcludedAutoFollowWindow(
                      pid: candidate.pid,
                      hostPid: hostPid,
                      bundleId: candidate.bundleId,
                      appName: candidate.appName
                  ),
                  let saved = preConnectPhysicalFrames[candidate.windowId],
                  saved.frame.width >= 120,
                  saved.frame.height >= 80 else {
                continue
            }
            toRestore.append((windowId: candidate.windowId, pid: candidate.pid, originalFrame: saved.frame))
        }
        return toRestore
    }

    // MARK: - Stateful Session Orchestration

    public func resetSessionState(clearIconCache: Bool = false) {
        lock.withLock {
            knownWindowIds.removeAll()
            knownWindowIdsSeeded = false
            recentAutoFollowPids.removeAll()
            lastRemoteInputUptime = 0
            if clearIconCache {
                sentIconBundleIds.removeAll()
            }
        }
    }

    public func recordActivatedOrLaunchedPid(_ pid: pid_t) {
        guard pid > 0 else { return }
        lock.withLock {
            _ = recentAutoFollowPids.insert(pid)
        }
    }

    public func recordRemoteInput(at uptime: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        lock.withLock {
            lastRemoteInputUptime = uptime
        }
    }

    public func isRemoteInputIdle(now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
        lock.withLock {
            lastRemoteInputUptime == 0 || (now - lastRemoteInputUptime) > Self.autoFollowRemoteInputWindowSec
        }
    }

    public func seedKnownWindows(_ windowIds: [UInt32]) {
        lock.withLock {
            knownWindowIds = Set(windowIds)
            knownWindowIdsSeeded = true
        }
    }

    public func mergeKnownWindows(_ windowIds: [UInt32]) {
        lock.withLock {
            knownWindowIds.formUnion(windowIds)
            knownWindowIdsSeeded = true
        }
    }

    /// Reconciles freshly listed windows against known-window tracking and returns unseen
    /// bundle IDs + PID mappings that need app icon extraction.
    public func reconcileWindowList(
        _ windows: [VelaWindowInfo],
        autoFollowPending: Bool
    ) -> (missingBundleIds: [String], pidMap: [String: pid_t]) {
        lock.withLock {
            if !knownWindowIdsSeeded {
                knownWindowIds = Set(windows.map(\.windowId))
                knownWindowIdsSeeded = true
            } else if !autoFollowPending {
                knownWindowIds.formUnion(windows.map(\.windowId))
            } else {
                knownWindowIds.formUnion(windows.filter(\.isOnVirtualDisplay).map(\.windowId))
            }

            var missingBundleIds: [String] = []
            var pidMap: [String: pid_t] = [:]
            for win in windows {
                guard !win.bundleId.isEmpty else { continue }
                if pidMap[win.bundleId] == nil {
                    pidMap[win.bundleId] = win.pid
                }
                if !sentIconBundleIds.contains(win.bundleId) {
                    sentIconBundleIds.insert(win.bundleId)
                    missingBundleIds.append(win.bundleId)
                }
            }
            return (missingBundleIds, pidMap)
        }
    }

    /// Evaluates newly opened window candidates against known-window state, PID allowlist,
    /// remote input recency, and physical HID idle duration; updates known windows and consumes
    /// `recentAutoFollowPids`.
    public func evaluateAutoFollow(
        candidates: [AutoFollowWindowCandidate],
        isVirtualDisplayActive: Bool,
        nowUptime: TimeInterval = ProcessInfo.processInfo.systemUptime,
        localPhysicalHidIdleSec: TimeInterval,
        frontmostPid: pid_t?,
        hostPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> [UInt32] {
        guard isVirtualDisplayActive else { return [] }

        return lock.withLock {
            if !knownWindowIdsSeeded {
                knownWindowIds = Set(candidates.map(\.windowId))
                knownWindowIdsSeeded = true
                recentAutoFollowPids.removeAll()
                return []
            }

            let remoteAge: TimeInterval = lastRemoteInputUptime > 0
                ? max(0, nowUptime - lastRemoteInputUptime)
                : .infinity

            var allowedPids = recentAutoFollowPids
            if let frontmostPid, frontmostPid > 0 {
                allowedPids.insert(frontmostPid)
            }
            recentAutoFollowPids.removeAll()

            let toPull = Self.selectAutoFollowWindowIds(
                candidates: candidates,
                knownWindowIds: knownWindowIds,
                isVirtualDisplayActive: isVirtualDisplayActive,
                remoteInputAgeSec: remoteAge,
                localPhysicalHidIdleSec: localPhysicalHidIdleSec,
                hostPid: hostPid,
                allowedPids: allowedPids
            )

            // Record normal-sized and already-virtual windows as known so windows created during
            // local Mac activity or remote idle periods are never stolen by later remote taps.
            for w in candidates where w.isOnVirtualDisplay
                || (w.bounds.width >= Self.autoFollowMinWindowWidth && w.bounds.height >= Self.autoFollowMinWindowHeight) {
                knownWindowIds.insert(w.windowId)
            }

            return toPull
        }
    }
}
