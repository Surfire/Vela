import Foundation

/// Lightweight plug-and-play USB-C ADB reverse watcher.
/// Polls every 3 seconds on a `.utility` queue ONLY while the host is running and `adb` is installed.
/// Verifies `adb -s <serial> reverse --list` on every poll for each ready physical USB device,
/// activating or auto-repairing `adb -s <serial> reverse tcp:47891 tcp:47891` whenever missing or
/// dropped while ignoring wireless `ip:port` and mDNS TLS serials.
public final class UsbAdbBridgeWatcher: @unchecked Sendable {
    public static let defaultUsbBridgePort: UInt16 = 47891
    public static let pollIntervalSeconds: TimeInterval = 3.0

    /// Physical USB Android devices parsed from `adb devices`, grouped by ADB state.
    public struct UsbDeviceInventory: Equatable, Sendable {
        public let readySerials: [String]
        public let unauthorizedSerials: [String]
        public let offlineSerials: [String]

        public init(
            readySerials: [String] = [],
            unauthorizedSerials: [String] = [],
            offlineSerials: [String] = []
        ) {
            self.readySerials = readySerials
            self.unauthorizedSerials = unauthorizedSerials
            self.offlineSerials = offlineSerials
        }
    }

    internal enum AdbCommandResult: Equatable, Sendable {
        case success(String)
        case failure(String)
    }

    private final class PipeDrain: @unchecked Sendable {
        private let handle: FileHandle
        private let lock = NSLock()
        private var data = Data()

        init(pipe: Pipe) {
            self.handle = pipe.fileHandleForReading
        }

        func drainToEnd() {
            let read = handle.readDataToEndOfFile()
            lock.withLock { data = read }
        }

        func result() -> Data {
            lock.withLock { data }
        }
    }

    private let queue = DispatchQueue(label: "app.vela.usb.adb.watcher", qos: .utility)
    private let lock = NSLock()
    private var timer: DispatchSourceTimer?
    private var activeSerials: Set<String> = []
    private var lastUnauthorizedSerials: [String] = []
    private var lastOfflineSerials: [String] = []
    private var lastDevicesError: String?
    private var lastReverseErrors: [String: String] = [:]
    private var adbPath: String?
    private var isRunning = false
    private let bridgePort: UInt16

    public init(bridgePort: UInt16 = UsbAdbBridgeWatcher.defaultUsbBridgePort) {
        self.bridgePort = bridgePort
    }

    /// Standard macOS installation paths for Android `adb` platform-tools.
    public static func standardAdbPaths(homeDirectory: String = NSHomeDirectory()) -> [String] {
        [
            "/opt/homebrew/bin/adb",
            "/usr/local/bin/adb",
            (homeDirectory as NSString).appendingPathComponent("Library/Android/sdk/platform-tools/adb"),
            (homeDirectory as NSString).appendingPathComponent("platform-tools/adb"),
        ]
    }

    /// Candidate `adb` executable paths combining `PATH` directories and standard macOS locations,
    /// deduplicated while preserving search priority.
    public static func candidateAdbPaths(
        homeDirectory: String = NSHomeDirectory(),
        pathEnvironment: String? = ProcessInfo.processInfo.environment["PATH"]
    ) -> [String] {
        var candidates: [String] = []
        var seen: Set<String> = []

        func appendUnique(_ rawPath: String) {
            let trimmed = rawPath.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { return }
            let normalized = (trimmed as NSString).standardizingPath
            if seen.insert(normalized).inserted {
                candidates.append(normalized)
            }
        }

        if let pathEnv = pathEnvironment, !pathEnv.isEmpty {
            for rawDir in pathEnv.split(separator: ":", omittingEmptySubsequences: true) {
                let dir = String(rawDir).trimmingCharacters(in: .whitespacesAndNewlines)
                guard !dir.isEmpty else { continue }
                let expandedDir: String
                if dir == "~" {
                    expandedDir = homeDirectory
                } else if dir.hasPrefix("~/") {
                    expandedDir = (homeDirectory as NSString).appendingPathComponent(String(dir.dropFirst(2)))
                } else {
                    expandedDir = dir
                }
                appendUnique((expandedDir as NSString).appendingPathComponent("adb"))
            }
        }

        for path in standardAdbPaths(homeDirectory: homeDirectory) {
            appendUnique(path)
        }
        return candidates
    }

