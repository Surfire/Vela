import AppKit
import Combine
import CoreGraphics
import CryptoKit
import CVelaCore
import Darwin
import Foundation
import Security

// MARK: - SemVer 2.0

/// Strict SemVer 2.0 version model (`0.1.0-rc.1 < 0.1.0-rc.2 < 0.1.0`).
public struct VelaSemVer: Equatable, Comparable, Sendable, CustomStringConvertible {
    public enum PreIdentifier: Equatable, Comparable, Sendable {
        case numeric(UInt64)
        case alphanumeric(String)

        public static func < (lhs: PreIdentifier, rhs: PreIdentifier) -> Bool {
            switch (lhs, rhs) {
            case let (.numeric(a), .numeric(b)):
                return a < b
            case (.numeric, .alphanumeric):
                return true
            case (.alphanumeric, .numeric):
                return false
            case let (.alphanumeric(a), .alphanumeric(b)):
                return a.utf8.lexicographicallyPrecedes(b.utf8)
            }
        }
    }

    public let major: UInt64
    public let minor: UInt64
    public let patch: UInt64
    public let pre: [PreIdentifier]

    public var isPrerelease: Bool { !pre.isEmpty }

    public var description: String {
        let core = "\(major).\(minor).\(patch)"
        guard !pre.isEmpty else { return core }
        let suffix = pre.map { item -> String in
            switch item {
            case let .numeric(n): return String(n)
            case let .alphanumeric(s): return s
            }
        }.joined(separator: ".")
        return "\(core)-\(suffix)"
    }

    public static func parse(_ raw: String) -> VelaSemVer? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        // Strip at most ONE leading `v` or `V` (reject `vv1.0.0`), matching `core/vela-domain`.
        let normalized: Substring
        if trimmed.hasPrefix("v") || trimmed.hasPrefix("V") {
            normalized = trimmed.dropFirst()
        } else {
            normalized = trimmed[...]
        }
        guard !normalized.isEmpty else { return nil }
        let withoutBuild: Substring
        if let plus = normalized.firstIndex(of: "+") {
            let buildRaw = normalized[normalized.index(after: plus)...]
            guard isValidIdentifierSequence(buildRaw) else { return nil }
            withoutBuild = normalized[..<plus]
        } else {
            withoutBuild = normalized
        }

        let coreRaw: Substring
        let preRaw: Substring?
        if let dash = withoutBuild.firstIndex(of: "-") {
            coreRaw = withoutBuild[..<dash]
            preRaw = withoutBuild[withoutBuild.index(after: dash)...]
        } else {
            coreRaw = withoutBuild
            preRaw = nil
        }

        let coreParts = coreRaw.split(separator: ".", omittingEmptySubsequences: false)
        guard coreParts.count == 3,
              let major = parseNumericComponent(coreParts[0]),
              let minor = parseNumericComponent(coreParts[1]),
              let patch = parseNumericComponent(coreParts[2]) else {
            return nil
        }

        var parsedPre: [PreIdentifier] = []
        if let preRaw {
            guard !preRaw.isEmpty else { return nil }
            for segment in preRaw.split(separator: ".", omittingEmptySubsequences: false) {
                guard isValidIdentifierSegment(segment) else { return nil }
                if segment.utf8.allSatisfy(isAsciiDigit) {
                    guard let value = parseNumericComponent(segment) else { return nil }
                    parsedPre.append(.numeric(value))
                } else {
                    parsedPre.append(.alphanumeric(String(segment)))
                }
            }
        }

        return VelaSemVer(major: major, minor: minor, patch: patch, pre: parsedPre)
    }

    public static func < (lhs: VelaSemVer, rhs: VelaSemVer) -> Bool {
        if (lhs.major, lhs.minor, lhs.patch) != (rhs.major, rhs.minor, rhs.patch) {
            return (lhs.major, lhs.minor, lhs.patch) < (rhs.major, rhs.minor, rhs.patch)
        }
        if lhs.pre.isEmpty != rhs.pre.isEmpty {
            return !lhs.pre.isEmpty
        }
        for (a, b) in zip(lhs.pre, rhs.pre) where a != b {
            return a < b
        }
        return lhs.pre.count < rhs.pre.count
    }

    private static func isAsciiDigit(_ byte: UInt8) -> Bool {
        byte >= 0x30 && byte <= 0x39
    }

    private static func isValidIdentifierChar(_ byte: UInt8) -> Bool {
        isAsciiDigit(byte)
            || (byte >= 0x41 && byte <= 0x5A)
            || (byte >= 0x61 && byte <= 0x7A)
            || byte == 0x2D
    }

    private static func isValidIdentifierSegment(_ segment: Substring) -> Bool {
        !segment.isEmpty && segment.utf8.allSatisfy(isValidIdentifierChar)
    }

    private static func isValidIdentifierSequence(_ raw: Substring) -> Bool {
        guard !raw.isEmpty else { return false }
        return raw.split(separator: ".", omittingEmptySubsequences: false).allSatisfy(isValidIdentifierSegment)
    }

    private static func parseNumericComponent(_ raw: Substring) -> UInt64? {
        guard !raw.isEmpty, raw.utf8.allSatisfy(isAsciiDigit) else { return nil }
        guard raw == "0" || !raw.hasPrefix("0") else { return nil }
        return UInt64(raw)
    }
}

// MARK: - Channel & Manifest Models

public enum VelaUpdateChannel: String, CaseIterable, Codable, Sendable, Identifiable {
    case stable
    case prerelease

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .stable: return VelaCoreL10n.string("updater.channel.stable")
        case .prerelease: return VelaCoreL10n.string("updater.channel.prerelease")
        }
    }
}

public struct VelaReleaseManifest: Decodable, Equatable, Sendable {
    public let version: String
    public let build: String
    public let url: URL
    public let sha256: String
    public let notes: String
    public let minMacos: String?
    /// Lowercase hex Ed25519 public key that verified this manifest via `VelaUpdater.parseAndCompareManifest`.
    /// Never decoded from untrusted JSON; `nil` for manually constructed or unverified manifests.
    public internal(set) var verifiedPublicKeyHex: String?

    public var isEd25519Verified: Bool {
        guard let key = verifiedPublicKeyHex else { return false }
        return !key.isEmpty
    }

    public func isEd25519Verified(by publicKeyHex: String) -> Bool {
        let expected = publicKeyHex.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !expected.isEmpty, let actual = verifiedPublicKeyHex?.lowercased() else { return false }
        return actual == expected
    }

    private enum CodingKeys: String, CodingKey {
        case version
        case build
        case url
        case sha256
        case notes
        case minMacos
        case minMacosSnake = "min_macos"
        case minOs = "min_os"
    }

    public init(
        version: String,
        build: String,
        url: URL,
        sha256: String,
        notes: String,
        minMacos: String? = nil
    ) {
        self.version = version
        self.build = build
        self.url = url
        self.sha256 = sha256
        self.notes = notes
        self.minMacos = minMacos
        self.verifiedPublicKeyHex = nil
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        version = try container.decode(String.self, forKey: .version)
        if let buildStr = try? container.decode(String.self, forKey: .build) {
            build = buildStr
        } else if let buildInt = try? container.decode(UInt64.self, forKey: .build) {
            build = String(buildInt)
        } else {
            build = "0"
        }
        url = try container.decode(URL.self, forKey: .url)
        sha256 = try container.decode(String.self, forKey: .sha256)
        notes = (try? container.decode(String.self, forKey: .notes)) ?? ""
        minMacos = (try? container.decodeIfPresent(String.self, forKey: .minMacos))
            ?? (try? container.decodeIfPresent(String.self, forKey: .minMacosSnake))
            ?? (try? container.decodeIfPresent(String.self, forKey: .minOs))
        verifiedPublicKeyHex = nil
    }
}

public struct VelaUpdateCheckResult: Equatable, Sendable {
    public let release: VelaReleaseManifest?
    public let installableInPlace: Bool
    public let isAdHocBuild: Bool

    public init(release: VelaReleaseManifest?, installableInPlace: Bool, isAdHocBuild: Bool) {
        self.release = release
        self.installableInPlace = installableInPlace
        self.isAdHocBuild = isAdHocBuild
    }
}

public struct VelaUpdateError: LocalizedError, Sendable {
    public let errorDescription: String?
    public let isSecurityFailure: Bool
    public let isSlowSource: Bool
    public init(_ message: String, isSecurityFailure: Bool = false, isSlowSource: Bool = false) {
        self.errorDescription = message
        self.isSecurityFailure = isSecurityFailure
        self.isSlowSource = isSlowSource
    }
}

public struct VelaDownloadProgress: Equatable, Sendable {
    public let fraction: Double?
    public let downloadedBytes: Int64
    public let totalBytes: Int64
    public let bytesPerSecond: Int64
    public let sourceId: String
    public let sourceLabel: String

    public init(
        fraction: Double?,
        downloadedBytes: Int64,
        totalBytes: Int64,
        bytesPerSecond: Int64,
        sourceId: String,
        sourceLabel: String
    ) {
        self.fraction = fraction
        self.downloadedBytes = downloadedBytes
        self.totalBytes = totalBytes
        self.bytesPerSecond = bytesPerSecond
        self.sourceId = sourceId
        self.sourceLabel = sourceLabel
    }

    public func formatStatusLine() -> String {
        if sourceLabel.isEmpty {
            return VelaCoreL10n.string("updater.download.selecting_mirror")
        }
        var parts = [sourceLabel]
        if bytesPerSecond > 0 {
            parts.append(VelaUpdater.formatTransferSpeed(bytesPerSecond))
        } else if downloadedBytes == 0 {
            parts.append(VelaCoreL10n.string("updater.download.connecting"))
        }
        if totalBytes > 0 {
            let pct = Int(min(100, max(0, (Double(downloadedBytes) / Double(totalBytes)) * 100.0)))
            parts.append("\(pct)%")
        }
        return parts.joined(separator: " · ")
    }
}

private final class NativeUpdaterWatchdogBox: @unchecked Sendable {
    let handle: OpaquePointer?

    init(minBytesPerSec: UInt64, graceMs: UInt64, stallWindowMs: UInt64, startedAtMs: UInt64) {
        let h = vela_updater_watchdog_new(minBytesPerSec, graceMs, stallWindowMs)
        self.handle = h
        if let h {
            _ = vela_updater_watchdog_step(h, startedAtMs, 0)
        }
    }

    deinit {
        if let handle {
            vela_updater_watchdog_free(handle)
        }
    }
}

public struct VelaDownloadSpeedWatchdog: Sendable {
    public let startedAt: Double
    public let minThroughputBytesPerSec: Int64
    public let warmupSeconds: Double
    public let stallTimeoutSeconds: Double
    public let windowResetSeconds: Double
    public let enforceMinThroughput: Bool

    private let nativeBox: NativeUpdaterWatchdogBox
    private var lastByteAt: Double
    private var windowStartAt: Double
    private var windowBytes: Int64 = 0
    private var totalBytes: Int64 = 0

    public init(
        startedAt: Double,
        minThroughputBytesPerSec: Int64 = VelaUpdater.minDownloadBytesPerSec,
        warmupSeconds: Double = VelaUpdater.speedWarmupSeconds,
        stallTimeoutSeconds: Double = VelaUpdater.stallTimeoutSeconds,
        windowResetSeconds: Double = VelaUpdater.speedWindowSeconds,
        enforceMinThroughput: Bool = true
    ) {
        self.startedAt = startedAt
        self.minThroughputBytesPerSec = minThroughputBytesPerSec
        self.warmupSeconds = warmupSeconds
        self.stallTimeoutSeconds = stallTimeoutSeconds
        self.windowResetSeconds = windowResetSeconds
        self.enforceMinThroughput = enforceMinThroughput
        self.lastByteAt = startedAt
        self.windowStartAt = startedAt
        let effectiveMinBps: UInt64 = enforceMinThroughput ? UInt64(max(0, minThroughputBytesPerSec)) : 0
        let graceMs = UInt64(max(0.0, (warmupSeconds * 1000.0).rounded()))
        let stallMs = UInt64(max(0.0, (stallTimeoutSeconds * 1000.0).rounded()))
        let startMs = UInt64(max(0.0, (startedAt * 1000.0).rounded()))
        self.nativeBox = NativeUpdaterWatchdogBox(
            minBytesPerSec: effectiveMinBps,
            graceMs: graceMs,
            stallWindowMs: stallMs,
            startedAtMs: startMs
        )
    }

    public mutating func onChunk(now: Double, bytesRead: Int) -> String? {
        if bytesRead > 0 {
            lastByteAt = now
            totalBytes += Int64(bytesRead)
            windowBytes += Int64(bytesRead)
        }
        return evaluate(now: now)
    }

    public mutating func evaluate(now: Double) -> String? {
        let nowMs = UInt64(max(0.0, (now * 1000.0).rounded()))
        if let handle = nativeBox.handle {
            let action = vela_updater_watchdog_step(handle, nowMs, UInt64(max(0, totalBytes)))
            if action == VELA_WATCHDOG_STALL_ABORT {
                if max(0.0, now - lastByteAt) >= stallTimeoutSeconds {
                    return VelaCoreL10n.format("updater.download.stalled_format", Int(stallTimeoutSeconds))
                }
                return VelaCoreL10n.format("updater.download.too_slow_format", VelaUpdater.formatTransferSpeed(currentBytesPerSecond(now: now)))
            }
            slideDisplayWindowIfNeeded(now: now)
            return nil
        }
        let stalled = max(0.0, now - lastByteAt)
        if stalled >= stallTimeoutSeconds {
            return VelaCoreL10n.format("updater.download.stalled_format", Int(stallTimeoutSeconds))
        }
        guard enforceMinThroughput else { return nil }
        let elapsedTotal = max(0.0, now - startedAt)
        guard elapsedTotal >= warmupSeconds else { return nil }
        let windowElapsed = max(0.001, now - windowStartAt)
        if windowElapsed >= warmupSeconds {
            let rate = Int64(Double(windowBytes) / windowElapsed)
            if rate < minThroughputBytesPerSec {
                return VelaCoreL10n.format("updater.download.too_slow_format", VelaUpdater.formatTransferSpeed(rate))
            }
            if windowElapsed >= windowResetSeconds {
                let halfWarmup = warmupSeconds * 0.5
                windowStartAt = now - halfWarmup
                windowBytes = Int64(Double(rate) * halfWarmup)
            }
        }
        return nil
    }

    private mutating func slideDisplayWindowIfNeeded(now: Double) {
        let windowElapsed = max(0.001, now - windowStartAt)
        if windowElapsed >= windowResetSeconds {
            let rate = Double(windowBytes) / windowElapsed
            let halfWarmup = warmupSeconds * 0.5
            windowStartAt = now - halfWarmup
            windowBytes = Int64(rate * halfWarmup)
        }
    }

