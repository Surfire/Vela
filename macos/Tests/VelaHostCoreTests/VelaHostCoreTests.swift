import CoreGraphics
import CoreMedia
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
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.microsoft.VSCode"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.microsoft.VSCodeInsiders"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.todesktop.230313mzl4w4u92"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.jetbrains.intellij"))
        XCTAssertTrue(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.google.Chrome"))

        // Native AppKit apps must keep Level-1 AXSelectedText enabled
        XCTAssertFalse(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.apple.Notes"))
        XCTAssertFalse(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.apple.TextEdit"))
        XCTAssertFalse(InputAndAXEngine.shouldSkipAXTextInsert(bundleId: "com.apple.MobileSMS"))
    }

    // MARK: - InputAndAXEngine.mapNormalized

    func testMapNormalizedCornersClampingAndNonZeroOrigin() {
        let engine = InputAndAXEngine()
        let bounds = CGRect(x: 1920, y: -200, width: 1260, height: 2800)

        // Corners & center
        XCTAssertEqual(engine.mapNormalized(0.0, 0.0, in: bounds), CGPoint(x: 1920, y: -200))
        XCTAssertEqual(engine.mapNormalized(1.0, 0.0, in: bounds), CGPoint(x: 3180, y: -200))
        XCTAssertEqual(engine.mapNormalized(0.0, 1.0, in: bounds), CGPoint(x: 1920, y: 2600))
        XCTAssertEqual(engine.mapNormalized(1.0, 1.0, in: bounds), CGPoint(x: 3180, y: 2600))
        XCTAssertEqual(engine.mapNormalized(0.5, 0.5, in: bounds), CGPoint(x: 2550, y: 1200))

        // Out-of-range clamping
        XCTAssertEqual(engine.mapNormalized(-0.5, -10.0, in: bounds), CGPoint(x: 1920, y: -200))
        XCTAssertEqual(engine.mapNormalized(1.5, 99.0, in: bounds), CGPoint(x: 3180, y: 2600))
        XCTAssertEqual(engine.mapNormalized(-1.0, 2.0, in: bounds), CGPoint(x: 1920, y: 2600))
    }

    // MARK: - ProtocolCodec

    func testDecodeHello() throws {
        let json = """
        {"Hello":{"client_name":"Pixel-9","width":1260,"height":2800,"scale":3,"orientation":"Portrait","prefer_codec":"Hevc"}}
        """
        let msg = ProtocolCodec.decodeControl(Data(json.utf8))
        guard case let .hello(clientName, width, height, scale, orientation, preferCodec) = msg else {
            return XCTFail("Expected .hello, got \(String(describing: msg))")
        }
        XCTAssertEqual(clientName, "Pixel-9")
        XCTAssertEqual(width, 1260)
        XCTAssertEqual(height, 2800)
        XCTAssertEqual(scale, 3)
        XCTAssertEqual(orientation, .portrait)
        XCTAssertEqual(preferCodec, .hevc)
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
        XCTAssertEqual(Set(obj.keys), Set(["v", "name", "lan", "ts", "port", "fp"]))
        XCTAssertEqual((obj["v"] as? NSNumber)?.intValue, 1)
        XCTAssertEqual(obj["name"] as? String, "MacBook-Pro")
        XCTAssertEqual(obj["lan"] as? String, "192.168.1.10")
        XCTAssertEqual(obj["ts"] as? String, "100.64.10.20")
        XCTAssertEqual((obj["port"] as? NSNumber)?.uint16Value, 47890)
        XCTAssertEqual(obj["fp"] as? String, fp)

        // Verify empty LAN/TS still serialize with exact keys and empty strings
        let minimal = VelaPairingInfo(
            hostName: "Studio",
            lanIp: "",
            tailscaleIp: "",
            port: 47890,
            fingerprint: fp
        )
        let minObj = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(minimal.toQRJSONString().utf8)) as? [String: Any])
        XCTAssertEqual(Set(minObj.keys), Set(["v", "name", "lan", "ts", "port", "fp"]))
        XCTAssertEqual(minObj["lan"] as? String, "")
        XCTAssertEqual(minObj["ts"] as? String, "")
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
        XCTAssertLessThan(encoded.data.count, 500 * 1024, "Expected compact still frame <500KB, got \(encoded.data.count) bytes")
        if CapturePipeline.supportsWebPEncoding {
            XCTAssertEqual(encoded.format, 1)
            XCTAssertEqual(encoded.formatName, "WebP")
        } else {
            XCTAssertEqual(encoded.format, 3)
            XCTAssertEqual(encoded.formatName, "JPEG")
            // Verify valid JPEG SOI header (0xFF 0xD8)
            XCTAssertEqual(encoded.data[0], 0xFF)
            XCTAssertEqual(encoded.data[1], 0xD8)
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
        // Phone: 1260x2800 @2x -> 1400x624 logical (8pt aligned)
        let phone = VirtualDisplayManager.computeLogicalDims(physWidth: 1260, physHeight: 2800, scale: 2)
        XCTAssertEqual(phone.long, 1400)
        XCTAssertEqual(phone.short, 624)
        XCTAssertEqual(phone.scale, 2)
        XCTAssertEqual(phone.long % 8, 0)
        XCTAssertEqual(phone.short % 8, 0)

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
        XCTAssertEqual(CapturePipeline.initialBitrateKbps, 20_000)
        XCTAssertEqual(CapturePipeline.minBitrateKbps, 2_000)
        XCTAssertEqual(CapturePipeline.maxBitrateKbps, 25_000)
        XCTAssertFalse(CapturePipeline.autoStillOverlayEnabled)

        // Verify bitrate clamping floor (2_000) and ceiling (25_000)
        XCTAssertEqual(CapturePipeline.clampBitrateKbps(500), 2_000)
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
        pipeline.updateBitrate(kbps: 24_000, fps: 60)
        XCTAssertEqual(pipeline.currentBitrateKbps, 24_000)
        pipeline.updateBitrate(kbps: 50_000, fps: 60)
        XCTAssertEqual(pipeline.currentBitrateKbps, 25_000)
        pipeline.updateBitrate(kbps: 100, fps: 30)
        XCTAssertEqual(pipeline.currentBitrateKbps, 2_000)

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

        // Also verify hardware HEVC + LowLatencyRateControl session accepts all 3 VUI keys when available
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
            let hevcVuiStatuses = CapturePipeline.applyUnifiedColorProperties(to: hevcSession)
            XCTAssertEqual(hevcVuiStatuses, [noErr, noErr, noErr])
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
}
