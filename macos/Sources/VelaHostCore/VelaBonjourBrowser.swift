import Combine
import Foundation

/// A remote Vela Host discovered on the local LAN via Bonjour/mDNS (`_vela._udp.`).
public struct VelaDiscoveredHost: Identifiable, Sendable, Equatable {
    public let id: String
    public let name: String
    public let hostOs: String
    public let lanIp: String
    public let tailscaleIp: String
    public let port: UInt16
    public let fingerprint: String

    public init(
        id: String,
        name: String,
        hostOs: String,
        lanIp: String,
        tailscaleIp: String,
        port: UInt16,
        fingerprint: String
    ) {
        self.id = id
        self.name = name
        self.hostOs = hostOs.lowercased()
        self.lanIp = lanIp
        self.tailscaleIp = tailscaleIp
        self.port = port
        self.fingerprint = fingerprint.lowercased()
    }

    public var primaryAddress: String {
        if !lanIp.isEmpty { return VelaSavedHost.formatEndpoint(host: lanIp, defaultPort: port) }
        if !tailscaleIp.isEmpty { return VelaSavedHost.formatEndpoint(host: tailscaleIp, defaultPort: port) }
        return ""
    }
}

/// On-demand LAN Bonjour browser for `_vela._udp.` hosts.
///
/// Starts only while the macOS Desktop Viewer is open and stops immediately on close (zero idle
/// background cost). Automatically excludes the local Mac host when `localFingerprint` is supplied.
@MainActor
public final class VelaBonjourBrowser: NSObject, ObservableObject {
    @Published public private(set) var discoveredHosts: [VelaDiscoveredHost] = []
    @Published public private(set) var isBrowsing: Bool = false

    private var browser: NetServiceBrowser?
    private var resolvingServices: [NetService] = []
    private var resolvedByKey: [String: VelaDiscoveredHost] = [:]
    private var localFingerprint: String = ""

    public override init() {
        super.init()
    }

    public func start(excludingLocalFingerprint: String = "") {
        stop()
        localFingerprint = excludingLocalFingerprint.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()

        let b = NetServiceBrowser()
        b.delegate = self
        b.schedule(in: .main, forMode: .common)
        b.searchForServices(ofType: VelaBonjourAdvertiser.serviceType, inDomain: VelaBonjourAdvertiser.serviceDomain)
        self.browser = b
        self.isBrowsing = true
    }

    public func stop() {
        if let browser {
            browser.delegate = nil
            browser.stop()
            browser.remove(from: .main, forMode: .common)
        }
        browser = nil
        for svc in resolvingServices {
            svc.delegate = nil
            svc.stop()
        }
        resolvingServices.removeAll()
        resolvedByKey.removeAll()
        discoveredHosts = []
        isBrowsing = false
    }

    private func publishSorted() {
        discoveredHosts = resolvedByKey.values.sorted {
            $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending
        }
    }

    private nonisolated static func extractIPv4Address(from addresses: [Data]?) -> String {
        guard let addresses else { return "" }
        for addrData in addresses {
            let ip: String? = addrData.withUnsafeBytes { raw in
                guard let base = raw.baseAddress, raw.count >= MemoryLayout<sockaddr_in>.size else {
                    return nil
                }
                let sa = base.assumingMemoryBound(to: sockaddr.self).pointee
                guard sa.sa_family == UInt8(AF_INET) else { return nil }
                var addr = base.assumingMemoryBound(to: sockaddr_in.self).pointee.sin_addr
                var buf = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
                guard inet_ntop(AF_INET, &addr, &buf, socklen_t(INET_ADDRSTRLEN)) != nil else {
                    return nil
                }
                return String(decoding: buf.prefix(while: { $0 != 0 }).map { UInt8(bitPattern: $0) }, as: UTF8.self)
            }
            if let ip, !ip.isEmpty, !ip.hasPrefix("127."), !ip.hasPrefix("169.254.") {
                return ip
            }
        }
        return ""
    }
}

extension VelaBonjourBrowser: NetServiceBrowserDelegate, NetServiceDelegate {
    public nonisolated func netServiceBrowser(
        _ browser: NetServiceBrowser,
        didFind service: NetService,
        moreComing: Bool
    ) {
        nonisolated(unsafe) let browserRef = browser
        nonisolated(unsafe) let serviceRef = service
        MainActor.assumeIsolated {
            guard self.browser === browserRef else { return }
            serviceRef.delegate = self
            self.resolvingServices.append(serviceRef)
            serviceRef.resolve(withTimeout: 4.0)
        }
    }

    public nonisolated func netServiceBrowser(
        _ browser: NetServiceBrowser,
        didRemove service: NetService,
        moreComing: Bool
    ) {
        nonisolated(unsafe) let browserRef = browser
        let serviceName = service.name
        MainActor.assumeIsolated {
            guard self.browser === browserRef else { return }
            self.resolvingServices.removeAll { $0.name == serviceName }
            self.resolvedByKey.removeValue(forKey: serviceName)
            self.publishSorted()
        }
    }

    public nonisolated func netServiceDidResolveAddress(_ sender: NetService) {
        let name = sender.name
        let port = sender.port > 0 ? UInt16(min(sender.port, Int(UInt16.max))) : 47890
        let txt = sender.txtRecordData().map(VelaBonjourAdvertiser.parseTXTRecordData) ?? [:]
        let resolvedIp = Self.extractIPv4Address(from: sender.addresses)

        MainActor.assumeIsolated {
            let fullFp = (txt["fullfp"] ?? txt["fp"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            if !self.localFingerprint.isEmpty && !fullFp.isEmpty {
                if self.localFingerprint == fullFp || self.localFingerprint.hasPrefix(fullFp) || fullFp.hasPrefix(self.localFingerprint) {
                    self.resolvedByKey.removeValue(forKey: name)
                    self.publishSorted()
                    return
                }
            }

            let lanIp = (txt["lan"]?.isEmpty == false ? txt["lan"]! : resolvedIp)
                .trimmingCharacters(in: .whitespacesAndNewlines)
            let tsIp = (txt["ts"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !lanIp.isEmpty || !tsIp.isEmpty else { return }

            let hostOs = (txt["os"] ?? "unknown").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let id = fullFp.isEmpty ? "\(name)-\(lanIp):\(port)" : fullFp
            let host = VelaDiscoveredHost(
                id: id,
                name: name,
                hostOs: hostOs,
                lanIp: lanIp,
                tailscaleIp: tsIp,
                port: port,
                fingerprint: fullFp.count == 64 ? fullFp : ""
            )
            self.resolvedByKey[name] = host
            self.publishSorted()
        }
    }
}