    public func currentBytesPerSecond(now: Double) -> Int64 {
        let windowElapsed = now - windowStartAt
        if windowBytes > 0 && windowElapsed >= 0.3 {
            return Int64(Double(windowBytes) / windowElapsed)
        }
        let totalElapsed = now - startedAt
        if totalBytes > 0 && totalElapsed >= 0.3 {
            return Int64(Double(totalBytes) / totalElapsed)
        }
        return 0
    }
}

public struct VelaDownloadCandidate: Equatable, Sendable {
    public let id: String
    public let label: String
    public let url: URL
    public let isDirect: Bool
    public let mirrorPrefix: String?

    public init(id: String, label: String, url: URL, isDirect: Bool, mirrorPrefix: String?) {
        self.id = id
        self.label = label
        self.url = url
        self.isDirect = isDirect
        self.mirrorPrefix = mirrorPrefix
    }
}

public struct VelaProbeScore: Equatable, Sendable {
    public let candidateId: String
    public let bytesPerSecond: Int64
    public let elapsedSeconds: Double

    public init(candidateId: String, bytesPerSecond: Int64, elapsedSeconds: Double) {
        self.candidateId = candidateId
        self.bytesPerSecond = bytesPerSecond
        self.elapsedSeconds = elapsedSeconds
    }
}

public enum VelaSigningModeSummary: Equatable, Sendable {
    case releaseSigned
    case localSigner(String)
    case adHoc
}

// MARK: - Transport Guard

private final class VelaPinnedRedirectDelegate: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    private let validator: @Sendable (URL) -> Bool
    private let stateLock = NSLock()
    private var _didRejectRedirect = false

    var didRejectRedirect: Bool {
        stateLock.withLock { _didRejectRedirect }
    }

    init(validator: @escaping @Sendable (URL) -> Bool) {
        self.validator = validator
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        let allowed = request.url.map(validator) == true
        if !allowed {
            stateLock.withLock { _didRejectRedirect = true }
        }
        completionHandler(allowed ? request : nil)
    }
}

private final class VelaUpdateTransport: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func allows(_ url: URL) -> Bool {
        VelaUpdater.isAllowedMetadataURL(url)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(request.url.map(allows) == true ? request : nil)
    }
}

public enum VelaAutoUpdateDecision: Equatable, Sendable {
    case skipUpToDate
    case skipDisabled
    case skipNotInstallable
    case skipParentNotWritable
    case waitForIdle
    case installNow
}

// MARK: - Updater Core

public final class VelaUpdater: Sendable {
    public static let defaultVersion = "0.9.0"
    public static let defaultBuild = "70"
    public static let autoUpdateMinIdleSeconds: TimeInterval = 60
    public static let backgroundPollInterval: TimeInterval = 6 * 60 * 60
    public static let pendingIdleRecheckInterval: TimeInterval = 30
    public static let bundleIdentifier = "app.vela.host"
    public static let localSignerCommonName = "Vela Local Code Signing"
    public static let localSignerCommonNames: Set<String> = [
        "Vela Local Code Signing",
    ]
    public static let manifestAssetName = "vela-update-macos.json"
    private static let rawStableFeedURLString =
        "https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-stable.json"
    public static let allowedCDNHosts: Set<String> = [
        "fastly.jsdelivr.net",
        "gcore.jsdelivr.net",
        "cdn.jsdelivr.net",
    ]
    /// Ordered jsDelivr CDN feed bases planned by shared Rust `vela_updater_plan_urls`.
    public static var updateFeedCDNBases: [String] {
        let suffix = "macos-stable.json"
        if let planned = planFeedURLs(channel: .stable, mirrorPrefixesJSON: "[]") {
            let bases = planned.compactMap { urlStr -> String? in
                guard urlStr.hasSuffix(suffix),
                      let url = URL(string: urlStr),
                      let host = url.host?.lowercased(),
                      allowedCDNHosts.contains(host) else {
                    return nil
                }
                return String(urlStr.dropLast(suffix.count))
            }
            if !bases.isEmpty { return bases }
        }
        return [
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/",
            "https://cdn.jsdelivr.net/gh/Surfire/Vela@update-feed/",
        ]
    }
    /// Default HTTPS GitHub mirror prefixes planned by shared Rust `vela_updater_plan_urls`.
    public static var defaultGitHubMirrorPrefixes: [String] {
        if let planned = planFeedURLs(channel: .stable, mirrorPrefixesJSON: nil) {
            let suffix = rawStableFeedURLString
            let prefixes = planned.compactMap { urlStr -> String? in
                guard urlStr.count > suffix.count, urlStr.hasSuffix(suffix) else { return nil }
                return String(urlStr.dropLast(suffix.count))
            }
            if !prefixes.isEmpty { return prefixes }
        }
        return [
            "https://gh-proxy.org/",
            "https://ghfast.top/",
            "https://gh-proxy.com/",
            "https://hk.gh-proxy.com/",
        ]
    }
    /// Embedded 32-byte Ed25519 release signing public key (lowercase hex).
    /// All CDN/mirror manifests and `mirrors.json` MUST verify against this key (fail-closed)
    /// via `core/vela-domain`'s `vela_updater_verify_manifest` / `vela_domain_verify_manifest_ed25519`.
    public static let pinnedManifestPublicKeyHex: String =
        "08c28947ff13c66ff4e6b6569df6786edb7ce1e1d435783c995aaf81607a8002"
    public static let stableFeedURL = URL(string: "https://github.com/Surfire/Vela/releases/latest/download/vela-update-macos.json")!
    public static let releasesAPIURL = URL(string: "https://api.github.com/repos/Surfire/Vela/releases?per_page=10")!
    public static let repositoryURL = URL(string: "https://github.com/Surfire/Vela")!
    public static let licenseURL = URL(string: "https://github.com/Surfire/Vela/blob/main/LICENSE")!

    // MARK: - Shared Rust `vela-domain::updater` FFI Bridges

    /// Plans ordered, origin-pinned HTTPS update-feed URLs via shared Rust `vela_updater_plan_urls`.
    public static func planFeedURLs(
        channel: VelaUpdateChannel,
        mirrorPrefixesJSON: String? = nil
    ) -> [String]? {
        var outBuf = [CChar](repeating: 0, count: 16_384)
        let written: Int = channel.rawValue.withCString { chPtr in
            "macos".withCString { platPtr in
                let call: (UnsafePointer<CChar>?) -> Int = { mirrorsPtr in
                    outBuf.withUnsafeMutableBufferPointer { buf in
                        vela_updater_plan_urls(chPtr, platPtr, mirrorsPtr, buf.baseAddress, buf.count)
                    }
                }
                if let mirrorPrefixesJSON {
                    return mirrorPrefixesJSON.withCString(call)
                }
                return call(nil)
            }
        }
        guard written > 0, written < outBuf.count else { return nil }
        let bytes = outBuf.prefix(written).map { UInt8(bitPattern: $0) }
        return try? JSONDecoder().decode([String].self, from: Data(bytes))
    }

    /// Validates a download URL (or mirror redirect hop) via shared Rust `vela_updater_validate_url`.
    public static func validateDownloadURLNative(
        _ urlString: String,
        allowedMirrorsJSON: String? = nil
    ) -> Bool {
        urlString.withCString { urlPtr in
            if let allowedMirrorsJSON {
                return allowedMirrorsJSON.withCString { mirrorsPtr in
                    vela_updater_validate_url(urlPtr, mirrorsPtr)
                }
            }
            return vela_updater_validate_url(urlPtr, nil)
        }
    }

    /// Verifies detached Ed25519 signature + schema + SemVer + SHA-256 + URL allowlist via shared
    /// Rust `vela_updater_verify_manifest`, returning a normalized verified `VelaReleaseManifest`.
    public static func verifyManifestNative(
        _ manifestJSON: String,
        signature: String,
        expectedChannel: String = "prerelease"
    ) -> VelaReleaseManifest? {
        var outBuf = [CChar](repeating: 0, count: 65_536)
        let written: Int = manifestJSON.withCString { manPtr in
            signature.withCString { sigPtr in
                expectedChannel.withCString { chPtr in
                    "macos".withCString { platPtr in
                        outBuf.withUnsafeMutableBufferPointer { buf in
                            vela_updater_verify_manifest(
                                manPtr,
                                sigPtr,
                                chPtr,
                                platPtr,
                                buf.baseAddress,
                                buf.count
                            )
                        }
                    }
                }
            }
        }
        guard written > 0, written < outBuf.count else { return nil }
        let bytes = outBuf.prefix(written).map { UInt8(bitPattern: $0) }
        guard var manifest = try? JSONDecoder().decode(VelaReleaseManifest.self, from: Data(bytes)) else {
            return nil
        }
        manifest.verifiedPublicKeyHex = pinnedManifestPublicKeyHex.lowercased()
        return manifest
    }

