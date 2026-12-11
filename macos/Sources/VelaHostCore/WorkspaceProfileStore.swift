import Darwin
import Foundation

/// Persisted per-client-device workspace preferences so phones, foldables, and tablets
/// automatically restore their preferred virtual display placement, refresh rate, color mode,
/// and logical scale factor on reconnect.
public struct WorkspaceProfile: Codable, Equatable, Sendable {
    public let deviceKey: String
    public var displayPlacement: String
    public var targetRefreshHz: UInt16
    public var colorMode: String
    public var preferredScale: UInt8
    public var preferredDisplayTarget: String?
    public var updatedAtEpochSec: Int64

    public init(
        deviceKey: String,
        displayPlacement: String = VelaDisplayPlacement.corner.wireValue,
        targetRefreshHz: UInt16 = 60,
        colorMode: String = VelaVideoColorMode.auto.rawValue,
        preferredScale: UInt8 = 2,
        preferredDisplayTarget: String? = nil,
        updatedAtEpochSec: Int64 = Int64(Date().timeIntervalSince1970)
    ) {
        self.deviceKey = deviceKey
        self.displayPlacement = VelaDisplayPlacement(wireValue: displayPlacement).wireValue
        self.targetRefreshHz = VirtualDisplayManager.normalizeRefreshHz(targetRefreshHz)
        self.colorMode = VelaVideoColorMode(wireValue: colorMode).rawValue
        self.preferredScale = preferredScale >= 2 ? 2 : 1
        let trimmedTarget = preferredDisplayTarget?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.preferredDisplayTarget = (trimmedTarget?.isEmpty == false) ? trimmedTarget : nil
        self.updatedAtEpochSec = updatedAtEpochSec
    }

    public var resolvedPlacement: VelaDisplayPlacement {
        VelaDisplayPlacement(wireValue: displayPlacement)
    }

    public var resolvedColorMode: VelaVideoColorMode {
        VelaVideoColorMode(wireValue: colorMode)
    }
}

/// Thread-safe JSON store persisting per-client adaptive workspace profiles to
/// `~/Library/Application Support/Vela/workspace-profiles.json` using atomic writes and `0o600` permissions.
/// Automatically recovers from missing or corrupted files without interrupting session startup.
public final class WorkspaceProfileStore: @unchecked Sendable {
    public static let maxStoredProfiles: Int = 64

    private struct StoreEnvelope: Codable {
        var schemaVersion: Int = 1
        var profiles: [String: WorkspaceProfile]
    }

    public let fileURL: URL
    private let lock = NSLock()
    private let ioQueue = DispatchQueue(label: "app.vela.host.workspace.profiles", qos: .utility)
    private var profiles: [String: WorkspaceProfile] = [:]
    private var didRecoverFromCorruptionStorage: Bool = false

