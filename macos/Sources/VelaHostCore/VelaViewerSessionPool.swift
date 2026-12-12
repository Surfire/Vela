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
    public var connectionEpoch: UInt64
    public var savedHost: VelaSavedHost
    public var hostName: String
    public var hostOs: String
    public var isConnecting: Bool
    public var isTransportConnected: Bool
    public var isConnected: Bool
    public var isStandby: Bool
    public var statusText: String
    public var remoteAddress: String
    public var verifiedFingerprint: String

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

    public init(savedHost: VelaSavedHost, connectionEpoch: UInt64 = 0) {
        self.id = savedHost.id
        self.connectionEpoch = connectionEpoch
        self.savedHost = savedHost
        self.hostName = savedHost.name
        self.hostOs = savedHost.hostOs
        self.isConnecting = true
        self.isTransportConnected = false
        self.isConnected = false
        self.isStandby = false
        self.statusText = "正在建立 mTLS 1.3 QUIC 连接…"
        self.remoteAddress = ""
        self.verifiedFingerprint = ""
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
    public let connectionEpoch: UInt64
    public let didSwitchExisting: Bool
    public let atCapacity: Bool
    public let commands: [VelaViewerSlotCommand]

    public init(
        slotId: String,
        connectionEpoch: UInt64 = 0,
        didSwitchExisting: Bool,
        atCapacity: Bool,
        commands: [VelaViewerSlotCommand]
    ) {
        self.slotId = slotId
        self.connectionEpoch = connectionEpoch
        self.didSwitchExisting = didSwitchExisting
        self.atCapacity = atCapacity
        self.commands = commands
    }
}

/// Atomic outcome of recording QUIC+mTLS transport connect (before `HelloAck`).
public struct VelaViewerTransportConnectedOutcome: Sendable, Equatable {
    public let slotId: String
    public let isActive: Bool
    public let fingerprint: String
    public let isLikelyWanRoute: Bool

    public init(slotId: String, isActive: Bool, fingerprint: String, isLikelyWanRoute: Bool) {
        self.slotId = slotId
        self.isActive = isActive
        self.fingerprint = fingerprint
        self.isLikelyWanRoute = isLikelyWanRoute
    }
}

/// Atomic outcome of host `HelloAck` confirmation (gates `isConnected = true`).
public struct VelaViewerHelloAckOutcome: Sendable, Equatable {
    public let slotId: String
    public let isActive: Bool
    public let slot: VelaViewerHostSlotState
    public let targetRefreshHz: UInt16
    public let commands: [VelaViewerSlotCommand]

    public init(
        slotId: String,
        isActive: Bool,
        slot: VelaViewerHostSlotState,
        targetRefreshHz: UInt16,
        commands: [VelaViewerSlotCommand]
    ) {
        self.slotId = slotId
        self.isActive = isActive
        self.slot = slot
        self.targetRefreshHz = targetRefreshHz
        self.commands = commands
    }
}

/// Atomic outcome of handling a `Pong` heartbeat without re-entering the pool lock.
public struct VelaViewerPongOutcome: Sendable, Equatable {
    public let slotId: String
    public let isActive: Bool
    public let measuredRttMs: Int?
    public let bitrateKbps: UInt32
    public let desiredRefreshHzUpdate: UInt16?

    public init(
        slotId: String,
        isActive: Bool,
        measuredRttMs: Int?,
        bitrateKbps: UInt32,
        desiredRefreshHzUpdate: UInt16?
    ) {
        self.slotId = slotId
        self.isActive = isActive
        self.measuredRttMs = measuredRttMs
        self.bitrateKbps = bitrateKbps
        self.desiredRefreshHzUpdate = desiredRefreshHzUpdate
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
    public let removedSlotId: String
    public let hostName: String
    public let wasActive: Bool
    public let wasConnected: Bool
    public let nextActiveSlotId: String?
    public let commands: [VelaViewerSlotCommand]

    public init(
        removedSlotId: String = "",
        hostName: String = "",
        wasActive: Bool = false,
        wasConnected: Bool = false,
        nextActiveSlotId: String?,
        commands: [VelaViewerSlotCommand]
    ) {
        self.removedSlotId = removedSlotId
        self.hostName = hostName
        self.wasActive = wasActive
        self.wasConnected = wasConnected
        self.nextActiveSlotId = nextActiveSlotId
        self.commands = commands
    }
}

/// Thread-safe, pure-state multi-host session pool (up to 4 concurrent connected hosts) enforcing:
/// 1. Strict single active slot callback isolation (`isEpochActive(_:)` safe on background threads).
/// 2. Capability-gated warm standby (`VideoStreamControl` is sent ONLY if host advertised `HostDisplaysUpdate`).
/// 3. First-connect `"primary"` default + per-host `preferredDisplayTarget` preservation.
/// 4. Atomic single-lock transitions (`markSlotTransportConnected`, `markSlotHelloAcked`, `recordPong`)
///    to guarantee non-reentrant `NSLock` safety and `HelloAck`-gated connected state.
public final class VelaViewerSessionPool: @unchecked Sendable {
    public static let maxConcurrentHosts: Int = 4