    private static func encodeJSONStringArray(_ values: [String]) -> String? {
        guard let data = try? JSONEncoder().encode(values) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    private static func isValidSHA256Hex(_ raw: String) -> Bool {
        guard raw.count == 64 else { return false }
        return raw.utf8.allSatisfy { b in
            (b >= 0x30 && b <= 0x39)
                || (b >= 0x41 && b <= 0x46)
                || (b >= 0x61 && b <= 0x66)
        }
    }

    /// Rejects percent-encoded path/host characters, backslashes, control characters, and dot-segments
    /// (`..`, `.`) so RFC 3986 path normalization on servers/CDNs can never escape pinned prefixes.
    private static func hasUnsafePathOrHostEncoding(_ url: URL) -> Bool {
        let raw = url.absoluteString
        if raw.contains("\\") || raw.unicodeScalars.contains(where: { $0.value <= 0x20 || $0.value == 0x7F }) {
            return true
        }
        guard let comps = URLComponents(url: url, resolvingAgainstBaseURL: true) else {
            return true
        }
        if comps.percentEncodedHost?.contains("%") == true {
            return true
        }
        let encodedPath = comps.percentEncodedPath
        if encodedPath.contains("%") || url.path.contains("%") {
            return true
        }
        if encodedPath.split(separator: "/").contains(where: { $0 == ".." || $0 == "." }) {
            return true
        }
        if url.path.split(separator: "/").contains(where: { $0 == ".." || $0 == "." }) {
            return true
        }
        return false
    }

    /// Validates that a release download URL uses HTTPS without embedded credentials and targets
    /// the strict pinned GitHub release allowlist via shared Rust `vela_updater_validate_url`.
    public static func isAllowedDownloadURL(_ url: URL) -> Bool {
        validateDownloadURLNative(url.absoluteString, allowedMirrorsJSON: nil)
    }

    /// Validates that a metadata/API request URL uses HTTPS without credentials and targets
    /// `github.com` (strictly pinned to `/Surfire/Vela/releases/`), `api.github.com` (strictly
    /// pinned to `/repos/Surfire/Vela/`), `objects.githubusercontent.com`, or
    /// `release-assets.githubusercontent.com`.
    public static func isAllowedMetadataURL(_ url: URL) -> Bool {
        if isAllowedDownloadURL(url) {
            return true
        }
        guard url.scheme?.lowercased() == "https",
              url.user == nil,
              url.password == nil,
              url.port == nil || url.port == 443,
              let host = url.host?.lowercased(),
              host == "api.github.com",
              !hasUnsafePathOrHostEncoding(url),
              let comps = URLComponents(url: url, resolvingAgainstBaseURL: true) else {
            return false
        }
        let prefix = "/repos/surfire/vela/"
        let encodedLower = comps.percentEncodedPath.lowercased()
        let standardizedLower = url.standardized.path.lowercased()
        return encodedLower.hasPrefix(prefix)
            && encodedLower.count > prefix.count
            && standardizedLower.hasPrefix(prefix)
            && standardizedLower.count > prefix.count
    }

    /// Validates that `url` points strictly to a file inside Vela's signed `update-feed` branch
    /// on `raw.githubusercontent.com` (rejecting bare prefix URLs with no filename).
    public static func isPinnedRawUpdateFeedURL(_ url: URL) -> Bool {
        guard url.scheme?.lowercased() == "https",
              url.user == nil,
              url.password == nil,
              url.port == nil || url.port == 443,
              let host = url.host?.lowercased(),
              host == "raw.githubusercontent.com",
              !hasUnsafePathOrHostEncoding(url),
              let comps = URLComponents(url: url, resolvingAgainstBaseURL: true) else {
            return false
        }
        let prefix = "/surfire/vela/update-feed/"
        let encodedLower = comps.percentEncodedPath.lowercased()
        let standardizedLower = url.standardized.path.lowercased()
        return encodedLower.hasPrefix(prefix)
            && encodedLower.count > prefix.count
            && standardizedLower.hasPrefix(prefix)
            && standardizedLower.count > prefix.count
    }

    /// Validates that `url` points strictly to a file inside Vela's signed `update-feed` branch
    /// on an allowlisted jsDelivr CDN (rejecting bare prefix URLs with no filename).
    public static func isAllowedCDNFeedURL(_ url: URL) -> Bool {
        guard url.scheme?.lowercased() == "https",
              url.user == nil,
              url.password == nil,
              url.port == nil || url.port == 443,
              let host = url.host?.lowercased(),
              allowedCDNHosts.contains(host),
              !hasUnsafePathOrHostEncoding(url),
              let comps = URLComponents(url: url, resolvingAgainstBaseURL: true) else {
            return false
        }
        let prefix = "/gh/surfire/vela@update-feed/"
        let encodedLower = comps.percentEncodedPath.lowercased()
        let standardizedLower = url.standardized.path.lowercased()
        return encodedLower.hasPrefix(prefix)
            && encodedLower.count > prefix.count
            && standardizedLower.hasPrefix(prefix)
            && standardizedLower.count > prefix.count
    }

    /// Validates and normalizes an HTTPS GitHub mirror prefix (e.g. `https://gh-proxy.org/`)
    /// directly via shared Rust `vela_updater_plan_urls` (`core/vela-domain`), ensuring single-source
    /// SSRF / IP / RFC 1123 / traversal enforcement across macOS, Windows, and Android.
    public static func validateMirrorPrefix(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let mirrorsJSON = encodeJSONStringArray([trimmed]),
              let planned = planFeedURLs(channel: .stable, mirrorPrefixesJSON: mirrorsJSON),
              let mirrored = planned.last,
              mirrored.count > rawStableFeedURLString.count,
              mirrored.hasSuffix(rawStableFeedURLString) else {
            return nil
        }
        return String(mirrored.dropLast(rawStableFeedURLString.count))
    }

    /// Parses and validates a signed `mirrors.json` document into normalized HTTPS mirror prefixes.
    public static func parseMirrorsManifest(_ data: Data) -> [String]? {
        struct MirrorsDoc: Decodable {
            let version: Int
            let github_mirrors: [String]
        }
        guard let doc = try? JSONDecoder().decode(MirrorsDoc.self, from: data),
              doc.version >= 1 else {
            return nil
        }
        var out: [String] = []
        for raw in doc.github_mirrors.prefix(16) {
            if let valid = validateMirrorPrefix(raw), !out.contains(valid) {
                out.append(valid)
            }
        }
        return out.isEmpty ? nil : out
    }

    /// Builds a mirrored URL for an official `https://github.com/Surfire/Vela/releases/...`
    /// or `https://raw.githubusercontent.com/Surfire/Vela/update-feed/...` URL.
    public static func applyGitHubMirrorPrefix(_ mirrorPrefix: String, to releaseURL: URL) -> URL? {
        guard let normalized = validateMirrorPrefix(mirrorPrefix),
              isPinnedOfficialReleaseURL(releaseURL) || isPinnedRawUpdateFeedURL(releaseURL) else {
            return nil
        }
        return URL(string: "\(normalized)\(releaseURL.absoluteString)")
    }

    /// Validates a mirror request or redirect hop via shared Rust `vela_updater_validate_url`
    /// (plus pinned raw `update-feed` support when `allowRawFeed == true`).
    public static func isAllowedMirrorURL(
        _ url: URL,
        mirrorHost: String,
        allowRawFeed: Bool = true
    ) -> Bool {
        let trimmedHost = mirrorHost.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard let normalizedPrefix = validateMirrorPrefix("https://\(trimmedHost)/"),
              let mirrorsJSON = encodeJSONStringArray([normalizedPrefix]) else {
            return false
        }
        if validateDownloadURLNative(url.absoluteString, allowedMirrorsJSON: mirrorsJSON) {
            return true
        }
        guard allowRawFeed else { return false }
        if isPinnedRawUpdateFeedURL(url) {
            return true
        }
        guard url.scheme?.lowercased() == "https",
              url.user == nil,
              url.password == nil,
              url.port == nil || url.port == 443,
              let host = url.host?.lowercased(),
              host == trimmedHost,
              !hasUnsafePathOrHostEncoding(url),
              let comps = URLComponents(url: url, resolvingAgainstBaseURL: true) else {
            return false
        }
        let rawPath = comps.percentEncodedPath
        guard let schemeRange = rawPath.range(of: "://") else { return false }
        let beforeScheme = rawPath[..<schemeRange.lowerBound]
        guard beforeScheme.lowercased().hasSuffix("/https"),
              !beforeScheme.dropLast(5).contains("://") else {
            return false
        }
        let upstreamStart = rawPath.index(schemeRange.lowerBound, offsetBy: -5)
        let upstreamString = String(rawPath[upstreamStart...])
        guard !upstreamString.dropFirst("https://".count).contains("://"),
              let upstreamURL = URL(string: upstreamString) else {
            return false
        }
        return isPinnedRawUpdateFeedURL(upstreamURL)
    }

    /// Strict pinned check for community / local-signer in-place updates so they only
    /// accept archives hosted under the official `Surfire/Vela` GitHub Releases path.
    public static func isPinnedOfficialReleaseURL(_ url: URL) -> Bool {
        guard isAllowedDownloadURL(url),
              let host = url.host?.lowercased(),
              host == "github.com",
              !hasUnsafePathOrHostEncoding(url),
              let comps = URLComponents(url: url, resolvingAgainstBaseURL: true) else {
            return false
        }
        let prefix = "/surfire/vela/releases/"
        let encodedLower = comps.percentEncodedPath.lowercased()
        let standardizedLower = url.standardized.path.lowercased()
        return encodedLower.hasPrefix(prefix)
            && encodedLower.count > prefix.count
            && standardizedLower.hasPrefix(prefix)
            && standardizedLower.count > prefix.count
    }

    /// Enforces official pinned release URL AND verified Ed25519 manifest provenance
    /// before `.localSigner` mode will re-sign a downloaded bundle with the trusted TCC certificate.
    public static func validateLocalSignerReleaseProvenance(
        _ release: VelaReleaseManifest,
        requiredPublicKeyHex: String = pinnedManifestPublicKeyHex
    ) throws {
        guard isPinnedOfficialReleaseURL(release.url) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.local_signing_github_only"), isSecurityFailure: true)
        }
        guard release.isEd25519Verified(by: requiredPublicKeyHex) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.local_signing_ed25519_required"), isSecurityFailure: true)
        }
    }

    /// Returns `true` when `commonName` matches Vela's persistent local code-signing identity.
    public static func isLocalSignerCommonName(_ commonName: String?) -> Bool {
        guard let name = commonName?.trimmingCharacters(in: .whitespacesAndNewlines),
              !name.isEmpty else {
            return false
        }
        return localSignerCommonNames.contains(name)
    }

    internal enum SigningMode: @unchecked Sendable {
        case releaseSigned(requirement: SecRequirement, bundleId: String?)
        case localSigner(requirement: SecRequirement, bundleId: String?, signerName: String)
        case adHoc
    }

    internal typealias ByteFetcher = @Sendable (
        _ url: URL,
        _ limit: Int,
        _ headers: [String: String],
        _ validator: @escaping @Sendable (URL) -> Bool
    ) async throws -> Data

    private static let manifestByteLimit = 256 * 1024
    private static let mirrorsByteLimit = 64 * 1024
    private static let signatureByteLimit = 1024
    private static let releasesByteLimit = 1024 * 1024
    public static let directProbeTimeout: TimeInterval = 5.0
    public static let cdnProbeTimeout: TimeInterval = 6.0
    public static let probeRangeTimeout: TimeInterval = 3.5
    public static let probeCollectGraceSeconds: TimeInterval = 0.9
    public static let probeRangeBytes: Int = 65_536
    public static let downloadRequestTimeout: TimeInterval = 8.0
    public static let minDownloadBytesPerSec: Int64 = 100 * 1024
    public static let speedWarmupSeconds: Double = 4.5
    public static let stallTimeoutSeconds: Double = 6.5
    public static let speedWindowSeconds: Double = 8.0
    private static let mirrorCacheTTLSeconds: TimeInterval = 300
    private static let chinaTimeZones: Set<String> = [
        "Asia/Shanghai",
        "Asia/Chongqing",
        "Asia/Harbin",
        "Asia/Urumqi",
    ]
    private static let validationFlags = SecCSFlags(
        rawValue: kSecCSCheckAllArchitectures | kSecCSCheckNestedCode | kSecCSStrictValidate
    )

    private final class RouteStateBox: @unchecked Sendable {
        private let lock = NSLock()
        private var _lastDirectCheckSucceeded: Bool?
        private var _lastFastestMirrorPrefix: String?
        private var _cachedMirrors: [String]?
        private var _cachedMirrorsAt: Date?

        var lastDirectCheckSucceeded: Bool? {
            get { lock.withLock { _lastDirectCheckSucceeded } }
            set { lock.withLock { _lastDirectCheckSucceeded = newValue } }
        }

        var lastFastestMirrorPrefix: String? {
            get { lock.withLock { _lastFastestMirrorPrefix } }
            set { lock.withLock { _lastFastestMirrorPrefix = newValue } }
        }

        func validCachedMirrors(now: Date, ttl: TimeInterval) -> [String]? {
            lock.withLock {
                guard let mirrors = _cachedMirrors,
                      let ts = _cachedMirrorsAt,
                      now.timeIntervalSince(ts) < ttl else {
                    return nil
                }
                return mirrors
            }
        }

        func setCachedMirrors(_ mirrors: [String], at now: Date) {
            lock.withLock {
                _cachedMirrors = mirrors
                _cachedMirrorsAt = now
            }
        }
    }

    private struct GitHubReleaseEntry: Decodable {
        struct Asset: Decodable {
            let name: String
            let browser_download_url: String
        }

        let draft: Bool?
        let prerelease: Bool?
        let tag_name: String
        let assets: [Asset]
    }

    private let session: URLSession
    private let transport: VelaUpdateTransport
    private let pinnedPublicKeyHex: String
    private let signingModeOverride: SigningMode?
    private let customByteFetcher: ByteFetcher?
    private let preferCDNRaceOverride: Bool?
    private let currentVersionOverride: String?
    private let currentBuildOverride: String?
    private let cdnFreshnessGraceNanoseconds: UInt64
    private let staleDirectWaitNanoseconds: UInt64
    private let routeState = RouteStateBox()
    public let bundleURL: URL

    public init(bundleURL: URL = Bundle.main.bundleURL) {
        self.bundleURL = bundleURL
        self.pinnedPublicKeyHex = Self.pinnedManifestPublicKeyHex
        self.signingModeOverride = nil
        self.customByteFetcher = nil
        self.preferCDNRaceOverride = nil
        self.currentVersionOverride = nil
        self.currentBuildOverride = nil
        self.cdnFreshnessGraceNanoseconds = 1_500_000_000
        self.staleDirectWaitNanoseconds = 5_000_000_000
        let transport = VelaUpdateTransport()
        self.transport = transport
        let config = URLSessionConfiguration.default
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 20
        config.timeoutIntervalForResource = 300
        self.session = URLSession(configuration: config, delegate: transport, delegateQueue: nil)
    }

    internal init(
        bundleURL: URL = Bundle.main.bundleURL,
        pinnedPublicKeyHex: String = VelaUpdater.pinnedManifestPublicKeyHex,
        signingModeOverride: SigningMode? = nil,
        byteFetcher: ByteFetcher? = nil,
        preferCDNRaceOverride: Bool? = nil,
        currentVersionOverride: String? = nil,
        currentBuildOverride: String? = nil,
        cdnFreshnessGraceSeconds: TimeInterval = 1.5,
        staleDirectWaitSeconds: TimeInterval = 5.0
    ) {
        self.bundleURL = bundleURL
        self.pinnedPublicKeyHex = pinnedPublicKeyHex
        self.signingModeOverride = signingModeOverride
        self.customByteFetcher = byteFetcher
        self.preferCDNRaceOverride = preferCDNRaceOverride
        self.currentVersionOverride = currentVersionOverride
        self.currentBuildOverride = currentBuildOverride
        self.cdnFreshnessGraceNanoseconds = UInt64(max(0, cdnFreshnessGraceSeconds) * 1_000_000_000)
        self.staleDirectWaitNanoseconds = UInt64(max(0, staleDirectWaitSeconds) * 1_000_000_000)
        let transport = VelaUpdateTransport()
        self.transport = transport
        let config = URLSessionConfiguration.default
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = Self.downloadRequestTimeout
        config.timeoutIntervalForResource = 300
        self.session = URLSession(configuration: config, delegate: transport, delegateQueue: nil)
    }

    private func effectiveCurrentVersion() -> String {
        currentVersionOverride ?? Self.currentAppVersion()
    }

    private func effectiveCurrentBuild() -> String {
        currentBuildOverride ?? Self.currentAppBuild()
    }

    internal static func pickNewerManifest(
        _ incumbent: VelaReleaseManifest?,
        _ incoming: VelaReleaseManifest?
    ) -> VelaReleaseManifest? {
        guard let incoming else { return incumbent }
        guard let incumbent else { return incoming }
        let isNewer = compareVersions(
            currentVersion: incumbent.version,
            currentBuild: incumbent.build,
            candidateVersion: incoming.version,
            candidateBuild: incoming.build
        ) ?? false
        return isNewer ? incoming : incumbent
    }

    public static func isChinaNetworkHint(
        regionIdentifier: String? = Locale.current.region?.identifier,
        timeZoneIdentifier: String = TimeZone.current.identifier
    ) -> Bool {
        if let region = regionIdentifier, region.caseInsensitiveCompare("CN") == .orderedSame {
            return true
        }
        return chinaTimeZones.contains(timeZoneIdentifier)
    }

    public static func formatTransferSpeed(_ bytesPerSecond: Int64) -> String {
        guard bytesPerSecond > 0 else { return "0 KB/s" }
        if bytesPerSecond >= 1024 * 1024 {
            return String(format: "%.1f MB/s", Double(bytesPerSecond) / (1024.0 * 1024.0))
        }
        return "\(max(1, bytesPerSecond / 1024)) KB/s"
    }

    public static func buildDownloadCandidates(
        releaseURL: URL,
        mirrors: [String],
        preferMirrors: Bool,
        lastFastestMirror: String? = nil,
        excludeSourceIds: Set<String> = []
    ) -> [VelaDownloadCandidate] {
        let direct = VelaDownloadCandidate(
            id: "direct",
            label: VelaCoreL10n.string("updater.source.github_direct"),
            url: releaseURL,
            isDirect: true,
            mirrorPrefix: nil
        )
        var mirrorCandidates: [VelaDownloadCandidate] = []
        if isPinnedOfficialReleaseURL(releaseURL) {
            for prefix in mirrors {
                guard let mirrorURL = applyGitHubMirrorPrefix(prefix, to: releaseURL),
                      let mirrorHost = URL(string: prefix)?.host?.lowercased() else {
                    continue
                }
                mirrorCandidates.append(
                    VelaDownloadCandidate(
                        id: prefix,
                        label: mirrorHost,
                        url: mirrorURL,
                        isDirect: false,
                        mirrorPrefix: prefix
                    )
                )
            }
        }
        let orderedMirrors: [VelaDownloadCandidate]
        if let preferred = lastFastestMirror {
            orderedMirrors = mirrorCandidates.filter { $0.mirrorPrefix == preferred }
                + mirrorCandidates.filter { $0.mirrorPrefix != preferred }
        } else {
            orderedMirrors = mirrorCandidates
        }
        let combined = (preferMirrors && !orderedMirrors.isEmpty)
            ? (orderedMirrors + [direct])
            : ([direct] + orderedMirrors)
        let filtered = combined.filter { !excludeSourceIds.contains($0.id) }
        return filtered.isEmpty ? combined : filtered
    }

    public static func rankCandidatesWithProbeScores(
        _ candidates: [VelaDownloadCandidate],
        scores: [String: VelaProbeScore],
        failedProbeIds: Set<String>
    ) -> [VelaDownloadCandidate] {
        guard !scores.isEmpty || !failedProbeIds.isEmpty else { return candidates }
        let passed = candidates
            .filter { scores[$0.id] != nil }
            .sorted { (scores[$0.id]?.bytesPerSecond ?? 0) > (scores[$1.id]?.bytesPerSecond ?? 0) }
        let unprobed = candidates.filter { scores[$0.id] == nil && !failedProbeIds.contains($0.id) }
        let failed = candidates.filter { failedProbeIds.contains($0.id) && scores[$0.id] == nil }
        return passed + unprobed + failed
    }

    deinit {
        session.finishTasksAndInvalidate()
    }

    // MARK: - Version & Signing Inspection

    public static func currentAppVersion(bundle: Bundle = .main) -> String {
        if let v = bundle.infoDictionary?["CFBundleShortVersionString"] as? String,
           !v.isEmpty,
           VelaSemVer.parse(v) != nil {
            return v
        }
        return defaultVersion
    }

    public static func currentAppBuild(bundle: Bundle = .main) -> String {
        if let b = bundle.infoDictionary?["CFBundleVersion"] as? String, !b.isEmpty {
            return b
        }
        return defaultBuild
    }

    public static func releasePageURL(for release: VelaReleaseManifest?) -> URL {
        if let release {
            return URL(string: "https://github.com/Surfire/Vela/releases/tag/v\(release.version)")
                ?? URL(string: "https://github.com/Surfire/Vela/releases/latest")!
        }
        return URL(string: "https://github.com/Surfire/Vela/releases/latest")!
    }

    /// Pure autonomous auto-update policy matching the cross-platform idle upgrade contract.
    public static func decideAutoUpdateAction(
        autoInstallEnabled: Bool,
        hasAvailableRelease: Bool,
        installableInPlace: Bool,
        isParentDirectoryWritable: Bool,
        hasActiveSession: Bool,
        userIdleSeconds: TimeInterval,
        alreadyAttemptedThisRelease: Bool
    ) -> VelaAutoUpdateDecision {
        guard hasAvailableRelease else {
            return .skipUpToDate
        }
        guard autoInstallEnabled, !alreadyAttemptedThisRelease else {
            return .skipDisabled
        }
        guard installableInPlace else {
            return .skipNotInstallable
        }
        guard isParentDirectoryWritable else {
            return .skipParentNotWritable
        }
        if hasActiveSession || userIdleSeconds < autoUpdateMinIdleSeconds {
            return .waitForIdle
        }
        return .installNow
    }

    /// Fail-closed check ensuring the resolved parent directory of `bundleURL` is writable so
    /// autonomous in-place upgrades never trigger a macOS administrator authorization prompt.
    public static func isParentDirectoryWritable(for bundleURL: URL) -> Bool {
        let resolvedPath: String
        if let resolved = realpath(bundleURL.path, nil) {
            resolvedPath = String(cString: resolved)
            free(resolved)
        } else {
            resolvedPath = bundleURL.standardizedFileURL.path
        }
        let parent = URL(fileURLWithPath: resolvedPath, isDirectory: true).deletingLastPathComponent()
        return FileManager.default.isWritableFile(atPath: parent.path)
    }

    /// Returns seconds since the last combined HID input event, clamped to `>= 0`.
    public static func systemUserIdleSeconds() -> TimeInterval {
        max(0, CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: .null))
    }

    /// Returns `true` when running from a `.app` bundle with a non-ad-hoc certificate chain
    /// (either Developer ID / release-signed or a persistent local code-signing identity).
    public func isStablySignedApp() -> Bool {
        switch runningSigningMode() {
        case .releaseSigned, .localSigner:
            return true
        case .adHoc:
            return false
        }
    }

    /// Returns `true` when running from a `.app` bundle signed with the local code-signing certificate.
    public func isLocalSignerSigned() -> Bool {
        if case .localSigner = runningSigningMode() {
            return true
        }
        return false
    }

    /// Inspects the signing mode of an on-disk `.app` bundle (for diagnostics and verification).
    public static func inspectSigningMode(at bundleURL: URL) -> VelaSigningModeSummary {
        guard bundleURL.pathExtension == "app" else { return .adHoc }
        var staticCode: SecStaticCode?
        guard SecStaticCodeCreateWithPath(bundleURL as CFURL, [], &staticCode) == errSecSuccess,
              let staticCode else {
            return .adHoc
        }
        switch signingMode(for: staticCode) {
        case .releaseSigned:
            return .releaseSigned
        case let .localSigner(_, _, signerName):
            return .localSigner(signerName)
        case .adHoc:
            return .adHoc
        }
    }

    // MARK: - Pure Testable Manifest & Digest Helpers

    public static func compareVersions(
        currentVersion: String,
        currentBuild: String? = nil,
        candidateVersion: String,
        candidateBuild: String? = nil
    ) -> Bool? {
        guard let oldSemVer = VelaSemVer.parse(currentVersion),
              let newSemVer = VelaSemVer.parse(candidateVersion) else {
            return nil
        }
        if newSemVer > oldSemVer {
            return true
        }
        if newSemVer < oldSemVer {
            return false
        }
        if let currentBuild, let candidateBuild,
           let oldBuild = UInt64(currentBuild.trimmingCharacters(in: .whitespacesAndNewlines)),
           let newBuild = UInt64(candidateBuild.trimmingCharacters(in: .whitespacesAndNewlines)) {
            return newBuild > oldBuild
        }
        return false
    }

    public static func selectManifestAssetURL(
        fromReleasesJSON data: Data,
        channel: VelaUpdateChannel
    ) -> URL? {
        guard let entries = try? JSONDecoder().decode([GitHubReleaseEntry].self, from: data) else {
            return nil
        }
        var best: (version: VelaSemVer, url: URL)?
        for entry in entries {
            if entry.draft == true { continue }
            if channel == .stable && entry.prerelease == true { continue }

            guard let semVer = VelaSemVer.parse(entry.tag_name) else { continue }
            if channel == .stable && semVer.isPrerelease { continue }

            guard let asset = entry.assets.first(where: { $0.name == manifestAssetName }),
                  let url = URL(string: asset.browser_download_url),
                  isAllowedDownloadURL(url) else {
                continue
            }

            if let currentBest = best {
                if semVer > currentBest.version {
                    best = (semVer, url)
                }
            } else {
                best = (semVer, url)
            }
        }
        return best?.url
    }

    /// Verifies an Ed25519 signature over `message` via shared Rust `vela-domain` (`vela_domain_verify_manifest_ed25519`).
    /// Accepts raw 32B/64B or UTF-8 hex/base64 encoded key & signature bytes.
    public static func verifyManifestEd25519(
        publicKey: String,
        message: Data,
        signature: String
    ) -> Bool {
        let keyBytes = Array(publicKey.trimmingCharacters(in: .whitespacesAndNewlines).utf8)
        let sigBytes = Array(signature.trimmingCharacters(in: .whitespacesAndNewlines).utf8)
        guard !keyBytes.isEmpty, !sigBytes.isEmpty else { return false }
        return keyBytes.withUnsafeBufferPointer { keyBuf in
            sigBytes.withUnsafeBufferPointer { sigBuf in
                message.withUnsafeBytes { msgBuf in
                    let msgPtr = msgBuf.baseAddress?.assumingMemoryBound(to: UInt8.self)
                    return vela_domain_verify_manifest_ed25519(
                        keyBuf.baseAddress,
                        keyBuf.count,
                        msgPtr,
                        msgBuf.count,
                        sigBuf.baseAddress,
                        sigBuf.count
                    )
                }
            }
        }
    }

    public static func parseAndCompareManifest(
        _ data: Data,
        channel: VelaUpdateChannel,
        currentVersion: String = currentAppVersion(),
        currentBuild: String? = currentAppBuild(),
        pinnedPublicKey: String? = nil,
        detachedSignature: String? = nil,
        requireSignature: Bool? = nil
    ) throws -> VelaReleaseManifest? {
        // Fail-closed detached `.sig` Ed25519 signature verification via shared Rust `vela-domain`:
        // whenever `pinnedPublicKey` is non-empty, detached signature verification over raw manifest bytes
        // is ALWAYS mandatory (never downgraded by `requireSignature: false` or embedded fields).
        let trimmedKey = pinnedPublicKey?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let mustRequireSig = !trimmedKey.isEmpty || (requireSignature ?? false)
        let detached = detachedSignature?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""

        var manifest: VelaReleaseManifest
        if !trimmedKey.isEmpty {
            guard !detached.isEmpty else {
                throw VelaUpdateError(VelaCoreL10n.string("updater.error.ed25519_signature_missing"), isSecurityFailure: true)
            }
            if trimmedKey.lowercased() == pinnedManifestPublicKeyHex.lowercased(),
               let manifestStr = String(data: data, encoding: .utf8) {
                // Production pinned key: verify Ed25519 + SemVer + SHA-256 + URL allowlist in ONE
                // shared Rust `vela_updater_verify_manifest` call (channel prerelease gate below).
                guard let verified = verifyManifestNative(
                    manifestStr,
                    signature: detached,
                    expectedChannel: "prerelease"
                ) else {
                    throw VelaUpdateError(VelaCoreL10n.string("updater.error.ed25519_verify_or_format_failed"), isSecurityFailure: true)
                }
                manifest = verified
            } else {
                guard verifyManifestEd25519(publicKey: trimmedKey, message: data, signature: detached) else {
                    throw VelaUpdateError(VelaCoreL10n.string("updater.error.ed25519_verify_failed"), isSecurityFailure: true)
                }
                manifest = try JSONDecoder().decode(VelaReleaseManifest.self, from: data)
                manifest.verifiedPublicKeyHex = trimmedKey.lowercased()
            }
        } else if mustRequireSig {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.ed25519_pubkey_missing"), isSecurityFailure: true)
        } else {
            manifest = try JSONDecoder().decode(VelaReleaseManifest.self, from: data)
        }

        let urlIsAllowed = isAllowedDownloadURL(manifest.url)
            && (manifest.url.host?.lowercased() != "github.com" || isPinnedOfficialReleaseURL(manifest.url))
        guard let candidateSemVer = VelaSemVer.parse(manifest.version),
              let isNewer = compareVersions(
                currentVersion: currentVersion,
                currentBuild: currentBuild,
                candidateVersion: manifest.version,
                candidateBuild: manifest.build
              ),
              isValidSHA256Hex(manifest.sha256),
              urlIsAllowed else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.invalid_manifest"))
        }

        if channel == .stable && candidateSemVer.isPrerelease {
            return nil
        }

        return isNewer ? manifest : nil
    }

    public static func sha256Hex(of data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    public static func sha256Hex(of fileURL: URL) throws -> String {
        let handle = try FileHandle(forReadingFrom: fileURL)
        defer { try? handle.close() }
        var hasher = SHA256()
        while let chunk = try handle.read(upToCount: 1 << 20), !chunk.isEmpty {
            hasher.update(data: chunk)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    // MARK: - Network Check (3-Tier: Direct GitHub -> Signed jsDelivr CDN -> Signed Mirrors)

    private struct RacedManifestOutcome: Sendable {
        let candidate: VelaReleaseManifest?
        let viaDirect: Bool
    }

    private enum ManifestRaceEvent: Sendable {
        case direct(Result<VelaReleaseManifest?, Error>)
        case cdn(Result<VelaReleaseManifest?, Error>)
        case graceExpired
        case staleWaitExpired
    }

    public func checkForUpdates(channel: VelaUpdateChannel) async throws -> VelaUpdateCheckResult {
        let mode = runningSigningMode()
        let isAdHoc: Bool
        switch mode {
        case .releaseSigned, .localSigner:
            isAdHoc = false
        case .adHoc:
            isAdHoc = true
        }

        let preferCDNRace = preferCDNRaceOverride ?? (Self.isChinaNetworkHint() || routeState.lastDirectCheckSucceeded == false)
        var outcome: RacedManifestOutcome
        if preferCDNRace {
            do {
                outcome = try await raceDirectAndCDNCheck(channel: channel)
            } catch let raceErr {
                if let updErr = raceErr as? VelaUpdateError, updErr.isSecurityFailure {
                    VelaDiagnosticLog.log("updater", level: "ERROR", "Update check security failure channel=\(channel.rawValue): \(updErr.localizedDescription)")
                    throw updErr
                }
                do {
                    let mirrorCandidate = try await checkSignedMirrors(channel: channel)
                    outcome = RacedManifestOutcome(candidate: mirrorCandidate, viaDirect: false)
                } catch {
                    VelaDiagnosticLog.log("updater", level: "ERROR", "Update check failed across direct/CDN/mirrors channel=\(channel.rawValue): \(raceErr.localizedDescription)")
                    throw raceErr
                }
            }
        } else {
            do {
                let directCandidate = try await checkDirectGitHub(channel: channel)
                outcome = RacedManifestOutcome(candidate: directCandidate, viaDirect: true)
            } catch let directErr {
                if let updErr = directErr as? VelaUpdateError, updErr.isSecurityFailure {
                    VelaDiagnosticLog.log("updater", level: "ERROR", "Update check security failure channel=\(channel.rawValue): \(updErr.localizedDescription)")
                    throw updErr
                }
                do {
                    let cdnCandidate = try await checkSignedCDNFeed(channel: channel)
                    outcome = RacedManifestOutcome(candidate: cdnCandidate, viaDirect: false)
                } catch {
                    do {
                        let mirrorCandidate = try await checkSignedMirrors(channel: channel)
                        outcome = RacedManifestOutcome(candidate: mirrorCandidate, viaDirect: false)
                    } catch {
                        VelaDiagnosticLog.log("updater", level: "ERROR", "Update check failed across direct/CDN/mirrors channel=\(channel.rawValue): \(directErr.localizedDescription)")
                        throw directErr
                    }
                }
            }
        }

        // Anti-staleness safeguard: if Direct GitHub did not succeed and CDN only reported up-to-date
        // (potentially from a stale 12h edge cache), also consult Tier-3 signed mirrors (which back onto
        // `raw.githubusercontent.com/Surfire/Vela/update-feed/`) and upgrade if a newer release is signed.
        if !outcome.viaDirect && outcome.candidate == nil {
            if let mirrorCandidate = (try? await checkSignedMirrors(channel: channel)).flatMap({ $0 }) {
                outcome = RacedManifestOutcome(candidate: mirrorCandidate, viaDirect: false)
            }
        }

        routeState.lastDirectCheckSucceeded = outcome.viaDirect
        let candidate = outcome.candidate
        VelaDiagnosticLog.log(
            "updater",
            "Update check succeeded channel=\(channel.rawValue) route=\(outcome.viaDirect ? "direct" : "cdn_or_mirror") candidate=\(candidate?.version ?? "up-to-date")"
        )

        let canInstall: Bool
        switch mode {
        case .releaseSigned:
            canInstall = true
        case .localSigner:
            canInstall = candidate.map {
                Self.isPinnedOfficialReleaseURL($0.url) && $0.isEd25519Verified(by: pinnedPublicKeyHex)
            } ?? true
        case .adHoc:
            canInstall = false
        }
        return VelaUpdateCheckResult(
            release: candidate,
            installableInPlace: canInstall,
            isAdHocBuild: isAdHoc
        )
    }

    private func raceDirectAndCDNCheck(channel: VelaUpdateChannel) async throws -> RacedManifestOutcome {
        let graceNs = cdnFreshnessGraceNanoseconds
        let staleWaitNs = staleDirectWaitNanoseconds
        return try await withThrowingTaskGroup(of: ManifestRaceEvent.self) { group in
            group.addTask {
                do {
                    let rel = try await self.checkDirectGitHub(channel: channel)
                    return .direct(.success(rel))
                } catch {
                    return .direct(.failure(error))
                }
            }
            for base in Self.updateFeedCDNBases {
                group.addTask {
                    do {
                        let rel = try await self.checkSignedCDNFeedFromBase(base, channel: channel)
                        return .cdn(.success(rel))
                    } catch {
                        return .cdn(.failure(error))
                    }
                }
            }

            var remainingDirect = 1
            var remainingCdn = Self.updateFeedCDNBases.count
            var anyCdnSucceeded = false
            var bestCandidate: VelaReleaseManifest?
            var lastError: Error?
            var graceTimerStarted = false
            var staleTimerStarted = false

            for try await event in group {
                switch event {
                case .graceExpired:
                    if bestCandidate != nil {
                        group.cancelAll()
                        return RacedManifestOutcome(candidate: bestCandidate, viaDirect: false)
                    }
                case .staleWaitExpired:
                    if anyCdnSucceeded {
                        group.cancelAll()
                        return RacedManifestOutcome(candidate: bestCandidate, viaDirect: false)
                    }
                case let .direct(.success(rel)):
                    remainingDirect = 0
                    bestCandidate = Self.pickNewerManifest(bestCandidate, rel)
                    group.cancelAll()
                    return RacedManifestOutcome(candidate: bestCandidate, viaDirect: true)
                case let .direct(.failure(err)):
                    remainingDirect = 0
                    if let updErr = err as? VelaUpdateError, updErr.isSecurityFailure {
                        group.cancelAll()
                        throw updErr
                    }
                    lastError = err
                    if remainingCdn == 0 {
                        group.cancelAll()
                        break
                    }
                case let .cdn(.success(rel)):
                    remainingCdn = max(0, remainingCdn - 1)
                    anyCdnSucceeded = true
                    bestCandidate = Self.pickNewerManifest(bestCandidate, rel)
                    if remainingDirect == 0 && remainingCdn == 0 {
                        group.cancelAll()
                        break
                    }
                    if bestCandidate != nil && !graceTimerStarted {
                        graceTimerStarted = true
                        group.addTask {
                            try? await Task.sleep(nanoseconds: graceNs)
                            return .graceExpired
                        }
                    } else if bestCandidate == nil && remainingCdn == 0 && remainingDirect > 0 && !staleTimerStarted {
                        staleTimerStarted = true
                        group.addTask {
                            try? await Task.sleep(nanoseconds: staleWaitNs)
                            return .staleWaitExpired
                        }
                    }
                case let .cdn(.failure(err)):
                    remainingCdn = max(0, remainingCdn - 1)
                    lastError = err
                    if remainingDirect == 0 && remainingCdn == 0 {
                        group.cancelAll()
                        break
                    }
                    if anyCdnSucceeded && bestCandidate == nil && remainingCdn == 0 && remainingDirect > 0 && !staleTimerStarted {
                        staleTimerStarted = true
                        group.addTask {
                            try? await Task.sleep(nanoseconds: staleWaitNs)
                            return .staleWaitExpired
                        }
                    }
                }
                if remainingDirect == 0 && remainingCdn == 0 {
                    group.cancelAll()
                    break
                }
            }

            if anyCdnSucceeded {
                return RacedManifestOutcome(candidate: bestCandidate, viaDirect: false)
            }
            throw lastError ?? VelaUpdateError(VelaCoreL10n.string("updater.error.fetch_signed_manifest_failed"))
        }
    }

    private func checkDirectGitHub(channel: VelaUpdateChannel) async throws -> VelaReleaseManifest? {
        let ua = ["User-Agent": "VelaHost/\(Self.currentAppVersion())"]
        let manifestURL: URL
        switch channel {
        case .stable:
            manifestURL = Self.stableFeedURL
        case .prerelease:
            let releasesData = try await downloadBytes(
                Self.releasesAPIURL,
                limit: Self.releasesByteLimit,
                headers: [
                    "User-Agent": "VelaHost/\(Self.currentAppVersion())",
                    "Accept": "application/vnd.github+json",
                ],
                timeout: Self.directProbeTimeout,
                validator: Self.isAllowedMetadataURL
            )
            guard let foundURL = Self.selectManifestAssetURL(
                fromReleasesJSON: releasesData,
                channel: .prerelease
            ) else {
                // Throw a non-security failover error so checkForUpdates falls over to signed
                // Tier-2 CDN / Tier-3 mirrors instead of falsely reporting up-to-date.
                throw VelaUpdateError(VelaCoreL10n.string("updater.error.prerelease_manifest_not_found"), isSecurityFailure: false)
            }
            manifestURL = foundURL
        }

        let manifestData = try await downloadBytes(
            manifestURL,
            limit: Self.manifestByteLimit,
            headers: ua,
            timeout: Self.directProbeTimeout,
            validator: Self.isAllowedMetadataURL
        )
        let pinnedKey = pinnedPublicKeyHex.trimmingCharacters(in: .whitespacesAndNewlines)
        var detachedSig: String?
        if !pinnedKey.isEmpty {
            guard let sigURL = URL(string: "\(manifestURL.absoluteString).sig") else {
                throw VelaUpdateError(VelaCoreL10n.string("updater.error.signature_url_invalid"), isSecurityFailure: true)
            }
            let sigData = try await downloadBytes(
                sigURL,
                limit: Self.signatureByteLimit,
                headers: ua,
                timeout: Self.directProbeTimeout,
                validator: Self.isAllowedMetadataURL
            )
            guard let sigText = String(data: sigData, encoding: .utf8),
                  !sigText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw VelaUpdateError(VelaCoreL10n.string("updater.error.signature_content_invalid"), isSecurityFailure: true)
            }
            detachedSig = sigText
        }
        return try Self.parseAndCompareManifest(
            manifestData,
            channel: channel,
            currentVersion: effectiveCurrentVersion(),
            currentBuild: effectiveCurrentBuild(),
            pinnedPublicKey: pinnedKey.isEmpty ? nil : pinnedKey,
            detachedSignature: detachedSig,
            requireSignature: !pinnedKey.isEmpty
        )
    }

    private func checkSignedCDNFeedFromBase(_ base: String, channel: VelaUpdateChannel) async throws -> VelaReleaseManifest? {
        let fileName = "macos-\(channel.rawValue).json"
        let ua = ["User-Agent": "VelaHost/\(effectiveCurrentVersion())"]
        guard let manifestURL = URL(string: "\(base)\(fileName)"),
              let sigURL = URL(string: "\(base)\(fileName).sig") else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.invalid_cdn_url"))
        }
        let manifestData = try await downloadBytes(
            manifestURL,
            limit: Self.manifestByteLimit,
            headers: ua,
            timeout: Self.cdnProbeTimeout,
            validator: Self.isAllowedCDNFeedURL
        )
        let sigData = try await downloadBytes(
            sigURL,
            limit: Self.signatureByteLimit,
            headers: ua,
            timeout: Self.cdnProbeTimeout,
            validator: Self.isAllowedCDNFeedURL
        )
        guard let sigText = String(data: sigData, encoding: .utf8) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.invalid_cdn_signature_encoding"))
        }
        let candidate = try Self.parseAndCompareManifest(
            manifestData,
            channel: channel,
            currentVersion: effectiveCurrentVersion(),
            currentBuild: effectiveCurrentBuild(),
            pinnedPublicKey: pinnedPublicKeyHex,
            detachedSignature: sigText,
            requireSignature: true
        )
        if let candidate, !Self.isPinnedOfficialReleaseURL(candidate.url) {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.cdn_url_not_allowlisted"))
        }
        return candidate
    }

    private func checkSignedCDNFeed(channel: VelaUpdateChannel) async throws -> VelaReleaseManifest? {
        let graceNs = cdnFreshnessGraceNanoseconds
        return try await withThrowingTaskGroup(of: ManifestRaceEvent.self) { group in
            for base in Self.updateFeedCDNBases {
                group.addTask {
                    do {
                        return .cdn(.success(try await self.checkSignedCDNFeedFromBase(base, channel: channel)))
                    } catch {
                        return .cdn(.failure(error))
                    }
                }
            }
            var remainingCdn = Self.updateFeedCDNBases.count
            var anyCdnSucceeded = false
            var bestCandidate: VelaReleaseManifest?
            var lastError: Error?
            var graceTimerStarted = false

            for try await event in group {
                switch event {
                case .graceExpired:
                    if bestCandidate != nil {
                        group.cancelAll()
                        return bestCandidate
                    }
                case .staleWaitExpired, .direct:
                    break
                case let .cdn(.success(val)):
                    remainingCdn = max(0, remainingCdn - 1)
                    anyCdnSucceeded = true
                    bestCandidate = Self.pickNewerManifest(bestCandidate, val)
                    if remainingCdn == 0 {
                        group.cancelAll()
                        break
                    }
                    if bestCandidate != nil && !graceTimerStarted {
                        graceTimerStarted = true
                        group.addTask {
                            try? await Task.sleep(nanoseconds: graceNs)
                            return .graceExpired
                        }
                    }
                case let .cdn(.failure(err)):
                    remainingCdn = max(0, remainingCdn - 1)
                    lastError = err
                    if remainingCdn == 0 {
                        group.cancelAll()
                        break
                    }
                }
                if remainingCdn == 0 {
                    group.cancelAll()
                    break
                }
            }
            if anyCdnSucceeded {
                return bestCandidate
            }
            throw lastError ?? VelaUpdateError(VelaCoreL10n.string("updater.error.cdn_fetch_failed"))
        }
    }

    private func resolveGitHubMirrors() async -> [String] {
        let now = Date()
        if let cached = routeState.validCachedMirrors(now: now, ttl: Self.mirrorCacheTTLSeconds) {
            return cached
        }
        let ua = ["User-Agent": "VelaHost/\(Self.currentAppVersion())"]
        let fetched: [String]? = await withTaskGroup(of: [String]?.self) { group in
            for base in Self.updateFeedCDNBases {
                group.addTask {
                    guard let mirrorsURL = URL(string: "\(base)mirrors.json"),
                          let sigURL = URL(string: "\(base)mirrors.json.sig") else {
                        return nil
                    }
                    guard let data = try? await self.downloadBytes(
                        mirrorsURL,
                        limit: Self.mirrorsByteLimit,
                        headers: ua,
                        timeout: Self.cdnProbeTimeout,
                        validator: Self.isAllowedCDNFeedURL
                    ),
                    let sigData = try? await self.downloadBytes(
                        sigURL,
                        limit: Self.signatureByteLimit,
                        headers: ua,
                        timeout: Self.cdnProbeTimeout,
                        validator: Self.isAllowedCDNFeedURL
                    ),
                    let sigText = String(data: sigData, encoding: .utf8),
                    Self.verifyManifestEd25519(
                        publicKey: self.pinnedPublicKeyHex,
                        message: data,
                        signature: sigText
                    ),
                    let parsed = Self.parseMirrorsManifest(data) else {
                        return nil
                    }
                    return parsed
                }
            }
            for await result in group {
                if let result, !result.isEmpty {
                    group.cancelAll()
                    return result
                }
            }
            return nil
        }
        if let fetched {
            routeState.setCachedMirrors(fetched, at: now)
            return fetched
        }
        return Self.defaultGitHubMirrorPrefixes
    }

    private func checkSignedMirrors(channel: VelaUpdateChannel) async throws -> VelaReleaseManifest? {
        let ua = ["User-Agent": "VelaHost/\(Self.currentAppVersion())"]
        let mirrors = await resolveGitHubMirrors()
        let directManifestURL: URL = switch channel {
        case .stable:
            URL(string: "https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-stable.json")!
        case .prerelease:
            URL(string: "https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-prerelease.json")!
        }
        let directSigURL = URL(string: "\(directManifestURL.absoluteString).sig")!
        var lastError: Error?
        for prefix in mirrors {
            guard let normalized = Self.validateMirrorPrefix(prefix),
                  let mirroredManifestURL = URL(string: "\(normalized)\(directManifestURL.absoluteString)"),
                  let mirroredSigURL = URL(string: "\(normalized)\(directSigURL.absoluteString)"),
                  let mirrorHost = URL(string: normalized)?.host?.lowercased() else {
                continue
            }
            let validator: @Sendable (URL) -> Bool = { url in
                Self.isAllowedMirrorURL(url, mirrorHost: mirrorHost, allowRawFeed: true)
            }
            do {
                let manifestData = try await downloadBytes(
                    mirroredManifestURL,
                    limit: Self.manifestByteLimit,
                    headers: ua,
                    validator: validator
                )
                let sigData = try await downloadBytes(
                    mirroredSigURL,
                    limit: Self.signatureByteLimit,
                    headers: ua,
                    validator: validator
                )
                guard let sigText = String(data: sigData, encoding: .utf8) else { continue }
                let candidate = try Self.parseAndCompareManifest(
                    manifestData,
                    channel: channel,
                    currentVersion: effectiveCurrentVersion(),
                    currentBuild: effectiveCurrentBuild(),
                    pinnedPublicKey: pinnedPublicKeyHex,
                    detachedSignature: sigText,
                    requireSignature: true
                )
                if let candidate, !Self.isPinnedOfficialReleaseURL(candidate.url) {
                    continue
                }
                return candidate
            } catch {
                lastError = error
            }
        }
        throw lastError ?? VelaUpdateError(VelaCoreL10n.string("updater.error.all_mirrors_failed_ed25519"))
    }

    // MARK: - Verified Atomic In-Place Install (Release-Signed or Local-Signer .app)

    /// Downloads the release ZIP, verifies `CryptoKit.SHA256` strictly BEFORE touching the app bundle,
    /// validates (and in local-signer mode, automatically re-signs with the user's persistent local
    /// certificate so macOS TCC preserves permissions) against the running app's designated requirement,
    /// and atomically swaps the `.app` bundle with automatic rollback if post-swap verification fails.
    public func installInPlace(
        _ release: VelaReleaseManifest,
        excludeSources: Set<String> = [],
        onProgress: (@Sendable (VelaDownloadProgress) -> Void)? = nil
    ) async throws -> URL {
        guard bundleURL.pathExtension == "app" else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.not_running_from_app_bundle"))
        }
        let requirement: SecRequirement
        let expectedBundleId: String?
        let localSignerName: String?
        switch runningSigningMode() {
        case let .releaseSigned(req, bundleId):
            requirement = req
            expectedBundleId = bundleId
            localSignerName = nil
        case let .localSigner(req, bundleId, signerName):
            try Self.validateLocalSignerReleaseProvenance(release, requiredPublicKeyHex: pinnedPublicKeyHex)
            requirement = req
            expectedBundleId = bundleId
            localSignerName = signerName
        case .adHoc:
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.adhoc_signing_not_supported"))
        }

        guard Self.isAllowedDownloadURL(release.url) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.download_url_not_allowlisted"))
        }
        let archiveURL = try await downloadVerifiedArchive(
            for: release,
            excludeSources: excludeSources,
            onProgress: onProgress
        )
        defer { try? FileManager.default.removeItem(at: archiveURL) }

        guard let resolvedPath = realpath(bundleURL.path, nil) else {
            throw Self.posixError()
        }
        defer { free(resolvedPath) }

        let destination = URL(fileURLWithPath: String(cString: resolvedPath), isDirectory: true)
        let parent = destination.deletingLastPathComponent()

        let lockPath = parent.appendingPathComponent(".\(destination.lastPathComponent).install.lock").path
        let lockFd = open(lockPath, O_CREAT | O_RDWR | O_NOFOLLOW | O_NONBLOCK, 0o600)
        guard lockFd >= 0 else { throw Self.posixError() }
        defer { close(lockFd) }
        guard flock(lockFd, LOCK_EX | LOCK_NB) == 0 else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.update_already_in_progress"))
        }

        let backupPrefix = ".\(destination.deletingPathExtension().lastPathComponent)-backup-XXXXXX"
        var template = Array(parent.appendingPathComponent(backupPrefix).path.utf8CString)
        guard mkdtemp(&template) != nil else { throw Self.posixError() }
        let workPath = String(decoding: template.prefix(while: { $0 != 0 }).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        let workDir = URL(fileURLWithPath: workPath, isDirectory: true)

        var keepBackup = false
        defer {
            if !keepBackup {
                try? FileManager.default.removeItem(at: workDir)
            }
        }

        try Self.extractZipArchive(archiveURL, into: workDir)

        guard let stagedApp = try Self.findExtractedAppBundle(in: workDir) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.no_valid_app_in_archive"))
        }

        Self.clearQuarantine(at: stagedApp)
        if let localSignerName {
            let targetBundleId = expectedBundleId ?? Self.bundleIdentifier
            try Self.verifyCommunityBundle(
                at: stagedApp,
                expectedBundleId: targetBundleId,
                release: release
            )
            try Self.resignWithLocalSigner(
                at: stagedApp,
                identity: localSignerName,
                bundleId: targetBundleId
            )
        }
        try Self.verifySignedBundle(
            at: stagedApp,
            requirement: requirement,
            expectedBundleId: expectedBundleId,
            release: release
        )

        try Self.atomicSwap(stagedApp, destination)
        keepBackup = true

        do {
            try Self.verifySignedBundle(
                at: destination,
                requirement: requirement,
                expectedBundleId: expectedBundleId,
                release: release
            )
        } catch {
            do {
                try Self.atomicSwap(stagedApp, destination)
            } catch {
                throw VelaUpdateError(VelaCoreL10n.format("updater.error.verify_and_rollback_failed_format", stagedApp.path))
            }
            keepBackup = false
            throw VelaUpdateError(VelaCoreL10n.format("updater.error.signature_verify_rolled_back_format", error.localizedDescription))
        }

        return stagedApp
    }

    /// Shell script executed by [`relaunchBundle(at:)`] after spawning detached: waits for the
    /// old PID to exit, pauses 250ms so LaunchServices flushes process registration, then opens a
    /// fresh instance via `/usr/bin/open -n` once the old PID is gone.
    public static let relaunchHelperScript: String =
        "i=0; while kill -0 \"$1\" 2>/dev/null && [ \"$i\" -lt 80 ]; do /bin/sleep 0.1; i=$((i+1)); done; /bin/sleep 0.25; if ! kill -0 \"$1\" 2>/dev/null; then /usr/bin/open -n \"$2\"; else /usr/bin/open \"$2\"; fi"

    @discardableResult
    @MainActor
    public static func relaunchBundle(at bundleURL: URL) -> Bool {
        let targetPath: String
        if let resolved = realpath(bundleURL.path, nil) {
            targetPath = String(cString: resolved)
            free(resolved)
        } else {
            targetPath = bundleURL.path
        }

        let pid = ProcessInfo.processInfo.processIdentifier
        VelaDiagnosticLog.log("app", "Scheduling bundle relaunch pid=\(pid) path=\(targetPath)")

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/bin/sh")
        proc.arguments = [
            "-c",
            Self.relaunchHelperScript,
            "_",
            String(pid),
            targetPath,
        ]
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        do {
            try proc.run()
            NSApplication.shared.terminate(nil)
            // Failsafe: if a transient popover/sheet prevents AppKit from completing termination,
            // exit cleanly after 1.5s so the spawned relaunch helper never stalls waiting for PID exit.
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                _exit(0)
            }
            return true
        } catch {
            VelaDiagnosticLog.log(
                "app",
                level: "ERROR",
                "Failed to spawn relaunch helper for \(targetPath): \(error.localizedDescription)"
            )
            return false
        }
    }

    public static func cleanupStaleBackups(for bundleURL: URL = Bundle.main.bundleURL) {
        guard bundleURL.pathExtension == "app",
              let resolved = realpath(bundleURL.path, nil) else { return }
        defer { free(resolved) }
        let destination = URL(fileURLWithPath: String(cString: resolved), isDirectory: true)
        let parent = destination.deletingLastPathComponent()
        let prefix = ".\(destination.deletingPathExtension().lastPathComponent)-backup-"
        guard let items = try? FileManager.default.contentsOfDirectory(
            at: parent,
            includingPropertiesForKeys: [.isDirectoryKey, .isSymbolicLinkKey],
            options: []
        ) else { return }
        for item in items where item.lastPathComponent.hasPrefix(prefix) {
            let values = try? item.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
            if values?.isDirectory == true && values?.isSymbolicLink == false {
                try? FileManager.default.removeItem(at: item)
            }
        }
    }

    // MARK: - Private Helpers

    /// Downloads the release ZIP with CN-aware live mirror probing, streaming throughput/stall
    /// watchdog failover, and strict SHA-256 verification.
    private func downloadVerifiedArchive(
        for release: VelaReleaseManifest,
        excludeSources: Set<String> = [],
        onProgress: (@Sendable (VelaDownloadProgress) -> Void)? = nil
    ) async throws -> URL {
        let expectedSha = release.sha256.lowercased()
        let ua = ["User-Agent": "VelaHost/\(Self.currentAppVersion())"]
        let preferMirrors = Self.isChinaNetworkHint() || routeState.lastDirectCheckSucceeded == false
        let mirrors = Self.isPinnedOfficialReleaseURL(release.url) ? await resolveGitHubMirrors() : []
        let initialCandidates = Self.buildDownloadCandidates(
            releaseURL: release.url,
            mirrors: mirrors,
            preferMirrors: preferMirrors,
            lastFastestMirror: routeState.lastFastestMirrorPrefix,
            excludeSourceIds: excludeSources
        )
        let orderedCandidates: [VelaDownloadCandidate]
        if preferMirrors && initialCandidates.count > 1 {
            onProgress?(VelaDownloadProgress(
                fraction: nil,
                downloadedBytes: 0,
                totalBytes: -1,
                bytesPerSecond: 0,
                sourceId: "",
                sourceLabel: ""
            ))
            orderedCandidates = await rankCandidatesByLiveProbe(initialCandidates, headers: ua)
        } else {
            orderedCandidates = initialCandidates
        }

        var lastErr: Error?
        for (idx, candidate) in orderedCandidates.enumerated() {
            try Task.checkCancellation()
            let hasMore = idx < orderedCandidates.count - 1
            let validator: @Sendable (URL) -> Bool = if candidate.isDirect {
                Self.isAllowedDownloadURL
            } else {
                { url in Self.isAllowedMirrorURL(url, mirrorHost: candidate.label, allowRawFeed: false) }
            }
            do {
                let (fileURL, actualSha) = try await streamDownloadAndHash(
                    candidate.url,
                    headers: ua,
                    validator: validator,
                    sourceId: candidate.id,
                    sourceLabel: candidate.label,
                    enforceMinThroughput: hasMore,
                    onProgress: onProgress
                )
                if actualSha == expectedSha {
                    routeState.lastDirectCheckSucceeded = candidate.isDirect
                    if let prefix = candidate.mirrorPrefix {
                        routeState.lastFastestMirrorPrefix = prefix
                    }
                    VelaDiagnosticLog.log("updater", "Update archive downloaded and verified version=\(release.version) source=\(candidate.label)")
                    return fileURL
                }
                try? FileManager.default.removeItem(at: fileURL)
                if candidate.isDirect {
                    VelaDiagnosticLog.log("updater", level: "ERROR", "Direct update archive SHA-256 mismatch version=\(release.version)")
                    throw VelaUpdateError(VelaCoreL10n.string("updater.error.sha256_mismatch"), isSecurityFailure: true)
                }
                VelaDiagnosticLog.log("updater", level: "WARN", "Mirror archive SHA-256 mismatch source=\(candidate.label); failing over to next candidate")
                lastErr = VelaUpdateError(VelaCoreL10n.string("updater.error.mirror_checksum_failed"))
            } catch is CancellationError {
                throw CancellationError()
            } catch let updErr as VelaUpdateError where updErr.isSecurityFailure && candidate.isDirect {
                VelaDiagnosticLog.log("updater", level: "ERROR", "Direct download security failure: \(updErr.localizedDescription)")
                throw updErr
            } catch {
                VelaDiagnosticLog.log("updater", level: "WARN", "Download failed source=\(candidate.label) hasMore=\(hasMore): \(error.localizedDescription)")
                lastErr = error
            }
        }
        VelaDiagnosticLog.log("updater", level: "ERROR", "All update download candidates exhausted for version=\(release.version)")
        throw lastErr ?? VelaUpdateError(VelaCoreL10n.string("updater.error.all_download_sources_unavailable"))
    }

    private func probeSingleCandidate(
        _ candidate: VelaDownloadCandidate,
        headers: [String: String]
    ) async -> VelaProbeScore? {
        let validator: @Sendable (URL) -> Bool = if candidate.isDirect {
            Self.isAllowedDownloadURL
        } else {
            { url in Self.isAllowedMirrorURL(url, mirrorHost: candidate.label, allowRawFeed: false) }
        }
        guard validator(candidate.url) else { return nil }
        var req = URLRequest(url: candidate.url)
        req.timeoutInterval = Self.probeRangeTimeout
        for (k, v) in headers { req.setValue(v, forHTTPHeaderField: k) }
        req.setValue("bytes=0-\(Self.probeRangeBytes - 1)", forHTTPHeaderField: "Range")
        req.setValue("identity", forHTTPHeaderField: "Accept-Encoding")

        let start = CFAbsoluteTimeGetCurrent()
        let delegate = VelaPinnedRedirectDelegate(validator: validator)
        do {
            let (asyncBytes, response) = try await session.bytes(for: req, delegate: delegate)
            guard !delegate.didRejectRedirect,
                  let http = response as? HTTPURLResponse,
                  let finalURL = http.url,
                  validator(finalURL),
                  http.statusCode == 206 || http.statusCode == 200 else {
                return nil
            }
            var received = 0
            for try await _ in asyncBytes {
                received += 1
                if received >= Self.probeRangeBytes { break }
            }
            guard received > 0 else { return nil }
            let elapsed = max(0.001, CFAbsoluteTimeGetCurrent() - start)
            let rate = Int64(Double(received) / elapsed)
            return VelaProbeScore(candidateId: candidate.id, bytesPerSecond: rate, elapsedSeconds: elapsed)
        } catch {
            return nil
        }
    }

    private func rankCandidatesByLiveProbe(
        _ candidates: [VelaDownloadCandidate],
        headers: [String: String]
    ) async -> [VelaDownloadCandidate] {
        guard candidates.count > 1 else { return candidates }
        let toProbe = Array(candidates.prefix(4))
        let state = NSLock()
        var scores: [String: VelaProbeScore] = [:]
        var failedIds: Set<String> = []

        await withTaskGroup(of: (String, VelaProbeScore?).self) { group in
            for cand in toProbe {
                group.addTask {
                    let score = await self.probeSingleCandidate(cand, headers: headers)
                    return (cand.id, score)
                }
            }
            var gotWinnerAt: CFAbsoluteTime?
            for await (id, score) in group {
                state.withLock {
                    if let score {
                        scores[id] = score
                    } else {
                        failedIds.insert(id)
                    }
                }
                if score != nil && gotWinnerAt == nil {
                    gotWinnerAt = CFAbsoluteTimeGetCurrent()
                    // Give peer mirrors a brief grace window to complete, then stop waiting on dead ones.
                    group.addTask {
                        try? await Task.sleep(for: .milliseconds(Int(Self.probeCollectGraceSeconds * 1000)))
                        return ("__grace_done__", nil)
                    }
                }
                if id == "__grace_done__" {
                    group.cancelAll()
                    break
                }
            }
        }
        let ranked = Self.rankCandidatesWithProbeScores(candidates, scores: scores, failedProbeIds: failedIds)
        if let top = ranked.first {
            VelaDiagnosticLog.log("updater", "Mirror probe ranked top=\(top.label) scored=\(scores.count) failed=\(failedIds.count) total=\(candidates.count)")
        }
        return ranked
    }

    /// Streams metadata/API payloads incrementally via `URLSession.bytes(for:delegate:)` with a strict
    /// byte ceiling and per-request redirect host pinning so oversized/untrusted responses abort immediately.
    private func downloadBytes(
        _ url: URL,
        limit: Int,
        headers: [String: String] = [:],
        timeout: TimeInterval = VelaUpdater.directProbeTimeout,
        validator: @escaping @Sendable (URL) -> Bool = VelaUpdater.isAllowedMetadataURL
    ) async throws -> Data {
        guard validator(url) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.metadata_url_not_allowlisted"), isSecurityFailure: true)
        }
        if let customByteFetcher {
            return try await customByteFetcher(url, limit, headers, validator)
        }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        request.setValue("no-cache", forHTTPHeaderField: "Cache-Control")
        for (field, value) in headers {
            request.setValue(value, forHTTPHeaderField: field)
        }
        let delegate = VelaPinnedRedirectDelegate(validator: validator)
        let (asyncBytes, response) = try await session.bytes(for: request, delegate: delegate)
        if delegate.didRejectRedirect {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.redirect_untrusted"), isSecurityFailure: true)
        }
        guard let http = response as? HTTPURLResponse,
              let finalURL = http.url,
              validator(finalURL) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.invalid_server_response"), isSecurityFailure: true)
        }
        guard http.statusCode == 200 else {
            if http.statusCode == 404 {
                throw VelaUpdateError(VelaCoreL10n.string("updater.error.channel_manifest_not_published"))
            }
            throw VelaUpdateError(VelaCoreL10n.format("updater.error.server_status_code_format", http.statusCode))
        }
        if http.expectedContentLength > 0 && http.expectedContentLength > Int64(limit) {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.metadata_too_large"))
        }

        var buffer = Data()
        let initialCap = http.expectedContentLength > 0 ? min(limit, Int(http.expectedContentLength)) : min(limit, 16 * 1024)
        buffer.reserveCapacity(initialCap)
        for try await byte in asyncBytes {
            if buffer.count >= limit {
                throw VelaUpdateError(VelaCoreL10n.string("updater.error.metadata_too_large"))
            }
            buffer.append(byte)
        }
        return buffer
    }

    /// Chunk-streaming archive downloader backed by `URLSessionDataDelegate` so large release ZIPs
    /// incur zero per-byte async overhead while enforcing per-hop redirect pinning, live throughput/stall
    /// watchdog failover, and incremental SHA-256 hashing.
    private final class StreamingArchiveDelegate: NSObject, URLSessionDataDelegate, @unchecked Sendable {
        private let validator: @Sendable (URL) -> Bool
        private let sourceId: String
        private let sourceLabel: String
        private let onProgress: (@Sendable (VelaDownloadProgress) -> Void)?
        private let fileURL: URL
        private var fileHandle: FileHandle?
        private var hasher = SHA256()
        private var watchdog: VelaDownloadSpeedWatchdog
        private var downloadedBytes: Int64 = 0
        private var totalBytes: Int64 = -1
        private var lastReportAt: Double = 0
        private let lock = NSLock()
        private var continuation: CheckedContinuation<(URL, String), Error>?
        private var finished = false
        private var activeTask: URLSessionDataTask?
        private var customError: Error?

        init(
            fileURL: URL,
            validator: @escaping @Sendable (URL) -> Bool,
            sourceId: String,
            sourceLabel: String,
            enforceMinThroughput: Bool,
            onProgress: (@Sendable (VelaDownloadProgress) -> Void)?
        ) {
            self.fileURL = fileURL
            self.validator = validator
            self.sourceId = sourceId
            self.sourceLabel = sourceLabel
            self.onProgress = onProgress
            self.watchdog = VelaDownloadSpeedWatchdog(
                startedAt: CFAbsoluteTimeGetCurrent(),
                enforceMinThroughput: enforceMinThroughput
            )
            super.init()
        }

        func start(
            request: URLRequest,
            continuation: CheckedContinuation<(URL, String), Error>
        ) -> URLSession {
            let config = URLSessionConfiguration.ephemeral
            config.requestCachePolicy = .reloadIgnoringLocalCacheData
            config.timeoutIntervalForRequest = VelaUpdater.downloadRequestTimeout
            config.timeoutIntervalForResource = 300
            let queue = OperationQueue()
            queue.maxConcurrentOperationCount = 1
            let dlSession = URLSession(configuration: config, delegate: self, delegateQueue: queue)
            lock.withLock {
                self.continuation = continuation
                let task = dlSession.dataTask(with: request)
                self.activeTask = task
                task.resume()
            }
            return dlSession
        }

        func cancel() {
            let task = lock.withLock { () -> URLSessionDataTask? in
                if customError == nil {
                    customError = CancellationError()
                }
                return activeTask
            }
            task?.cancel()
        }

        private func finish(with result: Result<(URL, String), Error>) {
            let cont: CheckedContinuation<(URL, String), Error>? = lock.withLock {
                guard !finished else { return nil }
                finished = true
                try? fileHandle?.close()
                fileHandle = nil
                if case .failure = result {
                    try? FileManager.default.removeItem(at: fileURL)
                }
                let c = continuation
                continuation = nil
                return c
            }
            cont?.resume(with: result)
        }

        func urlSession(
            _ session: URLSession,
            task: URLSessionTask,
            willPerformHTTPRedirection response: HTTPURLResponse,
            newRequest request: URLRequest,
            completionHandler: @escaping (URLRequest?) -> Void
        ) {
            if let url = request.url, validator(url) {
                completionHandler(request)
            } else {
                lock.withLock {
                    customError = VelaUpdateError(VelaCoreL10n.string("updater.error.redirect_blocked"), isSecurityFailure: true)
                }
                completionHandler(nil)
            }
        }

        func urlSession(
            _ session: URLSession,
            dataTask: URLSessionDataTask,
            didReceive response: URLResponse,
            completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
        ) {
            guard let http = response as? HTTPURLResponse,
                  let finalURL = http.url,
                  validator(finalURL) else {
                lock.withLock { customError = VelaUpdateError(VelaCoreL10n.string("updater.error.invalid_server_response"), isSecurityFailure: true) }
                completionHandler(.cancel)
                return
            }
            guard http.statusCode == 200 else {
                let msg = http.statusCode == 404
                    ? VelaCoreL10n.string("updater.error.channel_manifest_not_published")
                    : VelaCoreL10n.format("updater.error.server_status_code_format", http.statusCode)
                lock.withLock { customError = VelaUpdateError(msg) }
                completionHandler(.cancel)
                return
            }
            FileManager.default.createFile(atPath: fileURL.path, contents: nil)
            guard let fh = try? FileHandle(forWritingTo: fileURL) else {
                lock.withLock { customError = VelaUpdateError(VelaCoreL10n.string("updater.error.temp_file_create_failed")) }
                completionHandler(.cancel)
                return
            }
            let now = CFAbsoluteTimeGetCurrent()
            lock.withLock {
                self.fileHandle = fh
                self.totalBytes = http.expectedContentLength
                self.watchdog = VelaDownloadSpeedWatchdog(
                    startedAt: now,
                    enforceMinThroughput: self.watchdog.enforceMinThroughput
                )
            }
            completionHandler(.allow)
        }

        func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
            let now = CFAbsoluteTimeGetCurrent()
            var slowMessage: String?
            var progressSnapshot: VelaDownloadProgress?
            var writeError: Error?

            lock.withLock {
                guard !finished, let fh = fileHandle else { return }
                do {
                    try fh.write(contentsOf: data)
                } catch {
                    writeError = error
                    return
                }
                hasher.update(data: data)
                downloadedBytes += Int64(data.count)
                if let reason = watchdog.onChunk(now: now, bytesRead: data.count) {
                    slowMessage = VelaCoreL10n.format("updater.download.slow_switch_format", sourceLabel, reason)
                    customError = VelaUpdateError(slowMessage!, isSlowSource: true)
                    return
                }
                if now - lastReportAt >= 0.25 || (totalBytes > 0 && downloadedBytes >= totalBytes) {
                    lastReportAt = now
                    let frac: Double? = totalBytes > 0
                        ? min(1.0, max(0.0, Double(downloadedBytes) / Double(totalBytes)))
                        : nil
                    progressSnapshot = VelaDownloadProgress(
                        fraction: frac,
                        downloadedBytes: downloadedBytes,
                        totalBytes: totalBytes,
                        bytesPerSecond: watchdog.currentBytesPerSecond(now: now),
                        sourceId: sourceId,
                        sourceLabel: sourceLabel
                    )
                }
            }
            if let writeError {
                lock.withLock { customError = writeError }
                dataTask.cancel()
                return
            }
            if slowMessage != nil {
                dataTask.cancel()
                return
            }
            if let snap = progressSnapshot {
                onProgress?(snap)
            }
        }

        func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
            defer { session.finishTasksAndInvalidate() }
            if let overrideErr = lock.withLock({ customError }) {
                finish(with: .failure(overrideErr))
                return
            }
            if let error {
                finish(with: .failure(error))
                return
            }
            let shaHex: String = lock.withLock {
                hasher.finalize().map { String(format: "%02x", $0) }.joined()
            }
            finish(with: .success((fileURL, shaHex)))
        }
    }

    private func streamDownloadAndHash(
        _ url: URL,
        headers: [String: String] = [:],
        validator: @escaping @Sendable (URL) -> Bool = VelaUpdater.isAllowedDownloadURL,
        sourceId: String,
        sourceLabel: String,
        enforceMinThroughput: Bool,
        onProgress: (@Sendable (VelaDownloadProgress) -> Void)?
    ) async throws -> (URL, String) {
        guard validator(url) else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.download_url_not_allowlisted"), isSecurityFailure: true)
        }
        onProgress?(VelaDownloadProgress(
            fraction: nil,
            downloadedBytes: 0,
            totalBytes: -1,
            bytesPerSecond: 0,
            sourceId: sourceId,
            sourceLabel: sourceLabel
        ))
        var request = URLRequest(url: url)
        request.timeoutInterval = Self.downloadRequestTimeout
        for (field, value) in headers {
            request.setValue(value, forHTTPHeaderField: field)
        }
        let tempURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-update-\(UUID().uuidString).zip")
        let delegate = StreamingArchiveDelegate(
            fileURL: tempURL,
            validator: validator,
            sourceId: sourceId,
            sourceLabel: sourceLabel,
            enforceMinThroughput: enforceMinThroughput,
            onProgress: onProgress
        )
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                _ = delegate.start(request: request, continuation: continuation)
            }
        } onCancel: {
            delegate.cancel()
        }
    }

    private static func signingMode(for staticCode: SecStaticCode) -> SigningMode {
        var requirement: SecRequirement?
        guard SecCodeCopyDesignatedRequirement(staticCode, [], &requirement) == errSecSuccess,
              let requirement,
              let info = try? signingInfo(staticCode),
              let certs = info[kSecCodeInfoCertificates as String] as? [SecCertificate],
              let leaf = certs.first else {
            return .adHoc
        }
        let bundleId = info[kSecCodeInfoIdentifier as String] as? String
        var commonName: CFString?
        if SecCertificateCopyCommonName(leaf, &commonName) == errSecSuccess,
           let name = commonName as String?,
           isLocalSignerCommonName(name) {
            return .localSigner(requirement: requirement, bundleId: bundleId, signerName: name)
        }
        return .releaseSigned(requirement: requirement, bundleId: bundleId)
    }

    private func runningSigningMode() -> SigningMode {
        if let signingModeOverride {
            return signingModeOverride
        }
        guard bundleURL.pathExtension == "app" else { return .adHoc }
        var running: SecCode?
        var staticCode: SecStaticCode?
        guard SecCodeCopySelf([], &running) == errSecSuccess, let running,
              SecCodeCopyStaticCode(running, [], &staticCode) == errSecSuccess, let staticCode else {
            return .adHoc
        }
        return Self.signingMode(for: staticCode)
    }

    private static func signingInfo(_ code: SecStaticCode) throws -> [String: Any] {
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(code, SecCSFlags(rawValue: kSecCSSigningInformation), &info) == errSecSuccess,
              let dict = info as? [String: Any] else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.codesign_metadata_parse_failed"))
        }
        return dict
    }

    /// Verifies that an extracted `.app`'s Info.plist matches BOTH `release.version`
    /// (`CFBundleShortVersionString`) and `release.build` (`CFBundleVersion`).
    public static func verifyBundlePlist(_ plist: [String: Any]?, matches release: VelaReleaseManifest) throws {
        guard plist?["CFBundleShortVersionString"] as? String == release.version else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.version_mismatch"))
        }
        guard plist?["CFBundleVersion"] as? String == release.build else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.build_mismatch"))
        }
    }

    /// Verifies structural code-signature integrity, Bundle Identifier, and plist version/build
    /// of an extracted community (ad-hoc or release) `.app` before local re-signing.
    public static func verifyCommunityBundle(
        at url: URL,
        expectedBundleId: String = bundleIdentifier,
        release: VelaReleaseManifest
    ) throws {
        var code: SecStaticCode?
        guard SecStaticCodeCreateWithPath(url as CFURL, [], &code) == errSecSuccess, let code,
              SecStaticCodeCheckValidity(code, validationFlags, nil) == errSecSuccess else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.code_integrity_failed"))
        }
        let info = try signingInfo(code)
        let plist = info[kSecCodeInfoPList as String] as? [String: Any]
        guard plist?["CFBundleIdentifier"] as? String == expectedBundleId else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.bundle_id_mismatch"))
        }
        if let actualId = info[kSecCodeInfoIdentifier as String] as? String,
           actualId != expectedBundleId {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.codesign_id_mismatch"))
        }
        try verifyBundlePlist(plist, matches: release)
    }

    /// Re-signs a staged `.app` bundle with the user's persistent local code-signing identity
    /// so macOS TCC preserves Accessibility and Screen Recording permissions across in-place updates.
    public static func resignWithLocalSigner(
        at bundleURL: URL,
        identity: String = localSignerCommonName,
        bundleId: String = bundleIdentifier
    ) throws {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        proc.arguments = [
            "--force",
            "--sign", identity,
            "--timestamp=none",
            "--identifier", bundleId,
            bundleURL.path,
        ]
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        let errPipe = Pipe()
        proc.standardError = errPipe
        try proc.run()
        proc.waitUntilExit()
        guard proc.terminationStatus == 0 else {
            let msg = String(data: errPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            throw VelaUpdateError(VelaCoreL10n.format("updater.error.local_resign_failed_format", msg.trimmingCharacters(in: .whitespacesAndNewlines)))
        }
    }

    private static func verifySignedBundle(
        at url: URL,
        requirement: SecRequirement,
        expectedBundleId: String?,
        release: VelaReleaseManifest
    ) throws {
        var code: SecStaticCode?
        guard SecStaticCodeCreateWithPath(url as CFURL, [], &code) == errSecSuccess, let code,
              SecStaticCodeCheckValidity(code, validationFlags, requirement) == errSecSuccess else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.signature_mismatch"))
        }
        let info = try signingInfo(code)
        if let expectedBundleId,
           let actualId = info[kSecCodeInfoIdentifier as String] as? String,
           actualId != expectedBundleId {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.bundle_id_mismatch_current"))
        }
        let plist = info[kSecCodeInfoPList as String] as? [String: Any]
        try verifyBundlePlist(plist, matches: release)
    }

    /// Verifies that `candidateBundleURL` satisfies `referenceBundleURL`'s exact designated
    /// requirement (the same check macOS TCC performs to preserve permissions across updates).
    public static func verifyBundle(_ candidateBundleURL: URL, satisfiesDesignatedRequirementOf referenceBundleURL: URL, release: VelaReleaseManifest) throws {
        var refCode: SecStaticCode?
        var requirement: SecRequirement?
        guard SecStaticCodeCreateWithPath(referenceBundleURL as CFURL, [], &refCode) == errSecSuccess,
              let refCode,
              SecCodeCopyDesignatedRequirement(refCode, [], &requirement) == errSecSuccess,
              let requirement else {
            throw VelaUpdateError(VelaCoreL10n.string("updater.error.reference_requirement_failed"))
        }
        let refInfo = try signingInfo(refCode)
        let expectedBundleId = refInfo[kSecCodeInfoIdentifier as String] as? String
        try verifySignedBundle(
            at: candidateBundleURL,
            requirement: requirement,
            expectedBundleId: expectedBundleId,
            release: release
        )
    }

    private static func extractZipArchive(_ archive: URL, into directory: URL) throws {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
        proc.arguments = ["-x", "-k", archive.path, directory.path]
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        let errPipe = Pipe()
        proc.standardError = errPipe
        try proc.run()
        proc.waitUntilExit()
        guard proc.terminationStatus == 0 else {
            let errText = String(data: errPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            throw VelaUpdateError(VelaCoreL10n.format("updater.error.unzip_failed_format", errText.trimmingCharacters(in: .whitespacesAndNewlines)))
        }
    }

    private static func findExtractedAppBundle(in directory: URL) throws -> URL? {
        let items = try FileManager.default.contentsOfDirectory(
            at: directory,
            includingPropertiesForKeys: [.isDirectoryKey, .isSymbolicLinkKey],
            options: [.skipsHiddenFiles]
        )
        for item in items where item.pathExtension == "app" {
            let values = try item.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
            if values.isDirectory == true && values.isSymbolicLink == false {
                return item
            }
        }
        return nil
    }

    private static func clearQuarantine(at url: URL) {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/xattr")
        proc.arguments = ["-dr", "com.apple.quarantine", url.path]
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        try? proc.run()
        proc.waitUntilExit()
    }

    private static func atomicSwap(_ a: URL, _ b: URL) throws {
        guard renamex_np(a.path, b.path, UInt32(RENAME_SWAP)) == 0 else {
            throw posixError()
        }
    }

    private static func posixError() -> POSIXError {
        POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }
}

