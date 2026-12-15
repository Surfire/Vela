import Foundation
import IOKit
import IOKit.usb
import IOUSBHost

/// Pure userspace macOS USB GIP (Game Input Protocol) transport powered by Apple's `IOUSBHost`.
///
/// Supports legacy & modern wired Microsoft Xbox controllers (`045e:02d1` original Xbox One 1537,
/// `02dd`, `02e3` Elite 1, `02ea` One S, `0b00` Elite 2, `0b12` Series X|S, and licensed GIP
/// controllers exposing `Class=0xFF / SubClass=0x47 / Protocol=0xD0`) with zero kexts, zero
/// DriverKit extensions, zero SIP changes, and full dual-motor rumble (`0x09`) support.
///
/// Lifecycle discipline:
/// - Only started while the Vela Desktop Viewer has an active connected session.
/// - Immediately calls `IOUSBHostInterface.destroy()` on `stop()` so macOS releases
///   `UsbExclusiveOwner` for other apps.
/// - Surfaces actionable `VelaGamepadAccessConflict` diagnostics (naming the holding app from
///   IORegistry `UsbExclusiveOwner`, e.g., `Microsoft Edge`) and automatically retries every 2s
///   so closing the conflicting app hands the controller straight to Vela.
public final class MacXboxUsbGipTransport: @unchecked Sendable {
    public struct Callbacks: Sendable {
        public let onDeviceAttached: @Sendable (VelaGamepadDeviceInfo) -> Void
        public let onDeviceDetached: @Sendable (String) -> Void
        public let onInputReport: @Sendable (String, MacXboxGipRawInput) -> Void
        public let onGuideButton: @Sendable (String, Bool) -> Void
        public let onConflictsChanged: @Sendable ([VelaGamepadAccessConflict]) -> Void

        public init(
            onDeviceAttached: @escaping @Sendable (VelaGamepadDeviceInfo) -> Void,
            onDeviceDetached: @escaping @Sendable (String) -> Void,
            onInputReport: @escaping @Sendable (String, MacXboxGipRawInput) -> Void,
            onGuideButton: @escaping @Sendable (String, Bool) -> Void,
            onConflictsChanged: @escaping @Sendable ([VelaGamepadAccessConflict]) -> Void
        ) {
            self.onDeviceAttached = onDeviceAttached
            self.onDeviceDetached = onDeviceDetached
            self.onInputReport = onInputReport
            self.onGuideButton = onGuideButton
            self.onConflictsChanged = onConflictsChanged
        }
    }

    private final class ActiveUsbDevice: @unchecked Sendable {
        let info: VelaGamepadDeviceInfo
        let interface: IOUSBHostInterface
        let inPipe: IOUSBHostPipe
        let outPipe: IOUSBHostPipe
        let readBuffer: NSMutableData
        var txSequence: UInt8 = 0
        var stallRecoveryCount: Int = 0
        var closed: Bool = false

        init(
            info: VelaGamepadDeviceInfo,
            interface: IOUSBHostInterface,
            inPipe: IOUSBHostPipe,
            outPipe: IOUSBHostPipe,
            readBuffer: NSMutableData
        ) {
            self.info = info
            self.interface = interface
            self.inPipe = inPipe
            self.outPipe = outPipe
            self.readBuffer = readBuffer
        }

        func nextSequence() -> UInt8 {
            let current = txSequence
            txSequence &+= 1
            return current
        }
    }

    private struct PendingConflict {
        let conflict: VelaGamepadAccessConflict
        let entryId: UInt64
    }

    private static let kServiceIsTerminatedMessage: UInt32 = 0xE000_0010 // kIOMessageServiceIsTerminated
    private static let kPipeStalledStatus: IOReturn = Int32(bitPattern: 0xE000_404F) // kIOUSBPipeStalled

    private final class SendableMutableDataBox: @unchecked Sendable {
        let data: NSMutableData
        init(_ data: NSMutableData) { self.data = data }
    }

