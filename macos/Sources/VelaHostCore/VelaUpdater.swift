import AppKit
import Combine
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
        guard !raw.isEmpty else { return nil }
        let withoutBuild: Substring
        if let plus = raw.firstIndex(of: "+") {
            let buildRaw = raw[raw.index(after: plus)...]
            guard isValidIdentifierSequence(buildRaw) else { return nil }
            withoutBuild = raw[..<plus]
        } else {
            withoutBuild = raw[...]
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
        case .stable: return "正式版 Stable"
        case .prerelease: return "抢先测试版 RC"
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
    public let signature: String?

    private enum CodingKeys: String, CodingKey {
        case version
        case build
        case url
        case sha256
        case notes
        case minMacos
        case minMacosSnake = "min_macos"
        case signature
        case ed25519Signature = "ed25519_signature"
    }

    public init(
        version: String,
        build: String,
        url: URL,
        sha256: String,
        notes: String,
        minMacos: String? = nil,
        signature: String? = nil
    ) {
        self.version = version
        self.build = build
        self.url = url
        self.sha256 = sha256
        self.notes = notes
        self.minMacos = minMacos
        self.signature = signature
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
        signature = (try? container.decodeIfPresent(String.self, forKey: .signature))
            ?? (try? container.decodeIfPresent(String.self, forKey: .ed25519Signature))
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
    public init(_ message: String) {
        self.errorDescription = message
    }
}

public enum VelaSigningModeSummary: Equatable, Sendable {
    case releaseSigned
    case localSigner(String)
    case adHoc
}

// MARK: - Transport Guard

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

// MARK: - Updater Core

public final class VelaUpdater: Sendable {
    public static let defaultVersion = "0.5.0"
    public static let defaultBuild = "5"
    public static let bundleIdentifier = "app.vela.host"
    public static let localSignerCommonName = "Vela Local Code Signing"
    public static let localSignerCommonNames: Set<String> = [
        "Vela Local Code Signing",
    ]
    public static let manifestAssetName = "vela-update-macos.json"
    public static let allowedDownloadHosts: Set<String> = [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    ]
    public static let allowedMetadataHosts: Set<String> = [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "api.github.com",
    ]
    /// Optional pinned Ed25519 release signing public key (hex or base64, 32 bytes decoded).
    /// When configured (or passed to `parseAndCompareManifest`), manifests MUST carry a valid
    /// Ed25519 signature verified by `core/vela-domain`'s `vela_domain_verify_manifest_ed25519`.
    public static let pinnedManifestPublicKeyHex: String? = nil
    public static let stableFeedURL = URL(string: "https://github.com/Surfire/Vela/releases/latest/download/vela-update-macos.json")!
    public static let releasesAPIURL = URL(string: "https://api.github.com/repos/Surfire/Vela/releases?per_page=10")!
    public static let repositoryURL = URL(string: "https://github.com/Surfire/Vela")!
    public static let licenseURL = URL(string: "https://github.com/Surfire/Vela/blob/main/LICENSE")!

    /// Validates that a release download URL uses HTTPS without embedded credentials and targets
    /// the strict GitHub release allowlist (`github.com` or `objects.githubusercontent.com`).
    public static func isAllowedDownloadURL(_ url: URL) -> Bool {
        guard url.scheme?.lowercased() == "https",
              url.user == nil,
              url.password == nil,
              let host = url.host?.lowercased(),
              !host.isEmpty else {
            return false
        }
        return allowedDownloadHosts.contains(host)
    }

    /// Validates that a metadata/API request URL uses HTTPS without credentials and targets
    /// `github.com`, `objects.githubusercontent.com`, or `api.github.com`.
    public static func isAllowedMetadataURL(_ url: URL) -> Bool {
        guard url.scheme?.lowercased() == "https",
              url.user == nil,
              url.password == nil,
              let host = url.host?.lowercased(),
              !host.isEmpty else {
            return false
        }
        return allowedMetadataHosts.contains(host)
    }

    /// Strict pinned check for community / local-signer in-place updates so they only
    /// accept archives hosted under the official `Surfire/Vela` GitHub Releases path.
    public static func isPinnedOfficialReleaseURL(_ url: URL) -> Bool {
        guard isAllowedDownloadURL(url),
              let host = url.host?.lowercased(),
              host == "github.com" else {
            return false
        }
        return url.path.hasPrefix("/Surfire/Vela/releases/")
    }

    /// Returns `true` when `commonName` matches Vela's persistent local code-signing identity.
    public static func isLocalSignerCommonName(_ commonName: String?) -> Bool {
        guard let name = commonName?.trimmingCharacters(in: .whitespacesAndNewlines),
              !name.isEmpty else {
            return false
        }
        return localSignerCommonNames.contains(name)
    }

    private enum SigningMode {
        case releaseSigned(requirement: SecRequirement, bundleId: String?)
        case localSigner(requirement: SecRequirement, bundleId: String?, signerName: String)
        case adHoc
    }

    private static let manifestByteLimit = 256 * 1024
    private static let releasesByteLimit = 1024 * 1024
    private static let validationFlags = SecCSFlags(
        rawValue: kSecCSCheckAllArchitectures | kSecCSCheckNestedCode | kSecCSStrictValidate
    )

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
    public let bundleURL: URL

    public init(bundleURL: URL = Bundle.main.bundleURL) {
        self.bundleURL = bundleURL
        let transport = VelaUpdateTransport()
        self.transport = transport
        let config = URLSessionConfiguration.default
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 20
        config.timeoutIntervalForResource = 300
        self.session = URLSession(configuration: config, delegate: transport, delegateQueue: nil)
    }

    deinit {
        session.finishTasksAndInvalidate()
    }

    // MARK: - Version & Signing Inspection

    public static func currentAppVersion(bundle: Bundle = .main) -> String {
        if let v = bundle.infoDictionary?["CFBundleShortVersionString"] as? String, !v.isEmpty {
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
           let oldBuild = UInt64(currentBuild),
           let newBuild = UInt64(candidateBuild) {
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

            let rawTag = entry.tag_name.trimmingCharacters(in: .whitespacesAndNewlines)
            let versionString = (rawTag.hasPrefix("v") || rawTag.hasPrefix("V"))
                ? String(rawTag.dropFirst())
                : rawTag
            guard let semVer = VelaSemVer.parse(versionString) else { continue }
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

    /// Deterministic canonical signing payload for embedded manifest signatures
    /// (`version|build|url|sha256_lowercase`).
    public static func canonicalManifestSigningPayload(for manifest: VelaReleaseManifest) -> Data {
        Data("\(manifest.version)|\(manifest.build)|\(manifest.url.absoluteString)|\(manifest.sha256.lowercased())".utf8)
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
        pinnedPublicKey: String? = VelaUpdater.pinnedManifestPublicKeyHex,
        detachedSignature: String? = nil
    ) throws -> VelaReleaseManifest? {
        let manifest = try JSONDecoder().decode(VelaReleaseManifest.self, from: data)
        guard let candidateSemVer = VelaSemVer.parse(manifest.version),
              let isNewer = compareVersions(
                currentVersion: currentVersion,
                currentBuild: currentBuild,
                candidateVersion: manifest.version,
                candidateBuild: manifest.build
              ),
              manifest.sha256.range(of: #"\A[0-9a-fA-F]{64}\z"#, options: .regularExpression) != nil,
              isAllowedDownloadURL(manifest.url) else {
            throw VelaUpdateError("更新清单格式无效、下载地址不受信任或缺少有效 SHA-256 校验。")
        }

        // Verify Ed25519 signature via `vela_domain_verify_manifest_ed25519` whenever a pinned key is present.
        if let key = pinnedPublicKey?.trimmingCharacters(in: .whitespacesAndNewlines), !key.isEmpty {
            if let detached = detachedSignature?.trimmingCharacters(in: .whitespacesAndNewlines), !detached.isEmpty {
                guard verifyManifestEd25519(publicKey: key, message: data, signature: detached) else {
                    throw VelaUpdateError("更新清单 Ed25519 签名校验失败。")
                }
            } else if let embedded = manifest.signature?.trimmingCharacters(in: .whitespacesAndNewlines), !embedded.isEmpty {
                let canonical = canonicalManifestSigningPayload(for: manifest)
                guard verifyManifestEd25519(publicKey: key, message: canonical, signature: embedded) else {
                    throw VelaUpdateError("更新清单 Ed25519 签名校验失败。")
                }
            } else {
                throw VelaUpdateError("更新清单缺少必需的 Ed25519 签名。")
            }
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

    // MARK: - Network Check

    public func checkForUpdates(channel: VelaUpdateChannel) async throws -> VelaUpdateCheckResult {
        let mode = runningSigningMode()
        let isAdHoc: Bool
        switch mode {
        case .releaseSigned, .localSigner:
            isAdHoc = false
        case .adHoc:
            isAdHoc = true
        }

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
                ]
            )
            guard let foundURL = Self.selectManifestAssetURL(
                fromReleasesJSON: releasesData,
                channel: .prerelease
            ) else {
                return VelaUpdateCheckResult(
                    release: nil,
                    installableInPlace: !isAdHoc,
                    isAdHocBuild: isAdHoc
                )
            }
            manifestURL = foundURL
        }

        let manifestData = try await downloadBytes(
            manifestURL,
            limit: Self.manifestByteLimit,
            headers: ["User-Agent": "VelaHost/\(Self.currentAppVersion())"]
        )
        let candidate = try Self.parseAndCompareManifest(
            manifestData,
            channel: channel,
            currentVersion: Self.currentAppVersion(),
            currentBuild: Self.currentAppBuild()
        )
        let canInstall: Bool
        switch mode {
        case .releaseSigned:
            canInstall = true
        case .localSigner:
            canInstall = candidate.map { Self.isPinnedOfficialReleaseURL($0.url) } ?? true
        case .adHoc:
            canInstall = false
        }
        return VelaUpdateCheckResult(
            release: candidate,
            installableInPlace: canInstall,
            isAdHocBuild: isAdHoc
        )
    }

    // MARK: - Verified Atomic In-Place Install (Release-Signed or Local-Signer .app)

    /// Downloads the release ZIP, verifies `CryptoKit.SHA256` strictly BEFORE touching the app bundle,
    /// validates (and in local-signer mode, automatically re-signs with the user's persistent local
    /// certificate so macOS TCC preserves permissions) against the running app's designated requirement,
    /// and atomically swaps the `.app` bundle with automatic rollback if post-swap verification fails.
    public func installInPlace(_ release: VelaReleaseManifest) async throws -> URL {
        guard bundleURL.pathExtension == "app" else {
            throw VelaUpdateError("当前非 .app 安装包运行，请前往 GitHub Releases 手动下载更新。")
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
            guard Self.isPinnedOfficialReleaseURL(release.url) else {
                throw VelaUpdateError("本地签名模式的原位更新仅允许从官方 GitHub Releases 下载。")
            }
            requirement = req
            expectedBundleId = bundleId
            localSignerName = signerName
        case .adHoc:
            throw VelaUpdateError("当前为 Ad-hoc 签名版本，请先运行 scripts/setup-local-signing.sh 绑定本机证书，或前往 GitHub Releases 手动下载更新。")
        }

        guard Self.isAllowedDownloadURL(release.url) else {
            throw VelaUpdateError("更新下载地址不在允许的 GitHub 域名白名单内。")
        }
        let archiveURL = try await downloadToTemporaryFile(release.url)
        defer { try? FileManager.default.removeItem(at: archiveURL) }

        let actualDigest = try Self.sha256Hex(of: archiveURL)
        guard actualDigest == release.sha256.lowercased() else {
            throw VelaUpdateError("安装包 SHA-256 校验失败，已中止更新。")
        }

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
            throw VelaUpdateError("另一个更新任务正在进行中。")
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
            throw VelaUpdateError("更新压缩包内未找到有效的 .app 应用包。")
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
                throw VelaUpdateError("更新验证与回滚均失败，原应用备份位于：\(stagedApp.path)")
            }
            keepBackup = false
            throw VelaUpdateError("新版本签名校验失败，已自动恢复原应用。\(error.localizedDescription)")
        }

        return stagedApp
    }

    @MainActor
    public static func relaunchBundle(at bundleURL: URL) {
        let targetPath: String
        if let resolved = realpath(bundleURL.path, nil) {
            targetPath = String(cString: resolved)
            free(resolved)
        } else {
            targetPath = bundleURL.path
        }

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/bin/sh")
        proc.arguments = [
            "-c",
            "i=0; while kill -0 \"$1\" 2>/dev/null && [ \"$i\" -lt 80 ]; do /bin/sleep 0.1; i=$((i+1)); done; /usr/bin/open \"$2\"",
            "_",
            String(ProcessInfo.processInfo.processIdentifier),
            targetPath,
        ]
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        do {
            try proc.run()
            NSApplication.shared.terminate(nil)
        } catch {
            // Keep running if helper fails to spawn.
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

    /// Streams metadata/API payloads incrementally via `URLSession.bytes(for:)` with a strict
    /// byte ceiling so oversized responses abort immediately without writing unbounded temp files.
    private func downloadBytes(
        _ url: URL,
        limit: Int,
        headers: [String: String] = [:]
    ) async throws -> Data {
        guard Self.isAllowedMetadataURL(url) else {
            throw VelaUpdateError("更新元数据地址不在允许的 GitHub 域名白名单内。")
        }
        var request = URLRequest(url: url)
        for (field, value) in headers {
            request.setValue(value, forHTTPHeaderField: field)
        }
        let (asyncBytes, response) = try await session.bytes(for: request)
        guard let http = response as? HTTPURLResponse,
              let finalURL = http.url,
              Self.isAllowedMetadataURL(finalURL) else {
            throw VelaUpdateError("无法验证更新服务器响应。")
        }
        guard http.statusCode == 200 else {
            if http.statusCode == 404 {
                throw VelaUpdateError("暂未发布对应渠道的更新清单。")
            }
            throw VelaUpdateError("更新服务器返回状态码 \(http.statusCode)。")
        }
        if http.expectedContentLength > 0 && http.expectedContentLength > Int64(limit) {
            throw VelaUpdateError("更新元数据体积超出限制。")
        }

        var buffer = Data()
        let initialCap = http.expectedContentLength > 0 ? min(limit, Int(http.expectedContentLength)) : min(limit, 16 * 1024)
        buffer.reserveCapacity(initialCap)
        for try await byte in asyncBytes {
            if buffer.count >= limit {
                throw VelaUpdateError("更新元数据体积超出限制。")
            }
            buffer.append(byte)
        }
        return buffer
    }

    private func downloadToTemporaryFile(
        _ url: URL,
        headers: [String: String] = [:]
    ) async throws -> URL {
        guard Self.isAllowedDownloadURL(url) else {
            throw VelaUpdateError("更新下载地址不在允许的 GitHub 域名白名单内。")
        }
        var request = URLRequest(url: url)
        for (field, value) in headers {
            request.setValue(value, forHTTPHeaderField: field)
        }
        let (fileURL, response) = try await session.download(for: request)
        guard let http = response as? HTTPURLResponse,
              let finalURL = http.url,
              Self.isAllowedDownloadURL(finalURL) else {
            try? FileManager.default.removeItem(at: fileURL)
            throw VelaUpdateError("无法验证更新服务器响应。")
        }
        guard http.statusCode == 200 else {
            try? FileManager.default.removeItem(at: fileURL)
            if http.statusCode == 404 {
                throw VelaUpdateError("暂未发布对应渠道的更新清单。")
            }
            throw VelaUpdateError("更新服务器返回状态码 \(http.statusCode)。")
        }
        return fileURL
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
            throw VelaUpdateError("无法解析应用代码签名元数据。")
        }
        return dict
    }

    /// Verifies that an extracted `.app`'s Info.plist matches BOTH `release.version`
    /// (`CFBundleShortVersionString`) and `release.build` (`CFBundleVersion`).
    public static func verifyBundlePlist(_ plist: [String: Any]?, matches release: VelaReleaseManifest) throws {
        guard plist?["CFBundleShortVersionString"] as? String == release.version else {
            throw VelaUpdateError("下载的应用版本号与清单不一致。")
        }
        guard plist?["CFBundleVersion"] as? String == release.build else {
            throw VelaUpdateError("下载的应用构建号（CFBundleVersion）与清单不一致。")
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
            throw VelaUpdateError("下载的 VelaHost.app 未通过 macOS 代码完整性校验。")
        }
        let info = try signingInfo(code)
        let plist = info[kSecCodeInfoPList as String] as? [String: Any]
        guard plist?["CFBundleIdentifier"] as? String == expectedBundleId else {
            throw VelaUpdateError("下载的应用 Bundle Identifier 与预期不一致。")
        }
        if let actualId = info[kSecCodeInfoIdentifier as String] as? String,
           actualId != expectedBundleId {
            throw VelaUpdateError("下载的应用代码签名 Identifier 与预期不一致。")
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
            throw VelaUpdateError("本地证书自动重签失败：\(msg.trimmingCharacters(in: .whitespacesAndNewlines))")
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
            throw VelaUpdateError("下载的应用签名与当前安装签名不匹配。")
        }
        let info = try signingInfo(code)
        if let expectedBundleId,
           let actualId = info[kSecCodeInfoIdentifier as String] as? String,
           actualId != expectedBundleId {
            throw VelaUpdateError("下载的应用 Bundle Identifier 不匹配。")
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
            throw VelaUpdateError("无法读取参考应用包的签名要求。")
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
            throw VelaUpdateError("解压更新包失败：\(errText.trimmingCharacters(in: .whitespacesAndNewlines))")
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

// MARK: - Observable Update Store (24h Throttled Background Check)

@MainActor
public final class VelaUpdateStore: ObservableObject {
    public static let checkInterval: TimeInterval = 24 * 60 * 60

    private static let channelKey = "vela.updates.channel.v1"
    private static let lastCheckKey = "vela.updates.lastCheckAt.v1"
    private static let autoCheckKey = "vela.updates.autoCheck.v1"

    @Published public var channel: VelaUpdateChannel {
        didSet {
            guard channel != oldValue else { return }
            defaults.set(channel.rawValue, forKey: Self.channelKey)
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

    @Published public private(set) var availableRelease: VelaReleaseManifest?
    @Published public private(set) var installableInPlace: Bool = false
    @Published public private(set) var isChecking: Bool = false
    @Published public private(set) var isInstalling: Bool = false
    @Published public private(set) var hasChecked: Bool = false
    @Published public private(set) var lastCheckedAt: Date?
    @Published public private(set) var statusMessage: String?
    @Published public private(set) var errorMessage: String?

    public let isAdHocBuild: Bool
    public let isLocalSignerBuild: Bool
    public let currentVersion: String

    private let defaults: UserDefaults
    private let updater: VelaUpdater
    private var activeTask: Task<Void, Never>?
    private var backgroundTask: Task<Void, Never>?

    public init(
        defaults: UserDefaults = .standard,
        updater: VelaUpdater = VelaUpdater(),
        currentVersion: String? = nil
    ) {
        self.defaults = defaults
        self.updater = updater
        self.currentVersion = currentVersion ?? VelaUpdater.currentAppVersion()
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
        if let ts = defaults.object(forKey: Self.lastCheckKey) as? Double {
            self.lastCheckedAt = Date(timeIntervalSince1970: ts)
        }
    }

    deinit {
        activeTask?.cancel()
        backgroundTask?.cancel()
    }

    public var hasAvailableUpdate: Bool {
        availableRelease != nil
    }

    public func shouldAutoCheck(now: Date = Date()) -> Bool {
        guard autoCheckEnabled else { return false }
        guard let lastCheckedAt else { return true }
        return now.timeIntervalSince(lastCheckedAt) >= Self.checkInterval
    }

    /// Schedules a non-blocking background update check throttled to once per 24 hours.
    public func scheduleBackgroundCheck(initialDelay: Duration = .seconds(25)) {
        guard backgroundTask == nil, autoCheckEnabled else { return }
        backgroundTask = Task { [weak self] in
            do {
                try await Task.sleep(for: initialDelay)
            } catch {
                return
            }
            guard let self, !Task.isCancelled else { return }
            if self.shouldAutoCheck() && !self.isChecking && !self.isInstalling {
                self.checkForUpdates(userInitiated: false)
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
                    self.statusMessage = "发现新版本 v\(rel.version)"
                } else {
                    self.statusMessage = "已是最新版本 v\(self.currentVersion)"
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

    public func installOrOpenDownload() {
        guard let release = availableRelease else {
            openReleasePage()
            return
        }
        guard installableInPlace else {
            openReleasePage()
            return
        }
        guard !isInstalling else { return }
        isInstalling = true
        errorMessage = nil
        statusMessage = "正在下载并校验 v\(release.version)…"

        let updater = self.updater
        activeTask = Task { @MainActor [weak self] in
            defer { self?.isInstalling = false }
            do {
                _ = try await updater.installInPlace(release)
                self?.statusMessage = "更新完成，正在重新启动…"
                VelaUpdater.relaunchBundle(at: updater.bundleURL)
            } catch {
                self?.errorMessage = error.localizedDescription
                self?.statusMessage = nil
            }
        }
    }

    public func openReleasePage() {
        NSWorkspace.shared.open(VelaUpdater.releasePageURL(for: availableRelease))
    }

    /// Preview helper for deterministic UI snapshot rendering without touching UserDefaults or network.
    public static func previewInstance(
        version: String = VelaUpdater.defaultVersion,
        availableRelease: VelaReleaseManifest? = nil,
        statusMessage: String? = "已是最新版本 v\(VelaUpdater.defaultVersion)"
    ) -> VelaUpdateStore {
        let suite = UserDefaults(suiteName: "app.vela.preview.\(UUID().uuidString)") ?? .standard
        let store = VelaUpdateStore(defaults: suite, currentVersion: version)
        store.availableRelease = availableRelease
        store.statusMessage = statusMessage
        store.hasChecked = true
        return store
    }
}