// MARK: - Observable Update Store (Background Check & Autonomous Idle Auto-Install)

@MainActor
public final class VelaUpdateStore: ObservableObject {
    public static let checkInterval: TimeInterval = 24 * 60 * 60

    private static let channelKey = "vela.updates.channel.v1"
    private static let lastCheckKey = "vela.updates.lastCheckAt.v1"
    private static let autoCheckKey = "vela.updates.autoCheck.v1"
    private static let autoInstallKey = "vela.updates.autoInstall.v1"

    @Published public var channel: VelaUpdateChannel {
        didSet {
            guard channel != oldValue else { return }
            defaults.set(channel.rawValue, forKey: Self.channelKey)
            cancelIdleWait()
            lastAutoInstallAttemptKey = nil
            availableRelease = nil
            statusMessage = nil
            errorMessage = nil
            hasChecked = false
        }
    }

    @Published public var autoCheckEnabled: Bool {
        didSet {
            defaults.set(autoCheckEnabled, forKey: Self.autoCheckKey)
            if !autoCheckEnabled {
                backgroundTask?.cancel()
                backgroundTask = nil
            }
        }
    }

    @Published public var autoInstallEnabled: Bool {
        didSet {
            defaults.set(autoInstallEnabled, forKey: Self.autoInstallKey)
            if autoInstallEnabled {
                if availableRelease != nil && !isInstalling {
                    evaluatePendingAutoInstall()
                }
            } else {
                cancelIdleWait()
            }
        }
    }