    private let lock = NSLock()
    private var slotsStorage: [String: VelaViewerHostSlotState] = [:]
    private var slotOrderStorage: [String] = []
    private var activeSlotIdStorage: String?
    private var nextEpochStorage: UInt64 = 0
    private var epochToSlotIdStorage: [UInt64: String] = [:]

    public init() {}

    /// Pure, lock-free refresh-rate calculation safe to invoke from both inside and outside the pool lock.
    public static func computeTargetRefreshHz(
        preferredHz: UInt16,
        screenMaxHz: UInt16,
        rttMs: Int?,
        isLikelyWanRoute: Bool
    ) -> UInt16 {
        if preferredHz >= 30 {
            return min(120, preferredHz)
        }
        return VelaViewerDisplayPlanner.recommendedAutoRefreshHz(
            screenMaxHz: screenMaxHz,
            rttMs: rttMs,
            isLikelyWanRoute: isLikelyWanRoute
        )
    }

    /// Formats a clear user-facing disconnect or pre-HelloAck rejection message.
    public static func formatDisconnectMessage(
        reason: String,
        wasConnected: Bool,
        hostName: String = "",
        hasRemainingSlot: Bool = false
    ) -> String {
        let trimmed = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        let lower = trimmed.lowercased()
        let hostPrefix = hostName.isEmpty ? "" : "「\(hostName)」"

        if !wasConnected {
            if lower.contains("client_upgrade_required") {
                return "连接\(hostPrefix)被拒绝：主机要求升级 Vela 客户端版本"
            }
            if lower.contains("401")
                || lower.contains("unauthorized")
                || lower.contains("pairing")
                || lower.contains("auth_")
                || lower.contains("rejected")
            {
                return "连接\(hostPrefix)被主机拒绝：配对码无效、已过期或尚未授权，请重新复制最新配对码"
            }
            if trimmed.isEmpty {
                return "连接\(hostPrefix)失败：主机未完成握手，请确认网络可达与最新配对码"
            }
            return "连接\(hostPrefix)失败 · \(trimmed)"
        }

        if hasRemainingSlot {
            return trimmed.isEmpty ? "当前主机已断开" : "当前主机已断开 · \(trimmed)"
        }
        return trimmed.isEmpty ? "已断开连接" : "已断开 · \(trimmed)"
    }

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

    /// Resolves the live slot ID for `epoch` (survives `reconcilePersistedHost` rekeying) or `nil`
    /// if the epoch is stale / already disconnected.
    public func slotId(forEpoch epoch: UInt64) -> String? {
        lock.withLock {
            resolveSlotIdLocked(forEpoch: epoch)
        }
    }

    /// Lock-protected hot-path gate called directly from `VelaClientBridge` background callbacks.
    /// Ensures background standby slots NEVER feed frames/audio/cursor into the single decoder/canvas.
    public func isSlotActive(_ slotId: String) -> Bool {
        lock.withLock { activeSlotIdStorage == slotId }
    }

    /// Epoch-safe hot-path gate for video/still pre-decoding (allows active connecting slot to decode
    /// the initial IDR arriving right alongside `HelloAck` without dropping it).
    public func isEpochActive(_ epoch: UInt64) -> Bool {
        lock.withLock {
            guard let id = resolveSlotIdLocked(forEpoch: epoch) else { return false }
            return activeSlotIdStorage == id
        }
    }

    /// Epoch-safe hot-path gate for audio and cursor updates (requires active slot + `HelloAck`).
    public func isEpochActiveAndConnected(_ epoch: UInt64) -> Bool {
        lock.withLock {
            guard let id = resolveSlotIdLocked(forEpoch: epoch),
                  activeSlotIdStorage == id,
                  let entry = slotsStorage[id] else {
                return false
            }
            return entry.isConnected
        }
    }

    /// Mutates a slot cleanly in place. Callers MUST NOT call other `VelaViewerSessionPool` methods
    /// inside `transform`; use dedicated atomic methods (`markSlotTransportConnected`,
    /// `markSlotHelloAcked`, `recordPong`) for cross-field / active-state transitions.
    public func updateSlot(_ slotId: String, _ transform: (inout VelaViewerHostSlotState) -> Void) {
        lock.withLock {
            guard var entry = slotsStorage[slotId] else { return }
            transform(&entry)
            slotsStorage[slotId] = entry
        }
    }

