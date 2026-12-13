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

/// Compact QR pairing payload shared byte-for-byte with the Android & Desktop clients:
/// `{"v":1,"name":"<hostName>","os":"macos","lan":"<lanIpv4>","ts":"<tailscaleIpv4>","port":47890,"fp":"<64-hex-sha256>","p2p":"<optional-endpoint-id>","pairing_token":"<optional-token>"}`
public struct VelaPairingInfo: Sendable, Equatable {
    public let hostName: String
    public let lanIp: String
    public let tailscaleIp: String
    public let port: UInt16
    public let fingerprint: String
    public let p2pEndpointId: String?
    public let pairingToken: String?

    public init(
        hostName: String,
        lanIp: String,
        tailscaleIp: String,
        port: UInt16,
        fingerprint: String,
        p2pEndpointId: String? = nil,
        pairingToken: String? = nil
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
    }

    /// Serializes pairing metadata into the exact compact JSON contract expected by Android & Desktop clients.
    /// Includes `"p2p"` and `"pairing_token"` only when non-empty.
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
            pairing_token: pairingToken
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
                if isTailscaleIPv4(rawIp) {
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

        guard !lan.isEmpty || !ts.isEmpty || !p2p.isEmpty else { return nil }
        return VelaPairingInfo(
            hostName: hostName,
            lanIp: lan,
            tailscaleIp: ts,
            port: decoded.port,
            fingerprint: cleanFp,
            p2pEndpointId: p2p.isEmpty ? nil : p2p,
            pairingToken: token.isEmpty ? nil : token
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

/// Non-blocking snapshot of the Mac host's LAN, Tailscale, and optional USB Ethernet reachability for UI display.
public struct VelaNetworkSummary: Sendable, Equatable {
    public let lanIp: String
    public let tailscaleIp: String
    public let magicDNSSuffix: String?
    public let usbEthernetIp: String?

    public var hasLan: Bool { !lanIp.isEmpty }
    public var hasTailscale: Bool { !tailscaleIp.isEmpty }
    public var hasUsbEthernet: Bool { !(usbEthernetIp ?? "").isEmpty }

    public init(lanIp: String, tailscaleIp: String, magicDNSSuffix: String? = nil, usbEthernetIp: String? = nil) {
        self.lanIp = lanIp
        self.tailscaleIp = tailscaleIp
        self.magicDNSSuffix = magicDNSSuffix
        self.usbEthernetIp = usbEthernetIp
    }

    /// Detects live LAN IPv4, Tailscale IPv4, optional USB Ethernet IPv4, and optional `*.ts.net` MagicDNS search suffix without spawning subprocesses.
    public static func detect() -> VelaNetworkSummary {
        let detected = VelaPairingInfo.detectLocalIPv4s()
        let usbIp = VelaPairingInfo.detectUsbEthernetIPv4()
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
            usbEthernetIp: usbIp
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
