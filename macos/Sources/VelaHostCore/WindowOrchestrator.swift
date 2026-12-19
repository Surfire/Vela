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

/// Pure, idempotent per-window state ledger tracking physical-display anchors across
/// `pull` / `return` / `returnAll` cycles so repeated or overlapping operations satisfy:
/// - `P(P(W)) == P(W)` (never overwrites saved physical frame)
/// - `R(R(W)) == R(W)` (already-returned physical windows are strict no-ops)
/// - `R(P(W)) == W` and `R(P(R(P(W)))) == W` (in-flight or unconverged returns preserve original anchor)
public struct WindowPlacementLedger: Sendable {
    public struct MovedWindowEntry: Equatable, Sendable {
        public let pid: pid_t
        public let originalFrame: CGRect
        public let originalDisplayId: String
        public var targetDisplayId: String

        public init(
            pid: pid_t,
            originalFrame: CGRect,
            originalDisplayId: String,
            targetDisplayId: String
        ) {
            self.pid = pid
            self.originalFrame = originalFrame
            self.originalDisplayId = originalDisplayId
            self.targetDisplayId = targetDisplayId
        }
    }

    public struct ReturningEntry: Equatable, Sendable {
        public let pid: pid_t
        public let targetFrame: CGRect
        public let originalDisplayId: String
        public var inFlight: Bool
        public var unconvergedObservedFrame: CGRect?

        public init(
            pid: pid_t,
            targetFrame: CGRect,
            originalDisplayId: String = "primary",
            inFlight: Bool,
            unconvergedObservedFrame: CGRect? = nil
        ) {
            self.pid = pid
            self.targetFrame = targetFrame
            self.originalDisplayId = originalDisplayId
            self.inFlight = inFlight
            self.unconvergedObservedFrame = unconvergedObservedFrame
        }
    }

    public enum PullDecision: Equatable, Sendable {
        case proceed(savedOriginalFrame: CGRect, alreadyPulled: Bool)
    }

    public enum ReturnDecision: Equatable, Sendable {
        case noOpAlreadyOnPhysical
        case noOpAlreadyReturning
        case noOpAlreadyAtTarget
        case restore(pid: pid_t, targetFrame: CGRect, tracked: Bool)
    }

    private var pulledWindows: [UInt32: MovedWindowEntry] = [:]
    private var returningStates: [UInt32: ReturningEntry] = [:]
    private var sessionPhysicalAnchors: [UInt32: (pid: pid_t, frame: CGRect)] = [:]

    public init() {}

    public static func framesApproximatelyEqual(
        _ a: CGRect,
        _ b: CGRect,
        originTolerance: CGFloat = 16,
        sizeTolerance: CGFloat = 24
    ) -> Bool {
        abs(a.origin.x - b.origin.x) <= originTolerance
            && abs(a.origin.y - b.origin.y) <= originTolerance
            && abs(a.size.width - b.size.width) <= sizeTolerance
            && abs(a.size.height - b.size.height) <= sizeTolerance
    }

    public var pulledWindowIds: Set<UInt32> {
        Set(pulledWindows.keys)
    }

    /// Returns all window IDs whose live snapshots `beginReturnAll` will inspect so callers can
    /// query CoreGraphics/WindowServer IPC strictly outside `stateLock`.
    public func trackedWindowIdsForReturnAll(includeInFlightReturns: Bool) -> Set<UInt32> {
        var ids = Set(pulledWindows.keys)
        if includeInFlightReturns {
            ids.formUnion(returningStates.keys)
        }
        return ids
    }