    private let queue = DispatchQueue(label: "app.vela.gamepad.usb-gip", qos: .userInteractive)
    private let callbacks: Callbacks
    private let stateLock = NSLock()
    private var isRunning: Bool = false

    // Accessed strictly on `queue`.
    private var notifyPort: IONotificationPortRef?
    private var matchIterator: io_iterator_t = 0
    private var deviceMatchIterator: io_iterator_t = 0
    private var activeDevices: [String: ActiveUsbDevice] = [:]
    private var pendingConflicts: [String: PendingConflict] = [:]
    private var retryTimer: DispatchSourceTimer?
    private var refconBox: Unmanaged<MacXboxUsbGipTransport>?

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

    /// Re-scans any conflicted GIP USB interfaces immediately (e.g., when user clicks "重试接管").
    public func retryConflictedDevices() {
        queue.async { [weak self] in
            guard let self, self.isRunningSafe else { return }
            self.scanExistingGipInterfacesOnQueue()
        }
    }

    /// Sends a 13-byte GIP `0x09` dual-motor rumble command to the specified USB device.
    public func sendRumble(deviceId: String, largeMotor: UInt8, smallMotor: UInt8, durationMs: UInt16) {
        queue.async { [weak self] in
            guard let self, self.isRunningSafe,
                  let dev = self.activeDevices[deviceId],
                  !dev.closed else {
                return
            }
            let packet = MacXboxGipCodec.encodeRumblePacket(
                sequence: dev.nextSequence(),
                largeMotor: largeMotor,
                smallMotor: smallMotor,
                durationMs: durationMs
            )
            self.writeOutPacketOnQueue(packet, to: dev)
        }
    }

    // MARK: - Queue-Confined Lifecycle

    private var isRunningSafe: Bool {
        stateLock.withLock { isRunning }
    }

    private func startOnQueue() {
        guard isRunningSafe else { return }
        guard let port = IONotificationPortCreate(kIOMainPortDefault) else { return }
        notifyPort = port
        IONotificationPortSetDispatchQueue(port, queue)

        guard let ifaceMatching = Self.makeGipInterfaceMatchingDictionary(),
              let deviceMatching = Self.makeGipDeviceMatchingDictionary() else {
            IONotificationPortDestroy(port)
            notifyPort = nil
            return
        }

        let retainedSelf = Unmanaged.passRetained(self)
        refconBox = retainedSelf

        // Register IOUSBHostInterface notification FIRST so any interface materialized when we
        // send SET_CONFIGURATION(1) to an unconfigured IOUSBHostDevice immediately triggers
        // `macXboxUsbGipMatchedCallback`.
        var ifaceIter: io_iterator_t = 0
        let ifaceKr = IOServiceAddMatchingNotification(
            port,
            kIOMatchedNotification,
            ifaceMatching,
            macXboxUsbGipMatchedCallback,
            retainedSelf.toOpaque(),
            &ifaceIter
        )
        guard ifaceKr == KERN_SUCCESS else {
            retainedSelf.release()
            refconBox = nil
            IONotificationPortDestroy(port)
            notifyPort = nil
            return
        }
        matchIterator = ifaceIter

        var devIter: io_iterator_t = 0
        let devKr = IOServiceAddMatchingNotification(
            port,
            kIOMatchedNotification,
            deviceMatching,
            macXboxUsbGipDeviceMatchedCallback,
            retainedSelf.toOpaque(),
            &devIter
        )
        if devKr == KERN_SUCCESS {
            deviceMatchIterator = devIter
        }

        drainMatchedIteratorOnQueue(ifaceIter)
        if deviceMatchIterator != 0 {
            drainDeviceMatchedIteratorOnQueue(deviceMatchIterator)
        }
    }

