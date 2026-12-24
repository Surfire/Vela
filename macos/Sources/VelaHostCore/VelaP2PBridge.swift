import CVelaCore
import Darwin
import Foundation

/// One tracker per peer session. Byte progress (even 100%) never confirms a save.
public struct FileDeliveryTracker {
    private var accepted: [UInt64: (name: String, size: UInt64)] = [:]

    public init() {}
    public var count: Int { accepted.count }
    public func contains(_ id: UInt64) -> Bool { accepted[id] != nil }

    public mutating func start(_ id: UInt64, filename: String, sizeBytes: UInt64) {
        accepted[id] = (filename, sizeBytes)
    }

    public mutating func progress(
        _ id: UInt64, bytesDone: UInt64, totalBytes: UInt64, done: Bool, error: String
    ) -> (message: String, isError: Bool)? {
        guard let file = accepted[id], !error.isEmpty || done || bytesDone == totalBytes else { return nil }
        if error.isEmpty && !done && totalBytes == file.size {
            return ("对方保存未确认：「\(file.name)」", false)
        }
        accepted.removeValue(forKey: id)
        if !error.isEmpty { return ("文件「\(file.name)」传输失败：\(error)", true) }
        guard bytesDone == file.size, totalBytes == file.size else {
            return ("文件「\(file.name)」传输失败：回执大小不符", true)
        }
        return ("对方已保存「\(file.name)」", false)
    }
}

/// Configuration for starting the Vela QUIC + optional P2P server.
public struct VelaServerStartConfig: Sendable, Equatable {
    public let bindAddr: String
    public let certDir: String
    public let enableP2P: Bool
    public let customRelayURL: String

