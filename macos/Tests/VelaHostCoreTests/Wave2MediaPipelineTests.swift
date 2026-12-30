import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox
import XCTest
@testable import VelaHostCore

private final class MockWave2AudioBackend: VelaAudioPlaybackBackend, @unchecked Sendable {
    let notificationObject: AnyObject = NSObject()
    let format: AVAudioFormat
    var isRunning: Bool = false
    var isPlaying: Bool = false
    var volume: Float
    var scheduledBuffers: [AVAudioPCMBuffer] = []
    var scheduledFirstLeftSamples: [Float] = []

    init(format: AVAudioFormat, volume: Float) {
        self.format = format
        self.volume = volume
    }

    func start() throws {
        isRunning = true
        isPlaying = true
    }

    func play() {
        isPlaying = true
    }

    func flushPlayer() {
        isPlaying = false
    }

    func stopAll() {
        isPlaying = false
        isRunning = false
    }

    func scheduleBuffer(_ buffer: AVAudioPCMBuffer, onPlayedBack: @escaping @Sendable () -> Void) {
        scheduledBuffers.append(buffer)
        if let ch = buffer.floatChannelData, buffer.frameLength > 0 {
            scheduledFirstLeftSamples.append(ch[0][0])
        }
        onPlayedBack()
    }
}

final class Wave2MediaPipelineTests: XCTestCase {

    // MARK: - Task 3: BPP DRS, Real videoFlagDisposable (0x02), Warm IOSurface

    func testBppDrsStepsFpsBeforeSpatialAndNeverDownscalesStaticText() {
        var drs = VelaBppDrsController(baseWidth: 2560, baseHeight: 1600, baseFps: 120)
        var nowNs: UInt64 = 1_000_000_000

        // 1. Clean LAN (>= 25 Mbps): native 2560x1600 @ 120Hz.
        let lan = drs.update(bitrateKbps: 30_000, isStaticText: false, nowNs: nowNs)
        XCTAssertEqual(lan.width, 2560)
        XCTAssertEqual(lan.height, 1600)
        XCTAssertEqual(lan.targetFps, 120)

        // 2. Moderate WAN (6 Mbps active motion): 2560x1600@120 is ~12 mBPP (<35),
        //    2560x1600@60 is ~24 mBPP (<35), 2560x1600@30 is ~48 mBPP (>=35)!
        //    Must step FPS down to 30 FIRST while keeping native 2560x1600 resolution.
        _ = drs.update(bitrateKbps: 6_000, isStaticText: false, nowNs: nowNs)
        nowNs += 1_000_000_000 // < 2.5s hysteresis -> no change yet
        let beforeHyst = drs.update(bitrateKbps: 6_000, isStaticText: false, nowNs: nowNs)
        XCTAssertEqual(beforeHyst.targetFps, 120)

        nowNs += 2_000_000_000 // >= 2.5s elapsed -> steps FPS to 30 at native 2560x1600!
        let fpsStepped = drs.update(bitrateKbps: 6_000, isStaticText: false, nowNs: nowNs)
        XCTAssertEqual(fpsStepped.targetFps, 30)
        XCTAssertEqual(fpsStepped.width, 2560)
        XCTAssertEqual(fpsStepped.height, 1600)
        XCTAssertGreaterThanOrEqual(fpsStepped.bppMillibits, VelaBppDrsController.targetBppMillibits)

        // 3. Severe WAN (2 Mbps) on STATIC TEXT: MUST NEVER downscale spatial resolution!
        nowNs += 100_000_000
        _ = drs.update(bitrateKbps: 2_000, isStaticText: true, nowNs: nowNs)
        nowNs += 3_000_000_000
        let staticText = drs.update(bitrateKbps: 2_000, isStaticText: true, nowNs: nowNs)
        XCTAssertEqual(staticText.width, 2560)
        XCTAssertEqual(staticText.height, 1600)

        // 4. Severe WAN (2 Mbps) on ACTIVE MOTION: after 2.5s downscales spatial rung to keep >= 0.035 BPP.
        nowNs += 100_000_000
        _ = drs.update(bitrateKbps: 2_000, isStaticText: false, nowNs: nowNs)
        nowNs += 3_000_000_000
        let motionScaled = drs.update(bitrateKbps: 2_000, isStaticText: false, nowNs: nowNs)
        XCTAssertLessThan(Int(motionScaled.width), 2560)
        XCTAssertEqual(motionScaled.targetFps, 30)

        // 5. Recovery to LAN requires conservative 12s upscale hysteresis.
        nowNs += 100_000_000
        _ = drs.update(bitrateKbps: 30_000, isStaticText: false, nowNs: nowNs)
        nowNs += 5_000_000_000 // 5s < 12s -> holds downscaled
        let midRecover = drs.update(bitrateKbps: 30_000, isStaticText: false, nowNs: nowNs)
        XCTAssertLessThan(Int(midRecover.width), 2560)
        nowNs += 8_000_000_000 // 13s >= 12s -> restores native 2560x1600@120Hz!
        let restored = drs.update(bitrateKbps: 30_000, isStaticText: false, nowNs: nowNs)
        XCTAssertEqual(restored.width, 2560)
        XCTAssertEqual(restored.height, 1600)
        XCTAssertEqual(restored.targetFps, 120)
    }

