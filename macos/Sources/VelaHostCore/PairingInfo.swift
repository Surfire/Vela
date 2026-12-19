import AppKit
import CoreGraphics
import CoreImage
import Darwin
import Foundation
import SystemConfiguration

/// Classification of a local IPv4 address for Vela QR pairing discovery.
public enum VelaIPv4Kind: Sendable, Equatable {
    case lan
    case tailscale
    case other
}

/// Discovered local IPv6 interface/address candidate paired with macOS `SIOCGIFAFLAG_IN6` address flags.
public struct VelaIPv6Candidate: Sendable, Equatable {
    public let iface: String
    public let address: String
    public let flags6: Int32

    public init(iface: String, address: String, flags6: Int32 = 0) {
        self.iface = iface
        self.address = address
        self.flags6 = flags6
    }
}

/// Compact QR pairing payload shared byte-for-byte with the Android & Desktop clients:
/// `{"v":1,"name":"<hostName>","os":"macos","lan":"<lanIpv4>","ts":"<tailscaleIpv4>","port":47890,"fp":"<64-hex-sha256>","p2p":"<optional-endpoint-id>","pairing_token":"<optional-token>","ipv6":"<optional-global-ipv6>"}`
public struct VelaPairingInfo: Sendable, Equatable {
    /// macOS `netinet6/in6_var.h` IPv6 address flags (`SIOCGIFAFLAG_IN6`).
    public static let in6IffTentative: Int32 = 0x0002
    public static let in6IffDuplicated: Int32 = 0x0004
    public static let in6IffDetached: Int32 = 0x0008
    public static let in6IffDeprecated: Int32 = 0x0010
    public static let in6IffTemporary: Int32 = 0x0080
    /// macOS `_IOWR('i', 73, struct in6_ifreq)` (`sizeof(struct in6_ifreq) == 288`).
    private static let siocgifaflagIn6: UInt = 0xc1206949

    public let hostName: String
    public let lanIp: String
    public let tailscaleIp: String
    public let port: UInt16
    public let fingerprint: String
    public let p2pEndpointId: String?
    public let pairingToken: String?
    public let ipv6: String?

    public init(
        hostName: String,
        lanIp: String,
        tailscaleIp: String,
        port: UInt16,
        fingerprint: String,
        p2pEndpointId: String? = nil,
        pairingToken: String? = nil,
        ipv6: String? = nil
    ) {
        self.hostName = hostName
        self.lanIp = lanIp
        self.tailscaleIp = tailscaleIp
        self.port = port
        self.fingerprint = fingerprint
        let trimmedP2P = p2pEndpointId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        self.p2pEndpointId = trimmedP2P.isEmpty ? nil : trimmedP2P
        let trimmedToken = pairingToken?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        self.pairingToken = trimmedToken.isEmpty ? nil : trimmedToken
        let trimmedIpv6 = ipv6?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        self.ipv6 = trimmedIpv6.isEmpty ? nil : trimmedIpv6
    }

    private struct QRPayload: Codable {
        let v: Int
        let name: String
        let os: String?
        let lan: String
        let ts: String
        let port: UInt16
        let fp: String
        let p2p: String?
        let pairing_token: String?
        let ipv6: String?
    }

    /// Serializes pairing metadata into the exact compact JSON contract expected by Android & Desktop clients.
    /// Includes `"p2p"`, `"pairing_token"`, and `"ipv6"` only when non-empty.
    public func toQRJSONString() -> String {
        let payload = QRPayload(
            v: 1,
            name: hostName,
            os: "macos",
            lan: lanIp,
            ts: tailscaleIp,
            port: port,
            fp: fingerprint,
            p2p: p2pEndpointId,
            pairing_token: pairingToken,
            ipv6: ipv6
        )
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        guard let data = try? encoder.encode(payload),
              let str = String(data: data, encoding: .utf8)
        else {
            return #"{"v":1,"name":"","lan":"","ts":"","port":\#(port),"fp":""}"#
        }
        return str
    }

    private struct FlexibleQRPayload: Decodable {
        let v: Int?
        let name: String?
        let host: String?
        let os: String?
        let lan: String?
        let ts: String?
        let ipv6: String?
        let ips: [String]?
        let port: UInt16
        let fp: String?
        let p2p: String?
        let pairing_token: String?
    }

