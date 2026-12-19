import Foundation
import os
import XCTest
@testable import VelaHostCore

final class PairingInfoTests: XCTestCase {

    func testGlobalUnicastIPv6Classification() {
        // Valid global unicast (2000::/3 — first nibble 2 or 3)
        XCTAssertTrue(VelaPairingInfo.isGlobalUnicastIPv6("240e:390:1234:5678::1"))
        XCTAssertTrue(VelaPairingInfo.isGlobalUnicastIPv6("2001:4860:4860::8888"))
        XCTAssertTrue(VelaPairingInfo.isGlobalUnicastIPv6("3fff::1"))
        XCTAssertTrue(VelaPairingInfo.isGlobalUnicastIPv6("2409:8a1e:abcd::42"))

        // Excluded scopes and malformed inputs
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("fe80::1"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("fe80::1%en0"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("fc00::1"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("fd7a:115c:a1e0::1"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("::1"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("::"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("ff02::1"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("::ffff:192.168.1.1"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("192.168.1.10"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("[240e::1]"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6("240e::1%en0"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6(" 240e::1"))
        XCTAssertFalse(VelaPairingInfo.isGlobalUnicastIPv6(""))
    }

    func testSelectPreferredGlobalIPv6sFiltersInterfacesAndFlagsAndPrefersStable() {
        let hexCandidates: [VelaIPv6Candidate] = [
            VelaIPv6Candidate(iface: "utun5", address: "240e:1::1", flags6: 0),
            VelaIPv6Candidate(iface: "awdl0", address: "240e:1::2", flags6: 0),
            VelaIPv6Candidate(iface: "llw0", address: "240e:1::3", flags6: 0),
            VelaIPv6Candidate(iface: "bridge0", address: "240e:1::4", flags6: 0),
            VelaIPv6Candidate(iface: "lo0", address: "::1", flags6: 0),
            VelaIPv6Candidate(iface: "en0", address: "fe80::1", flags6: 0),
            VelaIPv6Candidate(iface: "en0", address: "fd12:3456::1", flags6: 0),
            VelaIPv6Candidate(iface: "en0", address: "240e:bad::1", flags6: VelaPairingInfo.in6IffDeprecated),
            VelaIPv6Candidate(iface: "en0", address: "240e:bad::2", flags6: VelaPairingInfo.in6IffTentative),
            VelaIPv6Candidate(iface: "en0", address: "240e:bad::3", flags6: VelaPairingInfo.in6IffDuplicated),
            VelaIPv6Candidate(iface: "en0", address: "240e:bad::4", flags6: VelaPairingInfo.in6IffDetached),
            VelaIPv6Candidate(iface: "en12", address: "240e:390::a100", flags6: VelaPairingInfo.in6IffTemporary),
            VelaIPv6Candidate(iface: "en0", address: "240e:390::b000", flags6: 0),
            VelaIPv6Candidate(iface: "en12", address: "240e:390::c012", flags6: 0),
            VelaIPv6Candidate(iface: "en0", address: "240e:390::d001", flags6: VelaPairingInfo.in6IffTemporary)
        ]

        let selected = VelaPairingInfo.selectPreferredGlobalIPv6s(
            candidates: hexCandidates,
            primaryInterface: "en12",
            maxCount: 2
        )
        // Both stable addresses beat temporary addresses; primary en12 beats secondary en0.
        XCTAssertEqual(selected, ["240e:390::c012", "240e:390::b000"])

        // When only 1 stable + 2 temporary exist, stable comes first followed by primary temporary (capped to 2).
        let mixedCandidates: [VelaIPv6Candidate] = [
            VelaIPv6Candidate(iface: "en0", address: "240e:390::1000", flags6: VelaPairingInfo.in6IffTemporary),
            VelaIPv6Candidate(iface: "en12", address: "240e:390::2000", flags6: VelaPairingInfo.in6IffTemporary),
            VelaIPv6Candidate(iface: "en0", address: "240e:390::3000", flags6: 0)
        ]
        let mixedSelected = VelaPairingInfo.selectPreferredGlobalIPv6s(
            candidates: mixedCandidates,
            primaryInterface: "en12",
            maxCount: 2
        )
        XCTAssertEqual(mixedSelected, ["240e:390::3000", "240e:390::2000"])
    }

    func testDetectLocalGlobalIPv6sReturnsValidBoundedAddresses() {
        let detected = VelaPairingInfo.detectLocalGlobalIPv6s()
        XCTAssertLessThanOrEqual(detected.count, 2)
        for addr in detected {
            XCTAssertTrue(VelaPairingInfo.isGlobalUnicastIPv6(addr), "Detected non-global IPv6: \(addr)")
        }
    }

    func testPairingInfoOptionalIPv6QRSerializationAndParsing() throws {
        let fp = String(repeating: "a1b2c3d4", count: 8)
        let withoutIPv6 = VelaPairingInfo(
            hostName: "MacBook-Pro",
            lanIp: "192.168.1.10",
            tailscaleIp: "100.64.10.20",
            port: 47890,
            fingerprint: fp
        )
        let objWithout = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(withoutIPv6.toQRJSONString().utf8)) as? [String: Any]
        )
        XCTAssertNil(objWithout["ipv6"], "ipv6 key must be omitted when empty")

        let withIPv6 = VelaPairingInfo(
            hostName: "MacBook-Pro",
            lanIp: "192.168.1.10",
            tailscaleIp: "100.64.10.20",
            port: 47890,
            fingerprint: fp,
            ipv6: "240e:390:1234::42"
        )
        let jsonWith = withIPv6.toQRJSONString()
        let objWith = try XCTUnwrap(
            JSONSerialization.jsonObject(with: Data(jsonWith.utf8)) as? [String: Any]
        )
        XCTAssertEqual(objWith["ipv6"] as? String, "240e:390:1234::42")

        let parsed = try XCTUnwrap(VelaPairingInfo.parseQRJSON(jsonWith))
        XCTAssertEqual(parsed, withIPv6)

        // Canonical `ips` payload containing global IPv6 extracts cleanly into `ipv6`
        let canonical = #"{"host":"Studio","port":47890,"fp":"\#(fp)","ips":["192.168.1.10","240e:390::99","100.64.1.2"]}"#
        let parsedCanonical = try XCTUnwrap(VelaPairingInfo.parseQRJSON(canonical))
        XCTAssertEqual(parsedCanonical.lanIp, "192.168.1.10")
        XCTAssertEqual(parsedCanonical.tailscaleIp, "100.64.1.2")
        XCTAssertEqual(parsedCanonical.ipv6, "240e:390::99")

        // IPv6-only QR payload is valid; whitespace inside ipv6 is rejected
        let ipv6Only = #"{"v":1,"name":"RemoteMac","port":47890,"ipv6":"240e:390::77"}"#
        XCTAssertEqual(VelaPairingInfo.parseQRJSON(ipv6Only)?.ipv6, "240e:390::77")
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"v":1,"name":"RemoteMac","port":47890,"ipv6":"240e:390::77 "}"#))
    }

    func testNetworkSummaryExposesGlobalIPv6s() {
        let summary = VelaNetworkSummary(
            lanIp: "192.168.1.20",
            tailscaleIp: "100.64.1.5",
            globalIPv6s: ["240e:390::1", "240e:390::2"]
        )
        XCTAssertTrue(summary.hasIPv6)
        XCTAssertEqual(summary.ipv6, "240e:390::1")
        XCTAssertEqual(summary.globalIPv6s, ["240e:390::1", "240e:390::2"])

        let noV6 = VelaNetworkSummary(lanIp: "192.168.1.20", tailscaleIp: "")
        XCTAssertFalse(noV6.hasIPv6)
        XCTAssertNil(noV6.ipv6)
    }

    func testHostSessionControllerPublishesAndDeduplicatesDirectEndpointsJSON() throws {
        let controller = HostSessionController()
        let published = OSAllocatedUnfairLock<[String]>(initialState: [])
        controller.p2pBridge.setDirectEndpointsOverrideForTest = { json in
            published.withLock { $0.append(json) }
            return true
        }

        XCTAssertTrue(
            controller.publishCurrentDirectEndpoints(
                force: true,
                detectedIPv4s: (lan: "192.168.1.86", tailscale: "100.97.36.39"),
                detectedGlobalIPv6s: ["240e:390:1234::1"],
                overridePort: 47890
            )
        )
        // Identical network snapshot without force=true is deduplicated (zero churn).
        XCTAssertFalse(
            controller.publishCurrentDirectEndpoints(
                force: false,
                detectedIPv4s: (lan: "192.168.1.86", tailscale: "100.97.36.39"),
                detectedGlobalIPv6s: ["240e:390:1234::1"],
                overridePort: 47890
            )
        )
        // Changed IPv6 snapshot publishes immediately.
        XCTAssertTrue(
            controller.publishCurrentDirectEndpoints(
                force: false,
                detectedIPv4s: (lan: "192.168.1.86", tailscale: "100.97.36.39"),
                detectedGlobalIPv6s: ["240e:390:1234::2"],
                overridePort: 47890
            )
        )

        let captured = published.withLock { $0 }
        XCTAssertEqual(captured.count, 2)
        let firstObj = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(captured[0].utf8)) as? [String: Any])
        XCTAssertEqual(firstObj["type"] as? String, "host_direct_endpoints")
        XCTAssertEqual(firstObj["lan_ipv4"] as? String, "192.168.1.86")
        XCTAssertEqual(firstObj["tailscale_ip"] as? String, "100.97.36.39")
        XCTAssertEqual(firstObj["global_ipv6s"] as? [String], ["240e:390:1234::1"])
        XCTAssertEqual((firstObj["port"] as? NSNumber)?.uint16Value, 47890)
    }
}
