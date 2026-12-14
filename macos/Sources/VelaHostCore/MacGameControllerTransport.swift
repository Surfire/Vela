import CoreHaptics
import Foundation
import GameController

/// Native Apple `GameController.framework` + `CoreHaptics` transport for Bluetooth / native-HID
/// gamepads on macOS (Xbox Wireless/Series, Sony PS5 DualSense, DualShock 4, Nintendo Switch Pro,
/// and MFi extended gamepads).
///
/// Lifecycle discipline:
/// - Only started while the Vela Desktop Viewer has an active connected session.
/// - Cleanly detaches all `valueChangedHandler` closures and stops all `CHHapticEngine`s on `stop()`.
public final class MacGameControllerTransport: @unchecked Sendable {
    public struct RawSample: Sendable, Equatable {
        public let buttons: UInt16
        public let lx: Float
        public let ly: Float
        public let rx: Float
        public let ry: Float
        public let lt: Float
        public let rt: Float
    }

    public struct Callbacks: Sendable {
        public let onDeviceAttached: @Sendable (VelaGamepadDeviceInfo) -> Void
        public let onDeviceDetached: @Sendable (String) -> Void
        public let onSample: @Sendable (String, RawSample) -> Void

        public init(
            onDeviceAttached: @escaping @Sendable (VelaGamepadDeviceInfo) -> Void,
            onDeviceDetached: @escaping @Sendable (String) -> Void,
            onSample: @escaping @Sendable (String, RawSample) -> Void
        ) {
            self.onDeviceAttached = onDeviceAttached
            self.onDeviceDetached = onDeviceDetached
            self.onSample = onSample
        }
    }

    private final class HapticChannel {
        let engine: CHHapticEngine
        var player: CHHapticAdvancedPatternPlayer?
        var started: Bool = false

        init(engine: CHHapticEngine) {
            self.engine = engine
            self.engine.isAutoShutdownEnabled = true
        }

        func play(intensity: Float, sharpness: Float, durationSec: TimeInterval) {
            guard intensity > 0.005 else {
                stop()
                return
            }
            do {
                if !started {
                    try engine.start()
                    started = true
                }
                if let existing = player {
                    try? existing.stop(atTime: CHHapticTimeImmediate)
                    player = nil
                }
                let event = CHHapticEvent(
                    eventType: .hapticContinuous,
                    parameters: [
                        CHHapticEventParameter(parameterID: .hapticIntensity, value: min(max(intensity, 0), 1)),
                        CHHapticEventParameter(parameterID: .hapticSharpness, value: min(max(sharpness, 0), 1))
                    ],
                    relativeTime: 0,
                    duration: max(0.05, durationSec)
                )
                let pattern = try CHHapticPattern(events: [event], parameters: [])
                let advanced = try engine.makeAdvancedPlayer(with: pattern)
                try advanced.start(atTime: CHHapticTimeImmediate)
                player = advanced
            } catch {
                started = false
                player = nil
            }
        }

        func stop() {
            if let existing = player {
                try? existing.stop(atTime: CHHapticTimeImmediate)
                player = nil
            }
        }

        func shutdown() {
            stop()
            if started {
                engine.stop(completionHandler: nil)
                started = false
            }
        }
    }

    private final class SendableControllerBox: @unchecked Sendable {
        let controller: GCController
        init(_ controller: GCController) { self.controller = controller }
    }

    private final class AttachedController: @unchecked Sendable {
        let deviceId: String
        let controller: GCController
        let info: VelaGamepadDeviceInfo
        var leftHaptic: HapticChannel?
        var rightHaptic: HapticChannel?
        var fallbackHaptic: HapticChannel?

        init(deviceId: String, controller: GCController, info: VelaGamepadDeviceInfo) {
            self.deviceId = deviceId
            self.controller = controller
            self.info = info
        }

        func ensureHapticsInitialized() {
            guard leftHaptic == nil && rightHaptic == nil && fallbackHaptic == nil,
                  let haptics = controller.haptics else {
                return
            }
            if haptics.supportedLocalities.contains(.leftHandle),
               let leftEngine = haptics.createEngine(withLocality: .leftHandle) {
                leftHaptic = HapticChannel(engine: leftEngine)
            }
            if haptics.supportedLocalities.contains(.rightHandle),
               let rightEngine = haptics.createEngine(withLocality: .rightHandle) {
                rightHaptic = HapticChannel(engine: rightEngine)
            }
            if leftHaptic == nil && rightHaptic == nil,
               let defaultEngine = haptics.createEngine(withLocality: .default) {
                fallbackHaptic = HapticChannel(engine: defaultEngine)
            }
        }

