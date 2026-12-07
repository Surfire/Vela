import Combine
import Foundation

/// Bonjour/mDNS advertiser publishing `_vela._udp.` on the local network so Android
/// clients can discover Vela Hosts on the same LAN with zero manual IP entry.
@MainActor
public final class VelaBonjourAdvertiser: NSObject, ObservableObject {
    public nonisolated static let serviceDomain = "local."
    public nonisolated static let serviceType = "_vela._udp."

    @Published public private(set) var isPublished: Bool = false
    @Published public private(set) var publishedServiceName: String?
    @Published public private(set) var lastErrorCode: Int?

    public var onPublishStateChange: ((Bool) -> Void)?

    private var service: NetService?
    private var lastTXTData: Data?

    public override init() {
        super.init()
    }

    // MARK: - Pure Testable TXT Record Helpers

    /// Builds the key-value TXT dictionary advertised over `_vela._udp.`.
    /// Empty optional `lan` / `ts` values are omitted so mDNS never advertises bogus boolean keys.
    public nonisolated static func makeTXTRecordDictionary(
        fingerprint: String,
        lanIp: String,
        tailscaleIp: String,
        version: String = "1",
        os: String = "macos"
    ) -> [String: String] {
        let normalizedFp = fingerprint
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let shortFp = String(normalizedFp.prefix(16))
        let trimmedLan = lanIp.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedTs = tailscaleIp.trimmingCharacters(in: .whitespacesAndNewlines)

        var dict: [String: String] = [
            "v": version,
            "fp": shortFp,
            "fullfp": normalizedFp,
            "os": os,
        ]
        if !trimmedLan.isEmpty {
            dict["lan"] = trimmedLan
        }
        if !trimmedTs.isEmpty {
            dict["ts"] = trimmedTs
        }
        return dict
    }

    /// Encodes the Vela TXT metadata using `NetService.data(fromTXTRecord:)`.
    public nonisolated static func makeTXTRecordData(
        fingerprint: String,
        lanIp: String,
        tailscaleIp: String,
        version: String = "1",
        os: String = "macos"
    ) -> Data {
        let dict = makeTXTRecordDictionary(
            fingerprint: fingerprint,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp,
            version: version,
            os: os
        )
        let dataDict = dict.mapValues { Data($0.utf8) }
        return NetService.data(fromTXTRecord: dataDict)
    }

    /// Decodes an RFC 6763 DNS-SD TXT record blob safely into UTF-8 key-value pairs
    /// (immune to Foundation's `NSNull` bridging crash on empty/boolean keys).
    public nonisolated static func parseTXTRecordData(_ data: Data) -> [String: String] {
        var result: [String: String] = [:]
        var idx = data.startIndex
        while idx < data.endIndex {
            let length = Int(data[idx])
            idx = data.index(after: idx)
            guard length > 0 else { continue }
            guard let end = data.index(idx, offsetBy: length, limitedBy: data.endIndex) else {
                break
            }
            let entry = data[idx..<end]
            idx = end
            if let eq = entry.firstIndex(of: 0x3D) { // '='
                let key = String(decoding: entry[..<eq], as: UTF8.self)
                let value = String(decoding: entry[entry.index(after: eq)...], as: UTF8.self)
                if !key.isEmpty {
                    result[key] = value
                }
            } else {
                let key = String(decoding: entry, as: UTF8.self)
                if !key.isEmpty {
                    result[key] = ""
                }
            }
        }
        return result
    }

    // MARK: - Lifecycle

    /// Starts advertising `_vela._udp.` on the main RunLoop.
    public func start(
        hostName: String,
        port: UInt16,
        fingerprint: String,
        lanIp: String,
        tailscaleIp: String
    ) {
        stop()

        let trimmedName = hostName.trimmingCharacters(in: .whitespacesAndNewlines)
        let serviceName = trimmedName.isEmpty ? "Vela Host" : trimmedName
        let netService = NetService(
            domain: Self.serviceDomain,
            type: Self.serviceType,
            name: serviceName,
            port: Int32(port)
        )
        netService.delegate = self

        let txtData = Self.makeTXTRecordData(
            fingerprint: fingerprint,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp
        )
        netService.setTXTRecord(txtData)
        netService.schedule(in: .main, forMode: .common)
        netService.publish()

        self.service = netService
        self.lastTXTData = txtData
        self.lastErrorCode = nil
    }

    /// Updates the published TXT record if any network address or fingerprint changed.
    public func updateTXT(fingerprint: String, lanIp: String, tailscaleIp: String) {
        guard let service else { return }
        let txtData = Self.makeTXTRecordData(
            fingerprint: fingerprint,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp
        )
        guard txtData != lastTXTData else { return }
        lastTXTData = txtData
        service.setTXTRecord(txtData)
    }

    /// Stops advertising `_vela._udp.` cleanly.
    public func stop() {
        if let service {
            service.delegate = nil
            service.stop()
            service.remove(from: .main, forMode: .common)
        }
        service = nil
        lastTXTData = nil
        if isPublished {
            isPublished = false
            onPublishStateChange?(false)
        }
        publishedServiceName = nil
    }
}

extension VelaBonjourAdvertiser: NetServiceDelegate {
    public nonisolated func netServiceDidPublish(_ sender: NetService) {
        let publishedName = sender.name
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.isPublished = true
            self.publishedServiceName = publishedName
            self.lastErrorCode = nil
            self.onPublishStateChange?(true)
        }
    }

    public nonisolated func netService(_ sender: NetService, didNotPublish errorDict: [String: NSNumber]) {
        let code = errorDict[NetService.errorCode]?.intValue
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.isPublished = false
            self.lastErrorCode = code
            self.onPublishStateChange?(false)
        }
    }

    public nonisolated func netServiceDidStop(_ sender: NetService) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.isPublished = false
            self.onPublishStateChange?(false)
        }
    }
}