    /// Returns tracked pulled window IDs excluding any window owned by `excludedPid` (e.g. VelaHost's own PID).
    public func pulledWindowIds(excludingPid excludedPid: pid_t) -> Set<UInt32> {
        Set(pulledWindows.compactMap { windowId, entry in
            InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: entry.pid, selfPid: excludedPid) ? nil : windowId
        })
    }

    public func isPulled(_ windowId: UInt32) -> Bool {
        pulledWindows[windowId] != nil
    }

    public func movedEntry(for windowId: UInt32) -> MovedWindowEntry? {
        pulledWindows[windowId]
    }

    public func movedEntriesSnapshot() -> [UInt32: MovedWindowEntry] {
        pulledWindows
    }

    public func returningEntry(for windowId: UInt32) -> ReturningEntry? {
        returningStates[windowId]
    }

    public func sessionPhysicalAnchor(for windowId: UInt32) -> (pid: pid_t, frame: CGRect)? {
        sessionPhysicalAnchors[windowId]
    }

    public mutating func recordSessionPhysicalAnchors(
        _ frames: [UInt32: (pid: pid_t, frame: CGRect)],
        overwriteExisting: Bool = false
    ) {
        if overwriteExisting {
            sessionPhysicalAnchors = frames
            return
        }
        for (wid, entry) in frames {
            guard pulledWindows[wid] == nil, returningStates[wid] == nil else { continue }
            if sessionPhysicalAnchors[wid] == nil {
                sessionPhysicalAnchors[wid] = entry
            }
        }
    }

    public mutating func clearSessionPhysicalAnchors() {
        sessionPhysicalAnchors.removeAll()
        returningStates = returningStates.filter { $0.value.inFlight }
    }

    public mutating func beginPull(
        windowId: UInt32,
        pid: pid_t,
        currentFrame: CGRect,
        virtualBounds: CGRect,
        physicalDisplayBounds: [CGRect],
        primaryDisplayBounds: CGRect,
        originalDisplayId: String? = nil,
        targetDisplayId: String = "virtual"
    ) -> PullDecision {
        let inferredOriginDisplay: String = if let originalDisplayId, !originalDisplayId.isEmpty {
            originalDisplayId
        } else if InputAndAXEngine.isWindowFrameOnDisplay(currentFrame, displayBounds: primaryDisplayBounds) {
            "primary"
        } else if let idx = physicalDisplayBounds.firstIndex(where: {
            InputAndAXEngine.isWindowFrameOnDisplay(currentFrame, displayBounds: $0)
        }) {
            "physical:\(idx + 1)"
        } else {
            "primary"
        }
        return beginMove(
            windowId: windowId,
            pid: pid,
            currentFrame: currentFrame,
            currentDisplayId: inferredOriginDisplay,
            targetDisplayId: targetDisplayId,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicalDisplayBounds,
            primaryDisplayBounds: primaryDisplayBounds
        )
    }

    public mutating func beginMove(
        windowId: UInt32,
        pid: pid_t,
        currentFrame: CGRect,
        currentDisplayId: String,
        targetDisplayId: String,
        virtualBounds: CGRect?,
        physicalDisplayBounds: [CGRect],
        primaryDisplayBounds: CGRect
    ) -> PullDecision {
        if var existing = pulledWindows[windowId] {
            let sameTarget = existing.targetDisplayId == targetDisplayId
            existing.targetDisplayId = targetDisplayId
            pulledWindows[windowId] = existing
            return .proceed(savedOriginalFrame: existing.originalFrame, alreadyPulled: sameTarget)
        }

        let vBounds = virtualBounds ?? .zero
        let hasValidVirtual = vBounds.width > 1 && vBounds.height > 1
        let onVirtual = hasValidVirtual && InputAndAXEngine.isWindowFrameOnDisplay(currentFrame, displayBounds: vBounds)

        if let ret = returningStates[windowId] {
            let matchesUnconverged = ret.unconvergedObservedFrame.map {
                Self.framesApproximatelyEqual($0, currentFrame, originTolerance: 24, sizeTolerance: 24)
            } ?? false
            returningStates.removeValue(forKey: windowId)
            if ret.inFlight || onVirtual || matchesUnconverged {
                pulledWindows[windowId] = MovedWindowEntry(
                    pid: pid,
                    originalFrame: ret.targetFrame,
                    originalDisplayId: ret.originalDisplayId,
                    targetDisplayId: targetDisplayId
                )
                sessionPhysicalAnchors[windowId] = (pid, ret.targetFrame)
                return .proceed(savedOriginalFrame: ret.targetFrame, alreadyPulled: false)
            }
            let cleanFrame = InputAndAXEngine.resolveReturnFrame(
                savedFrame: currentFrame,
                currentFrame: currentFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: physicalDisplayBounds,
                primaryDisplayBounds: primaryDisplayBounds
            )
            let originDisplay = currentDisplayId == "virtual" ? "primary" : currentDisplayId
            pulledWindows[windowId] = MovedWindowEntry(
                pid: pid,
                originalFrame: cleanFrame,
                originalDisplayId: originDisplay,
                targetDisplayId: targetDisplayId
            )
            sessionPhysicalAnchors[windowId] = (pid, cleanFrame)
            return .proceed(savedOriginalFrame: cleanFrame, alreadyPulled: false)
        }

        if !onVirtual {
            let cleanFrame = InputAndAXEngine.resolveReturnFrame(
                savedFrame: currentFrame,
                currentFrame: currentFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: physicalDisplayBounds,
                primaryDisplayBounds: primaryDisplayBounds
            )
            let originDisplay = currentDisplayId.isEmpty || currentDisplayId == "virtual" ? "primary" : currentDisplayId
            pulledWindows[windowId] = MovedWindowEntry(
                pid: pid,
                originalFrame: cleanFrame,
                originalDisplayId: originDisplay,
                targetDisplayId: targetDisplayId
            )
            sessionPhysicalAnchors[windowId] = (pid, cleanFrame)
            return .proceed(savedOriginalFrame: cleanFrame, alreadyPulled: false)
        }

        let fallback = InputAndAXEngine.resolveReturnFrame(
            savedFrame: sessionPhysicalAnchors[windowId]?.frame,
            currentFrame: currentFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicalDisplayBounds,
            primaryDisplayBounds: primaryDisplayBounds
        )
        pulledWindows[windowId] = MovedWindowEntry(
            pid: pid,
            originalFrame: fallback,
            originalDisplayId: "primary",
            targetDisplayId: targetDisplayId
        )
        return .proceed(savedOriginalFrame: fallback, alreadyPulled: false)
    }

    public mutating func beginReturn(
        windowId: UInt32,
        liveSnapshot: (pid: pid_t, frame: CGRect)?,
        virtualBounds: CGRect?,
        physicalDisplayBounds: [CGRect],
        primaryDisplayBounds: CGRect
    ) -> ReturnDecision {
        let existingPulled = pulledWindows[windowId]
        let existingReturn = returningStates[windowId]
        let existingAnchor = sessionPhysicalAnchors[windowId]

        let hasValidVirtual = virtualBounds.map { $0.width > 1 && $0.height > 1 } ?? false
        let isOnVirtual: Bool = if hasValidVirtual, let vBounds = virtualBounds, let live = liveSnapshot {
            InputAndAXEngine.isWindowFrameOnDisplay(live.frame, displayBounds: vBounds)
        } else {
            false
        }

        // Strict idempotency: rapid duplicate return while return is already in-flight does not cancel or drift it.
        if existingPulled == nil, let ret = existingReturn, ret.inFlight {
            return .noOpAlreadyReturning
        }

        // Strict idempotency: returning a window already off virtual display and not pulled is a no-op
        // unless retrying an unconverged return whose window still sits at the unconverged frame.
        if existingPulled == nil && !isOnVirtual {
            let retryUnconverged: Bool = if let ret = existingReturn,
                                            !ret.inFlight,
                                            let obs = ret.unconvergedObservedFrame,
                                            let live = liveSnapshot {
                Self.framesApproximatelyEqual(obs, live.frame, originTolerance: 24, sizeTolerance: 24)
            } else {
                false
            }
            if !retryUnconverged {
                return .noOpAlreadyOnPhysical
            }
        }

        let removedPulled = pulledWindows.removeValue(forKey: windowId)
        guard let pid = removedPulled?.pid ?? existingReturn?.pid ?? existingAnchor?.pid ?? liveSnapshot?.pid else {
            return .noOpAlreadyOnPhysical
        }
        let preferredSaved = removedPulled?.originalFrame ?? existingReturn?.targetFrame ?? existingAnchor?.frame
        let originDisplayId = removedPulled?.originalDisplayId ?? existingReturn?.originalDisplayId ?? "primary"
        let curFrame = liveSnapshot?.frame ?? preferredSaved ?? CGRect(x: 0, y: 0, width: 960, height: 700)
        let targetFrame = InputAndAXEngine.resolveReturnFrame(
            savedFrame: preferredSaved,
            currentFrame: curFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicalDisplayBounds,
            primaryDisplayBounds: primaryDisplayBounds
        )

        if !isOnVirtual,
           let live = liveSnapshot,
           Self.framesApproximatelyEqual(live.frame, targetFrame, originTolerance: 16, sizeTolerance: 24) {
            returningStates.removeValue(forKey: windowId)
            sessionPhysicalAnchors[windowId] = (pid, live.frame)
            return .noOpAlreadyAtTarget
        }

        returningStates[windowId] = ReturningEntry(
            pid: pid,
            targetFrame: targetFrame,
            originalDisplayId: originDisplayId,
            inFlight: true,
            unconvergedObservedFrame: nil
        )
        sessionPhysicalAnchors[windowId] = (pid, targetFrame)
        return .restore(pid: pid, targetFrame: targetFrame, tracked: removedPulled != nil)
    }

    public mutating func beginReturnAll(
        virtualBounds: CGRect?,
        physicalDisplayBounds: [CGRect],
        primaryDisplayBounds: CGRect,
        onVirtualCandidates: [AutoFollowWindowCandidate],
        liveSnapshotProvider: (UInt32) -> (pid: pid_t, frame: CGRect)?,
        hostPid: pid_t,
        includeInFlightReturns: Bool
    ) -> [(windowId: UInt32, pid: pid_t, targetFrame: CGRect, tracked: Bool)] {
        let trackedPulled = pulledWindows
        pulledWindows.removeAll()

        let hasValidVirtual = virtualBounds.map { $0.width > 1 && $0.height > 1 } ?? false
        var planned: [UInt32: (pid: pid_t, targetFrame: CGRect, originalDisplayId: String, tracked: Bool)] = [:]
        planned.reserveCapacity(trackedPulled.count + onVirtualCandidates.count)

        for (windowId, saved) in trackedPulled {
            guard !InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: saved.pid, selfPid: hostPid) else {
                returningStates.removeValue(forKey: windowId)
                continue
            }
            let live = liveSnapshotProvider(windowId)
            if let live, InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: live.pid, selfPid: hostPid) {
                returningStates.removeValue(forKey: windowId)
                continue
            }
            let curFrame = live?.frame ?? saved.originalFrame
            let isOnVirtual = hasValidVirtual && InputAndAXEngine.isWindowFrameOnDisplay(curFrame, displayBounds: virtualBounds!)
            let target = InputAndAXEngine.resolveReturnFrame(
                savedFrame: saved.originalFrame,
                currentFrame: curFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: physicalDisplayBounds,
                primaryDisplayBounds: primaryDisplayBounds
            )
            if !isOnVirtual, let live, Self.framesApproximatelyEqual(live.frame, target, originTolerance: 16, sizeTolerance: 24) {
                returningStates.removeValue(forKey: windowId)
                sessionPhysicalAnchors[windowId] = (saved.pid, live.frame)
                continue
            }
            planned[windowId] = (saved.pid, target, saved.originalDisplayId, true)
        }

        if includeInFlightReturns {
            for (windowId, ret) in returningStates where planned[windowId] == nil {
                guard !InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: ret.pid, selfPid: hostPid) else {
                    returningStates.removeValue(forKey: windowId)
                    continue
                }
                guard let live = liveSnapshotProvider(windowId) else { continue }
                guard !InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: live.pid, selfPid: hostPid) else {
                    returningStates.removeValue(forKey: windowId)
                    continue
                }
                let isOnVirtual = hasValidVirtual && InputAndAXEngine.isWindowFrameOnDisplay(live.frame, displayBounds: virtualBounds!)
                let target = InputAndAXEngine.resolveReturnFrame(
                    savedFrame: ret.targetFrame,
                    currentFrame: live.frame,
                    virtualBounds: virtualBounds,
                    physicalDisplayBounds: physicalDisplayBounds,
                    primaryDisplayBounds: primaryDisplayBounds
                )
                if !isOnVirtual && Self.framesApproximatelyEqual(live.frame, target, originTolerance: 16, sizeTolerance: 24) {
                    returningStates.removeValue(forKey: windowId)
                    sessionPhysicalAnchors[windowId] = (ret.pid, live.frame)
                    continue
                }
                if ret.inFlight || isOnVirtual {
                    planned[windowId] = (ret.pid, target, ret.originalDisplayId, false)
                }
            }
        }

        if hasValidVirtual, let vBounds = virtualBounds {
            for candidate in onVirtualCandidates {
                guard candidate.windowId != 0,
                      candidate.isOnVirtualDisplay,
                      planned[candidate.windowId] == nil,
                      candidate.bounds.width >= 120,
                      candidate.bounds.height >= 80,
                      !WindowOrchestrator.isExcludedAutoFollowWindow(
                          pid: candidate.pid,
                          hostPid: hostPid,
                          bundleId: candidate.bundleId,
                          appName: candidate.appName
                      ) else {
                    continue
                }
                if !includeInFlightReturns, let ret = returningStates[candidate.windowId], ret.inFlight {
                    continue
                }
                let savedAnchor = returningStates[candidate.windowId]?.targetFrame
                    ?? sessionPhysicalAnchors[candidate.windowId]?.frame
                let target = InputAndAXEngine.resolveReturnFrame(
                    savedFrame: savedAnchor,
                    currentFrame: candidate.bounds,
                    virtualBounds: vBounds,
                    physicalDisplayBounds: physicalDisplayBounds,
                    primaryDisplayBounds: primaryDisplayBounds
                )
                planned[candidate.windowId] = (candidate.pid, target, "primary", false)
            }
        }

        for (windowId, item) in planned {
            returningStates[windowId] = ReturningEntry(
                pid: item.pid,
                targetFrame: item.targetFrame,
                originalDisplayId: item.originalDisplayId,
                inFlight: true,
                unconvergedObservedFrame: nil
            )
            sessionPhysicalAnchors[windowId] = (item.pid, item.targetFrame)
        }

        return planned.map { (windowId: $0.key, pid: $0.value.pid, targetFrame: $0.value.targetFrame, tracked: $0.value.tracked) }
    }

    public mutating func markExternalReturnStarted(windowId: UInt32, pid: pid_t, targetFrame: CGRect, originalDisplayId: String = "primary") {
        pulledWindows.removeValue(forKey: windowId)
        returningStates[windowId] = ReturningEntry(
            pid: pid,
            targetFrame: targetFrame,
            originalDisplayId: originalDisplayId,
            inFlight: true,
            unconvergedObservedFrame: nil
        )
        sessionPhysicalAnchors[windowId] = (pid, targetFrame)
    }

    public mutating func finishReturn(
        windowId: UInt32,
        converged: Bool,
        observedFrame: CGRect?,
        virtualBounds: CGRect?
    ) {
        // Never overwrite state if a subsequent pull already reclaimed this window.
        guard pulledWindows[windowId] == nil else { return }
        guard var entry = returningStates[windowId] else { return }
        if converged {
            returningStates.removeValue(forKey: windowId)
            let hasValidVirtual = virtualBounds.map { $0.width > 1 && $0.height > 1 } ?? false
            if let obs = observedFrame,
               obs.width >= 120,
               obs.height >= 80,
               !(hasValidVirtual && InputAndAXEngine.isWindowFrameOnDisplay(obs, displayBounds: virtualBounds!)) {
                sessionPhysicalAnchors[windowId] = (entry.pid, obs)
            }
        } else {
            entry.inFlight = false
            entry.unconvergedObservedFrame = observedFrame
            returningStates[windowId] = entry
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