    @Published public private(set) var availableRelease: VelaReleaseManifest?
    @Published public private(set) var installableInPlace: Bool = false
    @Published public private(set) var isChecking: Bool = false
    @Published public private(set) var isInstalling: Bool = false
    @Published public private(set) var isPendingIdleInstall: Bool = false
    @Published public private(set) var downloadProgress: VelaDownloadProgress?
    @Published public private(set) var hasChecked: Bool = false
    @Published public private(set) var lastCheckedAt: Date?
    @Published public private(set) var statusMessage: String?
    @Published public private(set) var errorMessage: String?

    public var hasActiveSessionProvider: (@MainActor () -> Bool)?
    public var userIdleSecondsProvider: @Sendable () -> TimeInterval = VelaUpdater.systemUserIdleSeconds
    public var parentDirectoryWritableProvider: @Sendable (URL) -> Bool = VelaUpdater.isParentDirectoryWritable(for:)
    public var relaunchHandler: @MainActor (URL) -> Void = { VelaUpdater.relaunchBundle(at: $0) }
    public var idleRecheckInterval: Duration = .seconds(Int(VelaUpdater.pendingIdleRecheckInterval))
    public var autoInstallActionForTest: (@Sendable (VelaReleaseManifest) async throws -> Void)?

    private var skippedDownloadSources: Set<String> = []
    private var lastAutoInstallAttemptKey: String?

