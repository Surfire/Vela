import CoreGraphics
import Foundation

/// Normalized 2D focus-borrow anchor point.
public struct VelaNormalizedPoint: Sendable, Equatable {
    public var xNorm: Double
    public var yNorm: Double

    public init(xNorm: Double = 0.5, yNorm: Double = 0.5) {
        self.xNorm = xNorm
        self.yNorm = yNorm
    }
}

/// Per-host session state stored inside `VelaViewerSessionPool` for multi-host warm standby.
public struct VelaViewerHostSlotState: Sendable, Equatable, Identifiable {
    public let id: String
    public var savedHost: VelaSavedHost
    public var hostName: String
    public var hostOs: String
    public var isConnecting: Bool
    public var isConnected: Bool
    public var isStandby: Bool
    public var statusText: String

    // Display target & v0.6 capability gating
    public var supportsDisplayTargetAndPause: Bool
    public var displays: [VelaHostDisplayInfo]
    public var activeDisplayId: String
    public var virtualSupported: Bool
    public var didApplyInitialDisplayTarget: Bool

    // Media & control preferences / telemetry
    public var hostAudioSupported: Bool
    public var audioEnabled: Bool
    public var displayMode: VelaViewerDisplayMode
    public var preferredRefreshHz: UInt16
    public var remoteResolutionText: String
    public var remoteVideoSize: CGSize
    public var liveFps: Int
    public var liveRttMs: Int?
    public var remoteBitrateKbps: UInt32
    public var remoteResolvedScale: UInt8
    public var didAutoCorrectDpiForSession: Bool
    public var isLikelyWanRoute: Bool
    public var lastAppliedRefreshHz: UInt16
    public var lastRequestedTarget: VelaViewerDisplayTarget?
    public var focusNoticeText: String?
    public var pendingFocusNoticePoint: VelaNormalizedPoint
    public var remoteScreenLocked: Bool

    public init(savedHost: VelaSavedHost) {
        self.id = savedHost.id
        self.savedHost = savedHost
        self.hostName = savedHost.name
        self.hostOs = savedHost.hostOs
        self.isConnecting = true
        self.isConnected = false
        self.isStandby = false
        self.statusText = "正在建立 mTLS 1.3 QUIC 连接…"
        self.supportsDisplayTargetAndPause = false
        self.displays = []
        self.activeDisplayId = savedHost.resolvedDisplayTarget
        self.virtualSupported = false
        self.didApplyInitialDisplayTarget = false
        self.hostAudioSupported = false
        self.audioEnabled = savedHost.audioEnabled
        self.displayMode = savedHost.displayMode
        self.preferredRefreshHz = savedHost.preferredRefreshHz
        self.remoteResolutionText = ""
        self.remoteVideoSize = .zero
        self.liveFps = 0
        self.liveRttMs = nil
        self.remoteBitrateKbps = 0
        self.remoteResolvedScale = 1
        self.didAutoCorrectDpiForSession = false
        self.isLikelyWanRoute = false
        self.lastAppliedRefreshHz = 0
        self.lastRequestedTarget = nil
        self.focusNoticeText = nil
        self.pendingFocusNoticePoint = VelaNormalizedPoint()
        self.remoteScreenLocked = false
    }
}

/// Control command emitted by `VelaViewerSessionPool` transitions so the caller forwards
/// exact wire messages over each slot's `VelaClientBridge`.
public struct VelaViewerSlotCommand: Sendable, Equatable {
    public enum Kind: Sendable, Equatable {
        case videoStreamPaused(Bool)
        case audioEnabled(Bool)
        case requestKeyframe
        case displayTarget(String)
    }

    public let slotId: String
    public let kind: Kind

    public init(slotId: String, kind: Kind) {
        self.slotId = slotId
        self.kind = kind
    }
}

/// Result of opening or focusing a host slot in `VelaViewerSessionPool`.
public struct VelaViewerOpenSlotResult: Sendable, Equatable {
    public let slotId: String
    public let didSwitchExisting: Bool
    public let atCapacity: Bool
    public let commands: [VelaViewerSlotCommand]

    public init(
        slotId: String,
        didSwitchExisting: Bool,
        atCapacity: Bool,
        commands: [VelaViewerSlotCommand]
    ) {
        self.slotId = slotId
        self.didSwitchExisting = didSwitchExisting
        self.atCapacity = atCapacity
        self.commands = commands
    }
}

/// Result of switching active tab between connected host slots.
public struct VelaViewerSwitchResult: Sendable, Equatable {
    public let switched: Bool
    public let commands: [VelaViewerSlotCommand]