    /// Default storage location (`~/Library/Application Support/Vela/workspace-profiles.json`).
    public static var defaultFileURL: URL {
        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true)
                .appendingPathComponent("Library/Application Support", isDirectory: true)
        return appSupport
            .appendingPathComponent("Vela", isDirectory: true)
            .appendingPathComponent("workspace-profiles.json", isDirectory: false)
    }

    /// Normalizes a client identity or device name into a deterministic, safe lookup key.
    public static func normalizeDeviceKey(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !trimmed.isEmpty else { return "default" }
        var scalars: [Unicode.Scalar] = []
        scalars.reserveCapacity(min(trimmed.unicodeScalars.count, 80))
        var prevDash = false
        for scalar in trimmed.unicodeScalars {
            let isAllowed = (scalar.value >= 0x30 && scalar.value <= 0x39)
                || (scalar.value >= 0x61 && scalar.value <= 0x7A)
                || scalar == "_" || scalar == "." || scalar == "-"
                || scalar.value >= 0x80
            if isAllowed {
                scalars.append(scalar)
                prevDash = (scalar == "-")
            } else if !prevDash && !scalars.isEmpty {
                scalars.append("-")
                prevDash = true
            }
            if scalars.count >= 80 { break }
        }
        while scalars.last == "-" {
            scalars.removeLast()
        }
        let result = String(String.UnicodeScalarView(scalars))
        return result.isEmpty ? "default" : result
    }

    public init(fileURL: URL = WorkspaceProfileStore.defaultFileURL) {
        self.fileURL = fileURL
        loadFromDiskLocked()
    }

    /// Indicates whether the initial load recovered cleanly from a corrupted/unparseable store file.
    public var didRecoverFromCorruption: Bool {
        lock.withLock { didRecoverFromCorruptionStorage }
    }

    /// Looks up a previously saved profile for the given client identity/device name.
    public func profile(forClient rawClientId: String) -> WorkspaceProfile? {
        let key = Self.normalizeDeviceKey(rawClientId)
        return lock.withLock { profiles[key] }
    }

    /// Returns all currently stored workspace profiles keyed by normalized device key.
    public func allProfiles() -> [String: WorkspaceProfile] {
        lock.withLock { profiles }
    }

    /// Inserts or updates a client's workspace profile in memory and persists atomically (`0o600`).
    /// Pass `synchronous: true` in tests or shutdown paths; runtime callers default to background disk I/O.
    @discardableResult
    public func saveProfile(
        forClient rawClientId: String,
        displayPlacement: VelaDisplayPlacement? = nil,
        targetRefreshHz: UInt16? = nil,
        colorMode: VelaVideoColorMode? = nil,
        preferredScale: UInt8? = nil,
        preferredDisplayTarget: String? = nil,
        synchronous: Bool = false
    ) -> WorkspaceProfile {
        let key = Self.normalizeDeviceKey(rawClientId)
        let (updated, snapshot): (WorkspaceProfile, [String: WorkspaceProfile]) = lock.withLock {
            var entry = profiles[key] ?? WorkspaceProfile(deviceKey: key)
            if let displayPlacement {
                entry.displayPlacement = displayPlacement.wireValue
            }
            if let targetRefreshHz {
                entry.targetRefreshHz = VirtualDisplayManager.normalizeRefreshHz(targetRefreshHz)
            }
            if let colorMode {
                entry.colorMode = colorMode.rawValue
            }
            if let preferredScale {
                entry.preferredScale = preferredScale >= 2 ? 2 : 1
            }
            if let preferredDisplayTarget {
                let trimmed = preferredDisplayTarget.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty {
                    entry.preferredDisplayTarget = trimmed
                }
            }
            entry.updatedAtEpochSec = Int64(Date().timeIntervalSince1970)
            profiles[key] = entry
            pruneExcessLocked()
            return (entry, profiles)
        }

        if synchronous {
            ioQueue.sync {
                Self.writeSnapshotAtomically(snapshot, to: self.fileURL)
            }
        } else {
            ioQueue.async {
                Self.writeSnapshotAtomically(snapshot, to: self.fileURL)
            }
        }
        return updated
    }

    /// Removes a specific client's saved profile and persists atomically.
    public func removeProfile(forClient rawClientId: String, synchronous: Bool = false) {
        let key = Self.normalizeDeviceKey(rawClientId)
        let snapshot: [String: WorkspaceProfile] = lock.withLock {
            profiles.removeValue(forKey: key)
            return profiles
        }
        if synchronous {
            ioQueue.sync {
                Self.writeSnapshotAtomically(snapshot, to: self.fileURL)
            }
        } else {
            ioQueue.async {
                Self.writeSnapshotAtomically(snapshot, to: self.fileURL)
            }
        }
    }

    /// Drains any pending asynchronous disk writes cleanly.
    public func flush() {
        ioQueue.sync {}
    }

    // MARK: - Private Disk Persistence

    private func pruneExcessLocked() {
        guard profiles.count > Self.maxStoredProfiles else { return }
        let sortedKeys = profiles.values
            .sorted { $0.updatedAtEpochSec > $1.updatedAtEpochSec }
            .prefix(Self.maxStoredProfiles)
            .map(\.deviceKey)
        let keepSet = Set(sortedKeys)
        profiles = profiles.filter { keepSet.contains($0.key) }
    }

    private func loadFromDiskLocked() {
        guard FileManager.default.fileExists(atPath: fileURL.path) else {
            profiles = [:]
            return
        }
        do {
            let data = try Data(contentsOf: fileURL)
            guard !data.isEmpty else {
                profiles = [:]
                didRecoverFromCorruptionStorage = true
                return
            }
            let envelope = try JSONDecoder().decode(StoreEnvelope.self, from: data)
            var normalized: [String: WorkspaceProfile] = [:]
            for (rawKey, rawProfile) in envelope.profiles {
                let key = Self.normalizeDeviceKey(rawKey.isEmpty ? rawProfile.deviceKey : rawKey)
                normalized[key] = WorkspaceProfile(
                    deviceKey: key,
                    displayPlacement: rawProfile.displayPlacement,
                    targetRefreshHz: rawProfile.targetRefreshHz,
                    colorMode: rawProfile.colorMode,
                    preferredScale: rawProfile.preferredScale,
                    preferredDisplayTarget: rawProfile.preferredDisplayTarget,
                    updatedAtEpochSec: rawProfile.updatedAtEpochSec
                )
            }
            profiles = normalized
            pruneExcessLocked()
        } catch {
            print("[vela-profiles] Corrupted workspace profile store at \(fileURL.path) (\(error.localizedDescription)); resetting cleanly")
            profiles = [:]
            didRecoverFromCorruptionStorage = true
        }
    }

    private static func writeSnapshotAtomically(_ snapshot: [String: WorkspaceProfile], to destination: URL) {
        let fm = FileManager.default
        let dir = destination.deletingLastPathComponent()
        do {
            try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
            let data = try encoder.encode(StoreEnvelope(schemaVersion: 1, profiles: snapshot))

            let tempURL = dir.appendingPathComponent(".\(destination.lastPathComponent).\(UUID().uuidString).tmp")
            let fd = open(tempURL.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0o600)
            guard fd >= 0 else { return }

            var wroteAll = false
            data.withUnsafeBytes { raw in
                guard let base = raw.baseAddress else {
                    wroteAll = true
                    return
                }
                var written = 0
                while written < raw.count {
                    let n = write(fd, base.advanced(by: written), raw.count - written)
                    if n <= 0 {
                        if errno == EINTR { continue }
                        return
                    }
                    written += n
                }
                wroteAll = true
            }
            _ = fchmod(fd, 0o600)
            _ = fsync(fd)
            close(fd)

            guard wroteAll else {
                try? fm.removeItem(at: tempURL)
                return
            }

            if rename(tempURL.path, destination.path) != 0 {
                try? fm.removeItem(at: tempURL)
            }
        } catch {
            print("[vela-profiles] Failed to persist workspace profiles: \(error.localizedDescription)")
        }
    }
}