    private func stopOnQueue() {
        cancelRetryTimerOnQueue()

        if matchIterator != 0 {
            IOObjectRelease(matchIterator)
            matchIterator = 0
        }
        if deviceMatchIterator != 0 {
            IOObjectRelease(deviceMatchIterator)
            deviceMatchIterator = 0
        }
        if let port = notifyPort {
            IONotificationPortSetDispatchQueue(port, nil)
            IONotificationPortDestroy(port)
            notifyPort = nil
        }
        if let box = refconBox {
            box.release()
            refconBox = nil
        }

        let devices = Array(activeDevices.values)
        activeDevices.removeAll()
        for dev in devices {
            closeDeviceOnQueue(dev, emitDetach: true)
        }

        if !pendingConflicts.isEmpty {
            pendingConflicts.removeAll()
            callbacks.onConflictsChanged([])
        }
    }

    fileprivate func handleMatchedNotificationOnQueue(iterator: io_iterator_t) {
        guard isRunningSafe else {
            Self.drainAndDiscard(iterator)
            return
        }
        drainMatchedIteratorOnQueue(iterator)
    }

    fileprivate func handleDeviceMatchedNotificationOnQueue(iterator: io_iterator_t) {
        guard isRunningSafe else {
            Self.drainAndDiscard(iterator)
            return
        }
        drainDeviceMatchedIteratorOnQueue(iterator)
    }

    private func scanExistingGipInterfacesOnQueue() {
        var seenIds = Set<String>()

        // 1. Ensure any unconfigured vendor-specific GIP IOUSBHostDevice (e.g. freshly plugged
        //    or post-sleep original Xbox One 045e:02d1) gets SET_CONFIGURATION(1) first.
        if let deviceMatching = Self.makeGipDeviceMatchingDictionary() {
            var devIter: io_iterator_t = 0
            if IOServiceGetMatchingServices(kIOMainPortDefault, deviceMatching, &devIter) == KERN_SUCCESS {
                defer { IOObjectRelease(devIter) }
                while true {
                    let service = IOIteratorNext(devIter)
                    if service == 0 { break }
                    defer { IOObjectRelease(service) }
                    if let deviceId = inspectAndConfigureDeviceOnQueue(service: service) {
                        seenIds.insert(deviceId)
                    }
                }
            }
        }

        // 2. Scan materialized IOUSBHostInterface nodes and attach Interface 0.
        if let ifaceMatching = Self.makeGipInterfaceMatchingDictionary() {
            var iterator: io_iterator_t = 0
            if IOServiceGetMatchingServices(kIOMainPortDefault, ifaceMatching, &iterator) == KERN_SUCCESS {
                defer { IOObjectRelease(iterator) }
                while true {
                    let service = IOIteratorNext(iterator)
                    if service == 0 { break }
                    defer { IOObjectRelease(service) }
                    if let deviceId = inspectAndTryAttachOnQueue(service: service) {
                        seenIds.insert(deviceId)
                    }
                }
            }
        }

        // Prune conflicts whose physical USB device was unplugged.
        let before = pendingConflicts.count
        pendingConflicts = pendingConflicts.filter { seenIds.contains($0.key) && activeDevices[$0.key] == nil }
        if pendingConflicts.count != before {
            publishConflictsOnQueue()
        }
        updateRetryTimerOnQueue()
    }

    private func drainDeviceMatchedIteratorOnQueue(_ iterator: io_iterator_t) {
        while true {
            let service = IOIteratorNext(iterator)
            if service == 0 { break }
            defer { IOObjectRelease(service) }
            _ = inspectAndConfigureDeviceOnQueue(service: service)
        }
        updateRetryTimerOnQueue()
    }