    public init(switched: Bool, commands: [VelaViewerSlotCommand]) {
        self.switched = switched
        self.commands = commands
    }
}

/// Result of removing/disconnecting a host slot.
public struct VelaViewerRemoveSlotResult: Sendable, Equatable {
    public let nextActiveSlotId: String?
    public let commands: [VelaViewerSlotCommand]

    public init(nextActiveSlotId: String?, commands: [VelaViewerSlotCommand]) {
        self.nextActiveSlotId = nextActiveSlotId
        self.commands = commands
    }
}

/// Thread-safe, pure-state multi-host session pool (up to 4 concurrent connected hosts) enforcing:
/// 1. Strict single active slot callback isolation (`isSlotActive(_:)` safe on background threads).
/// 2. Capability-gated warm standby (`VideoStreamControl` is sent ONLY if host advertised `HostDisplaysUpdate`).
/// 3. First-connect `"primary"` default + per-host `preferredDisplayTarget` preservation.
public final class VelaViewerSessionPool: @unchecked Sendable {
    public static let maxConcurrentHosts: Int = 4

    private let lock = NSLock()
    private var slotsStorage: [String: VelaViewerHostSlotState] = [:]
    private var slotOrderStorage: [String] = []
    private var activeSlotIdStorage: String?

    public init() {}

    public var activeSlotId: String? {
        lock.withLock { activeSlotIdStorage }
    }

    public var slotOrder: [String] {
        lock.withLock { slotOrderStorage }
    }

    public var orderedSlots: [VelaViewerHostSlotState] {
        lock.withLock {
            slotOrderStorage.compactMap { slotsStorage[$0] }
        }
    }

    public var activeSlot: VelaViewerHostSlotState? {
        lock.withLock {
            guard let id = activeSlotIdStorage else { return nil }
            return slotsStorage[id]
        }
    }

    public func slot(for id: String) -> VelaViewerHostSlotState? {
        lock.withLock { slotsStorage[id] }
    }

    /// Lock-protected hot-path gate called directly from `VelaClientBridge` background callbacks.
    /// Ensures background standby slots NEVER feed frames/audio/cursor into the single decoder/canvas.
    public func isSlotActive(_ slotId: String) -> Bool {
        lock.withLock { activeSlotIdStorage == slotId }
    }

    /// Mutates a slot cleanly in place.
    public func updateSlot(_ slotId: String, _ transform: (inout VelaViewerHostSlotState) -> Void) {
        lock.withLock {
            guard var entry = slotsStorage[slotId] else { return }
            transform(&entry)
            slotsStorage[slotId] = entry
        }
    }

