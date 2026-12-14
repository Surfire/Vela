import Foundation

/// High-level UI summary snapshot emitted by `MacGamepadSessionBridge`.
public struct MacGamepadSummaryState: Sendable, Equatable {
    public struct AttachedSlot: Sendable, Equatable, Identifiable {
        public var id: String { device.id }
        public let slot: UInt8
        public let device: VelaGamepadDeviceInfo

        public init(slot: UInt8, device: VelaGamepadDeviceInfo) {
            self.slot = slot
            self.device = device
        }
    }

    public let attachedSlots: [AttachedSlot]
    public let conflicts: [VelaGamepadAccessConflict]
    public let isInputPaused: Bool

    public init(
        attachedSlots: [AttachedSlot] = [],
        conflicts: [VelaGamepadAccessConflict] = [],
        isInputPaused: Bool = false
    ) {
        self.attachedSlots = attachedSlots
        self.conflicts = conflicts
        self.isInputPaused = isInputPaused
    }

    public var hasAnyActivity: Bool {
        !attachedSlots.isEmpty || !conflicts.isEmpty
    }
}

/// Unified macOS Desktop Client gamepad coordinator bridging:
/// 1. Pure userspace `MacXboxUsbGipTransport` (legacy/wired Xbox One `045e:02d1` & GIP controllers)
/// 2. Native `MacGameControllerTransport` (Bluetooth Xbox, PS5 DualSense, DS4, Switch Pro, MFi)
/// 3. Pure `MacGamepadSlotRouter` (4-slot allocation, deadzones, 250Hz throttling, edge reliability)
///
/// Guarantees Zero Hot-Path Tax: both hardware transports remain completely stopped until `start()`
/// is called by an active Desktop Viewer session, and release all USB/haptic resources on `stop()`.
public final class MacGamepadSessionBridge: @unchecked Sendable {
    public struct Callbacks: Sendable {
        public let onDeviceConnected: @Sendable (UInt8, VelaGamepadDeviceInfo) -> Void
        public let onDeviceDisconnected: @Sendable (UInt8, VelaGamepadDeviceInfo, VelaGamepadEmittedState) -> Void
        public let onSnapshot: @Sendable (VelaGamepadEmittedState) -> Void
        public let onSummaryChanged: @Sendable (MacGamepadSummaryState) -> Void

        public init(
            onDeviceConnected: @escaping @Sendable (UInt8, VelaGamepadDeviceInfo) -> Void,
            onDeviceDisconnected: @escaping @Sendable (UInt8, VelaGamepadDeviceInfo, VelaGamepadEmittedState) -> Void,
            onSnapshot: @escaping @Sendable (VelaGamepadEmittedState) -> Void,
            onSummaryChanged: @escaping @Sendable (MacGamepadSummaryState) -> Void
        ) {
            self.onDeviceConnected = onDeviceConnected
            self.onDeviceDisconnected = onDeviceDisconnected
            self.onSnapshot = onSnapshot
            self.onSummaryChanged = onSummaryChanged
        }
    }

    private let router = MacGamepadSlotRouter()
    private let callbacks: Callbacks
    private let lock = NSLock()
    private var isRunning: Bool = false
    private var isInputPaused: Bool = false
    private var rawUsbConflicts: [VelaGamepadAccessConflict] = []
    private var lastSummary = MacGamepadSummaryState()

    private var usbTransport: MacXboxUsbGipTransport?
    private var gcTransport: MacGameControllerTransport?

    public init(callbacks: Callbacks) {
        self.callbacks = callbacks
    }

    deinit {
        stop()
    }