    /// Inspects a matched `IOUSBHostDevice`. If it is a supported vendor-specific Xbox GIP
    /// controller that macOS left unconfigured (`kUSBCurrentConfiguration` missing or `0`),
    /// sends `SET_CONFIGURATION` (`matchInterfaces: true`) and immediately releases the device
    /// handle so macOS materializes its child `IOUSBHostInterface` services.
    @discardableResult
    private func inspectAndConfigureDeviceOnQueue(service: io_service_t) -> String? {
        guard let vendorId = Self.directRegistryUInt16(service, key: "idVendor"),
              let productId = Self.directRegistryUInt16(service, key: "idProduct"),
              let devClass = Self.directRegistryUInt8(service, key: "bDeviceClass"),
              let devSubClass = Self.directRegistryUInt8(service, key: "bDeviceSubClass"),
              let devProtocol = Self.directRegistryUInt8(service, key: "bDeviceProtocol") else {
            return nil
        }

        guard MacXboxGipCodec.isSupportedGipDevice(
            vendorId: vendorId,
            productId: productId,
            deviceClass: devClass,
            deviceSubClass: devSubClass,
            deviceProtocol: devProtocol
        ) else {
            return nil
        }

        var entryId: UInt64 = 0
        _ = IORegistryEntryGetRegistryEntryID(service, &entryId)
        let locationId = Self.directRegistryUInt32(service, key: "locationID") ?? UInt32(truncatingIfNeeded: entryId)
        let deviceId = String(format: "usb-gip:%04x:%04x:%08x", vendorId, productId, locationId)
        if activeDevices[deviceId] != nil {
            return deviceId
        }

        let currentConfig = Self.directRegistryUInt8(service, key: "kUSBCurrentConfiguration")
        guard MacXboxGipCodec.needsUsbConfiguration(currentConfiguration: currentConfig) else {
            return deviceId
        }

        let usbProductName = Self.directRegistryString(service, key: "USB Product Name")
        let friendlyName = MacXboxGipCodec.friendlyProductName(
            vendorId: vendorId,
            productId: productId,
            usbProductName: usbProductName
        )

        do {
            let usbDevice = try IOUSBHostDevice(
                __ioService: service,
                options: [],
                queue: queue,
                interestHandler: nil
            )
            defer {
                usbDevice.destroy()
            }

            let configValue: Int
            if let desc = try? usbDevice.configurationDescriptor(with: 0),
               desc.pointee.bConfigurationValue != 0 {
                configValue = Int(desc.pointee.bConfigurationValue)
            } else {
                configValue = 1
            }

            try usbDevice.__configure(withValue: configValue, matchInterfaces: true)

            if pendingConflicts.removeValue(forKey: deviceId) != nil {
                publishConflictsOnQueue()
            }
            return deviceId
        } catch {
            let owner = Self.readExclusiveOwner(service: service)
            let conflict = VelaGamepadAccessConflict(
                id: deviceId,
                name: friendlyName,
                vendorId: vendorId,
                productId: productId,
                rawOwner: owner
            )
            if pendingConflicts[deviceId]?.conflict != conflict {
                pendingConflicts[deviceId] = PendingConflict(conflict: conflict, entryId: entryId)
                publishConflictsOnQueue()
            }
            return deviceId
        }
    }

    private func drainMatchedIteratorOnQueue(_ iterator: io_iterator_t) {
        while true {
            let service = IOIteratorNext(iterator)
            if service == 0 { break }
            defer { IOObjectRelease(service) }
            _ = inspectAndTryAttachOnQueue(service: service)
        }
        updateRetryTimerOnQueue()
    }