    private static func containsWhitespaceOrControl(_ value: String) -> Bool {
        value.unicodeScalars.contains { scalar in
            scalar.value <= 0x20 || scalar.value == 0x7F || CharacterSet.whitespacesAndNewlines.contains(scalar)
        }
    }

    private static func isStrictHex64(_ value: String) -> Bool {
        guard value.count == 64 else { return false }
        return value.utf8.allSatisfy { b in
            (b >= 0x30 && b <= 0x39)
                || (b >= 0x41 && b <= 0x46)
                || (b >= 0x61 && b <= 0x66)
        }
    }

    private static func isTailscaleIPv4(_ ip: String) -> Bool {
        let parts = ip.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4,
              let a = UInt8(parts[0]),
              let b = UInt8(parts[1]),
              UInt8(parts[2]) != nil,
              UInt8(parts[3]) != nil else {
            return false
        }
        return a == 100 && b >= 64 && b <= 127
    }

    /// Validates an optional endpoint/token field before trimming:
    /// treats `nil`, empty, or whitespace-only values as absent (`""`), while rejecting any
    /// non-blank raw value containing leading/trailing/embedded whitespace or control characters.
    private static func validateOptionalNoWhitespaceField(_ raw: String?) -> String? {
        guard let raw else { return "" }
        if raw.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return ""
        }
        guard !containsWhitespaceOrControl(raw) else {
            return nil
        }
        return raw
    }

    /// Parses both compact QR (`{v:1, name, lan, ts, port, fp, ...}`) and canonical `vela-domain`
    /// (`{host, ips, port, fp, ...}`) pairing JSON payloads with strict optional `v == 1`,
    /// 64-hex `fp`, and pre-trim no-whitespace validation.
    public static func parseQRJSON(_ raw: String) -> VelaPairingInfo? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let data = trimmed.data(using: .utf8),
              let decoded = try? JSONDecoder().decode(FlexibleQRPayload.self, from: data),
              decoded.port > 0 else {
            return nil
        }
        if let version = decoded.v, version != 1 {
            return nil
        }

        let hostName = (decoded.name ?? decoded.host ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if decoded.name == nil && decoded.host != nil && hostName.isEmpty {
            return nil
        }

        // Validate raw values BEFORE trimming so trailing/leading/embedded whitespace or control chars
        // like `"192.168.1.10\n"` or `" 192.168.1.10 "` fail closed matching `core/vela-domain`.
        guard var lan = validateOptionalNoWhitespaceField(decoded.lan),
              var ts = validateOptionalNoWhitespaceField(decoded.ts),
              var ipv6 = validateOptionalNoWhitespaceField(decoded.ipv6),
              let p2p = validateOptionalNoWhitespaceField(decoded.p2p),
              let token = validateOptionalNoWhitespaceField(decoded.pairing_token) else {
            return nil
        }

        let rawFp = decoded.fp ?? ""
        if !rawFp.isEmpty && containsWhitespaceOrControl(rawFp) {
            return nil
        }

        if let rawIps = decoded.ips {
            for rawIp in rawIps {
                guard !rawIp.isEmpty else { continue }
                if containsWhitespaceOrControl(rawIp) {
                    return nil
                }
                if isGlobalUnicastIPv6(rawIp) {
                    if ipv6.isEmpty { ipv6 = rawIp }
                } else if isTailscaleIPv4(rawIp) {
                    if ts.isEmpty { ts = rawIp }
                } else if lan.isEmpty {
                    lan = rawIp
                } else if ts.isEmpty {
                    ts = rawIp
                }
            }
        }

        let cleanFp = rawFp.replacingOccurrences(of: ":", with: "").lowercased()
        if !cleanFp.isEmpty && !isStrictHex64(cleanFp) {
            return nil
        }

        guard !lan.isEmpty || !ts.isEmpty || !ipv6.isEmpty || !p2p.isEmpty else { return nil }
        return VelaPairingInfo(
            hostName: hostName,
            lanIp: lan,
            tailscaleIp: ts,
            port: decoded.port,
            fingerprint: cleanFp,
            p2pEndpointId: p2p.isEmpty ? nil : p2p,
            pairingToken: token.isEmpty ? nil : token,
            ipv6: ipv6.isEmpty ? nil : ipv6
        )
    }

    /// Classifies an IPv4 address and interface name as LAN (RFC 1918 on physical `en*`),
    /// Tailscale (RFC 6598 `100.64.0.0/10`), or `.other` (loopback, link-local, virtual bridges, etc.).
    public static func classifyIPv4(_ ip: String, ifaceName: String) -> VelaIPv4Kind {
        let parts = ip.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4,
              let a = UInt8(parts[0]),
              let b = UInt8(parts[1]),
              UInt8(parts[2]) != nil,
              UInt8(parts[3]) != nil
        else {
            return .other
        }

        // Reject loopback (127.0.0.0/8) and link-local (169.254.0.0/16)
        if a == 127 || (a == 169 && b == 254) {
            return .other
        }

        // Tailscale IPv4: 100.64.0.0/10 (RFC 6598 CGNAT: 100.64..127.x.x)
        if a == 100 && b >= 64 && b <= 127 {
            return .tailscale
        }

        // Ignore loopback/tunnel/peer-to-peer/bridge interfaces for LAN discovery
        let ignoredPrefixes = ["lo", "utun", "awdl", "llw", "bridge"]
        if ignoredPrefixes.contains(where: { ifaceName.hasPrefix($0) }) {
            return .other
        }

        // Prefer private RFC 1918 addresses on physical macOS `en*` interfaces
        let isPrivateRFC1918 =
            (a == 192 && b == 168) ||
            (a == 10) ||
            (a == 172 && b >= 16 && b <= 31)

        if isPrivateRFC1918 && ifaceName.hasPrefix("en") {
            return .lan
        }

        return .other
    }

    /// Queries macOS SystemConfiguration (`State:/Network/Global/IPv4`) for the OS-designated
    /// primary physical IPv4 interface (e.g. Ethernet `en12` when a Mac is dual-homed on Ethernet + Wi-Fi `en0`).
    /// Immune to FlClash/mihomo TUN (`198.18.0.0/15`) and Tailscale `utun*` default-route overrides.
    public static func primaryIPv4InterfaceName() -> String? {
        guard let store = SCDynamicStoreCreate(nil, "app.vela.host.net" as CFString, nil, nil),
              let dict = SCDynamicStoreCopyValue(store, "State:/Network/Global/IPv4" as CFString) as? [String: Any],
              let primary = dict["PrimaryInterface"] as? String,
              !primary.isEmpty
        else {
            return nil
        }
        return primary
    }

    /// Selects the preferred LAN IPv4 address from discovered `en*` candidates.
    /// Always prefers the OS `primaryInterface` (preventing asymmetric UDP/QUIC drops on dual-homed
    /// Ethernet + Wi-Fi Macs), falling back deterministically to the lowest-numbered `en*` interface.
    public static func selectPreferredLanIPv4(
        candidates: [(iface: String, ip: String)],
        primaryInterface: String?
    ) -> String {
        guard !candidates.isEmpty else { return "" }
        let sorted = candidates.sorted { lhs, rhs in
            if let primary = primaryInterface {
                let lPrimary = lhs.iface == primary
                let rPrimary = rhs.iface == primary
                if lPrimary != rPrimary { return lPrimary && !rPrimary }
            }
            let lNum = Int(lhs.iface.dropFirst(2)) ?? Int.max
            let rNum = Int(rhs.iface.dropFirst(2)) ?? Int.max
            if lNum != rNum { return lNum < rNum }
            return lhs.iface < rhs.iface
        }
        return sorted.first?.ip ?? ""
    }

    /// Detects whether an IPv4 address / interface pair matches a typical USB Ethernet / RNDIS
    /// tethering link (`192.168.42.x` Android USB tethering or `172.20.x.x` USB Ethernet) without
    /// altering existing LAN/Tailscale classification priority.
    public static func isLikelyUsbEthernetIPv4(_ ip: String, ifaceName: String) -> Bool {
        let parts = ip.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4,
              let a = UInt8(parts[0]),
              let b = UInt8(parts[1]),
              let c = UInt8(parts[2]),
              UInt8(parts[3]) != nil
        else {
            return false
        }
        guard ifaceName.hasPrefix("en") || ifaceName.hasPrefix("bridge") else {
            return false
        }
        if a == 192 && b == 168 && c == 42 {
            return true
        }
        if a == 172 && b == 20 {
            return true
        }
        return false
    }

    /// Detects an active USB Ethernet / RNDIS IPv4 address if one is attached, preserving
    /// existing LAN and Tailscale priority untouched.
    public static func detectUsbEthernetIPv4() -> String? {
        var ifaddrPtr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddrPtr) == 0, let firstAddr = ifaddrPtr else {
            return nil
        }
        defer { freeifaddrs(ifaddrPtr) }

        var cursor: UnsafeMutablePointer<ifaddrs>? = firstAddr
        while let ptr = cursor {
            defer { cursor = ptr.pointee.ifa_next }
            let flags = Int32(ptr.pointee.ifa_flags)
            guard (flags & IFF_UP) != 0, (flags & IFF_LOOPBACK) == 0 else { continue }
            guard let addr = ptr.pointee.ifa_addr, addr.pointee.sa_family == UInt8(AF_INET) else { continue }

            var hostBuf = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            let rc = getnameinfo(
                addr,
                socklen_t(addr.pointee.sa_len),
                &hostBuf,
                socklen_t(hostBuf.count),
                nil,
                0,
                NI_NUMERICHOST
            )
            guard rc == 0 else { continue }
            let nullIdx = hostBuf.firstIndex(of: 0) ?? hostBuf.count
            let ip = String(decoding: hostBuf.prefix(nullIdx).map { UInt8(bitPattern: $0) }, as: UTF8.self)
            let ifaceName = String(cString: ptr.pointee.ifa_name)
            if isLikelyUsbEthernetIPv4(ip, ifaceName: ifaceName) {
                return ip
            }
        }
        return nil
    }

    /// Auto-detects live non-loopback LAN and Tailscale IPv4 addresses via `getifaddrs`.
    public static func detectLocalIPv4s() -> (lan: String, tailscale: String) {
        var ifaddrPtr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddrPtr) == 0, let firstAddr = ifaddrPtr else {
            return ("", "")
        }
        defer { freeifaddrs(ifaddrPtr) }

        var lanCandidates: [(iface: String, ip: String)] = []
        var tsCandidates: [(iface: String, ip: String)] = []

        var cursor: UnsafeMutablePointer<ifaddrs>? = firstAddr
        while let ptr = cursor {
            defer { cursor = ptr.pointee.ifa_next }

            let flags = Int32(ptr.pointee.ifa_flags)
            guard (flags & IFF_UP) != 0, (flags & IFF_LOOPBACK) == 0 else { continue }
            guard let addr = ptr.pointee.ifa_addr, addr.pointee.sa_family == UInt8(AF_INET) else { continue }

            var hostBuf = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            let rc = getnameinfo(
                addr,
                socklen_t(addr.pointee.sa_len),
                &hostBuf,
                socklen_t(hostBuf.count),
                nil,
                0,
                NI_NUMERICHOST
            )
            guard rc == 0 else { continue }

            let nullIdx = hostBuf.firstIndex(of: 0) ?? hostBuf.count
            let ip = String(decoding: hostBuf.prefix(nullIdx).map { UInt8(bitPattern: $0) }, as: UTF8.self)
            let ifaceName = String(cString: ptr.pointee.ifa_name)

            switch classifyIPv4(ip, ifaceName: ifaceName) {
            case .lan:
                lanCandidates.append((ifaceName, ip))
            case .tailscale:
                tsCandidates.append((ifaceName, ip))
            case .other:
                break
            }
        }

        let preferredLan = selectPreferredLanIPv4(
            candidates: lanCandidates,
            primaryInterface: primaryIPv4InterfaceName()
        )

        // Prefer utun* for Tailscale if multiple candidates exist
        tsCandidates.sort { lhs, rhs in
            let lUtun = lhs.iface.hasPrefix("utun")
            let rUtun = rhs.iface.hasPrefix("utun")
            if lUtun != rUtun { return lUtun && !rUtun }
            return lhs.iface < rhs.iface
        }

        return (preferredLan, tsCandidates.first?.ip ?? "")
    }

    /// Returns `true` iff `ip` is a valid global unicast IPv6 literal in `2000::/3`
    /// (first hex nibble `2` or `3`), strictly excluding link-local (`fe80::`), ULA (`fc00::/7`),
    /// loopback (`::1`), multicast (`ff00::/8`), scoped literals, and IPv4.
    public static func isGlobalUnicastIPv6(_ ip: String) -> Bool {
        guard !ip.isEmpty,
              !containsWhitespaceOrControl(ip),
              !ip.contains("%"),
              !ip.contains("["),
              !ip.contains("]") else {
            return false
        }
        var in6 = in6_addr()
        let rc = ip.withCString { inet_pton(AF_INET6, $0, &in6) }
        guard rc == 1 else { return false }
        let firstByte = withUnsafeBytes(of: in6) { raw -> UInt8 in
            raw.first ?? 0
        }
        return (firstByte & 0xE0) == 0x20
    }

    /// Returns `true` iff an IPv6 candidate is a non-deprecated, non-tentative, non-duplicated
    /// global unicast (`2000::/3`) address on a physical macOS `en*` interface.
    public static func isEligibleGlobalIPv6Candidate(
        address: String,
        ifaceName: String,
        flags6: Int32
    ) -> Bool {
        guard ifaceName.hasPrefix("en") else { return false }
        guard isGlobalUnicastIPv6(address) else { return false }
        let invalidMask = in6IffDeprecated | in6IffTentative | in6IffDuplicated | in6IffDetached
        return (flags6 & invalidMask) == 0
    }

    /// Queries macOS SystemConfiguration (`State:/Network/Global/IPv6`, falling back to IPv4)
    /// for the OS-designated primary physical interface.
    public static func primaryIPv6InterfaceName() -> String? {
        if let store = SCDynamicStoreCreate(nil, "app.vela.host.net6" as CFString, nil, nil),
           let dict = SCDynamicStoreCopyValue(store, "State:/Network/Global/IPv6" as CFString) as? [String: Any],
           let primary = dict["PrimaryInterface"] as? String,
           !primary.isEmpty {
            return primary
        }
        return primaryIPv4InterfaceName()
    }

    /// Selects up to `maxCount` (default 2) preferred global unicast IPv6 addresses on physical `en*`
    /// interfaces: non-temporary stable global IPv6 strictly first, followed by active temporary
    /// global IPv6, preferring `primaryInterface` and lowest `en*` index deterministically.
    public static func selectPreferredGlobalIPv6s(
        candidates: [VelaIPv6Candidate],
        primaryInterface: String?,
        maxCount: Int = 2
    ) -> [String] {
        guard maxCount > 0 else { return [] }
        let eligible = candidates.filter {
            isEligibleGlobalIPv6Candidate(address: $0.address, ifaceName: $0.iface, flags6: $0.flags6)
        }
        guard !eligible.isEmpty else { return [] }

        let sorted = eligible.sorted { lhs, rhs in
            let lTemp = (lhs.flags6 & in6IffTemporary) != 0
            let rTemp = (rhs.flags6 & in6IffTemporary) != 0
            if lTemp != rTemp { return !lTemp && rTemp }

            if let primary = primaryInterface {
                let lPrimary = lhs.iface == primary
                let rPrimary = rhs.iface == primary
                if lPrimary != rPrimary { return lPrimary && !rPrimary }
            }

            let lNum = Int(lhs.iface.dropFirst(2)) ?? Int.max
            let rNum = Int(rhs.iface.dropFirst(2)) ?? Int.max
            if lNum != rNum { return lNum < rNum }
            if lhs.iface != rhs.iface { return lhs.iface < rhs.iface }
            return lhs.address.lowercased() < rhs.address.lowercased()
        }

        var seen = Set<String>()
        var result: [String] = []
        result.reserveCapacity(min(maxCount, sorted.count))
        for item in sorted {
            let normalized = item.address.lowercased()
            if seen.insert(normalized).inserted {
                result.append(normalized)
                if result.count >= maxCount {
                    break
                }
            }
        }
        return result
    }

    private static func queryIPv6AddressFlags(
        socketFd: Int32,
        ifaceName: String,
        addrPtr: UnsafePointer<sockaddr>
    ) -> Int32? {
        guard socketFd >= 0 else { return nil }
        // Exact macOS `struct in6_ifreq` layout: 288 bytes (8-byte aligned),
        // `ifr_name[16]` at offset 0, `ifr_ifru.ifru_addr` (sockaddr_in6) and
        // output `ifr_ifru.ifru_flags6` (Int32) both at offset 16.
        var reqStorage = [UInt64](repeating: 0, count: 36)
        let copyAddrLen = min(Int(addrPtr.pointee.sa_len), MemoryLayout<sockaddr_in6>.size)
        guard copyAddrLen > 0 else { return nil }

        let nameBytes = Array(ifaceName.utf8.prefix(Int(IFNAMSIZ) - 1))
        let flags: Int32? = reqStorage.withUnsafeMutableBytes { rawBuf in
            guard let base = rawBuf.baseAddress else { return nil }
            for (idx, byte) in nameBytes.enumerated() {
                rawBuf[idx] = byte
            }
            memcpy(base.advanced(by: 16), addrPtr, copyAddrLen)
            let rc = ioctl(socketFd, siocgifaflagIn6, base)
            guard rc == 0 else { return nil }
            return rawBuf.load(fromByteOffset: 16, as: Int32.self)
        }
        return flags
    }

    /// Auto-detects up to 2 active, non-deprecated, non-tentative, non-duplicated global unicast
    /// (`2000::/3`) IPv6 addresses on physical `en*` interfaces via `getifaddrs` + `SIOCGIFAFLAG_IN6`.
    /// Prefers non-temporary stable global IPv6 first, followed by active temporary global IPv6.
    public static func detectLocalGlobalIPv6s() -> [String] {
        var ifaddrPtr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddrPtr) == 0, let firstAddr = ifaddrPtr else {
            return []
        }
        defer { freeifaddrs(ifaddrPtr) }

        let sockFd = socket(AF_INET6, SOCK_DGRAM, 0)
        guard sockFd >= 0 else { return [] }
        defer { close(sockFd) }

        var candidates: [VelaIPv6Candidate] = []
        var cursor: UnsafeMutablePointer<ifaddrs>? = firstAddr
        while let ptr = cursor {
            defer { cursor = ptr.pointee.ifa_next }

            let flags = Int32(ptr.pointee.ifa_flags)
            guard (flags & IFF_UP) != 0, (flags & IFF_LOOPBACK) == 0 else { continue }
            guard let addr = ptr.pointee.ifa_addr, addr.pointee.sa_family == UInt8(AF_INET6) else { continue }

            let ifaceName = String(cString: ptr.pointee.ifa_name)
            guard ifaceName.hasPrefix("en") else { continue }

            var sin6 = sockaddr_in6()
            let copyLen = min(Int(addr.pointee.sa_len), MemoryLayout<sockaddr_in6>.size)
            guard copyLen >= MemoryLayout<sockaddr_in6>.size else { continue }
            memcpy(&sin6, addr, MemoryLayout<sockaddr_in6>.size)

            var addrBuf = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
            var in6Addr = sin6.sin6_addr
            guard inet_ntop(AF_INET6, &in6Addr, &addrBuf, socklen_t(addrBuf.count)) != nil else { continue }
            let nullIdx = addrBuf.firstIndex(of: 0) ?? addrBuf.count
            let ip = String(decoding: addrBuf.prefix(nullIdx).map { UInt8(bitPattern: $0) }, as: UTF8.self)
            guard isGlobalUnicastIPv6(ip) else { continue }

            guard let flags6 = queryIPv6AddressFlags(socketFd: sockFd, ifaceName: ifaceName, addrPtr: addr) else {
                continue
            }
            candidates.append(VelaIPv6Candidate(iface: ifaceName, address: ip, flags6: flags6))
        }

        return selectPreferredGlobalIPv6s(
            candidates: candidates,
            primaryInterface: primaryIPv6InterfaceName(),
            maxCount: 2
        )
    }

    /// Renders a razor-sharp QR code `NSImage` using native CoreImage (`CIQRCodeGenerator`)
    /// with error-correction level `M` and nearest-neighbor scaling.
    public static func makeQRImage(from payload: String, scale: CGFloat = 8) -> NSImage? {
        guard !payload.isEmpty, scale > 0 else { return nil }
        guard let filter = CIFilter(name: "CIQRCodeGenerator") else { return nil }
        filter.setValue(Data(payload.utf8), forKey: "inputMessage")
        filter.setValue("M", forKey: "inputCorrectionLevel")

        guard let outputImage = filter.outputImage else { return nil }
        let extent = outputImage.extent.integral
        guard extent.width > 0, extent.height > 0 else { return nil }

        let context = CIContext(options: [.useSoftwareRenderer: false])
        guard let baseCG = context.createCGImage(outputImage, from: extent) else { return nil }

        let targetWidth = max(1, Int((extent.width * scale).rounded()))
        let targetHeight = max(1, Int((extent.height * scale).rounded()))

        guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
              let cgCtx = CGContext(
                data: nil,
                width: targetWidth,
                height: targetHeight,
                bitsPerComponent: 8,
                bytesPerRow: 0,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
              )
        else {
            return nil
        }

        cgCtx.interpolationQuality = .none
        cgCtx.setShouldAntialias(false)
        cgCtx.draw(baseCG, in: CGRect(x: 0, y: 0, width: targetWidth, height: targetHeight))

        guard let scaledCG = cgCtx.makeImage() else { return nil }
        return NSImage(cgImage: scaledCG, size: NSSize(width: targetWidth, height: targetHeight))
    }
}

