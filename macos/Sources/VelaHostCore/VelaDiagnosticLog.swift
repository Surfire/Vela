import ApplicationServices
import CoreGraphics
import Foundation

/// Zero-hot-path-tax, privacy-redacted diagnostic log recorder for the macOS Vela Host.
///
/// All formatting, redaction, ring-buffer updates, and rolling file I/O run asynchronously on a
/// dedicated low-priority serial `DispatchQueue` so main, capture, and input threads never block.
public final class VelaDiagnosticLog: @unchecked Sendable {
    public static let shared = VelaDiagnosticLog()

    public static let defaultMaxFileBytes: Int = 2 * 1024 * 1024
    public static let defaultRingCapacity: Int = 1000
    public static let currentLogFileName = "vela-host.log"
    public static let previousLogFileName = "vela-host.prev.log"

    public let logDirectory: URL
    public let maxFileBytes: Int
    public let ringCapacity: Int

    private let writeQueue = DispatchQueue(label: "com.vela.host.diagnostic-log", qos: .utility)
    private var ringBuffer: [String] = []
    private var fileHandle: FileHandle?
    private var currentFileBytes: Int = 0
    private var fileInitialized = false

    public static var defaultLogDirectory: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Logs/Vela", isDirectory: true)
    }

    public init(
        logDirectory: URL? = nil,
        maxFileBytes: Int = VelaDiagnosticLog.defaultMaxFileBytes,
        ringCapacity: Int = VelaDiagnosticLog.defaultRingCapacity
    ) {
        self.logDirectory = logDirectory ?? Self.defaultLogDirectory
        self.maxFileBytes = max(512, maxFileBytes)
        self.ringCapacity = max(16, ringCapacity)
    }

    deinit {
        try? fileHandle?.close()
    }

    /// Low-frequency lifecycle/control/error logging entry point (NEVER call per-frame).
    public static func log(_ category: String, level: String = "INFO", _ message: String) {
        shared.log(category, level: level, message)
    }

    /// Instance logging entry point suitable for isolated unit tests.
    public func log(_ category: String, level: String = "INFO", _ message: String) {
        let timestamp = Date()
        writeQueue.async { [weak self] in
            self?.appendOnQueue(timestamp: timestamp, category: category, level: level, message: message)
        }
    }

    /// Drains all previously enqueued asynchronous log writes (primarily for tests & deterministic export).
    public func flush() {
        writeQueue.sync {}
    }

    /// Returns a snapshot of the in-memory redacted ring buffer lines.
    public func recentLinesSnapshot() -> [String] {
        writeQueue.sync {
            ringBuffer
        }
    }

    public var currentLogFileURL: URL {
        logDirectory.appendingPathComponent(Self.currentLogFileName, isDirectory: false)
    }

    public var previousLogFileURL: URL {
        logDirectory.appendingPathComponent(Self.previousLogFileName, isDirectory: false)
    }

    /// Pure deterministic redaction of sensitive credentials and IP addresses while preserving
    /// resolutions, display IDs, codec names, OS versions, timestamps, and error codes.
    public static func redactSensitiveText(_ raw: String) -> String {
        guard !raw.isEmpty else { return raw }
        var output = raw

        // 1. Key-value secrets: token=..., pairing_token=..., secret=..., key=..., password=...
        output = replaceRegex(
            secretKeyValueRegex,
            in: output,
            withTemplate: "$1$2[REDACTED]"
        )

        // 2. JSON-quoted key-value secrets: "token": "...", "pairing_token": "..."
        output = replaceRegex(
            jsonSecretKeyValueRegex,
            in: output,
            withTemplate: "$1$2\"[REDACTED]\""
        )

        // 3. Pairing URI query params such as vela://pair?...&t=<secret> or ?token=<secret>
        output = replaceRegex(
            pairingUriParamRegex,
            in: output,
            withTemplate: "$1[REDACTED]"
        )

        // 4. Bearer authorization tokens
        output = replaceRegex(
            bearerTokenRegex,
            in: output,
            withTemplate: "$1[REDACTED]"
        )

        // 5. Bracketed IPv6 literals with optional port (e.g. [2001:db8::1]:47890, [fe80::1%en0])
        output = replaceRegex(
            bracketedIPv6Regex,
            in: output,
            withTemplate: "[REDACTED_IP]"
        )

        // 6. Unbracketed IPv6 addresses (either containing "::" or 4..8 colon-separated hex groups;
        //    intentionally excludes HH:MM:SS timestamps).
        output = replaceRegex(
            compressedIPv6Regex,
            in: output,
            withTemplate: "[REDACTED_IP]"
        )
        output = replaceRegex(
            fullIPv6Regex,
            in: output,
            withTemplate: "[REDACTED_IP]"
        )

        // 7. IPv4 addresses with optional :port (4 decimal octets 0..255; preserves 2/3-part OS/app versions).
        output = replaceRegex(
            ipv4Regex,
            in: output,
            withTemplate: "[REDACTED_IP]"
        )

        return output
    }

    /// Exports a standalone redacted diagnostic log file (`vela-macos-diagnostics-<timestamp>.log`)
    /// containing system/app/display/signing headers and the merged rotated log tail.
    public func exportDiagnostics(
        to directory: URL? = nil,
        extraHeader: [(String, String)] = []
    ) throws -> URL {
        let targetDir = directory ?? logDirectory
        try FileManager.default.createDirectory(at: targetDir, withIntermediateDirectories: true)

        let logBody: String = writeQueue.sync {
            try? fileHandle?.synchronize()
            return mergedLogTailOnQueue()
        }

        let now = Date()
        let headerLines = buildDiagnosticHeader(generatedAt: now, extraHeader: extraHeader)
        let fullText = headerLines.joined(separator: "\n") + "\n\n=== Redacted Host Log ===\n" + logBody + (logBody.hasSuffix("\n") || logBody.isEmpty ? "" : "\n")

        let stamp = Self.formatExportFilenameTimestamp(now)
        let baseName = "vela-macos-diagnostics-\(stamp)"
        var destURL = targetDir.appendingPathComponent("\(baseName).log", isDirectory: false)
        var suffix = 1
        while FileManager.default.fileExists(atPath: destURL.path) {
            destURL = targetDir.appendingPathComponent("\(baseName)-\(suffix).log", isDirectory: false)
            suffix += 1
        }

        guard let data = fullText.data(using: .utf8) else {
            throw NSError(
                domain: "VelaDiagnosticLog",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "Failed to encode diagnostic log as UTF-8"]
            )
        }
        try data.write(to: destURL, options: .atomic)
        return destURL
    }

    // MARK: - Private Queue-Isolated Storage

    private func appendOnQueue(timestamp: Date, category: String, level: String, message: String) {
        let singleLineMsg = message
            .replacingOccurrences(of: "\r\n", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\r", with: " ")
        let redactedMsg = Self.redactSensitiveText(singleLineMsg)
        let tsText = Self.formatLogTimestamp(timestamp)
        let normalizedLevel = level.uppercased()
        let line = "\(tsText) [\(normalizedLevel)] [\(category)] \(redactedMsg)"

        ringBuffer.append(line)
        if ringBuffer.count > ringCapacity {
            ringBuffer.removeFirst(ringBuffer.count - ringCapacity)
        }

        appendLineToFileOnQueue(line + "\n")
    }

    private func appendLineToFileOnQueue(_ lineWithNewline: String) {
        guard let data = lineWithNewline.data(using: .utf8) else { return }
        let fm = FileManager.default

        if !fileInitialized {
            do {
                try fm.createDirectory(at: logDirectory, withIntermediateDirectories: true)
            } catch {
                return
            }
            if let attrs = try? fm.attributesOfItem(atPath: currentLogFileURL.path),
               let size = attrs[.size] as? NSNumber {
                currentFileBytes = size.intValue
            } else {
                currentFileBytes = 0
            }
            fileInitialized = true
        }

        if currentFileBytes > 0 && currentFileBytes + data.count > maxFileBytes {
            rotateLogFileOnQueue()
        }

        if fileHandle == nil {
            if !fm.fileExists(atPath: currentLogFileURL.path) {
                fm.createFile(atPath: currentLogFileURL.path, contents: nil)
                currentFileBytes = 0
            }
            do {
                let handle = try FileHandle(forWritingTo: currentLogFileURL)
                let endOffset = try handle.seekToEnd()
                currentFileBytes = Int(min(endOffset, UInt64(Int.max)))
                fileHandle = handle
            } catch {
                return
            }
        }

        do {
            try fileHandle?.write(contentsOf: data)
            currentFileBytes += data.count
        } catch {
            try? fileHandle?.close()
            fileHandle = nil
        }
    }

    private func rotateLogFileOnQueue() {
        try? fileHandle?.close()
        fileHandle = nil
        let fm = FileManager.default
        if fm.fileExists(atPath: previousLogFileURL.path) {
            try? fm.removeItem(at: previousLogFileURL)
        }
        if fm.fileExists(atPath: currentLogFileURL.path) {
            try? fm.moveItem(at: currentLogFileURL, to: previousLogFileURL)
        }
        fm.createFile(atPath: currentLogFileURL.path, contents: nil)
        currentFileBytes = 0
    }

    private func mergedLogTailOnQueue() -> String {
        var chunks: [String] = []
        if let prevData = try? Data(contentsOf: previousLogFileURL),
           let prevText = String(data: prevData, encoding: .utf8),
           !prevText.isEmpty {
            chunks.append(Self.redactSensitiveText(prevText))
        }
        if let curData = try? Data(contentsOf: currentLogFileURL),
           let curText = String(data: curData, encoding: .utf8),
           !curText.isEmpty {
            chunks.append(Self.redactSensitiveText(curText))
        }
        if !chunks.isEmpty {
            return chunks.joined(separator: chunks.first?.hasSuffix("\n") == true ? "" : "\n")
        }
        return ringBuffer.joined(separator: "\n")
    }

    // MARK: - Header Generation

    private func buildDiagnosticHeader(
        generatedAt: Date,
        extraHeader: [(String, String)]
    ) -> [String] {
        let appVersion = VelaUpdater.currentAppVersion()
        let appBuild = VelaUpdater.currentAppBuild()
        let osVersion = ProcessInfo.processInfo.operatingSystemVersionString
        let signingSummary = Self.formatSigningMode(VelaUpdater.inspectSigningMode(at: Bundle.main.bundleURL))
        let screenRecordingGranted = CGPreflightScreenCaptureAccess()
        let accessibilityGranted = AXIsProcessTrusted()
        let displayLines = Self.describeActiveDisplays()

        var lines: [String] = [
            "=== Vela macOS Diagnostics ===",
            "GeneratedAt: \(Self.formatLogTimestamp(generatedAt))",
            "AppVersion: \(appVersion) (build \(appBuild))",
            "macOSVersion: \(osVersion)",
            "SigningMode: \(signingSummary)",
            "Permissions: screenRecording=\(screenRecordingGranted) accessibility=\(accessibilityGranted)",
            "ActiveDisplays (\(displayLines.count)):",
        ]
        if displayLines.isEmpty {
            lines.append("  - (none)")
        } else {
            lines.append(contentsOf: displayLines.map { "  - \($0)" })
        }
        for (key, value) in extraHeader {
            let safeKey = key.replacingOccurrences(of: "\n", with: " ").trimmingCharacters(in: .whitespaces)
            let safeValue = Self.redactSensitiveText(
                value.replacingOccurrences(of: "\n", with: " ").trimmingCharacters(in: .whitespaces)
            )
            if !safeKey.isEmpty {
                lines.append("\(safeKey): \(safeValue)")
            }
        }
        return lines
    }

    private static func formatSigningMode(_ mode: VelaSigningModeSummary) -> String {
        switch mode {
        case .releaseSigned:
            return "releaseSigned"
        case let .localSigner(name):
            return "localSigner(\(redactSensitiveText(name)))"
        case .adHoc:
            return "adHoc"
        }
    }

    private static func describeActiveDisplays() -> [String] {
        var count: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else {
            return []
        }
        var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
        guard CGGetActiveDisplayList(count, &ids, &count) == .success else {
            return []
        }
        let mainID = CGMainDisplayID()
        return ids.prefix(Int(count)).map { did in
            let bounds = CGDisplayBounds(did)
            let mode = CGDisplayCopyDisplayMode(did)
            let pixW = mode?.pixelWidth ?? Int(CGDisplayPixelsWide(did))
            let pixH = mode?.pixelHeight ?? Int(CGDisplayPixelsHigh(did))
            let logW = mode?.width ?? Int(bounds.width)
            let scale: Int = (logW > 0 && pixW >= logW * 2) ? 2 : 1
            let builtin = CGDisplayIsBuiltin(did) != 0
            let isMain = (did == mainID)
            return String(
                format: "id=%u bounds=%.0f,%.0f %.0fx%.0f pixels=%dx%d scale=%dx builtin=%@ main=%@",
                did,
                bounds.origin.x,
                bounds.origin.y,
                bounds.size.width,
                bounds.size.height,
                pixW,
                pixH,
                scale,
                builtin ? "true" : "false",
                isMain ? "true" : "false"
            )
        }
    }

    // MARK: - Formatting & Compiled Redaction Regexes

    private static func formatLogTimestamp(_ date: Date) -> String {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(secondsFromGMT: 0)!
        let c = cal.dateComponents([.year, .month, .day, .hour, .minute, .second, .nanosecond], from: date)
        let ms = (c.nanosecond ?? 0) / 1_000_000
        return String(
            format: "%04d-%02d-%02dT%02d:%02d:%02d.%03dZ",
            c.year ?? 1970,
            c.month ?? 1,
            c.day ?? 1,
            c.hour ?? 0,
            c.minute ?? 0,
            c.second ?? 0,
            ms
        )
    }

    private static func formatExportFilenameTimestamp(_ date: Date) -> String {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(secondsFromGMT: 0)!
        let c = cal.dateComponents([.year, .month, .day, .hour, .minute, .second], from: date)
        return String(
            format: "%04d%02d%02d-%02d%02d%02d",
            c.year ?? 1970,
            c.month ?? 1,
            c.day ?? 1,
            c.hour ?? 0,
            c.minute ?? 0,
            c.second ?? 0
        )
    }

    private static func compileRegex(_ pattern: String, options: NSRegularExpression.Options = []) -> NSRegularExpression {
        // Patterns are compile-time constants covered by unit tests.
        try! NSRegularExpression(pattern: pattern, options: options)
    }

    private static func replaceRegex(
        _ regex: NSRegularExpression,
        in text: String,
        withTemplate template: String
    ) -> String {
        let range = NSRange(text.startIndex..<text.endIndex, in: text)
        return regex.stringByReplacingMatches(in: text, options: [], range: range, withTemplate: template)
    }

    private static let secretKeyValueRegex = compileRegex(
        #"(?<![A-Za-z0-9_])((?:pairing_?|access_?|auth_?|session_?|api_?|private_?)?(?:token|secret|key|password|passphrase))(\s*[:=]\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;)\]}]+)"#,
        options: [.caseInsensitive]
    )

    private static let jsonSecretKeyValueRegex = compileRegex(
        #"("(?:pairing_?|access_?|auth_?|session_?|api_?|private_?)?(?:token|secret|key|password|passphrase)")(\s*:\s*)"[^"\r\n]*""#,
        options: [.caseInsensitive]
    )

    private static let pairingUriParamRegex = compileRegex(
        #"(vela://[^\s]*?[?&](?:t|token|secret|key)=)([^&\s]+)"#,
        options: [.caseInsensitive]
    )

    private static let bearerTokenRegex = compileRegex(
        #"(\bBearer\s+)([A-Za-z0-9._~+/=-]{6,})"#,
        options: [.caseInsensitive]
    )

    private static let bracketedIPv6Regex = compileRegex(
        #"\[(?:[0-9A-Fa-f]{0,4}:){2,7}[0-9A-Fa-f]{0,4}(?:%[A-Za-z0-9._-]+)?\](?::\d{1,5})?"#
    )

    private static let compressedIPv6Regex = compileRegex(
        #"(?<![A-Za-z0-9_:])(?:[0-9A-Fa-f]{1,4}:){1,6}:(?:[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,5})?(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9_:])|(?<![A-Za-z0-9_:])::[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,6}(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9_:])"#
    )

    private static let fullIPv6Regex = compileRegex(
        #"(?<![A-Za-z0-9_:])(?:[0-9A-Fa-f]{1,4}:){3,7}[0-9A-Fa-f]{1,4}(?:%[A-Za-z0-9._-]+)?(?![A-Za-z0-9_:])"#
    )

    private static let ipv4Regex = compileRegex(
        #"(?<![0-9.])(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)(?::\d{1,5})?(?![0-9.])"#
    )
}