    /// Inspects a matched `IOUSBHostInterface`, opens it if it is Interface 0 of a supported GIP
    /// controller, or records a `VelaGamepadAccessConflict` if another process holds exclusive access.
    @discardableResult
    private func inspectAndTryAttachOnQueue(service: io_service_t) -> String? {
        guard let vendorId = Self.registryUInt16(service, key: "idVendor"),
              let productId = Self.registryUInt16(service, key: "idProduct"),
              let ifaceClass = Self.registryUInt8(service, key: "bInterfaceClass"),
              let ifaceSubClass = Self.registryUInt8(service, key: "bInterfaceSubClass"),
              let ifaceProtocol = Self.registryUInt8(service, key: "bInterfaceProtocol") else {
            return nil
        }

        let ifaceNum = Self.registryUInt8(service, key: "bInterfaceNumber") ?? 0
        guard ifaceNum == 0 else { return nil }
        guard MacXboxGipCodec.isSupportedGipInterface(
            vendorId: vendorId,
            productId: productId,
            interfaceClass: ifaceClass,
            interfaceSubClass: ifaceSubClass,
            interfaceProtocol: ifaceProtocol
        ) else {
            return nil
        }

        var entryId: UInt64 = 0
        _ = IORegistryEntryGetRegistryEntryID(service, &entryId)
        let locationId = Self.registryUInt32(service, key: "locationID") ?? UInt32(truncatingIfNeeded: entryId)
        let deviceId = String(format: "usb-gip:%04x:%04x:%08x", vendorId, productId, locationId)

        if activeDevices[deviceId] != nil {
            return deviceId
        }

        let usbProductName = Self.registryString(service, key: "USB Product Name")
        let friendlyName = MacXboxGipCodec.friendlyProductName(
            vendorId: vendorId,
            productId: productId,
            usbProductName: usbProductName
        )

        do {
            let usbInterface = try IOUSBHostInterface(
                __ioService: service,
                options: [],
                queue: queue,
                interestHandler: { [weak self] _, messageType, _ in
                    guard messageType == MacXboxUsbGipTransport.kServiceIsTerminatedMessage else { return }
                    self?.queue.async { [weak self] in
                        self?.handleDeviceTerminatedOnQueue(deviceId: deviceId)
                    }
                }
            )

            guard let endpoints = Self.discoverInterruptEndpoints(interface: usbInterface) else {
                usbInterface.destroy()
                return deviceId
            }

            let inPipe = try usbInterface.copyPipe(withAddress: Int(endpoints.inAddress))
            let outPipe = try usbInterface.copyPipe(withAddress: Int(endpoints.outAddress))
            let readBuffer = try usbInterface.ioData(withCapacity: max(64, endpoints.inMaxPacketSize))

            let info = VelaGamepadDeviceInfo(
                id: deviceId,
                transport: .usbGip,
                name: friendlyName,
                vendorId: vendorId,
                productId: productId,
                profile: .xbox,
                targetKind: .xbox360,
                supportsRumble: true
            )

            let active = ActiveUsbDevice(
                info: info,
                interface: usbInterface,
                inPipe: inPipe,
                outPipe: outPipe,
                readBuffer: readBuffer
            )
            activeDevices[deviceId] = active

            if pendingConflicts.removeValue(forKey: deviceId) != nil {
                publishConflictsOnQueue()
            }

            // Arm the async Interrupt IN receive loop before sending GIP Power-On so initial
            // announce / input responses are captured without race.
            enqueueReadOnQueue(for: active)
            sendInitSequenceOnQueue(for: active)
            callbacks.onDeviceAttached(info)
            return deviceId
        } catch {
            let owner = Self.readExclusiveOwner(service: service)
            let conflict = VelaGamepadAccessConflict(
                id: deviceId,
                name: friendlyName,
                vendorId: vendorId,
                productId: productId,
                rawOwner: owner
            )
            if pendingConflicts[deviceId]?.conflict != conflict {
                pendingConflicts[deviceId] = PendingConflict(conflict: conflict, entryId: entryId)
                publishConflictsOnQueue()
            }
            return deviceId
        }
    }

    private func sendInitSequenceOnQueue(for dev: ActiveUsbDevice) {
        let initPackets = MacXboxGipCodec.initPackets(
            vendorId: dev.info.vendorId,
            productId: dev.info.productId,
            startingSequence: dev.nextSequence()
        )
        // Reserve sequence slot if a second init packet was emitted.
        if initPackets.count > 1 {
            _ = dev.nextSequence()
        }
        for packet in initPackets {
            writeOutPacketOnQueue(packet, to: dev)
        }
    }

    private func enqueueReadOnQueue(for dev: ActiveUsbDevice) {
        guard isRunningSafe, !dev.closed else { return }
        let deviceId = dev.info.id
        let buffer = dev.readBuffer
        do {
            // `IOUSBHostPipe.h` requires `completionTimeout == 0` for interrupt pipes.
            try dev.inPipe.enqueueIORequest(with: buffer, completionTimeout: 0) { [weak self, weak dev] status, bytesTransferred in
                guard let self, let dev else { return }
                self.handleReadCompletionOnQueue(
                    dev: dev,
                    deviceId: deviceId,
                    status: status,
                    bytesTransferred: bytesTransferred
                )
            }
        } catch {
            handleDeviceTerminatedOnQueue(deviceId: deviceId)
        }
    }