    public func start() {
        let shouldStart: Bool = lock.withLock {
            if isRunning { return false }
            isRunning = true
            isInputPaused = false
            return true
        }
        guard shouldStart else { return }

        let gc = MacGameControllerTransport(callbacks: .init(
            onDeviceAttached: { [weak self] info in
                self?.handleDeviceAttached(info)
            },
            onDeviceDetached: { [weak self] deviceId in
                self?.handleDeviceDetached(deviceId: deviceId)
            },
            onSample: { [weak self] deviceId, sample in
                self?.handleGcSample(deviceId: deviceId, sample: sample)
            }
        ))

        let usb = MacXboxUsbGipTransport(callbacks: .init(
            onDeviceAttached: { [weak self] info in
                self?.handleDeviceAttached(info)
            },
            onDeviceDetached: { [weak self] deviceId in
                self?.handleDeviceDetached(deviceId: deviceId)
            },
            onInputReport: { [weak self] deviceId, raw in
                self?.handleUsbGipInput(deviceId: deviceId, raw: raw)
            },
            onGuideButton: { [weak self] deviceId, pressed in
                self?.handleUsbGipGuide(deviceId: deviceId, pressed: pressed)
            },
            onConflictsChanged: { [weak self] conflicts in
                self?.handleUsbConflictsChanged(conflicts)
            }
        ))

        lock.withLock {
            gcTransport = gc
            usbTransport = usb
        }

        // Start native GCController first so any modern Xbox Series USB controller claimed by
        // Apple's HID stack is known immediately when filtering USB exclusive-access conflicts.
        gc.start()
        usb.start()
        publishSummaryIfChanged()
    }

    public func stop() {
        let (usb, gc): (MacXboxUsbGipTransport?, MacGameControllerTransport?) = lock.withLock {
            guard isRunning else { return (nil, nil) }
            isRunning = false
            isInputPaused = false
            rawUsbConflicts.removeAll()
            let u = usbTransport
            let g = gcTransport
            usbTransport = nil
            gcTransport = nil
            return (u, g)
        }

        usb?.stop()
        gc?.stop()

        // Ensure router is fully drained in case any device remained registered.
        for entry in router.connectedDevices() {
            if let removed = router.unregisterDevice(id: entry.device.id) {
                callbacks.onDeviceDisconnected(removed.slot, removed.device, removed.neutral)
            }
        }
        publishSummaryIfChanged()
    }

    /// Pauses or resumes live input forwarding (e.g., when the Desktop Viewer window loses or
    /// regains key focus). Pausing emits neutral zero snapshots so remote games never keep stuck
    /// buttons/triggers while keeping the virtual controller plugged in.
    public func setInputPaused(_ paused: Bool) {
        let changed: Bool = lock.withLock {
            guard isRunning, isInputPaused != paused else { return false }
            isInputPaused = paused
            return true
        }
        guard changed else { return }

        if paused {
            let neutrals = router.resetAllToNeutral()
            for item in neutrals {
                callbacks.onSnapshot(item)
            }
            stopAllRumble()
        }
        publishSummaryIfChanged()
    }

    /// Resets all slots to neutral and returns the emitted zero snapshots for immediate dispatch
    /// (used when switching between connected remote host tabs).
    public func resetAllSlotsToNeutral() -> [VelaGamepadEmittedState] {
        stopAllRumble()
        return router.resetAllToNeutral()
    }

    public func connectedSlotsSnapshot() -> [(slot: UInt8, device: VelaGamepadDeviceInfo)] {
        router.connectedDevices()
    }

    /// Immediately retries opening conflicted USB GIP devices (e.g., after the user closes Edge).
    public func retryConflictedUsbDevices() {
        let usb = lock.withLock { usbTransport }
        usb?.retryConflictedDevices()
    }

    /// Dispatches a remote `GamepadRumble` command to the physical controller bound to `slot`.
    public func handleRumble(slot: UInt8, largeMotor: UInt8, smallMotor: UInt8, durationMs: UInt16) {
        let paused = lock.withLock { !isRunning || isInputPaused }
        if paused && (largeMotor > 0 || smallMotor > 0) {
            return
        }
        guard let device = router.device(forSlot: slot) else { return }
        let (usb, gc) = lock.withLock { (usbTransport, gcTransport) }
        switch device.transport {
        case .usbGip:
            usb?.sendRumble(
                deviceId: device.id,
                largeMotor: largeMotor,
                smallMotor: smallMotor,
                durationMs: durationMs
            )
        case .gameController:
            gc?.sendRumble(
                deviceId: device.id,
                largeMotor: largeMotor,
                smallMotor: smallMotor,
                durationMs: durationMs
            )
        }
    }

