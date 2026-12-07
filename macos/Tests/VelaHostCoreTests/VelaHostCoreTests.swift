import CoreGraphics
import Foundation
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
}
