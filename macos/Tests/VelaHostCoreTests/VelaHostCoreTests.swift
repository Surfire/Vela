import AppKit
import AudioToolbox
import CoreGraphics
import CoreMedia
import CryptoKit
import CVelaCore
import Foundation
import ImageIO
import VideoToolbox
import XCTest
@testable import VelaHostCore

final class VelaHostCoreTests: XCTestCase {

    // MARK: - InputAndAXEngine.chunkUTF16CodeUnits

    func testChunkUTF16EmptyAndASCII() {
        XCTAssertEqual(InputAndAXEngine.chunkUTF16CodeUnits(""), [])

        let short = "Hello, Vela!"
        let shortChunks = InputAndAXEngine.chunkUTF16CodeUnits(short, maxUnits: 20)
        XCTAssertEqual(shortChunks.count, 1)
        XCTAssertEqual(String(utf16CodeUnits: shortChunks[0], count: shortChunks[0].count), short)

        let longASCII = String(repeating: "a", count: 45)
        let longChunks = InputAndAXEngine.chunkUTF16CodeUnits(longASCII, maxUnits: 20)
        XCTAssertEqual(longChunks.map(\.count), [20, 20, 5])
        let joined = longChunks.flatMap { $0 }
        XCTAssertEqual(String(utf16CodeUnits: joined, count: joined.count), longASCII)
    }

    func testChunkUTF16MixedCJK() {
        let text = "你好Vela远程桌面测试：支持中英文混排、标点符号与多段切分，不会丢失任何字符！"
        let chunks = InputAndAXEngine.chunkUTF16CodeUnits(text, maxUnits: 20)
        XCTAssertGreaterThan(chunks.count, 1)
        for chunk in chunks {
            XCTAssertGreaterThan(chunk.count, 0)
            XCTAssertLessThanOrEqual(chunk.count, 20)
        }
        let roundtrip = chunks.map { String(utf16CodeUnits: $0, count: $0.count) }.joined()
        XCTAssertEqual(roundtrip, text)
    }

    func testChunkUTF16NeverSplitsSurrogatePairAtIndex19() {
        // 19 BMP ASCII units + 1 surrogate-pair emoji ("🚀" = U+D83D U+DE80) at UTF-16 indices 19..20 + tail
        let prefix = String(repeating: "x", count: 19)
        let text = prefix + "🚀" + "after"
        let chunks = InputAndAXEngine.chunkUTF16CodeUnits(text, maxUnits: 20)

        XCTAssertEqual(chunks.count, 2)
        // First chunk must step back to 19 units instead of cutting between U+D83D and U+DE80
        XCTAssertEqual(chunks[0].count, 19)
        XCTAssertFalse(UTF16.isLeadSurrogate(chunks[0].last!))

        // Second chunk must begin with the intact lead + trail surrogate pair
        XCTAssertGreaterThanOrEqual(chunks[1].count, 2)
        XCTAssertTrue(UTF16.isLeadSurrogate(chunks[1][0]))
        XCTAssertTrue(UTF16.isTrailSurrogate(chunks[1][1]))
        XCTAssertLessThanOrEqual(chunks[1].count, 20)

        // Each chunk decodes cleanly to valid UTF-16 and roundtrips identically
        let roundtrip = chunks.map { String(utf16CodeUnits: $0, count: $0.count) }.joined()
        XCTAssertEqual(roundtrip, text)
    }

    func testChunkUTF16DenseEmojisWithOddLimit() {
        let text = "😀🚀🎉🔥✨中文👨‍👩‍👧‍👦结束🚀🎯"
        for limit in [3, 5, 19, 20] {
            let chunks = InputAndAXEngine.chunkUTF16CodeUnits(text, maxUnits: limit)
            for chunk in chunks {
                XCTAssertGreaterThan(chunk.count, 0)
                XCTAssertLessThanOrEqual(chunk.count, limit)
                XCTAssertFalse(UTF16.isLeadSurrogate(chunk.last!), "Split lead surrogate at chunk end for limit=\(limit)")
                XCTAssertFalse(UTF16.isTrailSurrogate(chunk.first!), "Orphan trail surrogate at chunk start for limit=\(limit)")
            }
            let flat = chunks.flatMap { $0 }
            XCTAssertEqual(String(utf16CodeUnits: flat, count: flat.count), text)
        }
    }

    func testShouldSkipAXTextInsert() {
        // Terminals & Electron/IDE/Chromium apps must skip Level-1 AXSelectedText
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.apple.Terminal"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.googlecode.iterm2"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.stablyai.orca"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.microsoft.VSCode"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.microsoft.VSCodeInsiders"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.todesktop.230313mzl4w4u92"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.jetbrains.intellij"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.google.Chrome"))
        // Generic Electron app detected via framework probe skips AX even with an unknown bundle ID
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.acme.customchat", isElectronApp: true))
        XCTAssertTrue(InputAndAXEngine.isIntegratedTerminalIdeBundleId("com.stablyai.orca"))
        XCTAssertTrue(InputAndAXEngine.isElectronBundleId("com.stablyai.orca"))

        // Native AppKit apps must keep Level-1 AXSelectedText enabled
        XCTAssertFalse(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.apple.Notes"))
        XCTAssertFalse(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.apple.TextEdit"))
        XCTAssertFalse(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.apple.MobileSMS"))
    }

    // MARK: - InputAndAXEngine.mapNormalized

    func testMapNormalizedCornersClampingAndNonZeroOrigin() {
        let engine = InputAndAXEngine()
        let bounds = CGRect(x: 1920, y: -200, width: 1260, height: 2800)

        // Corners & center (right/bottom edges clamped to maxX-1 / maxY-1 so CGRect.contains is always true!)
        let topLeft = engine.mapNormalized(0.0, 0.0, in: bounds)
        let topRight = engine.mapNormalized(1.0, 0.0, in: bounds)
        let bottomLeft = engine.mapNormalized(0.0, 1.0, in: bounds)
        let bottomRight = engine.mapNormalized(1.0, 1.0, in: bounds)
        let center = engine.mapNormalized(0.5, 0.5, in: bounds)

        XCTAssertEqual(topLeft, CGPoint(x: 1920, y: -200))
        XCTAssertEqual(topRight, CGPoint(x: 3179, y: -200))
        XCTAssertEqual(bottomLeft, CGPoint(x: 1920, y: 2599))
        XCTAssertEqual(bottomRight, CGPoint(x: 3179, y: 2599))
        XCTAssertEqual(center, CGPoint(x: 2550, y: 1200))

        XCTAssertTrue(bounds.contains(topLeft))
        XCTAssertTrue(bounds.contains(topRight))
        XCTAssertTrue(bounds.contains(bottomLeft))
        XCTAssertTrue(bounds.contains(bottomRight))
        XCTAssertTrue(bounds.contains(center))

        // Out-of-range clamping
        XCTAssertEqual(engine.mapNormalized(-0.5, -10.0, in: bounds), CGPoint(x: 1920, y: -200))
        XCTAssertEqual(engine.mapNormalized(1.5, 99.0, in: bounds), CGPoint(x: 3179, y: 2599))
        XCTAssertEqual(engine.mapNormalized(-1.0, 2.0, in: bounds), CGPoint(x: 1920, y: 2599))
    }

    // MARK: - ProtocolCodec

    func testDecodeHello() throws {
        let json = """
        {"Hello":{"client_name":"Pixel-9","width":1260,"height":2800,"scale":3,"orientation":"Portrait","prefer_codec":"Hevc"}}
        """
        let msg = ProtocolCodec.decodeControl(Data(json.utf8))
        guard case let .hello(clientName, width, height, scale, orientation, preferCodec, pairingToken, clientId) = msg else {
            return XCTFail("Expected .hello, got \(String(describing: msg))")
        }
        XCTAssertEqual(clientName, "Pixel-9")
        XCTAssertEqual(width, 1260)
        XCTAssertEqual(height, 2800)
        XCTAssertEqual(scale, 3)
        XCTAssertEqual(orientation, .portrait)
        XCTAssertEqual(preferCodec, .hevc)
        XCTAssertNil(pairingToken)
        XCTAssertNil(clientId)
    }

    func testDecodeSetOrientation() throws {
        let json = """
        {"SetOrientation":{"orientation":"Landscape","width":2800,"height":1260,"scale":2}}
        """
        let msg = ProtocolCodec.decodeControl(Data(json.utf8))
        guard case let .setOrientation(orientation, width, height, scale) = msg else {
            return XCTFail("Expected .setOrientation, got \(String(describing: msg))")
        }
        XCTAssertEqual(orientation, .landscape)
        XCTAssertEqual(width, 2800)
        XCTAssertEqual(height, 1260)
        XCTAssertEqual(scale, 2)
    }

    func testDecodeTextCommitChineseAndEmoji() throws {
        let expectedText = "你好世界🚀👨‍💻\n第二行测试"
        let payload: [String: Any] = [
            "Input": [
                "TextCommit": [
                    "text": expectedText,
                    "bracketed_paste_if_multiline": true,
                ]
            ]
        ]
        let data = try JSONSerialization.data(withJSONObject: payload)
        let msg = ProtocolCodec.decodeControl(data)
        guard case let .textCommit(text, bracketed) = msg else {
            return XCTFail("Expected .textCommit, got \(String(describing: msg))")
        }
        XCTAssertEqual(text, expectedText)
        XCTAssertTrue(bracketed)
    }

    func testEncodeHelloAck() throws {
        let data = try XCTUnwrap(ProtocolCodec.helloAck(
            hostName: "MacBook-Pro",
            width: 1260,
            height: 2800,
            scale: 2,
            orientation: .portrait,
            codec: .hevc
        ))
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let ack = try XCTUnwrap(root["HelloAck"] as? [String: Any])
        XCTAssertEqual((ack["protocol_version"] as? NSNumber)?.intValue, 1)
        XCTAssertEqual(ack["host_name"] as? String, "MacBook-Pro")
        XCTAssertEqual((ack["display_width"] as? NSNumber)?.intValue, 1260)
        XCTAssertEqual((ack["display_height"] as? NSNumber)?.intValue, 2800)
        XCTAssertEqual((ack["scale"] as? NSNumber)?.intValue, 2)
        XCTAssertEqual(ack["orientation"] as? String, "Portrait")
        XCTAssertEqual(ack["active_codec"] as? String, "Hevc")
    }

    func testEncodeDisplayChanged() throws {
        let data = try XCTUnwrap(ProtocolCodec.displayChanged(
            width: 2800,
            height: 1260,
            scale: 2,
            orientation: .landscape
        ))
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let changed = try XCTUnwrap(root["DisplayChanged"] as? [String: Any])
        XCTAssertEqual((changed["width"] as? NSNumber)?.intValue, 2800)
        XCTAssertEqual((changed["height"] as? NSNumber)?.intValue, 1260)
        XCTAssertEqual((changed["scale"] as? NSNumber)?.intValue, 2)
        XCTAssertEqual(changed["orientation"] as? String, "Landscape")
    }

    func testDecodeReturnAllWindowsAndFocusWindow() {
        let listReq = ProtocolCodec.decodeControl(Data("\"WindowListRequest\"".utf8))
        guard case .windowListRequest = listReq else {
            return XCTFail("Expected .windowListRequest, got \(String(describing: listReq))")
        }

        let returnAll = ProtocolCodec.decodeControl(Data("\"ReturnAllWindows\"".utf8))
        guard case .returnAllWindows = returnAll else {
            return XCTFail("Expected .returnAllWindows, got \(String(describing: returnAll))")
        }

        let focusJson = #"{"FocusWindow":{"window_id":74978}}"#
        let focus = ProtocolCodec.decodeControl(Data(focusJson.utf8))
        guard case let .focusWindow(windowId) = focus else {
            return XCTFail("Expected .focusWindow, got \(String(describing: focus))")
        }
        XCTAssertEqual(windowId, 74978)
    }

    func testEncodeAppIconsResponseAndActiveAppChanged() throws {
        let iconsData = try XCTUnwrap(ProtocolCodec.appIconsResponse([
            (bundleId: "com.apple.Terminal", pngBase64: "iVBORw0KGgo="),
            (bundleId: "com.apple.finder", pngBase64: "iVBORw0KGgoAAAANSUhEUg=="),
        ]))
        let iconsRoot = try XCTUnwrap(JSONSerialization.jsonObject(with: iconsData) as? [String: Any])
        let iconsObj = try XCTUnwrap(iconsRoot["AppIconsResponse"] as? [String: Any])
        let iconsArr = try XCTUnwrap(iconsObj["icons"] as? [[String: Any]])
        XCTAssertEqual(iconsArr.count, 2)
        XCTAssertEqual(iconsArr[0]["bundle_id"] as? String, "com.apple.Terminal")
        XCTAssertEqual(iconsArr[0]["png_base64"] as? String, "iVBORw0KGgo=")
        XCTAssertEqual(iconsArr[1]["bundle_id"] as? String, "com.apple.finder")
        XCTAssertEqual(iconsArr[1]["png_base64"] as? String, "iVBORw0KGgoAAAANSUhEUg==")

        let activeData = try XCTUnwrap(ProtocolCodec.activeAppChanged(
            bundleId: "com.apple.Terminal",
            appName: "Terminal",
            isTerminal: true
        ))
        let activeRoot = try XCTUnwrap(JSONSerialization.jsonObject(with: activeData) as? [String: Any])
        let activeObj = try XCTUnwrap(activeRoot["ActiveAppChanged"] as? [String: Any])
        XCTAssertEqual(activeObj["bundle_id"] as? String, "com.apple.Terminal")
        XCTAssertEqual(activeObj["app_name"] as? String, "Terminal")
        XCTAssertEqual(activeObj["is_terminal"] as? Bool, true)
    }

    // MARK: - InputAndAXEngine Terminal Detection & App Icons

    func testIsTerminalBundleId() {
        XCTAssertTrue(InputAndAXEngine.isTerminalBundleId("com.apple.Terminal"))
        XCTAssertTrue(InputAndAXEngine.isTerminalBundleId("com.googlecode.iterm2"))
        XCTAssertTrue(InputAndAXEngine.isTerminalBundleId("com.mitchellh.ghostty"))
        XCTAssertTrue(InputAndAXEngine.isTerminalBundleId("io.alacritty"))
        XCTAssertTrue(InputAndAXEngine.isTerminalBundleId("net.kovidgoyal.kitty"))
        XCTAssertTrue(InputAndAXEngine.isTerminalBundleId("dev.warp.Warp-Stable"))
        XCTAssertTrue(InputAndAXEngine.isTerminalBundleId("com.github.wez.wezterm"))

        XCTAssertFalse(InputAndAXEngine.isTerminalBundleId("com.apple.finder"))
        XCTAssertFalse(InputAndAXEngine.isTerminalBundleId("com.apple.Notes"))
        XCTAssertFalse(InputAndAXEngine.isTerminalBundleId("com.google.Chrome"))
        XCTAssertFalse(InputAndAXEngine.isTerminalBundleId("com.microsoft.VSCode"))
    }

    func testExtractAppIconsBase64FinderAndCache() throws {
        let engine = InputAndAXEngine()
        let first = engine.extractAppIconsBase64(for: ["com.apple.finder"])
        XCTAssertEqual(first.count, 1)
        let entry = try XCTUnwrap(first.first)
        XCTAssertEqual(entry.bundleId, "com.apple.finder")
        XCTAssertFalse(entry.pngBase64.isEmpty)
        XCTAssertTrue(entry.pngBase64.hasPrefix("iVBOR"), "Expected PNG base64 prefix iVBOR, got \(entry.pngBase64.prefix(16))")

        // Verify valid 48x48 PNG payload
        let rawData = try XCTUnwrap(Data(base64Encoded: entry.pngBase64))
        XCTAssertGreaterThan(rawData.count, 32)
        let src = try XCTUnwrap(CGImageSourceCreateWithData(rawData as CFData, nil))
        let img = try XCTUnwrap(CGImageSourceCreateImageAtIndex(src, 0, nil))
        XCTAssertEqual(img.width, 48)
        XCTAssertEqual(img.height, 48)

        // Repeat call hits cache and returns identical base64
        let second = engine.extractAppIconsBase64(for: ["com.apple.finder", "com.apple.finder"])
        XCTAssertEqual(second.count, 1)
        XCTAssertEqual(second[0].bundleId, "com.apple.finder")
        XCTAssertEqual(second[0].pngBase64, entry.pngBase64)
    }

    // MARK: - VelaPairingInfo (QR Contract, IPv4 Classification, QR Image)

    func testPairingInfoQRJSONContract() throws {
        let fp = String(repeating: "a1b2c3d4", count: 8)
        let info = VelaPairingInfo(
            hostName: "MacBook-Pro",
            lanIp: "192.168.1.10",
            tailscaleIp: "100.64.10.20",
            port: 47890,
            fingerprint: fp
        )
        let json = info.toQRJSONString()
        XCTAssertFalse(json.contains("\n"))

        let data = try XCTUnwrap(json.data(using: .utf8))
        let obj = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(obj.keys), Set(["v", "name", "lan", "ts", "port", "fp", "os"]))
        XCTAssertEqual((obj["v"] as? NSNumber)?.intValue, 1)
        XCTAssertEqual(obj["name"] as? String, "MacBook-Pro")
        XCTAssertEqual(obj["lan"] as? String, "192.168.1.10")
        XCTAssertEqual(obj["ts"] as? String, "100.64.10.20")
        XCTAssertEqual((obj["port"] as? NSNumber)?.uint16Value, 47890)
        XCTAssertEqual(obj["fp"] as? String, fp)
        XCTAssertEqual(obj["os"] as? String, "macos")

        // Verify empty LAN/TS still serialize with exact keys and empty strings
        let minimal = VelaPairingInfo(
            hostName: "Studio",
            lanIp: "",
            tailscaleIp: "",
            port: 47890,
            fingerprint: fp
        )
        let minObj = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(minimal.toQRJSONString().utf8)) as? [String: Any])
        XCTAssertEqual(Set(minObj.keys), Set(["v", "name", "lan", "ts", "port", "fp", "os"]))
        XCTAssertEqual(minObj["lan"] as? String, "")
        XCTAssertEqual(minObj["ts"] as? String, "")
        XCTAssertEqual(minObj["os"] as? String, "macos")
    }

    func testClassifyIPv4() {
        // LAN RFC 1918 on physical en*
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("192.168.1.10", ifaceName: "en0"), .lan)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("10.0.0.42", ifaceName: "en1"), .lan)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("172.16.5.8", ifaceName: "en0"), .lan)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("172.31.255.1", ifaceName: "en5"), .lan)

        // Ignored virtual/bridge/tunnel interfaces must not classify as LAN
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("192.168.1.10", ifaceName: "bridge0"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("192.168.1.10", ifaceName: "utun2"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("192.168.1.10", ifaceName: "awdl0"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("192.168.1.10", ifaceName: "llw0"), .other)

        // Tailscale 100.64.0.0/10
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("100.64.10.20", ifaceName: "utun6"), .tailscale)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("100.64.0.1", ifaceName: "utun3"), .tailscale)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("100.127.255.254", ifaceName: "utun4"), .tailscale)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("100.63.0.1", ifaceName: "utun6"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("100.128.0.1", ifaceName: "utun6"), .other)

        // Loopback & link-local
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("127.0.0.1", ifaceName: "lo0"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("169.254.1.1", ifaceName: "en0"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("not-an-ip", ifaceName: "en0"), .other)
    }

    func testMakeQRImageReturnsCrispSquareImage() throws {
        let info = VelaPairingInfo(
            hostName: "TestMac",
            lanIp: "192.168.1.10",
            tailscaleIp: "100.64.10.20",
            port: 47890,
            fingerprint: String(repeating: "f", count: 64)
        )
        let image = try XCTUnwrap(VelaPairingInfo.makeQRImage(from: info.toQRJSONString(), scale: 8))
        XCTAssertEqual(image.size.width, image.size.height)
        XCTAssertGreaterThan(image.size.width, 100)
        XCTAssertGreaterThan(image.size.height, 100)
    }

    func testCapturePipelineEncodeStillImageCompactWebPOrJPEG() throws {
        let width = 1280
        let height = 720
        let colorSpace = try XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB))
        let ctx = try XCTUnwrap(CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: width * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ))
        // Render synthetic multi-band UI-like pattern (background + crisp bars)
        ctx.setFillColor(red: 0.12, green: 0.14, blue: 0.18, alpha: 1.0)
        ctx.fill(CGRect(x: 0, y: 0, width: width, height: height))
        for row in 0..<24 {
            let shade = CGFloat(row % 4) * 0.15 + 0.35
            ctx.setFillColor(red: shade, green: 0.6, blue: 0.9, alpha: 1.0)
            ctx.fill(CGRect(x: 32, y: row * 28 + 12, width: width - 64, height: 12))
        }
        let cgImage = try XCTUnwrap(ctx.makeImage())

        let encoded = try XCTUnwrap(CapturePipeline.encodeStillImage(cgImage))
        XCTAssertGreaterThan(encoded.data.count, 100)
        XCTAssertLessThan(encoded.data.count, 500 * 1024, "Expected compact lossless still frame <500KB, got \(encoded.data.count) bytes")
        if CapturePipeline.supportsWebPEncoding {
            XCTAssertEqual(encoded.format, 1)
            XCTAssertEqual(encoded.formatName, "WebP")
        } else {
            XCTAssertEqual(encoded.format, 2)
            XCTAssertEqual(encoded.formatName, "PNG")
            // Verify valid PNG magic header (89 50 4E 47)
            XCTAssertEqual(encoded.data[0], 0x89)
            XCTAssertEqual(encoded.data[1], 0x50)
            XCTAssertEqual(encoded.data[2], 0x4E)
            XCTAssertEqual(encoded.data[3], 0x47)
        }
    }

    func testWindowThumbnailsCodecRoundtrip() throws {
        let reqJSON = #"{"WindowThumbnailsRequest":{"max_width":360,"max_height":260}}"#
        let decoded = ProtocolCodec.decodeControl(Data(reqJSON.utf8))
        if case let .windowThumbnailsRequest(maxW, maxH) = decoded {
            XCTAssertEqual(maxW, 360)
            XCTAssertEqual(maxH, 260)
        } else {
            XCTFail("Expected .windowThumbnailsRequest, got \(String(describing: decoded))")
        }

        let thumbs = [
            VelaWindowThumbnail(windowId: 123, width: 360, height: 225, jpegBase64: "/9j/4AAQSkZJRg=="),
            VelaWindowThumbnail(windowId: 456, width: 240, height: 260, jpegBase64: "/9j/2wBDAA=="),
        ]
        let respData = try XCTUnwrap(ProtocolCodec.windowThumbnailsResponse(thumbs))
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: respData) as? [String: Any])
        let body = try XCTUnwrap(root["WindowThumbnailsResponse"] as? [String: Any])
        let list = try XCTUnwrap(body["thumbnails"] as? [[String: Any]])
        XCTAssertEqual(list.count, 2)
        XCTAssertEqual((list[0]["window_id"] as? NSNumber)?.uint32Value, 123)
        XCTAssertEqual((list[0]["width"] as? NSNumber)?.uint16Value, 360)
        XCTAssertEqual((list[0]["height"] as? NSNumber)?.uint16Value, 225)
        XCTAssertEqual(list[0]["jpeg_base64"] as? String, "/9j/4AAQSkZJRg==")
        XCTAssertEqual((list[1]["window_id"] as? NSNumber)?.uint32Value, 456)
    }

    func testVirtualDisplayManagerLogicalDimsPhoneFoldableTablet() {
        // Phone: 1260x2800 @2x -> 1400x630 logical (exact even logical points for 1:1 2800x1260 match)
        let phone = VirtualDisplayManager.computeLogicalDims(physWidth: 1260, physHeight: 2800, scale: 2)
        XCTAssertEqual(phone.long, 1400)
        XCTAssertEqual(phone.short, 630)
        XCTAssertEqual(phone.scale, 2)
        XCTAssertEqual(phone.long % 2, 0)
        XCTAssertEqual(phone.short % 2, 0)

        // Foldable inner display: 2208x2480 @2x -> 1240x1104 logical
        let foldable = VirtualDisplayManager.computeLogicalDims(physWidth: 2208, physHeight: 2480, scale: 2)
        XCTAssertEqual(foldable.long, 1240)
        XCTAssertEqual(foldable.short, 1104)
        XCTAssertEqual(foldable.scale, 2)

        // 11"-13" Tablet: 3840x2400 @2x -> 1920x1200 logical
        let tablet = VirtualDisplayManager.computeLogicalDims(physWidth: 3840, physHeight: 2400, scale: 2)
        XCTAssertEqual(tablet.long, 1920)
        XCTAssertEqual(tablet.short, 1200)
        XCTAssertEqual(tablet.scale, 2)

        // Ultra-high-res Tablet clamped cleanly to 1920x1200 @2x
        let oversized = VirtualDisplayManager.computeLogicalDims(physWidth: 4200, physHeight: 2900, scale: 2)
        XCTAssertEqual(oversized.long, 1920)
        XCTAssertEqual(oversized.short, 1200)
        XCTAssertEqual(oversized.scale, 2)

        // Small screen clamped to min 640x360
        let tiny = VirtualDisplayManager.computeLogicalDims(physWidth: 480, physHeight: 800, scale: 2)
        XCTAssertEqual(tiny.long, 640)
        XCTAssertEqual(tiny.short, 360)
        XCTAssertEqual(tiny.scale, 2)
    }

    func testAutoShowKeyboardPrecisionRejectsStaleFocusAndReadOnlyText() {
        let winBounds = CGRect(x: 100, y: 100, width: 500, height: 900)
        let inputBox = CGRect(x: 120, y: 920, width: 460, height: 60)

        // Read-only static text & opaque web areas must NOT trigger auto-IME unless AXEditable == true
        XCTAssertFalse(InputAndAXEngine.isEditableAXElement(role: "AXStaticText", isAXEditable: false, isSelectedTextSettable: true, hasInsertionLine: true))
        XCTAssertFalse(InputAndAXEngine.isEditableAXElement(role: "AXWebArea", isAXEditable: false, isSelectedTextSettable: true, hasInsertionLine: true))
        XCTAssertFalse(InputAndAXEngine.isEditableAXElement(role: "AXGroup", isAXEditable: false, isSelectedTextSettable: false, hasInsertionLine: false))
        XCTAssertTrue(InputAndAXEngine.isEditableAXElement(role: "AXTextField", isAXEditable: false, isSelectedTextSettable: false, hasInsertionLine: false))
        XCTAssertTrue(InputAndAXEngine.isEditableAXElement(role: "AXWebArea", isAXEditable: true, isSelectedTextSettable: false, hasInsertionLine: false))

        // Tapping chat messages at top of window while bottom input box still holds focus -> MUST be false!
        XCTAssertFalse(InputAndAXEngine.shouldAutoShowKeyboardForFocus(
            clickPoint: CGPoint(x: 300, y: 260),
            windowBounds: winBounds,
            hitBundleId: "com.tencent.xinWeChat",
            focusedPid: 42,
            hitPid: 42,
            focusedRect: inputBox,
            focusedIsEditable: true,
            directHitIsEditable: false
        ))

        // Tapping directly inside the bottom input box -> true!
        XCTAssertTrue(InputAndAXEngine.shouldAutoShowKeyboardForFocus(
            clickPoint: CGPoint(x: 300, y: 950),
            windowBounds: winBounds,
            hitBundleId: "com.tencent.xinWeChat",
            focusedPid: 42,
            hitPid: 42,
            focusedRect: inputBox,
            focusedIsEditable: true,
            directHitIsEditable: false
        ))

        // Direct AX hit-test on a newly clicked text field -> true!
        XCTAssertTrue(InputAndAXEngine.shouldAutoShowKeyboardForFocus(
            clickPoint: CGPoint(x: 300, y: 200),
            windowBounds: winBounds,
            hitBundleId: "io.github.surfire.lumen",
            focusedPid: 0,
            hitPid: 99,
            focusedRect: nil,
            focusedIsEditable: false,
            directHitIsEditable: true
        ))

        // Terminal titlebar tap -> false (dragging window); Terminal body tap -> true!
        XCTAssertFalse(InputAndAXEngine.shouldAutoShowKeyboardForFocus(
            clickPoint: CGPoint(x: 300, y: 115),
            windowBounds: winBounds,
            hitBundleId: "com.apple.Terminal",
            focusedPid: 77,
            hitPid: 77,
            focusedRect: nil,
            focusedIsEditable: false,
            directHitIsEditable: false
        ))
        XCTAssertTrue(InputAndAXEngine.shouldAutoShowKeyboardForFocus(
            clickPoint: CGPoint(x: 300, y: 300),
            windowBounds: winBounds,
            hitBundleId: "com.apple.Terminal",
            focusedPid: 77,
            hitPid: 77,
            focusedRect: nil,
            focusedIsEditable: false,
            directHitIsEditable: false
        ))
    }

    func testAutoShowKeyboardSessionManualAXAndAncestorGates() {
        let winBounds = CGRect(x: 0, y: 39, width: 1800, height: 1068)

        // 1. Electron/Chromium (Antigravity, VS Code, Codex) with DOM AX lazily off -> enable once.
        XCTAssertTrue(InputAndAXEngine.shouldEnableSessionManualAX(
            clickPoint: CGPoint(x: 900, y: 980),
            windowBounds: winBounds,
            focusedPid: 0,
            hitPid: 33780,
            focusedRole: "",
            focusedIsEditable: false,
            directHitRole: "AXScrollArea",
            directHitHasChildren: false,
            alreadyAttempted: false
        ))

        // 2. Already attempted for this PID -> MUST NOT re-trigger.
        XCTAssertFalse(InputAndAXEngine.shouldEnableSessionManualAX(
            clickPoint: CGPoint(x: 900, y: 980),
            windowBounds: winBounds,
            focusedPid: 0,
            hitPid: 33780,
            focusedRole: "",
            focusedIsEditable: false,
            directHitRole: "AXScrollArea",
            directHitHasChildren: false,
            alreadyAttempted: true
        ))

        // 3. Chromium browser where AXFocusedUIElement is opaque AXGroup wrapper and hit is empty AXScrollArea -> allow.
        XCTAssertTrue(InputAndAXEngine.shouldEnableSessionManualAX(
            clickPoint: CGPoint(x: 600, y: 400),
            windowBounds: winBounds,
            focusedPid: 52477,
            hitPid: 52477,
            focusedRole: "AXGroup",
            focusedIsEditable: false,
            directHitRole: "AXScrollArea",
            directHitHasChildren: false,
            alreadyAttempted: false
        ))

        // 4. Titlebar click inside opaque Electron app -> MUST reject.
        XCTAssertFalse(InputAndAXEngine.shouldEnableSessionManualAX(
            clickPoint: CGPoint(x: 900, y: 55),
            windowBounds: winBounds,
            focusedPid: 0,
            hitPid: 33780,
            focusedRole: "",
            focusedIsEditable: false,
            directHitRole: "AXScrollArea",
            directHitHasChildren: false,
            alreadyAttempted: false
        ))

        // 5. Accessible app stale-focus rejection -> MUST reject.
        XCTAssertFalse(InputAndAXEngine.shouldEnableSessionManualAX(
            clickPoint: CGPoint(x: 300, y: 260),
            windowBounds: winBounds,
            focusedPid: 42,
            hitPid: 42,
            focusedRole: "AXTextArea",
            focusedIsEditable: true,
            directHitRole: "AXScrollArea",
            directHitHasChildren: false,
            alreadyAttempted: false
        ))

        // 6. Accessible app tapping read-only AXStaticText -> MUST reject.
        XCTAssertFalse(InputAndAXEngine.shouldEnableSessionManualAX(
            clickPoint: CGPoint(x: 300, y: 400),
            windowBounds: winBounds,
            focusedPid: 0,
            hitPid: 88,
            focusedRole: "",
            focusedIsEditable: false,
            directHitRole: "AXStaticText",
            directHitHasChildren: false,
            alreadyAttempted: false
        ))

        // 7. Populated AXWebArea / AXScrollArea (live AX tree with children) -> MUST reject.
        XCTAssertFalse(InputAndAXEngine.shouldEnableSessionManualAX(
            clickPoint: CGPoint(x: 300, y: 400),
            windowBounds: winBounds,
            focusedPid: 0,
            hitPid: 88,
            focusedRole: "",
            focusedIsEditable: false,
            directHitRole: "AXWebArea",
            directHitHasChildren: true,
            alreadyAttempted: false
        ))

        // Ancestor editability guard: accept real input roles and editable groups, reject full-page containers & read-only controls.
        XCTAssertTrue(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXTextArea", isAXEditable: false))
        XCTAssertTrue(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXTextField", isAXEditable: false))
        XCTAssertTrue(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXGroup", isAXEditable: true))
        XCTAssertTrue(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXGroup", isAXEditable: false, isSelectedTextSettable: true))
        XCTAssertFalse(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXGroup", isAXEditable: false, isSelectedTextSettable: false))
        XCTAssertFalse(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXStaticText", isAXEditable: false, isSelectedTextSettable: true))
        XCTAssertFalse(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXButton", isAXEditable: true, isSelectedTextSettable: true))
        XCTAssertFalse(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXWebArea", isAXEditable: true))
        XCTAssertFalse(InputAndAXEngine.shouldAcceptEditableAncestor(role: "AXWindow", isAXEditable: true))

        // Electron contenteditable AXGroup with settable AXSelectedText (AXEditable missing) is editable;
        // read-only AXGroup with only AXInsertionPointLineNumber (observed live on Orca hops 1..5) is NOT.
        XCTAssertTrue(InputAndAXEngine.isEditableAXElement(role: "AXGroup", isAXEditable: false, isSelectedTextSettable: true, hasInsertionLine: false))
        XCTAssertFalse(InputAndAXEngine.isEditableAXElement(role: "AXGroup", isAXEditable: false, isSelectedTextSettable: false, hasInsertionLine: true))

        // App-scoped focused AX fallback activates when system-wide AX fails (0) or returns stale/other PID.
        XCTAssertTrue(InputAndAXEngine.shouldFallbackToAppFocusedAX(sysFocusedPid: 0, hitPid: 68020))
        XCTAssertTrue(InputAndAXEngine.shouldFallbackToAppFocusedAX(sysFocusedPid: 123, hitPid: 68020))
        XCTAssertFalse(InputAndAXEngine.shouldFallbackToAppFocusedAX(sysFocusedPid: 68020, hitPid: 68020))
        XCTAssertFalse(InputAndAXEngine.shouldFallbackToAppFocusedAX(sysFocusedPid: 0, hitPid: 0))

        // Bounded retry gate: retries laggy Electron focus & populating opaque trees, never concrete non-editable hits.
        XCTAssertTrue(InputAndAXEngine.shouldRetryEditableFocusProbe(
            focusedPid: 0, hitPid: 68020, focusedRole: "", focusedIsEditable: false,
            directHitRole: "AXScrollArea", directHitIsEditable: false, directHitHasChildren: false,
            attempt: 0, maxRetries: 1
        ))
        XCTAssertTrue(InputAndAXEngine.shouldRetryEditableFocusProbe(
            focusedPid: 68020, hitPid: 68020, focusedRole: "AXWebArea", focusedIsEditable: false,
            directHitRole: "AXGroup", directHitIsEditable: false, directHitHasChildren: false,
            attempt: 0, maxRetries: 1
        ))
        XCTAssertFalse(InputAndAXEngine.shouldRetryEditableFocusProbe(
            focusedPid: 0, hitPid: 68020, focusedRole: "", focusedIsEditable: false,
            directHitRole: "AXButton", directHitIsEditable: false, directHitHasChildren: false,
            attempt: 0, maxRetries: 1
        ))
        XCTAssertFalse(InputAndAXEngine.shouldRetryEditableFocusProbe(
            focusedPid: 0, hitPid: 68020, focusedRole: "", focusedIsEditable: false,
            directHitRole: "AXStaticText", directHitIsEditable: false, directHitHasChildren: false,
            attempt: 0, maxRetries: 1
        ))
        XCTAssertFalse(InputAndAXEngine.shouldRetryEditableFocusProbe(
            focusedPid: 68020, hitPid: 68020, focusedRole: "AXTextArea", focusedIsEditable: true,
            directHitRole: "", directHitIsEditable: false, directHitHasChildren: false,
            attempt: 0, maxRetries: 1
        ))
        XCTAssertFalse(InputAndAXEngine.shouldRetryEditableFocusProbe(
            focusedPid: 0, hitPid: 68020, focusedRole: "", focusedIsEditable: false,
            directHitRole: "AXScrollArea", directHitIsEditable: false, directHitHasChildren: false,
            attempt: 1, maxRetries: 1
        ))

        // Orca auto-keyboard focus detection stays decoupled from PR #46 AX text-insert exclusion.
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.stablyai.orca"))
        XCTAssertTrue(InputAndAXEngine.shouldAutoShowKeyboardForFocus(
            clickPoint: CGPoint(x: 3482, y: 2088),
            windowBounds: CGRect(x: 3008, y: 1692, width: 1120, height: 528),
            hitBundleId: "com.stablyai.orca",
            focusedPid: 68020,
            hitPid: 68020,
            focusedRect: CGRect(x: 3292, y: 2064, width: 380, height: 48),
            focusedIsEditable: true,
            directHitIsEditable: true
        ))
        XCTAssertFalse(InputAndAXEngine.shouldAutoShowKeyboardForFocus(
            clickPoint: CGPoint(x: 3482, y: 1800),
            windowBounds: CGRect(x: 3008, y: 1692, width: 1120, height: 528),
            hitBundleId: "com.stablyai.orca",
            focusedPid: 68020,
            hitPid: 68020,
            focusedRect: CGRect(x: 3292, y: 2064, width: 380, height: 48),
            focusedIsEditable: true,
            directHitIsEditable: false
        ))
        XCTAssertEqual(
            InputAndAXEngine.planTextInjection(
                text: "测试自动弹键盘",
                bundleId: "com.stablyai.orca",
                bracketedPasteIfMultiline: true,
                canUseAX: true
            ),
            .transientClipboardPaste(text: "测试自动弹键盘")
        )
    }

    func testCapturePipelineStaticKeyframeFallbackAndPixelBufferEncode() throws {
        // Pure gate checks
        XCTAssertTrue(CapturePipeline.shouldEmitStaticKeyframeFallback(
            forceNextKeyframe: true,
            isWarmPaused: false,
            hasActiveStream: true,
            hasCompressionSession: true,
            nowNs: 1_000_000_000,
            lastSyntheticKeyframeNs: 0
        ))
        XCTAssertFalse(CapturePipeline.shouldEmitStaticKeyframeFallback(
            forceNextKeyframe: false,
            isWarmPaused: false,
            hasActiveStream: true,
            hasCompressionSession: true,
            nowNs: 1_000_000_000,
            lastSyntheticKeyframeNs: 0
        ))
        XCTAssertFalse(CapturePipeline.shouldEmitStaticKeyframeFallback(
            forceNextKeyframe: true,
            isWarmPaused: true,
            hasActiveStream: true,
            hasCompressionSession: true,
            nowNs: 1_000_000_000,
            lastSyntheticKeyframeNs: 0
        ))
        // Throttled within 200ms
        XCTAssertFalse(CapturePipeline.shouldEmitStaticKeyframeFallback(
            forceNextKeyframe: true,
            isWarmPaused: false,
            hasActiveStream: true,
            hasCompressionSession: true,
            nowNs: 1_150_000_000,
            lastSyntheticKeyframeNs: 1_000_000_000
        ))
        XCTAssertTrue(CapturePipeline.shouldEmitStaticKeyframeFallback(
            forceNextKeyframe: true,
            isWarmPaused: false,
            hasActiveStream: true,
            hasCompressionSession: true,
            nowNs: 1_200_000_000,
            lastSyntheticKeyframeNs: 1_000_000_000
        ))

        // Real CGImage -> CVPixelBuffer -> VideoToolbox hardware encode smoke test
        let cs = CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: nil,
            width: 128,
            height: 128,
            bitsPerComponent: 8,
            bytesPerRow: 128 * 4,
            space: cs,
            bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
        ), let img = ctx.makeImage() else {
            XCTFail("Failed to build test CGImage")
            return
        }
        guard let pb = CapturePipeline.makePixelBuffer(from: img, width: 128, height: 128) else {
            XCTFail("makePixelBuffer returned nil")
            return
        }
        XCTAssertEqual(CVPixelBufferGetWidth(pb), 128)
        XCTAssertEqual(CVPixelBufferGetHeight(pb), 128)

        final class FlagBox: @unchecked Sendable {
            private let lock = NSLock()
            private var value = false
            func setTrue() { lock.lock(); value = true; lock.unlock() }
            func get() -> Bool { lock.lock(); defer { lock.unlock() }; return value }
        }
        let gotEncoded = FlagBox()
        let encodeSem = DispatchSemaphore(value: 0)
        var sessionOut: VTCompressionSession?
        let createStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: 128,
            height: 128,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: [kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true] as CFDictionary,
            imageBufferAttributes: [kCVPixelBufferPixelFormatTypeKey: CapturePipeline.pixelFormat(for: .sdr8Bit420, codec: .hevc)] as CFDictionary,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &sessionOut
        )
        XCTAssertEqual(createStatus, noErr)
        guard let session = sessionOut else { return }
        defer { VTCompressionSessionInvalidate(session) }
        let frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
        let encodeStatus = VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pb,
            presentationTimeStamp: CMTime(value: 0, timescale: 60),
            duration: CMTime(value: 1, timescale: 60),
            frameProperties: frameProps,
            infoFlagsOut: nil
        ) { status, _, sampleBuffer in
            if status == noErr, sampleBuffer != nil {
                gotEncoded.setTrue()
            }
            encodeSem.signal()
        }
        XCTAssertEqual(encodeStatus, noErr, "VTCompressionSessionEncodeFrame must accept 32BGRA fallback pixel buffer")
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
        _ = encodeSem.wait(timeout: .now() + 2.0)
        XCTAssertTrue(gotEncoded.get(), "VideoToolbox must emit a real encoded frame from the fallback pixel buffer")
    }

    func testFindWindowOwnerPidSkipsEmptyDesktopAndSystemChrome() {
        let windows: [[String: Any]] = [
            [
                kCGWindowLayer as String: 0,
                kCGWindowOwnerPID as String: pid_t(10),
                kCGWindowBounds as String: ["X": CGFloat(0), "Y": CGFloat(0), "Width": CGFloat(1400), "Height": CGFloat(900)],
            ],
            [
                kCGWindowLayer as String: 20,
                kCGWindowOwnerPID as String: pid_t(42),
                kCGWindowBounds as String: ["X": CGFloat(200), "Y": CGFloat(200), "Width": CGFloat(500), "Height": CGFloat(300)],
            ],
            [
                kCGWindowLayer as String: 0,
                kCGWindowOwnerPID as String: pid_t(99),
                kCGWindowBounds as String: ["X": CGFloat(100), "Y": CGFloat(100), "Width": CGFloat(600), "Height": CGFloat(400)],
            ],
        ]
        let bundleLookup: (pid_t) -> String = { pid in
            switch pid {
            case 10: return "com.apple.Wallpaper"
            case 42: return "io.github.surfire.lumen"
            case 99: return "com.apple.Notes"
            default: return ""
            }
        }

        // Empty virtual desktop area (only Wallpaper covers it) -> nil (never pop IME)
        XCTAssertNil(InputAndAXEngine.findWindowOwnerPid(at: CGPoint(x: 50, y: 50), in: windows, bundleIdForPid: bundleLookup))
        // Floating LSUIElement panel (layer 20) hit -> returns panel PID 42
        XCTAssertEqual(InputAndAXEngine.findWindowOwnerPid(at: CGPoint(x: 300, y: 300), in: windows, bundleIdForPid: bundleLookup), 42)
        // Normal layer-0 window hit outside floating panel -> returns app PID 99
        XCTAssertEqual(InputAndAXEngine.findWindowOwnerPid(at: CGPoint(x: 150, y: 150), in: windows, bundleIdForPid: bundleLookup), 99)
    }

    func testDecodeDisconnectAndEncodeTextInputFocus() throws {
        let disc = ProtocolCodec.decodeControl(Data("\"Disconnect\"".utf8))
        if case .disconnect = disc {
            // ok
        } else {
            XCTFail("Expected .disconnect, got \(String(describing: disc))")
        }

        let focusData = try XCTUnwrap(ProtocolCodec.textInputFocus(active: true, yNorm: 0.88))
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: focusData) as? [String: Any])
        let obj = try XCTUnwrap(root["TextInputFocus"] as? [String: Any])
        XCTAssertEqual(obj["active"] as? Bool, true)
        XCTAssertEqual((obj["y_norm"] as? NSNumber)?.doubleValue ?? -1, 0.88, accuracy: 1e-4)
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.google.antigravity"))
    }

    func testMotionEventSpecAndWindowDisplayCheck() {
        XCTAssertEqual(InputAndAXEngine.motionEventSpec(for: nil).0, .mouseMoved)
        XCTAssertEqual(InputAndAXEngine.motionEventSpec(for: .left).0, .leftMouseDragged)
        XCTAssertEqual(InputAndAXEngine.motionEventSpec(for: .right).0, .rightMouseDragged)
        XCTAssertEqual(InputAndAXEngine.motionEventSpec(for: .middle).0, .otherMouseDragged)

        let portraitVirtual = CGRect(x: 1800, y: 1169, width: 528, height: 1120)
        // Wide min-width window (e.g. WeChat 740pt) anchored on narrow portrait virtual display
        let widePulled = CGRect(x: 1800, y: 1195, width: 740, height: 1094)
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(widePulled, displayBounds: portraitVirtual))
        // Tiled window snapped back on physical vertical display
        let snappedBack = CGRect(x: -1080, y: -960, width: 1080, height: 960)
        XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(snappedBack, displayBounds: portraitVirtual))
    }

    func testEncodeScreenLockState() throws {
        let data = try XCTUnwrap(ProtocolCodec.screenLockState(
            locked: true,
            screenSharingAvailable: true,
            suggestedUsername: "alice"
        ))
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let obj = try XCTUnwrap(root["ScreenLockState"] as? [String: Any])
        XCTAssertEqual(obj["locked"] as? Bool, true)
        XCTAssertEqual(obj["screen_sharing_available"] as? Bool, true)
        XCTAssertEqual(obj["suggested_username"] as? String, "alice")
    }

    // MARK: - R1.2 Bonjour TXT & Pairing / Network Summary

    func testBonjourTXTRecordRoundtrip() {
        let fullFp = "A1B2C3D4E5F60718293A4B5C6D7E8F90A1B2C3D4E5F60718293A4B5C6D7E8F90"
        let data = VelaBonjourAdvertiser.makeTXTRecordData(
            fingerprint: fullFp,
            lanIp: "192.168.1.42",
            tailscaleIp: "100.64.0.12"
        )
        XCTAssertFalse(data.isEmpty)

        let decoded = VelaBonjourAdvertiser.parseTXTRecordData(data)
        XCTAssertEqual(decoded["v"], "1")
        XCTAssertEqual(decoded["fp"], "a1b2c3d4e5f60718")
        XCTAssertEqual(decoded["fullfp"], fullFp.lowercased())
        XCTAssertEqual(decoded["lan"], "192.168.1.42")
        XCTAssertEqual(decoded["ts"], "100.64.0.12")
        XCTAssertEqual(decoded["os"], "macos")
    }

    func testBonjourTXTRecordEmptyTailscale() {
        let fullFp = String(repeating: "f", count: 64)
        let data = VelaBonjourAdvertiser.makeTXTRecordData(
            fingerprint: fullFp,
            lanIp: "10.0.0.15",
            tailscaleIp: ""
        )
        let decoded = VelaBonjourAdvertiser.parseTXTRecordData(data)
        XCTAssertEqual(decoded["v"], "1")
        XCTAssertEqual(decoded["fp"]?.count, 16)
        XCTAssertEqual(decoded["fullfp"], fullFp)
        XCTAssertEqual(decoded["lan"], "10.0.0.15")
        XCTAssertNil(decoded["ts"])
        XCTAssertEqual(decoded["os"], "macos")
    }

    func testPairingInfoContractAndIPv4Classification() throws {
        let fp = String(repeating: "a", count: 64)
        let info = VelaPairingInfo(
            hostName: "MacBook-Pro",
            lanIp: "192.168.1.42",
            tailscaleIp: "100.64.0.12",
            port: 47890,
            fingerprint: fp
        )
        let jsonString = info.toQRJSONString()
        let obj = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(jsonString.utf8)) as? [String: Any])
        XCTAssertEqual((obj["v"] as? NSNumber)?.intValue, 1)
        XCTAssertEqual(obj["name"] as? String, "MacBook-Pro")
        XCTAssertEqual(obj["lan"] as? String, "192.168.1.42")
        XCTAssertEqual(obj["ts"] as? String, "100.64.0.12")
        XCTAssertEqual((obj["port"] as? NSNumber)?.intValue, 47890)
        XCTAssertEqual(obj["fp"] as? String, fp)

        XCTAssertEqual(VelaPairingInfo.classifyIPv4("192.168.1.42", ifaceName: "en0"), .lan)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("10.0.0.5", ifaceName: "en1"), .lan)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("172.16.4.9", ifaceName: "en0"), .lan)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("100.64.0.12", ifaceName: "utun4"), .tailscale)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("100.127.255.1", ifaceName: "utun3"), .tailscale)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("127.0.0.1", ifaceName: "lo0"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("169.254.10.1", ifaceName: "en0"), .other)
        XCTAssertEqual(VelaPairingInfo.classifyIPv4("192.168.64.1", ifaceName: "bridge100"), .other)

        let qrImage = VelaPairingInfo.makeQRImage(from: jsonString, scale: 4)
        XCTAssertNotNil(qrImage)
        XCTAssertGreaterThan(qrImage?.size.width ?? 0, 0)
    }

    func testSelectPreferredLanIPv4HonorsPrimaryInterfaceOnDualHomedMac() {
        let candidates = [
            (iface: "en0", ip: "192.168.10.86"),
            (iface: "en12", ip: "192.168.10.200")
        ]
        // Primary Ethernet interface (en12) must win over secondary Wi-Fi (en0)
        XCTAssertEqual(
            VelaPairingInfo.selectPreferredLanIPv4(candidates: candidates, primaryInterface: "en12"),
            "192.168.10.200"
        )
        // When primaryInterface is nil or an unrelated VPN utun, fall back to lowest en* index (en0)
        XCTAssertEqual(
            VelaPairingInfo.selectPreferredLanIPv4(candidates: candidates, primaryInterface: nil),
            "192.168.10.86"
        )
        XCTAssertEqual(
            VelaPairingInfo.selectPreferredLanIPv4(candidates: candidates, primaryInterface: "utun6"),
            "192.168.10.86"
        )
    }

    func testMagicDNSSuffixParsing() {
        let resolv = """
        # Generated by Tailscale
        search tailnet-example.ts.net. local
        nameserver 100.100.100.100
        """
        XCTAssertEqual(VelaNetworkSummary.parseMagicDNSSuffix(fromResolvConf: resolv), "tailnet-example.ts.net")

        let plainResolv = """
        search home.arpa
        nameserver 192.168.1.1
        """
        XCTAssertNil(VelaNetworkSummary.parseMagicDNSSuffix(fromResolvConf: plainResolv))
    }

    // MARK: - R1.4 SemVer & Release Manifest Updater

    func testVelaSemVerOrderingAndParsing() throws {
        let rc1 = try XCTUnwrap(VelaSemVer.parse("0.1.0-rc.1"))
        let rc2 = try XCTUnwrap(VelaSemVer.parse("0.1.0-rc.2"))
        let rc10 = try XCTUnwrap(VelaSemVer.parse("0.1.0-rc.10"))
        let stable = try XCTUnwrap(VelaSemVer.parse("0.1.0"))
        let patch = try XCTUnwrap(VelaSemVer.parse("0.1.1"))
        let minor = try XCTUnwrap(VelaSemVer.parse("0.2.0"))
        let major = try XCTUnwrap(VelaSemVer.parse("1.0.0"))

        XCTAssertTrue(rc1.isPrerelease)
        XCTAssertFalse(stable.isPrerelease)
        XCTAssertLessThan(rc1, rc2)
        XCTAssertLessThan(rc2, rc10)
        XCTAssertLessThan(rc10, stable)
        XCTAssertLessThan(stable, patch)
        XCTAssertLessThan(patch, minor)
        XCTAssertLessThan(minor, major)

        // Build metadata does not alter SemVer precedence
        let withBuild = try XCTUnwrap(VelaSemVer.parse("0.1.0-rc.1+20261207"))
        XCTAssertEqual(rc1, withBuild)

        // Numeric prerelease identifiers sort before alphanumeric
        let numPre = try XCTUnwrap(VelaSemVer.parse("1.0.0-1"))
        let alphaPre = try XCTUnwrap(VelaSemVer.parse("1.0.0-alpha"))
        XCTAssertLessThan(numPre, alphaPre)

        // Reject invalid SemVer strings
        XCTAssertNil(VelaSemVer.parse(""))
        XCTAssertNil(VelaSemVer.parse("0.1"))
        XCTAssertNil(VelaSemVer.parse("01.0.0"))
        XCTAssertNil(VelaSemVer.parse("1.0.0-"))
        XCTAssertNil(VelaSemVer.parse("1.0.0+"))
    }

    func testVelaReleaseManifestParsingAndChannelFiltering() throws {
        let validSha = String(repeating: "a1", count: 32)
        let rcJSON = """
        {
          "version": "0.1.0-rc.2",
          "build": "2",
          "url": "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.2/Vela-0.1.0-rc.2.zip",
          "sha256": "\(validSha)",
          "notes": "RC2 polish",
          "min_macos": "15.0"
        }
        """

        // Prerelease channel offers rc.2 over rc.1
        let rcCandidate = try VelaUpdater.parseAndCompareManifest(
            Data(rcJSON.utf8),
            channel: .prerelease,
            currentVersion: "0.1.0-rc.1",
            currentBuild: "1"
        )
        XCTAssertEqual(rcCandidate?.version, "0.1.0-rc.2")
        XCTAssertEqual(rcCandidate?.minMacos, "15.0")

        // Stable channel suppresses prerelease builds
        let suppressedOnStable = try VelaUpdater.parseAndCompareManifest(
            Data(rcJSON.utf8),
            channel: .stable,
            currentVersion: "0.1.0-rc.1",
            currentBuild: "1"
        )
        XCTAssertNil(suppressedOnStable)

        // Stable release beats RC1 on both channels
        let stableJSON = """
        {
          "version": "0.1.0",
          "build": "3",
          "url": "https://github.com/Surfire/Vela/releases/download/v0.1.0/Vela-0.1.0.zip",
          "sha256": "\(validSha)",
          "notes": "First stable release",
          "minMacos": "15.0"
        }
        """
        let stableCandidate = try VelaUpdater.parseAndCompareManifest(
            Data(stableJSON.utf8),
            channel: .stable,
            currentVersion: "0.1.0-rc.1",
            currentBuild: "1"
        )
        XCTAssertEqual(stableCandidate?.version, "0.1.0")
        XCTAssertEqual(stableCandidate?.minMacos, "15.0")

        // Already up-to-date returns nil
        let sameVersion = try VelaUpdater.parseAndCompareManifest(
            Data(stableJSON.utf8),
            channel: .stable,
            currentVersion: "0.1.0",
            currentBuild: "3"
        )
        XCTAssertNil(sameVersion)

        // Reject invalid SHA-256 or insecure HTTP URL
        let badShaJSON = """
        {
          "version": "0.2.0",
          "build": "4",
          "url": "https://github.com/Surfire/Vela/releases/download/v0.2.0/Vela.zip",
          "sha256": "not-a-sha",
          "notes": ""
        }
        """
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(Data(badShaJSON.utf8), channel: .stable, currentVersion: "0.1.0", currentBuild: "1")
        )
    }

    func testSelectManifestAssetURLFromGitHubReleasesAPI() {
        let releasesJSON = """
        [
          {
            "draft": true,
            "prerelease": true,
            "tag_name": "v9.9.9-rc.1",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v9.9.9-rc.1/vela-update-macos.json"}
            ]
          },
          {
            "draft": false,
            "prerelease": true,
            "tag_name": "v0.1.0-rc.2",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.2/vela-update-macos.json"}
            ]
          },
          {
            "draft": false,
            "prerelease": false,
            "tag_name": "v0.1.0",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.1.0/vela-update-macos.json"}
            ]
          }
        ]
        """
        let prereleaseURL = VelaUpdater.selectManifestAssetURL(
            fromReleasesJSON: Data(releasesJSON.utf8),
            channel: .prerelease
        )
        XCTAssertEqual(
            prereleaseURL?.absoluteString,
            "https://github.com/Surfire/Vela/releases/download/v0.1.0/vela-update-macos.json"
        )

        let rcOnlyJSON = """
        [
          {
            "draft": false,
            "prerelease": true,
            "tag_name": "v0.1.0-rc.1",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.1/vela-update-macos.json"}
            ]
          },
          {
            "draft": false,
            "prerelease": true,
            "tag_name": "v0.1.0-rc.3",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.3/vela-update-macos.json"}
            ]
          }
        ]
        """
        let newestRC = VelaUpdater.selectManifestAssetURL(
            fromReleasesJSON: Data(rcOnlyJSON.utf8),
            channel: .prerelease
        )
        XCTAssertEqual(
            newestRC?.absoluteString,
            "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.3/vela-update-macos.json"
        )
        XCTAssertNil(
            VelaUpdater.selectManifestAssetURL(fromReleasesJSON: Data(rcOnlyJSON.utf8), channel: .stable)
        )
    }

    func testSHA256DigestOnDataAndFile() throws {
        // Known SHA-256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
        let payload = Data("abc".utf8)
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        XCTAssertEqual(VelaUpdater.sha256Hex(of: payload), expected)

        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("vela-sha-\(UUID().uuidString).bin")
        try payload.write(to: tmp)
        defer { try? FileManager.default.removeItem(at: tmp) }
        XCTAssertEqual(try VelaUpdater.sha256Hex(of: tmp), expected)
    }

    // MARK: - Wave 1: Color Space Unification, Zero Still Flash, 20-25 Mbps LAN & v0.2 Protocol

    func testCapturePipelineColorSpaceBitrateAndStillOverlayInvariants() throws {
        XCTAssertEqual(CapturePipeline.preferredColorSpaceName as String, CGColorSpace.sRGB as String)
        XCTAssertEqual(CapturePipeline.wideGamutColorSpaceName as String, CGColorSpace.displayP3 as String)
        XCTAssertEqual(CapturePipeline.colorSpaceName(for: .sdr8Bit420, codec: .hevc) as String, CGColorSpace.sRGB as String)
        XCTAssertEqual(CapturePipeline.colorSpaceName(for: .hdr10Bit420, codec: .hevc) as String, CGColorSpace.displayP3 as String)
        XCTAssertEqual(CapturePipeline.colorSpaceName(for: .chroma444, codec: .hevc) as String, CGColorSpace.displayP3 as String)
        XCTAssertEqual(CapturePipeline.colorSpaceName(for: .hdr10Bit420, codec: .h264) as String, CGColorSpace.sRGB as String)
        XCTAssertEqual(CapturePipeline.initialBitrateKbps, 20_000)
        XCTAssertEqual(CapturePipeline.minBitrateKbps, 800)
        XCTAssertEqual(CapturePipeline.maxBitrateKbps, 25_000)
        XCTAssertEqual(CapturePipeline.maxFrameDelayCount, 0)
        XCTAssertEqual(CapturePipeline.maxKeyFrameIntervalFrames, 3600)
        XCTAssertEqual(CapturePipeline.maxKeyFrameIntervalSeconds, 60.0)
        // Legacy SCScreenshotManager unlocked auto-still PNG path is removed in favor of
        // single-stream progressive refinement P-frames (+120ms Pass 1, +320ms Pass 2).
        XCTAssertEqual(VelaVisionEngine.refinePass1DelayMs, 120)
        XCTAssertEqual(VelaVisionEngine.refinePass2DelayMs, 320)
        XCTAssertEqual(VelaVisionEngine.lumaGridDim, 16)
        XCTAssertEqual(VelaVisionEngine.lumaGridLen, 256)
        XCTAssertEqual(VelaVisionEngine.lumaSampleMinIntervalNs, 66_000_000)

        // Verify VBV DataRateLimits (1.35x / 0.5s >= 6 Mbps; tightened 1.15x / 0.20s < 6 Mbps)
        XCTAssertEqual(CapturePipeline.dataRateLimitBurstMultiplier, 1.35, accuracy: 0.001)
        XCTAssertEqual(CapturePipeline.dataRateLimitWindowSeconds, 0.5, accuracy: 0.001)
        let limits = CapturePipeline.dataRateLimits(forBitrateKbps: 20_000)
        XCTAssertEqual(limits.count, 2)
        XCTAssertEqual(limits[0].intValue, 1_687_500)
        XCTAssertEqual(limits[1].doubleValue, 0.5, accuracy: 0.001)
        let lowRateLimits = CapturePipeline.dataRateLimits(forBitrateKbps: 4_000)
        XCTAssertEqual(lowRateLimits.count, 2)
        XCTAssertEqual(lowRateLimits[0].intValue, 115_000)
        XCTAssertEqual(lowRateLimits[1].doubleValue, 0.20, accuracy: 0.001)

        // Verify WAN encoder 1.00x passthrough (no redundant 0.85x haircut) & <=120ms post-scroll settle cap
        let lanProfile = CapturePipeline.encoderBitrateProfile(forEffectiveBitrateKbps: 20_000, isPostScrollSettle: false)
        XCTAssertEqual(lanProfile.averageBitrateKbps, 20_000)
        XCTAssertEqual(lanProfile.dataRateLimits[0].intValue, 1_687_500)

        let wanMotion = CapturePipeline.encoderBitrateProfile(forEffectiveBitrateKbps: 10_000, isPostScrollSettle: false)
        XCTAssertEqual(wanMotion.averageBitrateKbps, 10_000)
        XCTAssertEqual(wanMotion.dataRateLimits[0].intValue, 843_750)
        XCTAssertEqual(wanMotion.dataRateLimits[1].doubleValue, 0.5, accuracy: 0.001)

        // At 60fps & 10 Mbps: 2.0 * frame_budget = 2 * (1_250_000 / 60) = 41_667 B (33.3ms wire drain <= 120ms)
        let wanSettle60 = CapturePipeline.encoderBitrateProfile(
            forEffectiveBitrateKbps: 10_000,
            isPostScrollSettle: true,
            targetFps: 60
        )
        XCTAssertEqual(wanSettle60.averageBitrateKbps, 10_000)
        XCTAssertEqual(wanSettle60.dataRateLimits[0].intValue, 41_667)
        XCTAssertLessThanOrEqual(wanSettle60.dataRateLimits[1].doubleValue, 0.12)
        let drainSec60 = Double(wanSettle60.dataRateLimits[0].intValue) / (10_000.0 * 1000.0 / 8.0)
        XCTAssertLessThanOrEqual(drainSec60, 0.12 + 0.0001)

        // At 15fps & 10 Mbps: 2.0 * frame_budget (133ms) is capped to 0.12s * bitrate = 150_000 B (120ms exact)
        let wanSettle15 = CapturePipeline.encoderBitrateProfile(
            forEffectiveBitrateKbps: 10_000,
            isPostScrollSettle: true,
            targetFps: 15
        )
        XCTAssertEqual(wanSettle15.averageBitrateKbps, 10_000)
        XCTAssertEqual(wanSettle15.dataRateLimits[0].intValue, 150_000)
        XCTAssertLessThanOrEqual(wanSettle15.dataRateLimits[1].doubleValue, 0.12)

        // Verify bitrate clamping floor (800) and ceiling (25_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(500), 800)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(800), 800)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(1_200), 1_200)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(2_000), 2_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(20_000), 20_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(24_000), 24_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(25_000), 25_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(40_000), 25_000)

        let pipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, _, _ in },
            onStill: { _, _, _, _, _, _ in }
        ))
        XCTAssertEqual(pipeline.currentBitrateKbps, 20_000)
        XCTAssertFalse(pipeline.updateBitrate(kbps: 20_000, fps: 60), "Unchanged bitrate/fps must be a no-op to avoid VideoToolbox QP pumping")
        XCTAssertTrue(pipeline.updateBitrate(kbps: 24_000, fps: 60))
        XCTAssertEqual(pipeline.currentBitrateKbps, 24_000)
        XCTAssertFalse(pipeline.updateBitrate(kbps: 24_000, fps: 60))
        // Round 2 USB ABR handoff: allow ABR-provided kbps up to maxHighRefreshBitrateKbps (50_000) even at 60fps
        XCTAssertTrue(pipeline.updateBitrate(kbps: 45_000, fps: 60))
        XCTAssertEqual(pipeline.currentBitrateKbps, 45_000)
        XCTAssertTrue(pipeline.updateBitrate(kbps: 90_000, fps: 60))
        XCTAssertEqual(pipeline.currentBitrateKbps, 50_000)
        XCTAssertTrue(pipeline.updateBitrate(kbps: 100, fps: 30))
        XCTAssertEqual(pipeline.currentBitrateKbps, 800)

        // Verify VTCompressionSession accepts unified ITU-R BT.709 VUI color properties with noErr
        var sessionOut: VTCompressionSession?
        let createStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: 640,
            height: 360,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &sessionOut
        )
        XCTAssertEqual(createStatus, noErr)
        let session = try XCTUnwrap(sessionOut)
        defer { VTCompressionSessionInvalidate(session) }

        let statuses = CapturePipeline.applyUnifiedColorProperties(to: session)
        XCTAssertEqual(statuses.count, 3)
        for status in statuses {
            XCTAssertEqual(status, noErr, "Expected VTCompressionSession VUI property to succeed with noErr, got \(status)")
        }

        // Also verify hardware HEVC + LowLatencyRateControl session accepts all 3 VUI keys and VBV DataRateLimits
        var hevcSessionOut: VTCompressionSession?
        let hevcSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true,
            kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true,
        ]
        let hevcStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: 640,
            height: 360,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: hevcSpec as CFDictionary,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &hevcSessionOut
        )
        if hevcStatus == noErr, let hevcSession = hevcSessionOut {
            defer { VTCompressionSessionInvalidate(hevcSession) }
            XCTAssertEqual(VTSessionSetProperty(hevcSession, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue), noErr)
            XCTAssertEqual(VTSessionSetProperty(hevcSession, key: kVTCompressionPropertyKey_AverageBitRate, value: 4_000_000 as CFNumber), noErr)
            XCTAssertEqual(VTSessionSetProperty(hevcSession, key: kVTCompressionPropertyKey_DataRateLimits, value: lowRateLimits as CFArray), noErr)
            let hevcVuiStatuses = CapturePipeline.applyUnifiedColorProperties(to: hevcSession)
            XCTAssertEqual(hevcVuiStatuses, [noErr, noErr, noErr])
            let p3VuiStatuses = CapturePipeline.applyColorProperties(to: hevcSession, colorMode: .hdr10Bit420, codec: .hevc)
            XCTAssertEqual(p3VuiStatuses, [noErr, noErr, noErr])
        }
    }

    func testProtocolCodecV02Roundtrips() throws {
        // HostCapabilities (default macOS values)
        let defaultCapsData = try XCTUnwrap(ProtocolCodec.hostCapabilities())
        let defaultRoot = try XCTUnwrap(JSONSerialization.jsonObject(with: defaultCapsData) as? [String: Any])
        let defaultCaps = try XCTUnwrap(defaultRoot["HostCapabilities"] as? [String: Any])
        XCTAssertEqual(defaultCaps["host_os"] as? String, "macos")
        XCTAssertEqual(defaultCaps["audio_supported"] as? Bool, false)
        XCTAssertEqual(defaultCaps["p2p_endpoint_id"] as? String, "")
        XCTAssertEqual(defaultCaps["file_transfer_supported"] as? Bool, false)

        // HostCapabilities (custom values)
        let customCapsData = try XCTUnwrap(ProtocolCodec.hostCapabilities(
            hostOs: "macos",
            audioSupported: true,
            p2pEndpointId: "ep-1234",
            fileTransferSupported: true
        ))
        let customRoot = try XCTUnwrap(JSONSerialization.jsonObject(with: customCapsData) as? [String: Any])
        let customCaps = try XCTUnwrap(customRoot["HostCapabilities"] as? [String: Any])
        XCTAssertEqual(customCaps["host_os"] as? String, "macos")
        XCTAssertEqual(customCaps["audio_supported"] as? Bool, true)
        XCTAssertEqual(customCaps["p2p_endpoint_id"] as? String, "ep-1234")
        XCTAssertEqual(customCaps["file_transfer_supported"] as? Bool, true)

        // SwitchSpace (-1 and +1)
        let leftSpace = ProtocolCodec.decodeControl(Data(#"{"SwitchSpace":{"direction":-1}}"#.utf8))
        guard case let .switchSpace(leftDir) = leftSpace else {
            return XCTFail("Expected .switchSpace(-1), got \(String(describing: leftSpace))")
        }
        XCTAssertEqual(leftDir, -1)

        let rightSpace = ProtocolCodec.decodeControl(Data(#"{"SwitchSpace":{"direction":1}}"#.utf8))
        guard case let .switchSpace(rightDir) = rightSpace else {
            return XCTFail("Expected .switchSpace(1), got \(String(describing: rightSpace))")
        }
        XCTAssertEqual(rightDir, 1)

        // PinchZoom
        let pinchJson = #"{"PinchZoom":{"scale_delta":0.15,"x_norm":0.42,"y_norm":0.68}}"#
        let pinch = ProtocolCodec.decodeControl(Data(pinchJson.utf8))
        guard case let .pinchZoom(scaleDelta, xNorm, yNorm) = pinch else {
            return XCTFail("Expected .pinchZoom, got \(String(describing: pinch))")
        }
        XCTAssertEqual(scaleDelta, 0.15, accuracy: 1e-6)
        XCTAssertEqual(xNorm, 0.42, accuracy: 1e-6)
        XCTAssertEqual(yNorm, 0.68, accuracy: 1e-6)

        // AudioControl
        let audioOn = ProtocolCodec.decodeControl(Data(#"{"AudioControl":{"enabled":true}}"#.utf8))
        guard case let .audioControl(enabled) = audioOn else {
            return XCTFail("Expected .audioControl(true), got \(String(describing: audioOn))")
        }
        XCTAssertTrue(enabled)

        let audioOff = ProtocolCodec.decodeControl(Data(#"{"AudioControl":{"enabled":false}}"#.utf8))
        guard case let .audioControl(disabled) = audioOff else {
            return XCTFail("Expected .audioControl(false), got \(String(describing: audioOff))")
        }
        XCTAssertFalse(disabled)

        // ClipboardImage
        let clipJson = #"{"ClipboardImage":{"mime":"image/png","data_base64":"iVBORw0KGgo=","content_hash":"deadbeef0123"}}"#
        let clip = ProtocolCodec.decodeControl(Data(clipJson.utf8))
        guard case let .clipboardImage(mime, dataBase64, contentHash) = clip else {
            return XCTFail("Expected .clipboardImage, got \(String(describing: clip))")
        }
        XCTAssertEqual(mime, "image/png")
        XCTAssertEqual(dataBase64, "iVBORw0KGgo=")
        XCTAssertEqual(contentHash, "deadbeef0123")
    }

    func testSpaceSwitchAndPinchZoomKeycodeMappingAndDebounce() {
        // Space switching keycodes: -1 -> 123 (Left Arrow), +1 -> 124 (Right Arrow), 0 -> nil
        XCTAssertEqual(InputAndAXEngine.spaceSwitchKeycode(for: -1), 123)
        XCTAssertEqual(InputAndAXEngine.spaceSwitchKeycode(for: 1), 124)
        XCTAssertNil(InputAndAXEngine.spaceSwitchKeycode(for: 0))

        // Pinch zoom keycodes: >0 -> 24 ('='), <0 -> 27 ('-'), 0/non-finite -> nil
        XCTAssertEqual(InputAndAXEngine.pinchZoomKeycode(for: 0.15), 24)
        XCTAssertEqual(InputAndAXEngine.pinchZoomKeycode(for: -0.20), 27)
        XCTAssertNil(InputAndAXEngine.pinchZoomKeycode(for: 0.0))
        XCTAssertNil(InputAndAXEngine.pinchZoomKeycode(for: .nan))
        XCTAssertNil(InputAndAXEngine.pinchZoomKeycode(for: .infinity))

        // Pinch zoom debounce (>= 120ms)
        XCTAssertEqual(InputAndAXEngine.pinchZoomDebounceIntervalSec, 0.12, accuracy: 1e-9)
        XCTAssertFalse(InputAndAXEngine.shouldThrottlePinchZoom(lastUptime: 0, nowUptime: 10.0))
        XCTAssertTrue(InputAndAXEngine.shouldThrottlePinchZoom(lastUptime: 10.0, nowUptime: 10.05))
        XCTAssertTrue(InputAndAXEngine.shouldThrottlePinchZoom(lastUptime: 10.0, nowUptime: 10.119))
        XCTAssertFalse(InputAndAXEngine.shouldThrottlePinchZoom(lastUptime: 10.0, nowUptime: 10.121))
        XCTAssertFalse(InputAndAXEngine.shouldThrottlePinchZoom(lastUptime: 10.0, nowUptime: 10.50))
    }

    // MARK: - Wave 2: AudioToolbox Opus/PCM16, Bi-Directional Clipboard, File Transfer & P2P Pairing

    func testAudioCaptureEncoderDirectPcmFloat32SubmissionAndSampleBufferNormalization() throws {
        struct CapturedPcmChunk: Sendable {
            let ptsUs: UInt64
            let sampleRate: UInt32
            let channels: UInt8
            let samples: [Float]
            let numFrames: Int
        }

        final class PcmSink: @unchecked Sendable {
            private let lock = NSLock()
            private var storage: [CapturedPcmChunk] = []
            func append(_ chunk: CapturedPcmChunk) {
                lock.withLock { storage.append(chunk) }
            }
            var chunks: [CapturedPcmChunk] {
                lock.withLock { storage }
            }
        }

        // 1. Direct interleaved 48kHz stereo Float32 submission emits immediately (zero 20ms priming swallow)
        let sink = PcmSink()
        let encoder = AudioCaptureEncoder { ptsUs, sampleRate, channels, pcmBuf, numFrames in
            sink.append(CapturedPcmChunk(
                ptsUs: ptsUs,
                sampleRate: sampleRate,
                channels: channels,
                samples: Array(pcmBuf),
                numFrames: numFrames
            ))
        }
        XCTAssertEqual(encoder.codec, .opus)

        // Generate 5 x 20ms (4800 stereo frames = 9600 floats) of 440Hz / 880Hz stereo sine wave
        let totalFrames = AudioCaptureEncoder.framesPerPacket * 5
        var interleaved = [Float]()
        interleaved.reserveCapacity(totalFrames * 2)
        for i in 0..<totalFrames {
            let t = Float(i) / Float(AudioCaptureEncoder.targetSampleRate)
            interleaved.append(0.35 * sinf(2.0 * .pi * 440.0 * t))
            interleaved.append(0.35 * sinf(2.0 * .pi * 880.0 * t))
        }

        // Feed in irregular chunks and verify exact 1:1 immediate PCM delivery with zero dropped frames
        encoder.processInterleavedFloat32(samples: Array(interleaved[0..<1000]), ptsUs: 1_000_000)
        encoder.processInterleavedFloat32(samples: Array(interleaved[1000..<4500]), ptsUs: 1_010_416)
        encoder.processInterleavedFloat32(samples: Array(interleaved[4500..<interleaved.count]), ptsUs: 1_046_875)

        let produced = sink.chunks
        XCTAssertEqual(produced.count, 3)
        let deliveredFrames = produced.reduce(0) { $0 + $1.numFrames }
        XCTAssertEqual(deliveredFrames, totalFrames, "Direct PCM submission must not swallow any priming block")
        for (idx, chunk) in produced.enumerated() {
            XCTAssertEqual(chunk.sampleRate, 48_000)
            XCTAssertEqual(chunk.channels, 2)
            XCTAssertEqual(chunk.samples.count, chunk.numFrames * 2)
            if idx > 0 {
                XCTAssertGreaterThan(chunk.ptsUs, produced[idx - 1].ptsUs)
            }
        }

        // 2. Verify CMSampleBuffer (non-interleaved stereo Float32, matching ScreenCaptureKit) path
        let sbSink = PcmSink()
        let sbEncoder = AudioCaptureEncoder { ptsUs, sampleRate, channels, pcmBuf, numFrames in
            sbSink.append(CapturedPcmChunk(
                ptsUs: ptsUs,
                sampleRate: sampleRate,
                channels: channels,
                samples: Array(pcmBuf),
                numFrames: numFrames
            ))
        }
        let sb = try makeNonInterleavedStereoFloat32SampleBuffer(frameCount: AudioCaptureEncoder.framesPerPacket * 3)
        sbEncoder.process(sampleBuffer: sb)
        let sbChunks = sbSink.chunks
        XCTAssertEqual(sbChunks.count, 1)
        XCTAssertEqual(sbChunks.first?.numFrames, AudioCaptureEncoder.framesPerPacket * 3)
        XCTAssertEqual(sbChunks.first?.sampleRate, 48_000)
        XCTAssertEqual(sbChunks.first?.channels, 2)

        // 3. Verify mono -> stereo upmix and 44.1kHz -> 48kHz resampling
        let resampleSink = PcmSink()
        let resampleEncoder = AudioCaptureEncoder { ptsUs, sampleRate, channels, pcmBuf, numFrames in
            resampleSink.append(CapturedPcmChunk(
                ptsUs: ptsUs,
                sampleRate: sampleRate,
                channels: channels,
                samples: Array(pcmBuf),
                numFrames: numFrames
            ))
        }
        let mono441 = [Float](repeating: 0.25, count: 441)
        resampleEncoder.processInterleavedFloat32(samples: mono441, ptsUs: 500_000, sampleRate: 44_100, channels: 1)
        XCTAssertEqual(resampleSink.chunks.count, 1)
        XCTAssertEqual(resampleSink.chunks.first?.sampleRate, 48_000)
        XCTAssertEqual(resampleSink.chunks.first?.channels, 2)
        XCTAssertEqual(resampleSink.chunks.first?.numFrames, 480)
        XCTAssertEqual(resampleSink.chunks.first?.samples.first ?? 0, 0.25, accuracy: 0.001)
        XCTAssertEqual(resampleSink.chunks.first?.samples[1] ?? 0, 0.25, accuracy: 0.001)

        // 4. Verify oversized submissions are cleanly chunked <= maxFramesPerSubmission with advancing PTS
        let chunkSink = PcmSink()
        let chunkEncoder = AudioCaptureEncoder { ptsUs, sampleRate, channels, pcmBuf, numFrames in
            chunkSink.append(CapturedPcmChunk(
                ptsUs: ptsUs,
                sampleRate: sampleRate,
                channels: channels,
                samples: Array(pcmBuf),
                numFrames: numFrames
            ))
        }
        let bigFrames = AudioCaptureEncoder.maxFramesPerSubmission + 1200
        let bigPcm = [Float](repeating: 0.1, count: bigFrames * 2)
        chunkEncoder.processInterleavedFloat32(samples: bigPcm, ptsUs: 2_000_000)
        XCTAssertEqual(chunkSink.chunks.count, 2)
        XCTAssertEqual(chunkSink.chunks[0].numFrames, AudioCaptureEncoder.maxFramesPerSubmission)
        XCTAssertEqual(chunkSink.chunks[0].ptsUs, 2_000_000)
        XCTAssertEqual(chunkSink.chunks[1].numFrames, 1200)
        XCTAssertEqual(chunkSink.chunks[1].ptsUs, 2_100_000)

        // 5. Verify PCM16 utility still encodes exact little-endian Int16 bytes
        let pcm16 = AudioCaptureEncoder.encodePCM16LittleEndian(Array(interleaved[0..<(960 * 2)]))
        XCTAssertEqual(pcm16.count, 960 * 2 * 2)
    }

    private func makeNonInterleavedStereoFloat32SampleBuffer(frameCount: Int) throws -> CMSampleBuffer {
        var asbd = AudioStreamBasicDescription(
            mSampleRate: 48_000,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagIsNonInterleaved,
            mBytesPerPacket: 4,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0
        )
        var formatDesc: CMAudioFormatDescription?
        let fmtStatus = CMAudioFormatDescriptionCreate(
            allocator: kCFAllocatorDefault,
            asbd: &asbd,
            layoutSize: 0,
            layout: nil,
            magicCookieSize: 0,
            magicCookie: nil,
            extensions: nil,
            formatDescriptionOut: &formatDesc
        )
        XCTAssertEqual(fmtStatus, noErr)
        let desc = try XCTUnwrap(formatDesc)

        var left = [Float](repeating: 0, count: frameCount)
        var right = [Float](repeating: 0, count: frameCount)
        for i in 0..<frameCount {
            let t = Float(i) / 48_000.0
            left[i] = 0.25 * sinf(2.0 * .pi * 440.0 * t)
            right[i] = 0.25 * cosf(2.0 * .pi * 440.0 * t)
        }

        let channelBytes = frameCount * MemoryLayout<Float>.size
        var combined = Data(capacity: channelBytes * 2)
        left.withUnsafeBytes { combined.append(contentsOf: $0) }
        right.withUnsafeBytes { combined.append(contentsOf: $0) }

        var blockBuffer: CMBlockBuffer?
        let bbStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: combined.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: combined.count,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        XCTAssertEqual(bbStatus, kCMBlockBufferNoErr)
        let bb = try XCTUnwrap(blockBuffer)
        let replaceStatus = combined.withUnsafeBytes { raw in
            CMBlockBufferReplaceDataBytes(
                with: raw.baseAddress!,
                blockBuffer: bb,
                offsetIntoDestination: 0,
                dataLength: combined.count
            )
        }
        XCTAssertEqual(replaceStatus, kCMBlockBufferNoErr)

        var sampleBuffer: CMSampleBuffer?
        var timing = CMSampleTimingInfo(
            duration: CMTime(value: 1, timescale: 48_000),
            presentationTimeStamp: CMTime(value: 48_000, timescale: 48_000),
            decodeTimeStamp: .invalid
        )
        let sbStatus = CMSampleBufferCreate(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            dataReady: true,
            makeDataReadyCallback: nil,
            refcon: nil,
            formatDescription: desc,
            sampleCount: frameCount,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 0,
            sampleSizeArray: nil,
            sampleBufferOut: &sampleBuffer
        )
        XCTAssertEqual(sbStatus, noErr)
        return try XCTUnwrap(sampleBuffer)
    }

    func testClipboardSyncManagerLoopPreventionTransientMarkerAndImageCap() throws {
        final class MockPasteboard: VelaPasteboardControlling, @unchecked Sendable {
            private let lock = NSLock()
            private var _changeCount = 1
            private var _types: Set<NSPasteboard.PasteboardType> = []
            private var _string: String?
            private var _image: (mime: String, data: Data)?
            private(set) var lastWrittenMarkers: [NSPasteboard.PasteboardType] = []

            var changeCount: Int { lock.withLock { _changeCount } }
            func presentTypes() -> Set<NSPasteboard.PasteboardType> { lock.withLock { _types } }
            func readString() -> String? { lock.withLock { _string } }
            func readImageData() -> (mime: String, data: Data)? { lock.withLock { _image } }

            func simulateUserCopy(text: String, extraTypes: [NSPasteboard.PasteboardType] = []) {
                lock.withLock {
                    _changeCount += 1
                    _string = text
                    _image = nil
                    _types = Set([.string] + extraTypes)
                }
            }

            func simulateUserCopy(imageData: Data, mime: String, extraTypes: [NSPasteboard.PasteboardType] = []) {
                lock.withLock {
                    _changeCount += 1
                    _string = nil
                    _image = (mime, imageData)
                    let baseType: NSPasteboard.PasteboardType = (mime == "image/jpeg")
                        ? SystemVelaPasteboard.jpegType
                        : (mime == "image/tiff" ? .tiff : .png)
                    _types = Set([baseType] + extraTypes)
                }
            }

            func stripMarkersAndBumpChangeCount() {
                lock.withLock {
                    _changeCount += 1
                    _types.subtract(ClipboardSyncManager.ignoredSourceTypes)
                }
            }

            func writeTransientString(_ text: String, markerTypes: [NSPasteboard.PasteboardType]) {
                lock.withLock {
                    _changeCount += 1
                    _string = text
                    _image = nil
                    _types = Set([.string] + markerTypes)
                    lastWrittenMarkers = markerTypes
                }
            }

            func writeTransientImage(_ data: Data, mime: String, markerTypes: [NSPasteboard.PasteboardType]) {
                lock.withLock {
                    _changeCount += 1
                    _string = nil
                    _image = (mime, data)
                    _types = Set([.png] + markerTypes)
                    lastWrittenMarkers = markerTypes
                }
            }
        }

        final class OutgoingRecorder: @unchecked Sendable {
            private let lock = NSLock()
            private var items: [OutgoingClipboardPayload] = []
            func append(_ item: OutgoingClipboardPayload) { lock.withLock { items.append(item) } }
            var all: [OutgoingClipboardPayload] { lock.withLock { items } }
        }

        let pb = MockPasteboard()
        let recorder = OutgoingRecorder()
        let mgr = ClipboardSyncManager(pasteboard: pb, enabled: true) { payload in
            recorder.append(payload)
        }

        // 1. Incoming text writes TransientType + com.vela.internal so Lumen/Paste history is untouched
        mgr.handleIncomingText("Hello from Android 🚀")
        XCTAssertEqual(pb.readString(), "Hello from Android 🚀")
        XCTAssertTrue(pb.lastWrittenMarkers.contains(ClipboardSyncManager.transientPasteboardType))
        XCTAssertTrue(pb.lastWrittenMarkers.contains(ClipboardSyncManager.internalPasteboardType))
        XCTAssertNil(mgr.pollOnce(), "Incoming text must never bounce back on poll")

        // Even if markers are stripped and changeCount advances, SHA-256 hash dedup blocks loop-back!
        pb.stripMarkersAndBumpChangeCount()
        XCTAssertNil(mgr.pollOnce(), "SHA-256 recent-received hash must block loop-back even without TransientType")

        // 2. Password manager ConcealedType / TransientType must be ignored
        pb.simulateUserCopy(text: "super-secret-password", extraTypes: [ClipboardSyncManager.concealedPasteboardType])
        XCTAssertNil(mgr.pollOnce())
        pb.simulateUserCopy(text: "transient-temp", extraTypes: [ClipboardSyncManager.transientPasteboardType])
        XCTAssertNil(mgr.pollOnce())
        XCTAssertEqual(recorder.all.count, 0)

        // 3. Normal user copy on Mac pushes once and deduplicates identical repeat copy
        pb.simulateUserCopy(text: "Copied on Mac")
        let emitted = mgr.pollOnce()
        guard case let .text(emittedText, emittedHash) = emitted else {
            return XCTFail("Expected outgoing .text, got \(String(describing: emitted))")
        }
        XCTAssertEqual(emittedText, "Copied on Mac")
        XCTAssertEqual(emittedHash.count, 64)
        pb.simulateUserCopy(text: "Copied on Mac")
        XCTAssertNil(mgr.pollOnce(), "Identical repeat copy should be deduplicated")
        XCTAssertEqual(recorder.all.count, 1)

        // 4. Oversized synthetic image is compressed cleanly <= 1.2 MiB
        let bigRawImage = try makeLargeNoisyTIFFImageData(width: 1200, height: 900)
        XCTAssertGreaterThan(bigRawImage.count, ClipboardSyncManager.maxImageBytes, "Test fixture should exceed 1.2 MiB before compression")
        let prepared = try XCTUnwrap(ClipboardSyncManager.prepareImageForSync(bigRawImage, sourceMime: "image/tiff"))
        XCTAssertLessThanOrEqual(prepared.data.count, ClipboardSyncManager.maxImageBytes)
        XCTAssertTrue(prepared.mime == "image/jpeg" || prepared.mime == "image/png")

        pb.simulateUserCopy(imageData: bigRawImage, mime: "image/tiff")
        let imgEmitted = mgr.pollOnce()
        guard case let .image(imgMime, b64, imgHash) = imgEmitted else {
            return XCTFail("Expected outgoing .image, got \(String(describing: imgEmitted))")
        }
        XCTAssertTrue(imgMime == "image/jpeg" || imgMime == "image/png")
        XCTAssertEqual(imgHash.count, 64)
        let decodedImg = try XCTUnwrap(Data(base64Encoded: b64))
        XCTAssertLessThanOrEqual(decodedImg.count, ClipboardSyncManager.maxImageBytes)

        // 5. Incoming image marks TransientType and blocks loop-back
        let remoteImgBytes = prepared.data
        let remoteHash = ClipboardSyncManager.sha256Hex(of: remoteImgBytes)
        mgr.handleIncomingImage(mime: prepared.mime, dataBase64: remoteImgBytes.base64EncodedString(), contentHash: remoteHash)
        XCTAssertTrue(pb.lastWrittenMarkers.contains(ClipboardSyncManager.transientPasteboardType))
        pb.stripMarkersAndBumpChangeCount()
        XCTAssertNil(mgr.pollOnce())

        // 6. Disabling sync suppresses both outgoing polls and incoming writes
        mgr.isEnabled = false
        pb.simulateUserCopy(text: "Should not sync while disabled")
        XCTAssertNil(mgr.pollOnce())
        mgr.handleIncomingText("Blocked incoming")
        XCTAssertEqual(pb.readString(), "Should not sync while disabled")
    }

    private func makeLargeNoisyTIFFImageData(width: Int, height: Int) throws -> Data {
        let bytesPerRow = width * 4
        var pixels = [UInt8](repeating: 255, count: bytesPerRow * height)
        var state: UInt64 = 0x1234_5678_9ABC_DEF0
        for i in stride(from: 0, to: pixels.count, by: 4) {
            state = state &* 6364136223846793005 &+ 1442695040888963407
            pixels[i] = UInt8((state >> 24) & 0xFF)
            pixels[i + 1] = UInt8((state >> 32) & 0xFF)
            pixels[i + 2] = UInt8((state >> 40) & 0xFF)
            pixels[i + 3] = 255
        }
        let colorSpace = try XCTUnwrap(CGColorSpace(name: CGColorSpace.sRGB))
        let cgImage: CGImage = try pixels.withUnsafeMutableBytes { buf in
            let ctx = try XCTUnwrap(CGContext(
                data: buf.baseAddress,
                width: width,
                height: height,
                bitsPerComponent: 8,
                bytesPerRow: bytesPerRow,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
            ))
            return try XCTUnwrap(ctx.makeImage())
        }
        let tiffData = NSMutableData()
        let dest = try XCTUnwrap(CGImageDestinationCreateWithData(tiffData, "public.tiff" as CFString, 1, nil))
        CGImageDestinationAddImage(dest, cgImage, nil)
        XCTAssertTrue(CGImageDestinationFinalize(dest))
        return tiffData as Data
    }

    func testProtocolCodecFileTransferRoundtripsAndFilenameSanitization() throws {
        // FileOffer roundtrip
        let offerData = try XCTUnwrap(ProtocolCodec.fileOffer(
            transferId: 42,
            filename: "report.pdf",
            sizeBytes: 1_048_576,
            sha256Hex: String(repeating: "b", count: 64)
        ))
        let decodedOffer = ProtocolCodec.decodeControl(offerData)
        guard case let .fileOffer(tid, fname, size, sha) = decodedOffer else {
            return XCTFail("Expected .fileOffer, got \(String(describing: decodedOffer))")
        }
        XCTAssertEqual(tid, 42)
        XCTAssertEqual(fname, "report.pdf")
        XCTAssertEqual(size, 1_048_576)
        XCTAssertEqual(sha, String(repeating: "b", count: 64))

        // FileResponse roundtrip
        let respData = try XCTUnwrap(ProtocolCodec.fileResponse(transferId: 42, accepted: true, reason: ""))
        let decodedResp = ProtocolCodec.decodeControl(respData)
        guard case let .fileResponse(rtid, accepted, reason) = decodedResp else {
            return XCTFail("Expected .fileResponse, got \(String(describing: decodedResp))")
        }
        XCTAssertEqual(rtid, 42)
        XCTAssertTrue(accepted)
        XCTAssertEqual(reason, "")

        // FileProgress roundtrip
        let progData = try XCTUnwrap(ProtocolCodec.fileProgress(
            transferId: 42,
            bytesDone: 524_288,
            totalBytes: 1_048_576,
            done: false,
            error: ""
        ))
        let decodedProg = ProtocolCodec.decodeControl(progData)
        guard case let .fileProgress(ptid, bytesDone, totalBytes, done, err) = decodedProg else {
            return XCTFail("Expected .fileProgress, got \(String(describing: decodedProg))")
        }
        XCTAssertEqual(ptid, 42)
        XCTAssertEqual(bytesDone, 524_288)
        XCTAssertEqual(totalBytes, 1_048_576)
        XCTAssertFalse(done)
        XCTAssertEqual(err, "")

        // ClipboardPush & ClipboardImage encode -> decode roundtrips
        let clipPush = try XCTUnwrap(ProtocolCodec.clipboardPush(text: "双向同步测试"))
        guard case let .clipboardPush(decodedText) = ProtocolCodec.decodeControl(clipPush) else {
            return XCTFail("Expected .clipboardPush")
        }
        XCTAssertEqual(decodedText, "双向同步测试")

        let clipImg = try XCTUnwrap(ProtocolCodec.clipboardImage(
            mime: "image/jpeg",
            dataBase64: "/9j/4AAQ",
            contentHash: "abcdef01"
        ))
        guard case let .clipboardImage(mime, b64, hash) = ProtocolCodec.decodeControl(clipImg) else {
            return XCTFail("Expected .clipboardImage")
        }
        XCTAssertEqual(mime, "image/jpeg")
        XCTAssertEqual(b64, "/9j/4AAQ")
        XCTAssertEqual(hash, "abcdef01")

        // Path traversal & control-char filename sanitization
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("../../etc/passwd"), "passwd")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("..\\..\\Windows\\System32\\cmd.exe"), "cmd.exe")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("/abs/path/to/photo.png"), "photo.png")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("evil\0name\n\r\t.txt"), "evilname.txt")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename(".."), "vela_file")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("."), "vela_file")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename(""), "vela_file")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("///"), "vela_file")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("folder/sub/"), "sub")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename(".env"), "env")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("设计稿 2026.pdf"), "设计稿 2026.pdf")

        // Verify VelaP2PBridge destination stays strictly inside download dir
        let tmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("vela-p2p-test-\(UUID().uuidString)", isDirectory: true)
        let safeDest = VelaP2PBridge.destinationURL(forIncomingFilename: "../../etc/passwd", in: tmpDir)
        XCTAssertEqual(safeDest.deletingLastPathComponent().standardizedFileURL, tmpDir.standardizedFileURL)
        XCTAssertEqual(safeDest.lastPathComponent, "passwd")
        XCTAssertTrue(VelaP2PBridge.defaultDownloadDirectoryURL.path.hasSuffix("/Downloads/Vela"))
    }

    func testPairingInfoQRJSONWithAndWithoutP2PEndpointId() throws {
        let fp = String(repeating: "c", count: 64)

        // Without p2pEndpointId -> "p2p" key must be omitted
        let withoutP2P = VelaPairingInfo(
            hostName: "MacMini",
            lanIp: "192.168.1.50",
            tailscaleIp: "100.64.1.2",
            port: 47890,
            fingerprint: fp,
            p2pEndpointId: nil
        )
        let objWithout = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(withoutP2P.toQRJSONString().utf8)) as? [String: Any])
        XCTAssertNil(objWithout["p2p"])

        // Empty/whitespace p2pEndpointId -> "p2p" key must be omitted
        let emptyP2P = VelaPairingInfo(
            hostName: "MacMini",
            lanIp: "192.168.1.50",
            tailscaleIp: "",
            port: 47890,
            fingerprint: fp,
            p2pEndpointId: "   "
        )
        let objEmpty = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(emptyP2P.toQRJSONString().utf8)) as? [String: Any])
        XCTAssertNil(objEmpty["p2p"])

        // Non-empty p2pEndpointId -> serialized as "p2p"
        let withP2P = VelaPairingInfo(
            hostName: "MacMini",
            lanIp: "192.168.1.50",
            tailscaleIp: "100.64.1.2",
            port: 47890,
            fingerprint: fp,
            p2pEndpointId: "iroh-node-abcdef0123456789"
        )
        let objWith = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(withP2P.toQRJSONString().utf8)) as? [String: Any])
        XCTAssertEqual(objWith["p2p"] as? String, "iroh-node-abcdef0123456789")
        XCTAssertEqual(Set(objWith.keys), Set(["v", "name", "lan", "ts", "port", "fp", "p2p", "os"]))
        XCTAssertEqual(objWith["os"] as? String, "macos")
    }

    // MARK: - v0.3 Tests (120Hz, Extended Placement, FastInput, Stylus, Cursor, USB ADB)

    func testDisplayPlacementOriginMathAndRefreshNormalization() {
        XCTAssertEqual(VelaDisplayPlacement(wireValue: "corner"), .corner)
        XCTAssertEqual(VelaDisplayPlacement(wireValue: "right"), .right)
        XCTAssertEqual(VelaDisplayPlacement(wireValue: "LEFT"), .left)
        XCTAssertEqual(VelaDisplayPlacement(wireValue: "unknown"), .corner)
        XCTAssertEqual(VelaDisplayPlacement.corner.rawValue, 0)
        XCTAssertEqual(VelaDisplayPlacement.right.rawValue, 1)
        XCTAssertEqual(VelaDisplayPlacement.left.rawValue, 2)

        let mainBounds = CGRect(x: 0, y: 0, width: 2560, height: 1440)
        XCTAssertEqual(
            VirtualDisplayManager.origin(for: .corner, mainBounds: mainBounds, virtualLogicalWidth: 1280),
            CGPoint(x: 2559, y: 1439)
        )
        XCTAssertEqual(
            VirtualDisplayManager.origin(for: .right, mainBounds: mainBounds, virtualLogicalWidth: 1280),
            CGPoint(x: 2560, y: 0)
        )
        XCTAssertEqual(
            VirtualDisplayManager.origin(for: .left, mainBounds: mainBounds, virtualLogicalWidth: 1280),
            CGPoint(x: -1280, y: 0)
        )

        let offsetBounds = CGRect(x: 100, y: 50, width: 1728, height: 1117)
        XCTAssertEqual(
            VirtualDisplayManager.origin(for: .left, mainBounds: offsetBounds, virtualLogicalWidth: 1100),
            CGPoint(x: -1000, y: 50)
        )

        XCTAssertEqual(VirtualDisplayManager.normalizeRefreshHz(60), 60)
        XCTAssertEqual(VirtualDisplayManager.normalizeRefreshHz(75), 60)
        XCTAssertEqual(VirtualDisplayManager.normalizeRefreshHz(90), 120)
        XCTAssertEqual(VirtualDisplayManager.normalizeRefreshHz(120), 120)
    }

    func testCapturePipelineV03HighRefreshBitrateAndColorModeInvariants() {
        XCTAssertEqual(CapturePipeline.maxBitrateKbps, 25_000)
        XCTAssertEqual(CapturePipeline.maxHighRefreshBitrateKbps, 50_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(48_000), 25_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(48_000, maxKbps: CapturePipeline.maxHighRefreshBitrateKbps), 48_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(80_000, maxKbps: CapturePipeline.maxHighRefreshBitrateKbps), 50_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(500, maxKbps: CapturePipeline.maxHighRefreshBitrateKbps), 800)

        let pipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, _, _ in },
            onStill: { _, _, _, _, _, _ in }
        ))
        XCTAssertEqual(pipeline.dynamicMaxBitrateKbps, 25_000)
        XCTAssertEqual(pipeline.currentTargetFps, 60)

        // Switching to 120fps automatically unlocks the 50_000 kbps ceiling.
        XCTAssertTrue(pipeline.updateBitrate(kbps: 45_000, fps: 120))
        XCTAssertEqual(pipeline.currentTargetFps, 120)
        XCTAssertEqual(pipeline.currentBitrateKbps, 45_000)
        XCTAssertEqual(pipeline.dynamicMaxBitrateKbps, 50_000)

        // Clamps above 120fps down to 120fps and above 50_000 kbps down to 50_000 kbps.
        XCTAssertTrue(pipeline.updateBitrate(kbps: 90_000, fps: 240))
        XCTAssertEqual(pipeline.currentTargetFps, 120)
        XCTAssertEqual(pipeline.currentBitrateKbps, 50_000)

        // Video color mode pixel formats & header flags
        XCTAssertEqual(VelaVideoColorMode(wireValue: "10bit_420"), .hdr10Bit420)
        XCTAssertEqual(VelaVideoColorMode(wireValue: "444"), .chroma444)
        XCTAssertEqual(VelaVideoColorMode(wireValue: "auto"), .auto)
        XCTAssertEqual(VelaVideoColorMode(wireValue: "8bit_420"), .sdr8Bit420)

        XCTAssertEqual(CapturePipeline.pixelFormat(for: .sdr8Bit420, codec: .hevc), kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
        XCTAssertEqual(CapturePipeline.pixelFormat(for: .hdr10Bit420, codec: .hevc), kCVPixelFormatType_420YpCbCr10BiPlanarFullRange)
        XCTAssertEqual(CapturePipeline.pixelFormat(for: .chroma444, codec: .hevc), kCVPixelFormatType_444YpCbCr8BiPlanarFullRange)
        XCTAssertEqual(CapturePipeline.pixelFormat(for: .hdr10Bit420, codec: .h264), kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)

        XCTAssertEqual(CapturePipeline.videoColorFlags(for: .sdr8Bit420, codec: .hevc), 0x00)
        XCTAssertEqual(CapturePipeline.videoColorFlags(for: .hdr10Bit420, codec: .hevc), 0x04)
        XCTAssertEqual(CapturePipeline.videoColorFlags(for: .chroma444, codec: .hevc), 0x08)
        XCTAssertEqual(CapturePipeline.videoColorFlags(for: .chroma444, codec: .h264), 0x00)
    }

    func testFastInputPacket24ByteBigEndianDecoding() throws {
        // 1. PointerMove (op=1) verified against exact raw big-endian wire bytes
        var rawMove = [UInt8](repeating: 0, count: 24)
        rawMove[0] = 1 // PointerMove
        rawMove[1] = 0
        rawMove[2] = 0x00
        rawMove[3] = 0x00
        // f0 = 0.5 (0x3F000000), f1 = 0.25 (0x3E800000)
        rawMove[4] = 0x3F; rawMove[5] = 0x00; rawMove[6] = 0x00; rawMove[7] = 0x00
        rawMove[8] = 0x3E; rawMove[9] = 0x80; rawMove[10] = 0x00; rawMove[11] = 0x00
        let decodedMove = try XCTUnwrap(FastInputPacket.decode(Data(rawMove)))
        XCTAssertEqual(decodedMove.op, .pointerMove)
        XCTAssertEqual(decodedMove.f0, 0.5, accuracy: 1e-6)
        XCTAssertEqual(decodedMove.f1, 0.25, accuracy: 1e-6)

        // 2. PointerDelta (op=2)
        let deltaPkt = FastInputPacket(op: .pointerDelta, f0: -12.5, f1: 7.25)
        let deltaBytes = deltaPkt.encode()
        XCTAssertEqual(deltaBytes.count, 24)
        XCTAssertEqual(FastInputPacket.decode(deltaBytes), deltaPkt)

        // 3. Scroll (op=3)
        let scrollPkt = FastInputPacket(op: .scroll, f0: 0.4, f1: 0.6, f2: -3.0, f3: 18.5)
        XCTAssertEqual(FastInputPacket.decode(scrollPkt.encode()), scrollPkt)

        // 4. Stylus (op=4) with pressure, tilt, flags, and aux
        let stylusFlags = VelaStylusFlags.down | VelaStylusFlags.barrel | VelaStylusFlags.eraser
        let stylusPkt = FastInputPacket(
            op: .stylus,
            flags: stylusFlags,
            aux: 0x0102,
            f0: 0.35,
            f1: 0.75,
            f2: 0.88,
            f3: -0.25,
            f4: 0.40
        )
        let stylusData = stylusPkt.encode()
        XCTAssertEqual(stylusData.count, 24)
        XCTAssertEqual(stylusData[0], 4)
        XCTAssertEqual(stylusData[1], stylusFlags)
        XCTAssertEqual(stylusData[2], 0x01)
        XCTAssertEqual(stylusData[3], 0x02)
        XCTAssertEqual(FastInputPacket.decode(stylusData), stylusPkt)

        // Truncated & invalid opcode packets must be rejected cleanly
        XCTAssertNil(FastInputPacket.decode(Data(repeating: 1, count: 23)))
        var badOp = [UInt8](repeating: 0, count: 24)
        badOp[0] = 99
        XCTAssertNil(FastInputPacket.decode(Data(badOp)))
    }

    func testStylusEventTransitionStateMachine() {
        let hover = InputAndAXEngine.stylusEventTransition(wasDown: false, wasBarrel: false, flags: VelaStylusFlags.hover)
        XCTAssertEqual(hover.eventType, .mouseMoved)
        XCTAssertFalse(hover.nowDown)

        let penDown = InputAndAXEngine.stylusEventTransition(wasDown: false, wasBarrel: false, flags: VelaStylusFlags.down)
        XCTAssertEqual(penDown.eventType, .leftMouseDown)
        XCTAssertEqual(penDown.button, .left)
        XCTAssertTrue(penDown.nowDown)

        let penDrag = InputAndAXEngine.stylusEventTransition(wasDown: true, wasBarrel: false, flags: VelaStylusFlags.down)
        XCTAssertEqual(penDrag.eventType, .leftMouseDragged)
        XCTAssertTrue(penDrag.nowDown)

        let penUp = InputAndAXEngine.stylusEventTransition(wasDown: true, wasBarrel: false, flags: VelaStylusFlags.hover)
        XCTAssertEqual(penUp.eventType, .leftMouseUp)
        XCTAssertFalse(penUp.nowDown)

        let barrelDown = InputAndAXEngine.stylusEventTransition(
            wasDown: false,
            wasBarrel: false,
            flags: VelaStylusFlags.down | VelaStylusFlags.barrel
        )
        XCTAssertEqual(barrelDown.eventType, .rightMouseDown)
        XCTAssertEqual(barrelDown.button, .right)
        XCTAssertTrue(barrelDown.nowDown)
        XCTAssertTrue(barrelDown.nowBarrel)

        let barrelUp = InputAndAXEngine.stylusEventTransition(wasDown: true, wasBarrel: true, flags: 0)
        XCTAssertEqual(barrelUp.eventType, .rightMouseUp)
        XCTAssertFalse(barrelUp.nowDown)
        XCTAssertFalse(barrelUp.nowBarrel)
    }

    func testProtocolCodecV03ControlRoundtrips() throws {
        // ClientCapabilities (including v0.5 mic & HDR color metadata)
        let capsData = try XCTUnwrap(ProtocolCodec.clientCapabilities(
            maxRefreshHz: 120,
            formFactor: "tablet",
            displayPlacement: "right",
            supportsHevc10Bit: true,
            supportsHevc444: true,
            supportsClientCursor: true,
            supportsStylus: true,
            supportsClientMic: true,
            colorPrimaries: "display_p3",
            colorTransfer: "pq"
        ))
        guard case let .clientCapabilities(
            maxHz,
            formFactor,
            placement,
            hevc10,
            hevc444,
            clientCursor,
            stylus,
            clientMic,
            colorPrimaries,
            colorTransfer
        ) = ProtocolCodec.decodeControl(capsData) else {
            return XCTFail("Expected .clientCapabilities")
        }
        XCTAssertEqual(maxHz, 120)
        XCTAssertEqual(formFactor, "tablet")
        XCTAssertEqual(placement, "right")
        XCTAssertTrue(hevc10)
        XCTAssertTrue(hevc444)
        XCTAssertTrue(clientCursor)
        XCTAssertTrue(stylus)
        XCTAssertTrue(clientMic)
        XCTAssertEqual(colorPrimaries, "display_p3")
        XCTAssertEqual(colorTransfer, "pq")

        // DisplayPlacementControl
        let placementData = try XCTUnwrap(ProtocolCodec.displayPlacementControl(placement: "left"))
        guard case let .displayPlacementControl(decodedPlacement) = ProtocolCodec.decodeControl(placementData) else {
            return XCTFail("Expected .displayPlacementControl")
        }
        XCTAssertEqual(decodedPlacement, "left")

        // RefreshRateControl
        let refreshData = try XCTUnwrap(ProtocolCodec.refreshRateControl(targetHz: 120))
        guard case let .refreshRateControl(decodedHz) = ProtocolCodec.decodeControl(refreshData) else {
            return XCTFail("Expected .refreshRateControl")
        }
        XCTAssertEqual(decodedHz, 120)

        // VideoQualityControl
        let qualityData = try XCTUnwrap(ProtocolCodec.videoQualityControl(colorMode: "10bit_420"))
        guard case let .videoQualityControl(decodedColorMode) = ProtocolCodec.decodeControl(qualityData) else {
            return XCTFail("Expected .videoQualityControl")
        }
        XCTAssertEqual(decodedColorMode, "10bit_420")
    }

    func testCursorOverlayTrackerFnv1aStabilityAndRasterize() throws {
        // Canonical FNV-1a 64-bit vectors
        XCTAssertEqual(CursorOverlayTracker.fnv1a64(Data()), 0xcbf2_9ce4_8422_2325)
        XCTAssertEqual(CursorOverlayTracker.fnv1a64(Data("foobar".utf8)), 0x8594_4171_f739_67e8)

        let sampleA = Data([1, 2, 3, 4, 5, 6, 7, 8])
        let sampleB = Data([1, 2, 3, 4, 5, 6, 7, 9])
        XCTAssertEqual(CursorOverlayTracker.fnv1a64(sampleA), CursorOverlayTracker.fnv1a64(sampleA))
        XCTAssertNotEqual(CursorOverlayTracker.fnv1a64(sampleA), CursorOverlayTracker.fnv1a64(sampleB))

        // Verify rasterizeCursorImage caps oversized 128x128 cursor images to <=64x64 PNG
        let bigImg = NSImage(size: NSSize(width: 128, height: 128))
        bigImg.lockFocus()
        NSColor.systemBlue.setFill()
        NSBezierPath(rect: NSRect(x: 0, y: 0, width: 128, height: 128)).fill()
        bigImg.unlockFocus()

        let snap = try XCTUnwrap(CursorOverlayTracker.rasterizeCursorImage(bigImg, hotSpot: NSPoint(x: 32, y: 64)))
        XCTAssertLessThanOrEqual(Int(snap.width), CursorOverlayTracker.maxCursorDimension)
        XCTAssertLessThanOrEqual(Int(snap.height), CursorOverlayTracker.maxCursorDimension)
        XCTAssertEqual(snap.hotX, 16)
        XCTAssertEqual(snap.hotY, 32)
        XCTAssertFalse(snap.pngBytes.isEmpty)
        XCTAssertEqual(snap.shapeHash, CursorOverlayTracker.fnv1a64(snap.pngBytes))
    }

    func testUsbAdbBridgeWatcherSerialParserAndUsbEthernetDetection() {
        let adbOutput = """
        * daemon not running; starting now at tcp:5037
        * daemon started successfully
        List of devices attached
        USBDEV0001\tdevice
        192.168.1.50:5555\tdevice
        10.0.0.12:37123\tdevice
        adb-wireless-test._adb-tls-connect._tcp\tdevice
        USBDEV0002\toffline
        USBDEV0003\tunauthorized
        USBDEV0004\tdevice
        USBDEV0001\tdevice
        """
        let usbSerials = UsbAdbBridgeWatcher.parseUsbDeviceSerials(fromAdbDevicesOutput: adbOutput)
        XCTAssertEqual(usbSerials, ["USBDEV0001", "USBDEV0004"])

        XCTAssertNil(UsbAdbBridgeWatcher.findAdbExecutable(homeDirectory: "/Users/example", pathEnvironment: "", isExecutable: { _ in false }))
        XCTAssertEqual(
            UsbAdbBridgeWatcher.findAdbExecutable(
                homeDirectory: "/Users/example",
                pathEnvironment: "",
                isExecutable: { $0 == "/Users/example/Library/Android/sdk/platform-tools/adb" }
            ),
            "/Users/example/Library/Android/sdk/platform-tools/adb"
        )
        XCTAssertEqual(
            UsbAdbBridgeWatcher.findAdbExecutable(
                homeDirectory: "/Users/example",
                pathEnvironment: "",
                isExecutable: { $0 == "/Users/example/platform-tools/adb" }
            ),
            "/Users/example/platform-tools/adb"
        )
        XCTAssertEqual(
            UsbAdbBridgeWatcher.findAdbExecutable(
                homeDirectory: "/Users/example",
                pathEnvironment: "/usr/bin:/opt/custom-android/platform-tools:/bin",
                isExecutable: { $0 == "/opt/custom-android/platform-tools/adb" }
            ),
            "/opt/custom-android/platform-tools/adb"
        )
        XCTAssertEqual(
            UsbAdbBridgeWatcher.findAdbExecutable(
                homeDirectory: "/Users/example",
                pathEnvironment: "~/custom-tools:/usr/bin",
                isExecutable: { $0 == "/Users/example/custom-tools/adb" }
            ),
            "/Users/example/custom-tools/adb"
        )

        XCTAssertTrue(VelaPairingInfo.isLikelyUsbEthernetIPv4("192.168.42.129", ifaceName: "en7"))
        XCTAssertTrue(VelaPairingInfo.isLikelyUsbEthernetIPv4("172.20.10.2", ifaceName: "en8"))
        XCTAssertFalse(VelaPairingInfo.isLikelyUsbEthernetIPv4("192.168.1.50", ifaceName: "en0"))
        XCTAssertFalse(VelaPairingInfo.isLikelyUsbEthernetIPv4("192.168.42.129", ifaceName: "utun3"))
    }

    func testUsbAdbBridgeWatcherInventoryReverseListAndSelfHealingReconcile() {
        let adbOutput = """
        * daemon not running; starting now at tcp:5037
        * daemon started successfully
        List of devices attached
        USBDEV0001\tdevice
        192.168.1.50:5555\tdevice
        192.168.1.51:5555\tunauthorized
        192.168.1.52:5555\toffline
        adb-wireless-test._adb-tls-connect._tcp\tdevice
        adb-wireless-unauth._adb-tls-connect._tcp\tunauthorized
        adb-wireless-offline._adb-tls-connect._tcp\toffline
        USBDEV0002\toffline
        USBDEV0003\tunauthorized
        USBDEV0003\tunauthorized
        USBDEV0004\tdevice
        USBDEV0001\tdevice
        """
        let inventory = UsbAdbBridgeWatcher.parseUsbDeviceInventory(fromAdbDevicesOutput: adbOutput)
        XCTAssertEqual(
            inventory,
            UsbAdbBridgeWatcher.UsbDeviceInventory(
                readySerials: ["USBDEV0001", "USBDEV0004"],
                unauthorizedSerials: ["USBDEV0003"],
                offlineSerials: ["USBDEV0002"]
            )
        )

        XCTAssertTrue(UsbAdbBridgeWatcher.reverseListContainsPort("UsbFfs tcp:47891 tcp:47891\n", bridgePort: 47891))
        XCTAssertTrue(UsbAdbBridgeWatcher.reverseListContainsPort("host-123 tcp:47891 tcp:47891\r\n", bridgePort: 47891))
        XCTAssertTrue(UsbAdbBridgeWatcher.reverseListContainsPort("tcp:47891 tcp:47891", bridgePort: 47891))
        XCTAssertFalse(UsbAdbBridgeWatcher.reverseListContainsPort("", bridgePort: 47891))
        XCTAssertFalse(UsbAdbBridgeWatcher.reverseListContainsPort("UsbFfs tcp:478910 tcp:478910\n", bridgePort: 47891))
        XCTAssertFalse(UsbAdbBridgeWatcher.reverseListContainsPort("UsbFfs tcp:47891 tcp:47892\n", bridgePort: 47891))
        XCTAssertFalse(UsbAdbBridgeWatcher.reverseListContainsPort("UsbFfs tcp:47890 tcp:47891\n", bridgePort: 47891))

        // Verify self-healing behavior when adbd drops a reverse rule without detaching the serial,
        // and verify state-change throttling for unauthorized/offline diagnostics.
        let watcher = UsbAdbBridgeWatcher(bridgePort: 47891)
        let devicesReply = "List of devices attached\nR52W700AAAA\tdevice\nUNAUTH01\tunauthorized\n"

        var tick1Calls: [[String]] = []
        var tick1Logs: [String] = []
        watcher.reconcileOnce(
            runAdb: { args in
                tick1Calls.append(args)
                if args == ["devices"] { return .success(devicesReply) }
                if args == ["-s", "R52W700AAAA", "reverse", "--list"] { return .success("") }
                if args == ["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"] { return .success("") }
                XCTFail("Unexpected adb args in tick 1: \(args)")
                return .failure("unexpected")
            },
            log: { tick1Logs.append($0) }
        )
        XCTAssertEqual(tick1Calls.count, 3)
        XCTAssertTrue(tick1Logs.contains { $0.contains("unauthorized") })
        XCTAssertTrue(tick1Logs.contains { $0.contains("Activated USB-C ADB reverse bridge") })

        // Tick 2: rule present and unauthorized set unchanged -> no re-reverse and no log spam.
        var tick2Calls: [[String]] = []
        var tick2Logs: [String] = []
        watcher.reconcileOnce(
            runAdb: { args in
                tick2Calls.append(args)
                if args == ["devices"] { return .success(devicesReply) }
                if args == ["-s", "R52W700AAAA", "reverse", "--list"] {
                    return .success("UsbFfs tcp:47891 tcp:47891\n")
                }
                XCTFail("Unexpected adb args in tick 2: \(args)")
                return .failure("unexpected")
            },
            log: { tick2Logs.append($0) }
        )
        XCTAssertEqual(tick2Calls.count, 2)
        XCTAssertTrue(tick2Logs.isEmpty)

        // Tick 3: reverse rule dropped silently while serial stays attached -> MUST auto-repair.
        var tick3Calls: [[String]] = []
        var tick3Logs: [String] = []
        watcher.reconcileOnce(
            runAdb: { args in
                tick3Calls.append(args)
                if args == ["devices"] { return .success(devicesReply) }
                if args == ["-s", "R52W700AAAA", "reverse", "--list"] { return .success("") }
                if args == ["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"] { return .success("") }
                XCTFail("Unexpected adb args in tick 3: \(args)")
                return .failure("unexpected")
            },
            log: { tick3Logs.append($0) }
        )
        XCTAssertEqual(tick3Calls.count, 3)
        XCTAssertEqual(tick3Calls[2], ["-s", "R52W700AAAA", "reverse", "tcp:47891", "tcp:47891"])
        XCTAssertTrue(tick3Logs.contains { $0.contains("Re-activated dropped USB-C ADB reverse bridge") })
        XCTAssertFalse(tick3Logs.contains { $0.contains("unauthorized") })
    }

    /// Regression test for defect #1: concurrent `Hello` (60Hz 8-bit) + `ClientCapabilities` (120Hz 10-bit)
    /// starts must serialize strictly, discard superseded starts, clean up any in-flight stream resource
    /// with zero leaks, and never let an older start overwrite a newer start or survive a `stop()`.
    func testCapturePipelineSerializedStartSupersedesStaleConcurrentStartsWithoutLeak() async throws {
        final class StreamTracker: @unchecked Sendable {
            private let lock = NSLock()
            var prepared: [String] = []
            var activated: [String] = []
            var cleanedUp: [String] = []
            var activeLabel: String?
            var concurrentActiveCount = 0
            var maxConcurrentActiveCount = 0

            func recordPrepare(_ label: String) {
                lock.withLock { prepared.append(label) }
            }

            func recordActivate(_ label: String) {
                lock.withLock {
                    activated.append(label)
                    activeLabel = label
                    concurrentActiveCount += 1
                    maxConcurrentActiveCount = max(maxConcurrentActiveCount, concurrentActiveCount)
                }
            }

            func recordCleanup(_ label: String) {
                lock.withLock {
                    cleanedUp.append(label)
                    if activeLabel == label {
                        activeLabel = nil
                    }
                    if concurrentActiveCount > 0 {
                        concurrentActiveCount -= 1
                    }
                }
            }
        }

        final class AsyncGate: @unchecked Sendable {
            private let lock = NSLock()
            private var released = false
            private var continuation: CheckedContinuation<Void, Never>?

            func wait() async {
                await withCheckedContinuation { cont in
                    let immediate: Bool = lock.withLock {
                        if released { return true }
                        continuation = cont
                        return false
                    }
                    if immediate { cont.resume() }
                }
            }

            func release() {
                let cont: CheckedContinuation<Void, Never>? = lock.withLock {
                    released = true
                    let c = continuation
                    continuation = nil
                    return c
                }
                cont?.resume()
            }
        }

        let pipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, _, _ in },
            onStill: { _, _, _, _, _, _ in }
        ))
        let tracker = StreamTracker()

        // Gate so Start #1 pauses right inside its async `prepare` (modeling `SCShareableContent`),
        // while Start #2 (intermediate) and Start #3 (final 120Hz 10-bit) are enqueued concurrently.
        let start1EnteredPrepare = XCTestExpectation(description: "Start #1 entered prepare")
        let gate1 = AsyncGate()

        let task1 = pipeline.enqueueSerializedLifecycleStart(
            prepare: { _ -> String? in
                tracker.recordPrepare("60Hz-8bit")
                start1EnteredPrepare.fulfill()
                await gate1.wait()
                return "60Hz-8bit"
            },
            activate: { label in tracker.recordActivate(label) },
            startResource: { _ in },
            cleanup: { label in tracker.recordCleanup(label) }
        )

        await fulfillment(of: [start1EnteredPrepare], timeout: 2.0)

        // Enqueue an intermediate start (#2) and final 120Hz 10-bit start (#3) while #1 is suspended.
        let task2 = pipeline.enqueueSerializedLifecycleStart(
            prepare: { _ -> String? in
                tracker.recordPrepare("120Hz-8bit-intermediate")
                return "120Hz-8bit-intermediate"
            },
            activate: { label in tracker.recordActivate(label) },
            startResource: { _ in },
            cleanup: { label in tracker.recordCleanup(label) }
        )
        let task3 = pipeline.enqueueSerializedLifecycleStart(
            prepare: { _ -> String? in
                tracker.recordPrepare("120Hz-10bit")
                return "120Hz-10bit"
            },
            activate: { label in tracker.recordActivate(label) },
            startResource: { _ in },
            cleanup: { label in tracker.recordCleanup(label) }
        )

        // Release Start #1; it must observe it was superseded, clean up its prepared resource, and NEVER activate.
        gate1.release()

        let r1 = try await task1.value
        let r2 = try await task2.value
        let r3 = try await task3.value

        XCTAssertFalse(r1, "Stale 60Hz start must report superseded (false)")
        XCTAssertFalse(r2, "Intermediate superseded start must report superseded (false)")
        XCTAssertTrue(r3, "Final 120Hz 10-bit start must succeed (true)")
        XCTAssertEqual(tracker.prepared, ["60Hz-8bit", "120Hz-10bit"], "Superseded intermediate start #2 must be skipped before prepare")
        XCTAssertEqual(tracker.activated, ["120Hz-10bit"], "Only the final 120Hz 10-bit stream may activate")
        XCTAssertEqual(tracker.cleanedUp, ["60Hz-8bit"], "Superseded in-flight resource #1 must be cleaned up with zero leak")
        XCTAssertEqual(tracker.activeLabel, "120Hz-10bit")
        XCTAssertEqual(tracker.maxConcurrentActiveCount, 1)

        // Now verify a start superseded mid-`startResource` by `enqueueStop()` cleans up cleanly.
        let start4EnteredStartResource = XCTestExpectation(description: "Start #4 entered startResource")
        let gate4 = AsyncGate()

        let task4 = pipeline.enqueueSerializedLifecycleStart(
            prepare: { _ -> String? in
                tracker.recordPrepare("post-unlock-start")
                return "post-unlock-start"
            },
            activate: { label in tracker.recordActivate(label) },
            startResource: { _ in
                start4EnteredStartResource.fulfill()
                await gate4.wait()
            },
            cleanup: { label in tracker.recordCleanup(label) }
        )

        await fulfillment(of: [start4EnteredStartResource], timeout: 2.0)
        let stopTask = pipeline.enqueueStop()
        gate4.release()

        let r4 = try await task4.value
        await stopTask.value

        XCTAssertFalse(r4, "Start superseded mid-startCapture by stop() must report superseded (false)")
        XCTAssertTrue(tracker.cleanedUp.contains("post-unlock-start"), "Stream started just before stop() must be cleaned up immediately")
        XCTAssertNil(tracker.activeLabel, "Active stream must be nil after stop()")
    }

    // MARK: - Auto-Follow Newly Opened Windows Filter

    func testAutoFollowSelectsBrandNewMainDisplayWindowWhenRemoteActiveAndHidIdle() {
        let newSafari = AutoFollowWindowCandidate(
            windowId: 5001,
            pid: 420,
            appName: "Safari",
            bundleId: "com.apple.Safari",
            bounds: CGRect(x: 100, y: 100, width: 1024, height: 768),
            isOnVirtualDisplay: false
        )
        let selected = HostSessionController.selectAutoFollowWindowIds(
            candidates: [newSafari],
            knownWindowIds: [1001, 1002],
            isVirtualDisplayActive: true,
            remoteInputAgeSec: 0.35,
            localPhysicalHidIdleSec: 3.2,
            hostPid: 9999
        )
        XCTAssertEqual(selected, [5001])

        // Exact boundary values (remoteInputAgeSec == 4.0, localPhysicalHidIdleSec == 1.5, size == 200x120) must pass.
        let minSizedWindow = AutoFollowWindowCandidate(
            windowId: 5002,
            pid: 421,
            appName: "Notes",
            bundleId: "com.apple.Notes",
            bounds: CGRect(x: 0, y: 0, width: 200, height: 120),
            isOnVirtualDisplay: false
        )
        XCTAssertEqual(
            HostSessionController.selectAutoFollowWindowIds(
                candidates: [minSizedWindow],
                knownWindowIds: [],
                isVirtualDisplayActive: true,
                remoteInputAgeSec: 4.0,
                localPhysicalHidIdleSec: 1.5,
                hostPid: 9999
            ),
            [5002]
        )
    }

    func testAutoFollowBlocksStealOnActiveHidStaleRemoteInactiveVirtualDisplayAndExcludedWindows() {
        let newChrome = AutoFollowWindowCandidate(
            windowId: 6001,
            pid: 500,
            appName: "Google Chrome",
            bundleId: "com.google.Chrome",
            bounds: CGRect(x: 80, y: 80, width: 1200, height: 800),
            isOnVirtualDisplay: false
        )

        // 1. Local physical Mac HID active (< 1.5s) MUST block auto-follow (AGENTS.md Red Line #1)
        XCTAssertEqual(
            HostSessionController.selectAutoFollowWindowIds(
                candidates: [newChrome],
                knownWindowIds: [],
                isVirtualDisplayActive: true,
                remoteInputAgeSec: 0.25,
                localPhysicalHidIdleSec: 1.49,
                hostPid: 9999
            ),
            []
        )

        // 2. Stale remote input (> 4.0s) MUST block auto-follow
        XCTAssertEqual(
            HostSessionController.selectAutoFollowWindowIds(
                candidates: [newChrome],
                knownWindowIds: [],
                isVirtualDisplayActive: true,
                remoteInputAgeSec: 4.01,
                localPhysicalHidIdleSec: 10.0,
                hostPid: 9999
            ),
            []
        )
        XCTAssertEqual(
            HostSessionController.selectAutoFollowWindowIds(
                candidates: [newChrome],
                knownWindowIds: [],
                isVirtualDisplayActive: true,
                remoteInputAgeSec: .infinity,
                localPhysicalHidIdleSec: 10.0,
                hostPid: 9999
            ),
            []
        )

        // 3. Virtual display inactive MUST block auto-follow
        XCTAssertEqual(
            HostSessionController.selectAutoFollowWindowIds(
                candidates: [newChrome],
                knownWindowIds: [],
                isVirtualDisplayActive: false,
                remoteInputAgeSec: 0.2,
                localPhysicalHidIdleSec: 10.0,
                hostPid: 9999
            ),
            []
        )

        // 4. Filter out pre-existing windows, already-virtual windows, tiny popups, vela-host itself, and system chrome
        let existingWin = AutoFollowWindowCandidate(
            windowId: 7001,
            pid: 501,
            appName: "Terminal",
            bundleId: "com.apple.Terminal",
            bounds: CGRect(x: 0, y: 0, width: 800, height: 600),
            isOnVirtualDisplay: false
        )
        let alreadyOnVirtual = AutoFollowWindowCandidate(
            windowId: 7002,
            pid: 502,
            appName: "Finder",
            bundleId: "com.apple.finder",
            bounds: CGRect(x: 2000, y: 0, width: 900, height: 700),
            isOnVirtualDisplay: true
        )
        let tinyPopupNarrow = AutoFollowWindowCandidate(
            windowId: 7003,
            pid: 503,
            appName: "Popover",
            bundleId: "com.example.App",
            bounds: CGRect(x: 10, y: 10, width: 199, height: 300),
            isOnVirtualDisplay: false
        )
        let tinyPopupShort = AutoFollowWindowCandidate(
            windowId: 7004,
            pid: 503,
            appName: "Toast",
            bundleId: "com.example.App",
            bounds: CGRect(x: 10, y: 10, width: 320, height: 119),
            isOnVirtualDisplay: false
        )
        let velaHostByPid = AutoFollowWindowCandidate(
            windowId: 7005,
            pid: 9999,
            appName: "SomeHelper",
            bundleId: "com.example.other",
            bounds: CGRect(x: 0, y: 0, width: 600, height: 400),
            isOnVirtualDisplay: false
        )
        let velaHostByBundle = AutoFollowWindowCandidate(
            windowId: 7006,
            pid: 504,
            appName: "Vela Host",
            bundleId: "app.vela.host",
            bounds: CGRect(x: 0, y: 0, width: 600, height: 400),
            isOnVirtualDisplay: false
        )
        let velaHostByName = AutoFollowWindowCandidate(
            windowId: 7007,
            pid: 505,
            appName: "vela-host",
            bundleId: "",
            bounds: CGRect(x: 0, y: 0, width: 600, height: 400),
            isOnVirtualDisplay: false
        )
        let spotlightOverlay = AutoFollowWindowCandidate(
            windowId: 7008,
            pid: 506,
            appName: "Spotlight",
            bundleId: "com.apple.Spotlight",
            bounds: CGRect(x: 300, y: 200, width: 680, height: 440),
            isOnVirtualDisplay: false
        )

        let selected = HostSessionController.selectAutoFollowWindowIds(
            candidates: [
                existingWin,
                alreadyOnVirtual,
                tinyPopupNarrow,
                tinyPopupShort,
                velaHostByPid,
                velaHostByBundle,
                velaHostByName,
                spotlightOverlay,
                newChrome,
                newChrome, // duplicate windowId must be deduplicated
            ],
            knownWindowIds: [7001],
            isVirtualDisplayActive: true,
            remoteInputAgeSec: 0.5,
            localPhysicalHidIdleSec: 5.0,
            hostPid: 9999
        )
        XCTAssertEqual(selected, [6001])

        // 5. Verify virtual display active check helper invariants
        let mainId: CGDirectDisplayID = 1
        let virtualId: CGDirectDisplayID = 2
        let validBounds = CGRect(x: 1920, y: 0, width: 1200, height: 800)
        XCTAssertFalse(HostSessionController.isVirtualDisplayActive(displayID: nil, mainDisplayID: mainId, bounds: validBounds))
        XCTAssertFalse(HostSessionController.isVirtualDisplayActive(displayID: mainId, mainDisplayID: mainId, bounds: validBounds))
        XCTAssertFalse(HostSessionController.isVirtualDisplayActive(displayID: virtualId, mainDisplayID: mainId, bounds: .zero))
        XCTAssertTrue(HostSessionController.isVirtualDisplayActive(displayID: virtualId, mainDisplayID: mainId, bounds: validBounds))

        // 6. Verify allowedPids restricts auto-follow strictly to active/just-launched PIDs
        let backgroundApp = AutoFollowWindowCandidate(
            windowId: 8001,
            pid: 888,
            appName: "BackgroundHelper",
            bundleId: "com.example.bg",
            bounds: CGRect(x: 100, y: 100, width: 800, height: 600),
            isOnVirtualDisplay: false
        )
        let activeAppWin = AutoFollowWindowCandidate(
            windowId: 8002,
            pid: 500,
            appName: "Google Chrome",
            bundleId: "com.google.Chrome",
            bounds: CGRect(x: 120, y: 120, width: 1000, height: 700),
            isOnVirtualDisplay: false
        )
        let pidRestricted = HostSessionController.selectAutoFollowWindowIds(
            candidates: [backgroundApp, activeAppWin],
            knownWindowIds: [],
            isVirtualDisplayActive: true,
            remoteInputAgeSec: 0.3,
            localPhysicalHidIdleSec: 3.0,
            hostPid: 9999,
            allowedPids: [500]
        )
        XCTAssertEqual(pidRestricted, [8002])
    }

    // MARK: - Wave 1 Regressions: Focus-Borrow, HID Gate, Terminal Paste, Audio PTS/Ring, Cursor Memo, Updater

    func testFocusBorrowMouseDownSnapshotAndConsumeLifecycle() {
        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 })
        XCTAssertNil(engine.consumeFocusBorrowSnapshot())

        let preClickCursor = CGPoint(x: 312.5, y: 488.0)
        engine.beginFocusBorrowSnapshot(cursorPosition: preClickCursor, previousApp: nil)

        // Mouse-up consumes the exact pre-click snapshot once and clears it.
        let consumed = engine.consumeFocusBorrowSnapshot()
        XCTAssertEqual(consumed?.cursorPosition, preClickCursor)
        XCTAssertNil(engine.consumeFocusBorrowSnapshot())

        // resetPressedButtons also clears any pending Focus-Borrow snapshot.
        engine.beginFocusBorrowSnapshot(cursorPosition: CGPoint(x: 10, y: 20), previousApp: nil)
        engine.resetPressedButtons()
        XCTAssertNil(engine.consumeFocusBorrowSnapshot())
    }

    func testHidGateEventTypesKeySpaceSwitchAndRejectedMouseUpSuppression() {
        // Verify all 8 physical HID event types are monitored
        let expected: Set<CGEventType> = [
            .keyDown,
            .mouseMoved,
            .leftMouseDown,
            .scrollWheel,
            .rightMouseDown,
            .otherMouseDown,
            .leftMouseDragged,
            .flagsChanged,
        ]
        XCTAssertEqual(Set(InputAndAXEngine.physicalHidEventTypes), expected)

        // Boundary check: any single active event (<1.5s) activates HID gate
        XCTAssertTrue(InputAndAXEngine.isHidActive(idleSamples: [10.0, 5.0, 1.49], thresholdSec: 1.5))
        XCTAssertFalse(InputAndAXEngine.isHidActive(idleSamples: [10.0, 5.0, 1.50], thresholdSec: 1.5))

        // Active physical HID blocks handleKey, switchSpace, and pointerButton down + matching mouse-up
        final class HidClock: @unchecked Sendable {
            private let lock = NSLock()
            var idleSec: TimeInterval = 0.2
            func read() -> TimeInterval { lock.withLock { idleSec } }
            func set(_ v: TimeInterval) { lock.withLock { idleSec = v } }
        }
        let clock = HidClock()
        let engine = InputAndAXEngine(hidIdleProvider: { clock.read() })
        let bounds = CGRect(x: 1920, y: 0, width: 1000, height: 800)

        XCTAssertTrue(engine.isMacPhysicalHidActive())
        XCTAssertFalse(engine.handleKey(macKeycode: 0, modifiers: 0, down: true))
        XCTAssertFalse(engine.handleKey(macKeycode: 0, modifiers: 0, down: false))
        XCTAssertFalse(engine.switchSpace(direction: 1, displayBounds: bounds))

        // Right mouse-down rejected while HID active; even if HID goes idle before mouse-up,
        // mouse-up MUST still return false so caller suppresses recordRemoteInput & editable probe!
        XCTAssertFalse(engine.handlePointerButton(xNorm: 0.5, yNorm: 0.5, button: .right, down: true, useCurrentPos: false, displayBounds: bounds, forceBorrow: false))
        clock.set(5.0)
        XCTAssertFalse(engine.handlePointerButton(xNorm: 0.5, yNorm: 0.5, button: .right, down: false, useCurrentPos: false, displayBounds: bounds, forceBorrow: false))
    }

    func testTerminalMultilinePasteRoutesToTransientClipboardWithoutEscapePrefixes() {
        let multiline = "git status\r\necho hello\rls -la"
        let termRoute = InputAndAXEngine.planTextInjection(
            text: multiline,
            bundleId: "com.apple.Terminal",
            bracketedPasteIfMultiline: true,
            canUseAX: false
        )
        XCTAssertEqual(termRoute, .transientClipboardPaste(text: "git status\necho hello\nls -la"))
        if case let .transientClipboardPaste(payload) = termRoute {
            XCTAssertFalse(payload.contains("\u{1B}[200~"))
            XCTAssertFalse(payload.contains("\u{1B}[201~"))
            XCTAssertFalse(payload.contains("\r"))
        } else {
            XCTFail("Expected .transientClipboardPaste for multiline terminal text")
        }

        // Single-line terminal input stays on Tier 2 CGEventUnicode (zero clipboard impact)
        let singleLineTerm = InputAndAXEngine.planTextInjection(
            text: "ls -la",
            bundleId: "com.mitchellh.ghostty",
            bracketedPasteIfMultiline: true,
            canUseAX: true
        )
        XCTAssertEqual(singleLineTerm, .cgEventUnicode(text: "ls -la"))

        // Native AppKit short text uses Tier 1 AXSelectedText
        let nativeRoute = InputAndAXEngine.planTextInjection(
            text: "你好世界",
            bundleId: "com.apple.Notes",
            bracketedPasteIfMultiline: true,
            canUseAX: true
        )
        XCTAssertEqual(nativeRoute, .axSelectedText(text: "你好世界"))

        // Clipboard restore guard verifies pb.changeCount == expectedChangeCount
        XCTAssertTrue(InputAndAXEngine.shouldRestoreClipboard(currentChangeCount: 42, expectedChangeCount: 42))
        XCTAssertFalse(InputAndAXEngine.shouldRestoreClipboard(currentChangeCount: 43, expectedChangeCount: 42))

        // Ordinary editor (non-terminal) multiline text with bracketedPasteIfMultiline=true:
        // must NEVER leak literal \x1b[200~ escape sequences; uses AX (when available) or CGEventUnicode (when <=100 UTF-16).
        let editorAxRoute = InputAndAXEngine.planTextInjection(
            text: "line 1\nline 2",
            bundleId: "com.apple.TextEdit",
            bracketedPasteIfMultiline: true,
            canUseAX: true
        )
        XCTAssertEqual(editorAxRoute, .axSelectedText(text: "line 1\nline 2"))
        if case let .axSelectedText(payload) = editorAxRoute {
            XCTAssertFalse(payload.contains("\u{1B}[200~"))
            XCTAssertFalse(payload.contains("\u{1B}[201~"))
        }

        // IDEs hosting integrated terminals (VS Code, Cursor, etc.) route multiline text safely via
        // TransientClipboard without literal \x1b[200~ escapes; non-IDE AX-excluded apps (Chrome) stay on CGEventUnicode.
        let vscodeShortMultiline = InputAndAXEngine.planTextInjection(
            text: "let a = 1\nlet b = 2",
            bundleId: "com.microsoft.VSCode",
            bracketedPasteIfMultiline: true,
            canUseAX: true
        )
        XCTAssertEqual(vscodeShortMultiline, .transientClipboardPaste(text: "let a = 1\nlet b = 2"))
        if case let .transientClipboardPaste(payload) = vscodeShortMultiline {
            XCTAssertFalse(payload.contains("\u{1B}[200~"))
            XCTAssertFalse(payload.contains("\u{1B}[201~"))
        }

        let chromeShortMultiline = InputAndAXEngine.planTextInjection(
            text: "let a = 1\nlet b = 2",
            bundleId: "com.google.Chrome",
            bracketedPasteIfMultiline: true,
            canUseAX: true
        )
        XCTAssertEqual(chromeShortMultiline, .cgEventUnicode(text: "let a = 1\nlet b = 2"))
        if case let .cgEventUnicode(payload) = chromeShortMultiline {
            XCTAssertFalse(payload.contains("\u{1B}[200~"))
            XCTAssertFalse(payload.contains("\u{1B}[201~"))
        }

        // Terminal with bracketedPasteIfMultiline=false stays on CGEventUnicode for short text
        let unbracketedTerm = InputAndAXEngine.planTextInjection(
            text: "echo a\necho b",
            bundleId: "com.googlecode.iterm2",
            bracketedPasteIfMultiline: false,
            canUseAX: false
        )
        XCTAssertEqual(unbracketedTerm, .cgEventUnicode(text: "echo a\necho b"))
    }

    func testInjectUnicodeTextRespectsHidGateClipboardPurityAndPostAxOwnership() {
        final class TestState: @unchecked Sendable {
            private let lock = NSLock()
            var idleSec: TimeInterval = 0.1
            var frontmostPid: pid_t = 4001
            var frontmostBundleId: String = "com.apple.Terminal"
            var focusedPid: pid_t = 4001
            var focusedBundleId: String = "com.apple.Terminal"
            var canUseAX: Bool = false
            var axInsertResult: Bool = false
            var axQueryCount: Int = 0
            var axInsertCalls: [String] = []
            var cgEventCalls: [(text: String, targetPid: pid_t)] = []
            var clipboardPasteCalls: [(text: String, targetPid: pid_t, forceBorrow: Bool, expectedPid: pid_t)] = []
            var onAxQuery: (@Sendable () -> Void)?
            var onAxInsert: (@Sendable () -> Void)?

            func readIdle() -> TimeInterval { lock.withLock { idleSec } }
            func setIdle(_ v: TimeInterval) { lock.withLock { idleSec = v } }
            func readFrontmost() -> (pid: pid_t, bundleId: String) { lock.withLock { (frontmostPid, frontmostBundleId) } }
            func setFrontmost(pid: pid_t, bundleId: String) {
                lock.withLock {
                    frontmostPid = pid
                    frontmostBundleId = bundleId
                }
            }
            func configureAx(focusedPid: pid_t, focusedBundleId: String, canUseAX: Bool, axInsertResult: Bool) {
                lock.withLock {
                    self.focusedPid = focusedPid
                    self.focusedBundleId = focusedBundleId
                    self.canUseAX = canUseAX
                    self.axInsertResult = axInsertResult
                }
            }
            func setHooks(onAxQuery: (@Sendable () -> Void)? = nil, onAxInsert: (@Sendable () -> Void)? = nil) {
                lock.withLock {
                    self.onAxQuery = onAxQuery
                    self.onAxInsert = onAxInsert
                }
            }
            func snapshotCounts() -> (axQuery: Int, axInsert: Int, cgEvent: Int, clipboard: Int) {
                lock.withLock { (axQueryCount, axInsertCalls.count, cgEventCalls.count, clipboardPasteCalls.count) }
            }
            func resetCounts() {
                lock.withLock {
                    axQueryCount = 0
                    axInsertCalls.removeAll()
                    cgEventCalls.removeAll()
                    clipboardPasteCalls.removeAll()
                }
            }
            func runAxQuery() -> InputAndAXEngine.AXTextFocusSnapshot {
                let hook: (@Sendable () -> Void)? = lock.withLock {
                    axQueryCount += 1
                    return onAxQuery
                }
                hook?()
                let (fPid, fBid, canAx) = lock.withLock { (focusedPid, focusedBundleId, canUseAX) }
                return InputAndAXEngine.AXTextFocusSnapshot(
                    focusedPid: fPid,
                    focusedBundleId: fBid,
                    canUseAX: canAx,
                    tryAXInsert: { [weak self] payload in
                        guard let self else { return false }
                        let (insertHook, ok): ((@Sendable () -> Void)?, Bool) = self.lock.withLock {
                            self.axInsertCalls.append(payload)
                            return (self.onAxInsert, self.axInsertResult)
                        }
                        insertHook?()
                        return ok
                    }
                )
            }
            func recordCGEvent(_ text: String, _ targetPid: pid_t) {
                lock.withLock { cgEventCalls.append((text, targetPid)) }
            }
            func recordClipboard(_ text: String, _ targetPid: pid_t, _ forceBorrow: Bool, _ expectedPid: pid_t) {
                lock.withLock { clipboardPasteCalls.append((text, targetPid, forceBorrow, expectedPid)) }
            }
        }

        let state = TestState()
        let deps = InputAndAXEngine.TextInjectionDependencies(
            frontmostApp: { state.readFrontmost() },
            queryFocusedAX: { state.runAxQuery() },
            dispatchCGEventUnicode: { text, pid in
                state.recordCGEvent(text, pid)
                return true
            },
            dispatchTransientClipboardPaste: { text, pid, force, expPid in
                state.recordClipboard(text, pid, force, expPid)
                return .injected(.transientClipboardPaste(text: text))
            }
        )
        let engine = InputAndAXEngine(hidIdleProvider: { state.readIdle() }, textInjectionDeps: deps)

        // 1. Empty text is ignored without notifying FocusRequiredNotice
        let emptyRes = engine.injectUnicodeText("", bracketedPasteIfMultiline: true)
        XCTAssertEqual(emptyRes, .ignoredEmpty)
        XCTAssertFalse(emptyRes.didInject)
        XCTAssertFalse(emptyRes.shouldNotifyFocusRequired)

        // 2. Active Mac physical HID (<1.5s) with forceBorrow=false blocks immediately:
        //    zero AX queries, zero CGEvent, zero clipboard mutation, never queued for later replay.
        state.setIdle(0.2)
        let blockedRes = engine.injectUnicodeText("echo secret\nls -la", bracketedPasteIfMultiline: true, forceBorrow: false)
        XCTAssertEqual(blockedRes, .blockedByLocalHid)
        XCTAssertFalse(blockedRes.didInject)
        XCTAssertTrue(blockedRes.shouldNotifyFocusRequired)
        XCTAssertEqual(state.snapshotCounts().axQuery, 0)
        XCTAssertEqual(state.snapshotCounts().cgEvent, 0)
        XCTAssertEqual(state.snapshotCounts().clipboard, 0)

        // 2b. Verify ZERO mutation to REAL NSPasteboard.general when blocked (even for >100-char Tier 3 payload)
        let realHidBlockedEngine = InputAndAXEngine(hidIdleProvider: { 0.05 })
        let pbBefore = NSPasteboard.general.changeCount
        let bulkPayload = String(repeating: "你好世界\n", count: 40)
        let realBlocked = realHidBlockedEngine.injectUnicodeText(bulkPayload, bracketedPasteIfMultiline: true, forceBorrow: false)
        XCTAssertEqual(realBlocked, .blockedByLocalHid)
        XCTAssertEqual(NSPasteboard.general.changeCount, pbBefore, "Blocked TextCommit must never touch NSPasteboard.general")

        // 3. forceBorrow=true overrides active HID gate cleanly
        let forcedRes = engine.injectUnicodeText("git status\r\ngit diff", bracketedPasteIfMultiline: true, forceBorrow: true)
        XCTAssertEqual(forcedRes, .injected(.transientClipboardPaste(text: "git status\ngit diff")))
        XCTAssertTrue(forcedRes.didInject)
        XCTAssertFalse(forcedRes.shouldNotifyFocusRequired)
        XCTAssertEqual(state.snapshotCounts().clipboard, 1)

        // 4. HID idle (>=1.5s) allows injection (Tier 2 CGEventUnicode for single-line terminal)
        state.resetCounts()
        state.setIdle(2.0)
        let idleRes = engine.injectUnicodeText("ls -la", bracketedPasteIfMultiline: true, forceBorrow: false)
        XCTAssertEqual(idleRes, .injected(.cgEventUnicode(text: "ls -la")))
        XCTAssertTrue(idleRes.didInject)
        XCTAssertEqual(state.snapshotCounts().cgEvent, 1)
        XCTAssertEqual(state.snapshotCounts().clipboard, 0)

        // 5. Post-AX-wait HID re-check aborts fallback injection if Mac user starts typing during AX query!
        state.resetCounts()
        state.setIdle(3.0)
        state.setFrontmost(pid: 5001, bundleId: "com.apple.Terminal")
        state.configureAx(focusedPid: 5001, focusedBundleId: "com.apple.Terminal", canUseAX: false, axInsertResult: false)
        state.setHooks(onAxQuery: { state.setIdle(0.1) })
        let postAxHidAbort = engine.injectUnicodeText("rm -rf /tmp/test\necho done", bracketedPasteIfMultiline: true, forceBorrow: false)
        XCTAssertEqual(postAxHidAbort, .blockedByLocalHid)
        XCTAssertFalse(postAxHidAbort.didInject)
        XCTAssertTrue(postAxHidAbort.shouldNotifyFocusRequired)
        XCTAssertEqual(state.snapshotCounts().axQuery, 1)
        XCTAssertEqual(state.snapshotCounts().cgEvent, 0)
        XCTAssertEqual(state.snapshotCounts().clipboard, 0)

        // 6. Post-AX-set-failure HID re-check aborts Tier 2/3 fallback when AXSelectedText fails after HID becomes active
        state.resetCounts()
        state.setIdle(3.0)
        state.setFrontmost(pid: 6001, bundleId: "com.apple.Notes")
        state.configureAx(focusedPid: 6001, focusedBundleId: "com.apple.Notes", canUseAX: true, axInsertResult: false)
        state.setHooks(onAxInsert: { state.setIdle(0.05) })
        let postAxFailAbort = engine.injectUnicodeText("你好世界", bracketedPasteIfMultiline: true, forceBorrow: false)
        XCTAssertEqual(postAxFailAbort, .blockedByLocalHid)
        XCTAssertEqual(state.snapshotCounts().axInsert, 1)
        XCTAssertEqual(state.snapshotCounts().cgEvent, 0)
        XCTAssertEqual(state.snapshotCounts().clipboard, 0)

        // 7. Target ownership verification aborts injection when frontmost app changes during AX wait
        state.resetCounts()
        state.setIdle(3.0)
        state.setFrontmost(pid: 7001, bundleId: "com.apple.Terminal")
        state.configureAx(focusedPid: 7001, focusedBundleId: "com.apple.Terminal", canUseAX: false, axInsertResult: false)
        state.setHooks(onAxQuery: { state.setFrontmost(pid: 7002, bundleId: "com.apple.Safari") })
        let focusChangedAbort = engine.injectUnicodeText("whoami", bracketedPasteIfMultiline: true, forceBorrow: false)
        XCTAssertEqual(focusChangedAbort, .abortedFocusChanged)
        XCTAssertFalse(focusChangedAbort.didInject)
        XCTAssertTrue(focusChangedAbort.shouldNotifyFocusRequired)
        XCTAssertEqual(state.snapshotCounts().cgEvent, 0)
        XCTAssertEqual(state.snapshotCounts().clipboard, 0)

        // Pure ownership helper boundary checks
        XCTAssertTrue(InputAndAXEngine.isTargetOwnershipPreserved(initialFrontmostPid: 100, currentFrontmostPid: 100))
        XCTAssertFalse(InputAndAXEngine.isTargetOwnershipPreserved(initialFrontmostPid: 100, currentFrontmostPid: 200))
        XCTAssertFalse(InputAndAXEngine.isTargetOwnershipPreserved(initialFrontmostPid: 100, currentFrontmostPid: 0))
        XCTAssertTrue(InputAndAXEngine.isTargetOwnershipPreserved(initialFrontmostPid: 0, currentFrontmostPid: 200))
    }

    func testStylusProximityAndScrollPhaseMappingAndPingLatency() {
        // Stylus approach -> steady -> eraser flip -> lift
        let enterPen = InputAndAXEngine.stylusProximityTransition(wasInProximity: false, wasEraser: false, flags: VelaStylusFlags.hover)
        XCTAssertTrue(enterPen.emitEnter)
        XCTAssertEqual(enterPen.enterPointerType, 1)
        XCTAssertFalse(enterPen.emitExitFirst)
        XCTAssertFalse(enterPen.emitExitAfter)
        XCTAssertTrue(enterPen.nowInProximity)

        let steadyDown = InputAndAXEngine.stylusProximityTransition(wasInProximity: true, wasEraser: false, flags: VelaStylusFlags.down)
        XCTAssertFalse(steadyDown.emitEnter)
        XCTAssertFalse(steadyDown.emitExitFirst)
        XCTAssertFalse(steadyDown.emitExitAfter)

        let flipEraser = InputAndAXEngine.stylusProximityTransition(wasInProximity: true, wasEraser: false, flags: VelaStylusFlags.down | VelaStylusFlags.eraser)
        XCTAssertTrue(flipEraser.emitExitFirst)
        XCTAssertEqual(flipEraser.exitPointerType, 1)
        XCTAssertTrue(flipEraser.emitEnter)
        XCTAssertEqual(flipEraser.enterPointerType, 3)
        XCTAssertTrue(flipEraser.nowIsEraser)

        let lift = InputAndAXEngine.stylusProximityTransition(wasInProximity: true, wasEraser: true, flags: 0)
        XCTAssertTrue(lift.emitExitAfter)
        XCTAssertEqual(lift.exitPointerType, 3)
        XCTAssertFalse(lift.nowInProximity)

        // Scroll phase mapping + FastInput flag decoding
        XCTAssertEqual(VelaScrollPhase.fromFastInputFlag(3), .began)
        XCTAssertEqual(VelaScrollPhase.fromFastInputFlag(0), .changed)
        XCTAssertEqual(VelaScrollPhase.fromFastInputFlag(2), .ended)
        XCTAssertEqual(VelaScrollPhase.fromFastInputFlag(1), .momentum)

        let began = InputAndAXEngine.scrollPhaseFields(for: .began, wasMomentum: false)
        XCTAssertEqual(began.scrollPhase, Int64(CGScrollPhase.began.rawValue))
        XCTAssertEqual(began.momentumPhase, Int64(CGMomentumScrollPhase.none.rawValue))
        XCTAssertFalse(began.nowMomentum)

        let momBegin = InputAndAXEngine.scrollPhaseFields(for: .momentum, wasMomentum: false)
        XCTAssertEqual(momBegin.momentumPhase, Int64(CGMomentumScrollPhase.begin.rawValue))
        XCTAssertTrue(momBegin.nowMomentum)

        let momCont = InputAndAXEngine.scrollPhaseFields(for: .momentum, wasMomentum: true)
        XCTAssertEqual(momCont.momentumPhase, Int64(CGMomentumScrollPhase.continuous.rawValue))

        let momEnd = InputAndAXEngine.scrollPhaseFields(for: .ended, wasMomentum: true)
        XCTAssertEqual(momEnd.momentumPhase, Int64(CGMomentumScrollPhase.end.rawValue))
        XCTAssertFalse(momEnd.nowMomentum)

        // Ping processing microsecond computation
        XCTAssertEqual(HostSessionController.computePingProcessingUs(arrivedNs: 1_000_000, respondedNs: 1_250_000), 250)
        XCTAssertEqual(HostSessionController.computePingProcessingUs(arrivedNs: 1_000_000, respondedNs: 1_000_200), 1)
    }

    func testScrollEventSpecDistinguishesDiscreteMouseWheelAndContinuousTrackpad() {
        // 1. Discrete physical mouse wheel (orphan `.changed` without `.began`):
        //    must emit `isContinuous = false, scrollPhase = 0, momentumPhase = 0` so Chrome/Electron
        //    process the scroll natively rather than rejecting an orphan gesture phase.
        let discreteVert = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 0.0,
            dy: -30.0,
            wasGestureActive: false,
            wasMomentum: false
        )
        XCTAssertFalse(discreteVert.isContinuous)
        XCTAssertEqual(discreteVert.scrollPhase, 0)
        XCTAssertEqual(discreteVert.momentumPhase, 0)
        XCTAssertEqual(discreteVert.wheelCount, 1)
        XCTAssertEqual(discreteVert.wheel1, -30)
        XCTAssertEqual(discreteVert.wheel2, 0)
        XCTAssertFalse(discreteVert.nowGestureActive)
        XCTAssertFalse(discreteVert.nowMomentum)

        // Small non-zero discrete delta must never round away to zero; horizontal adds 2nd wheel axis.
        let discreteDiag = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 0.3,
            dy: -0.25,
            wasGestureActive: false,
            wasMomentum: false
        )
        XCTAssertFalse(discreteDiag.isContinuous)
        XCTAssertEqual(discreteDiag.wheelCount, 2)
        XCTAssertEqual(discreteDiag.wheel1, -1)
        XCTAssertEqual(discreteDiag.wheel2, 1)

        // Verify real CoreGraphics -> NSEvent roundtrip matches a physical discrete mouse wheel.
        if let cg = CGEvent(
            scrollWheelEvent2Source: nil,
            units: .pixel,
            wheelCount: discreteVert.wheelCount,
            wheel1: discreteVert.wheel1,
            wheel2: discreteVert.wheel2,
            wheel3: 0
        ) {
            cg.setIntegerValueField(.scrollWheelEventIsContinuous, value: discreteVert.isContinuous ? 1 : 0)
            cg.setIntegerValueField(.scrollWheelEventScrollPhase, value: discreteVert.scrollPhase)
            cg.setIntegerValueField(.scrollWheelEventMomentumPhase, value: discreteVert.momentumPhase)
            let ns = NSEvent(cgEvent: cg)
            XCTAssertNotNil(ns)
            XCTAssertEqual(ns?.hasPreciseScrollingDeltas, false)
            XCTAssertEqual(ns?.phase, [])
            XCTAssertEqual(ns?.momentumPhase, [])
            XCTAssertLessThan(ns?.scrollingDeltaY ?? 0, 0)
        }

        // 2. Continuous trackpad / two-finger touch gesture lifecycle:
        //    began -> changed -> ended -> momentum(begin) -> momentum(continuous) -> ended(momentumEnd).
        let began = InputAndAXEngine.scrollEventSpec(
            for: .began,
            dx: 0.0,
            dy: -4.0,
            wasGestureActive: false,
            wasMomentum: false
        )
        XCTAssertTrue(began.isContinuous)
        XCTAssertEqual(began.scrollPhase, Int64(CGScrollPhase.began.rawValue))
        XCTAssertTrue(began.nowGestureActive)
        XCTAssertFalse(began.nowMomentum)

        let changed = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 2.0,
            dy: -8.0,
            wasGestureActive: began.nowGestureActive,
            wasMomentum: began.nowMomentum
        )
        XCTAssertTrue(changed.isContinuous)
        XCTAssertEqual(changed.scrollPhase, Int64(CGScrollPhase.changed.rawValue))
        XCTAssertEqual(changed.wheelCount, 2)
        XCTAssertTrue(changed.nowGestureActive)

        let ended = InputAndAXEngine.scrollEventSpec(
            for: .ended,
            dx: 0.0,
            dy: 0.0,
            wasGestureActive: changed.nowGestureActive,
            wasMomentum: changed.nowMomentum
        )
        XCTAssertTrue(ended.isContinuous)
        XCTAssertEqual(ended.scrollPhase, Int64(CGScrollPhase.ended.rawValue))
        XCTAssertFalse(ended.nowGestureActive)

        let momBegin = InputAndAXEngine.scrollEventSpec(
            for: .momentum,
            dx: 0.0,
            dy: -6.0,
            wasGestureActive: ended.nowGestureActive,
            wasMomentum: ended.nowMomentum
        )
        XCTAssertTrue(momBegin.isContinuous)
        XCTAssertEqual(momBegin.scrollPhase, 0)
        XCTAssertEqual(momBegin.momentumPhase, Int64(CGMomentumScrollPhase.begin.rawValue))
        XCTAssertTrue(momBegin.nowMomentum)

        let momCont = InputAndAXEngine.scrollEventSpec(
            for: .momentum,
            dx: 0.0,
            dy: -3.0,
            wasGestureActive: momBegin.nowGestureActive,
            wasMomentum: momBegin.nowMomentum
        )
        XCTAssertEqual(momCont.momentumPhase, Int64(CGMomentumScrollPhase.continuous.rawValue))

        let momEnd = InputAndAXEngine.scrollEventSpec(
            for: .ended,
            dx: 0.0,
            dy: 0.0,
            wasGestureActive: momCont.nowGestureActive,
            wasMomentum: momCont.nowMomentum
        )
        XCTAssertTrue(momEnd.isContinuous)
        XCTAssertEqual(momEnd.momentumPhase, Int64(CGMomentumScrollPhase.end.rawValue))
        XCTAssertFalse(momEnd.nowMomentum)

        // Subsequent discrete mouse wheel immediately reverts cleanly to discrete mode.
        let afterDiscrete = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 0.0,
            dy: 30.0,
            wasGestureActive: momEnd.nowGestureActive,
            wasMomentum: momEnd.nowMomentum
        )
        XCTAssertFalse(afterDiscrete.isContinuous)
        XCTAssertEqual(afterDiscrete.scrollPhase, 0)
        XCTAssertEqual(afterDiscrete.wheel1, 30)
    }

    func testAudioCaptureEncoderPtsDriftResetOnSilenceGapAndRingWraparound() {
        final class PtsSink: @unchecked Sendable {
            private let lock = NSLock()
            private var ptsList: [(ptsUs: UInt64, numFrames: Int)] = []
            func append(_ pts: UInt64, _ frames: Int) { lock.withLock { ptsList.append((pts, frames)) } }
            var values: [(ptsUs: UInt64, numFrames: Int)] { lock.withLock { ptsList } }
        }

        let sink = PtsSink()
        let encoder = AudioCaptureEncoder { ptsUs, _, _, _, numFrames in
            sink.append(ptsUs, numFrames)
        }

        // Feed 25 consecutive 512-frame chunks (direct PCM submission emits each chunk immediately without drift).
        let chunkFrames = 512
        let chunkFloats = [Float](repeating: 0.1, count: chunkFrames * 2)
        var cursorFrames: UInt64 = 0
        for _ in 0..<25 {
            let ptsUs = 1_000_000 + (cursorFrames * 1_000_000) / 48_000
            encoder.processInterleavedFloat32(samples: chunkFloats, ptsUs: ptsUs)
            cursorFrames += UInt64(chunkFrames)
        }

        let preGap = sink.values
        XCTAssertEqual(preGap.count, 25)
        for i in 1..<preGap.count {
            let delta = Int64(preGap[i].ptsUs) - Int64(preGap[i - 1].ptsUs)
            XCTAssertTrue(abs(delta - 10_667) <= 5, "Expected ~10.67ms PTS step without drift, got \(delta)us")
            XCTAssertEqual(preGap[i].numFrames, chunkFrames)
        }

        // Now inject a >250ms silence gap: encoder must re-anchor cleanly to 5_000_000us.
        let postGapPts: UInt64 = 5_000_000
        let fullPacketFloats = [Float](repeating: 0.2, count: AudioCaptureEncoder.framesPerPacket * 2)
        encoder.processInterleavedFloat32(samples: fullPacketFloats, ptsUs: postGapPts)

        let allPts = sink.values
        XCTAssertEqual(allPts.count, preGap.count + 1)
        XCTAssertEqual(allPts.last?.ptsUs, postGapPts)
        XCTAssertEqual(allPts.last?.numFrames, AudioCaptureEncoder.framesPerPacket)
    }

    @MainActor
    func testCursorOverlayTrackerShapeMemoizerEliminatesIdlePngCompression() throws {
        func makeSolidImage(size: CGFloat, color: NSColor) -> NSImage {
            let img = NSImage(size: NSSize(width: size, height: size))
            img.lockFocus()
            color.setFill()
            NSBezierPath(rect: NSRect(x: 0, y: 0, width: size, height: size)).fill()
            img.unlockFocus()
            return img
        }

        let imgA1 = makeSolidImage(size: 24, color: .white)
        let imgA2 = makeSolidImage(size: 24, color: .white) // Distinct object, identical pixels
        let imgB = makeSolidImage(size: 32, color: .black)
        let imgSameSizeDiffColor = makeSolidImage(size: 24, color: .systemRed)

        let cursorA1 = NSCursor(image: imgA1, hotSpot: NSPoint(x: 2, y: 2))
        let cursorA2 = NSCursor(image: imgA2, hotSpot: NSPoint(x: 2, y: 2))
        let cursorB = NSCursor(image: imgB, hotSpot: NSPoint(x: 8, y: 8))
        let cursorRed = NSCursor(image: imgSameSizeDiffColor, hotSpot: NSPoint(x: 2, y: 2))
        let memoizer = CursorShapeMemoizer()

        let first = try XCTUnwrap(memoizer.shape(forSeed: 100) { cursorA1 })
        XCTAssertEqual(memoizer.cursorFetchCount, 1)
        XCTAssertEqual(memoizer.rasterizeCount, 1)

        // 30 repeated idle polls on the same CGSCurrentCursorSeed() MUST incur 0 cursor fetches & 0 PNG encodes!
        for _ in 0..<30 {
            let hit = try XCTUnwrap(memoizer.shape(forSeed: 100) {
                XCTFail("Idle poll with unchanged seed must never fetch NSCursor.currentSystem")
                return cursorA2
            })
            XCTAssertEqual(hit, first)
        }
        XCTAssertEqual(memoizer.cursorFetchCount, 1)
        XCTAssertEqual(memoizer.rasterizeCount, 1)

        // Switching seed to cursorB rasterizes once
        let second = try XCTUnwrap(memoizer.shape(forSeed: 101) { cursorB })
        XCTAssertNotEqual(second.shapeHash, first.shapeHash)
        XCTAssertEqual(memoizer.cursorFetchCount, 2)
        XCTAssertEqual(memoizer.rasterizeCount, 2)

        // New seed returning a fresh NSCursor wrapper with identical pixels to cursorA hits bitmap-content cache (0 PNG encode)
        let backToA = try XCTUnwrap(memoizer.shape(forSeed: 102) { cursorA2 })
        XCTAssertEqual(backToA, first)
        XCTAssertEqual(memoizer.cursorFetchCount, 3)
        XCTAssertEqual(memoizer.rasterizeCount, 2)

        // Same size (24x24) & hotspot (2,2) but different bitmap content MUST rasterize cleanly (zero collision)
        let redSnap = try XCTUnwrap(memoizer.shape(forSeed: 103) { cursorRed })
        XCTAssertNotEqual(redSnap.shapeHash, first.shapeHash)
        XCTAssertEqual(memoizer.cursorFetchCount, 4)
        XCTAssertEqual(memoizer.rasterizeCount, 3)
    }

    func testStylusHidGateDoesNotMutateStateOnBlockedEntryAndStillReleasesActiveStroke() {
        final class HidClock: @unchecked Sendable {
            private let lock = NSLock()
            var idleSec: TimeInterval = 0.1
            func read() -> TimeInterval { lock.withLock { idleSec } }
            func set(_ v: TimeInterval) { lock.withLock { idleSec = v } }
        }

        let clock = HidClock()
        let engine = InputAndAXEngine(hidIdleProvider: { clock.read() })
        let bounds = CGRect(x: 1920, y: 0, width: 1000, height: 800)

        // 1. Approaching/touching while physical HID is active MUST be blocked without mutating internal stylus state
        XCTAssertFalse(engine.handleStylus(xNorm: 0.5, yNorm: 0.5, pressure: 0.0, tiltX: 0, tiltY: 0, flags: VelaStylusFlags.hover, displayBounds: bounds))
        XCTAssertFalse(engine.handleStylus(xNorm: 0.5, yNorm: 0.5, pressure: 0.8, tiltX: 0, tiltY: 0, flags: VelaStylusFlags.down, displayBounds: bounds))
        let blockedState = engine.stylusDebugState
        XCTAssertFalse(blockedState.down)
        XCTAssertFalse(blockedState.inProximity)

        // 2. Once physical HID idles, pen-down succeeds cleanly and enters proximity + contact
        clock.set(3.0)
        XCTAssertTrue(engine.handleStylus(xNorm: 0.5, yNorm: 0.5, pressure: 0.7, tiltX: 0.1, tiltY: -0.1, flags: VelaStylusFlags.down, displayBounds: bounds))
        let activeState = engine.stylusDebugState
        XCTAssertTrue(activeState.down)
        XCTAssertTrue(activeState.inProximity)

        // 3. If physical HID becomes active mid-stroke, further drag is blocked,
        //    but lifting the stylus MUST still release contact & exit proximity (preventing stuck drag)!
        clock.set(0.1)
        XCTAssertFalse(engine.handleStylus(xNorm: 0.6, yNorm: 0.6, pressure: 0.7, tiltX: 0.1, tiltY: -0.1, flags: VelaStylusFlags.down, displayBounds: bounds))
        XCTAssertTrue(engine.stylusDebugState.down)

        XCTAssertTrue(engine.handleStylus(xNorm: 0.6, yNorm: 0.6, pressure: 0.0, tiltX: 0, tiltY: 0, flags: 0, displayBounds: bounds))
        let releasedState = engine.stylusDebugState
        XCTAssertFalse(releasedState.down)
        XCTAssertFalse(releasedState.inProximity)
    }

    func testForceBorrowMouseUpNeverSuppressedByPriorRejectedMouseDown() {
        let engine = InputAndAXEngine(hidIdleProvider: { 0.1 }) // Physical HID active
        let bounds = CGRect(x: 1920, y: 0, width: 1000, height: 800)

        // Simulate a prior rejected right mouse-down whose mouse-up was lost
        XCTAssertFalse(engine.handlePointerButton(xNorm: 0.4, yNorm: 0.4, button: .right, down: true, useCurrentPos: false, displayBounds: bounds, forceBorrow: false))

        // Now confirmFocusBorrow fires forceBorrow down + up for the same button: BOTH must succeed,
        // and the Focus-Borrow snapshot captured on down must be consumed on up!
        // Multi-click clickState computation (down + matching up, double/triple click & distance/timeout reset)
        XCTAssertEqual(
            InputAndAXEngine.computeNextClickState(
                previousUptime: 0,
                previousPoint: .zero,
                previousButton: nil,
                previousCount: 1,
                currentUptime: 10.0,
                currentPoint: CGPoint(x: 100, y: 100),
                button: .left
            ),
            1
        )
        XCTAssertEqual(
            InputAndAXEngine.computeNextClickState(
                previousUptime: 10.0,
                previousPoint: CGPoint(x: 100, y: 100),
                previousButton: .left,
                previousCount: 1,
                currentUptime: 10.2,
                currentPoint: CGPoint(x: 102, y: 101),
                button: .left
            ),
            2
        )
        XCTAssertEqual(
            InputAndAXEngine.computeNextClickState(
                previousUptime: 10.2,
                previousPoint: CGPoint(x: 102, y: 101),
                previousButton: .left,
                previousCount: 2,
                currentUptime: 10.4,
                currentPoint: CGPoint(x: 102, y: 101),
                button: .left
            ),
            3
        )
        XCTAssertEqual(
            InputAndAXEngine.computeNextClickState(
                previousUptime: 10.4,
                previousPoint: CGPoint(x: 102, y: 101),
                previousButton: .left,
                previousCount: 3,
                currentUptime: 11.2,
                currentPoint: CGPoint(x: 102, y: 101),
                button: .left
            ),
            1
        )
        XCTAssertEqual(
            InputAndAXEngine.computeNextClickState(
                previousUptime: 10.4,
                previousPoint: CGPoint(x: 102, y: 101),
                previousButton: .left,
                previousCount: 1,
                currentUptime: 10.5,
                currentPoint: CGPoint(x: 130, y: 101),
                button: .left
            ),
            1
        )

        XCTAssertTrue(engine.handlePointerButton(xNorm: 0.4, yNorm: 0.4, button: .right, down: true, useCurrentPos: false, displayBounds: bounds, forceBorrow: true))
        XCTAssertTrue(engine.handlePointerButton(xNorm: 0.4, yNorm: 0.4, button: .right, down: false, useCurrentPos: false, displayBounds: bounds, forceBorrow: true))
        XCTAssertNil(engine.consumeFocusBorrowSnapshot())
    }

    func testHostSessionControllerStopIsIdempotentAndFlushesQueuesCleanly() {
        let controller = HostSessionController()
        controller.stop()
        controller.stop()
        controller.inputEngine.returnAllPulledWindows(synchronous: true)
    }

    func testVirtualDisplayAspectAccurateSizeInMillimeters() {
        let phonePortrait = VirtualDisplayManager.computeSizeInMillimeters(
            logicalLong: 1200,
            logicalShort: 540,
            scale: 2,
            portrait: true
        )
        XCTAssertLessThan(phonePortrait.width, phonePortrait.height)
        XCTAssertEqual(phonePortrait.width / phonePortrait.height, 540.0 / 1200.0, accuracy: 0.001)

        let tabletLandscape = VirtualDisplayManager.computeSizeInMillimeters(
            logicalLong: 1400,
            logicalShort: 900,
            scale: 2,
            portrait: false
        )
        XCTAssertGreaterThan(tabletLandscape.width, tabletLandscape.height)
        XCTAssertEqual(tabletLandscape.width / tabletLandscape.height, 1400.0 / 900.0, accuracy: 0.001)
    }

    func testVelaUpdaterHostAllowlistDefaultVersionAndBundleBuildVerification() throws {
        XCTAssertEqual(VelaUpdater.defaultVersion, "0.9.0")

        // Strict GitHub host allowlist
        XCTAssertTrue(VelaUpdater.isAllowedDownloadURL(URL(string: "https://github.com/Surfire/Vela/releases/download/v0.4.0/Vela.zip")!))
        XCTAssertTrue(VelaUpdater.isAllowedDownloadURL(URL(string: "https://objects.githubusercontent.com/github-production-release-asset/Vela.zip")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "https://evil.example.com/Vela.zip")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "https://github.com.evil.com/Vela.zip")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "http://github.com/Surfire/Vela/releases/download/v0.4.0/Vela.zip")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "https://user:pass@github.com/Surfire/Vela/Vela.zip")!))

        // Untrusted manifest URL must throw in parseAndCompareManifest
        let validSha = String(repeating: "ab", count: 32)
        let untrustedJSON = """
        {
          "version": "0.5.0",
          "build": "5",
          "url": "https://cdn.untrusted.invalid/Vela-0.5.0.zip",
          "sha256": "\(validSha)",
          "notes": "evil"
        }
        """
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(
                Data(untrustedJSON.utf8),
                channel: .stable,
                currentVersion: "0.3.0",
                currentBuild: "3"
            )
        )

        // verifyBundlePlist enforces BOTH CFBundleShortVersionString == release.version AND CFBundleVersion == release.build
        let release = VelaReleaseManifest(
            version: "0.5.0",
            build: "42",
            url: URL(string: "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.zip")!,
            sha256: validSha,
            notes: ""
        )
        XCTAssertNoThrow(
            try VelaUpdater.verifyBundlePlist(
                ["CFBundleShortVersionString": "0.5.0", "CFBundleVersion": "42"],
                matches: release
            )
        )
        XCTAssertThrowsError(
            try VelaUpdater.verifyBundlePlist(
                ["CFBundleShortVersionString": "0.5.0", "CFBundleVersion": "41"],
                matches: release
            )
        )
        XCTAssertThrowsError(
            try VelaUpdater.verifyBundlePlist(
                ["CFBundleShortVersionString": "0.4.0", "CFBundleVersion": "42"],
                matches: release
            )
        )
    }

    func testVelaUpdaterLocalSignerRecognitionAndPinnedReleaseURLs() {
        XCTAssertEqual(VelaUpdater.bundleIdentifier, "app.vela.host")
        XCTAssertEqual(VelaUpdater.localSignerCommonName, "Vela Local Code Signing")

        // Local signer CN matching
        XCTAssertTrue(VelaUpdater.isLocalSignerCommonName("Vela Local Code Signing"))
        XCTAssertTrue(VelaUpdater.isLocalSignerCommonName("  Vela Local Code Signing \n"))
        XCTAssertFalse(VelaUpdater.isLocalSignerCommonName(nil))
        XCTAssertFalse(VelaUpdater.isLocalSignerCommonName(""))
        XCTAssertFalse(VelaUpdater.isLocalSignerCommonName("Developer ID Application: Example"))
        XCTAssertFalse(VelaUpdater.isLocalSignerCommonName("Lumen Local Code Signing"))

        // Community / local-signer in-place updates must be pinned to official Surfire/Vela releases
        XCTAssertTrue(
            VelaUpdater.isPinnedOfficialReleaseURL(
                URL(string: "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-macos-arm64.zip")!
            )
        )
        XCTAssertFalse(
            VelaUpdater.isPinnedOfficialReleaseURL(
                URL(string: "https://github.com/OtherOrg/Vela/releases/download/v0.5.0/Vela-macos-arm64.zip")!
            )
        )
        XCTAssertFalse(
            VelaUpdater.isPinnedOfficialReleaseURL(
                URL(string: "https://objects.githubusercontent.com/github-production-release-asset/Vela.zip")!
            )
        )
        XCTAssertFalse(
            VelaUpdater.isPinnedOfficialReleaseURL(
                URL(string: "http://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.zip")!
            )
        )

        // Non-.app path reports adHoc signing mode
        let nonAppURL = URL(fileURLWithPath: "/usr/bin/true")
        XCTAssertEqual(VelaUpdater.inspectSigningMode(at: nonAppURL), .adHoc)
    }

    func testVelaUpdaterCommunityBundleVerificationAndLocalSignerResignRoundtrip() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-signing-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        func makeMinimalBundle(name: String, version: String, build: String, signIdentity: String) throws -> URL {
            let appURL = tempDir.appendingPathComponent("\(name).app", isDirectory: true)
            let macosDir = appURL.appendingPathComponent("Contents/MacOS", isDirectory: true)
            try FileManager.default.createDirectory(at: macosDir, withIntermediateDirectories: true)
            let execURL = macosDir.appendingPathComponent("VelaHost")
            try FileManager.default.copyItem(at: URL(fileURLWithPath: "/usr/bin/true"), to: execURL)
            let plist = """
            <?xml version="1.0" encoding="UTF-8"?>
            <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
            <plist version="1.0">
            <dict>
                <key>CFBundleExecutable</key><string>VelaHost</string>
                <key>CFBundleIdentifier</key><string>app.vela.host</string>
                <key>CFBundlePackageType</key><string>APPL</string>
                <key>CFBundleShortVersionString</key><string>\(version)</string>
                <key>CFBundleVersion</key><string>\(build)</string>
            </dict>
            </plist>
            """
            try plist.write(
                to: appURL.appendingPathComponent("Contents/Info.plist"),
                atomically: true,
                encoding: .utf8
            )
            let signProc = Process()
            signProc.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
            signProc.arguments = [
                "--force",
                "--sign", signIdentity,
                "--timestamp=none",
                "--identifier", VelaUpdater.bundleIdentifier,
                appURL.path,
            ]
            signProc.standardInput = FileHandle.nullDevice
            signProc.standardOutput = FileHandle.nullDevice
            let errPipe = Pipe()
            signProc.standardError = errPipe
            try signProc.run()
            signProc.waitUntilExit()
            if signProc.terminationStatus != 0 {
                let err = String(data: errPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
                XCTFail("codesign failed for \(name) (\(signIdentity)): \(err)")
            }
            return appURL
        }

        let validSha = String(repeating: "cd", count: 32)
        let release = VelaReleaseManifest(
            version: "0.5.1",
            build: "6",
            url: URL(string: "https://github.com/Surfire/Vela/releases/download/v0.5.1/Vela-macos-arm64.zip")!,
            sha256: validSha,
            notes: "test"
        )

        // 1. Ad-hoc community bundle passes structural integrity + plist checks, reports .adHoc
        let candidateApp = try makeMinimalBundle(name: "Candidate", version: "0.5.1", build: "6", signIdentity: "-")
        XCTAssertEqual(VelaUpdater.inspectSigningMode(at: candidateApp), .adHoc)
        XCTAssertNoThrow(try VelaUpdater.verifyCommunityBundle(at: candidateApp, release: release))

        // Wrong bundle ID must be rejected
        XCTAssertThrowsError(
            try VelaUpdater.verifyCommunityBundle(at: candidateApp, expectedBundleId: "app.other.host", release: release)
        )

        // 2. When the local code-signing certificate is installed on this Mac, verify full local-signer
        //    re-signing and SecStaticCodeCheckValidity designated-requirement continuity across versions.
        let findProc = Process()
        findProc.executableURL = URL(fileURLWithPath: "/usr/bin/security")
        findProc.arguments = ["find-identity", "-p", "codesigning", "\(NSHomeDirectory())/Library/Keychains/login.keychain-db"]
        let outPipe = Pipe()
        findProc.standardOutput = outPipe
        findProc.standardError = FileHandle.nullDevice
        try findProc.run()
        findProc.waitUntilExit()
        let identitiesOutput = String(data: outPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""

        guard identitiesOutput.contains("\"\(VelaUpdater.localSignerCommonName)\"") else {
            return
        }

        let referenceApp = try makeMinimalBundle(
            name: "InstalledOld",
            version: "0.5.0",
            build: "5",
            signIdentity: VelaUpdater.localSignerCommonName
        )
        XCTAssertEqual(
            VelaUpdater.inspectSigningMode(at: referenceApp),
            .localSigner(VelaUpdater.localSignerCommonName)
        )

        // Before re-signing, the ad-hoc candidate MUST fail the installed app's designated requirement
        XCTAssertThrowsError(
            try VelaUpdater.verifyBundle(candidateApp, satisfiesDesignatedRequirementOf: referenceApp, release: release)
        )

        // After re-signing with the same local certificate, it MUST satisfy the exact designated requirement
        try VelaUpdater.resignWithLocalSigner(at: candidateApp, identity: VelaUpdater.localSignerCommonName)
        XCTAssertEqual(
            VelaUpdater.inspectSigningMode(at: candidateApp),
            .localSigner(VelaUpdater.localSignerCommonName)
        )
        XCTAssertNoThrow(
            try VelaUpdater.verifyBundle(candidateApp, satisfiesDesignatedRequirementOf: referenceApp, release: release)
        )
    }

    // MARK: - Wave 2 Modular Architecture: WorkspaceProfileStore, WindowOrchestrator, SessionTelemetry

    func testWorkspaceProfileStorePersistencePerDeviceIsolationPermissionsAndCorruptionRecovery() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-profiles-test-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let storeURL = tempDir.appendingPathComponent("workspace-profiles.json", isDirectory: false)

        // 1. Save distinct profiles for phone, foldable, and tablet
        let store = WorkspaceProfileStore(fileURL: storeURL)
        XCTAssertFalse(store.didRecoverFromCorruption)
        XCTAssertNil(store.profile(forClient: "Pixel 9 Pro"))

        store.saveProfile(
            forClient: "Pixel 9 Pro",
            displayPlacement: .corner,
            targetRefreshHz: 60,
            colorMode: .sdr8Bit420,
            preferredScale: 2,
            synchronous: true
        )
        store.saveProfile(
            forClient: "Xiaomi Pad 7 Ultra",
            displayPlacement: .right,
            targetRefreshHz: 120,
            colorMode: .hdr10Bit420,
            preferredScale: 2,
            synchronous: true
        )
        store.saveProfile(
            forClient: "Galaxy Z Fold 6",
            displayPlacement: .left,
            targetRefreshHz: 120,
            colorMode: .chroma444,
            preferredScale: 1,
            synchronous: true
        )

        // Verify strict 0o600 POSIX permissions on persisted profile store
        let attrs = try FileManager.default.attributesOfItem(atPath: storeURL.path)
        let perms = (attrs[.posixPermissions] as? NSNumber)?.intValue
        XCTAssertEqual(perms, 0o600)

        // 2. Reload from disk and verify exact per-device isolation + case/whitespace key normalization
        let reloaded = WorkspaceProfileStore(fileURL: storeURL)
        XCTAssertFalse(reloaded.didRecoverFromCorruption)

        let phone = try XCTUnwrap(reloaded.profile(forClient: "  pixel 9 PRO "))
        XCTAssertEqual(phone.resolvedPlacement, .corner)
        XCTAssertEqual(phone.targetRefreshHz, 60)
        XCTAssertEqual(phone.resolvedColorMode, .sdr8Bit420)
        XCTAssertEqual(phone.preferredScale, 2)

        let tablet = try XCTUnwrap(reloaded.profile(forClient: "Xiaomi Pad 7 Ultra"))
        XCTAssertEqual(tablet.resolvedPlacement, .right)
        XCTAssertEqual(tablet.targetRefreshHz, 120)
        XCTAssertEqual(tablet.resolvedColorMode, .hdr10Bit420)
        XCTAssertEqual(tablet.preferredScale, 2)

        let foldable = try XCTUnwrap(reloaded.profile(forClient: "Galaxy Z Fold 6"))
        XCTAssertEqual(foldable.resolvedPlacement, .left)
        XCTAssertEqual(foldable.targetRefreshHz, 120)
        XCTAssertEqual(foldable.resolvedColorMode, .chroma444)
        XCTAssertEqual(foldable.preferredScale, 1)

        // 3. Corruption recovery: write truncated garbage JSON, ensure store recovers without crash and saves cleanly
        try Data("{corrupt-json".utf8).write(to: storeURL, options: .atomic)
        let recovered = WorkspaceProfileStore(fileURL: storeURL)
        XCTAssertTrue(recovered.didRecoverFromCorruption)
        XCTAssertTrue(recovered.allProfiles().isEmpty)

        recovered.saveProfile(forClient: "Pixel 9 Pro", displayPlacement: .right, targetRefreshHz: 120, synchronous: true)
        let verifiedAfterRecovery = WorkspaceProfileStore(fileURL: storeURL)
        XCTAssertFalse(verifiedAfterRecovery.didRecoverFromCorruption)
        XCTAssertEqual(verifiedAfterRecovery.profile(forClient: "Pixel 9 Pro")?.resolvedPlacement, .right)
        XCTAssertEqual(verifiedAfterRecovery.profile(forClient: "Pixel 9 Pro")?.targetRefreshHz, 120)
    }

    func testWindowOrchestratorGenerationCancellationPidAutoFollowAndIconDedup() {
        // 1. Per-window generation token cancellation
        let tracker = WindowOperationGenerationTracker()
        let g1 = tracker.nextGeneration(for: 100)
        let gOther = tracker.nextGeneration(for: 200)
        XCTAssertTrue(tracker.isCurrent(g1, for: 100))
        XCTAssertTrue(tracker.isCurrent(gOther, for: 200))

        let g2 = tracker.nextGeneration(for: 100)
        XCTAssertFalse(tracker.isCurrent(g1, for: 100))
        XCTAssertTrue(tracker.isCurrent(g2, for: 100))
        XCTAssertTrue(tracker.isCurrent(gOther, for: 200))

        tracker.invalidate(windowId: 100)
        XCTAssertFalse(tracker.isCurrent(g2, for: 100))
        tracker.reset()
        XCTAssertFalse(tracker.isCurrent(gOther, for: 200))

        // 2. Stateful PID-correlated auto-follow & known-window deduplication
        let orchestrator = WindowOrchestrator()
        orchestrator.seedKnownWindows([1001])
        orchestrator.recordRemoteInput(at: 100.0)
        orchestrator.recordActivatedOrLaunchedPid(500)

        let bgCandidate = AutoFollowWindowCandidate(
            windowId: 2001,
            pid: 999,
            appName: "BackgroundApp",
            bundleId: "com.example.bg",
            bounds: CGRect(x: 0, y: 0, width: 900, height: 600),
            isOnVirtualDisplay: false
        )
        let launchedCandidate = AutoFollowWindowCandidate(
            windowId: 2002,
            pid: 500,
            appName: "Safari",
            bundleId: "com.apple.Safari",
            bounds: CGRect(x: 50, y: 50, width: 1000, height: 700),
            isOnVirtualDisplay: false
        )

        let firstPull = orchestrator.evaluateAutoFollow(
            candidates: [bgCandidate, launchedCandidate],
            isVirtualDisplayActive: true,
            nowUptime: 100.4,
            localPhysicalHidIdleSec: 3.0,
            frontmostPid: 500,
            hostPid: 42
        )
        XCTAssertEqual(firstPull, [2002])

        // Re-running with same candidates must NOT re-pull already-known windows
        let secondPull = orchestrator.evaluateAutoFollow(
            candidates: [bgCandidate, launchedCandidate],
            isVirtualDisplayActive: true,
            nowUptime: 100.6,
            localPhysicalHidIdleSec: 3.2,
            frontmostPid: 500,
            hostPid: 42
        )
        XCTAssertEqual(secondPull, [])

        // 3. Icon deduplication across window list reconciliations
        let win1 = VelaWindowInfo(windowId: 3001, pid: 500, appName: "Safari", bundleId: "com.apple.Safari", title: "Docs", displayIndex: 1, isOnVirtualDisplay: false)
        let win2 = VelaWindowInfo(windowId: 3002, pid: 500, appName: "Safari", bundleId: "com.apple.Safari", title: "Mail", displayIndex: 1, isOnVirtualDisplay: false)
        let firstReconcile = orchestrator.reconcileWindowList([win1, win2], autoFollowPending: false)
        XCTAssertEqual(firstReconcile.missingBundleIds, ["com.apple.Safari"])
        XCTAssertEqual(firstReconcile.pidMap["com.apple.Safari"], 500)

        let secondReconcile = orchestrator.reconcileWindowList([win1, win2], autoFollowPending: false)
        XCTAssertTrue(secondReconcile.missingBundleIds.isEmpty)

        orchestrator.resetSessionState(clearIconCache: true)
        let afterReset = orchestrator.reconcileWindowList([win1], autoFollowPending: false)
        XCTAssertEqual(afterReset.missingBundleIds, ["com.apple.Safari"])
    }

    func testSessionTelemetryPercentilesRingWraparoundAndOptInGate() {
        // 1. Exact nearest-rank percentiles over 1...100
        let ring = ZeroAllocLatencyRing(capacity: 128)
        XCTAssertEqual(ring.percentiles(), .empty)
        for v: UInt32 in 1...100 {
            ring.record(v)
        }
        let p = ring.percentiles()
        XCTAssertEqual(p.count, 100)
        XCTAssertEqual(p.minUs, 1)
        XCTAssertEqual(p.p50Us, 50)
        XCTAssertEqual(p.p95Us, 95)
        XCTAssertEqual(p.p99Us, 99)
        XCTAssertEqual(p.maxUs, 100)

        // 2. Ring wraparound retains exact latest `capacity` samples
        let smallRing = ZeroAllocLatencyRing(capacity: 16)
        for v: UInt32 in 1...40 {
            smallRing.record(v * 100)
        }
        let wrapped = smallRing.percentiles()
        XCTAssertEqual(wrapped.count, 16)
        XCTAssertEqual(wrapped.minUs, 2500)
        XCTAssertEqual(wrapped.maxUs, 4000)

        // 3. SessionTelemetry is opt-in (disabled by default = zero recording overhead)
        let telemetry = SessionTelemetry()
        XCTAssertFalse(telemetry.isEnabled)
        telemetry.recordEncode(durationUs: 2400, byteCount: 16_384)
        telemetry.recordPingProcessing(durationUs: 120)
        telemetry.recordEncodeError()
        let disabledSnap = telemetry.snapshot()
        XCTAssertFalse(disabledSnap.enabled)
        XCTAssertEqual(disabledSnap.encodedFrames, 0)
        XCTAssertEqual(disabledSnap.encodeErrors, 0)
        XCTAssertEqual(disabledSnap.totalEncodedBytes, 0)
        XCTAssertEqual(disabledSnap.encodeLatencyUs, .empty)
        XCTAssertEqual(disabledSnap.pingProcessingUs, .empty)

        // 4. Enabled telemetry records encode, ping, error, and byte stats accurately and resets cleanly
        telemetry.isEnabled = true
        for v: UInt32 in [1200, 1500, 1800, 2100, 3500] {
            telemetry.recordEncode(durationUs: v, byteCount: 10_000)
        }
        for v: UInt32 in [40, 80, 120, 200] {
            telemetry.recordPingProcessing(durationUs: v)
        }
        telemetry.recordEncodeError()

        let activeSnap = telemetry.snapshot()
        XCTAssertTrue(activeSnap.enabled)
        XCTAssertEqual(activeSnap.encodedFrames, 5)
        XCTAssertEqual(activeSnap.encodeErrors, 1)
        XCTAssertEqual(activeSnap.totalEncodedBytes, 50_000)
        XCTAssertEqual(activeSnap.encodeLatencyUs.count, 5)
        XCTAssertEqual(activeSnap.encodeLatencyUs.minUs, 1200)
        XCTAssertEqual(activeSnap.encodeLatencyUs.p50Us, 1800)
        XCTAssertEqual(activeSnap.encodeLatencyUs.maxUs, 3500)
        XCTAssertEqual(activeSnap.pingProcessingUs.count, 4)
        XCTAssertEqual(activeSnap.pingProcessingUs.minUs, 40)
        XCTAssertEqual(activeSnap.pingProcessingUs.maxUs, 200)

        telemetry.reset()
        let resetSnap = telemetry.snapshot()
        XCTAssertEqual(resetSnap.encodedFrames, 0)
        XCTAssertEqual(resetSnap.encodeErrors, 0)
        XCTAssertEqual(resetSnap.totalEncodedBytes, 0)
        XCTAssertEqual(resetSnap.encodeLatencyUs, .empty)
        XCTAssertEqual(resetSnap.pingProcessingUs, .empty)
    }

    func testSessionTelemetryEnvOptInAndRedactedDiagnosticJSONExport() throws {
        // 1. Env var parser defaults strictly to false and activates on VELA_DIAGNOSTICS=1/true
        XCTAssertFalse(SessionTelemetry.isDiagnosticsEnvironmentEnabled(environment: [:]))
        XCTAssertFalse(SessionTelemetry.isDiagnosticsEnvironmentEnabled(environment: ["VELA_DIAGNOSTICS": "0"]))
        XCTAssertFalse(SessionTelemetry.isDiagnosticsEnvironmentEnabled(environment: ["VELA_DIAGNOSTICS": "false"]))
        XCTAssertTrue(SessionTelemetry.isDiagnosticsEnvironmentEnabled(environment: ["VELA_DIAGNOSTICS": "1"]))
        XCTAssertTrue(SessionTelemetry.isDiagnosticsEnvironmentEnabled(environment: ["VELA_DIAGNOSTICS": "true"]))

        // 2. HostSessionController defaults to disabled (zero hot-path recording)
        let defaultCtrl = HostSessionController(environment: [:])
        XCTAssertFalse(defaultCtrl.telemetry.isEnabled)
        defaultCtrl.telemetry.recordEncode(durationUs: 1_800, byteCount: 32_768, timestampNs: 1_000_000_000)
        defaultCtrl.telemetry.recordPingProcessing(durationUs: 220)
        defaultCtrl.telemetry.recordDroppedFrame()
        defaultCtrl.telemetry.recordQueueFull(isDisposable: false)
        defaultCtrl.telemetry.recordEncodeError()

        let disabledReport = defaultCtrl.telemetry.diagnosticReport()
        XCTAssertFalse(disabledReport.enabled)
        XCTAssertEqual(disabledReport.encodedFrames, 0)
        XCTAssertEqual(disabledReport.encodeErrors, 0)
        XCTAssertEqual(disabledReport.droppedFrames, 0)
        XCTAssertEqual(disabledReport.queueFullCount, 0)
        XCTAssertEqual(disabledReport.encodeLatencyUs, .empty)
        XCTAssertEqual(disabledReport.encodeLatencyHistogram.totalCount, 0)
        XCTAssertEqual(disabledReport.pingProcessingHistogram.totalCount, 0)

        // 3. Env opt-in enables telemetry automatically without any UI setting toggle
        let envCtrl = HostSessionController(environment: ["VELA_DIAGNOSTICS": "1"])
        XCTAssertTrue(envCtrl.telemetry.isEnabled)

        // 4. Programmatic enable + deterministic 61 frames at 60 Hz (1.000s span) + backpressure counters
        defaultCtrl.setDiagnosticsEnabled(true)
        defaultCtrl.telemetry.setTargetRefreshHz(60)
        let baseNs: UInt64 = 10_000_000_000
        let frameStepNs: UInt64 = 1_000_000_000 / 60
        for i in 0..<61 {
            // Latency sweep 1_000..4_000 us in 50us increments
            let latencyUs = UInt32(1_000 + i * 50)
            let tsNs = baseNs + UInt64(i) * frameStepNs
            defaultCtrl.telemetry.recordEncode(durationUs: latencyUs, byteCount: 16_000, timestampNs: tsNs)
        }
        for pingUs: UInt32 in [80, 180, 420, 950, 2_500] {
            defaultCtrl.telemetry.recordPingProcessing(durationUs: pingUs)
        }
        defaultCtrl.telemetry.recordEncodeError()
        defaultCtrl.telemetry.recordDroppedFrame()
        defaultCtrl.telemetry.recordQueueFull(isDisposable: false)
        defaultCtrl.telemetry.recordQueueFull(isDisposable: false)
        defaultCtrl.telemetry.recordQueueFull(isDisposable: true)

        let jsonData = try defaultCtrl.exportDiagnosticJSON(prettyPrinted: true)
        let jsonStr = try XCTUnwrap(String(data: jsonData, encoding: .utf8))
        let decoded = try JSONDecoder().decode(SessionTelemetryReport.self, from: jsonData)

        XCTAssertEqual(decoded.schemaVersion, SessionTelemetryReport.currentSchemaVersion)
        XCTAssertEqual(decoded.platform, "macos")
        XCTAssertTrue(decoded.redacted)
        XCTAssertTrue(decoded.enabled)
        XCTAssertEqual(decoded.targetRefreshHz, 60)
        XCTAssertEqual(decoded.actualHz, 60.0, accuracy: 0.05)
        XCTAssertEqual(decoded.sampleWindowMs, 999)
        XCTAssertEqual(decoded.encodedFrames, 61)
        XCTAssertEqual(decoded.encodeErrors, 1)
        XCTAssertEqual(decoded.totalEncodedBytes, 61 * 16_000)
        XCTAssertEqual(decoded.droppedFrames, 4) // 1 direct drop + 3 queue-full drops
        XCTAssertEqual(decoded.droppedReferenceFrames, 2)
        XCTAssertEqual(decoded.droppedDisposableFrames, 1)
        XCTAssertEqual(decoded.queueFullCount, 3)

        // Verify exact nearest-rank percentiles over 61 samples (1000..4000 step 50)
        XCTAssertEqual(decoded.encodeLatencyUs.count, 61)
        XCTAssertEqual(decoded.encodeLatencyUs.minUs, 1_000)
        XCTAssertEqual(decoded.encodeLatencyUs.p50Us, 2_500) // rank ceil(0.50*61)=31 -> idx 30 -> 1000+1500
        XCTAssertEqual(decoded.encodeLatencyUs.p95Us, 3_850) // rank ceil(0.95*61)=58 -> idx 57 -> 1000+2850
        XCTAssertEqual(decoded.encodeLatencyUs.p99Us, 4_000) // rank ceil(0.99*61)=61 -> idx 60 -> 4000
        XCTAssertEqual(decoded.encodeLatencyUs.maxUs, 4_000)

        // Verify histogram totals equal exact sample counts
        XCTAssertEqual(decoded.encodeLatencyHistogram.totalCount, 61)
        XCTAssertEqual(decoded.encodeLatencyHistogram.buckets.reduce(0) { $0 + $1.count }, 61)
        XCTAssertEqual(decoded.pingProcessingHistogram.totalCount, 5)
        XCTAssertEqual(decoded.pingProcessingHistogram.buckets.reduce(0) { $0 + $1.count }, 5)

        // Strictly zero PII / sensitive fields in JSON output
        let rawObj = try XCTUnwrap(JSONSerialization.jsonObject(with: jsonData) as? [String: Any])
        let allowedKeys: Set<String> = [
            "schema_version", "platform", "redacted", "enabled",
            "target_refresh_hz", "actual_hz", "sample_window_ms",
            "encoded_frames", "encode_errors", "total_encoded_bytes",
            "dropped_frames", "dropped_reference_frames", "dropped_disposable_frames", "queue_full_count",
            "encode_latency_us", "encode_latency_histogram",
            "ping_processing_us", "ping_processing_histogram"
        ]
        XCTAssertEqual(Set(rawObj.keys), allowedKeys)
        for forbidden in ["ip", "hostname", "host_name", "client_name", "pairing", "token", "fingerprint", "clipboard", "192.168.", "100.64."] {
            XCTAssertFalse(jsonStr.lowercased().contains(forbidden), "Redacted telemetry JSON leaked sensitive term '\(forbidden)'")
        }
    }

    func testCapturePipelineAnnexBSingleCopyBenchmarkAndByteEquivalence() {
        // Synthesize a realistic 64 KiB HVCC 4-byte length-prefixed access unit with 4 NALUs (16 KiB each)
        let naluCount = 4
        let naluBodyBytes = 16 * 1024
        var lengthPrefixed = [UInt8]()
        lengthPrefixed.reserveCapacity(naluCount * (4 + naluBodyBytes))
        for naluIdx in 0..<naluCount {
            let len = UInt32(naluBodyBytes)
            lengthPrefixed.append(UInt8((len >> 24) & 0xFF))
            lengthPrefixed.append(UInt8((len >> 16) & 0xFF))
            lengthPrefixed.append(UInt8((len >> 8) & 0xFF))
            lengthPrefixed.append(UInt8(len & 0xFF))
            for b in 0..<naluBodyBytes {
                lengthPrefixed.append(UInt8((naluIdx * 37 + b) & 0xFF))
            }
        }
        let vps: [UInt8] = [0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF, 0x01, 0x60]
        let sps: [UInt8] = [0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90]
        let pps: [UInt8] = [0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62, 0x40]

        final class BenchSink: @unchecked Sendable {
            var totalBytes: Int = 0
            var fnvHash: UInt64 = 14695981039346656037
            var firstKeyframeBytes = Data()
            var firstPFrameBytes = Data()
            var lastFlags: UInt8 = 0
            // Simulated downstream Rust FFI `Bytes::copy_from_slice` destination
            var rustCopyDest = [UInt8](repeating: 0, count: 128 * 1024)

            func consume(flags: UInt8, ptr: UnsafePointer<UInt8>, count: Int, captureSample: Bool, isKeyframe: Bool) {
                lastFlags = flags
                totalBytes &+= count
                // Perform the single downstream FFI copy (`Bytes::copy_from_slice` equivalent)
                rustCopyDest.withUnsafeMutableBufferPointer { dst in
                    _ = memcpy(dst.baseAddress!, ptr, count)
                }
                // Lightweight spot-check hash over head/mid/tail bytes so optimizer cannot elide copy
                if count >= 16 {
                    let s0 = UInt64(rustCopyDest[0])
                    let s1 = UInt64(rustCopyDest[4])
                    let s2 = UInt64(rustCopyDest[count / 2])
                    let s3 = UInt64(rustCopyDest[count - 1])
                    fnvHash = (fnvHash ^ (s0 | (s1 << 8) | (s2 << 16) | (s3 << 24))) &* 1099511628211
                }
                if captureSample {
                    if isKeyframe && firstKeyframeBytes.isEmpty {
                        firstKeyframeBytes = Data(bytes: ptr, count: count)
                    } else if !isKeyframe && firstPFrameBytes.isEmpty {
                        firstPFrameBytes = Data(bytes: ptr, count: count)
                    }
                }
            }
        }

        let copySink = BenchSink()
        let directSink = BenchSink()

        let copyPipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, flags, data in
                let isKf = (flags & CapturePipeline.videoFlagKeyframe) != 0
                data.withUnsafeBytes { raw in
                    guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
                    copySink.consume(flags: flags, ptr: base, count: raw.count, captureSample: true, isKeyframe: isKf)
                }
            },
            onStill: { _, _, _, _, _, _ in }
        ))

        let directPipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideoBuffer: { _, _, _, _, _, _, flags, buf in
                let isKf = (flags & CapturePipeline.videoFlagKeyframe) != 0
                guard let base = buf.baseAddress else { return }
                directSink.consume(flags: flags, ptr: base, count: buf.count, captureSample: true, isKeyframe: isKf)
            },
            onStill: { _, _, _, _, _, _ in }
        ))

        let frameCount = 2_000
        let rounds = 3
        var copyTimesMs: [Double] = []
        var directTimesMs: [Double] = []

        lengthPrefixed.withUnsafeBufferPointer { auBuf in
            vps.withUnsafeBufferPointer { vpsBuf in
                sps.withUnsafeBufferPointer { spsBuf in
                    pps.withUnsafeBufferPointer { ppsBuf in
                        let psList = [vpsBuf, spsBuf, ppsBuf]
                        let emptyPs: [UnsafeBufferPointer<UInt8>] = []

                        // Warm up reusable buffers
                        for i in 0..<50 {
                            let isKf = (i == 0)
                            let flags = (isKf ? CapturePipeline.videoFlagKeyframe : 0) | CapturePipeline.videoFlagTenBit
                            copyPipeline.packAndDispatchLengthPrefixedNALUs(
                                basePtr: auBuf.baseAddress!, totalLen: auBuf.count,
                                parameterSets: isKf ? psList : emptyPs,
                                gopId: 1, frameId: UInt32(i), ptsUs: UInt64(i) * 8333,
                                width: 1920, height: 1080, codec: .hevc, flags: flags
                            )
                            directPipeline.packAndDispatchLengthPrefixedNALUs(
                                basePtr: auBuf.baseAddress!, totalLen: auBuf.count,
                                parameterSets: isKf ? psList : emptyPs,
                                gopId: 1, frameId: UInt32(i), ptsUs: UInt64(i) * 8333,
                                width: 1920, height: 1080, codec: .hevc, flags: flags
                            )
                        }

                        // Reset counters after warmup
                        copySink.totalBytes = 0
                        copySink.fnvHash = 14695981039346656037
                        directSink.totalBytes = 0
                        directSink.fnvHash = 14695981039346656037

                        for round in 0..<rounds {
                            let runCopyFirst = (round % 2 == 0)
                            let runCopy: () -> Double = {
                                let t0 = DispatchTime.now().uptimeNanoseconds
                                for i in 0..<frameCount {
                                    let isKf = (i % 60 == 0)
                                    let flags = (isKf ? CapturePipeline.videoFlagKeyframe : 0) | CapturePipeline.videoFlagTenBit
                                    copyPipeline.packAndDispatchLengthPrefixedNALUs(
                                        basePtr: auBuf.baseAddress!, totalLen: auBuf.count,
                                        parameterSets: isKf ? psList : emptyPs,
                                        gopId: UInt32(i / 60 + 1), frameId: UInt32(i + 1), ptsUs: UInt64(i) * 8333,
                                        width: 1920, height: 1080, codec: .hevc, flags: flags
                                    )
                                }
                                let t1 = DispatchTime.now().uptimeNanoseconds
                                return Double(t1 - t0) / 1_000_000.0
                            }
                            let runDirect: () -> Double = {
                                let t0 = DispatchTime.now().uptimeNanoseconds
                                for i in 0..<frameCount {
                                    let isKf = (i % 60 == 0)
                                    let flags = (isKf ? CapturePipeline.videoFlagKeyframe : 0) | CapturePipeline.videoFlagTenBit
                                    directPipeline.packAndDispatchLengthPrefixedNALUs(
                                        basePtr: auBuf.baseAddress!, totalLen: auBuf.count,
                                        parameterSets: isKf ? psList : emptyPs,
                                        gopId: UInt32(i / 60 + 1), frameId: UInt32(i + 1), ptsUs: UInt64(i) * 8333,
                                        width: 1920, height: 1080, codec: .hevc, flags: flags
                                    )
                                }
                                let t1 = DispatchTime.now().uptimeNanoseconds
                                return Double(t1 - t0) / 1_000_000.0
                            }
                            if runCopyFirst {
                                copyTimesMs.append(runCopy())
                                directTimesMs.append(runDirect())
                            } else {
                                directTimesMs.append(runDirect())
                                copyTimesMs.append(runCopy())
                            }
                        }
                    }
                }
            }
        }

        // Exact byte-for-byte & flag equivalence between legacy Data copy and direct buffer handoff
        XCTAssertEqual(directSink.firstKeyframeBytes, copySink.firstKeyframeBytes)
        XCTAssertEqual(directSink.firstPFrameBytes, copySink.firstPFrameBytes)
        XCTAssertEqual(directSink.totalBytes, copySink.totalBytes)
        XCTAssertEqual(directSink.fnvHash, copySink.fnvHash)
        XCTAssertEqual(directSink.lastFlags, copySink.lastFlags)
        XCTAssertEqual(directSink.firstPFrameBytes.count, lengthPrefixed.count)
        XCTAssertEqual(Array(directSink.firstKeyframeBytes.prefix(4)), [0x00, 0x00, 0x00, 0x01])

        // Verify concurrency safety under annexBLock across two simultaneous callers
        let expectedPFrame = directSink.firstPFrameBytes
        final class MismatchCounter: @unchecked Sendable {
            private let lock = NSLock()
            private var value = 0
            func increment() { lock.withLock { value += 1 } }
            func get() -> Int { lock.withLock { value } }
        }
        let concMismatch = MismatchCounter()
        let concPipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideoBuffer: { _, _, _, _, _, _, _, buf in
                guard buf.count == expectedPFrame.count, let base = buf.baseAddress else {
                    concMismatch.increment()
                    return
                }
                let ok = expectedPFrame.withUnsafeBytes { exp in
                    memcmp(exp.baseAddress!, base, buf.count) == 0
                }
                if !ok {
                    concMismatch.increment()
                }
            },
            onStill: { _, _, _, _, _, _ in }
        ))
        let group = DispatchGroup()
        let auCopy = lengthPrefixed
        for t in 0..<2 {
            group.enter()
            DispatchQueue.global(qos: .userInitiated).async {
                auCopy.withUnsafeBufferPointer { auBuf in
                    for i in 0..<200 {
                        concPipeline.packAndDispatchLengthPrefixedNALUs(
                            basePtr: auBuf.baseAddress!, totalLen: auBuf.count,
                            gopId: UInt32(t + 1), frameId: UInt32(i + 1), ptsUs: UInt64(i) * 8333,
                            width: 1920, height: 1080, codec: .hevc, flags: CapturePipeline.videoFlagChroma444
                        )
                    }
                }
                group.leave()
            }
        }
        XCTAssertEqual(group.wait(timeout: .now() + 5.0), .success)
        XCTAssertEqual(concMismatch.get(), 0)

        let medianCopyMs = copyTimesMs.sorted()[rounds / 2]
        let medianDirectMs = directTimesMs.sorted()[rounds / 2]
        let speedup = medianDirectMs > 0 ? (medianCopyMs / medianDirectMs) : 1.0
        let savedPct = medianCopyMs > 0 ? ((medianCopyMs - medianDirectMs) / medianCopyMs * 100.0) : 0.0
        print(String(
            format: "[vela-bench] Annex-B %dx64KiB frames: copyPath=%.2fms directBufferPath=%.2fms speedup=%.2fx saved=%.1f%%",
            frameCount, medianCopyMs, medianDirectMs, speedup, savedPct
        ))
    }

    // MARK: - Wave 3 Integration: Pairing Token, Ed25519 Manifest, ClientMic 0x08, Golden Vectors & Loopback

    func testPairingInfoWithPairingTokenAndRoundtripParse() throws {
        let fp = String(repeating: "ab", count: 32)
        let withToken = VelaPairingInfo(
            hostName: "Studio-Mac",
            lanIp: "192.168.1.86",
            tailscaleIp: "100.97.36.39",
            port: 47890,
            fingerprint: fp,
            p2pEndpointId: "node-abc123",
            pairingToken: "vela-secret-token-99"
        )
        let json = withToken.toQRJSONString()
        XCTAssertTrue(json.contains(#""pairing_token":"vela-secret-token-99""#))

        let parsed = try XCTUnwrap(VelaPairingInfo.parseQRJSON(json))
        XCTAssertEqual(parsed, withToken)

        let withoutToken = VelaPairingInfo(
            hostName: "Studio-Mac",
            lanIp: "192.168.1.86",
            tailscaleIp: "",
            port: 47890,
            fingerprint: fp
        )
        XCTAssertFalse(withoutToken.toQRJSONString().contains("pairing_token"))
    }

    func testVelaUpdaterEd25519ManifestSignatureVerificationViaRustDomain() throws {
        let signingKey = Curve25519.Signing.PrivateKey()
        let pubKeyHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let wrongKey = Curve25519.Signing.PrivateKey()
        let wrongPubHex = wrongKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()

        let sha = String(repeating: "c3", count: 32)
        let urlStr = "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-0.5.0.zip"
        let unsignedJSON = """
        {
          "version": "0.5.0",
          "build": "50",
          "url": "\(urlStr)",
          "sha256": "\(sha)",
          "notes": "v0.5.0 release"
        }
        """
        let rawManifestData = Data(unsignedJSON.utf8)

        // 1. Direct hex & base64 Ed25519 verification via Rust `vela_domain_verify_manifest_ed25519`
        let sigBytes = try signingKey.signature(for: rawManifestData)
        let sigHex = sigBytes.map { String(format: "%02x", $0) }.joined()
        let sigB64 = sigBytes.base64EncodedString()

        XCTAssertTrue(VelaUpdater.verifyManifestEd25519(publicKey: pubKeyHex, message: rawManifestData, signature: sigHex))
        XCTAssertTrue(VelaUpdater.verifyManifestEd25519(publicKey: pubKeyHex, message: rawManifestData, signature: sigB64))
        XCTAssertFalse(VelaUpdater.verifyManifestEd25519(publicKey: wrongPubHex, message: rawManifestData, signature: sigHex))
        XCTAssertFalse(VelaUpdater.verifyManifestEd25519(publicKey: pubKeyHex, message: Data("tampered".utf8), signature: sigHex))
        var badSig = Data(sigBytes)
        badSig[0] ^= 0xFF
        XCTAssertFalse(VelaUpdater.verifyManifestEd25519(publicKey: pubKeyHex, message: rawManifestData, signature: badSig.base64EncodedString()))

        // 2. Embedded manifest `"signature"` without detached `.sig` MUST fail closed (dead embedded-sig removed)
        let embeddedOnlyJSON = """
        {
          "version": "0.5.0",
          "build": "50",
          "url": "\(urlStr)",
          "sha256": "\(sha)",
          "notes": "v0.5.0 release",
          "signature": "\(sigHex)"
        }
        """
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(
                Data(embeddedOnlyJSON.utf8),
                channel: .stable,
                currentVersion: "0.3.0",
                currentBuild: "3",
                pinnedPublicKey: pubKeyHex
            )
        ) { err in
            XCTAssertTrue((err as? VelaUpdateError)?.isSecurityFailure == true)
        }

        // Wrong pinned key or missing signature MUST throw
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(
                rawManifestData,
                channel: .stable,
                currentVersion: "0.3.0",
                currentBuild: "3",
                pinnedPublicKey: wrongPubHex,
                detachedSignature: sigB64
            )
        )
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(
                rawManifestData,
                channel: .stable,
                currentVersion: "0.3.0",
                currentBuild: "3",
                pinnedPublicKey: pubKeyHex
            )
        )

        // 3. Detached signature over raw manifest bytes verified inside `parseAndCompareManifest`
        let acceptedDetached = try VelaUpdater.parseAndCompareManifest(
            rawManifestData,
            channel: .stable,
            currentVersion: "0.3.0",
            currentBuild: "3",
            pinnedPublicKey: pubKeyHex,
            detachedSignature: sigB64
        )
        XCTAssertEqual(acceptedDetached?.version, "0.5.0")
        XCTAssertTrue(acceptedDetached?.isEd25519Verified(by: pubKeyHex) == true)
    }

    func testClientMicReceiverGatingTelemetryAndAudioHeaderDecode() throws {
        func encodeAudioPacket(seq: UInt32, ptsUs: UInt64, sampleRate: UInt32, channels: UInt8, codec: UInt8, payload: Data) -> Data {
            var buf = Data(capacity: 18 + payload.count)
            var beSeq = seq.bigEndian
            var bePts = ptsUs.bigEndian
            var beRate = sampleRate.bigEndian
            withUnsafeBytes(of: &beSeq) { buf.append(contentsOf: $0) }
            withUnsafeBytes(of: &bePts) { buf.append(contentsOf: $0) }
            withUnsafeBytes(of: &beRate) { buf.append(contentsOf: $0) }
            buf.append(channels)
            buf.append(codec)
            buf.append(payload)
            return buf
        }

        final class FrameBox: @unchecked Sendable {
            private let lock = NSLock()
            var frames: [VelaDecodedAudioFrame] = []
            func append(_ f: VelaDecodedAudioFrame) { lock.withLock { frames.append(f) } }
            var all: [VelaDecodedAudioFrame] { lock.withLock { frames } }
        }
        let box = FrameBox()
        let receiver = ClientMicReceiver { frame in
            box.append(frame)
        }

        let pkt1 = encodeAudioPacket(seq: 1, ptsUs: 20_000, sampleRate: 48_000, channels: 1, codec: 1, payload: Data([1, 2, 3, 4]))
        // Disabled by default -> dropped cleanly
        XCTAssertFalse(receiver.ingestPacketData(pkt1))
        XCTAssertEqual(receiver.snapshot().droppedWhileDisabled, 1)
        XCTAssertEqual(receiver.snapshot().receivedFrames, 0)
        XCTAssertTrue(box.all.isEmpty)

        // Malformed truncated packet counted safely
        XCTAssertFalse(receiver.ingestPacketData(Data([0x01, 0x02])))
        XCTAssertEqual(receiver.snapshot().malformedPackets, 1)

        // Enable mic -> accepted & forwarded to sink
        receiver.setMicEnabled(true)
        let pkt2 = encodeAudioPacket(seq: 2, ptsUs: 40_000, sampleRate: 48_000, channels: 1, codec: 1, payload: Data([0xAA, 0xBB, 0xCC]))
        XCTAssertTrue(receiver.ingestPacketData(pkt2))
        let snap = receiver.snapshot()
        XCTAssertTrue(snap.micEnabled)
        XCTAssertEqual(snap.receivedFrames, 1)
        XCTAssertEqual(snap.receivedBytes, 3)
        XCTAssertEqual(snap.lastSeq, 2)
        XCTAssertEqual(snap.lastPtsUs, 40_000)
        XCTAssertEqual(snap.lastSampleRate, 48_000)
        XCTAssertEqual(snap.lastChannels, 1)
        XCTAssertEqual(snap.lastCodec, 1)
        XCTAssertEqual(box.all.count, 1)
        XCTAssertEqual(box.all.first?.payload, Data([0xAA, 0xBB, 0xCC]))

        receiver.reset()
        XCTAssertFalse(receiver.isMicEnabled)
        XCTAssertEqual(receiver.snapshot().receivedFrames, 0)
    }

    func testCrossLanguageGoldenControlVectorsZeroSchemaDrift() throws {
        // Locate `core/vela-protocol/tests/golden_control_vectors.json` relative to this test file.
        let testFileURL = URL(fileURLWithPath: #filePath)
        let repoRoot = testFileURL
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
            .deletingLastPathComponent() // repo root
        let vectorsURL = repoRoot
            .appendingPathComponent("core/vela-protocol/tests/golden_control_vectors.json", isDirectory: false)
        let rawData = try Data(contentsOf: vectorsURL)
        let rootObj = try XCTUnwrap(try JSONSerialization.jsonObject(with: rawData) as? [String: Any])
        XCTAssertEqual(rootObj["schema_version"] as? String, "0.8.0")
        let vectors = try XCTUnwrap(rootObj["vectors"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(vectors.count, 79)

        // Discriminants that are bidirectional (decoded by BOTH Host `decodeControl` and Client `decodeHostControl`)
        let bidirectionalDiscriminants: Set<Int> = [14, 17, 29, 30, 31, 32, 59]
        // Discriminants that are Host -> Client only
        let hostOnlyDiscriminants: Set<Int> = [1, 3, 5, 6, 9, 13, 16, 20, 21, 23, 24, 25, 38, 42, 45, 46, 49, 51, 52, 55, 57]

        var verifiedVectors = 0
        var seenDiscriminants: Set<Int> = []
        for entry in vectors {
            let name = try XCTUnwrap(entry["name"] as? String)
            let canonical = try XCTUnwrap(entry["canonical_json"] as? String)
            let legacy = entry["legacy_json"] as? String
            let disc = try XCTUnwrap((entry["expected_discriminant"] as? NSNumber)?.intValue)
            seenDiscriminants.insert(disc)
            verifiedVectors += 1

            let canonicalData = Data(canonical.utf8)
            let decodedClient = ProtocolCodec.decodeControl(canonicalData)
            let decodedHost = ProtocolCodec.decodeHostControl(canonicalData)

            if bidirectionalDiscriminants.contains(disc) {
                XCTAssertNotNil(decodedClient, "Host decodeControl failed on bidirectional vector: \(name)")
                XCTAssertNotNil(decodedHost, "Client decodeHostControl failed on bidirectional vector: \(name)")
            } else if hostOnlyDiscriminants.contains(disc) {
                XCTAssertNotNil(decodedHost, "Client decodeHostControl failed on Host->Client vector: \(name)")
            } else {
                XCTAssertNotNil(decodedClient, "Host decodeControl failed on Client->Host vector: \(name)")
            }

            if let legacy {
                let legacyData = Data(legacy.utf8)
                if bidirectionalDiscriminants.contains(disc) {
                    XCTAssertNotNil(ProtocolCodec.decodeControl(legacyData), "Legacy decodeControl failed: \(name)")
                    XCTAssertNotNil(ProtocolCodec.decodeHostControl(legacyData), "Legacy decodeHostControl failed: \(name)")
                } else if hostOnlyDiscriminants.contains(disc) {
                    XCTAssertNotNil(ProtocolCodec.decodeHostControl(legacyData), "Legacy decodeHostControl failed: \(name)")
                } else {
                    XCTAssertNotNil(ProtocolCodec.decodeControl(legacyData), "Legacy decodeControl failed: \(name)")
                }
            }

            // Exact field assertions for key cross-language contracts
            switch name {
            case "hello_legacy_without_optional_auth_fields":
                guard case let .hello(clientName, width, height, scale, ori, codec, token, clientId) = decodedClient else {
                    return XCTFail("Expected .hello for \(name)")
                }
                XCTAssertEqual(clientName, "Pixel 9")
                XCTAssertEqual(width, 1280)
                XCTAssertEqual(height, 2856)
                XCTAssertEqual(scale, 2)
                XCTAssertEqual(ori, .portrait)
                XCTAssertEqual(codec, .hevc)
                XCTAssertNil(token)
                XCTAssertNil(clientId)

            case "hello_with_pairing_token_and_client_id":
                guard case let .hello(clientName, width, height, scale, ori, codec, token, clientId) = decodedClient else {
                    return XCTFail("Expected .hello for \(name)")
                }
                XCTAssertEqual(clientName, "Pixel 9 Pro")
                XCTAssertEqual(width, 1280)
                XCTAssertEqual(height, 2856)
                XCTAssertEqual(scale, 2)
                XCTAssertEqual(ori, .portrait)
                XCTAssertEqual(codec, .hevc)
                XCTAssertEqual(token, "vela-pair-9f3a")
                XCTAssertEqual(clientId, "android-pixel9")

            case "client_capabilities_legacy_v03":
                guard case let .clientCapabilities(hz, form, place, h10, h444, cur, sty, mic, prim, xfer) = decodedClient else {
                    return XCTFail("Expected .clientCapabilities for \(name)")
                }
                XCTAssertEqual(hz, 120)
                XCTAssertEqual(form, "tablet")
                XCTAssertEqual(place, "right")
                XCTAssertTrue(h10)
                XCTAssertFalse(h444)
                XCTAssertTrue(cur)
                XCTAssertTrue(sty)
                XCTAssertFalse(mic)
                XCTAssertNil(prim)
                XCTAssertNil(xfer)

            case "client_capabilities_v05_hdr_and_mic":
                guard case let .clientCapabilities(hz, form, place, h10, h444, cur, sty, mic, prim, xfer) = decodedClient else {
                    return XCTFail("Expected .clientCapabilities for \(name)")
                }
                XCTAssertEqual(hz, 120)
                XCTAssertEqual(form, "tablet")
                XCTAssertEqual(place, "right")
                XCTAssertTrue(h10)
                XCTAssertTrue(h444)
                XCTAssertTrue(cur)
                XCTAssertTrue(sty)
                XCTAssertTrue(mic)
                XCTAssertEqual(prim, "display_p3")
                XCTAssertEqual(xfer, "pq")

            case "display_changed_legacy_without_color_space":
                guard case let .displayChanged(w, h, scale, ori, prim, xfer) = decodedHost else {
                    return XCTFail("Expected .displayChanged for \(name)")
                }
                XCTAssertEqual(w, 2800)
                XCTAssertEqual(h, 1752)
                XCTAssertEqual(scale, 2)
                XCTAssertEqual(ori, .landscape)
                XCTAssertNil(prim)
                XCTAssertNil(xfer)

            case "display_changed_with_hdr_p3":
                guard case let .displayChanged(w, h, scale, ori, prim, xfer) = decodedHost else {
                    return XCTFail("Expected .displayChanged for \(name)")
                }
                XCTAssertEqual(w, 2800)
                XCTAssertEqual(h, 1752)
                XCTAssertEqual(scale, 2)
                XCTAssertEqual(ori, .landscape)
                XCTAssertEqual(prim, "display_p3")
                XCTAssertEqual(xfer, "pq")

            case "host_capabilities":
                guard case let .hostCapabilities(os, audio, p2p, fileTransfer) = decodedHost else {
                    return XCTFail("Expected .hostCapabilities for \(name)")
                }
                XCTAssertEqual(os, "macos")
                XCTAssertTrue(audio)
                XCTAssertEqual(p2p, "node-xyz")
                XCTAssertTrue(fileTransfer)

            case "screen_lock_state":
                guard case let .screenLockState(locked, sharingAvail, username) = decodedHost else {
                    return XCTFail("Expected .screenLockState for \(name)")
                }
                XCTAssertTrue(locked)
                XCTAssertTrue(sharingAvail)
                XCTAssertEqual(username, "alice")

            case "hello_ack":
                guard case let .helloAck(hostName, w, h, scale, ori, codec) = decodedHost else {
                    return XCTFail("Expected .helloAck for \(name)")
                }
                XCTAssertEqual(hostName, "MacBook Pro")
                XCTAssertEqual(w, 2800)
                XCTAssertEqual(h, 1752)
                XCTAssertEqual(scale, 2)
                XCTAssertEqual(ori, .landscape)
                XCTAssertEqual(codec, .hevc)

            case "active_app_changed":
                guard case let .activeAppChanged(bundleId, appName, isTerminal) = decodedHost else {
                    return XCTFail("Expected .activeAppChanged for \(name)")
                }
                XCTAssertEqual(bundleId, "com.apple.Terminal")
                XCTAssertEqual(appName, "Terminal")
                XCTAssertTrue(isTerminal)

            case "window_list_response":
                guard case let .windowListResponse(windows) = decodedHost else {
                    return XCTFail("Expected .windowListResponse for \(name)")
                }
                XCTAssertEqual(windows.count, 1)
                XCTAssertEqual(windows[0].windowId, 42)
                XCTAssertEqual(windows[0].bundleId, "com.apple.Terminal")

            case "ax_inspect_response":
                guard case let .axInspectResponse(role, title, text, actions) = decodedHost else {
                    return XCTFail("Expected .axInspectResponse for \(name)")
                }
                XCTAssertEqual(role, "AXButton")
                XCTAssertEqual(title, "Run")
                XCTAssertEqual(text, "Run tests")
                XCTAssertEqual(actions, ["AXPress"])

            case "audio_mic_control_default_false":
                if case let .audioMicControl(enabled) = decodedClient {
                    XCTAssertFalse(enabled)
                } else {
                    XCTFail("Expected .audioMicControl(false) for \(name)")
                }
                if let legacy, case let .audioMicControl(enabledLegacy) = ProtocolCodec.decodeControl(Data(legacy.utf8)) {
                    XCTAssertFalse(enabledLegacy)
                } else {
                    XCTFail("Expected legacy .audioMicControl(false) for \(name)")
                }

            case "audio_mic_control_enabled":
                if case let .audioMicControl(enabled) = decodedClient {
                    XCTAssertTrue(enabled)
                } else {
                    XCTFail("Expected .audioMicControl(true) for \(name)")
                }

            case "request_keyframe":
                if case .requestKeyframe = decodedClient {
                } else {
                    XCTFail("Expected .requestKeyframe for \(name)")
                }

            case "display_target_control":
                if case let .displayTargetControl(target) = decodedClient {
                    XCTAssertEqual(target, "primary")
                } else {
                    XCTFail("Expected .displayTargetControl(\"primary\") for \(name)")
                }

            case "video_stream_control_paused":
                if case let .videoStreamControl(paused) = decodedClient {
                    XCTAssertTrue(paused)
                } else {
                    XCTFail("Expected .videoStreamControl(true) for \(name)")
                }

            case "display_thumbnails_request":
                if case let .displayThumbnailsRequest(maxWidth, maxHeight) = decodedClient {
                    XCTAssertEqual(maxWidth, 384)
                    XCTAssertEqual(maxHeight, 240)
                } else {
                    XCTFail("Expected .displayThumbnailsRequest(384, 240) for \(name)")
                }

            case "host_displays_update":
                if case let .hostDisplaysUpdate(displays, activeId, virtualSupported) = decodedHost {
                    XCTAssertEqual(displays.count, 2)
                    XCTAssertEqual(displays[0].id, "virtual")
                    XCTAssertEqual(displays[0].isVirtual, true)
                    XCTAssertEqual(displays[1].id, "primary")
                    XCTAssertEqual(displays[1].isPrimary, true)
                    XCTAssertEqual(activeId, "primary")
                    XCTAssertTrue(virtualSupported)
                } else {
                    XCTFail("Expected .hostDisplaysUpdate for \(name)")
                }

            case "display_thumbnails_response":
                if case let .displayThumbnailsResponse(thumbnails) = decodedHost {
                    XCTAssertEqual(
                        thumbnails,
                        [
                            VelaDisplayThumbnailEntry(
                                displayId: "primary",
                                width: 384,
                                height: 216,
                                jpegBase64: "/9j/4AAQ"
                            )
                        ]
                    )
                } else {
                    XCTFail("Expected .displayThumbnailsResponse for \(name)")
                }

            case "gamepad_connect_defaults":
                if case let .gamepadConnect(slot, kind, deviceName) = decodedClient {
                    XCTAssertEqual(slot, 0)
                    XCTAssertEqual(kind, .xbox360)
                    XCTAssertEqual(deviceName, "")
                } else {
                    XCTFail("Expected .gamepadConnect for \(name)")
                }

            case "gamepad_connect_dualshock4":
                if case let .gamepadConnect(slot, kind, deviceName) = decodedClient {
                    XCTAssertEqual(slot, 1)
                    XCTAssertEqual(kind, .dualShock4)
                    XCTAssertEqual(deviceName, "DualSense Wireless Controller")
                } else {
                    XCTFail("Expected .gamepadConnect(dualShock4) for \(name)")
                }

            case "gamepad_disconnect":
                if case let .gamepadDisconnect(slot) = decodedClient {
                    XCTAssertEqual(slot, 1)
                } else {
                    XCTFail("Expected .gamepadDisconnect(1) for \(name)")
                }

            case "gamepad_status_defaults":
                XCTAssertEqual(
                    decodedHost,
                    .gamepadStatus(slot: 0, connected: false, driverReady: false, kind: .xbox360, message: "")
                )

            case "gamepad_status_connected_dualshock4":
                XCTAssertEqual(
                    decodedHost,
                    .gamepadStatus(slot: 1, connected: true, driverReady: true, kind: .dualShock4, message: "ViGEmBus ready")
                )

            case "gamepad_rumble_default_duration":
                XCTAssertEqual(
                    decodedHost,
                    .gamepadRumble(slot: 0, largeMotor: 180, smallMotor: 64, durationMs: 0)
                )

            case "gamepad_rumble_timed":
                XCTAssertEqual(
                    decodedHost,
                    .gamepadRumble(slot: 1, largeMotor: 255, smallMotor: 128, durationMs: 250)
                )

            case "snapshot_request_virtual_png":
                if case let .snapshotRequest(reqId, displayId, windowId, maxWidth, format) = decodedClient {
                    XCTAssertEqual(reqId, 101)
                    XCTAssertEqual(displayId, "virtual")
                    XCTAssertNil(windowId)
                    XCTAssertEqual(maxWidth, 1280)
                    XCTAssertEqual(format, .png)
                } else {
                    XCTFail("Expected .snapshotRequest for \(name)")
                }

            case "ax_tree_request_window":
                if case let .axTreeRequest(reqId, displayId, windowId, maxDepth, maxNodes) = decodedClient {
                    XCTAssertEqual(reqId, 102)
                    XCTAssertNil(displayId)
                    XCTAssertEqual(windowId, 74978)
                    XCTAssertEqual(maxDepth, 5)
                    XCTAssertEqual(maxNodes, 120)
                } else {
                    XCTFail("Expected .axTreeRequest for \(name)")
                }

            case "ax_tree_response_with_secure_node":
                if case let .axTreeResponse(reqId, gen, windowId, truncated, elapsedMs, elements) = decodedHost {
                    XCTAssertEqual(reqId, 102)
                    XCTAssertEqual(gen, 7)
                    XCTAssertEqual(windowId, 74978)
                    XCTAssertFalse(truncated)
                    XCTAssertEqual(elapsedMs, 34)
                    XCTAssertEqual(elements.count, 2)
                    XCTAssertEqual(elements[0].token, "s00000007:0")
                    XCTAssertFalse(elements[0].isSecure)
                    XCTAssertTrue(elements[1].isSecure)
                    XCTAssertEqual(elements[1].value, "")
                    XCTAssertTrue(elements[1].actions.isEmpty)
                } else {
                    XCTFail("Expected .axTreeResponse for \(name)")
                }

            case "ax_action_request_press":
                if case let .axActionRequest(reqId, token, action, text) = decodedClient {
                    XCTAssertEqual(reqId, 103)
                    XCTAssertEqual(token, "s00000007:0")
                    XCTAssertEqual(action, "press")
                    XCTAssertNil(text)
                } else {
                    XCTFail("Expected .axActionRequest for \(name)")
                }

            case "ax_action_response_ok":
                XCTAssertEqual(
                    decodedHost,
                    .axActionResponse(requestId: 103, ok: true, errorCode: nil, message: "", retryable: false)
                )

            case "agent_error_tier_denied":
                XCTAssertEqual(
                    decodedHost,
                    .agentError(
                        requestId: 101,
                        code: "TIER_DENIED",
                        message: "observe_only tier blocks write input",
                        retryable: false
                    )
                )

            case "guide_overlay_circle_and_clear":
                if case let .guideOverlay(annotations, clear) = decodedClient {
                    XCTAssertFalse(clear)
                    XCTAssertEqual(annotations.count, 1)
                    XCTAssertEqual(annotations[0].kind, .circle)
                    XCTAssertEqual(annotations[0].x1000, 500)
                    XCTAssertEqual(annotations[0].y1000, 300)
                } else {
                    XCTFail("Expected .guideOverlay for \(name)")
                }

            case "guide_overlay_highlight_labeled":
                if case let .guideOverlay(annotations, clear) = decodedClient {
                    XCTAssertFalse(clear)
                    XCTAssertEqual(annotations.count, 1)
                    XCTAssertEqual(annotations[0].kind, .highlight)
                    XCTAssertEqual(annotations[0].label, "Click Run")
                    XCTAssertEqual(annotations[0].ttlMs, 4000)
                } else {
                    XCTFail("Expected .guideOverlay for \(name)")
                }

            case "live_session_control_minimal":
                if case let .liveSessionControl(ctrl) = decodedClient {
                    XCTAssertTrue(ctrl.active)
                    XCTAssertNil(ctrl.provider)
                    XCTAssertFalse(ctrl.bargeIn)
                } else {
                    XCTFail("Expected .liveSessionControl for \(name)")
                }

            case "live_session_control_full":
                if case let .liveSessionControl(ctrl) = decodedClient {
                    XCTAssertTrue(ctrl.active)
                    XCTAssertEqual(ctrl.provider, "mira")
                    XCTAssertEqual(ctrl.ttsModel, "moss-tts-nano")
                    XCTAssertEqual(ctrl.controlMode, "live")
                    XCTAssertEqual(ctrl.textInput, "把微信移到虚拟屏")
                    XCTAssertTrue(ctrl.bargeIn)
                    XCTAssertEqual(ctrl.confirmToken, "cfm_0123456789abcdef")
                    XCTAssertEqual(ctrl.followAgentDisplay, true)
                } else {
                    XCTFail("Expected .liveSessionControl for \(name)")
                }

            case "live_session_event":
                XCTAssertEqual(decodedHost, .liveSessionEvent(eventJSON: "{\"event\":\"turn_complete\"}"))

            case "window_locations_request_all":
                if case let .windowLocationsRequest(reqId, filter) = decodedClient {
                    XCTAssertEqual(reqId, 201)
                    XCTAssertNil(filter)
                } else {
                    XCTFail("Expected .windowLocationsRequest for \(name)")
                }

            case "window_locations_request_filtered":
                if case let .windowLocationsRequest(reqId, filter) = decodedClient {
                    XCTAssertEqual(reqId, 202)
                    XCTAssertEqual(filter, "WeChat")
                } else {
                    XCTFail("Expected .windowLocationsRequest for \(name)")
                }

            case "window_locations_response":
                if case let .windowLocationsResponse(reqId, windows) = decodedHost {
                    XCTAssertEqual(reqId, 202)
                    XCTAssertEqual(windows.count, 1)
                    XCTAssertEqual(windows[0].windowId, 42)
                    XCTAssertEqual(windows[0].appName, "WeChat")
                    XCTAssertEqual(windows[0].displayId, "virtual")
                    XCTAssertTrue(windows[0].isOnVirtualDisplay)
                    XCTAssertTrue(windows[0].movedByVela)
                    XCTAssertEqual(windows[0].originalDisplayId, "primary")
                    XCTAssertTrue(windows[0].isFrontmost)
                } else {
                    XCTFail("Expected .windowLocationsResponse for \(name)")
                }

            case "move_window_to_display_default_fit":
                if case let .moveWindowToDisplay(reqId, winId, targetDisplay, fit) = decodedClient {
                    XCTAssertEqual(reqId, 203)
                    XCTAssertEqual(winId, 42)
                    XCTAssertEqual(targetDisplay, "virtual")
                    XCTAssertTrue(fit)
                } else {
                    XCTFail("Expected .moveWindowToDisplay for \(name)")
                }

            case "move_window_to_display_physical":
                if case let .moveWindowToDisplay(reqId, winId, targetDisplay, fit) = decodedClient {
                    XCTAssertEqual(reqId, 204)
                    XCTAssertEqual(winId, 42)
                    XCTAssertEqual(targetDisplay, "physical:5")
                    XCTAssertFalse(fit)
                } else {
                    XCTFail("Expected .moveWindowToDisplay for \(name)")
                }

            case "rtc_media_capabilities_default_adaptive":
                if case let .rtcMediaCapabilities(version, maxDatagram, fecSchemes, adaptive) = decodedClient {
                    XCTAssertEqual(version, 1)
                    XCTAssertEqual(maxDatagram, 1080)
                    XCTAssertEqual(fecSchemes, 3)
                    XCTAssertTrue(adaptive)
                } else {
                    XCTFail("Expected client .rtcMediaCapabilities for \(name)")
                }
                XCTAssertEqual(
                    decodedHost,
                    .rtcMediaCapabilities(
                        version: 1,
                        maxDatagramBytes: 1080,
                        fecSchemes: 3,
                        adaptiveEnabled: true
                    )
                )
                if let legacy {
                    let legacyData = Data(legacy.utf8)
                    if case let .rtcMediaCapabilities(v, maxD, fec, adaptive) = ProtocolCodec.decodeControl(legacyData) {
                        XCTAssertEqual(v, 1)
                        XCTAssertEqual(maxD, 1080)
                        XCTAssertEqual(fec, 3)
                        XCTAssertTrue(adaptive, "Omitted adaptive_enabled must default to true")
                    } else {
                        XCTFail("Expected legacy client .rtcMediaCapabilities for \(name)")
                    }
                    XCTAssertEqual(
                        ProtocolCodec.decodeHostControl(legacyData),
                        .rtcMediaCapabilities(
                            version: 1,
                            maxDatagramBytes: 1080,
                            fecSchemes: 3,
                            adaptiveEnabled: true
                        )
                    )
                }

            case "rtc_media_capabilities_disabled":
                if case let .rtcMediaCapabilities(version, maxDatagram, fecSchemes, adaptive) = decodedClient {
                    XCTAssertEqual(version, 1)
                    XCTAssertEqual(maxDatagram, 1080)
                    XCTAssertEqual(fecSchemes, 1)
                    XCTAssertFalse(adaptive)
                } else {
                    XCTFail("Expected client .rtcMediaCapabilities for \(name)")
                }
                XCTAssertEqual(
                    decodedHost,
                    .rtcMediaCapabilities(
                        version: 1,
                        maxDatagramBytes: 1080,
                        fecSchemes: 1,
                        adaptiveEnabled: false
                    )
                )

            default:
                break
            }
        }
        XCTAssertEqual(verifiedVectors, vectors.count, "Every vector in golden_control_vectors.json must be decoded with zero silent skips")
        XCTAssertEqual(seenDiscriminants, Set(0...59), "All 60 ControlMessage discriminants (0..=59) must be verified")

        let rtcCapsData = try XCTUnwrap(ProtocolCodec.rtcMediaCapabilitiesJSON(
            version: 1,
            maxDatagramBytes: 1080,
            fecSchemes: 3,
            adaptiveEnabled: true
        ))
        if case let .rtcMediaCapabilities(v, maxD, fec, adaptive) = ProtocolCodec.decodeControl(rtcCapsData) {
            XCTAssertEqual(v, 1)
            XCTAssertEqual(maxD, 1080)
            XCTAssertEqual(fec, 3)
            XCTAssertTrue(adaptive)
        } else {
            XCTFail("Expected rtcMediaCapabilitiesJSON client decode roundtrip")
        }
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(rtcCapsData),
            .rtcMediaCapabilities(version: 1, maxDatagramBytes: 1080, fecSchemes: 3, adaptiveEnabled: true)
        )

        let reqRoundtripData = try XCTUnwrap(ProtocolCodec.displayThumbnailsRequestJSON(maxWidth: 384, maxHeight: 240))
        if case let .displayThumbnailsRequest(maxW, maxH) = ProtocolCodec.decodeControl(reqRoundtripData) {
            XCTAssertEqual(maxW, 384)
            XCTAssertEqual(maxH, 240)
        } else {
            XCTFail("Expected displayThumbnailsRequestJSON roundtrip")
        }

        let respEntry = VelaDisplayThumbnailEntry(
            displayId: "primary",
            width: 384,
            height: 216,
            jpegBase64: "/9j/4AAQ"
        )
        let respRoundtripData = try XCTUnwrap(ProtocolCodec.displayThumbnailsResponseJSON([respEntry]))
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(respRoundtripData),
            .displayThumbnailsResponse(thumbnails: [respEntry])
        )

        // Verify host->client encoders produce exact canonical structure matching golden vectors
        let hdrDisplayChanged = try XCTUnwrap(ProtocolCodec.displayChanged(
            width: 2800,
            height: 1752,
            scale: 2,
            orientation: .landscape,
            colorPrimaries: "display_p3",
            colorTransfer: "pq"
        ))
        let dcObj = try XCTUnwrap(try JSONSerialization.jsonObject(with: hdrDisplayChanged) as? [String: Any])
        let dcBody = try XCTUnwrap(dcObj["DisplayChanged"] as? [String: Any])
        XCTAssertEqual(dcBody["width"] as? Int, 2800)
        XCTAssertEqual(dcBody["color_primaries"] as? String, "display_p3")
        XCTAssertEqual(dcBody["color_transfer"] as? String, "pq")
    }

    func testVelaClientBridgeLoopbackPairingTokenEnrollmentAndClientMic0x08() throws {
        let tempRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-loopback-\(UUID().uuidString)", isDirectory: true)
        let serverCertDir = tempRoot.appendingPathComponent("server-certs", isDirectory: true)
        let clientIdDir = tempRoot.appendingPathComponent("client-id", isDirectory: true)
        try FileManager.default.createDirectory(at: serverCertDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: clientIdDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempRoot) }

        XCTAssertTrue(VelaClientBridge.setIdentityDirectory(clientIdDir.path))
        let clientFp = VelaClientBridge.clientFingerprint()
        XCTAssertEqual(clientFp.count, 64)

        final class ServerProbe: @unchecked Sendable {
            let connectedExp = XCTestExpectation(description: "server accepted enrolled peer")
            let helloExp = XCTestExpectation(description: "server received Hello")
            let micExp = XCTestExpectation(description: "server received 0x08 client mic packet")
            let micReceiver = ClientMicReceiver()
            var handle: OpaquePointer?
            private let lock = NSLock()
            private var firedConnect = false
            private var firedHello = false
            private var firedMic = false

            func onEvent(kind: UInt32, data: Data) {
                switch kind {
                case UInt32(VELA_EVENT_CLIENT_CONNECTED):
                    let shouldFulfill = lock.withLock {
                        guard !firedConnect else { return false }
                        firedConnect = true
                        return true
                    }
                    if shouldFulfill { connectedExp.fulfill() }

                case UInt32(VELA_EVENT_CONTROL_JSON):
                    guard let msg = ProtocolCodec.decodeControl(data) else { return }
                    switch msg {
                    case .hello:
                        if let h = handle, let ack = ProtocolCodec.helloAck(
                            hostName: "Loopback-Mac",
                            width: 1280,
                            height: 720,
                            scale: 2,
                            orientation: .landscape,
                            codec: .hevc
                        ) {
                            ack.withUnsafeBytes { raw in
                                if let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) {
                                    _ = vela_server_send_control_json(h, base, raw.count)
                                }
                            }
                        }
                        let shouldFulfill = lock.withLock {
                            guard !firedHello else { return false }
                            firedHello = true
                            return true
                        }
                        if shouldFulfill { helloExp.fulfill() }

                    case let .audioMicControl(micEnabled):
                        micReceiver.setMicEnabled(micEnabled)

                    default:
                        break
                    }

                case UInt32(VELA_EVENT_CLIENT_AUDIO):
                    if micReceiver.ingestPacketData(data) {
                        let shouldFulfill = lock.withLock {
                            guard !firedMic else { return false }
                            firedMic = true
                            return true
                        }
                        if shouldFulfill { micExp.fulfill() }
                    }

                default:
                    break
                }
            }
        }

        let probe = ServerProbe()
        let probePtr = Unmanaged.passUnretained(probe).toOpaque()
        let serverHandle = "127.0.0.1:0".withCString { bindPtr in
            serverCertDir.path.withCString { certPtr in
                vela_server_start_ex(bindPtr, certPtr, false, nil, { userdata, kind, dataPtr, len in
                    guard let userdata else { return }
                    let p = Unmanaged<ServerProbe>.fromOpaque(userdata).takeUnretainedValue()
                    let bytes = (dataPtr != nil && len > 0) ? Data(bytes: dataPtr!, count: len) : Data()
                    p.onEvent(kind: kind, data: bytes)
                }, probePtr)
            }
        }
        guard let serverHandle else {
            return XCTFail("Failed to start loopback VelaServerHandle")
        }
        probe.handle = serverHandle
        defer { vela_server_stop(serverHandle) }

        let port = vela_server_port(serverHandle)
        XCTAssertGreaterThan(port, 0)

        var fpBuf = [CChar](repeating: 0, count: 128)
        let fpLen = vela_server_fingerprint(serverHandle, &fpBuf, fpBuf.count)
        let serverFp = String(decoding: fpBuf.prefix(fpLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        XCTAssertEqual(serverFp.count, 64)

        var tokBuf = [CChar](repeating: 0, count: 128)
        let tokLen = vela_server_pairing_token(serverHandle, &tokBuf, tokBuf.count)
        let initialToken = String(decoding: tokBuf.prefix(tokLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        XCTAssertFalse(initialToken.isEmpty)

        var rotBuf = [CChar](repeating: 0, count: 128)
        let rotLen = vela_server_rotate_pairing_token(serverHandle, &rotBuf, rotBuf.count)
        let rotatedToken = String(decoding: rotBuf.prefix(rotLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        XCTAssertFalse(rotatedToken.isEmpty)
        XCTAssertNotEqual(rotatedToken, initialToken)
        XCTAssertEqual(vela_server_authorized_peer_count(serverHandle), 0)

        let clientConnectedExp = XCTestExpectation(description: "client connected")
        let clientAckExp = XCTestExpectation(description: "client received HelloAck")
        let client = VelaClientBridge { event in
            switch event {
            case .connected:
                clientConnectedExp.fulfill()
            case let .controlJSON(jsonData):
                if let str = String(data: jsonData, encoding: .utf8), str.contains("HelloAck") {
                    clientAckExp.fulfill()
                }
            default:
                break
            }
        }
        defer { client.disconnect() }

        XCTAssertTrue(client.connect(candidatesCSV: "127.0.0.1:\(port)", pinnedFingerprintHex: serverFp))
        wait(for: [clientConnectedExp], timeout: 5.0)

        let hello = try XCTUnwrap(ProtocolCodec.hello(
            clientName: "Swift-Loopback-Client",
            width: 1280,
            height: 720,
            scale: 2,
            orientation: .landscape,
            preferCodec: .hevc,
            pairingToken: rotatedToken,
            clientId: "swift-loopback-id"
        ))
        XCTAssertTrue(client.sendControlJSON(hello))
        wait(for: [probe.connectedExp, probe.helloExp, clientAckExp], timeout: 5.0)

        // Enable virtual mic and send real 0x08 ClientAudioFrame packet over QUIC loopback
        let micOn = try XCTUnwrap(ProtocolCodec.audioMicControl(micEnabled: true))
        XCTAssertTrue(client.sendControlJSON(micOn))
        // Brief pause so control stream toggles micEnabled before 0x08 uni-stream arrives
        Thread.sleep(forTimeInterval: 0.05)
        XCTAssertTrue(client.sendClientAudio(
            seq: 7,
            ptsUs: 123_456,
            sampleRate: 48_000,
            channels: 1,
            payload: Data([0xDE, 0xAD, 0xBE, 0xEF])
        ))
        wait(for: [probe.micExp], timeout: 5.0)

        let micSnap = probe.micReceiver.snapshot()
        XCTAssertTrue(micSnap.micEnabled)
        XCTAssertEqual(micSnap.receivedFrames, 1)
        XCTAssertEqual(micSnap.lastSeq, 7)
        XCTAssertEqual(micSnap.lastPtsUs, 123_456)
        XCTAssertEqual(micSnap.receivedBytes, 4)

        // Single-use pairing token must auto-rotate immediately after enrollment!
        XCTAssertEqual(vela_server_authorized_peer_count(serverHandle), 1)
        var afterPairBuf = [CChar](repeating: 0, count: 128)
        let afterPairLen = vela_server_pairing_token(serverHandle, &afterPairBuf, afterPairBuf.count)
        let afterPairToken = String(decoding: afterPairBuf.prefix(afterPairLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        XCTAssertFalse(afterPairToken.isEmpty)
        XCTAssertNotEqual(afterPairToken, rotatedToken)

        // Emergency revoke-all clears enrolled peers, disconnects active session, and rotates token again
        var revokedBuf = [CChar](repeating: 0, count: 128)
        let revokedLen = vela_server_revoke_all_peers(serverHandle, &revokedBuf, revokedBuf.count)
        let revokedToken = String(decoding: revokedBuf.prefix(revokedLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        XCTAssertFalse(revokedToken.isEmpty)
        XCTAssertNotEqual(revokedToken, afterPairToken)
        XCTAssertEqual(vela_server_authorized_peer_count(serverHandle), 0)

        // Reset client identity dir back to ephemeral so subsequent tests stay isolated
        _ = VelaClientBridge.setIdentityDirectory(nil)
    }

    func testVelaUpdaterDomesticCDNMirrorValidationAndFailClosedEd25519() throws {
        // Embedded Ed25519 pubkey must be valid 64-char hex (32 bytes)
        XCTAssertEqual(VelaUpdater.pinnedManifestPublicKeyHex.count, 64)

        // CDN allowlist strictly pins Surfire/Vela@update-feed on jsDelivr hosts
        for base in VelaUpdater.updateFeedCDNBases {
            XCTAssertTrue(VelaUpdater.isAllowedCDNFeedURL(URL(string: "\(base)macos-stable.json")!))
            XCTAssertTrue(VelaUpdater.isAllowedCDNFeedURL(URL(string: "\(base)mirrors.json.sig")!))
        }
        XCTAssertFalse(VelaUpdater.isAllowedCDNFeedURL(URL(string: "https://fastly.jsdelivr.net/gh/Evil/Vela@update-feed/macos-stable.json")!))
        XCTAssertFalse(VelaUpdater.isAllowedCDNFeedURL(URL(string: "https://evil.jsdelivr.net/gh/Surfire/Vela@update-feed/macos-stable.json")!))
        XCTAssertFalse(VelaUpdater.isAllowedCDNFeedURL(URL(string: "http://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/macos-stable.json")!))

        // Mirror prefix validation rejects HTTP, userinfo, IPs, localhost, custom ports
        XCTAssertEqual(VelaUpdater.validateMirrorPrefix("https://gh-proxy.org"), "https://gh-proxy.org/")
        XCTAssertNil(VelaUpdater.validateMirrorPrefix("http://gh-proxy.org/"))
        XCTAssertNil(VelaUpdater.validateMirrorPrefix("https://user:pass@gh-proxy.org/"))
        XCTAssertNil(VelaUpdater.validateMirrorPrefix("https://127.0.0.1/"))
        XCTAssertNil(VelaUpdater.validateMirrorPrefix("https://localhost/"))
        XCTAssertNil(VelaUpdater.validateMirrorPrefix("https://gh-proxy.org:8443/"))

        let officialZip = URL(string: "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-macos-arm64.zip")!
        let mirrored = VelaUpdater.applyGitHubMirrorPrefix("https://ghfast.top/", to: officialZip)
        XCTAssertEqual(
            mirrored?.absoluteString,
            "https://ghfast.top/https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-macos-arm64.zip"
        )
        XCTAssertTrue(VelaUpdater.isAllowedMirrorURL(mirrored!, mirrorHost: "ghfast.top"))
        XCTAssertTrue(VelaUpdater.isAllowedMirrorURL(URL(string: "https://objects.githubusercontent.com/asset/1")!, mirrorHost: "ghfast.top"))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(URL(string: "https://evil.example.com/asset.zip")!, mirrorHost: "ghfast.top"))

        // Parse signed mirrors.json (filtering unsafe entries and deduplicating)
        let mirrorsJSON = """
        {
          "version": 1,
          "github_mirrors": [
            "https://gh-proxy.org",
            "http://insecure.invalid/",
            "https://ghfast.top/",
            "https://gh-proxy.org/"
          ]
        }
        """
        XCTAssertEqual(
            VelaUpdater.parseMirrorsManifest(Data(mirrorsJSON.utf8)),
            ["https://gh-proxy.org/", "https://ghfast.top/"]
        )

        // End-to-end Ed25519 detached signature check (CryptoKit sign -> Rust vela-domain verify)
        let key = Curve25519.Signing.PrivateKey()
        let pubHex = key.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let validSha = String(repeating: "cd", count: 32)
        let manifestData = Data("""
        {
          "version": "0.6.0",
          "build": "6",
          "url": "https://github.com/Surfire/Vela/releases/download/v0.6.0/Vela-macos-arm64.zip",
          "sha256": "\(validSha)",
          "notes": "Signed update",
          "min_macos": "15.0"
        }
        """.utf8)
        let sigB64 = try key.signature(for: manifestData).base64EncodedString() + "\n"

        // Valid signature passes fail-closed check
        let verified = try VelaUpdater.parseAndCompareManifest(
            manifestData,
            channel: .stable,
            currentVersion: "0.5.0",
            currentBuild: "5",
            pinnedPublicKey: pubHex,
            detachedSignature: sigB64,
            requireSignature: true
        )
        XCTAssertEqual(verified?.version, "0.6.0")

        // Missing signature fails closed when requireSignature == true
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(
                manifestData,
                channel: .stable,
                currentVersion: "0.5.0",
                currentBuild: "5",
                pinnedPublicKey: pubHex,
                detachedSignature: nil,
                requireSignature: true
            )
        )

        // 1-bit tampered manifest MUST fail closed
        var tampered = manifestData
        tampered[0] ^= 0x01
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(
                tampered,
                channel: .stable,
                currentVersion: "0.5.0",
                currentBuild: "5",
                pinnedPublicKey: pubHex,
                detachedSignature: sigB64,
                requireSignature: true
            )
        )
    }

    func testMacOSSpaceSwitcherSerializationAndBoundaryGuard() {
        // OS version gating: macOS 27+ uses augmented DockSwipe, macOS <= 26 uses classic DockSwipe.
        XCTAssertFalse(MacOSSpaceSwitcher.requiresAugmentedDockSwipe(osMajorVersion: 15))
        XCTAssertFalse(MacOSSpaceSwitcher.requiresAugmentedDockSwipe(osMajorVersion: 26))
        XCTAssertTrue(MacOSSpaceSwitcher.requiresAugmentedDockSwipe(osMajorVersion: 27))
        XCTAssertTrue(MacOSSpaceSwitcher.requiresAugmentedDockSwipe(osMajorVersion: 28))

        // Sign conventions for Natural Scrolling ON vs OFF on macOS 27+ and legacy macOS.
        XCTAssertEqual(MacOSSpaceSwitcher.modernDockSwipeSign(direction: 1, naturalScrolling: true), -1.0)
        XCTAssertEqual(MacOSSpaceSwitcher.modernDockSwipeSign(direction: -1, naturalScrolling: true), 1.0)
        XCTAssertEqual(MacOSSpaceSwitcher.modernDockSwipeSign(direction: 1, naturalScrolling: false), 1.0)
        XCTAssertEqual(MacOSSpaceSwitcher.modernDockSwipeSign(direction: -1, naturalScrolling: false), -1.0)
        XCTAssertEqual(MacOSSpaceSwitcher.legacyDockSwipeSign(direction: 1), 1.0)
        XCTAssertEqual(MacOSSpaceSwitcher.legacyDockSwipeSign(direction: -1), -1.0)

        // 16.16 fixed-point preserves smallest non-zero sign for minimal progress.
        XCTAssertEqual(MacOSSpaceSwitcher.fixedPoint16_16(0.0), 0)
        XCTAssertEqual(MacOSSpaceSwitcher.fixedPoint16_16(0.000016), 1)
        XCTAssertEqual(MacOSSpaceSwitcher.fixedPoint16_16(-0.000016), -1)
        XCTAssertEqual(MacOSSpaceSwitcher.fixedPoint16_16(0.000001), 1)
        XCTAssertEqual(MacOSSpaceSwitcher.fixedPoint16_16(-0.000001), -1)
        XCTAssertEqual(MacOSSpaceSwitcher.fixedPoint16_16(1.5), 98304)

        // IOHID queue payload sizes: 68 bytes for Began/Changed (no velocity), 96 bytes for Ended (with velocity).
        let beganPayload = MacOSSpaceSwitcher.buildDockSwipeIOHIDPayload(
            timestamp: 0x0102030405060708,
            phase: 1,
            progress: -0.000016,
            velocityX: 0.0
        )
        XCTAssertEqual(beganPayload.count, 68)
        let endedPayload = MacOSSpaceSwitcher.buildDockSwipeIOHIDPayload(
            timestamp: 0x0102030405060708,
            phase: 4,
            progress: -0.000016,
            velocityX: -2000.0
        )
        XCTAssertEqual(endedPayload.count, 96)

        // Format v2 CGEvent augmentation appends big-endian Tag (len, 4205) + payload; non-v2 rejected.
        let validV2 = Data([0x00, 0x00, 0x00, 0x02, 0xAA, 0xBB])
        let augmented = MacOSSpaceSwitcher.augmentCGEventData(validV2, iohidPayload: endedPayload)
        XCTAssertNotNil(augmented)
        XCTAssertEqual(augmented?.count, validV2.count + 4 + endedPayload.count)
        if let aug = augmented {
            let tagOffset = validV2.count
            let lenBE = (UInt16(aug[tagOffset]) << 8) | UInt16(aug[tagOffset + 1])
            let fieldBE = (UInt16(aug[tagOffset + 2]) << 8) | UInt16(aug[tagOffset + 3])
            XCTAssertEqual(lenBE, 96)
            XCTAssertEqual(fieldBE, 4205)
        }
        XCTAssertNil(MacOSSpaceSwitcher.augmentCGEventData(Data([0x00, 0x00, 0x00, 0x01, 0xAA]), iohidPayload: endedPayload))

        // Boundary + burst prediction prevents overshooting 0 or spaceCount-1 (avoids macOS 27 Dock wedge).
        XCTAssertEqual(
            MacOSSpaceSwitcher.planSpaceSwitchStep(spaceCount: 1, currentIndex: 0, predictedIndex: nil, predictedAgeSec: nil, direction: 1),
            .blockedAtBoundary
        )
        XCTAssertEqual(
            MacOSSpaceSwitcher.planSpaceSwitchStep(spaceCount: 3, currentIndex: 0, predictedIndex: nil, predictedAgeSec: nil, direction: -1),
            .blockedAtBoundary
        )
        XCTAssertEqual(
            MacOSSpaceSwitcher.planSpaceSwitchStep(spaceCount: 3, currentIndex: 2, predictedIndex: nil, predictedAgeSec: nil, direction: 1),
            .blockedAtBoundary
        )
        XCTAssertEqual(
            MacOSSpaceSwitcher.planSpaceSwitchStep(spaceCount: 3, currentIndex: 0, predictedIndex: nil, predictedAgeSec: nil, direction: 1),
            .proceed(targetIndex: 1)
        )
        // Rapid burst: CGS still reports index 0 while predicted index is 2 -> block further +1 overshoot.
        XCTAssertEqual(
            MacOSSpaceSwitcher.planSpaceSwitchStep(spaceCount: 3, currentIndex: 0, predictedIndex: 2, predictedAgeSec: 0.2, direction: 1),
            .blockedAtBoundary
        )
        // Once prediction expires (>= 0.90s), revert to authoritative currentIndex.
        XCTAssertEqual(
            MacOSSpaceSwitcher.planSpaceSwitchStep(spaceCount: 3, currentIndex: 0, predictedIndex: 2, predictedAgeSec: 1.0, direction: 1),
            .proceed(targetIndex: 1)
        )
        // Animated slide velocities stay strictly below the 2000+ instant-jump threshold so macOS preserves its native slide animation.
        XCTAssertLessThan(MacOSSpaceSwitcher.modernFlingVelocity, 200.0)
        XCTAssertGreaterThanOrEqual(MacOSSpaceSwitcher.modernFlingVelocity, 60.0)
        XCTAssertLessThan(MacOSSpaceSwitcher.legacyFlingVelocity, 200.0)
        XCTAssertGreaterThanOrEqual(MacOSSpaceSwitcher.legacyFlingVelocity, 40.0)
    }

    func testLiveMacOSSpaceSwitchRoundTripWhenOptedIn() throws {
        guard ProcessInfo.processInfo.environment["VELA_LIVE_SPACE_TEST"] == "1" else {
            return
        }
        let mainID = CGMainDisplayID()
        let mainBounds = CGDisplayBounds(mainID)
        let before = try XCTUnwrap(MacOSSpaceSwitcher.queryDisplaySpaces(for: mainID))
        XCTAssertGreaterThanOrEqual(before.spaceIds.count, 2, "Live test requires >=2 Spaces on main display")

        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 })
        if before.currentIndex == 0 {
            XCTAssertFalse(engine.switchSpace(direction: -1, displayBounds: mainBounds, displayID: mainID))
        }

        let dir: Int8 = (before.currentIndex < before.spaceIds.count - 1) ? 1 : -1
        let hidBefore = CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: .keyDown)
        XCTAssertTrue(engine.switchSpace(direction: dir, displayBounds: mainBounds, displayID: mainID))
        Thread.sleep(forTimeInterval: 0.65)

        let mid = try XCTUnwrap(MacOSSpaceSwitcher.queryDisplaySpaces(for: mainID))
        let hidAfter = CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: .keyDown)
        XCTAssertNotEqual(mid.spaceIds[mid.currentIndex], before.spaceIds[before.currentIndex], "Active Space should have switched")
        if hidBefore >= 3.0 {
            XCTAssertGreaterThanOrEqual(hidAfter, 2.0, "DockSwipe must not reset physical .hidSystemState keyDown idle")
        }

        // Switch immediately back (within prediction TTL!) to also verify burst-safe reversal.
        XCTAssertTrue(engine.switchSpace(direction: -dir, displayBounds: mainBounds, displayID: mainID))
        Thread.sleep(forTimeInterval: 0.75)
        let restored = try XCTUnwrap(MacOSSpaceSwitcher.queryDisplaySpaces(for: mainID))
        XCTAssertEqual(restored.spaceIds[restored.currentIndex], before.spaceIds[before.currentIndex], "Active Space should return to original")
    }

    func testLiveMacViewerToRemoteHostWhenOptedIn() throws {
        let env = ProcessInfo.processInfo.environment
        guard let addr = env["VELA_LIVE_PROBE_ADDR"], !addr.isEmpty else {
            return
        }
        let fp = env["VELA_LIVE_PROBE_FP"]
        let validToken = env["VELA_LIVE_PROBE_TOKEN"]
        let rejectToken = env["VELA_LIVE_PROBE_REJECT_TOKEN"]
        let targetDisplay = env["VELA_LIVE_PROBE_DISPLAY"] ?? "primary"
        let durationSec = Double(env["VELA_LIVE_PROBE_SECONDS"] ?? "6") ?? 6.0

        // 1. Optional security verification: fresh ephemeral identity MUST be rejected with a stale/replayed token.
        if let rejectToken, !rejectToken.isEmpty {
            let tmpRejectDir = FileManager.default.temporaryDirectory
                .appendingPathComponent("vela-live-reject-\(UUID().uuidString)", isDirectory: true)
            try FileManager.default.createDirectory(at: tmpRejectDir, withIntermediateDirectories: true)
            defer { try? FileManager.default.removeItem(at: tmpRejectDir) }
            _ = VelaClientBridge.setIdentityDirectory(tmpRejectDir.path)

            final class RejectBox: @unchecked Sendable {
                let lock = NSLock()
                var gotAck = false
                var gotDisconnectReason: String?
            }
            let rejectBox = RejectBox()
            let rejectBridge = VelaClientBridge { event in
                switch event {
                case .controlJSON(let data):
                    if case .helloAck = ProtocolCodec.decodeHostControl(data) {
                        rejectBox.lock.withLock { rejectBox.gotAck = true }
                    }
                case .disconnected(let reason):
                    rejectBox.lock.withLock { rejectBox.gotDisconnectReason = reason }
                default:
                    break
                }
            }
            if rejectBridge.connect(candidatesCSV: addr, pinnedFingerprintHex: fp) {
                if let hello = ProtocolCodec.hello(
                    clientName: "MacProbeReject",
                    width: 1920,
                    height: 1080,
                    scale: 2,
                    orientation: .landscape,
                    preferCodec: .hevc,
                    pairingToken: rejectToken,
                    clientId: "mac-probe-reject-\(UUID().uuidString.prefix(8))"
                ) {
                    _ = rejectBridge.sendControlJSON(hello)
                }
                let deadline = Date().addingTimeInterval(3.0)
                while Date() < deadline {
                    let done = rejectBox.lock.withLock { rejectBox.gotAck || rejectBox.gotDisconnectReason != nil }
                    if done { break }
                    Thread.sleep(forTimeInterval: 0.05)
                }
                rejectBridge.disconnect()
            }
            let (ack, reason) = rejectBox.lock.withLock { (rejectBox.gotAck, rejectBox.gotDisconnectReason) }
            print("[mac-live-probe] stale_token_check: helloAck=\(ack) disconnect=\(reason ?? "none")")
            XCTAssertFalse(ack, "Stale/replayed single-use pairing token MUST be rejected by Host")
        }

        // 2. Full real hardware macOS Viewer -> Remote Host verification (QUIC + VideoToolbox + Audio).
        let tmpIdDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-live-probe-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmpIdDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpIdDir) }
        _ = VelaClientBridge.setIdentityDirectory(tmpIdDir.path)

        final class LiveMetrics: @unchecked Sendable {
            let lock = NSLock()
            let decoder = VelaHardwareVideoDecoder()
            var hostName = ""
            var hostOs = ""
            var gotHelloAck = false
            var requestedDisplaySwitch = false
            var rxVideo = 0
            var decodedVideo = 0
            var decodeErrors = 0
            var totalDecodeUs: UInt64 = 0
            var lastWidth = 0
            var lastHeight = 0
            var rxAudio = 0
            var rxCursor = 0
            var pongCount = 0
            var minRttMs: Double = .infinity
            var disconnectReason: String?
            var displays: [String] = []
        }

        final class BridgeBox: @unchecked Sendable {
            weak var bridge: VelaClientBridge?
        }

        let metrics = LiveMetrics()
        let bridgeBox = BridgeBox()
        let videoQueue = DispatchQueue(label: "app.vela.live-probe.video", qos: .userInteractive)

        let bridge = VelaClientBridge { event in
            switch event {
            case .connected(let remote, let peerFp):
                print("[mac-live-probe] connected remote=\(remote) fp=\(peerFp.prefix(16))...")
            case .disconnected(let reason):
                metrics.lock.withLock { metrics.disconnectReason = reason }
            case .controlJSON(let data):
                guard let msg = ProtocolCodec.decodeHostControl(data) else { return }
                switch msg {
                case .helloAck(let hostName, let w, let h, let scale, _, let codec):
                    metrics.lock.withLock {
                        metrics.gotHelloAck = true
                        metrics.hostName = hostName
                        metrics.lastWidth = Int(w)
                        metrics.lastHeight = Int(h)
                    }
                    print("[mac-live-probe] hello_ack host='\(hostName)' \(w)x\(h)@\(scale)x codec=\(codec.rawValue)")
                    if let caps = ProtocolCodec.clientCapabilities(
                        maxRefreshHz: 120,
                        formFactor: "desktop-macos",
                        displayPlacement: "right",
                        supportsHevc10Bit: true,
                        supportsHevc444: true,
                        supportsClientCursor: true,
                        supportsStylus: false
                    ) {
                        _ = bridgeBox.bridge?.sendControlJSON(caps)
                    }
                    if let audio = ProtocolCodec.audioControl(enabled: true) {
                        _ = bridgeBox.bridge?.sendControlJSON(audio)
                    }
                case .hostCapabilities(let os, let audioSupported, _, _):
                    metrics.lock.withLock { metrics.hostOs = os }
                    print("[mac-live-probe] host_caps os=\(os) audio=\(audioSupported)")
                case .hostDisplaysUpdate(let displays, let activeId, let virtualSupported):
                    let desc = displays.map { "\($0.id)(\($0.width)x\($0.height))" }
                    let shouldSwitch = metrics.lock.withLock { () -> Bool in
                        metrics.displays = desc
                        if !metrics.requestedDisplaySwitch && activeId != targetDisplay {
                            metrics.requestedDisplaySwitch = true
                            return true
                        }
                        return false
                    }
                    print("[mac-live-probe] displays active=\(activeId) virtual=\(virtualSupported) list=\(desc)")
                    if shouldSwitch, let cmd = ProtocolCodec.displayTargetControlJSON(target: targetDisplay) {
                        print("[mac-live-probe] requesting DisplayTargetControl(\(targetDisplay))")
                        _ = bridgeBox.bridge?.sendControlJSON(cmd)
                    }
                case .displayChanged(let w, let h, let scale, _, _, _):
                    metrics.lock.withLock {
                        metrics.lastWidth = Int(w)
                        metrics.lastHeight = Int(h)
                    }
                    print("[mac-live-probe] display_changed \(w)x\(h)@\(scale)x")
                case .pong(let clientTsUs, _, _, _):
                    let nowUs = UInt64(Date().timeIntervalSince1970 * 1_000_000.0)
                    let rttMs = Double(nowUs >= clientTsUs ? nowUs - clientTsUs : 0) / 1000.0
                    metrics.lock.withLock {
                        metrics.pongCount += 1
                        if rttMs < metrics.minRttMs { metrics.minRttMs = rttMs }
                    }
                default:
                    break
                }
            case .videoFrame(let frame):
                videoQueue.async {
                    let t0 = DispatchTime.now().uptimeNanoseconds
                    let outcome = metrics.decoder.decode(frame)
                    let dtUs = (DispatchTime.now().uptimeNanoseconds &- t0) / 1000
                    metrics.lock.withLock {
                        metrics.rxVideo += 1
                        switch outcome {
                        case .decoded(let pb, _):
                            metrics.decodedVideo += 1
                            metrics.totalDecodeUs += dtUs
                            metrics.lastWidth = CVPixelBufferGetWidth(pb)
                            metrics.lastHeight = CVPixelBufferGetHeight(pb)
                        case .needsKeyframe:
                            if let kf = ProtocolCodec.requestKeyframeJSON() {
                                _ = bridgeBox.bridge?.sendControlJSON(kf)
                            }
                        case .decodeError:
                            metrics.decodeErrors += 1
                            if let kf = ProtocolCodec.requestKeyframeJSON() {
                                _ = bridgeBox.bridge?.sendControlJSON(kf)
                            }
                        case .ignored:
                            break
                        }
                    }
                }
            case .audioFrame:
                metrics.lock.withLock { metrics.rxAudio += 1 }
            case .cursorUpdate:
                metrics.lock.withLock { metrics.rxCursor += 1 }
            default:
                break
            }
        }
        bridgeBox.bridge = bridge

        let connected = bridge.connect(candidatesCSV: addr, pinnedFingerprintHex: fp)
        XCTAssertTrue(connected, "Mac Viewer failed to connect to \(addr)")
        defer { bridge.disconnect() }

        let hello = try XCTUnwrap(ProtocolCodec.hello(
            clientName: "MacLiveProbe",
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: .landscape,
            preferCodec: .hevc,
            pairingToken: validToken,
            clientId: "mac-live-probe-\(UUID().uuidString.prefix(8))"
        ))
        XCTAssertTrue(bridge.sendControlJSON(hello))

        let start = Date()
        var lastPing = Date.distantPast
        while Date().timeIntervalSince(start) < durationSec {
            if Date().timeIntervalSince(lastPing) >= 1.5 {
                lastPing = Date()
                let tsUs = UInt64(Date().timeIntervalSince1970 * 1_000_000.0)
                if let ping = ProtocolCodec.ping(tsUs: tsUs) {
                    _ = bridge.sendControlJSON(ping)
                }
            }
            Thread.sleep(forTimeInterval: 0.05)
        }
        videoQueue.sync {}

        let elapsed = max(0.01, Date().timeIntervalSince(start))
        let summary = metrics.lock.withLock { () -> (Bool, Int, Int, Int, Double, Double, Int, Int, Double, Int, Int, String) in
            let avgMs = metrics.decodedVideo > 0 ? (Double(metrics.totalDecodeUs) / Double(metrics.decodedVideo) / 1000.0) : 0.0
            let fps = Double(metrics.decodedVideo) / elapsed
            let rtt = metrics.minRttMs.isFinite ? metrics.minRttMs : -1.0
            return (metrics.gotHelloAck, metrics.rxVideo, metrics.decodedVideo, metrics.decodeErrors, avgMs, fps, metrics.lastWidth, metrics.lastHeight, rtt, metrics.rxAudio, metrics.rxCursor, metrics.hostOs)
        }
        print(String(
            format: "[mac-live-probe] summary: ack=%@ os=%@ rx_video=%d decoded=%d decode_err=%d res=%dx%d avg_decode_ms=%.2f fps=%.1f min_rtt_ms=%.2f rx_audio=%d rx_cursor=%d",
            summary.0 ? "true" : "false", summary.11, summary.1, summary.2, summary.3, summary.6, summary.7, summary.4, summary.5, summary.8, summary.9, summary.10
        ))
        XCTAssertTrue(summary.0, "Expected HelloAck from remote host")
        XCTAssertGreaterThan(summary.2, 0, "Expected >0 Apple Silicon VideoToolbox decoded frames")
        XCTAssertEqual(summary.3, 0, "Expected 0 VideoToolbox decode errors")
    }

    // MARK: - Round 1 Security, Lifetime & Concurrency Regression Tests (MAC-01..MAC-08, F2)

    func testMAC01UpdaterURLCanonicalizationFailClosedTier1AndLocalSignerProvenance() async throws {
        // 1. Official release URL & CDN URL reject '..', '%2e%2e', '%2f', and non-Surfire/Vela paths
        XCTAssertTrue(
            VelaUpdater.isPinnedOfficialReleaseURL(
                URL(string: "https://github.com/Surfire/Vela/releases/download/v0.6.2/Vela-macos-arm64.zip")!
            )
        )
        XCTAssertTrue(
            VelaUpdater.isPinnedOfficialReleaseURL(
                URL(string: "https://github.com/surfire/vela/releases/download/v0.6.2/Vela-macos-arm64.zip")!
            )
        )
        for badRelease in [
            "https://github.com/Surfire/Vela/releases/../../EvilOrg/Repo/releases/download/v1/evil.zip",
            "https://github.com/Surfire/Vela/releases/%2e%2e/%2e%2e/EvilOrg/Repo/releases/download/v1/evil.zip",
            "https://github.com/Surfire/Vela/releases/%2E%2E/%2E%2E/EvilOrg/Repo/releases/download/v1/evil.zip",
            "https://github.com/Surfire/Vela/releases/download%2fv1/evil.zip",
            "https://github.com/OtherOrg/Vela/releases/download/v1/evil.zip",
            "https://github.com./Surfire/Vela/releases/download/v1/evil.zip",
        ] {
            if let url = URL(string: badRelease) {
                XCTAssertFalse(VelaUpdater.isPinnedOfficialReleaseURL(url), "Should reject pinned release URL: \(badRelease)")
            }
        }
        for badCdn in [
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/../../Evil/Repo@main/macos-stable.json",
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/%2e%2e/%2e%2e/Evil/Repo@main/macos-stable.json",
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/macos%2fstable.json",
        ] {
            if let url = URL(string: badCdn) {
                XCTAssertFalse(VelaUpdater.isAllowedCDNFeedURL(url), "Should reject CDN URL: \(badCdn)")
            }
        }

        // 2. validateMirrorPrefix rejects trailing-dot, non-canonical IPv4, loopback, private, and '%'
        for badMirror in [
            "https://127.0.0.1./",
            "https://localhost./",
            "https://sub.localhost/",
            "https://0x7f.0.0.1/",
            "https://0177.0.0.1/",
            "https://127.1/",
            "https://2130706433/",
            "https://[::1]/",
            "https://10.0.0.1/",
            "https://192.168.1.1/",
            "https://gh-proxy.org/%2e%2e/",
            "https://gh-proxy.org./",
        ] {
            XCTAssertNil(VelaUpdater.validateMirrorPrefix(badMirror), "Should reject mirror prefix: \(badMirror)")
        }

        // 3. selectManifestAssetURL and parseAndCompareManifest enforce pinned official Surfire/Vela on github.com
        let traversalReleasesJSON = Data("""
        [
          {
            "draft": false,
            "prerelease": false,
            "tag_name": "v9.9.9",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/../../Evil/Repo/releases/download/v9.9.9/vela-update-macos.json"}
            ]
          },
          {
            "draft": false,
            "prerelease": false,
            "tag_name": "v9.9.8",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Evil/Vela/releases/download/v9.9.8/vela-update-macos.json"}
            ]
          }
        ]
        """.utf8)
        XCTAssertNil(VelaUpdater.selectManifestAssetURL(fromReleasesJSON: traversalReleasesJSON, channel: .stable))

        let validSha = String(repeating: "ab", count: 32)
        let traversalManifestJSON = Data("""
        {
          "version": "9.0.0",
          "build": "900",
          "url": "https://github.com/Surfire/Vela/releases/%2e%2e/%2e%2e/Evil/Repo/releases/download/v9.0.0/Vela.zip",
          "sha256": "\(validSha)",
          "notes": "traversal"
        }
        """.utf8)
        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(traversalManifestJSON, channel: .stable, currentVersion: "0.1.0", currentBuild: "1")
        )

        // 4. parseAndCompareManifest fails closed whenever pinnedPublicKey is non-empty (even if requireSignature: false!)
        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let goodManifestData = Data("""
        {
          "version": "9.0.0",
          "build": "900",
          "url": "https://github.com/Surfire/Vela/releases/download/v9.0.0/Vela-macos-arm64.zip",
          "sha256": "\(validSha)",
          "notes": "signed release"
        }
        """.utf8)
        let validDetachedSig = try signingKey.signature(for: goodManifestData).base64EncodedString()

        XCTAssertThrowsError(
            try VelaUpdater.parseAndCompareManifest(
                goodManifestData,
                channel: .stable,
                currentVersion: "0.1.0",
                currentBuild: "1",
                pinnedPublicKey: pubHex,
                detachedSignature: nil,
                requireSignature: false
            )
        ) { err in
            XCTAssertTrue((err as? VelaUpdateError)?.isSecurityFailure == true)
        }

        let verifiedManifest = try XCTUnwrap(
            try VelaUpdater.parseAndCompareManifest(
                goodManifestData,
                channel: .stable,
                currentVersion: "0.1.0",
                currentBuild: "1",
                pinnedPublicKey: pubHex,
                detachedSignature: validDetachedSig
            )
        )
        XCTAssertTrue(verifiedManifest.isEd25519Verified(by: pubHex))

        // 5. Tier-1 direct GitHub check MUST fail over to signed Tier-2 CDN when .sig 404s (never accepts unsigned)
        let failoverUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "github.com" && url.path.hasSuffix(".sig") {
                    throw VelaUpdateError("暂未发布对应渠道的更新清单。", isSecurityFailure: false)
                }
                if url.host == "github.com" {
                    return goodManifestData
                }
                if url.host == "fastly.jsdelivr.net" && url.path.hasSuffix(".sig") {
                    return Data(validDetachedSig.utf8)
                }
                if url.host == "fastly.jsdelivr.net" {
                    return goodManifestData
                }
                throw VelaUpdateError("unexpected URL \(url.absoluteString)")
            },
            preferCDNRaceOverride: false
        )
        let failoverResult = try await failoverUpdater.checkForUpdates(channel: .stable)
        XCTAssertEqual(failoverResult.release?.version, "9.0.0")
        XCTAssertTrue(failoverResult.release?.isEd25519Verified(by: pubHex) == true)

        // 6. Tier-1 direct GitHub bad Ed25519 signature MUST throw security failure and NEVER fail over
        let badSigB64 = Data(repeating: 0xAA, count: 64).base64EncodedString()
        let badSigUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "github.com" && url.path.hasSuffix(".sig") {
                    return Data(badSigB64.utf8)
                }
                if url.host == "github.com" {
                    return goodManifestData
                }
                XCTFail("Must not fail over to CDN/mirror after Tier-1 cryptographic signature failure")
                throw VelaUpdateError("should not reach CDN")
            },
            preferCDNRaceOverride: false
        )
        do {
            _ = try await badSigUpdater.checkForUpdates(channel: .stable)
            XCTFail("Expected bad Tier-1 signature to throw security failure")
        } catch let err as VelaUpdateError {
            XCTAssertTrue(err.isSecurityFailure)
        }

        // 6b. CN race mode: cryptographic signature failure aborts race immediately and NEVER falls over to mirrors
        let badSigRaceUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "github.com" && url.path.hasSuffix(".sig") {
                    return Data(badSigB64.utf8)
                }
                if url.host == "github.com" {
                    return goodManifestData
                }
                if let host = url.host, VelaUpdater.allowedCDNHosts.contains(host) {
                    throw VelaUpdateError("cdn timeout", isSecurityFailure: false)
                }
                XCTFail("Must not fall over to mirrors after cryptographic signature failure in CN race mode")
                throw VelaUpdateError("should not reach mirrors")
            },
            preferCDNRaceOverride: true
        )
        do {
            _ = try await badSigRaceUpdater.checkForUpdates(channel: .stable)
            XCTFail("Expected bad signature in CN race mode to throw security failure")
        } catch let err as VelaUpdateError {
            XCTAssertTrue(err.isSecurityFailure)
        }

        // 7. .localSigner mode in installInPlace MUST refuse manifests lacking Ed25519 provenance
        let unverifiedManifest = VelaReleaseManifest(
            version: "9.0.0",
            build: "900",
            url: URL(string: "https://github.com/Surfire/Vela/releases/download/v9.0.0/Vela-macos-arm64.zip")!,
            sha256: validSha,
            notes: "forged"
        )
        XCTAssertFalse(unverifiedManifest.isEd25519Verified)
        XCTAssertThrowsError(
            try VelaUpdater.validateLocalSignerReleaseProvenance(unverifiedManifest, requiredPublicKeyHex: pubHex)
        ) { err in
            XCTAssertTrue((err as? VelaUpdateError)?.isSecurityFailure == true)
        }
        XCTAssertNoThrow(
            try VelaUpdater.validateLocalSignerReleaseProvenance(verifiedManifest, requiredPublicKeyHex: pubHex)
        )

        var dummyReq: SecRequirement?
        XCTAssertEqual(SecRequirementCreateWithString("identifier \"app.vela.host\"" as CFString, [], &dummyReq), errSecSuccess)
        let localSignerUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            signingModeOverride: .localSigner(requirement: try XCTUnwrap(dummyReq), bundleId: VelaUpdater.bundleIdentifier, signerName: VelaUpdater.localSignerCommonName)
        )
        do {
            _ = try await localSignerUpdater.installInPlace(unverifiedManifest)
            XCTFail("installInPlace in .localSigner mode must refuse unverified manifest before downloading")
        } catch let err as VelaUpdateError {
            XCTAssertTrue(err.isSecurityFailure)
        }
    }

    func testF2HostSessionControllerDeinitUnderActiveCallbacksAndDoubleStartSafety() throws {
        let certDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-f2-ctrl-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: certDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: certDir) }

        // 1. Calling start() twice stops the prior handle cleanly without leaking it
        let doubleStartCtrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: certDir.appendingPathComponent("profiles-1.json"))
        )
        let first = try XCTUnwrap(doubleStartCtrl.start(bindAddr: "127.0.0.1:0", certDir: certDir.path, enableP2P: false))
        let firstHandle = doubleStartCtrl.currentServerHandle()
        XCTAssertNotNil(firstHandle)

        let second = try XCTUnwrap(doubleStartCtrl.start(bindAddr: "127.0.0.1:0", certDir: certDir.path, enableP2P: false))
        let secondHandle = doubleStartCtrl.currentServerHandle()
        XCTAssertNotNil(secondHandle)
        XCTAssertNotEqual(firstHandle, secondHandle)
        XCTAssertGreaterThan(first.port, 0)
        XCTAssertGreaterThan(second.port, 0)
        doubleStartCtrl.stop()
        XCTAssertNil(doubleStartCtrl.currentServerHandle())

        // 2. Drop all strong references WITHOUT calling stop() while a loopback client streams
        //    FastInput + Ping callbacks -> must NOT crash with ARC resurrection or [weak self]-in-deinit!
        weak var weakCtrl: HostSessionController?
        let pongReceived = expectation(description: "loopback client received live Pong through CallbackBox before deinit")
        final class PongTracker: @unchecked Sendable {
            private let lock = NSLock()
            private var firedFirst = false
            private var countAfterMark = 0
            private var marked = false

            func onControl(_ data: Data, firstPong: () -> Void) {
                guard case .pong = ProtocolCodec.decodeHostControl(data) else { return }
                let shouldFireFirst: Bool = lock.withLock {
                    if marked { countAfterMark += 1 }
                    guard !firedFirst else { return false }
                    firedFirst = true
                    return true
                }
                if shouldFireFirst { firstPong() }
            }

            func markPostDeinit() {
                lock.withLock {
                    marked = true
                    countAfterMark = 0
                }
            }

            var postDeinitPongs: Int {
                lock.withLock { countAfterMark }
            }
        }
        let pongTracker = PongTracker()
        let bridge = VelaClientBridge { event in
            if case let .controlJSON(data) = event {
                pongTracker.onControl(data) { pongReceived.fulfill() }
            }
        }
        defer { bridge.disconnect() }

        let sendDone = DispatchGroup()
        do {
            let ctrl = HostSessionController(
                workspaceProfileStore: WorkspaceProfileStore(fileURL: certDir.appendingPathComponent("profiles-2.json"))
            )
            weakCtrl = ctrl
            let started = try XCTUnwrap(ctrl.start(bindAddr: "127.0.0.1:0", certDir: certDir.path, enableP2P: false))
            let token = ctrl.pairingToken
            XCTAssertTrue(
                bridge.connect(
                    candidatesCSV: "127.0.0.1:\(started.port)",
                    pinnedFingerprintHex: started.fingerprint
                )
            )
            if let hello = ProtocolCodec.hello(
                clientName: "F2StressClient",
                width: 1280,
                height: 720,
                scale: 1,
                orientation: .landscape,
                preferCodec: .hevc,
                pairingToken: token
            ) {
                _ = bridge.sendControlJSON(hello)
            }
            if let ping = ProtocolCodec.ping(tsUs: 42_000) {
                _ = bridge.sendControlJSON(ping)
            }
            wait(for: [pongReceived], timeout: 3.0)

            // Stream active FastInput + Ping traffic concurrently across the deinit boundary
            sendDone.enter()
            DispatchQueue.global(qos: .userInteractive).async {
                defer { sendDone.leave() }
                for i in 0..<100 {
                    _ = bridge.sendFastInput(op: .pointerMove, flags: 0, a: Float(i) / 100.0, b: 0.5)
                    if let ping = ProtocolCodec.ping(tsUs: UInt64(i + 1) * 1000) {
                        _ = bridge.sendControlJSON(ping)
                    }
                    usleep(1_000)
                }
            }
            usleep(10_000)
            // Intentionally exit scope WITHOUT calling ctrl.stop() -> invokes HostSessionController.deinit!
        }

        // Wait briefly for any in-flight workQueue handler to unwind so deinit runs deterministically
        let deadline = Date().addingTimeInterval(3.0)
        while weakCtrl != nil && Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.01))
        }
        XCTAssertNil(weakCtrl, "HostSessionController must deallocate cleanly without retain cycle or crash")
        _ = sendDone.wait(timeout: .now() + 2.0)

        // After deinit called vela_server_stop, further Pings must receive zero Pongs
        pongTracker.markPostDeinit()
        if let postPing = ProtocolCodec.ping(tsUs: 999_999) {
            _ = bridge.sendControlJSON(postPing)
        }
        Thread.sleep(forTimeInterval: 0.08)
        XCTAssertEqual(pongTracker.postDeinitPongs, 0, "Stopped HostSessionController must emit zero callbacks after deinit")
    }

    func testMAC02VirtualDisplayManagerLazyTeardownGenerationGatesConcurrentReconnect() {
        let manager = VirtualDisplayManager()
        let initial = manager.ensureDisplay(physWidth: 1280, physHeight: 720, scale: 2, orientation: .landscape)
        defer { _ = manager.teardownNow() }

        final class TeardownTracker: @unchecked Sendable {
            let lock = NSLock()
            var beforeStarted = false
            var beforeFinished = false
            var afterCalled = false
            let beforeStartedSem = DispatchSemaphore(value: 0)
            let beforeFinishedSem = DispatchSemaphore(value: 0)
        }
        let tracker = TeardownTracker()

        // 1. Schedule lazy teardown(0.05s) with a 60ms beforeTeardown; race ensureDisplay concurrently
        //    right after beforeTeardown begins -> newly ensured display MUST survive!
        manager.scheduleLazyTeardown(
            afterSeconds: 0.05,
            beforeTeardown: {
                tracker.lock.withLock { tracker.beforeStarted = true }
                tracker.beforeStartedSem.signal()
                Thread.sleep(forTimeInterval: 0.06)
                tracker.lock.withLock { tracker.beforeFinished = true }
                tracker.beforeFinishedSem.signal()
            },
            afterTeardown: {
                tracker.lock.withLock { tracker.afterCalled = true }
            }
        )

        XCTAssertEqual(tracker.beforeStartedSem.wait(timeout: .now() + 2.0), .success)
        let staleGen = manager.currentTeardownGeneration

        // Reconnect while beforeTeardown is mid-flight!
        let reconnected = manager.ensureDisplay(physWidth: 1280, physHeight: 720, scale: 2, orientation: .landscape)
        XCTAssertNotEqual(manager.currentTeardownGeneration, staleGen)

        // Wait until the stale lazy teardown finishes running beforeTeardown and calls teardownNow(expectedGeneration:)
        XCTAssertEqual(tracker.beforeFinishedSem.wait(timeout: .now() + 2.0), .success)
        Thread.sleep(forTimeInterval: 0.05)

        XCTAssertFalse(tracker.lock.withLock { tracker.afterCalled }, "Stale lazy teardown must NOT execute teardown after reconnect")
        XCTAssertFalse(manager.teardownNow(expectedGeneration: staleGen), "teardownNow(expectedGeneration:) must reject stale generation")
        if initial != nil {
            XCTAssertNotNil(reconnected)
            XCTAssertNotNil(manager.displayID, "Newly ensured CGVirtualDisplay must survive stale lazy teardown")
        }

        // 2. Cancelling before the timer fires must skip beforeTeardown completely
        final class Counter: @unchecked Sendable {
            let lock = NSLock()
            var value = 0
        }
        let cancelledBeforeCalls = Counter()
        manager.scheduleLazyTeardown(
            afterSeconds: 0.05,
            beforeTeardown: {
                cancelledBeforeCalls.lock.withLock { cancelledBeforeCalls.value += 1 }
            }
        )
        _ = manager.ensureDisplay(physWidth: 1280, physHeight: 720, scale: 2, orientation: .landscape)
        Thread.sleep(forTimeInterval: 0.12)
        XCTAssertEqual(cancelledBeforeCalls.lock.withLock { cancelledBeforeCalls.value }, 0)

        // 3. Matching expectedGeneration tears down cleanly
        let currentGen = manager.currentTeardownGeneration
        XCTAssertTrue(manager.teardownNow(expectedGeneration: currentGen))
        XCTAssertNil(manager.displayID)
    }

    func testCaptureReportsActualHEVCGopConfiguration() throws {
        let pipeline = CapturePipeline(callbacks: EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, _, _ in },
            onStill: { _, _, _, _, _, _ in }
        ))
        let prefix = "VideoToolbox GOP codec=\(VelaVideoCodec.hevc.rawValue) size=704x400 "
        let log = VelaDiagnosticLog.shared
        let previous = log.recentLinesSnapshot().last { $0.contains(prefix) }
        let mode = try pipeline.configureEncoder(width: 704, height: 400, codec: .hevc,
                                                 colorMode: .sdr8Bit420, expectedGen: pipeline.currentLifecycleGeneration)
        XCTAssertNotNil(mode)
        let line = try XCTUnwrap(log.recentLinesSnapshot().last { $0.contains(prefix) })
        XCTAssertNotEqual(line, previous)
        XCTAssertTrue(line.contains("set=") && line.contains("read="), line)
        if line.contains("set=0 read=0 open=false")
            || line.contains("set=\(kVTPropertyNotSupportedErr) read=\(kVTPropertyNotSupportedErr) open=unknown closed_by_no_reordering=true")
        {
            XCTAssertTrue(line.contains("INFO"), line)
        } else {
            XCTAssertTrue(line.contains("WARN"), line)
        }
    }

    func testVideoToolboxGopLogLevelClassification() {
        // 1. Explicitly closed GOP reported by VideoToolbox -> INFO
        XCTAssertEqual(
            CapturePipeline.videoToolboxGopLogLevel(
                setStatus: noErr,
                readStatus: noErr,
                isOpen: false,
                allowFrameReorderingDisabled: true
            ),
            "INFO"
        )
        let closedEntry = CapturePipeline.videoToolboxGopLogEntry(
            codec: .hevc,
            width: 2664,
            height: 1260,
            setStatus: noErr,
            readStatus: noErr,
            isOpen: false,
            allowFrameReorderingDisabled: false
        )
        XCTAssertEqual(closedEntry.level, "INFO")
        XCTAssertEqual(closedEntry.message, "VideoToolbox GOP codec=Hevc size=2664x1260 set=0 read=0 open=false")

        // 2. Apple Silicon HEVC (-12900 / kVTPropertyNotSupportedErr) with AllowFrameReordering == false -> INFO + note
        XCTAssertEqual(
            CapturePipeline.videoToolboxGopLogLevel(
                setStatus: kVTPropertyNotSupportedErr,
                readStatus: kVTPropertyNotSupportedErr,
                isOpen: nil,
                allowFrameReorderingDisabled: true
            ),
            "INFO"
        )
        let appleSiliconEntry = CapturePipeline.videoToolboxGopLogEntry(
            codec: .hevc,
            width: 2664,
            height: 1260,
            setStatus: kVTPropertyNotSupportedErr,
            readStatus: kVTPropertyNotSupportedErr,
            isOpen: nil,
            allowFrameReorderingDisabled: true
        )
        XCTAssertEqual(appleSiliconEntry.level, "INFO")
        XCTAssertEqual(
            appleSiliconEntry.message,
            "VideoToolbox GOP codec=Hevc size=2664x1260 set=-12900 read=-12900 open=unknown closed_by_no_reordering=true"
        )

        // 3. -12900 with frame reordering still enabled -> WARN (cannot assume closed GOP)
        let reorderingEnabledEntry = CapturePipeline.videoToolboxGopLogEntry(
            codec: .hevc,
            width: 2664,
            height: 1260,
            setStatus: kVTPropertyNotSupportedErr,
            readStatus: kVTPropertyNotSupportedErr,
            isOpen: nil,
            allowFrameReorderingDisabled: false
        )
        XCTAssertEqual(reorderingEnabledEntry.level, "WARN")
        XCTAssertFalse(reorderingEnabledEntry.message.contains("closed_by_no_reordering=true"))

        // 4. Open GOP explicitly reported as true -> WARN
        XCTAssertEqual(
            CapturePipeline.videoToolboxGopLogLevel(
                setStatus: noErr,
                readStatus: noErr,
                isOpen: true,
                allowFrameReorderingDisabled: true
            ),
            "WARN"
        )
        XCTAssertEqual(
            CapturePipeline.videoToolboxGopLogLevel(
                setStatus: kVTPropertyNotSupportedErr,
                readStatus: noErr,
                isOpen: true,
                allowFrameReorderingDisabled: true
            ),
            "WARN"
        )

        // 5. Real unexpected error codes or asymmetric statuses -> WARN
        XCTAssertEqual(
            CapturePipeline.videoToolboxGopLogLevel(
                setStatus: kVTParameterErr,
                readStatus: kVTParameterErr,
                isOpen: nil,
                allowFrameReorderingDisabled: true
            ),
            "WARN"
        )
        XCTAssertEqual(
            CapturePipeline.videoToolboxGopLogLevel(
                setStatus: noErr,
                readStatus: kVTPropertyNotSupportedErr,
                isOpen: nil,
                allowFrameReorderingDisabled: true
            ),
            "WARN"
        )
        XCTAssertEqual(
            CapturePipeline.videoToolboxGopLogLevel(
                setStatus: noErr,
                readStatus: noErr,
                isOpen: nil,
                allowFrameReorderingDisabled: true
            ),
            "WARN"
        )
    }

    func testMAC04CapturePipelineEncoderGenerationFenceAndDeinitInvalidation() async throws {
        let callbacks = EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, _, _ in },
            onStill: { _, _, _, _, _, _ in }
        )

        // 1. Race stale gen-1 recovery against gen-2 orientation/resolution switch -> latest generation wins
        let pipeline = CapturePipeline(callbacks: callbacks)
        let startedGen1 = try await pipeline.enqueueSerializedLifecycleStartWithGeneration(
            prepare: { gen, _ in
                _ = try pipeline.configureEncoder(width: 640, height: 360, codec: .hevc, colorMode: .sdr8Bit420, expectedGen: gen)
                return gen
            },
            activate: { _ in },
            startResource: { _ in },
            cleanup: { _ in }
        ).value
        XCTAssertTrue(startedGen1)
        let gen1 = pipeline.currentLifecycleGeneration
        let snap1 = pipeline.activeEncoderSnapshot
        XCTAssertTrue(snap1.hasSession)
        XCTAssertEqual(snap1.generation, gen1)
        XCTAssertEqual(snap1.width, 640)
        XCTAssertEqual(snap1.height, 360)

        // Trigger gen-2 resolution switch (landscape 1280x720) while racing a stale gen-1 recovery
        let gen2Task = pipeline.enqueueSerializedLifecycleStartWithGeneration(
            prepare: { gen, _ in
                _ = try pipeline.configureEncoder(width: 1280, height: 720, codec: .hevc, colorMode: .sdr8Bit420, expectedGen: gen)
                return gen
            },
            activate: { _ in },
            startResource: { _ in },
            cleanup: { _ in }
        )

        let recoveryDone = expectation(description: "stale gen-1 recovery finishes without overwriting gen-2")
        final class BoolBox: @unchecked Sendable {
            let lock = NSLock()
            var value = false
        }
        let staleApplied = BoolBox()
        pipeline.enqueueCompressionRecovery(
            width: 640,
            height: 360,
            codec: .hevc,
            colorMode: .sdr8Bit420,
            expectedGen: gen1
        ) { applied in
            staleApplied.lock.withLock { staleApplied.value = applied }
            recoveryDone.fulfill()
        }

        let startedGen2 = try await gen2Task.value
        await fulfillment(of: [recoveryDone], timeout: 3.0)
        XCTAssertTrue(startedGen2)
        XCTAssertFalse(staleApplied.lock.withLock { staleApplied.value }, "Stale gen-1 recovery must be rejected")

        let gen2 = pipeline.currentLifecycleGeneration
        let snap2 = pipeline.activeEncoderSnapshot
        XCTAssertTrue(snap2.hasSession)
        XCTAssertEqual(snap2.generation, gen2)
        XCTAssertEqual(snap2.width, 1280)
        XCTAssertEqual(snap2.height, 720)
        await pipeline.stop()

        // 2. Deallocating CapturePipeline after configureEncoder MUST invalidate VTCompressionSession in deinit
        final class InvalidateCount: @unchecked Sendable {
            let lock = NSLock()
            var count = 0
        }
        let invalidated = InvalidateCount()
        weak var weakPipe: CapturePipeline?
        do {
            let transient = CapturePipeline(callbacks: callbacks)
            weakPipe = transient
            transient.onEncoderInvalidatedForTest = {
                invalidated.lock.withLock { invalidated.count += 1 }
            }
            let gen = transient.currentLifecycleGeneration
            let mode = try transient.configureEncoder(width: 640, height: 360, codec: .hevc, colorMode: .sdr8Bit420, expectedGen: gen)
            XCTAssertNotNil(mode)
            XCTAssertTrue(transient.activeEncoderSnapshot.hasSession)
            // Drop without calling stop() -> deinit must invalidate VTCompressionSession!
        }
        XCTAssertNil(weakPipe)
        XCTAssertEqual(invalidated.lock.withLock { invalidated.count }, 1, "VTCompressionSession must be invalidated on CapturePipeline deinit")
    }

    func testMAC08InputAndAXEngineSafeCFCastsHidGuardOnTextCommitAndNonBlockingFastQueue() {
        // 1. Safe CF downcasts reject CFNull, CFString, and mismatched AXValue subtypes without SIGTRAP
        XCTAssertNil(InputAndAXEngine.safeAXUIElement(from: nil))
        XCTAssertNil(InputAndAXEngine.safeAXUIElement(from: kCFNull))
        XCTAssertNil(InputAndAXEngine.safeAXUIElement(from: "not-an-element" as CFString))
        XCTAssertNotNil(InputAndAXEngine.safeAXUIElement(from: AXUIElementCreateSystemWide()))

        XCTAssertNil(InputAndAXEngine.safeAXPoint(from: nil))
        XCTAssertNil(InputAndAXEngine.safeAXPoint(from: kCFNull))
        XCTAssertNil(InputAndAXEngine.safeAXPoint(from: "not-a-point" as CFString))
        XCTAssertNil(InputAndAXEngine.safeAXSize(from: kCFNull))

        var rect = CGRect(x: 1, y: 2, width: 3, height: 4)
        let rectVal = AXValueCreate(.cgRect, &rect)
        XCTAssertNil(InputAndAXEngine.safeAXPoint(from: rectVal), "AXValue(.cgRect) must not decode as .cgPoint")
        XCTAssertNil(InputAndAXEngine.safeAXSize(from: rectVal), "AXValue(.cgRect) must not decode as .cgSize")

        var pt = CGPoint(x: 123, y: 456)
        let ptVal = AXValueCreate(.cgPoint, &pt)
        XCTAssertEqual(InputAndAXEngine.safeAXPoint(from: ptVal), CGPoint(x: 123, y: 456))

        var sz = CGSize(width: 320, height: 240)
        let szVal = AXValueCreate(.cgSize, &sz)
        XCTAssertEqual(InputAndAXEngine.safeAXSize(from: szVal), CGSize(width: 320, height: 240))

        // 2. injectUnicodeText enforces 1.5s HID guard (does NOT touch NSPasteboard or inject CGEvents while Mac HID active)
        let activeHidEngine = InputAndAXEngine(hidIdleProvider: { 0.25 })
        let pbBefore = NSPasteboard.general.changeCount
        let bulkText = String(repeating: "你好世界Vela", count: 30) // >100 UTF-16 -> would use TransientClipboard if ungated
        let activeHidResult = activeHidEngine.injectUnicodeText(bulkText, bracketedPasteIfMultiline: true)
        XCTAssertEqual(activeHidResult, .blockedByLocalHid)
        XCTAssertFalse(activeHidResult.didInject)
        XCTAssertEqual(NSPasteboard.general.changeCount, pbBefore, "Active Mac HID must block injectUnicodeText from mutating NSPasteboard")

        // 3. inputFastQueue click handling returns <5ms even while axQueue is completely blocked!
        let axBlocker = DispatchSemaphore(value: 0)
        let axEntered = DispatchSemaphore(value: 0)
        activeHidEngine.testEnqueueOnAxQueue {
            axEntered.signal()
            _ = axBlocker.wait(timeout: .now() + 2.0)
        }
        XCTAssertEqual(axEntered.wait(timeout: .now() + 1.0), .success)
        defer { axBlocker.signal() }

        let fastQueue = DispatchQueue(label: "test.vela.input.fast", qos: .userInteractive)
        let bounds = CGRect(x: 0, y: 0, width: 1440, height: 900)
        let fastDone = expectation(description: "inputFastQueue click returns without blocking on axQueue")
        final class TimingBox: @unchecked Sendable {
            let lock = NSLock()
            var elapsedMs: Double = .infinity
            var result: InputAndAXEngine.PointerButtonDispatchResult = .handled
        }
        let timing = TimingBox()

        fastQueue.async {
            let t0 = DispatchTime.now().uptimeNanoseconds
            let res = activeHidEngine.dispatchPointerButton(
                xNorm: 0.5,
                yNorm: 0.5,
                button: .left,
                down: true,
                useCurrentPos: false,
                displayBounds: bounds,
                forceBorrow: false,
                onAsyncSemanticResult: { _ in }
            )
            let dtMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1_000_000.0
            timing.lock.withLock {
                timing.elapsedMs = dtMs
                timing.result = res
            }
            fastDone.fulfill()
        }

        wait(for: [fastDone], timeout: 1.0)
        let snap = timing.lock.withLock { (timing.elapsedMs, timing.result) }
        XCTAssertEqual(snap.1, .deferredSemanticPress)
        XCTAssertLessThan(snap.0, 5.0, "inputFastQueue click handling must return <5ms even while axQueue is saturated (took \(snap.0)ms)")
    }

    // MARK: - Round 2 Host Upgrades Regression Tests (V-INP-1/3, V-CUR-8, V-CLIP-6, V-FILE-7, f3, f5, f8, VELA-R2-004/006)

    func testR2InputAndAXEngineResetPressedButtonsMultiButtonEdgeClampAndIdePaste() {
        final class EventCollector: @unchecked Sendable {
            let lock = NSLock()
            var events: [InputAndAXEngine.PostedSyntheticEvent] = []
            func append(_ ev: InputAndAXEngine.PostedSyntheticEvent) { lock.withLock { events.append(ev) } }
            func clear() { lock.withLock { events.removeAll() } }
            func snapshot() -> [InputAndAXEngine.PostedSyntheticEvent] { lock.withLock { events } }
        }

        let collector = EventCollector()
        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 })
        engine.syntheticEventInterceptorForTest = { collector.append($0) }
        let bounds = CGRect(x: 100, y: 50, width: 1920, height: 1080)

        // An idle stop must not inject a global key event or open another event source.
        let initialGeneration = engine.syntheticEventSourceGenerationForTest
        engine.resetPressedButtons()
        XCTAssertTrue(collector.snapshot().isEmpty)
        XCTAssertEqual(engine.syntheticEventSourceGenerationForTest, initialGeneration)
        collector.clear()

        // 1. Hold Shift (56) + A (0) AND concurrent Left + Right mouse buttons, then resetPressedButtons()
        XCTAssertTrue(engine.handleKey(macKeycode: 56, modifiers: 0x01, down: true))
        XCTAssertTrue(engine.handleKey(macKeycode: 0, modifiers: 0x01, down: true))
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.5, yNorm: 0.5, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.5, yNorm: 0.5, button: .right, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        collector.clear()

        engine.resetPressedButtons()
        let resetEvents = collector.snapshot()

        // Must emit key/modifier releases with empty flags: non-modifier A (0) strictly BEFORE modifier Shift (56),
        // followed by the unconditional empty .flagsChanged(0, 0) flush.
        let keyAndModifierReleases = resetEvents.compactMap { ev -> (UInt16, UInt64)? in
            switch ev {
            case let .key(code, down, flags) where !down:
                return (code, flags)
            case let .flagsChanged(code, flags) where code != 0:
                return (code, flags)
            default:
                return nil
            }
        }
        XCTAssertEqual(keyAndModifierReleases.map(\.0), [0, 56], "Non-modifier keys must release before modifier keys")
        XCTAssertEqual(keyAndModifierReleases.map(\.1), [0, 0], "Synthetic key/modifier releases must carry empty CGEventFlags")

        // Must emit BOTH leftMouseUp and rightMouseUp with empty modifier flags
        let mouseUpTypes = resetEvents.compactMap { ev -> UInt32? in
            if case let .mouse(typeRaw, _, _, _, flagsRaw) = ev {
                XCTAssertEqual(flagsRaw, 0, "Reset mouse-up must carry empty modifier flags")
                return typeRaw
            }
            return nil
        }
        XCTAssertEqual(
            mouseUpTypes,
            [CGEventType.leftMouseUp.rawValue, CGEventType.rightMouseUp.rawValue],
            "Both concurrently held Left and Right mouse buttons must be released on reset"
        )
        XCTAssertTrue(
            resetEvents.contains(.flagsChanged(keycode: 0, flagsRaw: 0)),
            "resetPressedButtons must flush empty .flagsChanged"
        )

        collector.clear()
        engine.resetPressedButtons()
        XCTAssertTrue(collector.snapshot().isEmpty, "Releasing held keys must not re-arm the modifier flush")

        // 2. Concurrent multi-button independent release: releasing Left leaves Right held until reset
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.25, yNorm: 0.25, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.25, yNorm: 0.25, button: .right, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.25, yNorm: 0.25, button: .left, down: false, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        collector.clear()
        engine.resetPressedButtons()
        let remainingMouseUps = collector.snapshot().compactMap { ev -> UInt32? in
            if case let .mouse(typeRaw, _, _, _, _) = ev { return typeRaw }
            return nil
        }
        XCTAssertEqual(remainingMouseUps, [CGEventType.rightMouseUp.rawValue])

        // 3. mapNormalized(1.0, 1.0, in: rect) satisfies rect.contains(pt) and equals (maxX - 1, maxY - 1)
        let edgePt = engine.mapNormalized(1.0, 1.0, in: bounds)
        XCTAssertEqual(edgePt, CGPoint(x: bounds.maxX - 1, y: bounds.maxY - 1))
        XCTAssertTrue(bounds.contains(edgePt))

        let degenerate = CGRect(x: 40, y: 60, width: 0, height: 0)
        XCTAssertEqual(engine.mapNormalized(1.0, 1.0, in: degenerate), CGPoint(x: 40, y: 60))

        // 4. Multiline IDE / Electron pastes route to .transientClipboardPaste when bracketedPasteIfMultiline == true
        let ideBundles = [
            "com.microsoft.VSCode",
            "com.microsoft.VSCodeInsiders",
            "com.todesktop.230313mzl4w4u92",
            "com.exafunction.windsurf",
            "com.google.antigravity",
            "com.jetbrains.intellij",
            "com.apple.dt.Xcode",
        ]
        for bid in ideBundles {
            let route = InputAndAXEngine.planTextInjection(
                text: "rm -rf a\r\necho b",
                bundleId: bid,
                bracketedPasteIfMultiline: true,
                canUseAX: false
            )
            XCTAssertEqual(
                route,
                .transientClipboardPaste(text: "rm -rf a\necho b"),
                "Expected multiline paste in \(bid) to use transient clipboard paste"
            )
        }
        // Electron apps (VS Code, Orca, etc.) bypass unreliable Tier-1 AX and Tier-2 CGEventUnicode
        // and route directly to Tier-3 transient clipboard Cmd+V.
        XCTAssertEqual(
            InputAndAXEngine.planTextInjection(
                text: "echo hi",
                bundleId: "com.microsoft.VSCode",
                bracketedPasteIfMultiline: true,
                canUseAX: false
            ),
            .transientClipboardPaste(text: "echo hi")
        )
        XCTAssertEqual(
            InputAndAXEngine.planTextInjection(
                text: "a\nb",
                bundleId: "com.microsoft.VSCode",
                bracketedPasteIfMultiline: false,
                canUseAX: false
            ),
            .transientClipboardPaste(text: "a\nb")
        )
    }

    func testOrcaAndGenericElectronRouteToTransientClipboardWithZeroPiiLogsAndSafeRestore() throws {
        // 1. Orca (com.stablyai.orca) bypasses Tier-1 AX & Tier-2 CGEventUnicode for all commits
        XCTAssertEqual(
            InputAndAXEngine.planTextInjection(
                text: "你好",
                bundleId: "com.stablyai.orca",
                bracketedPasteIfMultiline: true,
                canUseAX: true
            ),
            .transientClipboardPaste(text: "你好")
        )
        XCTAssertEqual(
            InputAndAXEngine.planTextInjection(
                text: "hello\r\nworld",
                bundleId: "com.stablyai.orca",
                bracketedPasteIfMultiline: true,
                canUseAX: true
            ),
            .transientClipboardPaste(text: "hello\nworld")
        )
        // Chromium browser non-ASCII text (Chinese/voice) routes to Tier-3 transient clipboard
        XCTAssertEqual(
            InputAndAXEngine.planTextInjection(
                text: "语音输入测试",
                bundleId: "com.google.Chrome",
                bracketedPasteIfMultiline: true,
                canUseAX: true
            ),
            .transientClipboardPaste(text: "语音输入测试")
        )

        // 2. isElectronAppBundle(at:) detects Electron Framework without touching real user apps
        let fm = FileManager.default
        let tmpRoot = fm.temporaryDirectory.appendingPathComponent("vela-electron-probe-\(UUID().uuidString)", isDirectory: true)
        let fakeElectronApp = tmpRoot.appendingPathComponent("FakeElectron.app", isDirectory: true)
        let fakeNativeApp = tmpRoot.appendingPathComponent("FakeNative.app", isDirectory: true)
        defer { try? fm.removeItem(at: tmpRoot) }
        try fm.createDirectory(
            at: fakeElectronApp.appendingPathComponent("Contents/Frameworks/Electron Framework.framework", isDirectory: true),
            withIntermediateDirectories: true
        )
        try fm.createDirectory(at: fakeNativeApp.appendingPathComponent("Contents/MacOS", isDirectory: true), withIntermediateDirectories: true)
        XCTAssertTrue(InputAndAXEngine.isElectronAppBundle(at: fakeElectronApp))
        XCTAssertFalse(InputAndAXEngine.isElectronAppBundle(at: fakeNativeApp))
        XCTAssertFalse(InputAndAXEngine.isElectronAppBundle(at: nil))

        // 3. Generic Electron app routes directly to Tier-3 even if AX claims settable/success,
        //    propagates real paste failure honestly, and emits zero-PII diagnostic logs.
        final class LogSink: @unchecked Sendable {
            private let lock = NSLock()
            var entries: [(level: String, message: String)] = []
            var axInsertCount = 0
            var cgEventCount = 0
            var clipboardCount = 0
            var nextPasteResult: InputAndAXEngine.TextInjectionResult = .injected(.transientClipboardPaste(text: ""))

            func log(_ level: String, _ message: String) { lock.withLock { entries.append((level, message)) } }
            func incAx() { lock.withLock { axInsertCount += 1 } }
            func incCg() { lock.withLock { cgEventCount += 1 } }
            func takePasteResult(for text: String) -> InputAndAXEngine.TextInjectionResult {
                lock.withLock {
                    clipboardCount += 1
                    if case .injected = nextPasteResult {
                        return .injected(.transientClipboardPaste(text: text))
                    }
                    return nextPasteResult
                }
            }
            func setNextPasteResult(_ r: InputAndAXEngine.TextInjectionResult) { lock.withLock { nextPasteResult = r } }
        }

        let sink = LogSink()
        let secretInput = "绝密语音口令_NEVER_LOG_THIS_12345"
        let deps = InputAndAXEngine.TextInjectionDependencies(
            frontmostApp: { (9001, "com.acme.customchat") },
            queryFocusedAX: {
                InputAndAXEngine.AXTextFocusSnapshot(
                    focusedPid: 9001,
                    focusedBundleId: "com.acme.customchat",
                    canUseAX: true,
                    tryAXInsert: { _ in
                        sink.incAx()
                        return true
                    }
                )
            },
            dispatchCGEventUnicode: { _, _ in
                sink.incCg()
                return true
            },
            dispatchTransientClipboardPaste: { text, _, _, _ in
                sink.takePasteResult(for: text)
            },
            isElectronBundle: { _, bundleId in bundleId == "com.acme.customchat" },
            diagnosticLogger: { level, msg in sink.log(level, msg) }
        )
        let engine = InputAndAXEngine(hidIdleProvider: { 5.0 }, textInjectionDeps: deps)
        let okRes = engine.injectUnicodeText(secretInput, bracketedPasteIfMultiline: true)
        XCTAssertEqual(okRes, .injected(.transientClipboardPaste(text: secretInput)))
        XCTAssertEqual(sink.axInsertCount, 0, "Electron app must bypass Tier-1 AXSelectedText")
        XCTAssertEqual(sink.cgEventCount, 0, "Electron app must bypass Tier-2 CGEventUnicode")
        XCTAssertEqual(sink.clipboardCount, 1)

        // Propagate Cmd+V failure honestly instead of falsely reporting .injected
        sink.setNextPasteResult(.failed(reason: "cmd_v_event_failed"))
        let failRes = engine.injectUnicodeText(secretInput, bracketedPasteIfMultiline: true)
        XCTAssertEqual(failRes, .failed(reason: "cmd_v_event_failed"))
        XCTAssertFalse(failRes.didInject)
        XCTAssertFalse(failRes.shouldNotifyFocusRequired)

        // Propagate main-thread HID block honestly
        sink.setNextPasteResult(.blockedByLocalHid)
        let hidRes = engine.injectUnicodeText(secretInput, bracketedPasteIfMultiline: true)
        XCTAssertEqual(hidRes, .blockedByLocalHid)
        XCTAssertTrue(hidRes.shouldNotifyFocusRequired)

        // Zero-PII assertion: no diagnostic log line may contain user plaintext
        XCTAssertEqual(sink.entries.count, 3)
        XCTAssertTrue(sink.entries[0].message.contains("tier=TransientClipboard"))
        XCTAssertTrue(sink.entries[0].message.contains("bundleId=com.acme.customchat"))
        XCTAssertTrue(sink.entries[0].message.contains("electron=true"))
        XCTAssertTrue(sink.entries[0].message.contains("utf16=\(secretInput.utf16.count)"))
        XCTAssertTrue(sink.entries[0].message.contains("result=injected"))
        XCTAssertEqual(sink.entries[1].level, "WARN")
        XCTAssertTrue(sink.entries[1].message.contains("result=failed:cmd_v_event_failed"))
        XCTAssertEqual(sink.entries[2].level, "WARN")
        XCTAssertTrue(sink.entries[2].message.contains("result=blockedByLocalHid"))
        for entry in sink.entries {
            XCTAssertFalse(entry.message.contains(secretInput), "Diagnostic logs must never contain user input text")
            XCTAssertFalse(entry.message.contains("NEVER_LOG_THIS"))
        }

        // 4. TransientClipboardCoordinator preserves original clipboard across rapid chained pastes
        //    and respects external user copies.
        let coord = InputAndAXEngine.TransientClipboardCoordinator<String>()
        var pbValue = "ORIG"
        var pbChange = 10

        let t1 = coord.beginPaste(
            currentChangeCount: pbChange,
            readItems: { [pbValue] },
            writeTransient: {
                pbValue = "你好"
                pbChange += 1
                return pbChange
            }
        )
        // Rapid second IME commit before t1 restores: must preserve "ORIG", NOT "你好"!
        let t2 = coord.beginPaste(
            currentChangeCount: pbChange,
            readItems: { [pbValue] },
            writeTransient: {
                pbValue = "世界"
                pbChange += 1
                return pbChange
            }
        )
        let staleRestore = coord.takeItemsForRestore(generation: t1.generation, expectedChangeCount: t1.expectedChangeCount, currentChangeCount: pbChange)
        XCTAssertFalse(staleRestore.shouldRestore, "Superseded paste generation must not restore")
        let finalRestore = coord.takeItemsForRestore(generation: t2.generation, expectedChangeCount: t2.expectedChangeCount, currentChangeCount: pbChange)
        XCTAssertTrue(finalRestore.shouldRestore)
        XCTAssertEqual(finalRestore.items, ["ORIG"], "Chained transient pastes must restore the user's original clipboard")

        // External copy during transient paste window cancels restore (user's new copy wins)
        pbValue = "ORIG2"
        let t3 = coord.beginPaste(
            currentChangeCount: pbChange,
            readItems: { [pbValue] },
            writeTransient: {
                pbValue = "TRANSIENT"
                pbChange += 1
                return pbChange
            }
        )
        pbValue = "USER_NEW_COPY"
        pbChange += 1
        let externalConflict = coord.takeItemsForRestore(generation: t3.generation, expectedChangeCount: t3.expectedChangeCount, currentChangeCount: pbChange)
        XCTAssertFalse(externalConflict.shouldRestore, "External clipboard copy must cancel restore")

        // Restore delay must give Electron/Chromium enough read window (>= 300ms)
        XCTAssertGreaterThanOrEqual(InputAndAXEngine.transientClipboardRestoreDelaySec, 0.3)
    }

    func testR2CapturePipelineWarmPauseAbrSyncZeroCopyAndHostSessionControllerUpgrades() async throws {
        // 1. CapturePipeline: enqueueStart + concurrent warm-pause preserves isWarmPaused=true and aborts live capture start
        let callbacks = EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, _, _ in },
            onStill: { _, _, _, _, _, _ in }
        )
        let pipeline = CapturePipeline(callbacks: callbacks)
        final class AsyncGate: @unchecked Sendable {
            private let lock = NSLock()
            private var opened = false
            private var waiters: [CheckedContinuation<Void, Never>] = []

            func open() {
                let toResume: [CheckedContinuation<Void, Never>] = lock.withLock {
                    opened = true
                    let w = waiters
                    waiters.removeAll()
                    return w
                }
                for c in toResume { c.resume() }
            }

            func wait() async {
                await withCheckedContinuation { cont in
                    let alreadyOpen: Bool = lock.withLock {
                        if opened { return true }
                        waiters.append(cont)
                        return false
                    }
                    if alreadyOpen { cont.resume() }
                }
            }
        }
        let prepareEntered = AsyncGate()
        let releasePrepare = AsyncGate()
        final class CounterBox: @unchecked Sendable {
            let lock = NSLock()
            var startResourceCalls = 0
            var cleanupCalls = 0
        }
        let counters = CounterBox()

        let startTask = pipeline.enqueueSerializedLifecycleStartWithGeneration(
            prepare: { _, _ in
                prepareEntered.open()
                await releasePrepare.wait()
                return "prepared-stream"
            },
            activate: { _ in },
            startResource: { _ in
                counters.lock.withLock { counters.startResourceCalls += 1 }
            },
            cleanup: { _ in
                counters.lock.withLock { counters.cleanupCalls += 1 }
            }
        )

        await prepareEntered.wait()
        // Simulate concurrent VideoStreamControl(paused: true) while prepare is pending
        pipeline.setWarmPaused(true)
        XCTAssertTrue(pipeline.isWarmPaused)
        releasePrepare.open()

        let didStart = try await startTask.value
        XCTAssertFalse(didStart, "Concurrent warm-pause during prepare must prevent live capture commit")
        XCTAssertTrue(pipeline.isWarmPaused, "stopActiveResources()/cleanup must preserve desired isWarmPaused=true")
        XCTAssertEqual(counters.lock.withLock { counters.startResourceCalls }, 0)
        XCTAssertEqual(counters.lock.withLock { counters.cleanupCalls }, 1)

        // 2. CapturePipeline: cached ABR (bitrate, fps) reapplies across restarts & 60Hz USB retains 45 Mbps
        pipeline.setWarmPaused(false)
        pipeline.dynamicMaxBitrateKbps = CapturePipeline.maxBitrateKbps // 25_000 host cap for 60Hz
        XCTAssertTrue(pipeline.updateBitrate(kbps: 45_000, fps: 60))
        XCTAssertEqual(pipeline.currentBitrateKbps, 45_000, "60Hz USB ABR 45 Mbps boost must not be clamped to 25 Mbps")
        XCTAssertEqual(pipeline.currentTargetFps, 60)

        let restartUsb = pipeline.applyStartupAbrTargetForTesting(requestedFps: 60)
        XCTAssertEqual(restartUsb.bitrateKbps, 45_000, "Capture restart must retain cached 45 Mbps USB ABR target")
        XCTAssertEqual(restartUsb.targetFps, 60)

        // Congested WAN ABR (4 Mbps / 30fps) also survives capture restart instead of spiking to 20 Mbps / 60fps
        XCTAssertTrue(pipeline.updateBitrate(kbps: 4_000, fps: 30))
        let restartWan = pipeline.applyStartupAbrTargetForTesting(requestedFps: 60)
        XCTAssertEqual(restartWan.bitrateKbps, 4_000)
        XCTAssertEqual(restartWan.targetFps, 30)

        // Session disconnect reset clears ABR cache back to default 20 Mbps / requested FPS
        pipeline.resetAbrTarget()
        let freshStart = pipeline.applyStartupAbrTargetForTesting(requestedFps: 60)
        XCTAssertEqual(freshStart.bitrateKbps, CapturePipeline.initialBitrateKbps)
        XCTAssertEqual(freshStart.targetFps, 60)

        // 3. Zero-copy CapturePipeline.handleEncodedSampleBuffer -> EncodedVideoCallback(onVideoBorrowed:)
        //    feeds a real VideoToolbox-encoded HEVC CMSampleBuffer directly via UnsafeBufferPointer<UInt8>
        final class BorrowedCaptureRecorder: @unchecked Sendable {
            let lock = NSLock()
            var frameCount = 0
            var totalBytes = 0
            var sawStartCode = false
            var sawKeyframeFlag = false
        }
        let borrowedRec = BorrowedCaptureRecorder()
        let borrowedCallbacks = EncodedVideoCallback(
            onVideoBorrowed: { _, _, _, _, _, _, flags, buf in
                borrowedRec.lock.withLock {
                    borrowedRec.frameCount += 1
                    borrowedRec.totalBytes += buf.count
                    if buf.count >= 4 && buf[0] == 0 && buf[1] == 0 && buf[2] == 0 && buf[3] == 1 {
                        borrowedRec.sawStartCode = true
                    }
                    if (flags & CapturePipeline.videoFlagKeyframe) != 0 {
                        borrowedRec.sawKeyframeFlag = true
                    }
                }
            },
            onStill: { _, _, _, _, _, _ in }
        )
        XCTAssertNotNil(borrowedCallbacks.onVideoBorrowed)
        XCTAssertNil(borrowedCallbacks.onVideo)
        let borrowedPipeline = CapturePipeline(callbacks: borrowedCallbacks)
        var vtCompOpt: VTCompressionSession?
        let vtCreate = VTCompressionSessionCreate(
            allocator: nil,
            width: 320,
            height: 180,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &vtCompOpt
        )
        if vtCreate == noErr, let vtComp = vtCompOpt {
            defer { VTCompressionSessionInvalidate(vtComp) }
            VTSessionSetProperty(vtComp, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
            VTSessionSetProperty(vtComp, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
            VTCompressionSessionPrepareToEncodeFrames(vtComp)
            var pbOpt: CVPixelBuffer?
            let pbSt = CVPixelBufferCreate(nil, 320, 180, kCVPixelFormatType_32BGRA, [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary, &pbOpt)
            XCTAssertEqual(pbSt, kCVReturnSuccess)
            if let pb = pbOpt {
                let encSt = VTCompressionSessionEncodeFrame(
                    vtComp,
                    imageBuffer: pb,
                    presentationTimeStamp: CMTime(value: 16_666, timescale: 1_000_000),
                    duration: .invalid,
                    frameProperties: [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary,
                    infoFlagsOut: nil
                ) { status, _, sb in
                    guard status == noErr, let sb else { return }
                    borrowedPipeline.handleEncodedSampleBuffer(sb, sourceFrameRefcon: nil)
                }
                XCTAssertEqual(encSt, noErr)
                VTCompressionSessionCompleteFrames(vtComp, untilPresentationTimeStamp: .invalid)
            }
            let borrowedSnap = borrowedRec.lock.withLock {
                (borrowedRec.frameCount, borrowedRec.totalBytes, borrowedRec.sawStartCode, borrowedRec.sawKeyframeFlag)
            }
            XCTAssertEqual(borrowedSnap.0, 1, "handleEncodedSampleBuffer must emit via zero-copy onVideoBorrowed")
            XCTAssertGreaterThan(borrowedSnap.1, 16)
            XCTAssertTrue(borrowedSnap.2, "Annex-B borrowed buffer must start with 0x00000001 start code")
            XCTAssertTrue(borrowedSnap.3, "Encoded IDR must carry videoFlagKeyframe")
        }

        // 4. HostSessionController: sendVideo false on non-disposable frame triggers rate-limited requestKeyframe()
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-r2-host-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let profileStore = WorkspaceProfileStore(fileURL: tempDir.appendingPathComponent("profiles.json"))
        let ctrl = HostSessionController(workspaceProfileStore: profileStore)
        let ctrlPipe = try XCTUnwrap(ctrl.testCapturePipeline)

        ctrlPipe.clearPendingKeyframeRequestForTest()
        XCTAssertFalse(ctrl.handleSendVideoOutcome(sent: true, flags: 0x00, nowNs: 1_000_000_000))
        XCTAssertFalse(ctrlPipe.hasPendingKeyframeRequestForTest)

        // Disposable drop must NOT trigger keyframe request
        XCTAssertFalse(ctrl.handleSendVideoOutcome(sent: false, flags: CapturePipeline.videoFlagDisposable, nowNs: 1_000_000_000))
        XCTAssertFalse(ctrlPipe.hasPendingKeyframeRequestForTest)

        // Non-disposable reference frame drop MUST request keyframe
        XCTAssertTrue(ctrl.handleSendVideoOutcome(sent: false, flags: 0x00, nowNs: 1_000_000_000))
        XCTAssertTrue(ctrlPipe.hasPendingKeyframeRequestForTest)

        // Within 250ms cooldown -> rate-limited
        ctrlPipe.clearPendingKeyframeRequestForTest()
        XCTAssertFalse(ctrl.handleSendVideoOutcome(sent: false, flags: 0x00, nowNs: 1_100_000_000))
        XCTAssertFalse(ctrlPipe.hasPendingKeyframeRequestForTest)

        // After 250ms cooldown -> requests keyframe again
        XCTAssertTrue(ctrl.handleSendVideoOutcome(sent: false, flags: 0x00, nowNs: 1_300_000_000))
        XCTAssertTrue(ctrlPipe.hasPendingKeyframeRequestForTest)

        // 5. HostSessionController: pre-unlock SetOrientation updates pendingLockedDisplaySpec AND persists scale
        ctrl.testSeedLockedSessionState(
            clientName: "Pixel-9-Locked",
            width: 1260,
            height: 2800,
            scale: 2,
            orientation: .portrait,
            codec: .hevc
        )
        ctrl.testProcessControlSync(.setOrientation(orientation: .landscape, width: 2800, height: 1260, scale: 1))
        profileStore.flush()

        let lockedSnap = ctrl.testSessionSnapshot
        XCTAssertEqual(lockedSnap.pendingLockedOrientation, .landscape)
        XCTAssertEqual(lockedSnap.pendingLockedWidth, 2800)
        XCTAssertEqual(lockedSnap.pendingLockedHeight, 1260)
        XCTAssertEqual(lockedSnap.pendingLockedScale, 1)
        XCTAssertEqual(profileStore.profile(forClient: "Pixel-9-Locked")?.preferredScale, 1)

        // 6. HostSessionController: restoredSavedWorkspaceProfile does NOT trap explicit ClientCapabilities,
        //    and redundant HelloAck resync controls skip capture restarts when effective config is unchanged.
        profileStore.saveProfile(
            forClient: "Pixel-9-Saved",
            displayPlacement: .corner,
            targetRefreshHz: 60,
            colorMode: .sdr8Bit420,
            preferredScale: 2,
            synchronous: true
        )
        ctrl.testSeedRestoredSessionState(clientName: "Pixel-9-Saved", width: 1920, height: 1080, codec: .hevc)
        // Same effective config controls must NOT trigger redundant capture restarts
        ctrl.testProcessControlSync(.videoQualityControl(colorMode: "auto"))
        ctrl.testProcessControlSync(.refreshRateControl(targetHz: 60))
        ctrl.testProcessControlSync(.displayPlacementControl(placement: "corner"))
        XCTAssertEqual(ctrl.testSessionSnapshot.captureStartCount, 0, "Unchanged HelloAck resync controls must skip redundant capture restarts")

        // Explicit ClientCapabilities with higher 120Hz and "right" placement MUST override stale saved profile!
        ctrl.testProcessControlSync(.clientCapabilities(
            maxRefreshHz: 120,
            formFactor: "tablet",
            displayPlacement: "right",
            supportsHevc10Bit: false,
            supportsHevc444: false,
            supportsClientCursor: false,
            supportsStylus: true,
            supportsClientMic: false,
            colorPrimaries: nil,
            colorTransfer: nil
        ))
        profileStore.flush()
        let updatedSnap = ctrl.testSessionSnapshot
        XCTAssertEqual(updatedSnap.targetRefreshHz, 120, "restoredSavedWorkspaceProfile must not clamp explicit 120Hz ClientCapabilities to 60Hz")
        XCTAssertEqual(updatedSnap.displayPlacement, .right, "restoredSavedWorkspaceProfile must not ignore explicit displayPlacement")
        XCTAssertEqual(updatedSnap.captureStartCount, 1)
        XCTAssertEqual(profileStore.profile(forClient: "Pixel-9-Saved")?.targetRefreshHz, 120)
        XCTAssertEqual(profileStore.profile(forClient: "Pixel-9-Saved")?.resolvedPlacement, .right)

        // 7. HostSessionController: sendFileToClient rejects >512 MiB BEFORE computing SHA-256
        let oversizedURL = tempDir.appendingPathComponent("too-large.bin")
        let fd = open(oversizedURL.path, O_CREAT | O_RDWR | O_TRUNC, 0o600)
        XCTAssertGreaterThanOrEqual(fd, 0)
        let oversizedBytes = off_t(HostSessionController.maxFileTransferBytes) + 1024
        XCTAssertEqual(ftruncate(fd, oversizedBytes), 0)
        close(fd)

        final class HashCallCounter: @unchecked Sendable {
            let lock = NSLock()
            var count = 0
        }
        let hashCounter = HashCallCounter()
        ctrl.fileSha256ProviderForTest = { _ in
            hashCounter.lock.withLock { hashCounter.count += 1 }
            return String(repeating: "0", count: 64)
        }

        let rejectExp = expectation(description: "sendFileToClient rejects >512 MiB file before SHA-256")
        final class ErrorBox: @unchecked Sendable {
            let lock = NSLock()
            var error: NSError?
        }
        let errBox = ErrorBox()
        ctrl.sendFileToClient(url: oversizedURL) { result in
            if case let .failure(err) = result {
                errBox.lock.withLock { errBox.error = err as NSError }
            }
            rejectExp.fulfill()
        }
        await fulfillment(of: [rejectExp], timeout: 2.0)

        let capturedErr = errBox.lock.withLock { errBox.error }
        XCTAssertNotNil(capturedErr)
        XCTAssertEqual(capturedErr?.code, 4, "Oversized >512 MiB file must fail with size-limit error code 4")
        XCTAssertEqual(hashCounter.lock.withLock { hashCounter.count }, 0, "SHA-256 must NOT run on files exceeding 512 MiB")
    }

    func testR2ClipboardSyncSystemPasteboardPreEncodesPngOffMainThread() throws {
        // Generate real 8x8 JPEG data for transcoding
        let cs = CGColorSpaceCreateDeviceRGB()
        let ctx = try XCTUnwrap(CGContext(
            data: nil,
            width: 8,
            height: 8,
            bitsPerComponent: 8,
            bytesPerRow: 32,
            space: cs,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ))
        ctx.setFillColor(red: 0.2, green: 0.6, blue: 0.9, alpha: 1.0)
        ctx.fill(CGRect(x: 0, y: 0, width: 8, height: 8))
        let cgImage = try XCTUnwrap(ctx.makeImage())
        let jpegData = try XCTUnwrap(ClipboardSyncManager.encodeJPEG(cgImage, quality: 0.85))

        final class ThreadAudit: @unchecked Sendable {
            let lock = NSLock()
            var encodeOnMainThread: Bool?
            var writeOnMainThread: Bool?
            var order: [String] = []
            var writtenPrimaryType: NSPasteboard.PasteboardType?
            var writtenPngDerivative: Data?
            var writtenMarkers: [NSPasteboard.PasteboardType] = []
        }
        let audit = ThreadAudit()

        let pasteboard = SystemVelaPasteboard(
            pngDerivativeEncoder: { rawJpeg in
                let isMain = Thread.isMainThread
                let png = SystemVelaPasteboard.defaultTranscodeToPNGDerivative(rawJpeg)
                audit.lock.withLock {
                    audit.encodeOnMainThread = isMain
                    audit.order.append("encode")
                }
                return png
            },
            imagePasteboardWriter: { primaryType, _, pngDerivative, markers in
                let isMain = Thread.isMainThread
                audit.lock.withLock {
                    audit.writeOnMainThread = isMain
                    audit.order.append("write")
                    audit.writtenPrimaryType = primaryType
                    audit.writtenPngDerivative = pngDerivative
                    audit.writtenMarkers = markers
                }
            }
        )

        let exp = expectation(description: "writeTransientImage completes from background utility queue")
        DispatchQueue.global(qos: .utility).async {
            pasteboard.writeTransientImage(
                jpegData,
                mime: "image/jpeg",
                markerTypes: ClipboardSyncManager.writeMarkerTypes
            )
            exp.fulfill()
        }
        wait(for: [exp], timeout: 3.0)

        let snap = audit.lock.withLock {
            (
                audit.encodeOnMainThread,
                audit.writeOnMainThread,
                audit.order,
                audit.writtenPrimaryType,
                audit.writtenPngDerivative,
                audit.writtenMarkers
            )
        }
        XCTAssertEqual(snap.0, false, "JPEG->PNG transcode MUST execute off MainActor before entering onMainSync")
        XCTAssertEqual(snap.1, true, "Pasteboard mutation MUST execute inside onMainSync on the main thread")
        XCTAssertEqual(snap.2, ["encode", "write"], "PNG encoding must finish before main-thread pasteboard write begins")
        XCTAssertEqual(snap.3, SystemVelaPasteboard.jpegType)
        let pngBytes = try XCTUnwrap(snap.4)
        XCTAssertGreaterThan(pngBytes.count, 8)
        XCTAssertEqual(Array(pngBytes.prefix(4)), [0x89, 0x50, 0x4E, 0x47], "Pre-encoded derivative must be valid PNG")
        XCTAssertEqual(snap.5, ClipboardSyncManager.writeMarkerTypes)
    }

    // MARK: - Round 3 Convergence Regression Tests (F1, F2, F-03, F3, F4, F-07, VLA-ENT-01..05, RS-06)

    func testR3HostSessionControllerClientIdIsolationFileProgressAndDisplayColorMetadata() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-r3-host-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let profileStore = WorkspaceProfileStore(fileURL: tempDir.appendingPathComponent("profiles.json"))
        // Save distinct profiles for two devices that share the same mutable clientName ("Pixel 9")
        // but have distinct stable `clientId` values.
        profileStore.saveProfile(
            forClient: "android-device-a",
            displayPlacement: .left,
            targetRefreshHz: 120,
            colorMode: .hdr10Bit420,
            preferredScale: 2,
            synchronous: true
        )
        profileStore.saveProfile(
            forClient: "android-device-b",
            displayPlacement: .right,
            targetRefreshHz: 60,
            colorMode: .sdr8Bit420,
            preferredScale: 1,
            synchronous: true
        )

        final class CaptureBox: @unchecked Sendable {
            let lock = NSLock()
            var notices: [String] = []
            var sentControls: [Data] = []
        }
        let box = CaptureBox()

        let ctrl = HostSessionController(workspaceProfileStore: profileStore)
        ctrl.onFileTransferNotice = { msg in
            box.lock.withLock { box.notices.append(msg) }
        }
        ctrl.onControlSentForTest = { data in
            box.lock.withLock { box.sentControls.append(data) }
        }

        // 1. WorkspaceProfileStore isolation by clientId (ignoring shared clientName collision)
        ctrl.testSeedRestoredSessionState(clientName: "Pixel 9", clientId: "android-device-a")
        XCTAssertEqual(ctrl.testSessionSnapshot.currentClientDeviceKey, WorkspaceProfileStore.normalizeDeviceKey("android-device-a"))
        XCTAssertEqual(ctrl.testSessionSnapshot.displayPlacement, .left)
        XCTAssertEqual(ctrl.testSessionSnapshot.targetRefreshHz, 120)
        XCTAssertEqual(ctrl.testSessionSnapshot.requestedColorMode, .hdr10Bit420)

        ctrl.testSeedRestoredSessionState(clientName: "Pixel 9", clientId: "android-device-b")
        XCTAssertEqual(ctrl.testSessionSnapshot.currentClientDeviceKey, WorkspaceProfileStore.normalizeDeviceKey("android-device-b"))
        XCTAssertEqual(ctrl.testSessionSnapshot.displayPlacement, .right)
        XCTAssertEqual(ctrl.testSessionSnapshot.targetRefreshHz, 60)
        XCTAssertEqual(ctrl.testSessionSnapshot.requestedColorMode, .sdr8Bit420)

        // Fallback cleanly to clientName when clientId is empty/nil
        ctrl.testSeedRestoredSessionState(clientName: "Legacy-Phone", clientId: "   ")
        XCTAssertEqual(ctrl.testSessionSnapshot.currentClientDeviceKey, WorkspaceProfileStore.normalizeDeviceKey("Legacy-Phone"))

        // 2. FileProgress(done:false, error:"") updates progress WITHOUT clearing outgoingFiles or emitting notice
        let outURL = tempDir.appendingPathComponent("report.pdf")
        try Data("sample".utf8).write(to: outURL)
        ctrl.testSeedOutgoingFile(transferId: 401, url: outURL)
        XCTAssertEqual(ctrl.testOutgoingFileCount, 1)

        ctrl.testProcessControlSync(.fileProgress(transferId: 401, bytesDone: 512, totalBytes: 1024, done: false, error: ""))
        XCTAssertEqual(ctrl.testOutgoingFileCount, 1, "Intermediate done:false progress without error must not clear outgoingFiles")
        XCTAssertTrue(box.lock.withLock { box.notices.isEmpty })

        // 3. FileProgress(done:false, error:"SHA-256 mismatch") MUST clear outgoingFiles AND surface notice
        ctrl.testProcessControlSync(.fileProgress(transferId: 401, bytesDone: 1024, totalBytes: 1024, done: false, error: "SHA-256 mismatch"))
        XCTAssertEqual(ctrl.testOutgoingFileCount, 0, "Terminal error with done:false must still clear outgoingFiles")
        let errNotices = box.lock.withLock { box.notices }
        XCTAssertEqual(errNotices.count, 1)
        XCTAssertTrue(errNotices[0].contains("SHA-256 mismatch"))

        // The transport ACK only stages bytes. Only a matching peer receipt confirms delivery.
        ctrl.testSeedOutgoingFile(transferId: 402, url: outURL)
        ctrl.testSeedOutgoingFile(transferId: 403, url: outURL)
        ctrl.testProcessControlSync(.fileProgress(transferId: 402, bytesDone: 6, totalBytes: 6, done: false, error: ""))
        XCTAssertEqual(ctrl.testOutgoingFileCount, 2)
        XCTAssertTrue(box.lock.withLock { box.notices.last?.contains("未确认") == true })
        ctrl.testProcessControlSync(.fileProgress(transferId: 403, bytesDone: 6, totalBytes: 5, done: true, error: ""))
        XCTAssertTrue(box.lock.withLock { box.notices.last?.contains("失败") == true })
        ctrl.testProcessControlSync(.fileProgress(transferId: 402, bytesDone: 6, totalBytes: 6, done: true, error: ""))
        XCTAssertEqual(ctrl.testOutgoingFileCount, 0)
        XCTAssertTrue(box.lock.withLock { box.notices.last?.contains("对方已保存") == true })

        let downloads = tempDir.appendingPathComponent("downloads")
        XCTAssertTrue(ctrl.p2pBridge.setFileDownloadDir(handle: nil, directory: downloads.path))
        let data = Data("sample".utf8)
        let digest = try VelaUpdater.sha256Hex(of: outURL)
        for id in 410...412 {
            let part = tempDir.appendingPathComponent("staging-\(id).part")
            try data.write(to: part)
            if id == 412 {
                try FileManager.default.removeItem(at: downloads)
                try data.write(to: downloads) // a file where the final directory should be
            }
            ctrl.testSeedIncomingFile(transferId: UInt64(id), filename: "report.pdf", sizeBytes: 6, sha256Hex: digest)
            // Legacy senders emit a premature terminal progress. It must not consume the offer.
            ctrl.testProcessControlSync(.fileProgress(transferId: UInt64(id), bytesDone: 6, totalBytes: 6, done: true, error: ""))
            XCTAssertEqual(ctrl.testIncomingFileCount, 1)
            box.lock.withLock { box.sentControls.removeAll() }
            ctrl.testHandleFileReceivedSync(try JSONSerialization.data(withJSONObject: [
                "transfer_id": id, "path": part.path, "size_bytes": 6, "sha256_hex": digest,
            ]))
            let controls = box.lock.withLock { box.sentControls }
            guard case let .fileProgress(tid, count, total, done, error) = controls.compactMap({ ProtocolCodec.decodeHostControl($0) }).first else {
                return XCTFail("missing final receipt")
            }
            XCTAssertEqual(tid, UInt64(id))
            XCTAssertEqual(count, 6)
            XCTAssertEqual(total, 6)
            XCTAssertTrue(done)
            XCTAssertFalse(FileManager.default.fileExists(atPath: part.path))
            if id == 412 {
                XCTAssertFalse(error.isEmpty)
            } else {
                XCTAssertEqual(error, "")
                let name = id == 410 ? "report.pdf" : "report (1).pdf"
                XCTAssertEqual(try Data(contentsOf: downloads.appendingPathComponent(name)), data)
            }
        }

        let moved = tempDir.appendingPathComponent("moved.txt")
        try data.write(to: moved)
        ctrl.testSeedOutgoingFile(transferId: 415, url: moved, accepted: false)
        try FileManager.default.removeItem(at: moved)
        box.lock.withLock { box.sentControls.removeAll() }
        ctrl.testProcessControlSync(.fileResponse(transferId: 415, accepted: true, reason: ""))
        let failed = box.lock.withLock { box.sentControls.compactMap { ProtocolCodec.decodeHostControl($0) } }
        XCTAssertTrue(failed.contains { if case .fileProgress(415, 0, 6, true, "source_unavailable") = $0 { return true }; return false })
        XCTAssertEqual(ctrl.testOutgoingFileCount, 0)

        let revoked = tempDir.appendingPathComponent("revoked.part")
        try data.write(to: revoked)
        ctrl.testSeedIncomingFile(transferId: 413, filename: "revoked.pdf", sizeBytes: 6, sha256Hex: digest)
        XCTAssertTrue(ctrl.p2pBridge.setFileDownloadDir(handle: nil, directory: tempDir.path))
        ctrl.permissionTierOverrideForTest = { .observeOnly }
        box.lock.withLock { box.sentControls.removeAll() }
        ctrl.testHandleFileReceivedSync(try JSONSerialization.data(withJSONObject: [
            "transfer_id": 413, "path": revoked.path, "size_bytes": 6, "sha256_hex": digest,
        ]))
        XCTAssertFalse(FileManager.default.fileExists(atPath: revoked.path))
        XCTAssertFalse(FileManager.default.fileExists(atPath: tempDir.appendingPathComponent("revoked.pdf").path))
        ctrl.testProcessControlSync(.fileOffer(transferId: 414, filename: "other.txt", sizeBytes: 6, sha256Hex: digest))
        let denied = box.lock.withLock { box.sentControls.compactMap { ProtocolCodec.decodeHostControl($0) } }
        XCTAssertTrue(denied.contains { if case let .fileProgress(413, _, _, true, error) = $0 { return !error.isEmpty }; return false })
        XCTAssertTrue(denied.contains { if case .fileResponse(414, false, _) = $0 { return true }; return false })
        ctrl.permissionTierOverrideForTest = nil

        // 4. Receiver SHA-256 mismatch in handleFileReceivedEvent discards file AND emits FileProgress(done:true, error)
        let badFileURL = tempDir.appendingPathComponent("incoming-bad.bin")
        try Data("corrupted".utf8).write(to: badFileURL)
        ctrl.testSeedIncomingFile(
            transferId: 777,
            filename: "incoming-bad.bin",
            sizeBytes: 9,
            sha256Hex: String(repeating: "a", count: 64)
        )
        box.lock.withLock { box.sentControls.removeAll() }
        let receivedMismatchPayload = try JSONSerialization.data(withJSONObject: [
            "transfer_id": 777,
            "path": badFileURL.path,
            "size_bytes": 9,
            "sha256_hex": String(repeating: "b", count: 64),
        ])
        ctrl.testHandleFileReceivedSync(receivedMismatchPayload)
        XCTAssertFalse(FileManager.default.fileExists(atPath: badFileURL.path), "Mismatched file must be deleted")
        let sentOnMismatch = box.lock.withLock { box.sentControls }
        let mismatchProgress = sentOnMismatch.compactMap { ProtocolCodec.decodeHostControl($0) }.first { msg in
            if case .fileProgress = msg { return true }
            return false
        }
        guard case let .fileProgress(tid, _, totalBytes, done, err) = mismatchProgress else {
            return XCTFail("Expected receiver SHA-256 mismatch to emit FileProgress error")
        }
        XCTAssertEqual(tid, 777)
        XCTAssertEqual(totalBytes, 9)
        XCTAssertTrue(done)
        XCTAssertEqual(err, "SHA-256 mismatch")

        // Unexpected file without accepted offer also emits FileProgress(done:true, error)
        let unexpectedURL = tempDir.appendingPathComponent("unexpected.bin")
        try Data("stray".utf8).write(to: unexpectedURL)
        box.lock.withLock { box.sentControls.removeAll() }
        let unexpectedPayload = try JSONSerialization.data(withJSONObject: [
            "transfer_id": 778,
            "path": unexpectedURL.path,
            "size_bytes": 5,
            "sha256_hex": String(repeating: "c", count: 64),
        ])
        ctrl.testHandleFileReceivedSync(unexpectedPayload)
        XCTAssertFalse(FileManager.default.fileExists(atPath: unexpectedURL.path))
        let unexpectedProgress = box.lock.withLock { box.sentControls }
            .compactMap { ProtocolCodec.decodeHostControl($0) }
            .first { if case .fileProgress = $0 { return true }; return false }
        guard case let .fileProgress(uTid, _, _, uDone, uErr) = unexpectedProgress else {
            return XCTFail("Expected unexpected file receive to emit FileProgress error")
        }
        XCTAssertEqual(uTid, 778)
        XCTAssertTrue(uDone)
        XCTAssertFalse(uErr.isEmpty)

        // 5. DisplayChanged emits colorPrimaries/colorTransfer on HDR/SDR transitions
        ctrl.testSeedRestoredSessionState(clientName: "ColorTest", width: 2560, height: 1440, scale: 2, orientation: .landscape, codec: .hevc)
        box.lock.withLock { box.sentControls.removeAll() }

        ctrl.testProcessControlSync(.videoQualityControl(colorMode: "10bit_420"))
        let hdrDisplayChanged = box.lock.withLock { box.sentControls }
            .compactMap { ProtocolCodec.decodeHostControl($0) }
            .last { if case .displayChanged = $0 { return true }; return false }
        guard case let .displayChanged(hw, hh, hscale, hori, hprim, hxfer) = hdrDisplayChanged else {
            return XCTFail("Expected DisplayChanged on switch to 10bit_420")
        }
        XCTAssertEqual(hw, 2560)
        XCTAssertEqual(hh, 1440)
        XCTAssertEqual(hscale, 2)
        XCTAssertEqual(hori, .landscape)
        XCTAssertEqual(hprim, "display_p3")
        XCTAssertEqual(hxfer, "srgb")

        box.lock.withLock { box.sentControls.removeAll() }
        ctrl.testProcessControlSync(.videoQualityControl(colorMode: "sdr_420"))
        let sdrDisplayChanged = box.lock.withLock { box.sentControls }
            .compactMap { ProtocolCodec.decodeHostControl($0) }
            .last { if case .displayChanged = $0 { return true }; return false }
        guard case let .displayChanged(_, _, _, _, sprim, sxfer) = sdrDisplayChanged else {
            return XCTFail("Expected DisplayChanged on switch back to sdr_420")
        }
        XCTAssertEqual(sprim, "bt709")
        XCTAssertEqual(sxfer, "bt709")

        // ClientCapabilities enabling 10-bit in auto mode at 60Hz also emits DisplayChanged with display_p3/srgb
        ctrl.testProcessControlSync(.videoQualityControl(colorMode: "auto"))
        box.lock.withLock { box.sentControls.removeAll() }
        ctrl.testProcessControlSync(.clientCapabilities(
            maxRefreshHz: 60,
            formFactor: "tablet",
            displayPlacement: "right",
            supportsHevc10Bit: true,
            supportsHevc444: false,
            supportsClientCursor: true,
            supportsStylus: false,
            supportsClientMic: false,
            colorPrimaries: "display_p3",
            colorTransfer: "pq"
        ))
        let capDisplayChanged = box.lock.withLock { box.sentControls }
            .compactMap { ProtocolCodec.decodeHostControl($0) }
            .last { if case .displayChanged = $0 { return true }; return false }
        guard case let .displayChanged(_, _, _, _, cprim, cxfer) = capDisplayChanged else {
            return XCTFail("Expected DisplayChanged when ClientCapabilities triggers wide-gamut mode")
        }
        XCTAssertEqual(cprim, "display_p3")
        XCTAssertEqual(cxfer, "srgb")
        XCTAssertEqual(ctrl.resolvedColorSpaceMetadata().range, "full")

        // When client supports BOTH 4:4:4 and 10-bit at <=60Hz in .auto mode, prefer 4:4:4 for desktop text clarity.
        box.lock.withLock { box.sentControls.removeAll() }
        ctrl.testProcessControlSync(.clientCapabilities(
            maxRefreshHz: 60,
            formFactor: "tablet",
            displayPlacement: "right",
            supportsHevc10Bit: true,
            supportsHevc444: true,
            supportsClientCursor: true,
            supportsStylus: false,
            supportsClientMic: false,
            colorPrimaries: "display_p3",
            colorTransfer: "pq"
        ))
        XCTAssertEqual(ctrl.testSessionSnapshot.resolvedColorMode, .chroma444)

        // ProtocolExtensionCapabilities v5 triggers MediaCapabilitiesV2(colorRange: "full") advertisement.
        box.lock.withLock { box.sentControls.removeAll() }
        ctrl.testProcessControlSync(.protocolExtensionCapabilities(
            version: ProtocolCodec.protocolExtensionVersionV5,
            supportsDesktopStateV2: false,
            supportsDisplayGeometryV2: true
        ))
        let negotiatedMsgs = box.lock.withLock { box.sentControls }
            .compactMap { ProtocolCodec.decodeControl($0) }
        XCTAssertTrue(negotiatedMsgs.contains {
            if case let .protocolExtensionCapabilities(v, _, _) = $0 { return v >= ProtocolCodec.protocolExtensionVersionV5 }
            return false
        })
        XCTAssertTrue(negotiatedMsgs.contains {
            if case let .mediaCapabilitiesV2(_, range, mediaFlags) = $0 {
                return range == "full" && mediaFlags == ProtocolCodec.hostMediaCapabilitiesV2Flags
            }
            return false
        })
    }

    func testR3VelaUpdaterPathPinningPrereleaseFailoverDetachedSigSemVerAndBuild() async throws {
        // 1. defaultVersion & defaultBuild synced to "0.9.0" / "69"
        XCTAssertEqual(VelaUpdater.defaultVersion, "0.9.0")
        XCTAssertEqual(VelaUpdater.defaultBuild, "69")

        // 2. github.com pinned to /surfire/vela/releases/ in isAllowedDownloadURL
        XCTAssertTrue(VelaUpdater.isAllowedDownloadURL(URL(string: "https://github.com/Surfire/Vela/releases/download/v0.6.1/Vela-macos-arm64.zip")!))
        XCTAssertTrue(VelaUpdater.isAllowedDownloadURL(URL(string: "https://objects.githubusercontent.com/github-production-release-asset/12345")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "https://github.com/Evil/Vela/releases/download/v0.6.1/Vela.zip")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "https://github.com/Surfire/Vela/blob/main/README.md")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "https://objects.githubusercontent.com/")!))

        // 3. api.github.com pinned to /repos/surfire/vela/ in isAllowedMetadataURL
        XCTAssertTrue(VelaUpdater.isAllowedMetadataURL(URL(string: "https://api.github.com/repos/Surfire/Vela/releases?per_page=10")!))
        XCTAssertFalse(VelaUpdater.isAllowedMetadataURL(URL(string: "https://api.github.com/repos/Evil/Vela/releases")!))
        XCTAssertFalse(VelaUpdater.isAllowedMetadataURL(URL(string: "https://api.github.com/users/Surfire")!))

        // 4. raw.githubusercontent.com/Surfire/Vela/update-feed/ allowed in isAllowedMirrorURL & applyGitHubMirrorPrefix
        //    + bare prefix URLs, embedded untrusted upstream URLs on mirrorHost, and 0x-hex TLDs MUST be rejected
        let rawPrerelease = URL(string: "https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-prerelease.json")!
        XCTAssertTrue(VelaUpdater.isAllowedMirrorURL(rawPrerelease, mirrorHost: "gh-proxy.org"))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(rawPrerelease, mirrorHost: "gh-proxy.org", allowRawFeed: false))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(URL(string: "https://raw.githubusercontent.com/Evil/Vela/update-feed/macos-prerelease.json")!, mirrorHost: "gh-proxy.org"))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(URL(string: "https://raw.githubusercontent.com/Surfire/Vela/main/README.md")!, mirrorHost: "gh-proxy.org"))
        XCTAssertFalse(VelaUpdater.isPinnedRawUpdateFeedURL(URL(string: "https://raw.githubusercontent.com/Surfire/Vela/update-feed/")!))
        XCTAssertFalse(VelaUpdater.isAllowedCDNFeedURL(URL(string: "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/")!))
        XCTAssertFalse(VelaUpdater.isAllowedDownloadURL(URL(string: "https://github.com/Surfire/Vela/releases/")!))
        XCTAssertFalse(VelaUpdater.isAllowedMetadataURL(URL(string: "https://api.github.com/repos/Surfire/Vela/")!))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(URL(string: "https://ghfast.top/")!, mirrorHost: "ghfast.top"))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(URL(string: "https://ghfast.top/https://github.com/EvilOrg/Vela/releases/download/v0.6.1/Vela.zip")!, mirrorHost: "ghfast.top"))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(URL(string: "https://ghfast.top/http://127.0.0.1/secret")!, mirrorHost: "ghfast.top"))
        XCTAssertFalse(VelaUpdater.isAllowedMirrorURL(URL(string: "https://ghfast.top/https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-prerelease.json")!, mirrorHost: "ghfast.top", allowRawFeed: false))
        XCTAssertTrue(VelaUpdater.isAllowedMirrorURL(URL(string: "https://ghfast.top/https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-prerelease.json")!, mirrorHost: "ghfast.top", allowRawFeed: true))
        XCTAssertNil(VelaUpdater.validateMirrorPrefix("https://mirror.0x10/"))
        XCTAssertNil(VelaUpdater.validateMirrorPrefix("https://mirror.0xdead/"))
        XCTAssertEqual(
            VelaUpdater.applyGitHubMirrorPrefix("https://gh-proxy.org", to: rawPrerelease)?.absoluteString,
            "https://gh-proxy.org/https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-prerelease.json"
        )
        XCTAssertNil(VelaUpdater.applyGitHubMirrorPrefix("https://gh-proxy.org", to: URL(string: "https://raw.githubusercontent.com/Evil/Vela/update-feed/macos-prerelease.json")!))

        // 5. SemVer trimming, single leading v/V stripping, and §11.4.3 numeric < alphanumeric parity
        XCTAssertEqual(VelaSemVer.parse(" v0.6.1 "), VelaSemVer.parse("0.6.1"))
        XCTAssertEqual(VelaSemVer.parse("V0.6.1"), VelaSemVer.parse("0.6.1"))
        XCTAssertNil(VelaSemVer.parse("vv0.6.1"))
        XCTAssertNil(VelaSemVer.parse("0.6.1+.."))
        let preNumeric = try XCTUnwrap(VelaSemVer.parse("0.6.1-0"))
        let preDashOne = try XCTUnwrap(VelaSemVer.parse("0.6.1--1"))
        XCTAssertLessThan(preNumeric, preDashOne, "SemVer §11.4.3: numeric '0' must sort below alphanumeric '-1'")
        XCTAssertEqual(
            VelaUpdater.compareVersions(currentVersion: " v0.6.0 ", currentBuild: "7", candidateVersion: "V0.6.1", candidateBuild: "8"),
            true
        )

        // 6. Prerelease Tier-1 missing macOS asset in /releases JSON MUST fail over to signed Tier-2 CDN
        let key = Curve25519.Signing.PrivateKey()
        let pubHex = key.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let validSha = String(repeating: "ef", count: 32)
        let prereleaseManifest = Data("""
        {
          "version": "9.1.0-rc.1",
          "build": "910",
          "url": "https://github.com/Surfire/Vela/releases/download/v9.1.0-rc.1/Vela-macos-arm64.zip",
          "sha256": "\(validSha)",
          "notes": "RC via CDN failover"
        }
        """.utf8)
        let detachedSig = try key.signature(for: prereleaseManifest).base64EncodedString()
        let emptyReleasesJSON = Data("""
        [
          {
            "draft": false,
            "prerelease": true,
            "tag_name": "v9.1.0-rc.1",
            "assets": [
              {"name": "vela-update-android.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v9.1.0-rc.1/vela-update-android.json"}
            ]
          }
        ]
        """.utf8)

        let failoverUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "api.github.com" {
                    return emptyReleasesJSON
                }
                if url.host == "fastly.jsdelivr.net" && url.path.hasSuffix("macos-prerelease.json.sig") {
                    return Data(detachedSig.utf8)
                }
                if url.host == "fastly.jsdelivr.net" && url.path.hasSuffix("macos-prerelease.json") {
                    return prereleaseManifest
                }
                throw VelaUpdateError("unexpected URL \(url.absoluteString)")
            },
            preferCDNRaceOverride: false
        )
        let res = try await failoverUpdater.checkForUpdates(channel: .prerelease)
        XCTAssertEqual(res.release?.version, "9.1.0-rc.1")
        XCTAssertTrue(res.release?.isEd25519Verified(by: pubHex) == true)
    }

    func testR3SanitizeFilenameViaNativeDomainAndPairingInfoDualSchema() throws {
        // 1. ProtocolCodec.sanitizeFilename delegates to native `vela_domain_sanitize_filename`
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("report\u{202E}gpj.exe"), "reportgpj.exe")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("CON.txt"), "_CON.txt")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("nul"), "_nul")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("COM1.log"), "_COM1.log")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("lpt9"), "_lpt9")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("hello<>.pdf"), "hello.pdf")
        XCTAssertEqual(ProtocolCodec.sanitizeFilename("hello\0world\n.pdf"), "helloworld.pdf")

        let hugeCjk = String(repeating: "中", count: 120) + ".webp"
        let sanitizedHuge = ProtocolCodec.sanitizeFilename(hugeCjk)
        XCTAssertLessThanOrEqual(sanitizedHuge.utf8.count, 200)
        XCTAssertTrue(sanitizedHuge.hasSuffix(".webp"))

        // 2. VelaPairingInfo.parseQRJSON supports both canonical {host, ips} and legacy {v:1, name, lan, ts}
        let validFp = String(repeating: "ab", count: 32)
        let canonicalJSON = """
        {"host":"MacBook-Pro.local","port":47890,"fp":"\(validFp.uppercased())","os":"macos","ips":["192.168.1.86","100.97.36.39"],"p2p":"node-id-xyz","pairing_token":"tok123"}
        """
        let parsedCanonical = try XCTUnwrap(VelaPairingInfo.parseQRJSON(canonicalJSON))
        XCTAssertEqual(parsedCanonical.hostName, "MacBook-Pro.local")
        XCTAssertEqual(parsedCanonical.lanIp, "192.168.1.86")
        XCTAssertEqual(parsedCanonical.tailscaleIp, "100.97.36.39")
        XCTAssertEqual(parsedCanonical.port, 47890)
        XCTAssertEqual(parsedCanonical.fingerprint, validFp)
        XCTAssertEqual(parsedCanonical.p2pEndpointId, "node-id-xyz")
        XCTAssertEqual(parsedCanonical.pairingToken, "tok123")

        // Empty fp allowed for unpinned, colon-separated 64-hex normalized
        let emptyFpJSON = #"{"host":"Studio","port":47890,"fp":"","ips":["192.168.1.10"]}"#
        let parsedEmptyFp = try XCTUnwrap(VelaPairingInfo.parseQRJSON(emptyFpJSON))
        XCTAssertEqual(parsedEmptyFp.fingerprint, "")
        XCTAssertEqual(parsedEmptyFp.lanIp, "192.168.1.10")

        // Reject invalid fp, wrong version, port 0, and pre-trim leading/trailing/embedded whitespace or control chars
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":47890,"fp":"zzzz","ips":["192.168.1.10"]}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":47890,"fp":"\#(String(repeating: "a", count: 63))","ips":["192.168.1.10"]}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"v":2,"name":"Mac","lan":"192.168.1.10","ts":"","port":47890,"fp":"\#(validFp)"}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":0,"fp":"\#(validFp)","ips":["192.168.1.10"]}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":47890,"fp":"\#(validFp)","ips":["192.168.1.10 bad"]}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":47890,"fp":"\#(validFp)","ips":[" 192.168.1.10 "]}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"v":1,"name":"Mac","lan":"192.168.1.10\n","ts":"","port":47890,"fp":""}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"v":1,"name":"Mac","lan":"192.168.1.10","ts":" 100.64.1.2","port":47890,"fp":""}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":47890,"fp":"\#(validFp)","ips":["192.168.1.10"],"pairing_token":"bad token"}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":47890,"fp":"\#(validFp)","ips":["192.168.1.10"],"pairing_token":" tok123"}"#))
        XCTAssertNil(VelaPairingInfo.parseQRJSON(#"{"host":"Mac","port":47890,"fp":"\#(validFp)","ips":[]}"#))

        // Blank/whitespace-only optional ts/p2p/pairing_token treated as absent when lan is clean
        let blankOptionalJSON = #"{"v":1,"name":"Mac","lan":"192.168.1.10","ts":"   ","port":47890,"fp":"","p2p":"   ","pairing_token":"   "}"#
        let parsedBlankOptional = try XCTUnwrap(VelaPairingInfo.parseQRJSON(blankOptionalJSON))
        XCTAssertEqual(parsedBlankOptional.lanIp, "192.168.1.10")
        XCTAssertEqual(parsedBlankOptional.tailscaleIp, "")
        XCTAssertNil(parsedBlankOptional.p2pEndpointId)
        XCTAssertNil(parsedBlankOptional.pairingToken)
    }

    func testHostSessionControllerVideoBackpressureRequestsDebouncedIdrOnlyForDroppedReferenceFrames() {
        // OK / Disconnected / InvalidArg -> never request IDR
        XCTAssertFalse(HostSessionController.shouldRequestKeyframeForVideoSend(
            status: VELA_SEND_OK, flags: 0x00, nowUptime: 10.0, lastIdrRequestUptime: 0.0
        ))
        XCTAssertFalse(HostSessionController.shouldRequestKeyframeForVideoSend(
            status: VELA_SEND_DISCONNECTED, flags: 0x00, nowUptime: 10.0, lastIdrRequestUptime: 0.0
        ))
        XCTAssertFalse(HostSessionController.shouldRequestKeyframeForVideoSend(
            status: VELA_SEND_INVALID_ARG, flags: 0x00, nowUptime: 10.0, lastIdrRequestUptime: 0.0
        ))

        // QueueFull on disposable non-reference frame (0x02) -> never break GOP with IDR
        XCTAssertFalse(HostSessionController.shouldRequestKeyframeForVideoSend(
            status: VELA_SEND_QUEUE_FULL, flags: 0x02, nowUptime: 10.0, lastIdrRequestUptime: 0.0
        ))

        // QueueFull on reference P-frame / IDR -> requests IDR, debounced for 250ms
        XCTAssertTrue(HostSessionController.shouldRequestKeyframeForVideoSend(
            status: VELA_SEND_QUEUE_FULL, flags: 0x00, nowUptime: 10.0, lastIdrRequestUptime: 0.0
        ))
        XCTAssertFalse(HostSessionController.shouldRequestKeyframeForVideoSend(
            status: VELA_SEND_QUEUE_FULL, flags: 0x00, nowUptime: 10.10, lastIdrRequestUptime: 10.0
        ))
        XCTAssertTrue(HostSessionController.shouldRequestKeyframeForVideoSend(
            status: VELA_SEND_QUEUE_FULL, flags: 0x01, nowUptime: 10.30, lastIdrRequestUptime: 10.0
        ))
    }

    func testCursorVisibilityGraceAndQuantizedDeltaAndHotSwitchDimensionGate() {
        // Out-of-bounds cursor is never visible even if system cursor is visible or remote just moved.
        XCTAssertFalse(CursorOverlayTracker.resolveCursorVisibility(
            systemCursorVisible: true,
            cursorInBounds: false,
            elapsedSinceRemoteMotionNs: 1_000_000
        ))

        // Typing hides macOS cursor (`systemCursorVisible == false`): active remote pointer motion
        // within the 2s grace window MUST keep authoritative cursor coordinates flowing!
        XCTAssertTrue(CursorOverlayTracker.resolveCursorVisibility(
            systemCursorVisible: false,
            cursorInBounds: true,
            elapsedSinceRemoteMotionNs: 50_000_000
        ))
        XCTAssertTrue(CursorOverlayTracker.resolveCursorVisibility(
            systemCursorVisible: false,
            cursorInBounds: true,
            elapsedSinceRemoteMotionNs: CursorOverlayTracker.remoteMotionVisibilityGraceNs
        ))
        // Once remote pointer is idle beyond grace (e.g. fullscreen video playback), respect OS hide.
        XCTAssertFalse(CursorOverlayTracker.resolveCursorVisibility(
            systemCursorVisible: false,
            cursorInBounds: true,
            elapsedSinceRemoteMotionNs: CursorOverlayTracker.remoteMotionVisibilityGraceNs + 1
        ))
        XCTAssertFalse(CursorOverlayTracker.resolveCursorVisibility(
            systemCursorVisible: false,
            cursorInBounds: true,
            elapsedSinceRemoteMotionNs: nil
        ))

        // Fractional non-zero pointer deltas quantize to non-zero CGEvent delta fields so macOS
        // cancels `NSCursor.setHiddenUntilMouseMoves(true)`.
        XCTAssertEqual(InputAndAXEngine.quantizedMouseEventDelta(0.0), 0)
        XCTAssertEqual(InputAndAXEngine.quantizedMouseEventDelta(0.25), 1)
        XCTAssertEqual(InputAndAXEngine.quantizedMouseEventDelta(-0.25), -1)

        // Causal sequence & typing-hide coordinate preservation
        XCTAssertTrue(CursorOverlayTracker.isNewerInputSeq(1, than: 0))
        XCTAssertTrue(CursorOverlayTracker.isNewerInputSeq(2, than: 1))
        XCTAssertTrue(CursorOverlayTracker.isNewerInputSeq(1, than: UInt16.max))
        XCTAssertFalse(CursorOverlayTracker.isNewerInputSeq(0, than: 10))
        XCTAssertFalse(CursorOverlayTracker.isNewerInputSeq(10, than: 10))
        XCTAssertFalse(CursorOverlayTracker.isNewerInputSeq(9, than: 10))

        let bounds = CGRect(x: 100, y: 200, width: 500, height: 1000)
        // Prefers pendingSyntheticPoint while WindowServer IPC is still committing (<40ms)
        let pendingState = CursorOverlayTracker.resolvePolledCursorState(
            liveLocation: CGPoint(x: 150, y: 300),
            bounds: bounds,
            pendingSyntheticPoint: CGPoint(x: 350, y: 700),
            elapsedSinceSyntheticNs: 5_000_000
        )
        XCTAssertTrue(pendingState.inBounds)
        XCTAssertEqual(pendingState.xNorm, 0.5, accuracy: 0.001)
        XCTAssertEqual(pendingState.yNorm, 0.5, accuracy: 0.001)
        XCTAssertFalse(pendingState.clearPending)

        // After 40ms grace, clears pending and adopts live system cursor
        let settledState = CursorOverlayTracker.resolvePolledCursorState(
            liveLocation: CGPoint(x: 200, y: 1050),
            bounds: bounds,
            pendingSyntheticPoint: CGPoint(x: 350, y: 700),
            elapsedSinceSyntheticNs: 45_000_000
        )
        XCTAssertTrue(settledState.inBounds)
        XCTAssertEqual(settledState.xNorm, 0.2, accuracy: 0.001)
        XCTAssertEqual(settledState.yNorm, 0.85, accuracy: 0.001)
        XCTAssertTrue(settledState.clearPending)

        // VelaDecodedCursorUpdate decodes 0xAC meta word (inBounds + inputEchoSeq) when has_image == 0
        var metaPacket = Data(repeating: 0, count: 30)
        metaPacket[0] = 0 // visible = false (typing hidden)
        metaPacket[1] = 0 // hasImage = false
        let xBits = Float(0.35).bitPattern.bigEndian
        let yBits = Float(0.86).bitPattern.bigEndian
        withUnsafeBytes(of: xBits) { metaPacket.replaceSubrange(10..<14, with: $0) }
        withUnsafeBytes(of: yBits) { metaPacket.replaceSubrange(14..<18, with: $0) }
        let metaWord: UInt32 = (0xAC00_0000 | (0x03 << 16) | 1234).bigEndian
        withUnsafeBytes(of: metaWord) { metaPacket.replaceSubrange(26..<30, with: $0) }
        let decodedMeta = VelaDecodedCursorUpdate.decode(metaPacket)
        XCTAssertNotNil(decodedMeta)
        XCTAssertFalse(decodedMeta!.visible)
        XCTAssertTrue(decodedMeta!.inBounds)
        XCTAssertEqual(decodedMeta!.inputEchoSeq, 1234)
        XCTAssertEqual(decodedMeta!.xNorm, 0.35, accuracy: 0.001)
        XCTAssertEqual(decodedMeta!.yNorm, 0.86, accuracy: 0.001)
        XCTAssertEqual(InputAndAXEngine.quantizedMouseEventDelta(12.6), 13)
        XCTAssertEqual(InputAndAXEngine.quantizedMouseEventDelta(-7.4), -7)

        // Hot-switch dimension guard rejects residual pre-switch buffers with stale dimensions.
        XCTAssertTrue(CapturePipeline.doesPixelBufferMatchExpectedSize(
            bufferWidth: 1056, bufferHeight: 2240, expectedWidth: 1056, expectedHeight: 2240
        ))
        XCTAssertFalse(CapturePipeline.doesPixelBufferMatchExpectedSize(
            bufferWidth: 3600, bufferHeight: 2338, expectedWidth: 1056, expectedHeight: 2240
        ))
        XCTAssertFalse(CapturePipeline.doesPixelBufferMatchExpectedSize(
            bufferWidth: 0, bufferHeight: 0, expectedWidth: 1056, expectedHeight: 2240
        ))
    }

    func testVelaUpdaterDomesticWatchdogAndMirrorCandidateRanking() {
        XCTAssertTrue(VelaUpdater.isChinaNetworkHint(regionIdentifier: "CN", timeZoneIdentifier: "UTC"))
        XCTAssertTrue(VelaUpdater.isChinaNetworkHint(regionIdentifier: "US", timeZoneIdentifier: "Asia/Shanghai"))
        XCTAssertFalse(VelaUpdater.isChinaNetworkHint(regionIdentifier: "US", timeZoneIdentifier: "America/Los_Angeles"))

        var wd = VelaDownloadSpeedWatchdog(
            startedAt: 100.0,
            minThroughputBytesPerSec: 100 * 1024,
            warmupSeconds: 4.0,
            stallTimeoutSeconds: 6.0,
            enforceMinThroughput: true
        )
        // Warmup grace period allows initial slow bytes.
        XCTAssertNil(wd.onChunk(now: 102.0, bytesRead: 60 * 1024))
        // After warmup, 90 KB in 4.5s (20 KB/s < 100 KB/s) triggers abort.
        let slowReason = wd.onChunk(now: 104.5, bytesRead: 30 * 1024)
        XCTAssertNotNil(slowReason)
        XCTAssertEqual(slowReason, VelaCoreL10n.format("updater.download.too_slow_format", VelaUpdater.formatTransferSpeed(20 * 1024)))

        // Final candidate disables low-speed cutoff, only tripping on full stall.
        var lastWd = VelaDownloadSpeedWatchdog(
            startedAt: 100.0,
            minThroughputBytesPerSec: 100 * 1024,
            warmupSeconds: 4.0,
            stallTimeoutSeconds: 6.0,
            enforceMinThroughput: false
        )
        XCTAssertNil(lastWd.onChunk(now: 105.0, bytesRead: 20 * 1024))
        XCTAssertNil(lastWd.evaluate(now: 110.5))
        XCTAssertNotNil(lastWd.evaluate(now: 111.2))

        let releaseURL = URL(string: "https://github.com/Surfire/Vela/releases/download/v0.6.2-rc.1/VelaHost-0.6.2-rc.1.zip")!
        let mirrors = ["https://gh-proxy.org/", "https://ghfast.top/", "https://hk.gh-proxy.com/"]
        let cnOrder = VelaUpdater.buildDownloadCandidates(
            releaseURL: releaseURL,
            mirrors: mirrors,
            preferMirrors: true,
            lastFastestMirror: "https://ghfast.top/"
        )
        XCTAssertEqual(cnOrder.map(\.id), ["https://ghfast.top/", "https://gh-proxy.org/", "https://hk.gh-proxy.com/", "direct"])

        let switched = VelaUpdater.buildDownloadCandidates(
            releaseURL: releaseURL,
            mirrors: mirrors,
            preferMirrors: true,
            lastFastestMirror: "https://ghfast.top/",
            excludeSourceIds: ["https://ghfast.top/"]
        )
        XCTAssertEqual(switched.map(\.id), ["https://gh-proxy.org/", "https://hk.gh-proxy.com/", "direct"])

        let ranked = VelaUpdater.rankCandidatesWithProbeScores(
            cnOrder,
            scores: [
                "https://gh-proxy.org/": VelaProbeScore(candidateId: "https://gh-proxy.org/", bytesPerSecond: 160_000, elapsedSeconds: 0.4),
                "https://hk.gh-proxy.com/": VelaProbeScore(candidateId: "https://hk.gh-proxy.com/", bytesPerSecond: 310_000, elapsedSeconds: 0.2),
            ],
            failedProbeIds: ["direct"]
        )
        XCTAssertEqual(ranked.map(\.id), ["https://hk.gh-proxy.com/", "https://gh-proxy.org/", "https://ghfast.top/", "direct"])
        XCTAssertEqual(VelaUpdater.formatTransferSpeed(260 * 1024), "260 KB/s")
        XCTAssertEqual(VelaUpdater.formatTransferSpeed(1536 * 1024), "1.5 MB/s")
    }

    func testVelaDiagnosticLogRedactionPreservesDiagnosticsAndScrubsSecretsAndIPs() {
        let raw = """
        2026-12-12T16:53:39.123Z Client connected 192.168.1.42:47890 peer=[2001:db8::1]:47890 link=fe80::1a2b:3c4d:5e6f:7a8b%en0 full=2001:0db8:85a3:0000:0000:8a2e:0370:7334 loopback=::1
        pairing_token=VELA_PAIR_998877 token=abc123XYZ secret="top_secret_val" key=myPrivateKey99 Bearer eyJhbGciOiJFZERTQSJ9
        {"pairing_token": "jsonSecret123", "keyframe": true}
        vela://pair?host=10.0.0.8&t=URI_SECRET_777
        displayID=69733382 2560x1600 @2x codec=hevc mode=sdr8Bit420 macOS 15.4.1 v0.6.2 code=-3801 OSStatus=-12903 keyframe=1
        """

        let redacted = VelaDiagnosticLog.redactSensitiveText(raw)

        // Secrets & IPs must be scrubbed.
        XCTAssertFalse(redacted.contains("192.168.1.42"))
        XCTAssertFalse(redacted.contains("10.0.0.8"))
        XCTAssertFalse(redacted.contains("2001:db8::1"))
        XCTAssertFalse(redacted.contains("fe80::1a2b"))
        XCTAssertFalse(redacted.contains("2001:0db8:85a3"))
        XCTAssertFalse(redacted.contains("::1"))
        XCTAssertFalse(redacted.contains("VELA_PAIR_998877"))
        XCTAssertFalse(redacted.contains("abc123XYZ"))
        XCTAssertFalse(redacted.contains("top_secret_val"))
        XCTAssertFalse(redacted.contains("myPrivateKey99"))
        XCTAssertFalse(redacted.contains("eyJhbGciOiJFZERTQSJ9"))
        XCTAssertFalse(redacted.contains("jsonSecret123"))
        XCTAssertFalse(redacted.contains("URI_SECRET_777"))
        XCTAssertTrue(redacted.contains("[REDACTED]"))
        XCTAssertTrue(redacted.contains("[REDACTED_IP]"))

        // Diagnostic metadata must stay intact.
        XCTAssertTrue(redacted.contains("16:53:39.123Z"))
        XCTAssertTrue(redacted.contains("displayID=69733382"))
        XCTAssertTrue(redacted.contains("2560x1600"))
        XCTAssertTrue(redacted.contains("codec=hevc"))
        XCTAssertTrue(redacted.contains("macOS 15.4.1"))
        XCTAssertTrue(redacted.contains("v0.6.2"))
        XCTAssertTrue(redacted.contains("code=-3801"))
        XCTAssertTrue(redacted.contains("OSStatus=-12903"))
        XCTAssertTrue(redacted.contains("keyframe=1"))
        XCTAssertTrue(redacted.contains("\"keyframe\": true"))
    }

    func testVelaDiagnosticLogRotationAndExportInTempDirectory() throws {
        let fm = FileManager.default
        let tempRoot = fm.temporaryDirectory.appendingPathComponent("vela-diag-test-\(UUID().uuidString)", isDirectory: true)
        let logDir = tempRoot.appendingPathComponent("logs", isDirectory: true)
        let exportDir = tempRoot.appendingPathComponent("exports", isDirectory: true)
        defer { try? fm.removeItem(at: tempRoot) }

        let logger = VelaDiagnosticLog(logDirectory: logDir, maxFileBytes: 1024, ringCapacity: 64)
        for idx in 0..<24 {
            logger.log(
                "session",
                "Event #\(idx) client=192.168.50.\(idx + 1):47890 token=secretTok\(idx) displayID=1001 2560x1600 codec=hevc"
            )
        }
        logger.flush()

        XCTAssertTrue(fm.fileExists(atPath: logger.currentLogFileURL.path), "Current log file should exist")
        XCTAssertTrue(fm.fileExists(atPath: logger.previousLogFileURL.path), "Rotated previous log file should exist")

        let currentAttrs = try fm.attributesOfItem(atPath: logger.currentLogFileURL.path)
        let currentSize = (currentAttrs[.size] as? NSNumber)?.intValue ?? 0
        XCTAssertGreaterThan(currentSize, 0)
        XCTAssertLessThanOrEqual(currentSize, 1024)

        let exportedURL = try logger.exportDiagnostics(
            to: exportDir,
            extraHeader: [("ClientProbe", "peer=10.20.30.40 secret=headerSecret99")]
        )
        XCTAssertTrue(exportedURL.lastPathComponent.hasPrefix("vela-macos-diagnostics-"))
        XCTAssertEqual(exportedURL.pathExtension, "log")

        let exported = try String(contentsOf: exportedURL, encoding: .utf8)
        XCTAssertTrue(exported.contains("=== Vela macOS Diagnostics ==="))
        XCTAssertTrue(exported.contains("AppVersion:"))
        XCTAssertTrue(exported.contains("macOSVersion:"))
        XCTAssertTrue(exported.contains("SigningMode:"))
        XCTAssertTrue(exported.contains("ActiveDisplays"))
        XCTAssertTrue(exported.contains("=== Redacted Host Log ==="))
        XCTAssertTrue(exported.contains("Event #23"))
        XCTAssertTrue(exported.contains("displayID=1001 2560x1600 codec=hevc"))
        XCTAssertTrue(exported.contains("ClientProbe: peer=[REDACTED_IP] secret=[REDACTED]"))
        XCTAssertFalse(exported.contains("192.168.50."))
        XCTAssertFalse(exported.contains("secretTok"))
        XCTAssertFalse(exported.contains("headerSecret99"))
    }

    func testV07GamepadCodecRoundtripAndMacOSHonestUnsupportedResponse() throws {
        // 1. JSON encode/decode roundtrip for all 4 gamepad control messages
        let connectData = try XCTUnwrap(
            ProtocolCodec.gamepadConnectJSON(slot: 2, kind: .dualShock4, name: "PS5 DualSense")
        )
        if case let .gamepadConnect(slot, kind, name) = ProtocolCodec.decodeControl(connectData) {
            XCTAssertEqual(slot, 2)
            XCTAssertEqual(kind, .dualShock4)
            XCTAssertEqual(name, "PS5 DualSense")
        } else {
            XCTFail("Expected .gamepadConnect roundtrip")
        }

        // Legacy/minimal GamepadConnect defaults to xbox360 + empty name
        let minConnectData = Data(#"{"GamepadConnect":{"slot":0}}"#.utf8)
        if case let .gamepadConnect(slot, kind, name) = ProtocolCodec.decodeControl(minConnectData) {
            XCTAssertEqual(slot, 0)
            XCTAssertEqual(kind, .xbox360)
            XCTAssertEqual(name, "")
        } else {
            XCTFail("Expected legacy minimal .gamepadConnect defaults")
        }

        let disconnectData = try XCTUnwrap(ProtocolCodec.gamepadDisconnectJSON(slot: 2))
        if case let .gamepadDisconnect(slot) = ProtocolCodec.decodeControl(disconnectData) {
            XCTAssertEqual(slot, 2)
        } else {
            XCTFail("Expected .gamepadDisconnect roundtrip")
        }

        let statusData = try XCTUnwrap(
            ProtocolCodec.gamepadStatusJSON(
                slot: 1,
                connected: true,
                driverReady: true,
                kind: .xbox360,
                message: "ready"
            )
        )
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(statusData),
            .gamepadStatus(slot: 1, connected: true, driverReady: true, kind: .xbox360, message: "ready")
        )

        let rumbleData = try XCTUnwrap(
            ProtocolCodec.gamepadRumbleJSON(slot: 3, largeMotor: 210, smallMotor: 95, durationMs: 220)
        )
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(rumbleData),
            .gamepadRumble(slot: 3, largeMotor: 210, smallMotor: 95, durationMs: 220)
        )

        // 2. Binary FastInputPacket op=5 (.gamepadState) 24-byte big-endian roundtrip
        let gpPacket = FastInputPacket(
            op: .gamepadState,
            flags: 0x12, // slot 2 | reliable_edge (0x10)
            aux: 0x3001, // DPAD_UP | SOUTH | EAST
            f0: -0.5,
            f1: 0.75,
            f2: 0.25,
            f3: -1.0,
            f4: 32896.0 // lt=128, rt=128
        )
        let gpWire = gpPacket.encode()
        XCTAssertEqual(gpWire.count, FastInputPacket.wireLength)
        XCTAssertEqual(gpWire[0], 5)
        XCTAssertEqual(FastInputPacket.decode(gpWire), gpPacket)

        // 3. macOS HostSessionController responds honestly to GamepadConnect and ignores Disconnect/FastInput
        final class ControlCapture: @unchecked Sendable {
            let lock = NSLock()
            var sent: [Data] = []
        }
        let capture = ControlCapture()
        let controller = HostSessionController()
        controller.onControlSentForTest = { data in
            capture.lock.withLock { capture.sent.append(data) }
        }

        controller.testProcessControlSync(.gamepadConnect(slot: 1, kind: .dualShock4, name: "DualSense"))
        let sentAfterConnect = capture.lock.withLock { capture.sent }
        XCTAssertEqual(sentAfterConnect.count, 1)
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(sentAfterConnect[0]),
            .gamepadStatus(
                slot: 1,
                connected: false,
                driverReady: false,
                kind: .dualShock4,
                message: "macOS 系统限制暂不支持原生虚拟手柄，请连接 Windows 主机使用手柄串流"
            )
        )

        // GamepadDisconnect and FastInputOp::GamepadState are ignored cleanly with zero crash / extra traffic
        capture.lock.withLock { capture.sent.removeAll() }
        controller.testProcessControlSync(.gamepadDisconnect(slot: 1))
        controller.testHandleFastInputSync(gpWire)
        XCTAssertTrue(capture.lock.withLock { capture.sent.isEmpty })
    }

    func testV07StuckControlModifierPreventionFlagsChangedAndNativeDockMissionControl() {
        final class EventCollector: @unchecked Sendable {
            let lock = NSLock()
            var events: [InputAndAXEngine.PostedSyntheticEvent] = []
            func append(_ ev: InputAndAXEngine.PostedSyntheticEvent) { lock.withLock { events.append(ev) } }
            func clear() { lock.withLock { events.removeAll() } }
            func snapshot() -> [InputAndAXEngine.PostedSyntheticEvent] { lock.withLock { events } }
        }

        let collector = EventCollector()
        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 })
        engine.syntheticEventInterceptorForTest = { collector.append($0) }
        let bounds = CGRect(x: 0, y: 0, width: 1920, height: 1080)

        // 1. One-shot Mission Control (Ctrl+Up) and App Expose (Ctrl+Down) without physical Control held
        //    route to native CoreDock notifications and never emit synthetic Control keyboard events.
        XCTAssertTrue(engine.handleKey(macKeycode: 126, modifiers: 0x02, down: true))
        XCTAssertTrue(engine.handleKey(macKeycode: 126, modifiers: 0x02, down: false))
        XCTAssertTrue(engine.handleKey(macKeycode: 125, modifiers: 0x02, down: true))
        XCTAssertTrue(engine.handleKey(macKeycode: 125, modifiers: 0x02, down: false))
        XCTAssertEqual(
            collector.snapshot(),
            [
                .dockNotification(name: MacOSSpaceSwitcher.missionControlNotificationName),
                .dockNotification(name: MacOSSpaceSwitcher.appExposeNotificationName),
            ]
        )

        // 2. Any one-shot Control/Command shortcut (e.g. Ctrl+C) MUST flush empty .flagsChanged on
        //    key-up, and subsequent left clicks MUST stamp flagsRaw == 0 (never inheriting Control).
        collector.clear()
        XCTAssertTrue(engine.handleKey(macKeycode: 8, modifiers: 0x02, down: true))
        XCTAssertTrue(engine.handleKey(macKeycode: 8, modifiers: 0x02, down: false))
        XCTAssertEqual(
            collector.snapshot(),
            [
                .key(keycode: 8, down: true, flagsRaw: CGEventFlags.maskControl.rawValue),
                .key(keycode: 8, down: false, flagsRaw: CGEventFlags.maskControl.rawValue),
                .flagsChanged(keycode: 0, flagsRaw: 0),
            ]
        )

        collector.clear()
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.5, yNorm: 0.5, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.5, yNorm: 0.5, button: .left, down: false, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        let mouseFlags = collector.snapshot().compactMap { ev -> UInt64? in
            if case let .mouse(_, _, _, _, flagsRaw) = ev { return flagsRaw }
            return nil
        }
        XCTAssertFalse(mouseFlags.isEmpty)
        XCTAssertTrue(mouseFlags.allSatisfy { $0 == 0 }, "Left clicks after Ctrl shortcut must have flagsRaw == 0, got \(mouseFlags)")

        // 3. Explicit physical Control key (59) emits .flagsChanged on down/up, allows intentional
        //    Ctrl+Up & Ctrl+Click while held, and restores flagsRaw == 0 immediately on release.
        collector.clear()
        XCTAssertTrue(engine.handleKey(macKeycode: 59, modifiers: 0x02, down: true))
        XCTAssertTrue(engine.handleKey(macKeycode: 126, modifiers: 0x02, down: true))
        XCTAssertTrue(engine.handleKey(macKeycode: 126, modifiers: 0x02, down: false))
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.3, yNorm: 0.4, button: .left, down: true, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        XCTAssertTrue(engine.handleKey(macKeycode: 59, modifiers: 0x00, down: false))
        XCTAssertEqual(
            engine.dispatchPointerButton(xNorm: 0.3, yNorm: 0.4, button: .left, down: false, useCurrentPos: false, displayBounds: bounds),
            .handled
        )
        let events3 = collector.snapshot()
        XCTAssertEqual(events3.first, .flagsChanged(keycode: 59, flagsRaw: CGEventFlags.maskControl.rawValue))
        XCTAssertTrue(events3.contains(.key(keycode: 126, down: true, flagsRaw: CGEventFlags.maskControl.rawValue)))
        XCTAssertTrue(events3.contains(.flagsChanged(keycode: 59, flagsRaw: 0)))
        let clickDownFlags = events3.compactMap { ev -> UInt64? in
            if case let .mouse(typeRaw, _, _, _, flagsRaw) = ev, typeRaw == CGEventType.leftMouseDown.rawValue { return flagsRaw }
            return nil
        }
        let clickUpFlags = events3.compactMap { ev -> UInt64? in
            if case let .mouse(typeRaw, _, _, _, flagsRaw) = ev, typeRaw == CGEventType.leftMouseUp.rawValue { return flagsRaw }
            return nil
        }
        XCTAssertEqual(clickDownFlags, [CGEventFlags.maskControl.rawValue])
        XCTAssertEqual(clickUpFlags, [0])

        // 4. pinchZoom flushes empty .flagsChanged after Cmd+= / Cmd+-
        collector.clear()
        engine.pinchZoom(scaleDelta: 0.2, xNorm: 0.5, yNorm: 0.5, displayBounds: bounds)
        XCTAssertEqual(collector.snapshot().last, .flagsChanged(keycode: 0, flagsRaw: 0))

        // 5. After a synthetic shortcut, resetPressedButtons() flushes empty .flagsChanged AND recreates
        //    syntheticEventSource even when pressedKeycodes is already empty.
        collector.clear()
        let genBefore = engine.syntheticEventSourceGenerationForTest
        engine.resetPressedButtons()
        XCTAssertEqual(engine.syntheticEventSourceGenerationForTest, genBefore + 1)
        XCTAssertEqual(collector.snapshot(), [.flagsChanged(keycode: 0, flagsRaw: 0)])
        collector.clear()
        engine.resetPressedButtons()
        XCTAssertTrue(collector.snapshot().isEmpty, "Repeated teardown must not generate additional keyboard input")
    }

    func testResolveReturnFrameMultiDisplayAndUntrackedFallback() {
        let primary = CGRect(x: 0, y: 0, width: 1800, height: 1169)
        let leftPortrait = CGRect(x: -1080, y: -1920, width: 1080, height: 1920)
        let top4K = CGRect(x: 0, y: -1692, width: 3008, height: 1692)
        let virtualBounds = CGRect(x: 1800, y: 1169, width: 528, height: 1120)
        let physicals = [primary, leftPortrait, top4K]

        // 1. Saved frame on negative-Y secondary 4K monitor is preserved verbatim
        let savedTop4K = CGRect(x: 242, y: -1387, width: 1711, height: 1184)
        let resolvedTop = InputAndAXEngine.resolveReturnFrame(
            savedFrame: savedTop4K,
            currentFrame: CGRect(x: 1800, y: 1203, width: 528, height: 1084),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(resolvedTop, savedTop4K)

        // 2. Saved frame on negative-X/Y left portrait monitor is preserved verbatim
        let savedLeft = CGRect(x: -1080, y: -630, width: 1080, height: 630)
        let resolvedLeft = InputAndAXEngine.resolveReturnFrame(
            savedFrame: savedLeft,
            currentFrame: CGRect(x: 1800, y: 1203, width: 528, height: 1084),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(resolvedLeft, savedLeft)

        // 3. Untracked window on virtual display (savedFrame == nil) falls back cleanly to primary physical display
        let untracked = InputAndAXEngine.resolveReturnFrame(
            savedFrame: nil,
            currentFrame: CGRect(x: 1800, y: 1203, width: 780, height: 620),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(untracked, displayBounds: primary))
        XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(untracked, displayBounds: virtualBounds))
        XCTAssertGreaterThanOrEqual(untracked.minY, 38)
        XCTAssertEqual(untracked.width, 780)
        XCTAssertEqual(untracked.height, 620)

        // 4. Corrupted savedFrame pointing inside virtualBounds is rejected in favor of primary physical display
        let corruptedSaved = CGRect(x: 1800, y: 1203, width: 528, height: 1084)
        let resolvedCorrupted = InputAndAXEngine.resolveReturnFrame(
            savedFrame: corruptedSaved,
            currentFrame: corruptedSaved,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(resolvedCorrupted, displayBounds: primary))
        XCTAssertFalse(InputAndAXEngine.isWindowFrameOnDisplay(resolvedCorrupted, displayBounds: virtualBounds))
        XCTAssertLessThanOrEqual(resolvedCorrupted.maxY, primary.maxY)

        // 5. Unplugged original monitor falls back to primary display while clamping oversized dimensions
        let unpluggedSaved = CGRect(x: 5000, y: -2000, width: 2560, height: 1440)
        let resolvedUnplugged = InputAndAXEngine.resolveReturnFrame(
            savedFrame: unpluggedSaved,
            currentFrame: CGRect(x: 1800, y: 1203, width: 528, height: 1084),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary
        )
        XCTAssertTrue(InputAndAXEngine.isWindowFrameOnDisplay(resolvedUnplugged, displayBounds: primary))
        XCTAssertLessThanOrEqual(resolvedUnplugged.width, primary.width - 48)
        XCTAssertLessThanOrEqual(resolvedUnplugged.height, primary.height - 62)
    }

    func testSelectMacOSSnatchedWindowsToRestoreExcludesUserPulledAndSystemWindows() {
        let hostPid: pid_t = 9999
        let preConnect: [UInt32: (pid: pid_t, frame: CGRect)] = [
            101: (pid: 11309, frame: CGRect(x: 1114, y: -1401, width: 780, height: 620)), // Lumen on Display 5
            102: (pid: 33780, frame: CGRect(x: 242, y: -1387, width: 1711, height: 1184)), // Explicitly pulled
            103: (pid: 604, frame: CGRect(x: -1080, y: -630, width: 1080, height: 630)), // Still on physical Display 4
            104: (pid: hostPid, frame: CGRect(x: 200, y: 200, width: 500, height: 400)), // VelaHost itself (excluded)
        ]

        let candidates: [AutoFollowWindowCandidate] = [
            // Window 101 was silently snatched by macOS WindowServer onto virtual display
            AutoFollowWindowCandidate(
                windowId: 101,
                pid: 11309,
                appName: "Lumen",
                bundleId: "com.example.lumen",
                bounds: CGRect(x: 1800, y: 1203, width: 780, height: 620),
                isOnVirtualDisplay: true
            ),
            // Window 102 was explicitly pulled by Vela user -> MUST NOT be restored by anti-snatch guard
            AutoFollowWindowCandidate(
                windowId: 102,
                pid: 33780,
                appName: "Antigravity",
                bundleId: "com.google.antigravity",
                bounds: CGRect(x: 1800, y: 1203, width: 528, height: 1084),
                isOnVirtualDisplay: true
            ),
            // Window 103 remained on its physical display
            AutoFollowWindowCandidate(
                windowId: 103,
                pid: 604,
                appName: "微信",
                bundleId: "com.tencent.xinWeChat",
                bounds: CGRect(x: -1080, y: -630, width: 1080, height: 630),
                isOnVirtualDisplay: false
            ),
            // Window 104 belongs to VelaHost itself -> excluded
            AutoFollowWindowCandidate(
                windowId: 104,
                pid: hostPid,
                appName: "VelaHost",
                bundleId: "app.vela.host",
                bounds: CGRect(x: 1800, y: 1203, width: 500, height: 400),
                isOnVirtualDisplay: true
            ),
            // Window 105 is newly created directly on virtual display (not in preConnect) -> untouched
            AutoFollowWindowCandidate(
                windowId: 105,
                pid: 40000,
                appName: "TextEdit",
                bundleId: "com.apple.TextEdit",
                bounds: CGRect(x: 1810, y: 1210, width: 500, height: 600),
                isOnVirtualDisplay: true
            ),
        ]

        let toRestore = WindowOrchestrator.selectMacOSSnatchedWindowsToRestore(
            preConnectPhysicalFrames: preConnect,
            currentCandidates: candidates,
            explicitlyPulledWindowIds: [102],
            hostPid: hostPid
        )
        XCTAssertEqual(toRestore.count, 1)
        XCTAssertEqual(toRestore.first?.windowId, 101)
        XCTAssertEqual(toRestore.first?.pid, 11309)
        XCTAssertEqual(toRestore.first?.originalFrame, CGRect(x: 1114, y: -1401, width: 780, height: 620))
    }

    func testUpdaterStaleCdnNeverShadowsFresherDirectCdnOrMirror() async throws {
        XCTAssertFalse(
            VelaUpdater.updateFeedCDNBases.contains(where: { $0.contains("gcore.jsdelivr.net") }),
            "gcore.jsdelivr.net must not be actively polled"
        )

        let key = Curve25519.Signing.PrivateKey()
        let pubHex = key.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let validSha = String(repeating: "cd", count: 32)
        func signedManifest(_ version: String, build: String) throws -> (Data, Data) {
            let data = Data("""
            {
              "version": "\(version)",
              "build": "\(build)",
              "url": "https://github.com/Surfire/Vela/releases/download/v\(version)/Vela-macos-arm64.zip",
              "sha256": "\(validSha)",
              "notes": "Release \(version)"
            }
            """.utf8)
            let sig = try Data((key.signature(for: data).base64EncodedString() + "\n").utf8)
            return (data, sig)
        }

        let (rc2Data, rc2Sig) = try signedManifest("0.7.0-rc.2", build: "23")
        let (rc4Data, rc4Sig) = try signedManifest("0.7.0-rc.4", build: "25")
        let (rc5Data, rc5Sig) = try signedManifest("0.7.0-rc.5", build: "26")
        let directRc5URL = "https://github.com/Surfire/Vela/releases/download/v0.7.0-rc.5/vela-update-macos.json"
        let releasesJSON = Data("""
        [
          {
            "draft": false,
            "prerelease": true,
            "tag_name": "v0.7.0-rc.5",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "\(directRc5URL)"}
            ]
          }
        ]
        """.utf8)

        // 1. Fast stale CDN (rc.2 <= installed rc.4) MUST NOT cancel slower Direct GitHub (rc.5).
        let directWinsUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "fastly.jsdelivr.net" || url.host == "cdn.jsdelivr.net" {
                    return url.path.hasSuffix(".sig") ? rc2Sig : rc2Data
                }
                if url.host == "api.github.com" {
                    try await Task.sleep(nanoseconds: 80_000_000)
                    return releasesJSON
                }
                if url.absoluteString == directRc5URL { return rc5Data }
                if url.absoluteString == "\(directRc5URL).sig" { return rc5Sig }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.7.0-rc.4",
            currentBuildOverride: "25",
            cdnFreshnessGraceSeconds: 0.25,
            staleDirectWaitSeconds: 0.6
        )
        let res1 = try await directWinsUpdater.checkForUpdates(channel: .prerelease)
        XCTAssertEqual(res1.release?.version, "0.7.0-rc.5")

        // 2. Direct fails + CDN #1 fast returns rc.4 + CDN #2 slower returns rc.5 -> MUST pick rc.5!
        let siblingCdnUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "api.github.com" {
                    throw VelaUpdateError("direct blocked")
                }
                if url.host == "fastly.jsdelivr.net" {
                    return url.path.hasSuffix(".sig") ? rc4Sig : rc4Data
                }
                if url.host == "cdn.jsdelivr.net" {
                    try await Task.sleep(nanoseconds: 30_000_000)
                    return url.path.hasSuffix(".sig") ? rc5Sig : rc5Data
                }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.7.0-rc.2",
            currentBuildOverride: "23",
            cdnFreshnessGraceSeconds: 0.8,
            staleDirectWaitSeconds: 1.0
        )
        let res2 = try await siblingCdnUpdater.checkForUpdates(channel: .prerelease)
        XCTAssertEqual(res2.release?.version, "0.7.0-rc.5")

        // 3. Direct fails + all CDNs stale (rc.2 <= installed rc.4) -> MUST consult Tier-3 signed mirror and discover rc.5!
        let mirrorRescuesUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "api.github.com" {
                    throw VelaUpdateError("direct unreachable")
                }
                if url.host == "fastly.jsdelivr.net" || url.host == "cdn.jsdelivr.net" {
                    if url.path.contains("mirrors.json") {
                        throw VelaUpdateError("use default mirrors")
                    }
                    return url.path.hasSuffix(".sig") ? rc2Sig : rc2Data
                }
                if url.host == "gh-proxy.org" && url.absoluteString.contains("macos-prerelease.json") {
                    return url.absoluteString.hasSuffix(".sig") ? rc5Sig : rc5Data
                }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.7.0-rc.4",
            currentBuildOverride: "25",
            cdnFreshnessGraceSeconds: 0.2,
            staleDirectWaitSeconds: 0.5
        )
        let res3 = try await mirrorRescuesUpdater.checkForUpdates(channel: .prerelease)
        XCTAssertEqual(res3.release?.version, "0.7.0-rc.5")

        // 4. Direct fails + all CDNs stale on .stable -> MUST rescue via single-hop mirrored raw macos-stable.json!
        let (stableOldData, stableOldSig) = try signedManifest("0.8.3", build: "45")
        let (stableNewData, stableNewSig) = try signedManifest("0.8.4", build: "46")
        let stableMirrorRescuesUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "github.com" {
                    throw VelaUpdateError("direct unreachable")
                }
                if url.host == "fastly.jsdelivr.net" || url.host == "cdn.jsdelivr.net" {
                    if url.path.contains("mirrors.json") {
                        throw VelaUpdateError("use default mirrors")
                    }
                    return url.path.hasSuffix(".sig") ? stableOldSig : stableOldData
                }
                if url.host == "gh-proxy.org" && url.absoluteString.contains("raw.githubusercontent.com/Surfire/Vela/update-feed/macos-stable.json") {
                    return url.absoluteString.hasSuffix(".sig") ? stableNewSig : stableNewData
                }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.8.3",
            currentBuildOverride: "45",
            cdnFreshnessGraceSeconds: 0.2,
            staleDirectWaitSeconds: 0.5
        )
        let res4 = try await stableMirrorRescuesUpdater.checkForUpdates(channel: .stable)
        XCTAssertEqual(res4.release?.version, "0.8.4")
    }

    func testWindowPlacementLedgerIdempotencyAndStraddleClamping() {
        let primary = CGRect(x: 0, y: 0, width: 1800, height: 1169)
        let leftPortrait = CGRect(x: -1080, y: -1920, width: 1080, height: 1920)
        let top4K = CGRect(x: 0, y: -1692, width: 3008, height: 1692)
        let virtualBounds = CGRect(x: 1800, y: 1169, width: 528, height: 1120)
        let physicals = [primary, leftPortrait, top4K]

        let wid: UInt32 = 119868
        let pid: pid_t = 33780
        let orig4K = CGRect(x: 0, y: -1662, width: 3008, height: 1662)
        let onVirtualFrame = CGRect(x: 1800, y: 1203, width: 920, height: 1090)
        let driftedStraddle = CGRect(x: 523, y: -830, width: 2485, height: 1662)

        // 0. resolveReturnFrame preserves clean full-4K frame verbatim and clamps cross-display straddles
        XCTAssertEqual(
            InputAndAXEngine.resolveReturnFrame(
                savedFrame: orig4K,
                currentFrame: onVirtualFrame,
                virtualBounds: virtualBounds,
                physicalDisplayBounds: physicals,
                primaryDisplayBounds: primary
            ),
            orig4K
        )
        let clampedStraddle = InputAndAXEngine.resolveReturnFrame(
            savedFrame: driftedStraddle,
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(clampedStraddle, CGRect(x: 523, y: -1662, width: 2485, height: 1662))
        XCTAssertLessThanOrEqual(clampedStraddle.maxY, top4K.maxY)

        var ledger = WindowPlacementLedger()

        // 1. P(P(W)) == P(W): double pull preserves exact original 4K frame
        let p1 = ledger.beginPull(
            windowId: wid,
            pid: pid,
            currentFrame: orig4K,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(p1, .proceed(savedOriginalFrame: orig4K, alreadyPulled: false))

        let p2 = ledger.beginPull(
            windowId: wid,
            pid: pid,
            currentFrame: onVirtualFrame,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(p2, .proceed(savedOriginalFrame: orig4K, alreadyPulled: true))

        // 2. R(R(W)) == R(W): duplicate return during in-flight return is a no-op
        let r1 = ledger.beginReturn(
            windowId: wid,
            liveSnapshot: (pid, onVirtualFrame),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(r1, .restore(pid: pid, targetFrame: orig4K, tracked: true))

        let r1Dup = ledger.beginReturn(
            windowId: wid,
            liveSnapshot: (pid, onVirtualFrame),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(r1Dup, .noOpAlreadyReturning)

        // 3. P during in-flight R reclaims exact original 4K frame (never captures mid-flight drift!)
        let pMidReturn = ledger.beginPull(
            windowId: wid,
            pid: pid,
            currentFrame: driftedStraddle,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(pMidReturn, .proceed(savedOriginalFrame: orig4K, alreadyPulled: false))

        // 4. Unconverged return preserves original 4K anchor on next pull (no snowball drift to Display 1!)
        let r2 = ledger.beginReturn(
            windowId: wid,
            liveSnapshot: (pid, onVirtualFrame),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(r2, .restore(pid: pid, targetFrame: orig4K, tracked: true))
        ledger.finishReturn(
            windowId: wid,
            converged: false,
            observedFrame: driftedStraddle,
            virtualBounds: virtualBounds
        )
        let pAfterUnconverged = ledger.beginPull(
            windowId: wid,
            pid: pid,
            currentFrame: driftedStraddle,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(pAfterUnconverged, .proceed(savedOriginalFrame: orig4K, alreadyPulled: false))

        // 5. Converged return makes subsequent duplicate return a strict no-op (never teleports physical window)
        let r3 = ledger.beginReturn(
            windowId: wid,
            liveSnapshot: (pid, onVirtualFrame),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(r3, .restore(pid: pid, targetFrame: orig4K, tracked: true))
        ledger.finishReturn(
            windowId: wid,
            converged: true,
            observedFrame: orig4K,
            virtualBounds: virtualBounds
        )
        let rAfterSettled = ledger.beginReturn(
            windowId: wid,
            liveSnapshot: (pid, orig4K),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(rAfterSettled, .noOpAlreadyOnPhysical)

        // 6. Manual user drag to Display 4 after converged return is honored on next pull
        let userMovedLeft = CGRect(x: -1080, y: -1500, width: 1080, height: 1400)
        let pAfterManualDrag = ledger.beginPull(
            windowId: wid,
            pid: pid,
            currentFrame: userMovedLeft,
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(pAfterManualDrag, .proceed(savedOriginalFrame: userMovedLeft, alreadyPulled: false))

        // 7. beginReturnAll(includeInFlightReturns: true) still evacuates in-flight returns during sync teardown
        let r4 = ledger.beginReturn(
            windowId: wid,
            liveSnapshot: (pid, onVirtualFrame),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(r4, .restore(pid: pid, targetFrame: userMovedLeft, tracked: true))
        let syncPlan = ledger.beginReturnAll(
            virtualBounds: virtualBounds,
            physicalDisplayBounds: physicals,
            primaryDisplayBounds: primary,
            onVirtualCandidates: [],
            liveSnapshotProvider: { _ in (pid, onVirtualFrame) },
            hostPid: 9999,
            includeInFlightReturns: true
        )
        XCTAssertEqual(syncPlan.count, 1)
        XCTAssertEqual(syncPlan.first?.windowId, wid)
        XCTAssertEqual(syncPlan.first?.targetFrame, userMovedLeft)
    }

    func testDiscreteMouseWheelPopulatesLineDeltaForChromeAndPreservesTrackpadPixels() throws {
        // Issue #23: discrete mouse wheel sends isolated `.changed` without `.began`, with pixel-scaled
        // delta ±10/notch. `buildScrollCGEvent` MUST construct a `.line`-unit CGEvent so macOS populates
        // BOTH `scrollWheelEventDeltaAxis1` (read by Chrome when `isContinuous == 0`) AND
        // `scrollWheelEventPointDeltaAxis1` (read by Safari/AppKit).
        XCTAssertEqual(InputAndAXEngine.discreteLineNotches(fromPixelDelta: 0), 0)
        XCTAssertEqual(InputAndAXEngine.discreteLineNotches(fromPixelDelta: 10), 1)
        XCTAssertEqual(InputAndAXEngine.discreteLineNotches(fromPixelDelta: -10), -1)
        XCTAssertEqual(InputAndAXEngine.discreteLineNotches(fromPixelDelta: -30), -3)
        XCTAssertEqual(InputAndAXEngine.discreteLineNotches(fromPixelDelta: 4), 1)
        XCTAssertEqual(InputAndAXEngine.discreteLineNotches(fromPixelDelta: -4), -1)

        let discreteSpec = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 0,
            dy: -30,
            wasGestureActive: false,
            wasMomentum: false
        )
        XCTAssertFalse(discreteSpec.isContinuous)
        let discreteEvent = try XCTUnwrap(InputAndAXEngine.buildScrollCGEvent(
            source: nil,
            spec: discreteSpec,
            activeFlags: []
        ))
        XCTAssertEqual(discreteEvent.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(discreteEvent.getIntegerValueField(.scrollWheelEventDeltaAxis1), -3)
        XCTAssertEqual(discreteEvent.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -30)
        XCTAssertEqual(discreteEvent.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1), -3.0, accuracy: 0.002)
        XCTAssertEqual(discreteEvent.getIntegerValueField(.scrollWheelEventScrollPhase), 0)
        XCTAssertEqual(discreteEvent.getIntegerValueField(.scrollWheelEventMomentumPhase), 0)
        XCTAssertEqual(discreteEvent.getIntegerValueField(.scrollWheelEventScrollCount), 0)

        // Issue #37: sub-line discrete mouse wheel tick (`dy = -1`, i.e. macOS `scrollingDeltaY = -0.1`)
        // MUST keep non-zero `DeltaAxis1 = -1` for Chrome while preserving `-1` pt / `-0.1` fixedPt
        // instead of amplifying 10x to `-10` pt / `-1.0` lines.
        let subLineSpec = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 0,
            dy: -1,
            wasGestureActive: false,
            wasMomentum: false
        )
        let subLineEvent = try XCTUnwrap(InputAndAXEngine.buildScrollCGEvent(
            source: nil,
            spec: subLineSpec,
            activeFlags: []
        ))
        XCTAssertEqual(subLineEvent.getIntegerValueField(.scrollWheelEventIsContinuous), 0)
        XCTAssertEqual(subLineEvent.getIntegerValueField(.scrollWheelEventDeltaAxis1), -1)
        XCTAssertEqual(subLineEvent.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -1)
        XCTAssertEqual(subLineEvent.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1), -0.1, accuracy: 0.002)
        XCTAssertEqual(subLineEvent.getIntegerValueField(.scrollWheelEventScrollCount), 0)

        // Continuous trackpad gesture (`.began` -> `.changed`) stays `.pixel` with `isContinuous == 1`.
        let trackpadSpec = InputAndAXEngine.scrollEventSpec(
            for: .changed,
            dx: 0,
            dy: -14,
            wasGestureActive: true,
            wasMomentum: false
        )
        XCTAssertTrue(trackpadSpec.isContinuous)
        let trackpadEvent = try XCTUnwrap(InputAndAXEngine.buildScrollCGEvent(
            source: nil,
            spec: trackpadSpec,
            activeFlags: []
        ))
        XCTAssertEqual(trackpadEvent.getIntegerValueField(.scrollWheelEventIsContinuous), 1)
        XCTAssertEqual(trackpadEvent.getIntegerValueField(.scrollWheelEventPointDeltaAxis1), -14)
        XCTAssertEqual(trackpadEvent.getIntegerValueField(.scrollWheelEventScrollPhase), Int64(CGScrollPhase.changed.rawValue))
    }

    func testSavedHostSanitizesLegacy67CharP2pFingerprintAndSessionPoolPreservesTlsPin() {
        let validTls = String(repeating: "a", count: 64)
        let p2pId = String(repeating: "b", count: 64)
        let corrupted67 = "p2p" + p2pId
        XCTAssertEqual(corrupted67.count, 67)

        // Legacy disk entry with 67-char "p2p<64>" in fingerprint self-heals cleanly.
        let healed = VelaSavedHost(name: "Win PC", fingerprint: corrupted67)
        XCTAssertEqual(healed.fingerprint, "")
        XCTAssertEqual(healed.p2pEndpointId, p2pId)

        // Session pool receiving "p2p:<64>" on P2P connect must NEVER overwrite valid TLS pin.
        let pool = VelaViewerSessionPool()
        let host = VelaSavedHost(name: "Win PC", fingerprint: validTls, p2pEndpointId: p2pId)
        let open = pool.openSlot(for: host)
        let outcome = pool.markSlotTransportConnected(
            epoch: open.connectionEpoch,
            remote: "p2p:relay:bbbbbbbb",
            fingerprint: "p2p:\(p2pId)",
            isLikelyWanRoute: true
        )
        XCTAssertEqual(outcome?.fingerprint, "")
        XCTAssertEqual(pool.slot(for: open.slotId)?.savedHost.fingerprint, validTls)
        XCTAssertEqual(pool.slot(for: open.slotId)?.savedHost.p2pEndpointId, p2pId)
    }

    func testSelfProcessAXPolicyExcludesOwnPidFromWindowListRefitReturnAndBackgroundAX() {
        let selfPid = ProcessInfo.processInfo.processIdentifier
        let otherPid = selfPid + 101

        // 1. Pure PID & system-wide AX query guards
        XCTAssertTrue(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: selfPid, selfPid: selfPid))
        XCTAssertFalse(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: otherPid, selfPid: selfPid))
        XCTAssertFalse(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: 0, selfPid: selfPid))
        XCTAssertFalse(InputAndAXEngine.shouldSkipSelfProcessAX(targetPid: -1, selfPid: selfPid))
        XCTAssertFalse(InputAndAXEngine.shouldQuerySystemWideAX(frontmostPid: selfPid, selfPid: selfPid))
        XCTAssertTrue(InputAndAXEngine.shouldQuerySystemWideAX(frontmostPid: otherPid, selfPid: selfPid))
        XCTAssertTrue(InputAndAXEngine.shouldQuerySystemWideAX(frontmostPid: 0, selfPid: selfPid))

        // 2. Real AXUIElementGetPid self-process detection (no AppKit main-thread dispatch)
        let selfAppElement = AXUIElementCreateApplication(selfPid)
        let otherAppElement = AXUIElementCreateApplication(otherPid)
        XCTAssertTrue(InputAndAXEngine.isSelfProcessAXElement(selfAppElement, selfPid: selfPid))
        XCTAssertFalse(InputAndAXEngine.isSelfProcessAXElement(otherAppElement, selfPid: selfPid))

        // 3. Managed window listing & filtering strictly exclude self-PID (both bundled & unbundled)
        XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: selfPid, bundleId: "app.vela.host", selfPid: selfPid))
        XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: selfPid, bundleId: "", selfPid: selfPid))
        XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: otherPid, bundleId: "com.apple.WindowManager", selfPid: selfPid))
        XCTAssertTrue(InputAndAXEngine.shouldExcludeManagedWindow(pid: otherPid, bundleId: "com.apple.dock", selfPid: selfPid))
        XCTAssertFalse(InputAndAXEngine.shouldExcludeManagedWindow(pid: otherPid, bundleId: "com.apple.Safari", selfPid: selfPid))

        let displayBoundsMap: [(UInt8, CGDirectDisplayID, CGRect)] = [
            (1, 100, CGRect(x: 0, y: 0, width: 1920, height: 1080)),
            (2, 200, CGRect(x: 1920, y: 0, width: 1200, height: 900)),
        ]
        let rawWindowList: [[String: Any]] = [
            [
                kCGWindowLayer as String: 0,
                kCGWindowNumber as String: UInt32(101),
                kCGWindowOwnerPID as String: selfPid,
                kCGWindowOwnerName as String: "VelaHost",
                kCGWindowName as String: "Vela 桌面控制",
                kCGWindowBounds as String: ["X": CGFloat(40), "Y": CGFloat(40), "Width": CGFloat(1200), "Height": CGFloat(760)],
            ],
            [
                kCGWindowLayer as String: 0,
                kCGWindowNumber as String: UInt32(102),
                kCGWindowOwnerPID as String: selfPid,
                kCGWindowOwnerName as String: "vela-host",
                kCGWindowName as String: "Settings",
                kCGWindowBounds as String: ["X": CGFloat(200), "Y": CGFloat(200), "Width": CGFloat(640), "Height": CGFloat(480)],
            ],
            [
                kCGWindowLayer as String: 0,
                kCGWindowNumber as String: UInt32(103),
                kCGWindowOwnerPID as String: otherPid,
                kCGWindowOwnerName as String: "Safari",
                kCGWindowName as String: "Docs",
                kCGWindowBounds as String: ["X": CGFloat(1960), "Y": CGFloat(60), "Width": CGFloat(1000), "Height": CGFloat(700)],
            ],
            [
                kCGWindowLayer as String: 0,
                kCGWindowNumber as String: UInt32(104),
                kCGWindowOwnerPID as String: otherPid + 1,
                kCGWindowOwnerName as String: "Dock",
                kCGWindowName as String: "Dock",
                kCGWindowBounds as String: ["X": CGFloat(0), "Y": CGFloat(0), "Width": CGFloat(1920), "Height": CGFloat(1080)],
            ],
        ]
        let bundleMap: [pid_t: String] = [
            selfPid: "app.vela.host",
            otherPid: "com.apple.Safari",
            otherPid + 1: "com.apple.dock",
        ]
        let managed = InputAndAXEngine.buildManagedWindowList(
            from: rawWindowList,
            displayBoundsMap: displayBoundsMap,
            virtualDisplayID: 200,
            bundleIdForPid: { bundleMap[$0] ?? "" },
            selfPid: selfPid
        )
        XCTAssertEqual(managed.map(\.windowId), [103])
        XCTAssertEqual(managed.first?.isOnVirtualDisplay, true)

        let filtered = InputAndAXEngine.filterManagedWindows([
            VelaWindowInfo(windowId: 101, pid: selfPid, appName: "VelaHost", bundleId: "app.vela.host", title: "Viewer", displayIndex: 1, isOnVirtualDisplay: false),
            VelaWindowInfo(windowId: 103, pid: otherPid, appName: "Safari", bundleId: "com.apple.Safari", title: "Docs", displayIndex: 2, isOnVirtualDisplay: true),
        ], selfPid: selfPid)
        XCTAssertEqual(filtered.map(\.windowId), [103])

        // 4. Topmost point hit-test detects self-PID even behind WindowManager / invisible overlays,
        //    and returns external PID when an external window is genuinely in front of VelaHost.
        let hitList: [[String: Any]] = [
            [
                kCGWindowLayer as String: 25,
                kCGWindowAlpha as String: 0.0,
                kCGWindowOwnerPID as String: otherPid + 2,
                kCGWindowBounds as String: ["X": CGFloat(0), "Y": CGFloat(0), "Width": CGFloat(1920), "Height": CGFloat(1080)],
            ],
            [
                kCGWindowLayer as String: 0,
                kCGWindowOwnerPID as String: otherPid + 3,
                kCGWindowBounds as String: ["X": CGFloat(0), "Y": CGFloat(0), "Width": CGFloat(1920), "Height": CGFloat(1080)],
            ],
            [
                kCGWindowLayer as String: 0,
                kCGWindowOwnerPID as String: otherPid,
                kCGWindowBounds as String: ["X": CGFloat(800), "Y": CGFloat(100), "Width": CGFloat(500), "Height": CGFloat(400)],
            ],
            [
                kCGWindowLayer as String: 0,
                kCGWindowOwnerPID as String: selfPid,
                kCGWindowBounds as String: ["X": CGFloat(40), "Y": CGFloat(40), "Width": CGFloat(1200), "Height": CGFloat(760)],
            ],
        ]
        let hitBundles: [pid_t: String] = [
            otherPid + 3: "com.apple.WindowManager",
            otherPid: "com.apple.Safari",
            selfPid: "app.vela.host",
        ]
        XCTAssertEqual(
            InputAndAXEngine.topmostWindowOwnerPid(at: CGPoint(x: 200, y: 200), in: hitList, bundleIdForPid: { hitBundles[$0] ?? "" }),
            selfPid
        )
        XCTAssertEqual(
            InputAndAXEngine.topmostWindowOwnerPid(at: CGPoint(x: 900, y: 200), in: hitList, bundleIdForPid: { hitBundles[$0] ?? "" }),
            otherPid
        )

        // 5. Background AX primitives on `app.vela.ax.serial` bail out cleanly for self-PID without touching AppKit
        let engine = InputAndAXEngine(hidIdleProvider: { 5.0 })
        let axDone = expectation(description: "self-process AX guards complete on background axQueue without crashing")
        engine.testEnqueueOnAxQueue {
            let axSelfEl = AXUIElementCreateApplication(selfPid)
            XCTAssertNil(engine.findAXWindow(pid: selfPid, windowId: 101, nearFrame: CGRect(x: 40, y: 40, width: 1200, height: 760)))
            XCTAssertEqual(engine.setAXPosition(axSelfEl, CGPoint(x: 10, y: 20)), .cannotComplete)
            XCTAssertEqual(engine.setAXSize(axSelfEl, CGSize(width: 800, height: 600)), .cannotComplete)
            axDone.fulfill()
        }
        wait(for: [axDone], timeout: 2.0)

        // 6. WindowPlacementLedger excludes self-PID from refit and returnAll even if pre-populated
        var ledger = WindowPlacementLedger()
        let primary = CGRect(x: 0, y: 0, width: 1920, height: 1080)
        let virtualBounds = CGRect(x: 1920, y: 0, width: 1200, height: 900)
        _ = ledger.beginPull(
            windowId: 101,
            pid: selfPid,
            currentFrame: CGRect(x: 40, y: 40, width: 1200, height: 760),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary
        )
        _ = ledger.beginPull(
            windowId: 103,
            pid: otherPid,
            currentFrame: CGRect(x: 100, y: 100, width: 900, height: 600),
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary
        )
        XCTAssertEqual(ledger.pulledWindowIds(excludingPid: selfPid), [103])
        let returnPlan = ledger.beginReturnAll(
            virtualBounds: virtualBounds,
            physicalDisplayBounds: [primary],
            primaryDisplayBounds: primary,
            onVirtualCandidates: [
                AutoFollowWindowCandidate(
                    windowId: 101,
                    pid: selfPid,
                    appName: "VelaHost",
                    bundleId: "app.vela.host",
                    bounds: CGRect(x: 1920, y: 34, width: 1200, height: 860),
                    isOnVirtualDisplay: true
                ),
            ],
            liveSnapshotProvider: { wid in
                wid == 101
                    ? (selfPid, CGRect(x: 1920, y: 34, width: 1200, height: 860))
                    : (otherPid, CGRect(x: 1920, y: 34, width: 1200, height: 860))
            },
            hostPid: selfPid,
            includeInFlightReturns: true
        )
        XCTAssertEqual(returnPlan.map(\.windowId), [103])

        // 7. injectUnicodeText skips AX query/insert when frontmost or focused PID is selfPid
        final class SelfAxCounter: @unchecked Sendable {
            private let lock = NSLock()
            var axQueryCount = 0
            var axInsertCount = 0
            var cgEventCount = 0
            var frontmostPid: pid_t = 0
            var focusedPid: pid_t = 0
            func incQuery() { lock.withLock { axQueryCount += 1 } }
            func incInsert() { lock.withLock { axInsertCount += 1 } }
            func incCGEvent() { lock.withLock { cgEventCount += 1 } }
            func snapshot() -> (q: Int, ins: Int, cg: Int) { lock.withLock { (q: axQueryCount, ins: axInsertCount, cg: cgEventCount) } }
        }
        let counter = SelfAxCounter()
        counter.frontmostPid = selfPid
        let selfDeps = InputAndAXEngine.TextInjectionDependencies(
            frontmostApp: { (counter.frontmostPid, "app.vela.host") },
            queryFocusedAX: {
                counter.incQuery()
                return InputAndAXEngine.AXTextFocusSnapshot(
                    focusedPid: counter.focusedPid,
                    focusedBundleId: "app.vela.host",
                    canUseAX: true,
                    tryAXInsert: { _ in
                        counter.incInsert()
                        return true
                    }
                )
            },
            dispatchCGEventUnicode: { _, _ in
                counter.incCGEvent()
                return true
            },
            dispatchTransientClipboardPaste: { text, _, _, _ in .injected(.transientClipboardPaste(text: text)) }
        )
        let textEngine = InputAndAXEngine(hidIdleProvider: { 5.0 }, textInjectionDeps: selfDeps)
        let resFrontSelf = textEngine.injectUnicodeText("hello", bracketedPasteIfMultiline: true)
        XCTAssertEqual(resFrontSelf, .injected(.cgEventUnicode(text: "hello")))
        XCTAssertEqual(counter.snapshot().q, 0, "Must never query system-wide AX when selfPid is frontmost")
        XCTAssertEqual(counter.snapshot().ins, 0, "Must never invoke AX insert on selfPid")
        XCTAssertEqual(counter.snapshot().cg, 1)

        // Even when frontmost is external, a focused AX element owned by selfPid must never be AX-inserted
        counter.frontmostPid = otherPid
        counter.focusedPid = selfPid
        let resFocusedSelf = textEngine.injectUnicodeText("world", bracketedPasteIfMultiline: true)
        XCTAssertEqual(resFocusedSelf, .injected(.cgEventUnicode(text: "world")))
        XCTAssertEqual(counter.snapshot().q, 1)
        XCTAssertEqual(counter.snapshot().ins, 0, "Must never invoke AX insert when focused element belongs to selfPid")
        XCTAssertEqual(counter.snapshot().cg, 2)
    }

    func testV08AxTreePoliciesSnapshotDimsAndPermissionTierGate() throws {
        // 1. Secure password field predicate (hard zero-read OS invariant)
        XCTAssertTrue(AxTreeSnapshotEngine.isSecureElement(role: "AXSecureTextField", subrole: ""))
        XCTAssertTrue(AxTreeSnapshotEngine.isSecureElement(role: "AXTextField", subrole: "AXSecureTextField"))
        XCTAssertTrue(AxTreeSnapshotEngine.isSecureElement(role: "AXTextField", subrole: "AXPasswordField"))
        XCTAssertFalse(AxTreeSnapshotEngine.isSecureElement(role: "AXTextField", subrole: "AXSearchField"))
        XCTAssertFalse(AxTreeSnapshotEngine.isSecureElement(role: "AXButton", subrole: ""))

        // 2. Snapshot-bound element token formatting & parsing
        let tok = AxTreeSnapshotEngine.formatToken(generation: 0x0000_002a, index: 13)
        XCTAssertEqual(tok, "s0000002a:13")
        let parsed = try XCTUnwrap(AxTreeSnapshotEngine.parseToken(tok))
        XCTAssertEqual(parsed.generation, 42)
        XCTAssertEqual(parsed.index, 13)
        XCTAssertNil(AxTreeSnapshotEngine.parseToken("s00000000:0"))
        XCTAssertNil(AxTreeSnapshotEngine.parseToken("bad:1"))
        XCTAssertNil(AxTreeSnapshotEngine.parseToken("s123:0"))

        // 3. Hard depth/node bounds clamping
        let defaultLimits = AxTreeSnapshotEngine.clampLimits(maxDepth: 0, maxNodes: 0)
        XCTAssertEqual(defaultLimits.depth, 5)
        XCTAssertEqual(defaultLimits.nodes, 120)
        let cappedLimits = AxTreeSnapshotEngine.clampLimits(maxDepth: 99, maxNodes: 9999)
        XCTAssertEqual(cappedLimits.depth, 6)
        XCTAssertEqual(cappedLimits.nodes, 150)

        // 4. Rect normalization clamping
        let container = CGRect(x: 100, y: 200, width: 1000, height: 500)
        let rect = CGRect(x: 350, y: 300, width: 250, height: 100)
        let norm = AxTreeSnapshotEngine.normalizeRect(rect, in: container)
        XCTAssertEqual(norm[0], 0.25, accuracy: 0.0001)
        XCTAssertEqual(norm[1], 0.20, accuracy: 0.0001)
        XCTAssertEqual(norm[2], 0.25, accuracy: 0.0001)
        XCTAssertEqual(norm[3], 0.20, accuracy: 0.0001)

        // 5. Snapshot dimension calculation (even, clamped <= 3840)
        let dims1280 = CapturePipeline.computeSnapshotDimensions(sourceWidth: 3008, sourceHeight: 1692, maxWidth: 1280)
        XCTAssertEqual(dims1280.width, 1280)
        XCTAssertEqual(dims1280.height % 2, 0)
        XCTAssertEqual(dims1280.height, 720)
        let dimsNative = CapturePipeline.computeSnapshotDimensions(sourceWidth: 6016, sourceHeight: 3384, maxWidth: 0)
        XCTAssertEqual(dimsNative.width, 3840)

        // 6. Secure field value/actions scrubbed even if passed into ProtocolCodec encoder
        let dirtySecure = VelaAxElementNode(
            token: "s00000001:0",
            role: "AXTextField",
            subrole: "AXSecureTextField",
            name: "Password",
            value: "SHOULD_NEVER_LEAK",
            rectNorm: [0.1, 0.2, 0.3, 0.05],
            actions: ["AXPress"],
            enabled: true,
            focused: true,
            isSecure: true
        )
        let encodedTree = try XCTUnwrap(ProtocolCodec.axTreeResponseJSON(
            requestId: 1,
            generation: 1,
            windowId: 42,
            truncated: false,
            elapsedMs: 12,
            elements: [dirtySecure]
        ))
        if case let .axTreeResponse(_, _, _, _, _, elems) = ProtocolCodec.decodeHostControl(encodedTree) {
            XCTAssertEqual(elems.count, 1)
            XCTAssertTrue(elems[0].isSecure)
            XCTAssertEqual(elems[0].value, "")
            XCTAssertTrue(elems[0].actions.isEmpty)
        } else {
            XCTFail("Expected .axTreeResponse roundtrip")
        }

        // 7. Host permission tier enforcement matrix
        let clickMsg = IncomingControl.pointerButton(xNorm: 0.5, yNorm: 0.5, button: .left, down: true, useCurrentPos: false)
        let snapMsg = IncomingControl.snapshotRequest(requestId: 1, displayId: "primary", windowId: nil, maxWidth: 1280, format: .png)
        let switchPrimary = IncomingControl.displayTargetControl(target: "primary")
        let switchVirtual = IncomingControl.displayTargetControl(target: "virtual")
        let borrowMsg = IncomingControl.confirmFocusBorrow(xNorm: 0.5, yNorm: 0.5, button: .left)

        // ObserveOnly allows snapshots, denies clicks & target switching
        XCTAssertNil(HostSessionController.checkPermissionTier(.observeOnly, for: snapMsg, activeDisplayTargetId: "primary"))
        XCTAssertNotNil(HostSessionController.checkPermissionTier(.observeOnly, for: clickMsg, activeDisplayTargetId: "virtual"))
        XCTAssertNotNil(HostSessionController.checkPermissionTier(.observeOnly, for: switchVirtual, activeDisplayTargetId: "virtual"))

        // VirtualOnly allows virtual clicks & switching to virtual, denies primary clicks / primary switch / borrow
        XCTAssertNil(HostSessionController.checkPermissionTier(.virtualOnly, for: snapMsg, activeDisplayTargetId: "primary"))
        XCTAssertNil(HostSessionController.checkPermissionTier(.virtualOnly, for: clickMsg, activeDisplayTargetId: "virtual"))
        XCTAssertNil(HostSessionController.checkPermissionTier(.virtualOnly, for: switchVirtual, activeDisplayTargetId: "primary"))
        XCTAssertNotNil(HostSessionController.checkPermissionTier(.virtualOnly, for: clickMsg, activeDisplayTargetId: "primary"))
        XCTAssertNotNil(HostSessionController.checkPermissionTier(.virtualOnly, for: switchPrimary, activeDisplayTargetId: "virtual"))
        XCTAssertNotNil(HostSessionController.checkPermissionTier(.virtualOnly, for: borrowMsg, activeDisplayTargetId: "virtual"))

        // FullControl allows all
        XCTAssertNil(HostSessionController.checkPermissionTier(.fullControl, for: clickMsg, activeDisplayTargetId: "primary"))
        XCTAssertNil(HostSessionController.checkPermissionTier(.fullControl, for: borrowMsg, activeDisplayTargetId: "primary"))

        // 8. Phase 2 GuideOverlay allowed in ObserveOnly + JSON roundtrip
        let guideAnn = VelaGuideAnnotation(
            kind: .highlight,
            x1000: 150,
            y1000: 250,
            w1000: 300,
            h1000: 90,
            label: "Click Export",
            ttlMs: 4000
        )
        let guideMsg = IncomingControl.guideOverlay(annotations: [guideAnn], clear: false)
        XCTAssertNil(HostSessionController.checkPermissionTier(.observeOnly, for: guideMsg, activeDisplayTargetId: "primary"))
        let guideData = try XCTUnwrap(ProtocolCodec.guideOverlayJSON([guideAnn], clear: false))
        if case let .guideOverlay(decodedAnns, decodedClear) = ProtocolCodec.decodeControl(guideData) {
            XCTAssertFalse(decodedClear)
            XCTAssertEqual(decodedAnns, [guideAnn])
        } else {
            XCTFail("Expected .guideOverlay roundtrip")
        }

        // 9. Phase 2 Double-Esc emergency stop state machine
        var esc = DoubleEscDetector(windowSeconds: 0.45)
        XCTAssertFalse(esc.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 10.0))
        XCTAssertTrue(esc.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 10.30))
        // Immediately resets so 3rd Esc does not double-trigger
        XCTAssertFalse(esc.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 10.45))
        // Non-Esc key clears armed state
        XCTAssertFalse(esc.recordKeyDown(keyCode: 36, at: 10.50))
        XCTAssertFalse(esc.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 10.60))
        // Outside window does not trigger, inside window triggers
        XCTAssertFalse(esc.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 11.20))
        XCTAssertTrue(esc.recordKeyDown(keyCode: DoubleEscDetector.escapeKeyCode, at: 11.64))
    }

    func testPairingTokenClearsWithoutStaleFallbackOnStop() throws {
        let certDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-pairing-clear-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: certDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: certDir) }

        let ctrl = HostSessionController(
            workspaceProfileStore: WorkspaceProfileStore(fileURL: certDir.appendingPathComponent("profiles.json"))
        )
        _ = try XCTUnwrap(ctrl.start(bindAddr: "127.0.0.1:0", certDir: certDir.path, enableP2P: false))
        let initial = ctrl.pairingToken
        XCTAssertEqual(initial.count, 32, "live server must expose a 32-hex pairing token")

        let rotated = try XCTUnwrap(ctrl.rotatePairingToken())
        XCTAssertEqual(rotated.count, 32)
        XCTAssertNotEqual(rotated, initial)
        XCTAssertEqual(ctrl.pairingToken, rotated)

        ctrl.stop()
        XCTAssertEqual(
            ctrl.pairingToken,
            "",
            "stopped server must never fall back to a stale cached pairing token"
        )
        XCTAssertNil(ctrl.rotatePairingToken())
    }

    func testWave1AKeyIsolationFromSlowWorkQueueAndCausalFifoAfterTextCommit() throws {
        final class OrderTracker: @unchecked Sendable {
            let lock = NSLock()
            var events: [String] = []
            func append(_ label: String) {
                lock.withLock { events.append(label) }
            }
            func snapshot() -> [String] {
                lock.withLock { events }
            }
        }

        let tracker = OrderTracker()
        let textStarted = DispatchSemaphore(value: 0)
        let releaseText = DispatchSemaphore(value: 0)
        let textDeps = InputAndAXEngine.TextInjectionDependencies(
            frontmostApp: { (pid: 4242, bundleId: "com.apple.TextEdit") },
            queryFocusedAX: {
                InputAndAXEngine.AXTextFocusSnapshot(
                    focusedPid: 4242,
                    focusedBundleId: "com.apple.TextEdit",
                    canUseAX: true,
                    tryAXInsert: { text in
                        tracker.append("text-begin:\(text)")
                        textStarted.signal()
                        _ = releaseText.wait(timeout: .now() + 2.0)
                        tracker.append("text-end:\(text)")
                        return true
                    }
                )
            },
            dispatchCGEventUnicode: { _, _ in true },
            dispatchTransientClipboardPaste: { _, _, _, _ in .injected(.transientClipboardPaste(text: "")) }
        )

        let engine = InputAndAXEngine(hidIdleProvider: { 10.0 }, textInjectionDeps: textDeps)
        let keyDone = DispatchSemaphore(value: 0)
        engine.syntheticEventInterceptorForTest = { ev in
            if case let .key(keycode, down, _) = ev {
                tracker.append("key:\(keycode):\(down ? "down" : "up")")
                if keycode == 0 && !down {
                    keyDone.signal()
                }
            }
        }

        let ctrl = HostSessionController(inputEngine: engine)
        let workQueueEntered = DispatchSemaphore(value: 0)
        let releaseWorkQueue = DispatchSemaphore(value: 0)
        ctrl.testEnqueueOnWorkQueue {
            workQueueEntered.signal()
            _ = releaseWorkQueue.wait(timeout: .now() + 2.0)
        }
        XCTAssertEqual(workQueueEntered.wait(timeout: .now() + 1.0), .success)

        // 1. Keystroke MUST complete immediately on inputFastQueue even while workQueue is blocked!
        ctrl.enqueueFastKeyControl(code: 0, mods: 0, down: true)
        ctrl.enqueueFastKeyControl(code: 0, mods: 0, down: false)
        XCTAssertEqual(
            keyDone.wait(timeout: .now() + 0.5),
            .success,
            ".key must not stall behind a blocked workQueue"
        )
        releaseWorkQueue.signal()

        // 2. Causal FIFO: Return key sent immediately after TextCommit MUST wait until TextCommit finishes!
        ctrl.enqueueTextCommitControl(text: "hello", bracketed: true)
        XCTAssertEqual(textStarted.wait(timeout: .now() + 1.0), .success)
        ctrl.enqueueFastKeyControl(code: 36, mods: 0, down: true)
        ctrl.enqueueFastKeyControl(code: 36, mods: 0, down: false)
        // Before releasing text injection, Return key MUST NOT have fired yet.
        Thread.sleep(forTimeInterval: 0.03)
        XCTAssertFalse(tracker.snapshot().contains("key:36:down"), "Return key must wait behind in-flight TextCommit")
        releaseText.signal()
        ctrl.testDrainFastInputAndTextQueues()

        let events = tracker.snapshot()
        let textEndIdx = try XCTUnwrap(events.firstIndex(of: "text-end:hello"))
        let returnDownIdx = try XCTUnwrap(events.firstIndex(of: "key:36:down"))
        let returnUpIdx = try XCTUnwrap(events.firstIndex(of: "key:36:up"))
        XCTAssertLessThan(textEndIdx, returnDownIdx)
        XCTAssertLessThan(returnDownIdx, returnUpIdx)
    }

    func testWave1AHidCacheLiveCursorSkipAndPidWindowListCaches() {
        final class CounterBox: @unchecked Sendable {
            let lock = NSLock()
            var now: TimeInterval = 100.0
            var hidCalls: Int = 0
            var hidVal: TimeInterval = 5.0
            var liveCursorCalls: Int = 0
            var windowListCalls: Int = 0
            var bundleLookupCalls: Int = 0
        }

        let box = CounterBox()
        let engine = InputAndAXEngine(
            hidIdleProvider: {
                box.lock.withLock {
                    box.hidCalls += 1
                    return box.hidVal
                }
            },
            cacheHidIdleReads: true
        )
        engine.uptimeProviderForTest = { box.lock.withLock { box.now } }
        engine.syntheticEventInterceptorForTest = { _ in }
        engine.liveCursorLocationProviderForTest = {
            box.lock.withLock {
                box.liveCursorCalls += 1
                return CGPoint(x: 100, y: 100)
            }
        }

        // 1. 5ms HID cache coalesces rapid polls and refreshes after >= 5ms.
        XCTAssertEqual(engine.currentPhysicalHidIdleSeconds(), 5.0, accuracy: 1e-6)
        for _ in 0..<20 {
            box.lock.withLock { box.now += 0.0002 } // +4ms total (< 5ms TTL)
            XCTAssertEqual(engine.currentPhysicalHidIdleSeconds(), 5.0, accuracy: 1e-6)
        }
        XCTAssertEqual(box.lock.withLock { box.hidCalls }, 1, "HID idle reads within 5ms TTL must hit cache")

        box.lock.withLock {
            box.now = 100.010 // +10ms (> 5ms TTL)
            box.hidVal = 0.25
        }
        XCTAssertTrue(engine.isMacPhysicalHidActive(), "HID cache must refresh after 5ms TTL and detect active physical HID")
        XCTAssertEqual(box.lock.withLock { box.hidCalls }, 2)

        // 2. Skip currentLiveCursorLocation() IPC inside 60ms syntheticCursorGraceSec.
        box.lock.withLock {
            box.now = 101.0
            box.hidVal = 10.0
        }
        let bounds = CGRect(x: 0, y: 0, width: 1920, height: 1080)
        _ = engine.movePointerAbsolute(xNorm: 0.5, yNorm: 0.5, displayBounds: bounds)
        box.lock.withLock { box.liveCursorCalls = 0 }
        // 10ms after synthetic write (< 60ms grace): movePointerDelta & click(useCurrentPos:true) skip IPC!
        box.lock.withLock { box.now = 101.010 }
        _ = engine.movePointerDelta(dx: 10, dy: 5, displayBounds: bounds)
        _ = engine.dispatchPointerButton(
            xNorm: 0, yNorm: 0, button: .left, down: true, useCurrentPos: true, displayBounds: bounds
        )
        XCTAssertEqual(box.lock.withLock { box.liveCursorCalls }, 0, "must skip live cursor IPC during 60ms synthetic grace")

        // 100ms after synthetic write (>= 60ms grace): live cursor IPC runs to reconcile OS cursor.
        box.lock.withLock { box.now = 101.150 }
        _ = engine.movePointerDelta(dx: 2, dy: 2, displayBounds: bounds)
        XCTAssertEqual(box.lock.withLock { box.liveCursorCalls }, 1)

        // 3. 50ms CGWindowList hit-test cache + PID->bundleId cache + selfPid guard.
        let selfPid = ProcessInfo.processInfo.processIdentifier
        engine.bundleIdLookupForTest = { pid in
            box.lock.withLock { box.bundleLookupCalls += 1 }
            return pid == 9999 ? "com.example.Editor" : "app.vela.host"
        }
        engine.windowListProviderForTest = {
            box.lock.withLock { box.windowListCalls += 1 }
            return [
                [
                    kCGWindowLayer as String: 0,
                    kCGWindowOwnerPID as String: selfPid,
                    kCGWindowBounds as String: ["X": CGFloat(0), "Y": CGFloat(0), "Width": CGFloat(200), "Height": CGFloat(200)],
                ],
                [
                    kCGWindowLayer as String: 0,
                    kCGWindowOwnerPID as String: pid_t(9999),
                    kCGWindowBounds as String: ["X": CGFloat(300), "Y": CGFloat(300), "Width": CGFloat(400), "Height": CGFloat(300)],
                ],
            ]
        }
        box.lock.withLock { box.now = 102.0 }
        // Self-PID hit must return nil (AGENTS.md selfPid guard).
        XCTAssertNil(engine.hitTestWindowOwner(at: CGPoint(x: 50, y: 50)))
        // Real window hit reuses cached window list (<50ms) and caches PID->bundleId!
        let owner1 = engine.hitTestWindowOwner(at: CGPoint(x: 400, y: 400))
        XCTAssertEqual(owner1?.pid, 9999)
        box.lock.withLock { box.now = 102.020 }
        let owner2 = engine.hitTestWindowOwner(at: CGPoint(x: 410, y: 410))
        XCTAssertEqual(owner2?.pid, 9999)
        XCTAssertEqual(box.lock.withLock { box.windowListCalls }, 1, "window list within 50ms TTL must hit cache")
        XCTAssertEqual(box.lock.withLock { box.bundleLookupCalls }, 2, "each PID bundleId should resolve once and cache")

        // After 50ms TTL expires, window list refreshes while PID->bundleId stays cached.
        box.lock.withLock { box.now = 102.060 }
        _ = engine.hitTestWindowOwner(at: CGPoint(x: 410, y: 410))
        XCTAssertEqual(box.lock.withLock { box.windowListCalls }, 2)
        XCTAssertEqual(box.lock.withLock { box.bundleLookupCalls }, 2)

        // Workspace invalidation drops cached PID entry cleanly.
        engine.invalidateCachedPid(9999)
        _ = engine.hitTestWindowOwner(at: CGPoint(x: 410, y: 410))
        XCTAssertEqual(box.lock.withLock { box.bundleLookupCalls }, 3)
    }

    func testWave1BMediaCapsBinaryAssetOffloadAndCursorMetaFlagSettle() {
        final class CaptureBox: @unchecked Sendable {
            let lock = NSLock()
            var controls: [Data] = []
            var assets: [(kind: UInt8, assetId: UInt64, flags: UInt16, payload: Data)] = []
        }

        let box = CaptureBox()
        let ctrl = HostSessionController()
        ctrl.onControlSentForTest = { data in
            box.lock.withLock { box.controls.append(data) }
        }
        ctrl.onBinaryAssetSentForTest = { kind, assetId, flags, payload in
            box.lock.withLock { box.assets.append((kind, assetId, flags, payload)) }
        }

        let samplePng = Data([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4])
        let sampleJpeg = Data([0xFF, 0xD8, 0xFF, 0xE0, 5, 6, 7, 8])
        let sampleIcons = [(bundleId: "com.apple.Terminal", pngBase64: samplePng.base64EncodedString())]
        let sampleWinThumbs = [
            VelaWindowThumbnail(windowId: 42, width: 320, height: 180, jpegBase64: sampleJpeg.base64EncodedString())
        ]
        let sampleDispThumbs = [
            VelaDisplayThumbnailEntry(displayId: "display:1", width: 480, height: 270, jpegBase64: sampleJpeg.base64EncodedString())
        ]
        let sampleClip = (mime: "image/png", dataBase64: samplePng.base64EncodedString(), contentHash: "deadbeef")

        // 1. Legacy peer (before MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1): all 4 bulk types stay on Stream 0.
        ctrl.testDispatchBulkAssetsSync(
            icons: sampleIcons,
            windowThumbnails: sampleWinThumbs,
            displayThumbnails: sampleDispThumbs,
            clipboardImage: sampleClip
        )
        let (legacyControls, legacyAssets) = box.lock.withLock { (box.controls.count, box.assets.count) }
        XCTAssertEqual(legacyControls, 4, "legacy peer must receive all 4 bulk payloads on Stream 0")
        XCTAssertEqual(legacyAssets, 0, "legacy peer must receive 0 BinaryAsset frames")

        // 2. Peer negotiates ProtocolExtensionCapabilities v5 + MediaCapabilitiesV2 with offload bit.
        box.lock.withLock {
            box.controls.removeAll()
            box.assets.removeAll()
        }
        ctrl.testProcessControlSync(.protocolExtensionCapabilities(
            version: ProtocolCodec.protocolExtensionVersionV5,
            supportsDesktopStateV2: false,
            supportsDisplayGeometryV2: true
        ))
        let advMsgs = box.lock.withLock { box.controls }.compactMap { ProtocolCodec.decodeControl($0) }
        XCTAssertTrue(advMsgs.contains {
            if case let .mediaCapabilitiesV2(_, range, mediaFlags) = $0 {
                return range == "full" && mediaFlags == ProtocolCodec.hostMediaCapabilitiesV2Flags
            }
            return false
        })

        ctrl.testProcessControlSync(.mediaCapabilitiesV2(
            supportsUnlockedStillOverlay: false,
            colorRange: "full",
            mediaFlags: ProtocolCodec.hostMediaCapabilitiesV2Flags
        ))
        box.lock.withLock {
            box.controls.removeAll()
            box.assets.removeAll()
        }

        // 3. Negotiated peer: all 4 bulk types offload to BinaryAsset (0x07) with raw binary bytes.
        ctrl.testDispatchBulkAssetsSync(
            icons: sampleIcons,
            windowThumbnails: sampleWinThumbs,
            displayThumbnails: sampleDispThumbs,
            clipboardImage: sampleClip
        )
        let (offloadControls, offloadAssets) = box.lock.withLock { (box.controls, box.assets) }
        XCTAssertEqual(offloadControls.count, 0, "offloaded bulk payloads must not block Stream 0")
        XCTAssertEqual(offloadAssets.count, 4)

        XCTAssertEqual(offloadAssets[0].kind, ProtocolCodec.binaryAssetKindAppIcon)
        XCTAssertEqual(offloadAssets[0].flags, 0)
        XCTAssertTrue(offloadAssets[0].payload.suffix(samplePng.count) == samplePng)

        XCTAssertEqual(offloadAssets[1].kind, ProtocolCodec.binaryAssetKindWindowThumbnail)
        XCTAssertEqual(offloadAssets[1].assetId, 42)
        XCTAssertEqual(offloadAssets[1].flags, 0)
        XCTAssertTrue(offloadAssets[1].payload.suffix(sampleJpeg.count) == sampleJpeg)

        XCTAssertEqual(offloadAssets[2].kind, ProtocolCodec.binaryAssetKindWindowThumbnail)
        XCTAssertEqual(offloadAssets[2].flags, ProtocolCodec.binaryAssetFlagDisplayThumbnail)
        XCTAssertTrue(offloadAssets[2].payload.suffix(sampleJpeg.count) == sampleJpeg)

        XCTAssertEqual(offloadAssets[3].kind, ProtocolCodec.binaryAssetKindClipboardImage)
        let decodedClip = ProtocolCodec.decodeClipboardImageBinaryAsset(offloadAssets[3].payload)
        XCTAssertEqual(decodedClip?.mime, "image/png")
        XCTAssertEqual(decodedClip?.contentHash, "deadbeef")
        XCTAssertEqual(decodedClip?.rawImage, samplePng)

        // 4. Cursor settle anchor carries META_FLAG_SETTLE (0x04) strictly on empty-PNG settle frames.
        let settle = VelaCursorUpdate(
            visible: true, hotX: 1, hotY: 2, width: 16, height: 16,
            xNorm: 0.5, yNorm: 0.5, shapeHash: 99, pngBytes: Data(),
            inBounds: true, inputEchoSeq: 7, isSettle: true
        )
        XCTAssertEqual(
            settle.wireMetaFlags(),
            VelaCursorUpdate.metaFlagSettle | VelaCursorUpdate.metaFlagInBounds | VelaCursorUpdate.metaFlagHasInputEcho
        )
        let motion = VelaCursorUpdate(
            visible: true, hotX: 1, hotY: 2, width: 16, height: 16,
            xNorm: 0.5, yNorm: 0.5, shapeHash: 99, pngBytes: Data(),
            inBounds: true, inputEchoSeq: 7, isSettle: false
        )
        XCTAssertEqual(motion.wireMetaFlags() & VelaCursorUpdate.metaFlagSettle, 0)
    }

    func testWave3SharedRustUpdaterFfiPlanValidateVerifyAndWatchdog() {
        let planned = VelaUpdater.planFeedURLs(channel: .stable)
        XCTAssertNotNil(planned)
        XCTAssertEqual(
            planned?.first,
            "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/macos-stable.json"
        )
        XCTAssertTrue(
            planned?.contains("https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-stable.json") == true
        )
        XCTAssertNil(VelaUpdater.planFeedURLs(channel: .stable, mirrorPrefixesJSON: #"["http://127.0.0.1/"]"#))
        XCTAssertNil(VelaUpdater.planFeedURLs(channel: .stable, mirrorPrefixesJSON: #"["https://169.254.169.254/"]"#))

        let official = "https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.zip"
        XCTAssertTrue(VelaUpdater.validateDownloadURLNative(official))
        XCTAssertFalse(VelaUpdater.validateDownloadURLNative("https://github.com/Surfire/Vela/releases/"))
        XCTAssertFalse(VelaUpdater.validateDownloadURLNative("https://ghfast.top/\(official)"))
        XCTAssertTrue(VelaUpdater.validateDownloadURLNative("https://ghfast.top/\(official)", allowedMirrorsJSON: #"["https://ghfast.top/"]"#))

        // Fail-closed production Ed25519 manifest verification via Rust FFI
        let unsignedJSON = #"{"version":"0.8.2","build":"43","url":"\#(official)","sha256":"\#(String(repeating: "a", count: 64))"}"#
        XCTAssertNil(VelaUpdater.verifyManifestNative(unsignedJSON, signature: "", expectedChannel: "stable"))
        XCTAssertNil(VelaUpdater.verifyManifestNative(unsignedJSON, signature: "not-a-valid-sig", expectedChannel: "stable"))

        // Watchdog catches slow chunk arriving right at the windowResetSeconds boundary (8.0s)
        var boundaryWd = VelaDownloadSpeedWatchdog(
            startedAt: 0.0,
            minThroughputBytesPerSec: 100 * 1024,
            warmupSeconds: 4.0,
            stallTimeoutSeconds: 10.0,
            windowResetSeconds: 8.0,
            enforceMinThroughput: true
        )
        XCTAssertNil(boundaryWd.onChunk(now: 3.0, bytesRead: 200 * 1024))
        let boundaryAbort = boundaryWd.onChunk(now: 8.0, bytesRead: 200 * 1024) // 400 KB / 8s = 50 KB/s < 100 KB/s
        XCTAssertNotNil(boundaryAbort)
        XCTAssertTrue(boundaryAbort?.contains("速度过慢") == true)
    }
}
