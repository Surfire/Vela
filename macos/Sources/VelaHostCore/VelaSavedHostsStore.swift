import Darwin
import Foundation

/// Persisted remote Vela host entry for macOS Desktop Viewer one-click reconnection.
public struct VelaSavedHost: Codable, Identifiable, Sendable, Equatable {
    public var id: String
    public var name: String
    public var hostOs: String
    public var lanIp: String
    public var tailscaleIp: String
    public var globalIpv6s: [String]
    public var port: UInt16
    public var fingerprint: String
    public var p2pEndpointId: String
    public var pairingToken: String
    public var displayMode: VelaViewerDisplayMode
    public var customDisplayResolution: VelaCustomDisplayResolution?
    public var preferredRefreshHz: UInt16
    public var audioEnabled: Bool
    public var preferredDisplayTarget: String?
    public var lastConnectedAt: TimeInterval

    enum CodingKeys: String, CodingKey {
        case id, name, hostOs, lanIp, tailscaleIp, globalIpv6s, port, fingerprint
        case p2pEndpointId, pairingToken, displayMode, customDisplayResolution, preferredRefreshHz
        case audioEnabled, preferredDisplayTarget, lastConnectedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let id = try c.decodeIfPresent(String.self, forKey: .id) ?? UUID().uuidString
        let name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        let hostOs = try c.decodeIfPresent(String.self, forKey: .hostOs) ?? "unknown"
        let lanIp = try c.decodeIfPresent(String.self, forKey: .lanIp) ?? ""
        let tailscaleIp = try c.decodeIfPresent(String.self, forKey: .tailscaleIp) ?? ""
        let globalIpv6s = try c.decodeIfPresent([String].self, forKey: .globalIpv6s) ?? []
        let port = try c.decodeIfPresent(UInt16.self, forKey: .port) ?? 47890
        let fingerprint = try c.decodeIfPresent(String.self, forKey: .fingerprint) ?? ""
        let p2pEndpointId = try c.decodeIfPresent(String.self, forKey: .p2pEndpointId) ?? ""
        let pairingToken = try c.decodeIfPresent(String.self, forKey: .pairingToken) ?? ""
        let displayMode = try c.decodeIfPresent(VelaViewerDisplayMode.self, forKey: .displayMode) ?? .auto
        let customDisplayResolution = try c.decodeIfPresent(
            VelaCustomDisplayResolution.self,
            forKey: .customDisplayResolution
        )?.normalized()
        let preferredRefreshHz = try c.decodeIfPresent(UInt16.self, forKey: .preferredRefreshHz) ?? 0
        let audioEnabled = try c.decodeIfPresent(Bool.self, forKey: .audioEnabled) ?? true
        let preferredDisplayTarget = try c.decodeIfPresent(String.self, forKey: .preferredDisplayTarget)
        let lastConnectedAt = try c.decodeIfPresent(TimeInterval.self, forKey: .lastConnectedAt) ?? 0
        self.init(
            id: id,
            name: name,
            hostOs: hostOs,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp,
            globalIpv6s: globalIpv6s,
            port: port,
            fingerprint: fingerprint,
            p2pEndpointId: p2pEndpointId,
            pairingToken: pairingToken,
            displayMode: displayMode,
            customDisplayResolution: customDisplayResolution,
            preferredRefreshHz: preferredRefreshHz,
            audioEnabled: audioEnabled,
            preferredDisplayTarget: preferredDisplayTarget,
            lastConnectedAt: lastConnectedAt
        )
    }

    /// Explicit display target chosen by the user (`"primary"`, `"virtual"`, or `"physical:<id>"`),
    /// or `nil` when the user has not explicitly picked a display (meaning the viewer honors the
    /// remote Host's active display target, such as `"virtual"` on Windows VDD).
    public var explicitDisplayTarget: String? {
        let trimmed = preferredDisplayTarget?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? nil : trimmed
    }

    /// Display target label fallback (`"primary"` when no explicit preference is saved).
    public var resolvedDisplayTarget: String {
        explicitDisplayTarget ?? "primary"
    }