    func testCapturePipelineBppDrsAppliesFpsOnlyStepsAndRecoversFullFpsAfterSpatialUpscale() {
        let pipeline = CapturePipeline(
            callbacks: EncodedVideoCallback(
                onVideo: { _, _, _, _, _, _, _, _ in },
                onStill: { _, _, _, _, _, _ in }
            )
        )
        pipeline.configureBaseGeometryForDrsTesting(width: 2560, height: 1600, fps: 120, bitrateKbps: 30_000)
        var nowNs: UInt64 = 1_000_000_000

        // 1. FPS-only BPP DRS step at 6 Mbps active motion (2560x1600 stays native, FPS steps 120 -> 30):
        //    must fire fpsOnlyUpdate without spatial resize and WITHOUT clobbering ABR targetFps (120)!
        _ = pipeline.stepBppDrsForTesting(bitrateKbps: 6_000, actualEncodedKbps: 5_500, nowNs: nowNs)
        nowNs += 3_000_000_000 // > 2.5s downscale hysteresis
        let fpsOnly = pipeline.stepBppDrsForTesting(bitrateKbps: 6_000, actualEncodedKbps: 5_500, nowNs: nowNs)
        XCTAssertFalse(fpsOnly.didSpatialResize)
        XCTAssertTrue(fpsOnly.didFpsOnlyUpdate)
        XCTAssertEqual(fpsOnly.width, 2560)
        XCTAssertEqual(fpsOnly.height, 1600)
        XCTAssertEqual(fpsOnly.abrTargetFps, 120, "ABR targetFps must never be clobbered by DRS")
        XCTAssertEqual(fpsOnly.drsTargetFps, 30)
        XCTAssertEqual(fpsOnly.effectiveFps, 30)
        XCTAssertEqual(pipeline.currentEffectiveFps, 30)

        // 2. Spatial downscale at 2 Mbps active motion: reduces width/height while keeping ABR targetFps == 120.
        nowNs += 100_000_000
        _ = pipeline.stepBppDrsForTesting(bitrateKbps: 2_000, actualEncodedKbps: 1_900, nowNs: nowNs)
        nowNs += 3_000_000_000
        let downscaled = pipeline.stepBppDrsForTesting(bitrateKbps: 2_000, actualEncodedKbps: 1_900, nowNs: nowNs)
        XCTAssertTrue(downscaled.didSpatialResize)
        XCTAssertLessThan(Int(downscaled.width), 2560)
        XCTAssertEqual(downscaled.abrTargetFps, 120, "spatial downscale must preserve ABR targetFps")
        XCTAssertEqual(downscaled.effectiveFps, 30)

        // 3. Recovery to 30 Mbps LAN after >= 12s upscale hysteresis: restores native 2560x1600 AND full 120Hz!
        nowNs += 100_000_000
        _ = pipeline.stepBppDrsForTesting(bitrateKbps: 30_000, actualEncodedKbps: 20_000, nowNs: nowNs)
        nowNs += 13_000_000_000
        let recovered = pipeline.stepBppDrsForTesting(bitrateKbps: 30_000, actualEncodedKbps: 20_000, nowNs: nowNs)
        XCTAssertTrue(recovered.didSpatialResize)
        XCTAssertEqual(recovered.width, 2560)
        XCTAssertEqual(recovered.height, 1600)
        XCTAssertEqual(recovered.abrTargetFps, 120)
        XCTAssertEqual(recovered.drsTargetFps, 120)
        XCTAssertEqual(recovered.effectiveFps, 120, "upscale back to native must recover full 120Hz, not stick at 30Hz")
        XCTAssertEqual(pipeline.currentEffectiveFps, 120)
    }