    /// Atomically records transport-level QUIC+mTLS connect (WITHOUT setting `isConnected = true`,
    /// which remains gated on `HelloAck`). Never re-enters `lock`.
    public func markSlotTransportConnected(
        epoch: UInt64,
        remote: String,
        fingerprint: String,
        isLikelyWanRoute: Bool
    ) -> VelaViewerTransportConnectedOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            let isActive = (activeSlotIdStorage == slotId)
            entry.isTransportConnected = true
            entry.remoteAddress = remote
            if !fingerprint.isEmpty {
                entry.verifiedFingerprint = fingerprint.lowercased()
            }
            entry.isLikelyWanRoute = isLikelyWanRoute
            entry.isStandby = !isActive
            if !entry.isConnected {
                entry.isConnecting = true
                entry.statusText = "正在验证主机授权…"
            }
            slotsStorage[slotId] = entry
            return VelaViewerTransportConnectedOutcome(
                slotId: slotId,
                isActive: isActive,
                fingerprint: entry.verifiedFingerprint,
                isLikelyWanRoute: isLikelyWanRoute
            )
        }
    }

    /// Atomically transitions a slot to `isConnected = true` upon host `HelloAck`, computing standby
    /// status, target refresh rate, and background pause/mute commands under a single lock acquisition.
    public func markSlotHelloAcked(
        epoch: UInt64,
        hostName: String,
        displayWidth: UInt16,
        displayHeight: UInt16,
        scale: UInt8,
        codecLabel: String,
        screenMaxHz: UInt16
    ) -> VelaViewerHelloAckOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            let isActive = (activeSlotIdStorage == slotId)
            entry.isConnecting = false
            entry.isTransportConnected = true
            entry.isConnected = true
            entry.isStandby = !isActive
            if !hostName.isEmpty {
                entry.hostName = hostName
                entry.savedHost.name = hostName
            }
            entry.remoteResolvedScale = scale
            if displayWidth > 0 && displayHeight > 0 {
                entry.remoteVideoSize = CGSize(width: Int(displayWidth), height: Int(displayHeight))
                entry.remoteResolutionText = "\(displayWidth)×\(displayHeight) · \(codecLabel)"
            }
            entry.statusText = entry.remoteAddress.isEmpty
                ? "已连接"
                : "已连接 · \(entry.remoteAddress)"

            let targetHz = Self.computeTargetRefreshHz(
                preferredHz: entry.preferredRefreshHz,
                screenMaxHz: screenMaxHz,
                rttMs: entry.liveRttMs,
                isLikelyWanRoute: entry.isLikelyWanRoute
            )
            entry.lastAppliedRefreshHz = targetHz

            var cmds: [VelaViewerSlotCommand] = []
            if !isActive {
                if entry.supportsDisplayTargetAndPause {
                    cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .videoStreamPaused(true)))
                }
                cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .audioEnabled(false)))
            }

            slotsStorage[slotId] = entry
            return VelaViewerHelloAckOutcome(
                slotId: slotId,
                isActive: isActive,
                slot: entry,
                targetRefreshHz: targetHz,
                commands: cmds
            )
        }
    }

    /// Atomically records heartbeat `Pong` telemetry and computes any auto refresh-rate adjustment
    /// under a single lock acquisition (eliminating `updateSlot` -> `activeSlot` lock re-entrancy).
    public func recordPong(
        epoch: UInt64,
        measuredRttMs: Int?,
        bitrateKbps: UInt32,
        screenMaxHz: UInt16
    ) -> VelaViewerPongOutcome? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch),
                  var entry = slotsStorage[slotId] else {
                return nil
            }
            let isActive = (activeSlotIdStorage == slotId)
            if let measuredRttMs {
                entry.liveRttMs = measuredRttMs
            }
            entry.remoteBitrateKbps = bitrateKbps
            var desiredHzUpdate: UInt16?
            if entry.preferredRefreshHz == 0 {
                let desired = Self.computeTargetRefreshHz(
                    preferredHz: 0,
                    screenMaxHz: screenMaxHz,
                    rttMs: entry.liveRttMs,
                    isLikelyWanRoute: entry.isLikelyWanRoute
                )
                if desired != entry.lastAppliedRefreshHz {
                    entry.lastAppliedRefreshHz = desired
                    desiredHzUpdate = desired
                }
            }
            slotsStorage[slotId] = entry
            return VelaViewerPongOutcome(
                slotId: slotId,
                isActive: isActive,
                measuredRttMs: measuredRttMs,
                bitrateKbps: bitrateKbps,
                desiredRefreshHzUpdate: desiredHzUpdate
            )
        }
    }

    /// Opens a new slot (or activates an existing matching slot) while placing any previously active
    /// connected host into warm standby.
    public func openSlot(for host: VelaSavedHost) -> VelaViewerOpenSlotResult {
        lock.withLock {
            if let existingId = findExistingSlotIdLocked(for: host) {
                let switchRes = switchToSlotLocked(existingId)
                let existingEpoch = slotsStorage[existingId]?.connectionEpoch ?? 0
                return VelaViewerOpenSlotResult(
                    slotId: existingId,
                    connectionEpoch: existingEpoch,
                    didSwitchExisting: true,
                    atCapacity: false,
                    commands: switchRes.commands
                )
            }

            guard slotOrderStorage.count < Self.maxConcurrentHosts else {
                let activeId = activeSlotIdStorage ?? ""
                let activeEpoch = slotsStorage[activeId]?.connectionEpoch ?? 0
                return VelaViewerOpenSlotResult(
                    slotId: activeId,
                    connectionEpoch: activeEpoch,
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

            nextEpochStorage &+= 1
            let epoch = nextEpochStorage
            let created = VelaViewerHostSlotState(savedHost: host, connectionEpoch: epoch)
            slotsStorage[created.id] = created
            epochToSlotIdStorage[epoch] = created.id
            slotOrderStorage.append(created.id)
            activeSlotIdStorage = created.id

            return VelaViewerOpenSlotResult(
                slotId: created.id,
                connectionEpoch: epoch,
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
            epochToSlotIdStorage[rekeyed.connectionEpoch] = savedHost.id
            if let idx = slotOrderStorage.firstIndex(of: slotId) {
                slotOrderStorage[idx] = savedHost.id
            }
            if activeSlotIdStorage == slotId {
                activeSlotIdStorage = savedHost.id
            }
            return (savedHost.id, nil)
        }
    }

    /// Removes a slot by its connection epoch, ignoring stale callbacks from superseded connections.
    public func removeSlot(forEpoch epoch: UInt64) -> VelaViewerRemoveSlotResult? {
        lock.withLock {
            guard let slotId = resolveSlotIdLocked(forEpoch: epoch) else {
                return nil
            }
            return removeSlotLocked(slotId)
        }
    }

    /// Removes a slot and activates the next available slot if the removed slot was active.
    public func removeSlot(_ slotId: String) -> VelaViewerRemoveSlotResult {
        lock.withLock {
            removeSlotLocked(slotId)
        }
    }

    /// Clears all slots on shutdown.
    public func clearAll() -> [String] {
        lock.withLock {
            let ids = slotOrderStorage
            slotsStorage.removeAll()
            slotOrderStorage.removeAll()
            epochToSlotIdStorage.removeAll()
            activeSlotIdStorage = nil
            return ids
        }
    }

    // MARK: - Private Locked Helpers

    private func resolveSlotIdLocked(forEpoch epoch: UInt64) -> String? {
        guard epoch != 0,
              let slotId = epochToSlotIdStorage[epoch],
              let entry = slotsStorage[slotId],
              entry.connectionEpoch == epoch else {
            return nil
        }
        return slotId
    }

    private func removeSlotLocked(_ slotId: String) -> VelaViewerRemoveSlotResult {
        let removed = slotsStorage.removeValue(forKey: slotId)
        if let removed {
            if epochToSlotIdStorage[removed.connectionEpoch] == slotId {
                epochToSlotIdStorage.removeValue(forKey: removed.connectionEpoch)
            }
        }
        slotOrderStorage.removeAll { $0 == slotId }

        let wasActive = (activeSlotIdStorage == slotId)
        let wasConnected = removed?.isConnected ?? false
        let hostName = removed?.hostName ?? ""

        guard wasActive else {
            return VelaViewerRemoveSlotResult(
                removedSlotId: slotId,
                hostName: hostName,
                wasActive: false,
                wasConnected: wasConnected,
                nextActiveSlotId: activeSlotIdStorage,
                commands: []
            )
        }

        guard let nextId = slotOrderStorage.first, var next = slotsStorage[nextId] else {
            activeSlotIdStorage = nil
            return VelaViewerRemoveSlotResult(
                removedSlotId: slotId,
                hostName: hostName,
                wasActive: true,
                wasConnected: wasConnected,
                nextActiveSlotId: nil,
                commands: []
            )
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
        return VelaViewerRemoveSlotResult(
            removedSlotId: slotId,
            hostName: hostName,
            wasActive: true,
            wasConnected: wasConnected,
            nextActiveSlotId: nextId,
            commands: cmds
        )
    }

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
        self.connectionEpoch = source.connectionEpoch
        self.savedHost = source.savedHost
        self.hostName = source.hostName
        self.hostOs = source.hostOs
        self.isConnecting = source.isConnecting
        self.isTransportConnected = source.isTransportConnected
        self.isConnected = source.isConnected
        self.isStandby = source.isStandby
        self.statusText = source.statusText
        self.remoteAddress = source.remoteAddress
        self.verifiedFingerprint = source.verifiedFingerprint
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