    public init(
        id: String = UUID().uuidString,
        name: String,
        hostOs: String = "unknown",
        lanIp: String = "",
        tailscaleIp: String = "",
        globalIpv6s: [String] = [],
        port: UInt16 = 47890,
        fingerprint: String = "",
        p2pEndpointId: String = "",
        pairingToken: String = "",
        displayMode: VelaViewerDisplayMode = .auto,
        customDisplayResolution: VelaCustomDisplayResolution? = nil,
        preferredRefreshHz: UInt16 = 0,
        audioEnabled: Bool = true,
        preferredDisplayTarget: String? = nil,
        lastConnectedAt: TimeInterval = Date().timeIntervalSince1970
    ) {
        self.id = id
        self.name = name
        self.hostOs = hostOs.lowercased()
        var cleanLan = Self.stripIPBrackets(lanIp)
        var cleanTs = Self.stripIPBrackets(tailscaleIp)
        var cleanV6 = Self.sanitizeGlobalIPv6s(globalIpv6s)
        if VelaPairingInfo.isGlobalUnicastIPv6(cleanLan) {
            let lowered = cleanLan.lowercased()
            if !cleanV6.contains(lowered) {
                cleanV6.insert(lowered, at: 0)
                if cleanV6.count > 8 { cleanV6 = Array(cleanV6.prefix(8)) }
            }
            cleanLan = ""
        }
        if VelaPairingInfo.isGlobalUnicastIPv6(cleanTs) {
            let lowered = cleanTs.lowercased()
            if !cleanV6.contains(lowered) {
                cleanV6.append(lowered)
                if cleanV6.count > 8 { cleanV6 = Array(cleanV6.prefix(8)) }
            }
            cleanTs = ""
        }
        self.lanIp = cleanLan
        self.tailscaleIp = cleanTs
        self.globalIpv6s = cleanV6
        self.port = port == 0 ? 47890 : port
        let sanitized = Self.sanitizeIdentityFields(fingerprint: fingerprint, p2pEndpointId: p2pEndpointId)
        self.fingerprint = sanitized.fingerprint
        self.p2pEndpointId = sanitized.p2pEndpointId
        self.pairingToken = pairingToken.trimmingCharacters(in: .whitespacesAndNewlines)
        self.displayMode = displayMode
        self.customDisplayResolution = customDisplayResolution?.normalized()
        self.preferredRefreshHz = preferredRefreshHz
        self.audioEnabled = audioEnabled
        let trimmedTarget = preferredDisplayTarget?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.preferredDisplayTarget = (trimmedTarget?.isEmpty == false) ? trimmedTarget : nil
        self.lastConnectedAt = lastConnectedAt
    }