    /// Locates an executable `adb` binary from `PATH` or standard macOS locations; returns `nil` when not installed.
    public static func findAdbExecutable(
        homeDirectory: String = NSHomeDirectory(),
        pathEnvironment: String? = ProcessInfo.processInfo.environment["PATH"],
        isExecutable: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }
    ) -> String? {
        for path in candidateAdbPaths(homeDirectory: homeDirectory, pathEnvironment: pathEnvironment) {
            if isExecutable(path) {
                return path
            }
        }
        return nil
    }

    /// Returns `true` iff `adb -s <serial> reverse --list` stdout contains an exact
    /// `tcp:<bridgePort> tcp:<bridgePort>` mapping on any non-empty line.
    public static func reverseListContainsPort(_ output: String, bridgePort: UInt16) -> Bool {
        let portSpec = Substring("tcp:\(bridgePort)")
        for rawLine in output.split(whereSeparator: \.isNewline) {
            let tokens = rawLine.split(whereSeparator: \.isWhitespace)
            guard tokens.count >= 2 else { continue }
            for idx in 0..<(tokens.count - 1) {
                if tokens[idx] == portSpec && tokens[idx + 1] == portSpec {
                    return true
                }
            }
        }
        return false
    }

    /// Parses `adb devices` stdout into physical USB device serials grouped by state
    /// (`device`, `unauthorized`, `offline`), filtering out wireless TCP/mDNS serials
    /// (containing `:` or `._adb-tls-connect._tcp`).
    public static func parseUsbDeviceInventory(fromAdbDevicesOutput output: String) -> UsbDeviceInventory {
        var ready: [String] = []
        var unauthorized: [String] = []
        var offline: [String] = []
        var seenReady: Set<String> = []
        var seenUnauthorized: Set<String> = []
        var seenOffline: Set<String> = []

        for rawLine in output.split(whereSeparator: \.isNewline) {
            let line = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !line.isEmpty else { continue }
            if line.hasPrefix("List of devices") || line.hasPrefix("*") {
                continue
            }
            let tokens = line.split(whereSeparator: \.isWhitespace)
            guard tokens.count >= 2 else { continue }
            let serial = String(tokens[0])
            let state = String(tokens[1])
            // Skip wireless ADB TCP (`ip:port`) and mDNS TLS wireless connections.
            if serial.contains(":") || serial.contains("._adb-tls-connect._tcp") {
                continue
            }
            switch state {
            case "device":
                if seenReady.insert(serial).inserted {
                    ready.append(serial)
                }
            case "unauthorized":
                if seenUnauthorized.insert(serial).inserted {
                    unauthorized.append(serial)
                }
            case "offline":
                if seenOffline.insert(serial).inserted {
                    offline.append(serial)
                }
            default:
                continue
            }
        }
        return UsbDeviceInventory(
            readySerials: ready,
            unauthorizedSerials: unauthorized,
            offlineSerials: offline
        )
    }

    /// Parses `adb devices` stdout into connected physical USB device serials, filtering out
    /// offline/unauthorized devices and wireless TCP/mDNS serials (containing `:` or `._adb-tls-connect._tcp`).
    public static func parseUsbDeviceSerials(fromAdbDevicesOutput output: String) -> [String] {
        parseUsbDeviceInventory(fromAdbDevicesOutput: output).readySerials
    }

    /// Starts the background USB watcher if `adb` is present; exits cleanly with zero overhead otherwise.
    public func start() {
        stop()

        guard let resolvedAdb = Self.findAdbExecutable() else {
            print("[vela-usb] USB-C ADB bridge inactive: adb not found on PATH or standard macOS SDK locations")
            return
        }

        lock.withLock {
            self.adbPath = resolvedAdb
            self.activeSerials.removeAll()
            self.lastUnauthorizedSerials.removeAll()
            self.lastOfflineSerials.removeAll()
            self.lastDevicesError = nil
            self.lastReverseErrors.removeAll()
            self.isRunning = true
        }

        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(
            deadline: .now(),
            repeating: .milliseconds(Int(Self.pollIntervalSeconds * 1000)),
            leeway: .milliseconds(500)
        )
        t.setEventHandler { [weak self] in
            self?.pollOnce()
        }
        lock.withLock {
            guard self.isRunning else {
                t.cancel()
                return
            }
            self.timer = t
        }
        t.resume()
    }

    public func stop() {
        let oldTimer: DispatchSourceTimer? = lock.withLock {
            isRunning = false
            activeSerials.removeAll()
            lastUnauthorizedSerials.removeAll()
            lastOfflineSerials.removeAll()
            lastDevicesError = nil
            lastReverseErrors.removeAll()
            adbPath = nil
            let t = timer
            timer = nil
            return t
        }
        oldTimer?.cancel()
    }

    private func pollOnce() {
        let (running, adb): (Bool, String?) = lock.withLock { (isRunning, adbPath) }
        guard running, let adb else { return }

        reconcileOnce(
            isStillRunning: { self.lock.withLock { self.isRunning } },
            runAdb: { args in self.runProcess(executable: adb, arguments: args) }
        )
    }

    internal func reconcileOnce(
        isStillRunning: () -> Bool = { true },
        runAdb: ([String]) -> AdbCommandResult,
        log: (String) -> Void = { print($0) }
    ) {
        let output: String
        switch runAdb(["devices"]) {
        case .success(let stdout):
            lock.withLock { lastDevicesError = nil }
            output = stdout
        case .failure(let err):
            let shouldLog: Bool = lock.withLock {
                if lastDevicesError != err {
                    lastDevicesError = err
                    return true
                }
                return false
            }
            if shouldLog {
                log("[vela-usb] WARN: USB-C ADB bridge poll failed (`adb devices`): \(err)")
            }
            return
        }

        let inventory = Self.parseUsbDeviceInventory(fromAdbDevicesOutput: output)
        let unauthorized = inventory.unauthorizedSerials.sorted()
        let offline = inventory.offlineSerials.sorted()
        let ready = inventory.readySerials.sorted()
        let readySet = Set(ready)

        let (logUnauthorized, logOffline): (Bool, Bool) = lock.withLock {
            var shouldLogUnauth = false
            if unauthorized != lastUnauthorizedSerials {
                lastUnauthorizedSerials = unauthorized
                shouldLogUnauth = !unauthorized.isEmpty
            }
            var shouldLogOffline = false
            if offline != lastOfflineSerials {
                lastOfflineSerials = offline
                shouldLogOffline = !offline.isEmpty
            }
            activeSerials.formIntersection(readySet)
            lastReverseErrors = lastReverseErrors.filter { readySet.contains($0.key) }
            return (shouldLogUnauth, shouldLogOffline)
        }

        if logUnauthorized {
            log("[vela-usb] WARN: USB Android device detected in 'unauthorized' state (\(unauthorized.joined(separator: ", "))); accept the USB debugging prompt on the device")
        }
        if logOffline {
            log("[vela-usb] WARN: USB Android device detected in 'offline' state (\(offline.joined(separator: ", "))); reconnect the USB cable or toggle USB debugging on the device")
        }

        let portSpec = "tcp:\(bridgePort)"
        for serial in ready {
            guard isStillRunning() else { return }

            switch runAdb(["-s", serial, "reverse", "--list"]) {
            case .success(let listOutput):
                if Self.reverseListContainsPort(listOutput, bridgePort: bridgePort) {
                    lock.withLock {
                        _ = activeSerials.insert(serial)
                        lastReverseErrors.removeValue(forKey: serial)
                    }
                    continue
                }
            case .failure(let err):
                let errKey = "list:\(err)"
                let shouldLog: Bool = lock.withLock {
                    if lastReverseErrors[serial] != errKey {
                        lastReverseErrors[serial] = errKey
                        return true
                    }
                    return false
                }
                if shouldLog {
                    log("[vela-usb] WARN: USB-C ADB reverse probe failed (`reverse --list`) for \(serial): \(err)")
                }
                continue
            }

            let wasActive = lock.withLock { activeSerials.contains(serial) }
            switch runAdb(["-s", serial, "reverse", portSpec, portSpec]) {
            case .success:
                lock.withLock {
                    _ = activeSerials.insert(serial)
                    lastReverseErrors.removeValue(forKey: serial)
                }
                if wasActive {
                    log("[vela-usb] Re-activated dropped USB-C ADB reverse bridge (\(portSpec)) for attached USB device (\(serial))")
                } else {
                    log("[vela-usb] Activated USB-C ADB reverse bridge (\(portSpec)) for attached USB device (\(serial))")
                }
            case .failure(let err):
                let errKey = "reverse:\(err)"
                let shouldLog: Bool = lock.withLock {
                    if lastReverseErrors[serial] != errKey {
                        lastReverseErrors[serial] = errKey
                        return true
                    }
                    return false
                }
                if shouldLog {
                    log("[vela-usb] WARN: Failed to activate USB-C ADB reverse bridge (\(portSpec)) for \(serial): \(err)")
                }
            }
        }
    }

    internal func runProcess(executable: String, arguments: [String]) -> AdbCommandResult {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: executable)
        proc.arguments = arguments
        let outPipe = Pipe()
        let errPipe = Pipe()
        proc.standardOutput = outPipe
        proc.standardError = errPipe

        do {
            try proc.run()
        } catch {
            return .failure("failed to launch \(executable): \(error.localizedDescription)")
        }

        // Drain stderr concurrently while reading stdout to avoid POSIX pipe buffer deadlocks.
        let errDrain = PipeDrain(pipe: errPipe)
        let errGroup = DispatchGroup()
        errGroup.enter()
        DispatchQueue.global(qos: .utility).async {
            errDrain.drainToEnd()
            errGroup.leave()
        }

        let outData = outPipe.fileHandleForReading.readDataToEndOfFile()
        errGroup.wait()
        proc.waitUntilExit()

        let stdout = String(data: outData, encoding: .utf8) ?? ""
        let stderr = (String(data: errDrain.result(), encoding: .utf8) ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)

        if proc.terminationStatus != 0 {
            if !stderr.isEmpty {
                return .failure(stderr)
            }
            let trimmedOut = stdout.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedOut.isEmpty {
                return .failure(trimmedOut)
            }
            return .failure("exit status \(proc.terminationStatus)")
        }
        return .success(stdout)
    }
}
