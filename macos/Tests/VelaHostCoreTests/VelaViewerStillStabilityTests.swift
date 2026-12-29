import AVFoundation
import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import ImageIO
import IOSurface
import UniformTypeIdentifiers
import VideoToolbox
import XCTest
@testable import VelaHostCore

final class VelaViewerStillStabilityTests: XCTestCase {
    // MARK: - Helpers

    private static func makeMinimalUntaggedPng(width: Int = 4, height: Int = 4) -> Data {
        // Construct a raw PNG with ONLY IHDR + IDAT + IEND (no sRGB / iCCP / gAMA chunk),
        // matching a pre-sRGB v0.8.7 Windows host PNG payload.
        let cs = CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: width * 4,
            space: cs,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            fatalError("CGContext creation failed")
        }
        ctx.setFillColor(red: 0.25, green: 0.5, blue: 0.75, alpha: 1.0)
        ctx.fill(CGRect(x: 0, y: 0, width: width, height: height))
        let img = ctx.makeImage()!
        let raw = NSMutableData()
        let dest = CGImageDestinationCreateWithData(
            raw as CFMutableData,
            UTType.png.identifier as CFString,
            1,
            nil
        )!
        CGImageDestinationAddImage(dest, img, nil)
        XCTAssertTrue(CGImageDestinationFinalize(dest))
        return stripPngColorChunks(raw as Data)
    }

    private static func stripPngColorChunks(_ png: Data) -> Data {
        guard png.count >= 8 else { return png }
        var out = Data(png.prefix(8))
        var pos = 8
        let strippedTypes: Set<String> = ["sRGB", "iCCP", "gAMA", "cHRM", "cICP"]
        while pos + 12 <= png.count {
            let len = Int(
                (UInt32(png[pos]) << 24)
                    | (UInt32(png[pos + 1]) << 16)
                    | (UInt32(png[pos + 2]) << 8)
                    | UInt32(png[pos + 3])
            )
            let chunkEnd = pos + 12 + len
            guard chunkEnd <= png.count else { break }
            let typeStr = String(data: png[pos + 4 ..< pos + 8], encoding: .ascii) ?? ""
            if !strippedTypes.contains(typeStr) {
                out.append(png[pos ..< chunkEnd])
            }
            pos = chunkEnd
        }
        return out
    }

    private static func encodeSyntheticHevcFrames(
        count: Int,
        width: Int = 64,
        height: Int = 64,
        isTenBit: Bool = false
    ) throws -> [(isKey: Bool, annexB: Data)] {
        final class Collector: @unchecked Sendable {
            var frames: [(isKey: Bool, annexB: Data)] = []
        }
        let collector = Collector()

        var sessionOut: VTCompressionSession?
        let createStatus = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: kCMVideoCodecType_HEVC,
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

        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        if isTenBit {
            VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_ProfileLevel,
                value: kVTProfileLevel_HEVC_Main10_AutoLevel
            )
            VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_ColorPrimaries,
                value: kCVImageBufferColorPrimaries_ITU_R_2020
            )
            VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_TransferFunction,
                value: kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ
            )
            VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_YCbCrMatrix,
                value: kCVImageBufferYCbCrMatrix_ITU_R_2020
            )
        } else {
            // Simulate Windows Media Foundation SDR HEVC stream tagged BT.709 transfer (VUI = 1).
            VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_ColorPrimaries,
                value: kCVImageBufferColorPrimaries_ITU_R_709_2
            )
            VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_TransferFunction,
                value: kCVImageBufferTransferFunction_ITU_R_709_2
            )
            VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_YCbCrMatrix,
                value: kCVImageBufferYCbCrMatrix_ITU_R_709_2
            )
        }

        let pixelFormat: OSType = isTenBit
            ? kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            : kCVPixelFormatType_32BGRA
        var pbOut: CVPixelBuffer?
        let pbStatus = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            pixelFormat,
            [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary,
            &pbOut
        )
        XCTAssertEqual(pbStatus, kCVReturnSuccess)
        let pb = try XCTUnwrap(pbOut)

        for idx in 0 ..< count {
            let pts = CMTime(value: CMTimeValue(idx * 16_666), timescale: 1_000_000)
            let props: CFDictionary? = (idx == 0)
                ? ([kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue as Any] as CFDictionary)
                : nil
            let st = VTCompressionSessionEncodeFrame(
                session,
                imageBuffer: pb,
                presentationTimeStamp: pts,
                duration: .invalid,
                frameProperties: props,
                infoFlagsOut: nil
            ) { status, _, sb in
                guard status == noErr, let sb else { return }
                let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
                let isKey = !((atts?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false)
                var annexB = Data()
                let sc: [UInt8] = [0, 0, 0, 1]
                if isKey, let fmt = CMSampleBufferGetFormatDescription(sb) {
                    var cnt = 0
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmt,
                        parameterSetIndex: 0,
                        parameterSetPointerOut: nil,
                        parameterSetSizeOut: nil,
                        parameterSetCountOut: &cnt,
                        nalUnitHeaderLengthOut: nil
                    )
                    for pIdx in 0 ..< cnt {
                        var ptr: UnsafePointer<UInt8>?
                        var sz = 0
                        if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            fmt,
                            parameterSetIndex: pIdx,
                            parameterSetPointerOut: &ptr,
                            parameterSetSizeOut: &sz,
                            parameterSetCountOut: nil,
                            nalUnitHeaderLengthOut: nil
                        ) == noErr, let ptr {
                            annexB.append(contentsOf: sc)
                            annexB.append(ptr, count: sz)
                        }
                    }
                }
                if let bb = CMSampleBufferGetDataBuffer(sb) {
                    var totalLen = 0
                    var dataPtr: UnsafeMutablePointer<CChar>?
                    if CMBlockBufferGetDataPointer(
                        bb,
                        atOffset: 0,
                        lengthAtOffsetOut: nil,
                        totalLengthOut: &totalLen,
                        dataPointerOut: &dataPtr
                    ) == kCMBlockBufferNoErr, let dataPtr {
                        var off = 0
                        while off + 4 <= totalLen {
                            let nalLen = Int(
                                (UInt32(UInt8(bitPattern: dataPtr[off])) << 24)
                                    | (UInt32(UInt8(bitPattern: dataPtr[off + 1])) << 16)
                                    | (UInt32(UInt8(bitPattern: dataPtr[off + 2])) << 8)
                                    | UInt32(UInt8(bitPattern: dataPtr[off + 3]))
                            )
                            off += 4
                            if nalLen > 0 && off + nalLen <= totalLen {
                                annexB.append(contentsOf: sc)
                                annexB.append(
                                    UnsafeRawPointer(dataPtr.advanced(by: off)).assumingMemoryBound(to: UInt8.self),
                                    count: nalLen
                                )
                            }
                            off += nalLen
                        }
                    }
                }
                collector.frames.append((isKey: isKey, annexB: annexB))
            }
            XCTAssertEqual(st, noErr)
        }
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
        return collector.frames
    }

    // MARK: - Tests

    func testHardwareDecoderNormalizesSdrColorSpaceToSrgbAndLeavesTenBitHdrUntouched() throws {
        // 1. 8-bit SDR HEVC stream (tagged BT.709 like Windows MF) MUST decode with sRGB
        //    attachments on both CVPixelBuffer and backing IOSurface.
        let sdrFrames = try Self.encodeSyntheticHevcFrames(count: 1, isTenBit: false)
        XCTAssertEqual(sdrFrames.count, 1)

        let sdrDecoder = VelaHardwareVideoDecoder()
        let sdrOutcome = sdrDecoder.decode(
            VelaDecodedVideoFrame(
                gopId: 1,
                frameId: 1,
                ptsUs: 0,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x01,
                annexB: sdrFrames[0].annexB
            )
        )
        guard case let .decoded(sdrPb, isTenBit: false) = sdrOutcome else {
            return XCTFail("expected decoded 8-bit SDR pixel buffer")
        }
        let cgColorSpaceAttachment = CVBufferCopyAttachment(sdrPb, kCVImageBufferCGColorSpaceKey, nil)
        XCTAssertNotNil(cgColorSpaceAttachment, "SDR CVPixelBuffer must carry kCVImageBufferCGColorSpaceKey")
        if let rawObj = cgColorSpaceAttachment {
            XCTAssertEqual(CFGetTypeID(rawObj), CGColorSpace.typeID)
            let cs = unsafeDowncast(rawObj, to: CGColorSpace.self)
            XCTAssertEqual(cs.name, CGColorSpace.sRGB)
        }
        let tfAttachment = CVBufferCopyAttachment(sdrPb, kCVImageBufferTransferFunctionKey, nil) as? String
        XCTAssertEqual(tfAttachment, kCVImageBufferTransferFunction_sRGB as String)
        let primariesAttachment = CVBufferCopyAttachment(sdrPb, kCVImageBufferColorPrimariesKey, nil) as? String
        XCTAssertEqual(primariesAttachment, kCVImageBufferColorPrimaries_ITU_R_709_2 as String)

        let ioSurface = try XCTUnwrap(CVPixelBufferGetIOSurface(sdrPb)?.takeUnretainedValue())
        let surfaceCS = IOSurfaceCopyValue(ioSurface, kIOSurfaceColorSpace) as? String
        XCTAssertEqual(surfaceCS, CGColorSpace.sRGB as String)

        // 2. 10-bit HDR PQ HEVC stream MUST NOT be rewritten to sRGB!
        let hdrFrames = try Self.encodeSyntheticHevcFrames(count: 1, isTenBit: true)
        XCTAssertEqual(hdrFrames.count, 1)

        let hdrDecoder = VelaHardwareVideoDecoder()
        let hdrOutcome = hdrDecoder.decode(
            VelaDecodedVideoFrame(
                gopId: 1,
                frameId: 1,
                ptsUs: 0,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x01 | 0x04, // FLAG_KEYFRAME | FLAG_10BIT
                annexB: hdrFrames[0].annexB
            )
        )
        guard case let .decoded(hdrPb, isTenBit: true) = hdrOutcome else {
            return XCTFail("expected decoded 10-bit HDR pixel buffer")
        }
        let hdrTf = CVBufferCopyAttachment(hdrPb, kCVImageBufferTransferFunctionKey, nil) as? String
        XCTAssertNotEqual(hdrTf, kCVImageBufferTransferFunction_sRGB as String)
        if let hdrSurface = CVPixelBufferGetIOSurface(hdrPb)?.takeUnretainedValue() {
            let hdrSurfaceCS = IOSurfaceCopyValue(hdrSurface, kIOSurfaceColorSpace) as? String
            XCTAssertNotEqual(hdrSurfaceCS, CGColorSpace.sRGB as String)
        }
    }

    @MainActor
    func testUntaggedStillPngNormalizesToExplicitSrgbWhilePreservingDisplayP3() async throws {
        let untaggedPng = Self.makeMinimalUntaggedPng()
        // Verify the test PNG truly has no embedded sRGB / iCCP / gAMA color chunks.
        XCTAssertNil(untaggedPng.range(of: Data("sRGB".utf8)))
        XCTAssertNil(untaggedPng.range(of: Data("iCCP".utf8)))
        XCTAssertNil(untaggedPng.range(of: Data("gAMA".utf8)))

        // 1. Pipeline `enqueueStillFrame` MUST deliver explicit `CGColorSpace.sRGB` to MainActor.
        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)
        var receivedImage: CGImage?
        pipeline.onStillImageReady = { img in
            receivedImage = img
        }
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(
                gopId: 1,
                frameId: 1,
                width: 4,
                height: 4,
                format: 2,
                payload: untaggedPng
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)

        let delivered = try XCTUnwrap(receivedImage)
        XCTAssertEqual(delivered.colorSpace?.name, CGColorSpace.sRGB)

        // 2. Untagged `DeviceRGB` (`colorSpace.name == nil`) and `ITU_R_709` SDR CGImages MUST
        //    normalize explicitly to `CGColorSpace.sRGB`.
        for nonSdrCS in [
            CGColorSpaceCreateDeviceRGB(),
            try XCTUnwrap(CGColorSpace(name: CGColorSpace.itur_709)),
        ] {
            let ctx = try XCTUnwrap(CGContext(
                data: nil,
                width: 4,
                height: 4,
                bitsPerComponent: 8,
                bytesPerRow: 16,
                space: nonSdrCS,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
            ))
            let img = try XCTUnwrap(ctx.makeImage())
            XCTAssertNotEqual(img.colorSpace?.name, CGColorSpace.sRGB)
            let normalized = VelaViewerVideoPipeline.normalizeSdrStillImageColorSpace(img)
            XCTAssertEqual(normalized.colorSpace?.name, CGColorSpace.sRGB)
        }

        // 3. Wide-gamut Display P3 still MUST NOT be downgraded to sRGB.
        let p3 = try XCTUnwrap(CGColorSpace(name: CGColorSpace.displayP3))
        let p3Ctx = try XCTUnwrap(CGContext(
            data: nil,
            width: 4,
            height: 4,
            bitsPerComponent: 8,
            bytesPerRow: 16,
            space: p3,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ))
        let p3Img = try XCTUnwrap(p3Ctx.makeImage())
        let normalizedP3 = VelaViewerVideoPipeline.normalizeSdrStillImageColorSpace(p3Img)
        XCTAssertEqual(normalizedP3.colorSpace?.name, CGColorSpace.displayP3)
    }

    func testStillOverlayStabilityGateDeterministicBoundariesAndLockScreenExemption() {
        var gate = StillOverlayStabilityGate()

        // Cycle 1: still presented at 10.0, dismissed at 10.4 (< 1.0s) -> count=1, NOT yet suppressed.
        XCTAssertTrue(gate.shouldAllowStill(gopId: 1, now: 10.0))
        gate.recordStillPresented(gopId: 1, now: 10.0)
        gate.recordLiveVideoFrame(dismissedActiveIdleStill: true, now: 10.4)
        XCTAssertEqual(gate.rapidDismissCount, 1)
        XCTAssertTrue(gate.shouldAllowStill(gopId: 1, now: 10.65))

        // Cycle 2: still presented at 10.65, dismissed at 10.95 (< 1.0s) -> count=2 -> 3.0s cooldown!
        gate.recordStillPresented(gopId: 1, now: 10.65)
        gate.recordLiveVideoFrame(dismissedActiveIdleStill: true, now: 10.95)
        XCTAssertEqual(gate.rapidDismissCount, 2)
        XCTAssertFalse(gate.shouldAllowStill(gopId: 1, now: 11.2))
        XCTAssertFalse(gate.shouldAllowStill(gopId: 1, now: 13.94))

        // Lock-screen stills (`gopId == 0` and `lockScreenStillGopId`) are NEVER suppressed!
        XCTAssertTrue(gate.shouldAllowStill(gopId: 0, now: 11.2))
        XCTAssertTrue(
            gate.shouldAllowStill(gopId: HostSessionController.lockScreenStillGopId, now: 11.2)
        )

        // Motion during cooldown refreshes the 3.0s window (`12.0 -> 15.0`).
        gate.recordLiveVideoFrame(dismissedActiveIdleStill: false, now: 12.0)
        XCTAssertFalse(gate.shouldAllowStill(gopId: 1, now: 14.9))
        XCTAssertTrue(gate.shouldAllowStill(gopId: 1, now: 15.0))

        // Recovery: after cooldown expires at 15.0, presenting a new idle still clears expired cooldown
        // and resets rapidDismissCount so a single rapid dismiss requires 2 cycles again.
        gate.recordStillPresented(gopId: 1, now: 15.0)
        XCTAssertEqual(gate.rapidDismissCount, 0)
        gate.recordLiveVideoFrame(dismissedActiveIdleStill: true, now: 17.1)
        XCTAssertEqual(gate.rapidDismissCount, 0)
        XCTAssertTrue(gate.shouldAllowStill(gopId: 1, now: 17.5))
    }

    @MainActor
    func testPipelineSuppressesRapidIdleStillStrobeWhileAllowingLockScreenStills() async throws {
        let frames = try Self.encodeSyntheticHevcFrames(count: 4, isTenBit: false)
        XCTAssertEqual(frames.count, 4)
        let pngData = Self.makeMinimalUntaggedPng()

        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)

        var presentedStillCount = 0
        var dismissedStillCount = 0
        pipeline.onStillImageReady = { img in
            if img != nil {
                presentedStillCount += 1
            } else {
                dismissedStillCount += 1
            }
        }
        pipeline.onPresentSdrPixelBufferAndClearStill = { pb in
            if pb != nil {
                dismissedStillCount += 1
            }
        }

        // Seed GOP 1 frame 1.
        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 1,
                frameId: 1,
                ptsUs: 0,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x01,
                annexB: frames[0].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)

        // Rapid flip #1 (< 1.0s): idle still (1, 1) presents, live video (1, 2) dismisses it.
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(gopId: 1, frameId: 1, width: 4, height: 4, format: 2, payload: pngData)
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)
        XCTAssertEqual(presentedStillCount, 1)

        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 1,
                frameId: 2,
                ptsUs: 16_666,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x00,
                annexB: frames[1].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)
        XCTAssertEqual(dismissedStillCount, 1)

        // Rapid flip #2 (< 1.0s): idle still (1, 2) presents, live video (1, 3) dismisses it -> arms 3.0s cooldown!
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(gopId: 1, frameId: 2, width: 4, height: 4, format: 2, payload: pngData)
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)
        XCTAssertEqual(presentedStillCount, 2)

        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 1,
                frameId: 3,
                ptsUs: 33_332,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x00,
                annexB: frames[2].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)
        XCTAssertEqual(dismissedStillCount, 2)

        // Idle still #3 (1, 3) during 3.0s cooldown MUST be suppressed!
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(gopId: 1, frameId: 3, width: 4, height: 4, format: 2, payload: pngData)
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)
        XCTAssertEqual(
            presentedStillCount,
            2,
            "Idle still #3 MUST be suppressed during anti-strobe cooldown"
        )

        // Lock-screen stills (`gopId == 0` AND `lockScreenStillGopId`) MUST STILL present during cooldown!
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(gopId: 0, frameId: 1, width: 4, height: 4, format: 2, payload: pngData)
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)
        XCTAssertEqual(presentedStillCount, 3, "RFB/Winlogon still (gopId=0) must never be suppressed")

        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(
                gopId: HostSessionController.lockScreenStillGopId,
                frameId: 2,
                width: 4,
                height: 4,
                format: 2,
                payload: pngData
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 30_000_000)
        XCTAssertEqual(
            presentedStillCount,
            4,
            "Lock-screen preview still (lockScreenStillGopId) must never be suppressed"
        )
    }
}
