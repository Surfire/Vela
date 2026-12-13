import AVFoundation
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ImageIO
import os

/// Thread-safe mutable slot-routing handle shared between a live `VelaClientBridge` callback
/// closure and `VelaDesktopViewerViewModel`. Atomically updated when `reconcilePersistedHost`
/// rekeys a temporary draft UUID to an existing persisted `VelaSavedHost.id`, and invalidated
/// when the bridge is disconnected or superseded by a reconnect.
public final class SlotRouteHandle: @unchecked Sendable {
    private let lock = NSLock()
    private var currentSlotId: String
    private var valid: Bool = true

    public init(slotId: String) {
        self.currentSlotId = slotId
    }

    public var slotId: String {
        lock.withLock { currentSlotId }
    }

    public var isValid: Bool {
        lock.withLock { valid }
    }

    public func updateSlotId(_ newSlotId: String) {
        lock.withLock {
            currentSlotId = newSlotId
        }
    }

    public func invalidate() {
        lock.withLock {
            valid = false
        }
    }
}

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
                    entry.activeDisplayId = desiredTarget
                    cmds.append(VelaViewerSlotCommand(slotId: slotId, kind: .displayTarget(desiredTarget)))
                }
            }

            slotsStorage[slotId] = entry
            return cmds
        }
    }

    /// Builds an ephemeral dial copy of an existing saved host using unauthenticated Bonjour/mDNS
    /// candidate hints WITHOUT mutating persisted `VelaSavedHostsStore` entries prior to mTLS verification.
    public static func ephemeralDialHost(
        from existing: VelaSavedHost,
        discovered: VelaDiscoveredHost
    ) -> VelaSavedHost {
        var dial = existing
        if !discovered.lanIp.isEmpty {
            dial.lanIp = discovered.lanIp
        }
        if !discovered.tailscaleIp.isEmpty {
            dial.tailscaleIp = discovered.tailscaleIp
        }
        if discovered.port > 0 {
            dial.port = discovered.port
        }
        return dial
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

    /// Returns the currently active slot ID that will become outgoing if `openSlot(for: host)`
    /// switches away from it (or `nil` when opening the already-active slot or when at capacity).
    public func outgoingSlotIdForOpen(for host: VelaSavedHost) -> String? {
        lock.withLock {
            if let existingId = findExistingSlotIdLocked(for: host) {
                return (activeSlotIdStorage != existingId) ? activeSlotIdStorage : nil
            }
            guard slotOrderStorage.count < Self.maxConcurrentHosts else { return nil }
            return activeSlotIdStorage
        }
    }

    /// Returns the currently active slot ID that will become outgoing on `switchToSlot(targetSlotId)`.
    public func outgoingSlotIdForSwitch(to targetSlotId: String) -> String? {
        lock.withLock {
            guard slotsStorage[targetSlotId] != nil,
                  let currentId = activeSlotIdStorage,
                  currentId != targetSlotId else { return nil }
            return currentId
        }
    }

    /// Returns the currently active slot ID that will become outgoing on `cycleSlot(forward:)`.
    public func outgoingSlotIdForCycle() -> String? {
        lock.withLock {
            guard slotOrderStorage.count > 1 else { return nil }
            return activeSlotIdStorage
        }
    }

    /// Returns true when activating `slotId` should trigger an adaptive virtual-display resize sync.
    public func shouldApplyAdaptiveResize(for slotId: String) -> Bool {
        lock.withLock {
            guard let slot = slotsStorage[slotId],
                  slot.isConnected,
                  slot.displayMode.adaptsToWindowResize else { return false }
            if slot.supportsDisplayTargetAndPause && slot.activeDisplayId != "virtual" {
                return false
            }
            return true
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

// MARK: - Outgoing-Slot Held Input Tracker & Lifecycle Coordinator (Shared by VelaHostApp & VelaHostCoreTests)

/// Synthetic release event flushed to an outgoing remote host before switching slots, disconnecting,
/// or losing local window/app focus.
public struct VelaViewerReleasedInput: Sendable, Equatable {
    public enum Kind: Sendable, Equatable {
        case mouseUp(xNorm: Double, yNorm: Double, button: VelaMouseButton)
        case keyUp(keycode: UInt16, modifiers: UInt32)
    }

    public let kind: Kind

    public init(_ kind: Kind) {
        self.kind = kind
    }
}

/// Tracks locally held regular keys, modifier keys, Command-chord keys, and mouse buttons for the
/// currently active remote desktop slot so host switches, disconnects, and focus loss always flush
/// releases exclusively to the outgoing host and suppress orphan key-ups/mouse-ups on the incoming host.
public final class VelaViewerHeldInputTracker: @unchecked Sendable {
    private let lock = NSLock()
    private var heldRegularKeyCodes: Set<UInt16> = []
    private var commandHeldKeyCodes: Set<UInt16> = []
    private var heldModifierKeyCodes: Set<UInt16> = []
    private var heldMouseButtons: Set<VelaMouseButton> = []
    private var lastPointerNorm: (x: Double, y: Double) = (0.5, 0.5)

    public init() {}

    public var hasHeldInputs: Bool {
        lock.withLock {
            !heldMouseButtons.isEmpty || !heldRegularKeyCodes.isEmpty || !heldModifierKeyCodes.isEmpty
        }
    }

    public func updatePointerNorm(x: Double, y: Double) {
        lock.withLock {
            lastPointerNorm = (x, y)
        }
    }

    public func recordMouseDown(button: VelaMouseButton, xNorm: Double, yNorm: Double) {
        lock.withLock {
            lastPointerNorm = (xNorm, yNorm)
            heldMouseButtons.insert(button)
        }
    }

    /// Removes `button` from the held set and returns `true` only if that button was pressed
    /// on the current active slot (preventing orphan mouse-ups from leaking after a slot switch).
    public func recordMouseUp(button: VelaMouseButton, xNorm: Double, yNorm: Double) -> Bool {
        lock.withLock {
            lastPointerNorm = (xNorm, yNorm)
            return heldMouseButtons.remove(button) != nil
        }
    }

    public func recordKeyDown(keycode: UInt16, commandHeld: Bool) {
        lock.withLock {
            heldRegularKeyCodes.insert(keycode)
            if commandHeld {
                commandHeldKeyCodes.insert(keycode)
            }
        }
    }

    /// Removes `keycode` from the held set and returns `true` only if that key was pressed
    /// on the current active slot (preventing orphan key-ups from leaking after a slot switch).
    public func recordKeyUp(keycode: UInt16) -> Bool {
        lock.withLock {
            commandHeldKeyCodes.remove(keycode)
            return heldRegularKeyCodes.remove(keycode) != nil
        }
    }

    /// Records a modifier `flagsChanged` edge. When releasing Command (54/55), also returns any
    /// AppKit-suppressed Command-chord keycodes that must be released before the Command key-up.
    /// Returns `shouldEmitModifier == false` for orphan modifier-ups already flushed on slot switch.
    public func recordModifierChanged(
        keycode: UInt16,
        isDown: Bool
    ) -> (shouldEmitModifier: Bool, flushedCommandKeys: [UInt16]) {
        lock.withLock {
            if isDown {
                heldModifierKeyCodes.insert(keycode)
                return (true, [])
            }
            var flushed: [UInt16] = []
            if (keycode == 55 || keycode == 54) && !commandHeldKeyCodes.isEmpty {
                flushed = commandHeldKeyCodes.sorted()
                for code in flushed {
                    heldRegularKeyCodes.remove(code)
                }
                commandHeldKeyCodes.removeAll()
            }
            let wasHeld = heldModifierKeyCodes.remove(keycode) != nil
            return (wasHeld, flushed)
        }
    }

    /// Snapshots and clears all currently held mouse buttons, regular keys, and modifier keys
    /// in safe release order: mouse buttons -> regular keys -> modifier keys.
    public func releaseAll() -> [VelaViewerReleasedInput] {
        lock.withLock {
            var releases: [VelaViewerReleasedInput] = []
            releases.reserveCapacity(heldMouseButtons.count + heldRegularKeyCodes.count + heldModifierKeyCodes.count)

            let pt = lastPointerNorm
            for btn in [VelaMouseButton.left, .right, .middle] where heldMouseButtons.contains(btn) {
                releases.append(VelaViewerReleasedInput(.mouseUp(xNorm: pt.x, yNorm: pt.y, button: btn)))
            }
            for code in heldRegularKeyCodes.sorted() {
                releases.append(VelaViewerReleasedInput(.keyUp(keycode: code, modifiers: 0)))
            }
            for code in heldModifierKeyCodes.sorted() {
                releases.append(VelaViewerReleasedInput(.keyUp(keycode: code, modifiers: 0)))
            }

            heldMouseButtons.removeAll()
            heldRegularKeyCodes.removeAll()
            commandHeldKeyCodes.removeAll()
            heldModifierKeyCodes.removeAll()
            return releases
        }
    }

    public func clearWithoutEmitting() {
        lock.withLock {
            heldMouseButtons.removeAll()
            heldRegularKeyCodes.removeAll()
            commandHeldKeyCodes.removeAll()
            heldModifierKeyCodes.removeAll()
        }
    }
}

/// Coordinates held-input release strictly BEFORE `VelaViewerSessionPool` active-slot mutations,
/// disconnects, and focus loss, and computes whether an incoming switched slot needs adaptive resize.
public final class VelaViewerInputLifecycleCoordinator: @unchecked Sendable {
    public let pool: VelaViewerSessionPool
    public let heldInputs: VelaViewerHeldInputTracker

    public init(pool: VelaViewerSessionPool, heldInputs: VelaViewerHeldInputTracker) {
        self.pool = pool
        self.heldInputs = heldInputs
    }

    public func flushHeldInputs(
        forSlotId slotId: String?,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        guard let slotId,
              let slot = pool.slot(for: slotId),
              slot.isConnected else {
            heldInputs.clearWithoutEmitting()
            return
        }
        let releases = heldInputs.releaseAll()
        for release in releases {
            emitRelease(slotId, release)
        }
    }

    public func flushActiveSlotForFocusLoss(
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        flushHeldInputs(forSlotId: pool.activeSlotId, emitRelease: emitRelease)
    }

    public func openSlot(
        for host: VelaSavedHost,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) -> VelaViewerOpenSlotResult {
        if let outgoingId = pool.outgoingSlotIdForOpen(for: host) {
            flushHeldInputs(forSlotId: outgoingId, emitRelease: emitRelease)
        }
        return pool.openSlot(for: host)
    }

    public func switchToSlot(
        _ targetSlotId: String,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) -> (result: VelaViewerSwitchResult, shouldAdaptiveResize: Bool) {
        if let outgoingId = pool.outgoingSlotIdForSwitch(to: targetSlotId) {
            flushHeldInputs(forSlotId: outgoingId, emitRelease: emitRelease)
        }
        let res = pool.switchToSlot(targetSlotId)
        let shouldResize = res.switched && pool.shouldApplyAdaptiveResize(for: targetSlotId)
        return (res, shouldResize)
    }

    public func cycleSlot(
        forward: Bool,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) -> (result: VelaViewerSwitchResult, incomingSlotId: String?, shouldAdaptiveResize: Bool) {
        if let outgoingId = pool.outgoingSlotIdForCycle() {
            flushHeldInputs(forSlotId: outgoingId, emitRelease: emitRelease)
        }
        let res = pool.cycleSlot(forward: forward)
        let incomingId = res.switched ? pool.activeSlotId : nil
        let shouldResize = incomingId.map { pool.shouldApplyAdaptiveResize(for: $0) } ?? false
        return (res, incomingId, shouldResize)
    }

    public func prepareDisconnectSlot(
        _ slotId: String,
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        if pool.isSlotActive(slotId) {
            flushHeldInputs(forSlotId: slotId, emitRelease: emitRelease)
        }
    }

    public func prepareDisconnectAll(
        emitRelease: (_ slotId: String, _ release: VelaViewerReleasedInput) -> Void
    ) {
        flushHeldInputs(forSlotId: pool.activeSlotId, emitRelease: emitRelease)
    }
}

// MARK: - Generation-Fenced Hardware Video Pipeline (Shared by VelaHostApp & VelaHostCoreTests)

public struct VelaViewerVideoStats: Sendable, Equatable {
    public let width: UInt16
    public let height: UInt16
    public let codec: VelaVideoCodec
    public let fps: Int
    public let isTenBit: Bool
    public let isChroma444: Bool

    public init(
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        fps: Int,
        isTenBit: Bool,
        isChroma444: Bool
    ) {
        self.width = width
        self.height = height
        self.codec = codec
        self.fps = fps
        self.isTenBit = isTenBit
        self.isChroma444 = isChroma444
    }
}

/// Holds the latest decoded zero-copy `CVPixelBuffer` tagged with its `pipelineGeneration`
/// so micro-bursts on WAN links always display the freshest frame and stale pre-reset buffers
/// can never paint over a switched or disconnected session.
private final class LatestDecodedFrameSlot: @unchecked Sendable {
    private let lock = NSLock()
    private var pendingBuffer: CVPixelBuffer?
    private var pendingGeneration: UInt64 = 0
    private var scheduled = false

    func storeAndShouldSchedule(_ buffer: CVPixelBuffer, generation: UInt64) -> Bool {
        lock.withLock {
            pendingBuffer = buffer
            pendingGeneration = generation
            if scheduled {
                return false
            }
            scheduled = true
            return true
        }
    }

    func take(expectedGeneration: UInt64) -> CVPixelBuffer? {
        lock.withLock {
            scheduled = false
            let buf = pendingBuffer
            let gen = pendingGeneration
            pendingBuffer = nil
            guard gen == expectedGeneration else { return nil }
            return buf
        }
    }

    func clear() {
        lock.withLock {
            pendingBuffer = nil
            pendingGeneration = 0
            scheduled = false
        }
    }
}

/// Zero-copy, strict-FIFO off-MainActor hardware video pipeline powered directly by
/// `VelaHardwareVideoDecoder` (`VTDecompressionSession`) with monotonic `pipelineGeneration`
/// fencing across `videoQueue`, `stillQueue`, and MainActor presentation/stats callbacks.
public final class VelaViewerVideoPipeline: @unchecked Sendable {
    private static let maxInFlightBeforeDisposableDrop: Int = 4
    private static let keyframeRequestCooldownSec: CFAbsoluteTime = 0.28
    private static let statsEmitIntervalSec: CFAbsoluteTime = 0.50

    private let videoQueue = DispatchQueue(label: "app.vela.viewer.video", qos: .userInteractive)
    private let stillQueue = DispatchQueue(label: "app.vela.viewer.still", qos: .utility)

    private struct StillSyncState {
        var latestGopId: UInt32 = 0
        var latestFrameId: UInt32 = 0
        var stillOverlayActive: Bool = false
    }

    private let decoder = VelaHardwareVideoDecoder()
    private let hdrRenderer: AVSampleBufferVideoRenderer
    private let latestSdrFrame = LatestDecodedFrameSlot()
    private let inFlightCount = OSAllocatedUnfairLock(initialState: 0)
    private let stillSyncLock = OSAllocatedUnfairLock(initialState: StillSyncState())
    private let pipelineGenerationLock = OSAllocatedUnfairLock(initialState: UInt64(0))
    private let testHookLock = OSAllocatedUnfairLock<(@Sendable () -> Void)?>(initialState: nil)

    // Video-queue-owned mutable state (strictly serialized on `videoQueue`).
    private var lastKeyframeRequestTime: CFAbsoluteTime = 0
    private var windowFrameCount: Int = 0
    private var lastStatsTime: CFAbsoluteTime = CFAbsoluteTimeGetCurrent()
    private var lastEmittedWidth: UInt16 = 0
    private var lastEmittedHeight: UInt16 = 0
    private var lastEmittedCodec: VelaVideoCodec?
    private var lastEmittedTenBit: Bool = false

    public var onStats: (@MainActor @Sendable (VelaViewerVideoStats) -> Void)?
    public var onRequestKeyframe: (@MainActor @Sendable () -> Void)?
    public var onPresentSdrPixelBuffer: (@MainActor @Sendable (CVPixelBuffer?) -> Void)?
    public var onHdrModeChanged: (@MainActor @Sendable (Bool) -> Void)?
    public var onStillImageReady: (@MainActor @Sendable (CGImage?) -> Void)?

    public var currentPipelineGeneration: UInt64 {
        pipelineGenerationLock.withLock { $0 }
    }

    private func isGenerationCurrent(_ expected: UInt64) -> Bool {
        pipelineGenerationLock.withLock { $0 == expected }
    }

    @MainActor
    public init(hdrDisplayLayer: AVSampleBufferDisplayLayer) {
        self.hdrRenderer = hdrDisplayLayer.sampleBufferRenderer
    }

    /// Resets decoder state & clears rendered frame cleanly (called on disconnect / slot switch).
    /// Synchronously increments `pipelineGeneration` while enqueuing `decoder.reset()` so all
    /// pre-reset frames, stills, HDR toggles, and stats callbacks are deterministically dropped.
    public func reset(removingDisplayedImage: Bool = true) {
        let resetGen: UInt64 = pipelineGenerationLock.withLock { gen in
            gen &+= 1
            let nextGen = gen
            videoQueue.async { [weak self] in
                guard let self else { return }
                self.decoder.reset()
                self.lastKeyframeRequestTime = 0
                self.windowFrameCount = 0
                self.lastStatsTime = CFAbsoluteTimeGetCurrent()
                self.lastEmittedWidth = 0
                self.lastEmittedHeight = 0
                self.lastEmittedCodec = nil
                self.lastEmittedTenBit = false
                self.hdrRenderer.flush(
                    removingDisplayedImage: removingDisplayedImage,
                    completionHandler: nil
                )
            }
            return nextGen
        }
        let hadStillOverlay: Bool = stillSyncLock.withLock { state in
            let wasActive = state.stillOverlayActive
            state = StillSyncState()
            return wasActive
        }
        latestSdrFrame.clear()
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isGenerationCurrent(resetGen) else { return }
            MainActor.assumeIsolated {
                if removingDisplayedImage {
                    self.onPresentSdrPixelBuffer?(nil)
                }
                if hadStillOverlay || removingDisplayedImage {
                    self.onStillImageReady?(nil)
                }
                self.onHdrModeChanged?(false)
            }
        }
    }

    /// Called synchronously on `VelaClientBridge`'s Rust callback thread — preserves strict FIFO order.
    public func enqueueVideoFrame(_ frame: VelaDecodedVideoFrame) {
        let queued = inFlightCount.withLock { count -> Int in
            count += 1
            return count
        }

        // Obey Vela's GOP red line: NEVER silently drop an ordinary reference P-frame.
        if queued > Self.maxInFlightBeforeDisposableDrop && frame.isDisposable && !frame.isKeyframe {
            inFlightCount.withLock { $0 = max(0, $0 - 1) }
            return
        }

        pipelineGenerationLock.withLock { gen in
            let capturedGen = gen
            videoQueue.async { [weak self] in
                guard let self else { return }
                defer {
                    self.inFlightCount.withLock { $0 = max(0, $0 - 1) }
                }
                guard self.isGenerationCurrent(capturedGen) else { return }
                self.processVideoFrameLocked(frame, generation: capturedGen)
            }
        }
    }

    private static func isStillSuperseded(gopId: UInt32, frameId: UInt32, by state: StillSyncState) -> Bool {
        state.latestGopId > gopId || (state.latestGopId == gopId && state.latestFrameId > frameId)
    }

    /// Decodes a crisp 4:4:4 idle `StillFrame` off-MainActor and delivers it only if the
    /// `pipelineGeneration` is still current and no newer live motion frame superseded `(gopId, frameId)`
    /// (re-verified atomically inside MainActor so `stillQueue` vs `videoQueue` can never race).
    public func enqueueStillFrame(_ still: VelaDecodedStillFrame) {
        guard !still.payload.isEmpty else { return }
        let capturedGen = currentPipelineGeneration
        stillQueue.async { [weak self] in
            guard let self, self.isGenerationCurrent(capturedGen) else { return }
            let preState = self.stillSyncLock.withLock { $0 }
            if Self.isStillSuperseded(gopId: still.gopId, frameId: still.frameId, by: preState) {
                return
            }
            guard let source = CGImageSourceCreateWithData(still.payload as CFData, nil),
                  let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
            else { return }
            guard self.isGenerationCurrent(capturedGen) else { return }
            let postState = self.stillSyncLock.withLock { $0 }
            if Self.isStillSuperseded(gopId: still.gopId, frameId: still.frameId, by: postState) {
                return
            }
            if let hook = self.testHookLock.withLock({ $0 }) {
                hook()
            }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isGenerationCurrent(capturedGen) else { return }
                let shouldPresent: Bool = self.stillSyncLock.withLock { state in
                    guard !Self.isStillSuperseded(gopId: still.gopId, frameId: still.frameId, by: state) else {
                        return false
                    }
                    state.stillOverlayActive = true
                    return true
                }
                guard shouldPresent else { return }
                MainActor.assumeIsolated {
                    self.onStillImageReady?(image)
                }
            }
        }
    }

    internal func drainBackgroundQueuesForTesting() {
        videoQueue.sync {}
        stillQueue.sync {}
    }

    internal func setStillPreMainDispatchHookForTesting(_ hook: (@Sendable () -> Void)?) {
        testHookLock.withLock { $0 = hook }
    }

    internal func advanceVideoAnchorForTesting(gopId: UInt32, frameId: UInt32) {
        stillSyncLock.withLock { state in
            state.latestGopId = gopId
            state.latestFrameId = frameId
        }
    }

    // MARK: - Private Serialized Hardware Decode & Zero-Copy Present

    private func processVideoFrameLocked(_ frame: VelaDecodedVideoFrame, generation: UInt64) {
        guard isGenerationCurrent(generation) else { return }
        let outcome = decoder.decode(frame)
        guard isGenerationCurrent(generation) else { return }

        switch outcome {
        case .ignored:
            return

        case .needsKeyframe, .decodeError:
            requestKeyframeIfAllowedLocked(generation: generation)
            return

        case let .decoded(pixelBuffer, isTenBit):
            if isTenBit {
                presentUncompressedHdrLocked(pixelBuffer, generation: generation)
            } else {
                if lastEmittedTenBit {
                    DispatchQueue.main.async { [weak self] in
                        guard let self, self.isGenerationCurrent(generation) else { return }
                        MainActor.assumeIsolated {
                            self.onHdrModeChanged?(false)
                        }
                    }
                }
                if latestSdrFrame.storeAndShouldSchedule(pixelBuffer, generation: generation) {
                    DispatchQueue.main.async { [weak self] in
                        guard let self,
                              self.isGenerationCurrent(generation),
                              let latest = self.latestSdrFrame.take(expectedGeneration: generation) else { return }
                        MainActor.assumeIsolated {
                            self.onPresentSdrPixelBuffer?(latest)
                        }
                    }
                }
            }

            // Clear any idle lossless still overlay as soon as live motion resumes, skipping
            // MainActor dispatches completely when no still overlay is active (zero 120Hz churn).
            guard isGenerationCurrent(generation) else { return }
            let shouldClearStill: Bool = stillSyncLock.withLock { state in
                state.latestGopId = frame.gopId
                state.latestFrameId = frame.frameId
                guard state.stillOverlayActive else { return false }
                state.stillOverlayActive = false
                return true
            }
            if shouldClearStill {
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.isGenerationCurrent(generation) else { return }
                    guard self.stillSyncLock.withLock({ !$0.stillOverlayActive }) else { return }
                    MainActor.assumeIsolated {
                        self.onStillImageReady?(nil)
                    }
                }
            }

            // Publish real decoded FPS + geometry at <= 2 Hz.
            windowFrameCount += 1
            let now = CFAbsoluteTimeGetCurrent()
            let elapsed = now - lastStatsTime
            let w = UInt16(min(Int(UInt16.max), CVPixelBufferGetWidth(pixelBuffer)))
            let h = UInt16(min(Int(UInt16.max), CVPixelBufferGetHeight(pixelBuffer)))
            let effW = w > 0 ? w : frame.width
            let effH = h > 0 ? h : frame.height
            let geometryChanged = (effW != lastEmittedWidth)
                || (effH != lastEmittedHeight)
                || (frame.codec != lastEmittedCodec)
                || (isTenBit != lastEmittedTenBit)

            if geometryChanged || elapsed >= Self.statsEmitIntervalSec {
                let fps = elapsed > 0.05 ? Int((Double(windowFrameCount) / elapsed).rounded()) : 0
                windowFrameCount = 0
                lastStatsTime = now
                lastEmittedWidth = effW
                lastEmittedHeight = effH
                lastEmittedCodec = frame.codec
                lastEmittedTenBit = isTenBit
                let stats = VelaViewerVideoStats(
                    width: effW,
                    height: effH,
                    codec: frame.codec,
                    fps: fps,
                    isTenBit: isTenBit,
                    isChroma444: frame.isChroma444
                )
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.isGenerationCurrent(generation) else { return }
                    MainActor.assumeIsolated {
                        self.onStats?(stats)
                    }
                }
            }
        }
    }

    private func presentUncompressedHdrLocked(_ pixelBuffer: CVPixelBuffer, generation: UInt64) {
        guard isGenerationCurrent(generation) else { return }
        if !lastEmittedTenBit {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isGenerationCurrent(generation) else { return }
                MainActor.assumeIsolated {
                    self.onHdrModeChanged?(true)
                }
            }
        }
        var formatDesc: CMVideoFormatDescription?
        guard CMVideoFormatDescriptionCreateForImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pixelBuffer,
            formatDescriptionOut: &formatDesc
        ) == noErr, let formatDesc else {
            return
        }
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()),
            decodeTimeStamp: .invalid
        )
        var sampleBuffer: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(
            allocator: kCFAllocatorDefault,
            imageBuffer: pixelBuffer,
            formatDescription: formatDesc,
            sampleTiming: &timing,
            sampleBufferOut: &sampleBuffer
        ) == noErr, let sampleBuffer else {
            return
        }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: true),
           CFArrayGetCount(attachments) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
        }
        guard isGenerationCurrent(generation) else { return }
        if hdrRenderer.status == .failed || hdrRenderer.requiresFlushToResumeDecoding {
            hdrRenderer.flush()
        }
        hdrRenderer.enqueue(sampleBuffer)
    }

    private func requestKeyframeIfAllowedLocked(generation: UInt64) {
        guard isGenerationCurrent(generation) else { return }
        let now = CFAbsoluteTimeGetCurrent()
        guard now - lastKeyframeRequestTime >= Self.keyframeRequestCooldownSec else { return }
        lastKeyframeRequestTime = now
        DispatchQueue.main.async { [weak self] in
            guard let self, self.isGenerationCurrent(generation) else { return }
            MainActor.assumeIsolated {
                self.onRequestKeyframe?()
            }
        }
    }
}