    public let isAdHocBuild: Bool
    public let isLocalSignerBuild: Bool
    public let currentVersion: String
    public let currentBuild: String

    private let defaults: UserDefaults
    private let updater: VelaUpdater
    private var activeTask: Task<Void, Never>?
    private var backgroundTask: Task<Void, Never>?
    private var idleWaitTask: Task<Void, Never>?

    public init(
        defaults: UserDefaults = .standard,
        updater: VelaUpdater = VelaUpdater(),
        currentVersion: String? = nil,
        currentBuild: String? = nil
    ) {
        self.defaults = defaults
        self.updater = updater
        self.currentVersion = currentVersion ?? VelaUpdater.currentAppVersion()
        self.currentBuild = currentBuild ?? VelaUpdater.currentAppBuild()
        let stablySigned = updater.isStablySignedApp()
        self.isAdHocBuild = !stablySigned
        self.isLocalSignerBuild = updater.isLocalSignerSigned()
        self.installableInPlace = stablySigned

        if let rawChannel = defaults.string(forKey: Self.channelKey),
           let parsed = VelaUpdateChannel(rawValue: rawChannel) {
            self.channel = parsed
        } else {
            self.channel = VelaSemVer.parse(self.currentVersion)?.isPrerelease == true ? .prerelease : .stable
        }

        self.autoCheckEnabled = defaults.object(forKey: Self.autoCheckKey) as? Bool ?? true
        self.autoInstallEnabled = defaults.object(forKey: Self.autoInstallKey) as? Bool ?? true
        if let ts = defaults.object(forKey: Self.lastCheckKey) as? Double {
            self.lastCheckedAt = Date(timeIntervalSince1970: ts)
        }
    }