    public static func stripIPBrackets(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("[") && trimmed.hasSuffix("]") {
            return String(trimmed.dropFirst().dropLast()).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return trimmed
    }

    /// Splits `"ip:port"`, `"[ipv6]:port"`, `"[ipv6]"`, bare `"ipv6"`, or bare `"ip"` safely
    /// without breaking IPv6 colons.
    public static func splitHostPort(
        _ raw: String,
        defaultPort: UInt16 = 47890
    ) -> (host: String, port: UInt16, hasExplicitPort: Bool) {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let fallbackPort: UInt16 = defaultPort == 0 ? 47890 : defaultPort
        guard !trimmed.isEmpty else { return ("", fallbackPort, false) }
        if trimmed.hasPrefix("["), let closeIdx = trimmed.firstIndex(of: "]") {
            let host = String(trimmed[trimmed.index(after: trimmed.startIndex)..<closeIdx])
                .trimmingCharacters(in: .whitespacesAndNewlines)
            let afterBracket = trimmed[trimmed.index(after: closeIdx)...]
            if afterBracket.hasPrefix(":"),
               let parsed = UInt16(afterBracket.dropFirst().trimmingCharacters(in: .whitespacesAndNewlines)),
               parsed > 0 {
                return (host, parsed, true)
            }
            return (host, fallbackPort, false)
        }
        let colonCount = trimmed.reduce(into: 0) { count, ch in
            if ch == ":" { count += 1 }
        }
        if colonCount == 1, let colonIdx = trimmed.firstIndex(of: ":") {
            let host = String(trimmed[..<colonIdx]).trimmingCharacters(in: .whitespacesAndNewlines)
            let portStr = String(trimmed[trimmed.index(after: colonIdx)...])
                .trimmingCharacters(in: .whitespacesAndNewlines)
            if let parsed = UInt16(portStr), parsed > 0 {
                return (host, parsed, true)
            }
        }
        // Bare IPv6 (`colonCount >= 2`) or bare IPv4/hostname (`colonCount == 0`)
        return (trimmed, fallbackPort, false)
    }

    /// Formats an IPv4/IPv6/hostname + port safely as `"ip:port"` or `"[ipv6]:port"`,
    /// preserving any explicit port already present on `raw`.
    public static func formatEndpoint(host raw: String, defaultPort: UInt16) -> String {
        let parsed = splitHostPort(raw, defaultPort: defaultPort)
        guard !parsed.host.isEmpty else { return "" }
        if parsed.host.contains(":") {
            return "[\(parsed.host)]:\(parsed.port)"
        }
        return "\(parsed.host):\(parsed.port)"
    }

    /// Filters and deduplicates a list of candidate IPv6 strings down to valid Global Unicast IPv6 literals.
    public static func sanitizeGlobalIPv6s(_ rawList: [String]) -> [String] {
        var out: [String] = []
        for raw in rawList {
            let clean = stripIPBrackets(raw).lowercased()
            guard VelaPairingInfo.isGlobalUnicastIPv6(clean) else { continue }
            if !out.contains(clean) {
                out.append(clean)
                if out.count >= 8 { break }
            }
        }
        return out
    }

    /// Returns `true` when `remote` represents a WAN, Tailscale (`100.64.0.0/10` / `fd7a:115c:a1e0::`),
    /// Global IPv6, or P2P route. Safely parses bracketed (`[240e::1]:47890`) and bare IPv6 literals.
    public static func isWanRemoteAddress(_ remote: String) -> Bool {
        let trimmed = remote.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if trimmed.isEmpty { return false }
        if trimmed.contains("p2p") { return true }
        let ip = splitHostPort(trimmed).host
        if ip.isEmpty || ip == "localhost" { return false }
        if ip.hasPrefix("127.") || ip.hasPrefix("192.168.") || ip.hasPrefix("10.") || ip.hasPrefix("169.254.") {
            return false
        }
        if ip.hasPrefix("172.") {
            let parts = ip.split(separator: ".")
            if parts.count >= 2, let second = Int(parts[1]), (16...31).contains(second) {
                return false
            }
        }
        var in6 = in6_addr()
        if ip.withCString({ inet_pton(AF_INET6, $0, &in6) }) == 1 {
            let bytes = withUnsafeBytes(of: in6) { Array($0) }
            if bytes.count == 16 {
                // Loopback ::1
                if bytes[0..<15].allSatisfy({ $0 == 0 }) && bytes[15] == 1 {
                    return false
                }
                // IPv4-mapped ::ffff:a.b.c.d
                if bytes[0..<10].allSatisfy({ $0 == 0 }) && bytes[10] == 0xff && bytes[11] == 0xff {
                    let mappedV4 = "\(bytes[12]).\(bytes[13]).\(bytes[14]).\(bytes[15])"
                    return isWanRemoteAddress(mappedV4)
                }
                // Tailscale IPv6 ULA fd7a:115c:a1e0::/48 -> WAN
                if bytes[0] == 0xfd && bytes[1] == 0x7a
                    && bytes[2] == 0x11 && bytes[3] == 0x5c
                    && bytes[4] == 0xa1 && bytes[5] == 0xe0 {
                    return true
                }
                // Link-local fe80::/10 or private ULA fc00::/7 -> LAN
                if (bytes[0] == 0xfe && (bytes[1] & 0xc0) == 0x80) || (bytes[0] & 0xfe) == 0xfc {
                    return false
                }
                return true
            }
        }
        return true
    }

    /// Applies live `ControlMessage::HostDirectEndpoints` updates onto this saved host record.
    /// Returns `true` when any endpoint field changed.
    @discardableResult
    public mutating func applyDirectEndpoints(
        lanIpv4: String,
        tailscaleIp: String,
        globalIpv6s: [String],
        port: UInt16
    ) -> Bool {
        let prevLan = self.lanIp
        let prevTs = self.tailscaleIp
        let prevV6 = self.globalIpv6s
        let prevPort = self.port

        let cleanLan = Self.stripIPBrackets(lanIpv4)
        if !cleanLan.isEmpty && !VelaPairingInfo.isGlobalUnicastIPv6(cleanLan) {
            self.lanIp = cleanLan
        }
        let cleanTs = Self.stripIPBrackets(tailscaleIp)
        if !cleanTs.isEmpty && !VelaPairingInfo.isGlobalUnicastIPv6(cleanTs) {
            self.tailscaleIp = cleanTs
        }
        let cleanV6 = Self.sanitizeGlobalIPv6s(globalIpv6s)
        if !cleanV6.isEmpty {
            self.globalIpv6s = cleanV6
        }
        if port > 0 {
            self.port = port
        }
        return prevLan != self.lanIp
            || prevTs != self.tailscaleIp
            || prevV6 != self.globalIpv6s
            || prevPort != self.port
    }

    /// Returns `true` iff `raw` is a canonical 64-hex SHA-256 TLS certificate fingerprint
    /// (never an `iroh` P2P peer ID such as `"p2p:<64-hex>"` or colon-stripped `"p2p<64-hex>"`).
    public static func isValidTlsFingerprintHex(_ raw: String) -> Bool {
        let clean = raw
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
            .filter { !$0.isWhitespace && $0 != ":" }
        return clean.count == 64 && clean.allSatisfy(\.isHexDigit)
    }

    /// Extracts the 64-hex `iroh` EndpointId if `raw` is a `"p2p:<64-hex>"` or legacy 67-char
    /// `"p2p<64-hex>"` string, otherwise `nil`.
    public static func extractP2pEndpointId(fromPeerId raw: String) -> String? {
        let lower = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let suffix: Substring
        if lower.hasPrefix("p2p:") {
            suffix = lower.dropFirst(4)
        } else if lower.hasPrefix("p2p") {
            suffix = lower.dropFirst(3)
        } else {
            return nil
        }
        let clean = String(suffix.filter { !$0.isWhitespace && $0 != ":" })
        return (clean.count == 64 && clean.allSatisfy(\.isHexDigit)) ? clean : nil
    }

    /// Self-heals legacy persisted entries whose `fingerprint` field was overwritten with a P2P
    /// peer ID (`"p2p:<64-hex>"` / `"p2p<64-hex>"`), moving it to `p2pEndpointId` when empty.
    public static func sanitizeIdentityFields(
        fingerprint: String,
        p2pEndpointId: String
    ) -> (fingerprint: String, p2pEndpointId: String) {
        var cleanP2p = p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedFp = fingerprint.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if let recovered = extractP2pEndpointId(fromPeerId: trimmedFp) {
            if cleanP2p.isEmpty {
                cleanP2p = recovered
            }
            return ("", cleanP2p)
        }
        if isValidTlsFingerprintHex(trimmedFp) {
            let canonical = String(trimmedFp.filter { !$0.isWhitespace && $0 != ":" })
            return (canonical, cleanP2p)
        }
        return (trimmedFp, cleanP2p)
    }

    /// Returns a copy with sanitized TLS fingerprint & P2P endpoint ID (used when loading from disk).
    public func sanitized() -> VelaSavedHost {
        let fixed = Self.sanitizeIdentityFields(fingerprint: fingerprint, p2pEndpointId: p2pEndpointId)
        if fixed.fingerprint == fingerprint && fixed.p2pEndpointId == p2pEndpointId {
            return self
        }
        var copy = self
        copy.fingerprint = fixed.fingerprint
        copy.p2pEndpointId = fixed.p2pEndpointId
        return copy
    }

    /// Builds a comma-separated `"ip:port"` / `"[ipv6]:port"` candidate string for `VelaClientBridge.connect`.
    public var candidatesCSV: String? {
        var parts: [String] = []
        func appendCandidate(_ raw: String) {
            let formatted = Self.formatEndpoint(host: raw, defaultPort: port)
            if !formatted.isEmpty && !parts.contains(formatted) {
                parts.append(formatted)
            }
        }
        if !lanIp.isEmpty {
            appendCandidate(lanIp)
        }
        for ipv6 in globalIpv6s {
            appendCandidate(ipv6)
        }
        if !tailscaleIp.isEmpty {
            appendCandidate(tailscaleIp)
        }
        return parts.isEmpty ? nil : parts.joined(separator: ",")
    }

    /// Concise display subtitle (e.g. `"192.168.1.62:47890 · P2P"`).
    public var subtitle: String {
        var pieces: [String] = []
        if !lanIp.isEmpty {
            pieces.append(Self.formatEndpoint(host: lanIp, defaultPort: port))
        } else if let firstV6 = globalIpv6s.first {
            pieces.append(Self.formatEndpoint(host: firstV6, defaultPort: port))
        } else if !tailscaleIp.isEmpty {
            pieces.append(Self.formatEndpoint(host: tailscaleIp, defaultPort: port))
        }
        if !p2pEndpointId.isEmpty {
            pieces.append("P2P")
        }
        if !fingerprint.isEmpty {
            pieces.append(String(fingerprint.prefix(8)))
        }
        return pieces.isEmpty ? "未配置地址" : pieces.joined(separator: " · ")
    }
}

/// Persistent JSON store for saved remote Vela hosts (`saved-hosts.json`, atomic `0600` writes).
///
/// Mirrors Android's `VelaHostStore`: deduplicates hosts by TLS fingerprint, P2P endpoint ID,
/// or primary address, and survives app restarts and updates cleanly.
public final class VelaSavedHostsStore: @unchecked Sendable {
    private struct FileEnvelope: Codable {
        let version: Int
        let hosts: [VelaSavedHost]
    }