        func applyRumble(largeMotor: UInt8, smallMotor: UInt8, durationMs: UInt16) {
            if largeMotor == 0 && smallMotor == 0 {
                leftHaptic?.stop()
                rightHaptic?.stop()
                fallbackHaptic?.stop()
                return
            }
            ensureHapticsInitialized()
            let durationSec = durationMs == 0 ? 1.5 : Double(Int(durationMs) + 60) / 1000.0
            let leftIntensity = Float(largeMotor) / 255.0
            let rightIntensity = Float(smallMotor) / 255.0

            if leftHaptic != nil || rightHaptic != nil {
                leftHaptic?.play(intensity: leftIntensity, sharpness: 0.25, durationSec: durationSec)
                rightHaptic?.play(intensity: rightIntensity, sharpness: 0.75, durationSec: durationSec)
            } else if let fallback = fallbackHaptic {
                let combined = max(leftIntensity, rightIntensity)
                let sharpness: Float = rightIntensity > leftIntensity ? 0.65 : 0.30
                fallback.play(intensity: combined, sharpness: sharpness, durationSec: durationSec)
            }
        }

        func shutdownHaptics() {
            leftHaptic?.shutdown()
            rightHaptic?.shutdown()
            fallbackHaptic?.shutdown()
            leftHaptic = nil
            rightHaptic = nil
            fallbackHaptic = nil
        }
    }

    private let queue = DispatchQueue(label: "app.vela.gamepad.gc", qos: .userInteractive)
    private let callbacks: Callbacks
    private let stateLock = NSLock()
    private var isRunning: Bool = false

    // Accessed strictly on `queue`.
    private var attached: [String: AttachedController] = [:]
    private var observers: [NSObjectProtocol] = []

    public init(callbacks: Callbacks) {
        self.callbacks = callbacks
    }

    deinit {
        stop()
    }

    public func start() {
        let shouldStart: Bool = stateLock.withLock {
            if isRunning { return false }
            isRunning = true
            return true
        }
        guard shouldStart else { return }

        queue.async { [weak self] in
            self?.startOnQueue()
        }
    }

    public func stop() {
        let shouldStop: Bool = stateLock.withLock {
            if !isRunning { return false }
            isRunning = false
            return true
        }
        guard shouldStop else { return }

        queue.sync {
            self.stopOnQueue()
        }
    }

    public func sendRumble(deviceId: String, largeMotor: UInt8, smallMotor: UInt8, durationMs: UInt16) {
        queue.async { [weak self] in
            guard let self, self.isRunningSafe, let entry = self.attached[deviceId] else { return }
            entry.applyRumble(largeMotor: largeMotor, smallMotor: smallMotor, durationMs: durationMs)
        }
    }

    /// Returns `true` if a native `GCController` matching the given vendor/profile is currently
    /// attached (used to suppress redundant USB GIP exclusive-access warnings when macOS's own
    /// HID driver owns a modern Xbox One S / Series USB controller).
    public func hasConnectedXboxController() -> Bool {
        queue.sync {
            attached.values.contains { $0.info.profile == .xbox }
        }
    }

    // MARK: - Queue-Confined Lifecycle

    private var isRunningSafe: Bool {
        stateLock.withLock { isRunning }
    }

    private func startOnQueue() {
        guard isRunningSafe else { return }
        let nc = NotificationCenter.default
        let connectObs = nc.addObserver(
            forName: .GCControllerDidConnect,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let controller = note.object as? GCController else { return }
            let box = SendableControllerBox(controller)
            self?.queue.async { [weak self] in
                self?.attachControllerOnQueue(box.controller)
            }
        }
        let disconnectObs = nc.addObserver(
            forName: .GCControllerDidDisconnect,
            object: nil,
            queue: nil
        ) { [weak self] note in
            guard let controller = note.object as? GCController else { return }
            let id = Self.deviceId(for: controller)
            self?.queue.async { [weak self] in
                self?.detachControllerOnQueue(deviceId: id)
            }
        }
        observers = [connectObs, disconnectObs]

        for controller in GCController.controllers() {
            attachControllerOnQueue(controller)
        }
    }

    private func stopOnQueue() {
        let nc = NotificationCenter.default
        for obs in observers {
            nc.removeObserver(obs)
        }
        observers.removeAll()

        let entries = Array(attached.values)
        attached.removeAll()
        for entry in entries {
            entry.controller.extendedGamepad?.valueChangedHandler = nil
            entry.shutdownHaptics()
            callbacks.onDeviceDetached(entry.deviceId)
        }
    }