    private func handleReadCompletionOnQueue(
        dev: ActiveUsbDevice,
        deviceId: String,
        status: IOReturn,
        bytesTransferred: Int
    ) {
        guard isRunningSafe, !dev.closed, activeDevices[deviceId] === dev else { return }

        if status == kIOReturnAborted {
            return
        }

        if status == kIOReturnSuccess {
            dev.stallRecoveryCount = 0
            if bytesTransferred > 0 {
                let count = min(bytesTransferred, dev.readBuffer.length)
                let ptr = dev.readBuffer.bytes.assumingMemoryBound(to: UInt8.self)
                let bytes = Array(UnsafeBufferPointer(start: ptr, count: count))
                processIncomingGipBytesOnQueue(bytes, from: dev)
            }
            enqueueReadOnQueue(for: dev)
            return
        }

        if status == Self.kPipeStalledStatus && dev.stallRecoveryCount < 3 {
            dev.stallRecoveryCount += 1
            try? dev.inPipe.clearStall()
            enqueueReadOnQueue(for: dev)
            return
        }

        // Device unplugged, reset, or unrecoverable bus error.
        handleDeviceTerminatedOnQueue(deviceId: deviceId)
    }

    private func processIncomingGipBytesOnQueue(_ bytes: [UInt8], from dev: ActiveUsbDevice) {
        guard let event = MacXboxGipCodec.parseIncomingPacket(bytes) else { return }
        switch event {
        case let .input(raw):
            callbacks.onInputReport(dev.info.id, raw)

        case let .guideButton(pressed, needsAck, seq, payloadLength):
            if needsAck {
                let ack = MacXboxGipCodec.ackPacket(command: 0x07, sequence: seq, payloadLength: payloadLength)
                writeOutPacketOnQueue(ack, to: dev)
            }
            callbacks.onGuideButton(dev.info.id, pressed)

        case let .announce(seq, needsAck, payloadLength):
            if needsAck {
                let ack = MacXboxGipCodec.ackPacket(command: 0x02, sequence: seq, payloadLength: payloadLength)
                writeOutPacketOnQueue(ack, to: dev)
            }
            // Controller is announcing presence/wakeup -> send power-on packet so it starts streaming.
            sendInitSequenceOnQueue(for: dev)

        case let .other(command, needsAck, seq, payloadLength):
            if needsAck {
                let ack = MacXboxGipCodec.ackPacket(command: command, sequence: seq, payloadLength: payloadLength)
                writeOutPacketOnQueue(ack, to: dev)
            }
        }
    }

    private func writeOutPacketOnQueue(_ packet: [UInt8], to dev: ActiveUsbDevice) {
        guard !dev.closed, !packet.isEmpty else { return }
        let box = SendableMutableDataBox(NSMutableData(bytes: packet, length: packet.count))
        do {
            // Retain `box` inside completion handler so backing storage remains valid for the DMA transfer.
            try dev.outPipe.enqueueIORequest(with: box.data, completionTimeout: 0) { [weak dev, box] status, _ in
                _ = box
                if status == Self.kPipeStalledStatus, let dev, !dev.closed {
                    try? dev.outPipe.clearStall()
                }
            }
        } catch {
            // Non-fatal: pipe may be closing or briefly stalled; ignore so input loop stays resilient.
        }
    }

    private func handleDeviceTerminatedOnQueue(deviceId: String) {
        if let dev = activeDevices.removeValue(forKey: deviceId) {
            closeDeviceOnQueue(dev, emitDetach: true)
        }
        if pendingConflicts.removeValue(forKey: deviceId) != nil {
            publishConflictsOnQueue()
        }
        updateRetryTimerOnQueue()
    }