    func testBppDrsSmoothMotionPreserves60FpsSingleJumpAndTrueWireBudgetDecoupling() {
        var drs = VelaBppDrsController(
            baseWidth: 2240,
            baseHeight: 1400,
            baseFps: 120,
            priority: .smoothMotion
        )
        var nowNs: UInt64 = 1_000_000_000

        // 1. Sustained 4.1 Mbps active motion: after 4.0s hold, jumps directly to 1600x1000 @ 60fps
        //    in ONE step (preserving 60fps motion smoothness before ever falling back to 30fps).
        _ = drs.update(bitrateKbps: 4_100, isStaticText: false, nowNs: nowNs)
        nowNs += 3_000_000_000 // < 4.0s hold -> holds native
        let beforeHold = drs.update(bitrateKbps: 4_100, isStaticText: false, nowNs: nowNs)
        XCTAssertEqual(beforeHold.width, 2240)

        nowNs += 1_500_000_000 // >= 4.0s hold -> single-jump to 1600x1000 @ 60fps!
        let downscaled = drs.update(bitrateKbps: 4_100, isStaticText: false, nowNs: nowNs)
        XCTAssertEqual(downscaled.width, 1600)
        XCTAssertEqual(downscaled.height, 1000)
        XCTAssertEqual(downscaled.targetFps, 60)

        // 2. Cruise/ProbeUp swings (3.8..4.6 Mbps) MUST NOT thrash resolution thanks to 52 mBPP deadband.
        for step in 0..<20 {
            nowNs += 1_000_000_000
            let bw: UInt32 = (step % 3 == 0) ? 4_600 : 4_100
            let steady = drs.update(bitrateKbps: bw, isStaticText: false, nowNs: nowNs)
            XCTAssertEqual(steady.width, 1600)
            XCTAssertEqual(steady.targetFps, 60)
        }

        // 3. Sustained 12 Mbps (>= 52 mBPP at next rung 1920x1200@60fps) upscales after >= 15s hold.
        _ = drs.update(bitrateKbps: 12_000, isStaticText: false, nowNs: nowNs)
        nowNs += 10_000_000_000 // 10s < 15s -> still held
        XCTAssertEqual(drs.update(bitrateKbps: 12_000, isStaticText: false, nowNs: nowNs).width, 1600)
        nowNs += 6_000_000_000 // 16s >= 15s -> steps up cleanly
        XCTAssertGreaterThan(drs.update(bitrateKbps: 12_000, isStaticText: false, nowNs: nowNs).width, 1600)

        // 4. CapturePipeline decouples DRS budget (`wire_budget - audio`) from enc_gain-divided target_bitrate.
        let pipeline = CapturePipeline(
            callbacks: EncodedVideoCallback(
                onVideo: { _, _, _, _, _, _, _, _ in },
                onStill: { _, _, _, _, _, _ in }
            )
        )
        pipeline.configureBaseGeometryForDrsTesting(width: 1600, height: 1000, fps: 60, bitrateKbps: 6_500)
        XCTAssertTrue(pipeline.updateBitrate(kbps: 1_800, fps: 60, wireBudgetKbps: 6_500, audioBitrateKbps: 96))
        XCTAssertEqual(pipeline.currentBitrateKbps, 1_800)
        // Even with commanded bitrate at 1.8 Mbps (enc_gain compensation), true wire media budget is 6.4 Mbps
        // (>= 66 mBPP at 1600x1000@60fps), so DRS must NEVER falsely downscale!
        let tBase: UInt64 = 10_000_000_000
        _ = pipeline.stepBppDrsForTesting(bitrateKbps: 1_800, actualEncodedKbps: 4_000, nowNs: tBase)
        let after5s = pipeline.stepBppDrsForTesting(bitrateKbps: 1_800, actualEncodedKbps: 4_000, nowNs: tBase + 5_000_000_000)
        XCTAssertEqual(after5s.width, 1600)
        XCTAssertEqual(after5s.effectiveFps, 60)
    }