    private let fileURL: URL
    private let lock = NSLock()
    private var hosts: [VelaSavedHost] = []

    public static var defaultFileURL: URL {
        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
                .appendingPathComponent("Library/Application Support", isDirectory: true)
        return appSupport
            .appendingPathComponent("VelaHost", isDirectory: true)
            .appendingPathComponent("saved-hosts.json")
    }

    public init(fileURL: URL = VelaSavedHostsStore.defaultFileURL) {
        self.fileURL = fileURL
        self.hosts = Self.loadFromDisk(fileURL)
    }

    /// Returns all saved hosts sorted by most recently connected first.
    public func list() -> [VelaSavedHost] {
        lock.withLock {
            hosts.sorted { $0.lastConnectedAt > $1.lastConnectedAt }
        }
    }

    /// Finds a saved host matching `fingerprint` or `p2pEndpointId`.
    public func find(fingerprint: String = "", p2pEndpointId: String = "") -> VelaSavedHost? {
        let normFp = fingerprint.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let normP2P = p2pEndpointId.trimmingCharacters(in: .whitespacesAndNewlines)
        return lock.withLock {
            hosts.first { existing in
                (!normFp.isEmpty && !existing.fingerprint.isEmpty && existing.fingerprint == normFp)
                    || (!normP2P.isEmpty && !existing.p2pEndpointId.isEmpty && existing.p2pEndpointId == normP2P)
            }
        }
    }

