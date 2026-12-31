import CoreVideo
import Foundation
import XCTest
@testable import VelaHostCore

/// Cross-platform golden contract tests executing the shared
/// `core/vela-transport/tests/vision_contract_vectors.json` fixture through Swift's
/// `VelaVisionEngine` (delegating directly via C-ABI POD to Rust `vela_transport::VisionEngine`),
/// plus real `CVPixelBuffer` (32BGRA & 420YpCbCr8) sparse 16x16 luma sampling tests.
final class VisionEngineContractTests: XCTestCase {
    private struct ContractFile: Decodable {
        let schema_version: Int
        let scenarios: [Scenario]
    }

    private struct Scenario: Decodable {
        let name: String
        let width: UInt16
        let height: UInt16
        let target_fps: UInt8
        let events: [Event]
    }

    private struct Event: Decodable {
        let kind: String
        let now_ns: Int64
        let changed: UInt16?
        let moved: UInt16?
        let budget_kbps: UInt32
        let is_lan: Bool
        let queue_delay_ms: UInt32?
        let expect_scene: UInt8?
        let expect_min_novelty: UInt16?
        let expect_max_novelty: UInt16?
        let expect_refine: Bool?
        let expect_pass: UInt8?
        let expect_max_qp: UInt8?
        let expect_next_delay_ms: Int32?
    }