    func testVideoFlagDisposableStrictRedLineOnlyWhenNotSyncAndNotDependedOn() {
        // Keyframe (nil attachments or NotSync=false) -> KEYFRAME, NEVER DISPOSABLE.
        let kfNil = CapturePipeline.classifySampleBufferFlags(attachments: nil, colorMode: .sdr8Bit420, codec: .hevc)
        XCTAssertTrue(kfNil.isKeyframe)
        XCTAssertFalse(kfNil.isDisposable)
        XCTAssertEqual(kfNil.flags, CapturePipeline.videoFlagKeyframe)

        // Reference P-frame with IsDependedOnByOthers ABSENT -> NEVER DISPOSABLE!
        let refAbsent = CapturePipeline.classifySampleBufferFlags(
            attachments: [[kCMSampleAttachmentKey_NotSync: true]],
            colorMode: .sdr8Bit420,
            codec: .hevc
        )
        XCTAssertFalse(refAbsent.isKeyframe)
        XCTAssertFalse(refAbsent.isDisposable)
        XCTAssertEqual(refAbsent.flags & CapturePipeline.videoFlagDisposable, 0)

        // Reference P-frame with IsDependedOnByOthers == true -> NEVER DISPOSABLE!
        let refTrue = CapturePipeline.classifySampleBufferFlags(
            attachments: [[
                kCMSampleAttachmentKey_NotSync: true,
                kCMSampleAttachmentKey_IsDependedOnByOthers: true,
            ]],
            colorMode: .hdr10Bit420,
            codec: .hevc
        )
        XCTAssertFalse(refTrue.isKeyframe)
        XCTAssertFalse(refTrue.isDisposable)
        XCTAssertEqual(refTrue.flags, CapturePipeline.videoFlagTenBit)

        // Non-reference temporal enhancement frame (NotSync == true AND IsDependedOnByOthers == false) -> DISPOSABLE (0x02)!
        let disp = CapturePipeline.classifySampleBufferFlags(
            attachments: [[
                kCMSampleAttachmentKey_NotSync: true,
                kCMSampleAttachmentKey_IsDependedOnByOthers: false,
            ]],
            colorMode: .sdr8Bit420,
            codec: .hevc
        )
        XCTAssertFalse(disp.isKeyframe)
        XCTAssertTrue(disp.isDisposable)
        XCTAssertEqual(disp.flags, CapturePipeline.videoFlagDisposable)

        // Keyframe even if IsDependedOnByOthers == false -> STILL NEVER DISPOSABLE!
        let kfNeverDisp = CapturePipeline.classifySampleBufferFlags(
            attachments: [[
                kCMSampleAttachmentKey_NotSync: false,
                kCMSampleAttachmentKey_IsDependedOnByOthers: false,
            ]],
            colorMode: .sdr8Bit420,
            codec: .hevc
        )
        XCTAssertTrue(kfNeverDisp.isKeyframe)
        XCTAssertFalse(kfNeverDisp.isDisposable)
        XCTAssertEqual(kfNeverDisp.flags & CapturePipeline.videoFlagDisposable, 0)

        // Temporal base-layer FPS gate: engaged < 18 Mbps, zero LAN tax >= 18 Mbps.
        XCTAssertEqual(CapturePipeline.temporalBaseLayerFps(forEffectiveBitrateKbps: 25_000, targetFps: 60), 0)
        XCTAssertEqual(CapturePipeline.temporalBaseLayerFps(forEffectiveBitrateKbps: 18_000, targetFps: 60), 0)
        XCTAssertEqual(CapturePipeline.temporalBaseLayerFps(forEffectiveBitrateKbps: 8_000, targetFps: 60), 30)
        XCTAssertEqual(CapturePipeline.temporalBaseLayerFps(forEffectiveBitrateKbps: 4_000, targetFps: 30), 15)
    }

    func testWarmPrivateIOSurfaceCopyPreservesBiPlanar420fAndReusesAllocation() {
        var srcOpt: CVPixelBuffer?
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
        ]
        XCTAssertEqual(
            CVPixelBufferCreate(
                kCFAllocatorDefault,
                128,
                64,
                kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                attrs as CFDictionary,
                &srcOpt
            ),
            kCVReturnSuccess
        )
        guard let src = srcOpt else { return XCTFail("failed to create source pixel buffer") }
        CVPixelBufferLockBaseAddress(src, [])
        if let yBase = CVPixelBufferGetBaseAddressOfPlane(src, 0) {
            memset(yBase, 0x5A, CVPixelBufferGetBytesPerRowOfPlane(src, 0) * 64)
        }
        CVPixelBufferUnlockBaseAddress(src, [])