    private func attachControllerOnQueue(_ controller: GCController) {
        guard isRunningSafe, let gamepad = controller.extendedGamepad else { return }
        let deviceId = Self.deviceId(for: controller)
        if attached[deviceId] != nil {
            return
        }

        let name = Self.displayName(for: controller)
        let profile = Self.detectProfile(controller: controller, gamepad: gamepad, name: name)
        let info = VelaGamepadDeviceInfo(
            id: deviceId,
            transport: .gameController,
            name: name,
            vendorId: 0,
            productId: 0,
            profile: profile,
            targetKind: profile.defaultTargetKind,
            supportsRumble: controller.haptics != nil
        )

        let entry = AttachedController(deviceId: deviceId, controller: controller, info: info)
        attached[deviceId] = entry

        controller.handlerQueue = queue
        gamepad.valueChangedHandler = { [weak self] pad, _ in
            guard let self, self.isRunningSafe else { return }
            let sample = Self.extractSample(from: pad)
            self.callbacks.onSample(deviceId, sample)
        }

        callbacks.onDeviceAttached(info)
    }

    private func detachControllerOnQueue(deviceId: String) {
        guard let entry = attached.removeValue(forKey: deviceId) else { return }
        entry.controller.extendedGamepad?.valueChangedHandler = nil
        entry.shutdownHaptics()
        callbacks.onDeviceDetached(deviceId)
    }

    // MARK: - Mapping Helpers

    private static func deviceId(for controller: GCController) -> String {
        let ptr = Unmanaged.passUnretained(controller).toOpaque()
        return "gc:\(UInt(bitPattern: ptr))"
    }

    private static func displayName(for controller: GCController) -> String {
        let vendor = controller.vendorName?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !vendor.isEmpty {
            return vendor
        }
        let category = controller.productCategory.trimmingCharacters(in: .whitespacesAndNewlines)
        if !category.isEmpty {
            return category
        }
        return "无线手柄"
    }

    private static func detectProfile(
        controller: GCController,
        gamepad: GCExtendedGamepad,
        name: String
    ) -> VelaGamepadHardwareProfile {
        if gamepad is GCDualSenseGamepad {
            return .playStationDualSense
        }
        if gamepad is GCDualShockGamepad {
            return .playStationDualShock
        }
        let combined = "\(name) \(controller.productCategory)"
        return VelaGamepadHardwareProfile.detect(vendorId: 0, productId: 0, name: combined)
    }

    /// Extracts canonical Vela gamepad state from Apple's `GCExtendedGamepad`.
    /// Apple normalizes `buttonA/B/X/Y` positionally (South/East/West/North) and `+Y = UP`.
    private static func extractSample(from gamepad: GCExtendedGamepad) -> RawSample {
        var buttons: UInt16 = 0
        if gamepad.dpad.up.isPressed { buttons |= VelaGamepadButtons.dpadUp }
        if gamepad.dpad.down.isPressed { buttons |= VelaGamepadButtons.dpadDown }
        if gamepad.dpad.left.isPressed { buttons |= VelaGamepadButtons.dpadLeft }
        if gamepad.dpad.right.isPressed { buttons |= VelaGamepadButtons.dpadRight }

        if gamepad.buttonMenu.isPressed { buttons |= VelaGamepadButtons.start }
        if gamepad.buttonOptions?.isPressed == true { buttons |= VelaGamepadButtons.back }
        if gamepad.buttonHome?.isPressed == true { buttons |= VelaGamepadButtons.guide }

        if gamepad.leftThumbstickButton?.isPressed == true { buttons |= VelaGamepadButtons.leftThumb }
        if gamepad.rightThumbstickButton?.isPressed == true { buttons |= VelaGamepadButtons.rightThumb }
        if gamepad.leftShoulder.isPressed { buttons |= VelaGamepadButtons.leftShoulder }
        if gamepad.rightShoulder.isPressed { buttons |= VelaGamepadButtons.rightShoulder }

        if gamepad.buttonA.isPressed { buttons |= VelaGamepadButtons.south }
        if gamepad.buttonB.isPressed { buttons |= VelaGamepadButtons.east }
        if gamepad.buttonX.isPressed { buttons |= VelaGamepadButtons.west }
        if gamepad.buttonY.isPressed { buttons |= VelaGamepadButtons.north }

        if let ds = gamepad as? GCDualSenseGamepad, ds.touchpadButton.isPressed {
            buttons |= VelaGamepadButtons.touchpad
        } else if let ds4 = gamepad as? GCDualShockGamepad, ds4.touchpadButton.isPressed {
            buttons |= VelaGamepadButtons.touchpad
        }

        return RawSample(
            buttons: buttons,
            lx: gamepad.leftThumbstick.xAxis.value,
            ly: gamepad.leftThumbstick.yAxis.value,
            rx: gamepad.rightThumbstick.xAxis.value,
            ry: gamepad.rightThumbstick.yAxis.value,
            lt: gamepad.leftTrigger.value,
            rt: gamepad.rightTrigger.value
        )
    }
}