/// Non-blocking snapshot of the Mac host's LAN, Tailscale, Global IPv6, and optional USB Ethernet reachability for UI display.
public struct VelaNetworkSummary: Sendable, Equatable {
    public let lanIp: String
    public let tailscaleIp: String
    public let magicDNSSuffix: String?
    public let usbEthernetIp: String?
    public let globalIPv6s: [String]

    public var ipv6: String? { globalIPv6s.first }
    public var hasLan: Bool { !lanIp.isEmpty }
    public var hasTailscale: Bool { !tailscaleIp.isEmpty }
    public var hasIPv6: Bool { !globalIPv6s.isEmpty }
    public var hasUsbEthernet: Bool { !(usbEthernetIp ?? "").isEmpty }

    public init(
        lanIp: String,
        tailscaleIp: String,
        magicDNSSuffix: String? = nil,
        usbEthernetIp: String? = nil,
        globalIPv6s: [String] = []
    ) {
        self.lanIp = lanIp
        self.tailscaleIp = tailscaleIp
        self.magicDNSSuffix = magicDNSSuffix
        self.usbEthernetIp = usbEthernetIp
        self.globalIPv6s = globalIPv6s
    }

    /// Detects live LAN IPv4, Tailscale IPv4, active global unicast IPv6, optional USB Ethernet IPv4,
    /// and optional `*.ts.net` MagicDNS search suffix without spawning subprocesses.
    public static func detect() -> VelaNetworkSummary {
        let detected = VelaPairingInfo.detectLocalIPv4s()
        let usbIp = VelaPairingInfo.detectUsbEthernetIPv4()
        let ipv6s = VelaPairingInfo.detectLocalGlobalIPv6s()
        let suffix: String?
        if !detected.tailscale.isEmpty,
           let resolv = try? String(contentsOfFile: "/etc/resolv.conf", encoding: .utf8) {
            suffix = parseMagicDNSSuffix(fromResolvConf: resolv)
        } else {
            suffix = nil
        }
        return VelaNetworkSummary(
            lanIp: detected.lan,
            tailscaleIp: detected.tailscale,
            magicDNSSuffix: suffix,
            usbEthernetIp: usbIp,
            globalIPv6s: ipv6s
        )
    }

    /// Extracts a Tailscale MagicDNS search domain (`*.ts.net`) from `/etc/resolv.conf` contents.
    public static func parseMagicDNSSuffix(fromResolvConf contents: String) -> String? {
        for rawLine in contents.split(whereSeparator: \.isNewline) {
            let line = rawLine.trimmingCharacters(in: .whitespaces)
            guard !line.hasPrefix("#") else { continue }
            let tokens = line.split(whereSeparator: \.isWhitespace)
            guard let directive = tokens.first,
                  directive == "search" || directive == "domain" else { continue }
            for token in tokens.dropFirst() {
                let candidate = token.trimmingCharacters(in: CharacterSet(charactersIn: "."))
                if candidate.lowercased().hasSuffix(".ts.net") {
                    return candidate
                }
            }
        }
        return nil
    }
}