    /// Inserts or merges a host entry, preserving existing user preferences/name when updating
    /// connection metadata, and persists atomically with `0600` POSIX permissions.
    @discardableResult
    public func upsert(_ incoming: VelaSavedHost) -> VelaSavedHost {
        let saved: VelaSavedHost = lock.withLock {
            let matchIdx = hosts.firstIndex { existing in
                if existing.id == incoming.id { return true }
                if !incoming.fingerprint.isEmpty && !existing.fingerprint.isEmpty
                    && existing.fingerprint == incoming.fingerprint {
                    return true
                }
                if !incoming.p2pEndpointId.isEmpty && !existing.p2pEndpointId.isEmpty
                    && existing.p2pEndpointId == incoming.p2pEndpointId {
                    return true
                }
                if incoming.fingerprint.isEmpty && existing.fingerprint.isEmpty
                    && !incoming.lanIp.isEmpty
                    && existing.lanIp == incoming.lanIp
                    && existing.port == incoming.port {
                    return true
                }
                return false
            }

            let merged: VelaSavedHost
            if let idx = matchIdx {
                let prev = hosts[idx]
                merged = VelaSavedHost(
                    id: prev.id,
                    name: incoming.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        ? prev.name : incoming.name.trimmingCharacters(in: .whitespacesAndNewlines),
                    hostOs: incoming.hostOs == "unknown" ? prev.hostOs : incoming.hostOs,
                    lanIp: incoming.lanIp.isEmpty ? prev.lanIp : incoming.lanIp,
                    tailscaleIp: incoming.tailscaleIp.isEmpty ? prev.tailscaleIp : incoming.tailscaleIp,
                    globalIpv6s: incoming.globalIpv6s.isEmpty ? prev.globalIpv6s : incoming.globalIpv6s,
                    port: incoming.port == 0 ? prev.port : incoming.port,
                    fingerprint: incoming.fingerprint.isEmpty ? prev.fingerprint : incoming.fingerprint,
                    p2pEndpointId: incoming.p2pEndpointId.isEmpty ? prev.p2pEndpointId : incoming.p2pEndpointId,
                    pairingToken: incoming.pairingToken.isEmpty ? prev.pairingToken : incoming.pairingToken,
                    displayMode: incoming.displayMode,
                    customDisplayResolution: incoming.customDisplayResolution ?? prev.customDisplayResolution,
                    preferredRefreshHz: incoming.preferredRefreshHz,
                    audioEnabled: incoming.audioEnabled,
                    preferredDisplayTarget: incoming.preferredDisplayTarget ?? prev.preferredDisplayTarget,
                    lastConnectedAt: max(prev.lastConnectedAt, incoming.lastConnectedAt)
                )
                hosts[idx] = merged
            } else {
                merged = incoming
                hosts.append(merged)
            }
            persistLocked()
            return merged
        }
        return saved
    }