    deinit {
        activeTask?.cancel()
        backgroundTask?.cancel()
        idleWaitTask?.cancel()
    }

    public var hasAvailableUpdate: Bool {
        availableRelease != nil
    }

    private static func releaseKey(_ release: VelaReleaseManifest) -> String {
        "\(release.version)+\(release.build)"
    }

    private func cancelIdleWait() {
        idleWaitTask?.cancel()
        idleWaitTask = nil
        isPendingIdleInstall = false
    }

    public func shouldAutoCheck(now: Date = Date()) -> Bool {
        guard autoCheckEnabled else { return false }
        guard let lastCheckedAt else { return true }
        return now.timeIntervalSince(lastCheckedAt) >= Self.checkInterval
    }

    /// Schedules a continuous cancellable background update check loop.
    public func scheduleBackgroundCheck(
        initialDelay: Duration = .seconds(25),
        pollInterval: Duration = .seconds(Int(VelaUpdater.backgroundPollInterval))
    ) {
        guard backgroundTask == nil, autoCheckEnabled else { return }
        backgroundTask = Task { @MainActor [weak self] in
            var delay = initialDelay
            while !Task.isCancelled {
                do {
                    try await Task.sleep(for: delay)
                } catch {
                    return
                }
                guard let self, !Task.isCancelled, self.autoCheckEnabled else { return }
                if self.shouldAutoCheck() && !self.isChecking && !self.isInstalling {
                    self.checkForUpdates(userInitiated: false)
                }
                delay = pollInterval
            }
        }
    }

