import Foundation

/// Persisted remote Vela host entry for macOS Desktop Viewer one-click reconnection.
public struct VelaSavedHost: Codable, Identifiable, Sendable, Equatable {
    public var id: String
    public var name: String
    public var hostOs: String
    public var lanIp: String
    public var tailscaleIp: String
    public var port: UInt16
    public var fingerprint: String
    public var p2pEndpointId: String
    public var pairingToken: String
    public var displayMode: VelaViewerDisplayMode
    public var preferredRefreshHz: UInt16
    public var audioEnabled: Bool
    public var preferredDisplayTarget: String?
    public var lastConnectedAt: TimeInterval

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
        port: UInt16 = 47890,
        fingerprint: String = "",
        p2pEndpointId: String = "",
        pairingToken: String = "",
        displayMode: VelaViewerDisplayMode = .auto,
        preferredRefreshHz: UInt16 = 0,
        audioEnabled: Bool = true,
        preferredDisplayTarget: String? = nil,
        lastConnectedAt: TimeInterval = Date().timeIntervalSince1970
    ) {
        self.id = id
        self.name = name
        self.hostOs = hostOs.lowercased()
        self.lanIp = lanIp.trimmingCharacters(in: .whitespacesAndNewlines)
        self.tailscaleIp = tailscaleIp.trimmingCharacters(in: .whitespacesAndNewlines)
        self.port = port == 0 ? 47890 : port
        let sanitized = Self.sanitizeIdentityFields(fingerprint: fingerprint, p2pEndpointId: p2pEndpointId)
        self.fingerprint = sanitized.fingerprint
        self.p2pEndpointId = sanitized.p2pEndpointId
        self.pairingToken = pairingToken.trimmingCharacters(in: .whitespacesAndNewlines)
        self.displayMode = displayMode
        self.preferredRefreshHz = preferredRefreshHz
        self.audioEnabled = audioEnabled
        let trimmedTarget = preferredDisplayTarget?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.preferredDisplayTarget = (trimmedTarget?.isEmpty == false) ? trimmedTarget : nil
        self.lastConnectedAt = lastConnectedAt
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

    /// Builds a comma-separated `"ip:port"` candidate string for `VelaClientBridge.connect`.
    public var candidatesCSV: String? {
        var parts: [String] = []
        if !lanIp.isEmpty {
            parts.append(lanIp.contains(":") ? lanIp : "\(lanIp):\(port)")
        }
        if !tailscaleIp.isEmpty {
            let ts = tailscaleIp.contains(":") ? tailscaleIp : "\(tailscaleIp):\(port)"
            if !parts.contains(ts) {
                parts.append(ts)
            }
        }
        return parts.isEmpty ? nil : parts.joined(separator: ",")
    }

    /// Concise display subtitle (e.g. `"192.168.1.62:47890 · P2P"`).
    public var subtitle: String {
        var pieces: [String] = []
        if !lanIp.isEmpty {
            pieces.append("\(lanIp):\(port)")
        } else if !tailscaleIp.isEmpty {
            pieces.append("\(tailscaleIp):\(port)")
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
                    port: incoming.port == 0 ? prev.port : incoming.port,
                    fingerprint: incoming.fingerprint.isEmpty ? prev.fingerprint : incoming.fingerprint,
                    p2pEndpointId: incoming.p2pEndpointId.isEmpty ? prev.p2pEndpointId : incoming.p2pEndpointId,
                    pairingToken: incoming.pairingToken.isEmpty ? prev.pairingToken : incoming.pairingToken,
                    displayMode: incoming.displayMode,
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
        preferredRefreshHz: UInt16? = nil,
        audioEnabled: Bool? = nil,
        preferredDisplayTarget: String? = nil
    ) -> Bool {
        lock.withLock {
            guard let idx = hosts.firstIndex(where: { $0.id == id }) else { return false }
            if let displayMode { hosts[idx].displayMode = displayMode }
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