    // MARK: - Internal Event Handling

    private func stopAllRumble() {
        let (usb, gc) = lock.withLock { (usbTransport, gcTransport) }
        for (_, device) in router.connectedDevices() {
            switch device.transport {
            case .usbGip:
                usb?.sendRumble(deviceId: device.id, largeMotor: 0, smallMotor: 0, durationMs: 0)
            case .gameController:
                gc?.sendRumble(deviceId: device.id, largeMotor: 0, smallMotor: 0, durationMs: 0)
            }
        }
    }

    private func handleDeviceAttached(_ info: VelaGamepadDeviceInfo) {
        guard let reg = router.registerDevice(info) else { return }
        if reg.isNew {
            callbacks.onDeviceConnected(reg.slot, info)
        }
        publishSummaryIfChanged()
    }

    private func handleDeviceDetached(deviceId: String) {
        if let removed = router.unregisterDevice(id: deviceId) {
            callbacks.onDeviceDisconnected(removed.slot, removed.device, removed.neutral)
        }
        publishSummaryIfChanged()
    }

    private func handleUsbGipInput(deviceId: String, raw: MacXboxGipRawInput) {
        let paused = lock.withLock { !isRunning || isInputPaused }
        guard !paused else { return }
        if let emitted = router.updateGipInput(deviceId: deviceId, raw: raw) {
            callbacks.onSnapshot(emitted)
        }
    }

    private func handleUsbGipGuide(deviceId: String, pressed: Bool) {
        let paused = lock.withLock { !isRunning || isInputPaused }
        guard !paused else { return }
        if let emitted = router.updateGuideButton(deviceId: deviceId, pressed: pressed) {
            callbacks.onSnapshot(emitted)
        }
    }

    private func handleGcSample(deviceId: String, sample: MacGameControllerTransport.RawSample) {
        let paused = lock.withLock { !isRunning || isInputPaused }
        guard !paused else { return }
        if let emitted = router.updateFullInput(
            deviceId: deviceId,
            buttons: sample.buttons,
            rawLx: sample.lx,
            rawLy: sample.ly,
            rawRx: sample.rx,
            rawRy: sample.ry,
            rawLt: sample.lt,
            rawRt: sample.rt
        ) {
            callbacks.onSnapshot(emitted)
        }
    }

    private func handleUsbConflictsChanged(_ conflicts: [VelaGamepadAccessConflict]) {
        lock.withLock {
            rawUsbConflicts = conflicts
        }
        publishSummaryIfChanged()
    }

    private func publishSummaryIfChanged() {
        let attached = router.connectedDevices().map {
            MacGamepadSummaryState.AttachedSlot(slot: $0.slot, device: $0.device)
        }
        let hasGcXbox = attached.contains {
            $0.device.transport == .gameController && $0.device.profile == .xbox
        }
        let nextSummary: MacGamepadSummaryState? = lock.withLock {
            // Suppress false USB exclusive-access banners when Apple's own HID/GCController stack
            // already owns the modern Xbox controller over USB.
            let visibleConflicts = rawUsbConflicts.filter { conflict in
                if conflict.isSystemHidDriver {
                    return false
                }
                if conflict.rawOwner.isEmpty && hasGcXbox {
                    return false
                }
                return true
            }
            let summary = MacGamepadSummaryState(
                attachedSlots: attached,
                conflicts: visibleConflicts,
                isInputPaused: isInputPaused
            )
            if summary == lastSummary {
                return nil
            }
            lastSummary = summary
            return summary
        }
        if let nextSummary {
            callbacks.onSummaryChanged(nextSummary)
        }
    }
}