    public init(
        bindAddr: String = "0.0.0.0:47890",
        certDir: String,
        enableP2P: Bool = true,
        customRelayURL: String = ""
    ) {
        self.bindAddr = bindAddr
        self.certDir = certDir
        self.enableP2P = enableP2P
        self.customRelayURL = customRelayURL.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

/// Clean adapter isolating Wave 2's upcoming Rust C-ABI P2P & file-transfer hooks
/// (`vela_server_start_ex`, `vela_server_p2p_endpoint_id`, `vela_server_set_file_download_dir`,
/// `vela_server_send_file`) from the rest of `VelaHostCore`.
///
/// Compiles and passes 100% against Wave 1 `vela_ffi.h`; after `core-p2p` merges,
/// only the 4 marked hook bodies in this file need to be flipped to the new C symbols.
public final class VelaP2PBridge: @unchecked Sendable {
    private struct DirectEndpointsPayload: Encodable {
        let type: String
        let lan_ipv4: String
        let tailscale_ip: String
        let global_ipv6s: [String]
        let port: UInt16
    }

    private let lock = NSLock()
    private var _endpointId: String = ""
    private var _downloadDir: String = VelaP2PBridge.defaultDownloadDirectoryURL.path
    private var _lastStartConfig: VelaServerStartConfig?
    private var _lastDirectEndpointsJSON: String = ""
    internal var setDirectEndpointsOverrideForTest: (@Sendable (String) -> Bool)?

    public init() {}

    /// Encodes the live host direct endpoints payload accepted by `vela_server_set_direct_endpoints`
    /// (`{"type":"host_direct_endpoints","lan_ipv4":"...","tailscale_ip":"...","global_ipv6s":[...],"port":47890}`).
    public static func encodeDirectEndpointsJSON(
        lanIpv4: String,
        tailscaleIp: String,
        globalIpv6s: [String],
        port: UInt16
    ) -> String {
        let payload = DirectEndpointsPayload(
            type: "host_direct_endpoints",
            lan_ipv4: lanIpv4.trimmingCharacters(in: .whitespacesAndNewlines),
            tailscale_ip: tailscaleIp.trimmingCharacters(in: .whitespacesAndNewlines),
            global_ipv6s: globalIpv6s
                .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
                .filter { !$0.isEmpty },
            port: port
        )
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes, .sortedKeys]
        guard let data = try? encoder.encode(payload),
              let json = String(data: data, encoding: .utf8) else {
            return #"{"global_ipv6s":[],"lan_ipv4":"","port":\#(port),"tailscale_ip":"","type":"host_direct_endpoints"}"#
        }
        return json
    }

    /// Default safe directory for incoming files from mobile clients (`~/Downloads/Vela/`).
    public static var defaultDownloadDirectoryURL: URL {
        let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
            ?? FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Downloads", isDirectory: true)
        return downloads.appendingPathComponent("Vela", isDirectory: true)
    }

    /// Computes a collision-free, traversal-proof destination URL inside `directory` for an incoming filename.
    public static func destinationURL(
        forIncomingFilename rawFilename: String,
        in directory: URL = defaultDownloadDirectoryURL
    ) -> URL {
        let safeName = ProtocolCodec.sanitizeFilename(rawFilename)
        let candidate = directory.appendingPathComponent(safeName, isDirectory: false)
        if !FileManager.default.fileExists(atPath: candidate.path) {
            return candidate
        }
        let ext = candidate.pathExtension
        let stem = candidate.deletingPathExtension().lastPathComponent
        for idx in 1...999 {
            let numbered = ext.isEmpty ? "\(stem) (\(idx))" : "\(stem) (\(idx)).\(ext)"
            let url = directory.appendingPathComponent(numbered, isDirectory: false)
            if !FileManager.default.fileExists(atPath: url.path) {
                return url
            }
        }
        return directory.appendingPathComponent("\(UUID().uuidString)-\(safeName)", isDirectory: false)
    }

    /// The transport verified the stream hash, but its 0x01 ACK covers only the staging file.
    public static func commitReceivedFile(
        _ source: URL, filename: String, in directory: URL, sizeBytes: UInt64
    ) throws -> URL {
        let fm = FileManager.default
        let attrs = try fm.attributesOfItem(atPath: source.path)
        guard attrs[.type] as? FileAttributeType == .typeRegular,
              (attrs[.size] as? NSNumber)?.uint64Value == sizeBytes
        else { throw CocoaError(.fileReadCorruptFile) }
        let dest = destinationURL(forIncomingFilename: filename, in: directory)
        try fm.moveItem(at: source, to: dest)
        return dest
    }

    /// Most recently fetched P2P endpoint ID (empty string when P2P is disabled or not yet initialized).
    public var currentEndpointId: String {
        lock.withLock { _endpointId }
    }

    /// Configured local download directory path (`~/Downloads/Vela` by default).
    public var downloadDirectory: String {
        lock.withLock { _downloadDir }
    }

    /// Most recent server start configuration passed to `startServerEx`.
    public var lastStartConfig: VelaServerStartConfig? {
        lock.withLock { _lastStartConfig }
    }

    /// Most recent direct endpoints JSON published via `setDirectEndpoints`.
    public var lastDirectEndpointsJSON: String {
        lock.withLock { _lastDirectEndpointsJSON }
    }

    /// Publishes live host direct endpoints (LAN IPv4, Tailscale IP, Global IPv6s, UDP port)
    /// directly via `CVelaCore`'s `vela_server_set_direct_endpoints` FFI symbol so release builds
    /// never strip the static archive symbol.
    @discardableResult
    public func setDirectEndpoints(handle: OpaquePointer?, json: String) -> Bool {
        let testOverride: (@Sendable (String) -> Bool)? = lock.withLock {
            _lastDirectEndpointsJSON = json
            return setDirectEndpointsOverrideForTest
        }
        if let testOverride {
            return testOverride(json)
        }
        guard let handle else {
            return false
        }
        let bytes = Array(json.utf8)
        return bytes.withUnsafeBufferPointer { buf in
            vela_server_set_direct_endpoints(handle, buf.baseAddress, buf.count)
        }
    }

    // MARK: - Hook 1: startServerEx

    /// Starts the Vela QUIC server with P2P hole-punching and optional custom Relay URL.
    public func startServerEx(
        config: VelaServerStartConfig,
        callback: VelaHostEventCallback,
        userdata: UnsafeMutableRawPointer
    ) -> OpaquePointer? {
        lock.withLock {
            _lastStartConfig = config
        }
        return config.bindAddr.withCString { bindCStr in
            config.certDir.withCString { certCStr in
                config.customRelayURL.withCString { relayCStr in
                    vela_server_start_ex(
                        bindCStr,
                        certCStr,
                        config.enableP2P,
                        config.customRelayURL.isEmpty ? nil : relayCStr,
                        callback,
                        userdata
                    )
                }
            }
        }
    }

    // MARK: - Hook 2: p2pEndpointId

    /// Queries the live P2P endpoint ID (e.g. iroh NodeId / EndpointId) from the Rust server handle.
    @discardableResult
    public func p2pEndpointId(handle: OpaquePointer?) -> String {
        guard handle != nil else {
            lock.withLock { _endpointId = "" }
            return ""
        }
        var buf = [CChar](repeating: 0, count: 256)
        let n = vela_server_p2p_endpoint_id(handle, &buf, buf.count)
        let id = n > 0 ? String(decoding: buf.prefix(n).map { UInt8(bitPattern: $0) }, as: UTF8.self) : ""
        lock.withLock { _endpointId = id }
        return id
    }

    // MARK: - Hook 3: setFileDownloadDir

    /// Configures the directory where incoming QUIC bidi file transfers (`0x04`) are written.
    @discardableResult
    public func setFileDownloadDir(handle: OpaquePointer?, directory: String) -> Bool {
        let expanded = (directory as NSString).expandingTildeInPath
        let dirURL = URL(fileURLWithPath: expanded, isDirectory: true)
        do {
            try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)
        } catch {
            print("[vela-p2p] Failed to create file download directory \(dirURL.lastPathComponent): \(error.localizedDescription)")
            return false
        }
        lock.withLock { _downloadDir = dirURL.path }

        guard let handle else { return true }
        return dirURL.path.withCString { dirCStr in
            vela_server_set_file_download_dir(handle, dirCStr)
        }
    }

    // MARK: - Hook 4: sendFile

    /// Streams a local file to the connected client on a secondary bidi QUIC stream (`0x04`).
    @discardableResult
    public func sendFile(handle: OpaquePointer?, transferId: UInt64, filePath: String) -> Bool {
        guard FileManager.default.isReadableFile(atPath: filePath) else {
            let baseName = URL(fileURLWithPath: filePath).lastPathComponent
            print("[vela-p2p] sendFile rejected: file not readable (\(baseName))")
            return false
        }
        guard let handle else {
            print("[vela-p2p] sendFile skipped: server handle not started")
            return false
        }
        return filePath.withCString { pathCStr in
            vela_server_send_file(handle, transferId, pathCStr)
        }
    }
}