    func testSwiftFfiVisionEngineMatchesSharedContractVectors() throws {
        // Exact C-ABI POD layout invariants matching `vela_ffi.h` & Rust `vision.rs`.
        XCTAssertEqual(VelaVisionEngine.ffiStateSize, 296)
        XCTAssertEqual(VelaVisionEngine.ffiStateAlignment, 8)
        XCTAssertEqual(VelaVisionEngine.ffiDirectiveSize, 16)
        XCTAssertEqual(VelaVisionEngine.ffiDirectiveAlignment, 4)

        // Resolve repo root from `<repo>/macos/Tests/VelaHostCoreTests/VisionEngineContractTests.swift`.
        let fileURL = URL(fileURLWithPath: #filePath)
        let repoRoot = fileURL
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
            .deletingLastPathComponent() // repo root
        let vectorsURL = repoRoot
            .appendingPathComponent("core/vela-transport/tests/vision_contract_vectors.json")
        let data = try Data(contentsOf: vectorsURL)
        let contract = try JSONDecoder().decode(ContractFile.self, from: data)
        XCTAssertEqual(contract.schema_version, 1)
        XCTAssertFalse(contract.scenarios.isEmpty)

        for scenario in contract.scenarios {
            var engine = VelaVisionEngine(
                width: scenario.width,
                height: scenario.height,
                targetFps: scenario.target_fps
            )
            for (idx, ev) in scenario.events.enumerated() {
                let dir: VelaVisionEngine.Directive
                switch ev.kind {
                case "rects":
                    dir = engine.onFrameRects(
                        nowNs: ev.now_ns,
                        changedPermille: ev.changed ?? 0,
                        movedPermille: ev.moved ?? 0,
                        networkBudgetKbps: ev.budget_kbps,
                        isLan: ev.is_lan
                    )
                case "poll":
                    dir = engine.pollRefine(
                        nowNs: ev.now_ns,
                        networkBudgetKbps: ev.budget_kbps,
                        isLan: ev.is_lan,
                        pacerQueueDelayMs: ev.queue_delay_ms ?? 0
                    )
                default:
                    XCTFail("unknown event kind: \(ev.kind)")
                    return
                }

                if let expectedScene = ev.expect_scene {
                    XCTAssertEqual(
                        dir.sceneClass,
                        expectedScene,
                        "scenario=\(scenario.name) ev #\(idx): scene mismatch"
                    )
                }
                if let minNov = ev.expect_min_novelty {
                    XCTAssertGreaterThanOrEqual(
                        dir.noveltyPermille,
                        minNov,
                        "scenario=\(scenario.name) ev #\(idx): novelty below min"
                    )
                }
                if let maxNov = ev.expect_max_novelty {
                    XCTAssertLessThanOrEqual(
                        dir.noveltyPermille,
                        maxNov,
                        "scenario=\(scenario.name) ev #\(idx): novelty above max"
                    )
                }
                if let expectedRefine = ev.expect_refine {
                    XCTAssertEqual(
                        dir.isRefinementFrame != 0,
                        expectedRefine,
                        "scenario=\(scenario.name) ev #\(idx): isRefinementFrame mismatch"
                    )
                }
                if let expectedPass = ev.expect_pass {
                    XCTAssertEqual(
                        dir.refinePass,
                        expectedPass,
                        "scenario=\(scenario.name) ev #\(idx): refinePass mismatch"
                    )
                }
                if let expectedQp = ev.expect_max_qp {
                    XCTAssertEqual(
                        dir.maxQpHint,
                        expectedQp,
                        "scenario=\(scenario.name) ev #\(idx): maxQpHint mismatch"
                    )
                }
                if let expectedDelay = ev.expect_next_delay_ms {
                    XCTAssertEqual(
                        engine.nextRefineDelayMs(nowNs: ev.now_ns),
                        expectedDelay,
                        "scenario=\(scenario.name) ev #\(idx): nextRefineDelayMs mismatch"
                    )
                }
            }
        }
    }

    func testSparseLumaSamplerBGRAAnd420BiPlanarDetectScrollPanVsSceneCut() throws {
        // Build a 16x16 textured pattern (distinct horizontal stripes like lines of code).
        var baseLuma = [UInt8](repeating: 0, count: 256)
        for y in 0..<16 {
            for x in 0..<16 {
                baseLuma[y * 16 + x] = UInt8(((y * 37 + x * 13) % 220) + 15)
            }
        }

        // Frame B: vertical scroll up by 1 cell (row y gets old row y + 1).
        var scrolledLuma = [UInt8](repeating: 0, count: 256)
        for y in 0..<16 {
            let srcY = min(15, y + 1)
            for x in 0..<16 {
                scrolledLuma[y * 16 + x] = baseLuma[srcY * 16 + x]
            }
        }

        // Frame C: unrelated inverted pattern (scene cut).
        var invertedLuma = [UInt8](repeating: 0, count: 256)
        for i in 0..<256 {
            invertedLuma[i] = UInt8(255 &- scrolledLuma[i]) &+ UInt8(truncatingIfNeeded: i * 7)
        }

        try verifySamplerAndVisionParity(
            format: kCVPixelFormatType_32BGRA,
            baseLuma: baseLuma,
            scrolledLuma: scrolledLuma,
            invertedLuma: invertedLuma
        )
        try verifySamplerAndVisionParity(
            format: kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            baseLuma: baseLuma,
            scrolledLuma: scrolledLuma,
            invertedLuma: invertedLuma
        )
        try verifySamplerAndVisionParity(
            format: kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
            baseLuma: baseLuma,
            scrolledLuma: scrolledLuma,
            invertedLuma: invertedLuma
        )

        // Unsupported pixel format must return false safely without crashing.
        var unsupportedPb: CVPixelBuffer?
        XCTAssertEqual(
            CVPixelBufferCreate(kCFAllocatorDefault, 64, 64, kCVPixelFormatType_32ARGB, nil, &unsupportedPb),
            kCVReturnSuccess
        )
        var scratch = [UInt8](repeating: 0, count: VelaVisionEngine.lumaGridLen)
        XCTAssertFalse(CapturePipeline.sampleSparseLuma16x16(from: try XCTUnwrap(unsupportedPb), into: &scratch))
    }

    func testVisionEngineResetSetGeometryOnEncodedAndRefinementEncoderProperties() {
        var engine = VelaVisionEngine(width: 2560, height: 1440, targetFps: 60)
        let dir = engine.onFrameRects(
            nowNs: 1_000_000_000,
            changedPermille: 800,
            movedPermille: 0,
            networkBudgetKbps: 25_000,
            isLan: true
        )
        XCTAssertEqual(dir.sceneClass, VelaVisionEngine.sceneSceneCut)
        XCTAssertTrue(engine.needsRefine)

        let pass1 = engine.pollRefine(
            nowNs: 1_130_000_000,
            networkBudgetKbps: 25_000,
            isLan: true,
            pacerQueueDelayMs: 0
        )
        XCTAssertEqual(pass1.isRefinementFrame, 1)
        XCTAssertEqual(pass1.refinePass, VelaVisionEngine.refinePass1)

        let refineProps = CapturePipeline.refinementEncoderProperties(for: pass1, targetFps: 60)
        XCTAssertGreaterThanOrEqual(refineProps.averageBitrateKbps, 25_000)
        XCTAssertEqual(refineProps.dataRateLimits.count, 2)
        XCTAssertEqual(refineProps.dataRateLimits[0].intValue, Int(pass1.maxFrameBytesHint))
        XCTAssertGreaterThan(refineProps.dataRateLimits[1].doubleValue, 0.0)
        XCTAssertLessThanOrEqual(refineProps.dataRateLimits[1].doubleValue, 0.20)

        engine.onEncoded(encodedBytes: 48_000, wasKeyframe: false, wasRefinement: true)
        XCTAssertEqual(engine.lastEncodedBytes, 48_000)

        engine.setGeometry(width: 1920, height: 1080, targetFps: 120)
        engine.reset()
        XCTAssertFalse(engine.needsRefine)
        XCTAssertEqual(engine.nextRefineDelayMs(nowNs: 2_000_000_000), -1)
    }

    // MARK: - Helpers

    private func verifySamplerAndVisionParity(
        format: OSType,
        baseLuma: [UInt8],
        scrolledLuma: [UInt8],
        invertedLuma: [UInt8]
    ) throws {
        let pbA = try makePatternPixelBuffer(width: 320, height: 160, pixelFormat: format, lumaGrid: baseLuma)
        let pbB = try makePatternPixelBuffer(width: 320, height: 160, pixelFormat: format, lumaGrid: scrolledLuma)
        let pbC = try makePatternPixelBuffer(width: 320, height: 160, pixelFormat: format, lumaGrid: invertedLuma)

        var scratch = [UInt8](repeating: 0, count: VelaVisionEngine.lumaGridLen)
        var engine = VelaVisionEngine(width: 320, height: 160, targetFps: 60)

        XCTAssertTrue(CapturePipeline.sampleSparseLuma16x16(from: pbA, into: &scratch))
        XCTAssertEqual(scratch.count, 256)
        // Verify gray pixels round-trip within <= 1 luma step for both BGRA and NV12.
        for i in 0..<256 {
            XCTAssertLessThanOrEqual(abs(Int(scratch[i]) - Int(baseLuma[i])), 1)
        }
        let firstDir = engine.onFrameLuma(
            nowNs: 1_000_000_000,
            luma: scratch,
            networkBudgetKbps: 25_000,
            isLan: true
        )
        XCTAssertEqual(firstDir.sceneClass, VelaVisionEngine.sceneSceneCut)

        XCTAssertTrue(CapturePipeline.sampleSparseLuma16x16(from: pbB, into: &scratch))
        let scrollDir = engine.onFrameLuma(
            nowNs: 1_016_667_000,
            luma: scratch,
            networkBudgetKbps: 25_000,
            isLan: true
        )
        XCTAssertEqual(scrollDir.sceneClass, VelaVisionEngine.sceneScrollPan)
        XCTAssertLessThan(scrollDir.noveltyPermille, 100)
        XCTAssertGreaterThanOrEqual(scrollDir.movedPermille, 850)

        XCTAssertTrue(CapturePipeline.sampleSparseLuma16x16(from: pbC, into: &scratch))
        let cutDir = engine.onFrameLuma(
            nowNs: 1_033_334_000,
            luma: scratch,
            networkBudgetKbps: 25_000,
            isLan: true
        )
        XCTAssertEqual(cutDir.sceneClass, VelaVisionEngine.sceneSceneCut)
        XCTAssertGreaterThanOrEqual(cutDir.noveltyPermille, 600)
    }

    private func makePatternPixelBuffer(
        width: Int,
        height: Int,
        pixelFormat: OSType,
        lumaGrid: [UInt8]
    ) throws -> CVPixelBuffer {
        var pbOut: CVPixelBuffer?
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            pixelFormat,
            nil,
            &pbOut
        )
        XCTAssertEqual(status, kCVReturnSuccess)
        let pb = try XCTUnwrap(pbOut)
        XCTAssertEqual(CVPixelBufferLockBaseAddress(pb, []), kCVReturnSuccess)
        defer { CVPixelBufferUnlockBaseAddress(pb, []) }

        if pixelFormat == kCVPixelFormatType_32BGRA {
            let base = try XCTUnwrap(CVPixelBufferGetBaseAddress(pb)).assumingMemoryBound(to: UInt8.self)
            let stride = CVPixelBufferGetBytesPerRow(pb)
            for y in 0..<height {
                let gy = min(15, (y * 16) / height)
                for x in 0..<width {
                    let gx = min(15, (x * 16) / width)
                    let v = lumaGrid[gy * 16 + gx]
                    let off = y * stride + x * 4
                    base[off] = v     // B
                    base[off + 1] = v // G
                    base[off + 2] = v // R
                    base[off + 3] = 255
                }
            }
        } else if pixelFormat == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange {
            let yBase = try XCTUnwrap(CVPixelBufferGetBaseAddressOfPlane(pb, 0))
            let yStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
            let yH = CVPixelBufferGetHeightOfPlane(pb, 0)
            let yW = CVPixelBufferGetWidthOfPlane(pb, 0)
            for y in 0..<yH {
                let gy = min(15, (y * 16) / yH)
                for x in 0..<yW {
                    let gx = min(15, (x * 16) / yW)
                    let sample16 = UInt16(lumaGrid[gy * 16 + gx]) << 8
                    yBase.advanced(by: y * yStride + x * 2).storeBytes(of: sample16, as: UInt16.self)
                }
            }
        } else {
            let yBase = try XCTUnwrap(CVPixelBufferGetBaseAddressOfPlane(pb, 0)).assumingMemoryBound(to: UInt8.self)
            let yStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
            let yH = CVPixelBufferGetHeightOfPlane(pb, 0)
            let yW = CVPixelBufferGetWidthOfPlane(pb, 0)
            for y in 0..<yH {
                let gy = min(15, (y * 16) / yH)
                for x in 0..<yW {
                    let gx = min(15, (x * 16) / yW)
                    yBase[y * yStride + x] = lumaGrid[gy * 16 + gx]
                }
            }
            if CVPixelBufferGetPlaneCount(pb) > 1,
               let uvBase = CVPixelBufferGetBaseAddressOfPlane(pb, 1) {
                let uvStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1)
                let uvH = CVPixelBufferGetHeightOfPlane(pb, 1)
                memset(uvBase, 128, uvStride * uvH)
            }
        }
        return pb
    }
}
