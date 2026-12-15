import Foundation

/// Lightweight plug-and-play USB-C ADB reverse watcher.
/// Polls every 3 seconds on a `.utility` queue ONLY while the host is running and `adb` is installed.
/// Automatically activates `adb -s <serial> reverse tcp:47891 tcp:47891` once per newly attached
/// physical USB device while ignoring wireless `ip:port` TCP serials.
public final class UsbAdbBridgeWatcher: @unchecked Sendable {
    public static let defaultUsbBridgePort: UInt16 = 47891
    public static let pollIntervalSeconds: TimeInterval = 3.0

    private let queue = DispatchQueue(label: "app.vela.usb.adb.watcher", qos: .utility)
    private let lock = NSLock()
    private var timer: DispatchSourceTimer?
    private var activeSerials: Set<String> = []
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

    /// Parses `adb devices` stdout into connected physical USB device serials, filtering out
    /// offline/unauthorized devices and wireless TCP/mDNS serials (containing `:` or `._adb-tls-connect._tcp`).
    public static func parseUsbDeviceSerials(fromAdbDevicesOutput output: String) -> [String] {
        var serials: [String] = []
        var seen: Set<String> = []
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
            guard state == "device" else { continue }
            // Skip wireless ADB TCP (`ip:port`) and mDNS TLS wireless connections.
            if serial.contains(":") || serial.contains("._adb-tls-connect._tcp") {
                continue
            }
            if seen.insert(serial).inserted {
                serials.append(serial)
            }
        }
        return serials
    }

    /// Starts the background USB watcher if `adb` is present; exits silently with zero overhead otherwise.
    public func start() {
        stop()

        guard let resolvedAdb = Self.findAdbExecutable() else {
            return
        }

        lock.withLock {
            self.adbPath = resolvedAdb
            self.activeSerials.removeAll()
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

        guard let (status, output) = runProcess(executable: adb, arguments: ["devices"]), status == 0 else {
            return
        }
        let currentSet = Set(Self.parseUsbDeviceSerials(fromAdbDevicesOutput: output))

        let newlyAttached: [String] = lock.withLock {
            // Forget detached devices so replugging triggers a fresh `adb reverse`.
            activeSerials.formIntersection(currentSet)
            return Array(currentSet.subtracting(activeSerials)).sorted()
        }

        for serial in newlyAttached {
            guard lock.withLock({ isRunning }) else { return }
            let portSpec = "tcp:\(bridgePort)"
            if let (rc, _) = runProcess(executable: adb, arguments: ["-s", serial, "reverse", portSpec, portSpec]), rc == 0 {
                lock.withLock {
                    _ = activeSerials.insert(serial)
                }
                print("[vela-usb] Activated USB-C ADB reverse bridge (\(portSpec)) for attached USB device")
            }
        }
    }

    private func runProcess(executable: String, arguments: [String]) -> (Int32, String)? {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: executable)
        proc.arguments = arguments
        let outPipe = Pipe()
        proc.standardOutput = outPipe
        proc.standardError = FileHandle.nullDevice

        do {
            try proc.run()
        } catch {
            return nil
        }

        let data = outPipe.fileHandleForReading.readDataToEndOfFile()
        proc.waitUntilExit()
        let str = String(data: data, encoding: .utf8) ?? ""
        return (proc.terminationStatus, str)
    }
}
