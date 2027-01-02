import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox
import XCTest
@testable import VelaHostCore

final class VelaMacHdr10Tests: XCTestCase {
    // MARK: - Helpers

    /// Encodes a raw RBSP payload by inserting H.265 emulation-prevention `0x03` bytes before any
    /// `0x00 0x00 0x00`, `0x00 0x00 0x01`, `0x00 0x00 0x02`, or `0x00 0x00 0x03` sequence.
    private static func escapeRbsp(_ rbsp: [UInt8]) -> [UInt8] {
        var out: [UInt8] = []
        out.reserveCapacity(rbsp.count + 8)
        var zeroCount = 0
        for byte in rbsp {
            if zeroCount == 2 && byte <= 0x03 {
                out.append(0x03)
                zeroCount = 0
            }
            out.append(byte)
            if byte == 0x00 {
                zeroCount += 1
            } else {
                zeroCount = 0
            }
        }
        return out
    }

    private static func buildHevcPrefixSeiNal(messages: [(type: Int, payload: [UInt8])]) -> [UInt8] {
        var rbsp: [UInt8] = []
        for msg in messages {
            var remainingType = msg.type
            while remainingType >= 255 {
                rbsp.append(0xFF)
                remainingType -= 255
            }
            rbsp.append(UInt8(remainingType))

            var remainingSize = msg.payload.count
            while remainingSize >= 255 {
                rbsp.append(0xFF)
                remainingSize -= 255
            }
            rbsp.append(UInt8(remainingSize))

            rbsp.append(contentsOf: msg.payload)
        }
        rbsp.append(0x80) // rbsp_trailing_bits

        // HEVC Prefix SEI NAL header: nal_unit_type = 39 -> (39 << 1) = 0x4E, nuh_temporal_id_plus1 = 1 -> 0x01
        var nal: [UInt8] = [0x4E, 0x01]
        nal.append(contentsOf: escapeRbsp(rbsp))
        return nal
    }