    /// Re-evaluates a pending auto-install immediately after a remote or agent session disconnects.
    public func notifySessionEnded() {
        guard !isInstalling else { return }
        guard isPendingIdleInstall || (availableRelease != nil && autoInstallEnabled) else { return }
        evaluatePendingAutoInstall()
    }

    /// Evaluates whether a discovered update should wait for idle, skip, or install autonomously.
    public func evaluatePendingAutoInstall() {
        guard !isInstalling else { return }
        guard let release = availableRelease else {
            cancelIdleWait()
            return
        }
        let releaseKey = Self.releaseKey(release)
        let decision = VelaUpdater.decideAutoUpdateAction(
            autoInstallEnabled: autoInstallEnabled,
            hasAvailableRelease: true,
            installableInPlace: installableInPlace,
            isParentDirectoryWritable: parentDirectoryWritableProvider(updater.bundleURL),
            hasActiveSession: hasActiveSessionProvider?() ?? false,
            userIdleSeconds: userIdleSecondsProvider(),
            alreadyAttemptedThisRelease: lastAutoInstallAttemptKey == releaseKey
        )
        switch decision {
        case .installNow:
            lastAutoInstallAttemptKey = releaseKey
            cancelIdleWait()
            VelaDiagnosticLog.log(
                "updater",
                "Starting autonomous idle auto-update version=\(release.version) build=\(release.build)"
            )
            performInstall(release: release, excludeSources: [], isAutoInstall: true)
        case .waitForIdle:
            isPendingIdleInstall = true
            statusMessage = VelaCoreL10n.format("updater.status.found_wait_idle_format", release.version)
            startIdleWaitLoopIfNeeded()
        case .skipParentNotWritable:
            cancelIdleWait()
            statusMessage = VelaCoreL10n.format("updater.status.found_not_writable_format", release.version)
        case .skipNotInstallable, .skipDisabled, .skipUpToDate:
            cancelIdleWait()
        }
    }

    private func startIdleWaitLoopIfNeeded() {
        guard idleWaitTask == nil else { return }
        idleWaitTask = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                let delay = self.idleRecheckInterval
                do {
                    try await Task.sleep(for: delay)
                } catch {
                    return
                }
                guard !Task.isCancelled else { return }
                guard self.isPendingIdleInstall,
                      self.autoInstallEnabled,
                      !self.isInstalling,
                      self.availableRelease != nil else {
                    self.idleWaitTask = nil
                    return
                }
                self.evaluatePendingAutoInstall()
                if !self.isPendingIdleInstall {
                    self.idleWaitTask = nil
                    return
                }
            }
        }
    }

    public func checkForUpdates(userInitiated: Bool) {
        guard !isChecking, !isInstalling else { return }
        isChecking = true
        if userInitiated {
            errorMessage = nil
            statusMessage = nil
        }

        let targetChannel = channel
        let updater = self.updater
        activeTask = Task { @MainActor [weak self] in
            defer { self?.isChecking = false }
            do {
                let result = try await updater.checkForUpdates(channel: targetChannel)
                guard let self, self.channel == targetChannel else { return }
                self.availableRelease = result.release
                self.installableInPlace = result.installableInPlace
                self.hasChecked = true
                let now = Date()
                self.lastCheckedAt = now
                self.defaults.set(now.timeIntervalSince1970, forKey: Self.lastCheckKey)
                self.errorMessage = nil
                if let rel = result.release {
                    let buildSuffix = rel.build.isEmpty ? "" : " (build \(rel.build))"
                    self.statusMessage = result.installableInPlace
                        ? VelaCoreL10n.format("updater.status.found_version_format", rel.version, buildSuffix)
                        : VelaCoreL10n.format("updater.status.manual_download_format", rel.version, buildSuffix)
                    self.evaluatePendingAutoInstall()
                } else {
                    self.cancelIdleWait()
                    self.lastAutoInstallAttemptKey = nil
                    self.statusMessage = VelaCoreL10n.format("updater.status.up_to_date_format", self.currentVersion, self.currentBuild)
                }
            } catch {
                guard let self else { return }
                if userInitiated {
                    self.errorMessage = error.localizedDescription
                    self.statusMessage = nil
                }
            }
        }
    }

    public func installOrOpenDownload(excludeSources: Set<String> = []) {
        guard let release = availableRelease else {
            openReleasePage()
            return
        }
        guard installableInPlace else {
            openReleasePage()
            return
        }
        if isInstalling && excludeSources.isEmpty { return }
        lastAutoInstallAttemptKey = nil
        cancelIdleWait()
        performInstall(release: release, excludeSources: excludeSources, isAutoInstall: false)
    }

    private func performInstall(
        release: VelaReleaseManifest,
        excludeSources: Set<String>,
        isAutoInstall: Bool
    ) {
        activeTask?.cancel()
        isInstalling = true
        skippedDownloadSources = excludeSources
        downloadProgress = nil
        errorMessage = nil
        if let autoInstallActionForTest, isAutoInstall {
            statusMessage = VelaCoreL10n.string("updater.status.installing_silently")
            let bundleURL = updater.bundleURL
            activeTask = Task { @MainActor [weak self] in
                do {
                    try await autoInstallActionForTest(release)
                    guard let self else { return }
                    self.statusMessage = VelaCoreL10n.string("updater.status.complete_relaunching")
                    self.isInstalling = false
                    self.relaunchHandler(bundleURL)
                } catch is CancellationError {
                    return
                } catch {
                    guard let self else { return }
                    self.errorMessage = error.localizedDescription
                    self.statusMessage = nil
                    self.isInstalling = false
                }
            }
            return
        }

        statusMessage = excludeSources.isEmpty
            ? VelaCoreL10n.string("updater.download.selecting_mirror")
            : VelaCoreL10n.string("updater.download.switching_mirror")

        let updater = self.updater
        activeTask = Task { @MainActor [weak self] in
            do {
                _ = try await updater.installInPlace(
                    release,
                    excludeSources: excludeSources,
                    onProgress: { [weak self] prog in
                        Task { @MainActor [weak self] in
                            guard let self, self.isInstalling else { return }
                            self.downloadProgress = prog
                            self.statusMessage = prog.formatStatusLine()
                        }
                    }
                )
                guard let self else { return }
                self.statusMessage = VelaCoreL10n.string("updater.status.complete_relaunching")
                self.isInstalling = false
                self.relaunchHandler(updater.bundleURL)
            } catch is CancellationError {
                return
            } catch {
                guard let self else { return }
                self.errorMessage = error.localizedDescription
                self.statusMessage = nil
                self.isInstalling = false
            }
        }
    }

    public func switchDownloadSource() {
        guard isInstalling else { return }
        var next = skippedDownloadSources
        if let currentId = downloadProgress?.sourceId, !currentId.isEmpty {
            next.insert(currentId)
        }
        installOrOpenDownload(excludeSources: next)
    }

    public func openReleasePage() {
        NSWorkspace.shared.open(VelaUpdater.releasePageURL(for: availableRelease))
    }

    /// Preview helper for deterministic UI snapshot rendering without touching UserDefaults or network.
    public static func previewInstance(
        version: String = VelaUpdater.defaultVersion,
        build: String = VelaUpdater.defaultBuild,
        availableRelease: VelaReleaseManifest? = nil,
        statusMessage: String? = VelaCoreL10n.format("updater.status.up_to_date_format", VelaUpdater.defaultVersion, VelaUpdater.defaultBuild)
    ) -> VelaUpdateStore {
        let suite = UserDefaults(suiteName: "app.vela.preview.\(UUID().uuidString)") ?? .standard
        let store = VelaUpdateStore(defaults: suite, currentVersion: version, currentBuild: build)
        store.availableRelease = availableRelease
        store.statusMessage = statusMessage
        store.hasChecked = true
        return store
    }
}