    private func closeDeviceOnQueue(_ dev: ActiveUsbDevice, emitDetach: Bool) {
        guard !dev.closed else { return }
        // Best-effort motor stop before releasing the USB interface so motors never stay spinning.
        let stopRumble = MacXboxGipCodec.encodeRumblePacket(
            sequence: dev.nextSequence(),
            largeMotor: 0,
            smallMotor: 0,
            durationMs: 0
        )
        let stopBox = SendableMutableDataBox(NSMutableData(bytes: stopRumble, length: stopRumble.count))
        _ = try? dev.outPipe.enqueueIORequest(with: stopBox.data, completionTimeout: 0) { [stopBox] _, _ in
            _ = stopBox
        }

        dev.closed = true
        try? dev.inPipe.__abort(with: .synchronous)
        try? dev.outPipe.__abort(with: .synchronous)
        dev.interface.destroy()

        if emitDetach {
            callbacks.onDeviceDetached(dev.info.id)
        }
    }

    private func publishConflictsOnQueue() {
        let sorted = pendingConflicts.values
            .map(\.conflict)
            .sorted { $0.id < $1.id }
        callbacks.onConflictsChanged(sorted)
    }

    private func updateRetryTimerOnQueue() {
        if pendingConflicts.isEmpty || !isRunningSafe {
            cancelRetryTimerOnQueue()
            return
        }
        guard retryTimer == nil else { return }
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .seconds(2), repeating: .seconds(2))
        timer.setEventHandler { [weak self] in
            guard let self, self.isRunningSafe else { return }
            self.scanExistingGipInterfacesOnQueue()
        }
        retryTimer = timer
        timer.resume()
    }

    private func cancelRetryTimerOnQueue() {
        retryTimer?.cancel()
        retryTimer = nil
    }

    // MARK: - IOKit & USB Descriptor Helpers

    private static func makeGipInterfaceMatchingDictionary() -> CFMutableDictionary? {
        // Use bare `IOUSBHostInterface` matching and filter vendor/class/subclass/protocol in
        // userspace. macOS `IOUSBHostInterface::matchPropertyTable` implements the USB Common Class
        // Spec and rejects vendor-specific (`bInterfaceClass = 0xFF`) class-only matching dicts
        // without an explicit `idVendor`, returning 0 matches even when an Xbox GIP device is plugged in.
        return IOServiceMatching("IOUSBHostInterface")
    }

    private static func makeGipDeviceMatchingDictionary() -> CFMutableDictionary? {
        // Bare `IOUSBHostDevice` matching with userspace filtering so we catch unconfigured
        // vendor-specific Xbox GIP controllers (`bDeviceClass = 0xFF`) that macOS never auto-configures.
        return IOServiceMatching("IOUSBHostDevice")
    }

    private struct InterruptEndpoints {
        let inAddress: UInt8
        let inMaxPacketSize: Int
        let outAddress: UInt8
    }

    private static func discoverInterruptEndpoints(interface: IOUSBHostInterface) -> InterruptEndpoints? {
        let configDesc = interface.configurationDescriptor
        let ifaceDesc = interface.interfaceDescriptor

        var inAddr: UInt8?
        var inMaxPacket: Int = 64
        var outAddr: UInt8?

        var current: UnsafePointer<IOUSBDescriptorHeader>?
        while let next = IOUSBGetNextEndpointDescriptor(configDesc, ifaceDesc, current) {
            current = UnsafeRawPointer(next).assumingMemoryBound(to: IOUSBDescriptorHeader.self)
            let ep = next.pointee
            let transferType = ep.bmAttributes & 0x03
            guard transferType == 0x03 else { continue } // USB Interrupt endpoint
            let address = ep.bEndpointAddress
            let isIn = (address & 0x80) != 0
            if isIn && inAddr == nil {
                inAddr = address
                inMaxPacket = max(64, Int(ep.wMaxPacketSize & 0x07FF))
            } else if !isIn && outAddr == nil {
                outAddr = address
            }
        }

        guard let inAddress = inAddr, let outAddress = outAddr else { return nil }
        return InterruptEndpoints(
            inAddress: inAddress,
            inMaxPacketSize: inMaxPacket,
            outAddress: outAddress
        )
    }

    private static func readExclusiveOwner(service: io_service_t) -> String {
        if let direct = directRegistryString(service, key: "UsbExclusiveOwner"), !direct.isEmpty {
            return direct
        }
        var parent: io_registry_entry_t = 0
        if IORegistryEntryGetParentEntry(service, kIOServicePlane, &parent) == KERN_SUCCESS {
            defer { IOObjectRelease(parent) }
            if let parentOwner = directRegistryString(parent, key: "UsbExclusiveOwner"), !parentOwner.isEmpty {
                return parentOwner
            }
        }
        return ""
    }

    private static func directRegistryString(_ service: io_registry_entry_t, key: String) -> String? {
        guard let cfVal = IORegistryEntryCreateCFProperty(service, key as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue() else {
            return nil
        }
        return cfVal as? String
    }

    private static func directRegistryNumber(_ service: io_registry_entry_t, key: String) -> NSNumber? {
        guard let cfVal = IORegistryEntryCreateCFProperty(service, key as CFString, kCFAllocatorDefault, 0)?.takeRetainedValue() else {
            return nil
        }
        return cfVal as? NSNumber
    }

    private static func directRegistryUInt8(_ service: io_registry_entry_t, key: String) -> UInt8? {
        directRegistryNumber(service, key: key)?.uint8Value
    }

    private static func directRegistryUInt16(_ service: io_registry_entry_t, key: String) -> UInt16? {
        directRegistryNumber(service, key: key)?.uint16Value
    }

    private static func directRegistryUInt32(_ service: io_registry_entry_t, key: String) -> UInt32? {
        directRegistryNumber(service, key: key)?.uint32Value
    }

    private static func registryString(_ service: io_service_t, key: String) -> String? {
        guard let cfVal = IORegistryEntrySearchCFProperty(
            service,
            kIOServicePlane,
            key as CFString,
            kCFAllocatorDefault,
            IOOptionBits(kIORegistryIterateRecursively | kIORegistryIterateParents)
        ) else {
            return nil
        }
        return cfVal as? String
    }

    private static func registryNumber(_ service: io_service_t, key: String) -> NSNumber? {
        guard let cfVal = IORegistryEntrySearchCFProperty(
            service,
            kIOServicePlane,
            key as CFString,
            kCFAllocatorDefault,
            IOOptionBits(kIORegistryIterateRecursively | kIORegistryIterateParents)
        ) else {
            return nil
        }
        return cfVal as? NSNumber
    }

    private static func registryUInt8(_ service: io_service_t, key: String) -> UInt8? {
        registryNumber(service, key: key)?.uint8Value
    }

    private static func registryUInt16(_ service: io_service_t, key: String) -> UInt16? {
        registryNumber(service, key: key)?.uint16Value
    }

    private static func registryUInt32(_ service: io_service_t, key: String) -> UInt32? {
        registryNumber(service, key: key)?.uint32Value
    }

    private static func drainAndDiscard(_ iterator: io_iterator_t) {
        while true {
            let service = IOIteratorNext(iterator)
            if service == 0 { break }
            IOObjectRelease(service)
        }
    }
}

private func macXboxUsbGipMatchedCallback(refcon: UnsafeMutableRawPointer?, iterator: io_iterator_t) {
    guard let refcon else { return }
    let transport = Unmanaged<MacXboxUsbGipTransport>.fromOpaque(refcon).takeUnretainedValue()
    transport.handleMatchedNotificationOnQueue(iterator: iterator)
}

private func macXboxUsbGipDeviceMatchedCallback(refcon: UnsafeMutableRawPointer?, iterator: io_iterator_t) {
    guard let refcon else { return }
    let transport = Unmanaged<MacXboxUsbGipTransport>.fromOpaque(refcon).takeUnretainedValue()
    transport.handleDeviceMatchedNotificationOnQueue(iterator: iterator)
}