        guard let copy1 = CapturePipeline.copyPixelBufferToPrivateIOSurface(src, reusing: nil) else {
            return XCTFail("copyPixelBufferToPrivateIOSurface returned nil")
        }
        XCTAssertNotNil(CVPixelBufferGetIOSurface(copy1))
        XCTAssertEqual(CVPixelBufferGetPixelFormatType(copy1), kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)

        // Reusing matching dimensions returns the exact same allocation (zero realloc churn).
        guard let copy2 = CapturePipeline.copyPixelBufferToPrivateIOSurface(src, reusing: copy1) else {
            return XCTFail("reuse copy failed")
        }
        XCTAssertTrue(copy1 === copy2)
        CVPixelBufferLockBaseAddress(copy2, .readOnly)
        let firstY = CVPixelBufferGetBaseAddressOfPlane(copy2, 0)?.assumingMemoryBound(to: UInt8.self).pointee
        CVPixelBufferUnlockBaseAddress(copy2, .readOnly)
        XCTAssertEqual(firstY, 0x5A)
    }

    // MARK: - Task 4: Viewer 420f 1-Copy, Playout Pacer, Raw Mouse Safety, Audio Reorder/PLC

    func testHardwareDecoderUses420fPixelFormatAndDecodesBorrowedSliceInOneCopy() throws {
        XCTAssertEqual(
            VelaHardwareVideoDecoder.sdrOutputPixelFormat,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        )

        // Encode one real HEVC IDR via VideoToolbox so we test real hardware decode into 420f IOSurface.
        let width = 320
        let height = 180
        var sessionOpt: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &sessionOpt
        )
        guard status == noErr, let enc = sessionOpt else {
            throw XCTSkip("HEVC hardware encoder unavailable in test environment")
        }
        defer { VTCompressionSessionInvalidate(enc) }
        VTSessionSetProperty(enc, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(enc, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTCompressionSessionPrepareToEncodeFrames(enc)

        var pbOpt: CVPixelBuffer?
        CVPixelBufferCreate(kCFAllocatorDefault, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, nil, &pbOpt)
        guard let pb = pbOpt else { return XCTFail("failed to allocate input pixel buffer") }

        final class AnnexBBox: @unchecked Sendable { var data: Data? }
        let encodedBox = AnnexBBox()
        let encStatus = VTCompressionSessionEncodeFrame(
            enc,
            imageBuffer: pb,
            presentationTimeStamp: CMTime(value: 16_667, timescale: 1_000_000),
            duration: CMTime(value: 1, timescale: 60),
            frameProperties: [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary,
            infoFlagsOut: nil
        ) { cbStatus, _, sb in
            guard cbStatus == noErr, let sb, let dataBuf = CMSampleBufferGetDataBuffer(sb), let fmt = CMSampleBufferGetFormatDescription(sb) else {
                return
            }
            var out = Data()
            var paramCount = 0
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil)
            for idx in 0..<paramCount {
                var p: UnsafePointer<UInt8>?
                var sz = 0
                if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: idx, parameterSetPointerOut: &p, parameterSetSizeOut: &sz, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr, let p, sz > 0 {
                    out.append(contentsOf: [0, 0, 0, 1])
                    out.append(p, count: sz)
                }
            }
            var totalLen = 0
            var rawPtr: UnsafeMutablePointer<Int8>?
            if CMBlockBufferGetDataPointer(dataBuf, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &rawPtr) == noErr, let rawPtr {
                let u8 = UnsafeRawPointer(rawPtr).assumingMemoryBound(to: UInt8.self)
                var off = 0
                while off + 4 <= totalLen {
                    let nalLen = Int((UInt32(u8[off]) << 24) | (UInt32(u8[off + 1]) << 16) | (UInt32(u8[off + 2]) << 8) | UInt32(u8[off + 3]))
                    off += 4
                    guard nalLen > 0, off + nalLen <= totalLen else { break }
                    out.append(contentsOf: [0, 0, 0, 1])
                    out.append(u8.advanced(by: off), count: nalLen)
                    off += nalLen
                }
            }
            encodedBox.data = out
        }
        VTCompressionSessionCompleteFrames(enc, untilPresentationTimeStamp: .invalid)
        guard encStatus == noErr, let annexB = encodedBox.data, !annexB.isEmpty else {
            throw XCTSkip("HEVC encode did not emit sample in test environment")
        }

        let decoder = VelaHardwareVideoDecoder()
        let hdr = VelaBorrowedVideoFrameHeader(
            gopId: 1,
            frameId: 1,
            ptsUs: 16_667,
            width: UInt16(width),
            height: UInt16(height),
            codec: .hevc,
            flags: CapturePipeline.videoFlagKeyframe
        )
        let outcome = annexB.withUnsafeBytes { raw in
            decoder.decode(header: hdr, annexB: raw.bindMemory(to: UInt8.self))
        }
        guard case let .decoded(decodedPb, isTenBit) = outcome else {
            return XCTFail("expected decoded pixelBuffer, got \(outcome)")
        }
        XCTAssertFalse(isTenBit)
        XCTAssertEqual(CVPixelBufferGetPixelFormatType(decodedPb), kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
        XCTAssertNotNil(CVPixelBufferGetIOSurface(decodedPb))
    }

    func testViewerAdaptivePlayoutPacerZeroTaxLanAndDynamic30FpsSpacing() {
        var pacer = VelaAdaptivePlayoutPacer(initialFps: 120)
        var nowNs: Int64 = 5_000_000_000
        var ptsUs: UInt64 = 0

        // Establish 30fps stream on 120Hz fallback -> clean LAN returns nil (0.0ms tax).
        for _ in 0..<6 {
            XCTAssertNil(pacer.computeRenderTimestampNs(nowNs: nowNs, framePtsUs: ptsUs, fallbackFps: 120))
            nowNs += 33_333_000
            ptsUs += 33_333
        }
        XCTAssertEqual(pacer.estimatedCadenceFps, 30)

        // 50ms stall + 3 bunched frames 1ms apart -> must space >= 27ms (30fps), NOT 7ms (120Hz).
        nowNs += 50_000_000
        let t0 = pacer.computeRenderTimestampNs(nowNs: nowNs, framePtsUs: ptsUs, fallbackFps: 120)
        ptsUs += 33_333
        nowNs += 1_000_000
        let t1 = pacer.computeRenderTimestampNs(nowNs: nowNs, framePtsUs: ptsUs, fallbackFps: 120)
        ptsUs += 33_333
        nowNs += 1_000_000
        let t2 = pacer.computeRenderTimestampNs(nowNs: nowNs, framePtsUs: ptsUs, fallbackFps: 120)
        XCTAssertNotNil(t0)
        XCTAssertNotNil(t1)
        XCTAssertNotNil(t2)
        if let t0, let t1, let t2 {
            XCTAssertGreaterThanOrEqual(t1 - t0, 27_000_000)
            XCTAssertGreaterThanOrEqual(t2 - t1, 27_000_000)
        }
        XCTAssertFalse(pacer.shouldDropStaleDecodedFrame(backlogFrames: 2, frameAgeMs: 200))
        XCTAssertTrue(pacer.shouldDropStaleDecodedFrame(backlogFrames: 3, frameAgeMs: 200))
    }

    func testRawMouseCaptureControllerAlwaysReleasesOnFocusLossFullScreenExitAndDisconnect() {
        var associatedHistory: [Bool] = []
        var hiddenHistory: [Bool] = []
        let ctrl = VelaRawMouseCaptureController(
            setMouseAssociated: { associatedHistory.append($0) },
            setCursorHidden: { hiddenHistory.append($0) }
        )

        // Opt-in before focus/connect does NOT capture yet.
        ctrl.setOptInEnabled(true)
        XCTAssertFalse(ctrl.isCaptured)
        XCTAssertTrue(associatedHistory.isEmpty)

        // Fullscreen + connected + firstResponder + keyWindow -> engages capture.
        ctrl.setFullScreen(true)
        ctrl.setConnected(true)
        ctrl.setFirstResponder(true)
        ctrl.setWindowKey(true)
        XCTAssertTrue(ctrl.isCaptured)
        XCTAssertEqual(associatedHistory, [false])
        XCTAssertEqual(hiddenHistory, [true])

        // 1. resignFirstResponder -> MUST release immediately!
        ctrl.setFirstResponder(false)
        XCTAssertFalse(ctrl.isCaptured)
        XCTAssertEqual(associatedHistory, [false, true])
        XCTAssertEqual(hiddenHistory, [true, false])

        // Re-focus -> re-captures.
        ctrl.setFirstResponder(true)
        XCTAssertTrue(ctrl.isCaptured)

        // 2. Fullscreen exit -> MUST release AND clear opt-in so user is never trapped!
        ctrl.setFullScreen(false)
        XCTAssertFalse(ctrl.isCaptured)
        XCTAssertFalse(ctrl.isOptInEnabled)
        XCTAssertEqual(associatedHistory.last, true)
        XCTAssertEqual(hiddenHistory.last, false)

        // 3. Re-enable and disconnect -> MUST release immediately!
        ctrl.setOptInEnabled(true)
        XCTAssertTrue(ctrl.isCaptured)
        ctrl.setConnected(false)
        XCTAssertFalse(ctrl.isCaptured)
        XCTAssertEqual(associatedHistory.last, true)
        XCTAssertEqual(hiddenHistory.last, false)
    }

    func testViewerAudioPlayerReordersOutOfOrderPacketsAndEmitsGentlePlcOnGap() {
        final class BackendBox: @unchecked Sendable { var backend: MockWave2AudioBackend? }
        let backendBox = BackendBox()
        let player = VelaViewerAudioPlayer(
            notificationCenter: NotificationCenter(),
            backendFactory: { fmt, vol in
                let b = MockWave2AudioBackend(format: fmt, volume: vol)
                backendBox.backend = b
                return b
            }
        )
        player.start()

        func makePcm16Frame(seq: UInt32, sampleVal: Int16, frames: Int = 160) -> VelaDecodedAudioFrame {
            var data = Data(capacity: frames * 2)
            for _ in 0..<frames {
                let bits = UInt16(bitPattern: sampleVal)
                data.append(UInt8(bits & 0xFF))
                data.append(UInt8((bits >> 8) & 0xFF))
            }
            return VelaDecodedAudioFrame(
                seq: seq,
                ptsUs: UInt64(seq) * 20_000,
                sampleRate: 48_000,
                channels: 1,
                codec: VelaAudioCodec.pcm16.rawValue,
                payload: data
            )
        }

        // 1. Out-of-order pair: seq 1, then seq 3 (buffered), then seq 2 -> delivers 1, 2, 3 in order!
        player.enqueue(makePcm16Frame(seq: 1, sampleVal: 1000))
        player.enqueue(makePcm16Frame(seq: 3, sampleVal: 3000))
        player.enqueue(makePcm16Frame(seq: 2, sampleVal: 2000))
        player.drainQueueForTesting()

        guard let backend = backendBox.backend else {
            return XCTFail("mock audio backend was not created")
        }
        XCTAssertEqual(backend.scheduledBuffers.count, 3)
        XCTAssertEqual(player.debugReorderPlcSnapshotForTesting.reorderedFrameCount, 1)
        XCTAssertEqual(player.debugReorderPlcSnapshotForTesting.plcFrameCount, 0)
        // Verify ordering: 1000 < 2000 < 3000!
        XCTAssertLessThan(backend.scheduledFirstLeftSamples[0], backend.scheduledFirstLeftSamples[1])
        XCTAssertLessThan(backend.scheduledFirstLeftSamples[1], backend.scheduledFirstLeftSamples[2])

        // 2. Single missing packet (seq 4 lost, seq 5 & seq 6 arrive) -> gentle PLC fills seq 4 without hard click!
        player.enqueue(makePcm16Frame(seq: 5, sampleVal: 5000))
        player.enqueue(makePcm16Frame(seq: 6, sampleVal: 6000))
        player.drainQueueForTesting()

        let stats = player.debugReorderPlcSnapshotForTesting
        XCTAssertEqual(stats.plcFrameCount, 1)
        // 3 initial + 1 PLC (seq 4) + seq 5 + seq 6 = 6 scheduled buffers total!
        XCTAssertEqual(backend.scheduledBuffers.count, 6)
        // PLC buffer's first sample is attenuated tail (~0.65 * seq 3's amplitude), NOT hard zero click!
        let plcFirstSample = backend.scheduledFirstLeftSamples[3]
        XCTAssertGreaterThan(plcFirstSample, 0.01)
        XCTAssertLessThan(plcFirstSample, backend.scheduledFirstLeftSamples[2])

        player.stop()
        player.drainQueueForTesting()
    }
}