    private static func makeTenBitPixelBuffer(width: Int = 64, height: Int = 64) throws -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            kCVPixelBufferMetalCompatibilityKey: kCFBooleanTrue as Any,
        ]
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            attrs as CFDictionary,
            &pb
        )
        XCTAssertEqual(status, kCVReturnSuccess)
        return try XCTUnwrap(pb)
    }

    private static func encodeSyntheticHevcFrames(
        count: Int,
        isTenBit: Bool,
        width: Int = 64,
        height: Int = 64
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
        let profile = isTenBit
            ? kVTProfileLevel_HEVC_Main10_AutoLevel
            : kVTProfileLevel_HEVC_Main_AutoLevel
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: profile)
        XCTAssertEqual(VTCompressionSessionPrepareToEncodeFrames(session), noErr)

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

    private static func injectPrefixSeiBeforeFirstVcl(annexB: Data, prefixSeiNal: [UInt8]) -> Data {
        let ranges = VelaAnnexBParser.nalUnitRanges(in: annexB)
        var out = Data()
        let sc: [UInt8] = [0, 0, 0, 1]
        var inserted = false
        for range in ranges {
            guard !range.isEmpty else { continue }
            let nalType = (annexB[range.lowerBound] >> 1) & 0x3F
            let isParamSet = (nalType == 32 || nalType == 33 || nalType == 34)
            if !isParamSet && !inserted {
                out.append(contentsOf: sc)
                out.append(contentsOf: prefixSeiNal)
                inserted = true
            }
            out.append(contentsOf: sc)
            out.append(annexB[range])
        }
        return out
    }

    private var macosRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
    }

    // MARK: - (a) HEVC Prefix SEI 137 & 144 Parsing + RBSP 0x00 0x00 0x03 Unescaping

    func testRbspUnescapingHandlesConsecutiveZeroRunsAndMinLuminancePattern() {
        // Contains 0x00 0x00 0x03 0x00 (from min_luminance 0x00000032),
        // 0x00 0x00 0x03 0x01, 0x00 0x00 0x03 0x02, and 0x00 0x00 0x03 0x03.
        let escaped = Data([
            0xAA,
            0x00, 0x00, 0x03, 0x00, 0x32,
            0x00, 0x00, 0x03, 0x01,
            0x00, 0x00, 0x03, 0x02,
            0x00, 0x00, 0x03, 0x03,
            0xBB,
        ])
        let unescaped = VelaHevcHdrSeiParser.unescapeRbsp(escaped)
        XCTAssertEqual(
            unescaped,
            [
                0xAA,
                0x00, 0x00, 0x00, 0x32,
                0x00, 0x00, 0x01,
                0x00, 0x00, 0x02,
                0x00, 0x00, 0x03,
                0xBB,
            ]
        )
    }

    func testHevcPrefixSeiParserExtracts137And144WithRbspEscapingFromAnnexB() {
        // Mastering Display Colour Volume (24B) with 0x00 0x00 0x00 0x32 (0.005 nits) and
        // 0x00 0x00 0x01 0x00 intentionally exercising RBSP 0x00 0x00 0x03 emulation prevention.
        let expectedMdcv: [UInt8] = [
            0x33, 0xC2, 0x86, 0xC4, // G
            0x1D, 0x4C, 0x0B, 0xB8, // B
            0x84, 0xD0, 0x3E, 0x80, // R
            0x3D, 0x13, 0x40, 0x42, // D65
            0x00, 0x00, 0x01, 0x00, // custom max_lum containing 00 00 01 (must be RBSP-escaped!)
            0x00, 0x00, 0x00, 0x32, // min_lum 0.005 nits containing 00 00 00 (must be RBSP-escaped!)
        ]
        let expectedClli: [UInt8] = [0x06, 0x40, 0x01, 0xF4] // MaxCLL=1600, MaxFALL=500

        let prefixSei = Self.buildHevcPrefixSeiNal(messages: [
            (type: 5, payload: [0xDE, 0xAD, 0xBE, 0xEF]), // unrelated user_data_unregistered
            (type: 137, payload: expectedMdcv),
            (type: 144, payload: expectedClli),
        ])
        // Confirm RBSP emulation-prevention bytes were actually inserted into the wire NAL.
        XCTAssertTrue(
            Data(prefixSei).range(of: Data([0x00, 0x00, 0x03])) != nil,
            "Test fixture must contain real 0x00 0x00 0x03 RBSP emulation-prevention bytes"
        )

        // Wrap in full Annex-B bitstream with mixed 4-byte & 3-byte start codes + VPS/SPS/PPS/IDR.
        var annexB = Data()
        annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C, 0x01]) // VPS (type 32)
        annexB.append(contentsOf: [0x00, 0x00, 0x01, 0x42, 0x01, 0x01, 0x02])       // SPS (type 33)
        annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        annexB.append(contentsOf: prefixSei)                                         // Prefix SEI (type 39)
        annexB.append(contentsOf: [0x00, 0x00, 0x01, 0x26, 0x01, 0xAF, 0xFE])       // IDR_W_RADL (type 19)

        let parsed = VelaHevcHdrSeiParser.parseHdr10SeiFromAnnexB(annexB)
        XCTAssertEqual(parsed.masteringDisplayColorVolume, Data(expectedMdcv))
        XCTAssertEqual(parsed.contentLightLevelInfo, Data(expectedClli))
        XCTAssertFalse(parsed.isEmpty)
    }

    func testHevcPrefixSeiParserHandlesSplitNalsMultiByteTypeAndFallback() {
        let mdcv: [UInt8] = Array(repeating: 0x22, count: 24)
        let clli: [UInt8] = [0x03, 0x20, 0x00, 0xC8] // 800 / 200 nits

        let sei1 = Self.buildHevcPrefixSeiNal(messages: [
            (type: 260, payload: [0x01, 0x02]), // multi-byte payloadType (0xFF + 0x05)
            (type: 137, payload: mdcv),
        ])
        let sei2 = Self.buildHevcPrefixSeiNal(messages: [
            (type: 144, payload: clli),
        ])
        // Suffix SEI (NAL type 40 = 0x50 0x01) must be ignored by the Prefix SEI parser.
        let suffixSei: [UInt8] = [0x50, 0x01, 144, 4, 0xFF, 0xFF, 0xFF, 0xFF, 0x80]

        var annexB = Data()
        annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        annexB.append(contentsOf: sei1)
        annexB.append(contentsOf: [0x00, 0x00, 0x01])
        annexB.append(contentsOf: sei2)
        annexB.append(contentsOf: [0x00, 0x00, 0x00, 0x01])
        annexB.append(contentsOf: suffixSei)

        let parsed = VelaHevcHdrSeiParser.parseHdr10SeiFromAnnexB(annexB)
        XCTAssertEqual(parsed.masteringDisplayColorVolume, Data(mdcv))
        XCTAssertEqual(parsed.contentLightLevelInfo, Data(clli))

        // Partial SEI (only 137 present) falls back cleanly to Display P3 1000/400 nits for 144.
        let partial = VelaParsedHevcHdrSei(masteringDisplayColorVolume: Data(mdcv), contentLightLevelInfo: nil)
        let resolved = partial.resolvedWithFallback()
        XCTAssertEqual(resolved.masteringDisplayColorVolume, Data(mdcv))
        XCTAssertEqual(
            resolved.contentLightLevelInfo,
            VelaHdr10StaticMetadata.defaultDisplayP3_1000Nits.contentLightLevelInfo
        )
        XCTAssertEqual(VelaHdr10StaticMetadata.defaultDisplayP3_1000Nits.masteringDisplayColorVolume.count, 24)
        XCTAssertEqual(VelaHdr10StaticMetadata.defaultDisplayP3_1000Nits.contentLightLevelInfo.count, 4)

        // Malformed / wrong-size SEI 137 & 144 are safely ignored.
        let malformedSei = Self.buildHevcPrefixSeiNal(messages: [
            (type: 137, payload: [0x01, 0x02, 0x03]),
            (type: 144, payload: [0x01]),
        ])
        var badAnnexB = Data([0x00, 0x00, 0x00, 0x01])
        badAnnexB.append(contentsOf: malformedSei)
        XCTAssertTrue(VelaHevcHdrSeiParser.parseHdr10SeiFromAnnexB(badAnnexB).isEmpty)
    }

    // MARK: - (b) CMVideoFormatDescription HDR10 vs SDR Extensions & Cache Invalidation

    @MainActor
    func testHdr10FormatDescriptionAttachesBt2020PqAndMasteringMetadataAndInvalidatesOnTransitions() throws {
        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)
        let pb = try Self.makeTenBitPixelBuffer(width: 128, height: 72)

        // 1. Negotiate HDR10 PQ with custom parsed SEI 137 & 144 -> attaches BT.2020 + PQ + mdcv + clli.
        let customMdcv = Data([
            0x33, 0xC2, 0x86, 0xC4,
            0x1D, 0x4C, 0x0B, 0xB8,
            0x84, 0xD0, 0x3E, 0x80,
            0x3D, 0x13, 0x40, 0x42,
            0x00, 0xF4, 0x24, 0x00, // 1600 nits
            0x00, 0x00, 0x00, 0x0A, // 0.001 nits
        ])
        let customClli = Data([0x06, 0x40, 0x01, 0x90]) // 1600 / 400 nits
        let customSei = VelaParsedHevcHdrSei(
            masteringDisplayColorVolume: customMdcv,
            contentLightLevelInfo: customClli
        )

        pipeline.updateColorMetadata(primaries: "bt2020", transfer: "pq")
        XCTAssertTrue(pipeline.currentColorMetadata.isHdrPq)

        let hdrDesc1 = try XCTUnwrap(pipeline.presentUncompressedHdrForTesting(pb, parsedSei: customSei))
        XCTAssertEqual(pipeline.debugCachedHdrFormatCreationCountForTesting, 1)

        XCTAssertEqual(
            CMFormatDescriptionGetExtension(hdrDesc1, extensionKey: kCVImageBufferColorPrimariesKey) as? String,
            kCVImageBufferColorPrimaries_ITU_R_2020 as String
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(hdrDesc1, extensionKey: kCVImageBufferTransferFunctionKey) as? String,
            kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ as String
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(hdrDesc1, extensionKey: kCVImageBufferYCbCrMatrixKey) as? String,
            kCVImageBufferYCbCrMatrix_ITU_R_2020 as String
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(
                hdrDesc1,
                extensionKey: kCMFormatDescriptionExtension_MasteringDisplayColorVolume
            ) as? Data,
            customMdcv
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(
                hdrDesc1,
                extensionKey: kCMFormatDescriptionExtension_ContentLightLevelInfo
            ) as? Data,
            customClli
        )

        // 2. Identical steady-state frame hits cached CMVideoFormatDescription (no churn).
        _ = try XCTUnwrap(pipeline.presentUncompressedHdrForTesting(pb, parsedSei: customSei))
        XCTAssertEqual(pipeline.debugCachedHdrFormatCreationCountForTesting, 1)

        // 3. Absence of SEI while still PQ HDR10 invalidates cache and attaches Display P3 1000/0.005 + 1000/400 fallback.
        let hdrFallbackDesc = try XCTUnwrap(pipeline.presentUncompressedHdrForTesting(pb, parsedSei: nil))
        XCTAssertEqual(pipeline.debugCachedHdrFormatCreationCountForTesting, 2)
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(
                hdrFallbackDesc,
                extensionKey: kCMFormatDescriptionExtension_MasteringDisplayColorVolume
            ) as? Data,
            VelaHdr10StaticMetadata.defaultDisplayP3_1000Nits.masteringDisplayColorVolume
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(
                hdrFallbackDesc,
                extensionKey: kCMFormatDescriptionExtension_ContentLightLevelInfo
            ) as? Data,
            VelaHdr10StaticMetadata.defaultDisplayP3_1000Nits.contentLightLevelInfo
        )

        // 4. Transition HDR10 PQ -> SDR 10-bit (e.g. macOS Display P3 sRGB):
        //    MUST invalidate cache and NEVER leave PQ, BT.2020, mdcv, or clli attached!
        pipeline.updateColorMetadata(primaries: "display_p3", transfer: "srgb")
        XCTAssertFalse(pipeline.currentColorMetadata.isHdrPq)

        let sdr10Desc = try XCTUnwrap(pipeline.presentUncompressedHdrForTesting(pb, parsedSei: customSei))
        XCTAssertEqual(pipeline.debugCachedHdrFormatCreationCountForTesting, 3)
        XCTAssertNotEqual(
            CMFormatDescriptionGetExtension(sdr10Desc, extensionKey: kCVImageBufferTransferFunctionKey) as? String,
            kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ as String
        )
        XCTAssertNotEqual(
            CMFormatDescriptionGetExtension(sdr10Desc, extensionKey: kCVImageBufferColorPrimariesKey) as? String,
            kCVImageBufferColorPrimaries_ITU_R_2020 as String
        )
        XCTAssertNil(
            CMFormatDescriptionGetExtension(
                sdr10Desc,
                extensionKey: kCMFormatDescriptionExtension_MasteringDisplayColorVolume
            )
        )
        XCTAssertNil(
            CMFormatDescriptionGetExtension(
                sdr10Desc,
                extensionKey: kCMFormatDescriptionExtension_ContentLightLevelInfo
            )
        )
        XCTAssertNil(CVBufferCopyAttachment(pb, kCVImageBufferMasteringDisplayColorVolumeKey, nil))
        XCTAssertNil(CVBufferCopyAttachment(pb, kCVImageBufferContentLightLevelInfoKey, nil))

        // 5. Transition back SDR -> HDR10 PQ: MUST invalidate cache again and restore PQ + BT.2020 + SEI!
        pipeline.updateColorMetadata(primaries: "bt2020", transfer: "st2084")
        XCTAssertTrue(pipeline.currentColorMetadata.isHdrPq)

        let hdrDesc2 = try XCTUnwrap(pipeline.presentUncompressedHdrForTesting(pb, parsedSei: customSei))
        XCTAssertEqual(pipeline.debugCachedHdrFormatCreationCountForTesting, 4)
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(hdrDesc2, extensionKey: kCVImageBufferTransferFunctionKey) as? String,
            kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ as String
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(
                hdrDesc2,
                extensionKey: kCMFormatDescriptionExtension_MasteringDisplayColorVolume
            ) as? Data,
            customMdcv
        )
    }

    func testColorMetadataNeverFalselyClassifiesSdrAsHdrPq() {
        XCTAssertFalse(VelaViewerColorMetadata(primaries: nil, transfer: nil).isHdrPq)
        XCTAssertFalse(VelaViewerColorMetadata(primaries: "bt709", transfer: "sdr").isHdrPq)
        XCTAssertFalse(VelaViewerColorMetadata(primaries: "bt709", transfer: "bt709").isHdrPq)
        XCTAssertFalse(VelaViewerColorMetadata(primaries: "display_p3", transfer: "srgb").isHdrPq)
        XCTAssertTrue(VelaViewerColorMetadata(primaries: "bt2020", transfer: "pq").isHdrPq)
        XCTAssertTrue(VelaViewerColorMetadata(primaries: "bt2020", transfer: "ST2084").isHdrPq)
        XCTAssertTrue(VelaViewerColorMetadata(primaries: "bt2020", transfer: "smpte2084").isHdrPq)
    }

    // MARK: - (c) Viewer EDR Capability, Screen-Change & HDR10 Badge State Transitions

    func testViewerEdrStateTransitionsAcrossEdrAndSdrDisplays() {
        var state = VelaViewerEdrState()
        XCTAssertFalse(state.screenSupportsEdr)
        XCTAssertFalse(state.isHdrPqActive)
        XCTAssertEqual(state.advertisedColorTransfer, "srgb")

        // 1. Window appears on MacBook Pro Liquid Retina XDR (EDR headroom > 1.0) while disconnected.
        let initialEdr = state.updateScreenEdr(maxPotentialEdrComponentValue: 16.0)
        XCTAssertTrue(initialEdr.edrCapabilityChanged)
        XCTAssertFalse(initialEdr.shouldReadvertiseCapabilities)
        XCTAssertNil(initialEdr.recommendedVideoQualityColorMode)
        XCTAssertEqual(initialEdr.advertisedColorPrimaries, "bt2020")
        XCTAssertEqual(initialEdr.advertisedColorTransfer, "pq")
        XCTAssertTrue(initialEdr.shouldEnableLayerEdr)
        XCTAssertFalse(state.isHdrPqActive)

        // 2. Connect & receive DisplayChanged(bt2020, pq) -> HDR10 badge turns ON.
        state.updateConnection(isConnected: true)
        state.updateColorMetadata(primaries: "bt2020", transfer: "pq")
        state.updateTenBitStreamActive(true)
        XCTAssertTrue(state.isHdrPqActive)
        XCTAssertTrue(state.shouldEnableLayerEdr)

        // 3. Drag window to an SDR external monitor (maxPotentialEDR == 1.0) ->
        //    re-advertises sRGB + recommends 8bit_420 tone-mapped SDR + disables layer EDR!
        let toSdr = state.updateScreenEdr(maxPotentialEdrComponentValue: 1.0)
        XCTAssertTrue(toSdr.edrCapabilityChanged)
        XCTAssertTrue(toSdr.shouldReadvertiseCapabilities)
        XCTAssertEqual(toSdr.recommendedVideoQualityColorMode, "8bit_420")
        XCTAssertEqual(toSdr.advertisedColorPrimaries, "display_p3")
        XCTAssertEqual(toSdr.advertisedColorTransfer, "srgb")
        XCTAssertFalse(toSdr.shouldEnableLayerEdr)

        // 4. Duplicate notification on the same SDR monitor is idempotent (zero control spam).
        let sameSdr = state.updateScreenEdr(maxPotentialEdrComponentValue: 1.0)
        XCTAssertFalse(sameSdr.edrCapabilityChanged)
        XCTAssertFalse(sameSdr.shouldReadvertiseCapabilities)
        XCTAssertNil(sameSdr.recommendedVideoQualityColorMode)

        // 5. Remote host switches to tone-mapped SDR -> DisplayChanged(bt709, sdr) hides HDR10 badge.
        state.updateColorMetadata(primaries: "bt709", transfer: "sdr")
        state.updateTenBitStreamActive(false)
        XCTAssertFalse(state.isHdrPqActive)

        // 6. Drag window back onto EDR MacBook Pro -> re-advertises PQ + recommends "auto".
        let backToEdr = state.updateScreenEdr(maxPotentialEdrComponentValue: 8.0)
        XCTAssertTrue(backToEdr.edrCapabilityChanged)
        XCTAssertTrue(backToEdr.shouldReadvertiseCapabilities)
        XCTAssertEqual(backToEdr.recommendedVideoQualityColorMode, "auto")
        XCTAssertEqual(backToEdr.advertisedColorPrimaries, "bt2020")
        XCTAssertEqual(backToEdr.advertisedColorTransfer, "pq")
        XCTAssertTrue(backToEdr.shouldEnableLayerEdr)

        // 7. 10-bit SDR stream (macOS host display_p3/srgb) NEVER activates HDR10 badge or layer EDR.
        state.updateColorMetadata(primaries: "display_p3", transfer: "srgb")
        state.updateTenBitStreamActive(true)
        XCTAssertFalse(state.isHdrPqActive)
        XCTAssertFalse(state.shouldEnableLayerEdr)

        // 8. Disconnect clears HDR10 badge state cleanly.
        state.updateColorMetadata(primaries: "bt2020", transfer: "pq")
        XCTAssertTrue(state.isHdrPqActive)
        state.updateConnection(isConnected: false)
        XCTAssertFalse(state.isHdrPqActive)
    }

    func testViewerAppWiresAppleEdrLayerScreenObserversAndHdr10Badge() throws {
        let pipelineSrc = try String(
            contentsOf: macosRoot.appendingPathComponent("Sources/VelaHostApp/VelaViewerMediaPipeline.swift"),
            encoding: .utf8
        )
        let viewerSrc = try String(
            contentsOf: macosRoot.appendingPathComponent("Sources/VelaHostApp/VelaDesktopViewerWindow.swift"),
            encoding: .utf8
        )

        // True Apple EDR layer configuration on AVSampleBufferDisplayLayer.
        XCTAssertTrue(pipelineSrc.contains("hdrDisplayLayer.wantsExtendedDynamicRangeContent = true"))
        XCTAssertTrue(pipelineSrc.contains("func setExtendedDynamicRangeEnabled(_ enabled: Bool)"))

        // DisplayChanged forwards negotiated color metadata into VelaViewerVideoPipeline.
        XCTAssertTrue(viewerSrc.contains("videoPipeline.updateColorMetadata(primaries: primaries, transfer: transfer)"))

        // Screen-change & EDR parameter observers wired to handleWindowScreenDidChange().
        XCTAssertTrue(viewerSrc.contains("func windowDidChangeScreen(_ notification: Notification)"))
        XCTAssertTrue(viewerSrc.contains("func windowDidChangeScreenProfile(_ notification: Notification)"))
        XCTAssertTrue(viewerSrc.contains("NSApplication.didChangeScreenParametersNotification"))
        XCTAssertTrue(viewerSrc.contains("func handleWindowScreenDidChange()"))

        // Subtle HDR10 badge rendered strictly when isHdrPqActive is true (zero SDR clutter).
        XCTAssertTrue(viewerSrc.contains("if model.isHdrPqActive {"))
        XCTAssertTrue(viewerSrc.contains("hdrBadgePill(compact: false)"))
        XCTAssertTrue(viewerSrc.contains("hdrBadgePill(compact: true)"))
        XCTAssertTrue(viewerSrc.contains("Text(\"HDR10\")"))
        XCTAssertTrue(viewerSrc.contains("vela.viewer.hdr10Badge"))
    }

    @MainActor
    func testEndToEndRealHevcTenBitDecodePropagatesInjectedPrefixSeiToPipelineFormatDescription() throws {
        let hdrFrames = try Self.encodeSyntheticHevcFrames(count: 2, isTenBit: true)
        XCTAssertEqual(hdrFrames.count, 2)
        XCTAssertTrue(hdrFrames[0].isKey)

        let expectedMdcv: [UInt8] = [
            0x33, 0xC2, 0x86, 0xC4,
            0x1D, 0x4C, 0x0B, 0xB8,
            0x84, 0xD0, 0x3E, 0x80,
            0x3D, 0x13, 0x40, 0x42,
            0x00, 0x98, 0x96, 0x80, // 1000 nits
            0x00, 0x00, 0x00, 0x32, // 0.005 nits (RBSP-escaped on wire!)
        ]
        let expectedClli: [UInt8] = [0x04, 0xB0, 0x01, 0x90] // 1200 / 400 nits
        let seiNal = Self.buildHevcPrefixSeiNal(messages: [
            (type: 137, payload: expectedMdcv),
            (type: 144, payload: expectedClli),
        ])
        let idrWithSei = Self.injectPrefixSeiBeforeFirstVcl(annexB: hdrFrames[0].annexB, prefixSeiNal: seiNal)

        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)
        pipeline.updateColorMetadata(primaries: "bt2020", transfer: "pq")

        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 1,
                frameId: 1,
                ptsUs: 0,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x01 | 0x04, // keyframe | 10-bit
                annexB: idrWithSei
            )
        )
        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 1,
                frameId: 2,
                ptsUs: 16_666,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x04, // P-frame | 10-bit
                annexB: hdrFrames[1].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()

        XCTAssertEqual(pipeline.debugDecoderDecodedFrameCountForTesting, 2)
        XCTAssertEqual(pipeline.debugDecoderLatestParsedHdrSeiForTesting?.masteringDisplayColorVolume, Data(expectedMdcv))
        XCTAssertEqual(pipeline.debugDecoderLatestParsedHdrSeiForTesting?.contentLightLevelInfo, Data(expectedClli))

        let fmt = try XCTUnwrap(pipeline.debugCachedHdrFormatDescriptionForTesting)
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(fmt, extensionKey: kCVImageBufferColorPrimariesKey) as? String,
            kCVImageBufferColorPrimaries_ITU_R_2020 as String
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(fmt, extensionKey: kCVImageBufferTransferFunctionKey) as? String,
            kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ as String
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(
                fmt,
                extensionKey: kCMFormatDescriptionExtension_MasteringDisplayColorVolume
            ) as? Data,
            Data(expectedMdcv)
        )
        XCTAssertEqual(
            CMFormatDescriptionGetExtension(
                fmt,
                extensionKey: kCMFormatDescriptionExtension_ContentLightLevelInfo
            ) as? Data,
            Data(expectedClli)
        )

        // Switching to an 8-bit SDR keyframe without SEI clears latestParsedHdrSei and never tags SDR as PQ.
        let sdrFrames = try Self.encodeSyntheticHevcFrames(count: 1, isTenBit: false)
        pipeline.updateColorMetadata(primaries: "bt709", transfer: "sdr")
        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 2,
                frameId: 1,
                ptsUs: 33_333,
                width: 64,
                height: 64,
                codec: .hevc,
                flags: 0x01, // keyframe | 8-bit SDR
                annexB: sdrFrames[0].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        XCTAssertNil(pipeline.debugDecoderLatestParsedHdrSeiForTesting)
    }
}