    /// Opens a new slot (or activates an existing matching slot) while placing any previously active
    /// connected host into warm standby.
    public func openSlot(for host: VelaSavedHost) -> VelaViewerOpenSlotResult {
        lock.withLock {
            if let existingId = findExistingSlotIdLocked(for: host) {
                let switchRes = switchToSlotLocked(existingId)
                return VelaViewerOpenSlotResult(
                    slotId: existingId,
                    didSwitchExisting: true,
                    atCapacity: false,
                    commands: switchRes.commands
                )
            }

            guard slotOrderStorage.count < Self.maxConcurrentHosts else {
                return VelaViewerOpenSlotResult(
                    slotId: activeSlotIdStorage ?? "",
                    didSwitchExisting: false,
                    atCapacity: true,
                    commands: []
                )
            }

            var cmds: [VelaViewerSlotCommand] = []
            if let prevId = activeSlotIdStorage, var prev = slotsStorage[prevId] {
                prev.isStandby = true
                slotsStorage[prevId] = prev
                if prev.isConnected {
                    if prev.supportsDisplayTargetAndPause {
                        cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .videoStreamPaused(true)))
                    }
                    cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .audioEnabled(false)))
                }
            }

            let created = VelaViewerHostSlotState(savedHost: host)
            slotsStorage[created.id] = created
            slotOrderStorage.append(created.id)
            activeSlotIdStorage = created.id

            return VelaViewerOpenSlotResult(
                slotId: created.id,
                didSwitchExisting: false,
                atCapacity: false,
                commands: cmds
            )
        }
    }

    /// Switches the active foreground slot, pausing the outgoing v0.6 host and resuming + requesting
    /// an IDR keyframe from the incoming host.
    public func switchToSlot(_ targetSlotId: String) -> VelaViewerSwitchResult {
        lock.withLock {
            switchToSlotLocked(targetSlotId)
        }
    }

    /// Cycles forward/backward across currently open slots (`⌃Tab` / `⌃⇧Tab`).
    public func cycleSlot(forward: Bool) -> VelaViewerSwitchResult {
        lock.withLock {
            guard slotOrderStorage.count > 1,
                  let currentId = activeSlotIdStorage,
                  let idx = slotOrderStorage.firstIndex(of: currentId) else {
                return VelaViewerSwitchResult(switched: false, commands: [])
            }
            let count = slotOrderStorage.count
            let nextIdx = forward ? (idx + 1) % count : (idx - 1 + count) % count
            return switchToSlotLocked(slotOrderStorage[nextIdx])
        }
    }

    /// Resolves a 1-based tab shortcut (`⌘1`..`⌘4`) to its slot ID.
    public func slotId(atShortcutNumber number: Int) -> String? {
        lock.withLock {
            let idx = number - 1
            guard idx >= 0, idx < slotOrderStorage.count else { return nil }
            return slotOrderStorage[idx]
        }
    }

    /// Records `HostDisplaysUpdate` on `slotId` and returns any immediate follow-up wire commands:
    /// - If `slotId` is in standby: enforces `VideoStreamControl(paused: true)`.
    /// - If `slotId` is active and hasn't applied initial target yet: switches to `savedHost.resolvedDisplayTarget`
    ///   (`"primary"` by default on Mac/PC, or remembered target) when available and different from `activeDisplayId`.
    public func handleHostDisplaysUpdate(
        slotId: String,
        displays: [VelaHostDisplayInfo],
        activeDisplayId: String,
        virtualSupported: Bool
    ) -> [VelaViewerSlotCommand] {
        lock.withLock {
            guard var entry = slotsStorage[slotId] else { return [] }
            entry.supportsDisplayTargetAndPause = true
            entry.displays = displays
            entry.activeDisplayId = activeDisplayId
            entry.virtualSupported = virtualSupported

            var cmds: [VelaViewerSlotCommand] = []
            if activeSlotIdStorage != slotId {
                entry.isStandby = true
                if entry.isConnected {
                    cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .videoStreamPaused(true)))
                }
            } else if !entry.didApplyInitialDisplayTarget {
                entry.didApplyInitialDisplayTarget = true
                let desiredTarget = entry.savedHost.resolvedDisplayTarget
                let targetAvailable = displays.contains { $0.id == desiredTarget }
                if desiredTarget != activeDisplayId && targetAvailable {
                    cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .displayTarget(desiredTarget)))
                }
            }

            slotsStorage[slotId] = entry
            return cmds
        }
    }

    /// Rekeys a temporary slot ID when `VelaSavedHostsStore.upsert` resolves an existing persisted host ID.
    /// Returns `duplicateSlotIdToClose` if that persisted host ID was already open in another tab.
    public func reconcilePersistedHost(slotId: String, savedHost: VelaSavedHost) -> (finalSlotId: String, duplicateSlotIdToClose: String?) {
        lock.withLock {
            guard var entry = slotsStorage[slotId] else {
                return (slotId, nil)
            }
            entry.savedHost = savedHost
            if entry.hostName.isEmpty {
                entry.hostName = savedHost.name
            }
            if savedHost.id == slotId {
                slotsStorage[slotId] = entry
                return (slotId, nil)
            }
            if slotsStorage[savedHost.id] != nil {
                slotsStorage[slotId] = entry
                return (slotId, savedHost.id)
            }

            slotsStorage.removeValue(forKey: slotId)
            let rekeyed = VelaViewerHostSlotState(copying: entry, newId: savedHost.id)
            slotsStorage[savedHost.id] = rekeyed
            if let idx = slotOrderStorage.firstIndex(of: slotId) {
                slotOrderStorage[idx] = savedHost.id
            }
            if activeSlotIdStorage == slotId {
                activeSlotIdStorage = savedHost.id
            }
            return (savedHost.id, nil)
        }
    }

    /// Removes a slot and activates the next available slot if the removed slot was active.
    public func removeSlot(_ slotId: String) -> VelaViewerRemoveSlotResult {
        lock.withLock {
            slotsStorage.removeValue(forKey: slotId)
            slotOrderStorage.removeAll { $0 == slotId }

            guard activeSlotIdStorage == slotId else {
                return VelaViewerRemoveSlotResult(nextActiveSlotId: activeSlotIdStorage, commands: [])
            }

            guard let nextId = slotOrderStorage.first, var next = slotsStorage[nextId] else {
                activeSlotIdStorage = nil
                return VelaViewerRemoveSlotResult(nextActiveSlotId: nil, commands: [])
            }

            activeSlotIdStorage = nextId
            next.isStandby = false
            slotsStorage[nextId] = next

            var cmds: [VelaViewerSlotCommand] = []
            if next.isConnected {
                if next.supportsDisplayTargetAndPause {
                    cmds.append(VelaViewerSlotCommand(slotId: nextId, kind: .videoStreamPaused(false)))
                }
                cmds.append(VelaViewerSlotCommand(slotId: nextId, kind: .requestKeyframe))
                cmds.append(VelaViewerSlotCommand(slotId: nextId, kind: .audioEnabled(next.audioEnabled)))
            }
            return VelaViewerRemoveSlotResult(nextActiveSlotId: nextId, commands: cmds)
        }
    }

    /// Clears all slots on shutdown.
    public func clearAll() -> [String] {
        lock.withLock {
            let ids = slotOrderStorage
            slotsStorage.removeAll()
            slotOrderStorage.removeAll()
            activeSlotIdStorage = nil
            return ids
        }
    }

    // MARK: - Private Locked Helpers

    private func findExistingSlotIdLocked(for host: VelaSavedHost) -> String? {
        if slotsStorage[host.id] != nil {
            return host.id
        }
        let fp = host.fingerprint.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let p2p = host.p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        for id in slotOrderStorage {
            guard let existing = slotsStorage[id] else { continue }
            if !fp.isEmpty && existing.savedHost.fingerprint == fp {
                return id
            }
            if !p2p.isEmpty && existing.savedHost.p2pEndpointId == p2p {
                return id
            }
        }
        return nil
    }

    private func switchToSlotLocked(_ targetSlotId: String) -> VelaViewerSwitchResult {
        guard let incomingInitial = slotsStorage[targetSlotId] else {
            return VelaViewerSwitchResult(switched: false, commands: [])
        }
        if activeSlotIdStorage == targetSlotId {
            return VelaViewerSwitchResult(switched: false, commands: [])
        }

        var cmds: [VelaViewerSlotCommand] = []
        if let prevId = activeSlotIdStorage, var prev = slotsStorage[prevId] {
            prev.isStandby = true
            slotsStorage[prevId] = prev
            if prev.isConnected {
                if prev.supportsDisplayTargetAndPause {
                    cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .videoStreamPaused(true)))
                }
                cmds.append(VelaViewerSlotCommand(slotId: prevId, kind: .audioEnabled(false)))
            }
        }

        var incoming = incomingInitial
        incoming.isStandby = false
        slotsStorage[targetSlotId] = incoming
        activeSlotIdStorage = targetSlotId

        if incoming.isConnected {
            if incoming.supportsDisplayTargetAndPause {
                cmds.append(VelaViewerSlotCommand(slotId: targetSlotId, kind: .videoStreamPaused(false)))
            }
            cmds.append(VelaViewerSlotCommand(slotId: targetSlotId, kind: .requestKeyframe))
            cmds.append(VelaViewerSlotCommand(slotId: targetSlotId, kind: .audioEnabled(incoming.audioEnabled)))
        }

        return VelaViewerSwitchResult(switched: true, commands: cmds)
    }
}