    /// Renames a saved host by ID.
    @discardableResult
    public func rename(id: String, newName: String) -> Bool {
        let trimmed = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        return lock.withLock {
            guard let idx = hosts.firstIndex(where: { $0.id == id }) else { return false }
            hosts[idx].name = trimmed
            persistLocked()
            return true
        }
    }

    /// Updates per-host display/audio preferences without overwriting connection credentials.
    @discardableResult
    public func updatePreferences(
        id: String,
        displayMode: VelaViewerDisplayMode? = nil,
        customDisplayResolution: VelaCustomDisplayResolution? = nil,
        preferredRefreshHz: UInt16? = nil,
        audioEnabled: Bool? = nil,
        preferredDisplayTarget: String? = nil
    ) -> Bool {
        lock.withLock {
            guard let idx = hosts.firstIndex(where: { $0.id == id }) else { return false }
            if let displayMode { hosts[idx].displayMode = displayMode }
            if let customDisplayResolution {
                hosts[idx].customDisplayResolution = customDisplayResolution.normalized()
            }
            if let preferredRefreshHz { hosts[idx].preferredRefreshHz = preferredRefreshHz }
            if let audioEnabled { hosts[idx].audioEnabled = audioEnabled }
            if let preferredDisplayTarget {
                let trimmed = preferredDisplayTarget.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty {
                    hosts[idx].preferredDisplayTarget = trimmed
                }
            }
            persistLocked()
            return true
        }
    }

    /// Removes a saved host by ID.
    @discardableResult
    public func delete(id: String) -> Bool {
        lock.withLock {
            let before = hosts.count
            hosts.removeAll { $0.id == id }
            guard hosts.count != before else { return false }
            persistLocked()
            return true
        }
    }

    // MARK: - Atomic 0600 Persistence

    private static func loadFromDisk(_ url: URL) -> [VelaSavedHost] {
        guard let data = try? Data(contentsOf: url) else { return [] }
        if let envelope = try? JSONDecoder().decode(FileEnvelope.self, from: data) {
            return envelope.hosts.map { $0.sanitized() }
        }
        if let legacyArray = try? JSONDecoder().decode([VelaSavedHost].self, from: data) {
            return legacyArray.map { $0.sanitized() }
        }
        return []
    }

    private func persistLocked() {
        let fm = FileManager.default
        let dir = fileURL.deletingLastPathComponent()
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        guard let data = try? encoder.encode(FileEnvelope(version: 1, hosts: hosts)) else { return }

        let tmpURL = dir.appendingPathComponent(".saved-hosts.\(UUID().uuidString).tmp")
        do {
            try data.write(to: tmpURL, options: [.atomic])
            try? fm.setAttributes([.posixPermissions: NSNumber(value: Int16(0o600))], ofItemAtPath: tmpURL.path)
            if fm.fileExists(atPath: fileURL.path) {
                _ = try fm.replaceItemAt(fileURL, withItemAt: tmpURL)
            } else {
                try fm.moveItem(at: tmpURL, to: fileURL)
            }
            try? fm.setAttributes([.posixPermissions: NSNumber(value: Int16(0o600))], ofItemAtPath: fileURL.path)
        } catch {
            try? fm.removeItem(at: tmpURL)
        }
    }
}