private extension VelaViewerHostSlotState {
    init(copying source: VelaViewerHostSlotState, newId: String) {
        self.id = newId
        self.savedHost = source.savedHost
        self.hostName = source.hostName
        self.hostOs = source.hostOs
        self.isConnecting = source.isConnecting
        self.isConnected = source.isConnected
        self.isStandby = source.isStandby
        self.statusText = source.statusText
        self.supportsDisplayTargetAndPause = source.supportsDisplayTargetAndPause
        self.displays = source.displays
        self.activeDisplayId = source.activeDisplayId
        self.virtualSupported = source.virtualSupported
        self.didApplyInitialDisplayTarget = source.didApplyInitialDisplayTarget
        self.hostAudioSupported = source.hostAudioSupported
        self.audioEnabled = source.audioEnabled
        self.displayMode = source.displayMode
        self.preferredRefreshHz = source.preferredRefreshHz
        self.remoteResolutionText = source.remoteResolutionText
        self.remoteVideoSize = source.remoteVideoSize
        self.liveFps = source.liveFps
        self.liveRttMs = source.liveRttMs
        self.remoteBitrateKbps = source.remoteBitrateKbps
        self.remoteResolvedScale = source.remoteResolvedScale
        self.didAutoCorrectDpiForSession = source.didAutoCorrectDpiForSession
        self.isLikelyWanRoute = source.isLikelyWanRoute
        self.lastAppliedRefreshHz = source.lastAppliedRefreshHz
        self.lastRequestedTarget = source.lastRequestedTarget
        self.focusNoticeText = source.focusNoticeText
        self.pendingFocusNoticePoint = source.pendingFocusNoticePoint
        self.remoteScreenLocked = source.remoteScreenLocked
    }
}
