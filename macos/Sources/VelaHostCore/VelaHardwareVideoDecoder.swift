import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import IOSurface
import os
import VideoToolbox

/// Result of feeding one incoming `VelaDecodedVideoFrame` through `VelaHardwareVideoDecoder`.
public enum VelaVideoDecodeOutcome {
    /// Successfully hardware-decoded into a zero-copy `IOSurface`-backed `CVPixelBuffer`.
    case decoded(CVPixelBuffer, isTenBit: Bool)
    /// No usable picture. Request a new keyframe, subject to the viewer's cooldown.
    case needsKeyframe(reason: String)
    /// Non-fatal ignorable frame (duplicate / standalone non-keyframe parameters).
    case ignored
    /// Hardware decoder reported an error (`OSStatus`, e.g. `-12909`); decoder has been armed
    /// to await the next IDR and caller should immediately request a keyframe.
    case decodeError(OSStatus, reason: String)
}

/// Direct Apple Silicon / Intel `VTDecompressionSession` low-latency hardware video decoder
/// for macOS Desktop Viewer.
///
/// Key advantages over feeding compressed HEVC/H.264 directly into `AVSampleBufferDisplayLayer`:
/// 1. Strict `(gopId, frameId)` IPPP continuity guard mirrors Android `NdkVideoDecoder`: when
///    a reference P-frame is dropped on WAN/Tailscale, we NEVER feed 150 broken tail P-frames
///    into VideoToolbox — we request an IDR immediately and recover in ~1 RTT.
/// 2. Synchronous per-frame `OSStatus` visibility (`-12909` etc.) with instant error recovery
///    and structured `os.Logger` diagnostics.
/// 3. Outputs zero-copy `IOSurface`-backed `CVPixelBuffer` (`32BGRA` for 8-bit SDR, `P010` for
///    10-bit HDR) so `CALayer.contents = IOSurface` displays every decoded frame with zero
///    `FigVideoQueue` / `IQ-CA` buffering or frame eviction.
public final class VelaHardwareVideoDecoder {
    private static let logger = Logger(subsystem: "app.vela.host", category: "viewer-video")
    private static let srgbColorSpace: CGColorSpace? = CGColorSpace(name: CGColorSpace.sRGB)

    /// Aligns 8-bit SDR `32BGRA` decoded `CVPixelBuffer` / `IOSurface` buffers to `sRGB`
    /// (`ITU_R_709_2` primaries + `sRGB` transfer) so macOS ColorSync renders live SDR video
    /// through the exact same `sRGB -> Display P3` pipeline as lossless `StillFrame` overlays
    /// (avoiding the ~1.96 vs 2.2 gamma/brightness jump on BT.709 VUI tagged Windows streams).
    /// NEVER called on 10-bit HDR PQ (`P010`) buffers.
    internal static func normalizeSdrPixelBufferColorSpace(_ pixelBuffer: CVPixelBuffer) {
        if let srgb = srgbColorSpace {
            CVBufferSetAttachment(
                pixelBuffer,
                kCVImageBufferCGColorSpaceKey,
                srgb,
                .shouldPropagate
            )
        }
        CVBufferSetAttachment(
            pixelBuffer,
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferColorPrimaries_ITU_R_709_2,
            .shouldPropagate
        )
        CVBufferSetAttachment(
            pixelBuffer,
            kCVImageBufferTransferFunctionKey,
            kCVImageBufferTransferFunction_sRGB,
            .shouldPropagate
        )
        if let ioSurface = CVPixelBufferGetIOSurface(pixelBuffer)?.takeUnretainedValue() {
            IOSurfaceSetValue(ioSurface, kIOSurfaceColorSpace, CGColorSpace.sRGB)
        }
    }

    private var formatDescription: CMVideoFormatDescription?
    private var decompressionSession: VTDecompressionSession?
    private var activeCodec: VelaVideoCodec?
    private var activeTenBit: Bool = false

    private var vps: Data?
    private var sps: Data?
    private var pps: Data?

    // Strict IPPP GOP continuity state.
    private var hasDecodedFrame: Bool = false
    private var awaitingKeyframe: Bool = true
    private var lastDecodedGopId: UInt32 = 0
    private var lastDecodedFrameId: UInt32 = 0

    // Telemetry counters.
    public private(set) var decodedFrameCount: UInt64 = 0
    public private(set) var continuityGapCount: UInt64 = 0
    public private(set) var decodeErrorCount: UInt64 = 0

    public init() {}

    deinit {
        invalidateSession()
    }

    /// Resets decoder, parameter sets, and continuity state cleanly on disconnect or codec switch.
    public func reset() {
        invalidateSession()
        formatDescription = nil
        activeCodec = nil
        activeTenBit = false
        vps = nil
        sps = nil
        pps = nil
        hasDecodedFrame = false
        awaitingKeyframe = true
        lastDecodedGopId = 0
        lastDecodedFrameId = 0
    }

    /// Decodes a single `VelaDecodedVideoFrame` synchronously on the caller's dedicated video queue.
    public func decode(_ frame: VelaDecodedVideoFrame) -> VelaVideoDecodeOutcome {
        if activeCodec != frame.codec || activeTenBit != frame.isTenBit {
            let oldCodec = activeCodec
            reset()
            activeCodec = frame.codec
            activeTenBit = frame.isTenBit
            if oldCodec != nil {
                Self.logger.info("Decoder mode changed -> codec=\(frame.codec.rawValue, privacy: .public) tenBit=\(frame.isTenBit)")
            }
        }

        // 1. Strict IPPP GOP continuity guard BEFORE touching VideoToolbox.
        if !frame.isKeyframe {
            if awaitingKeyframe || !hasDecodedFrame {
                return .needsKeyframe(reason: "awaiting-idr")
            }
            if frame.gopId != lastDecodedGopId {
                continuityGapCount &+= 1
                awaitingKeyframe = true
                hasDecodedFrame = false
                Self.logger.warning(
                    "GOP jump without IDR: prev=(\(self.lastDecodedGopId),\(self.lastDecodedFrameId)) got=(\(frame.gopId),\(frame.frameId))"
                )
                return .needsKeyframe(reason: "gop-jump")
            }
            let delta = frame.frameId &- lastDecodedFrameId
            if delta == 0 {
                return .ignored
            }
            if delta != 1 {
                continuityGapCount &+= 1
                awaitingKeyframe = true
                hasDecodedFrame = false
                Self.logger.warning(
                    "Reference frame gap detected: gop=\(frame.gopId) prev=\(self.lastDecodedFrameId) got=\(frame.frameId) missing=\(delta &- 1)"
                )
                return .needsKeyframe(reason: "frame-gap-\(delta &- 1)")
            }
        }

        // 2. Zero-copy Annex-B NAL scan and parameter-set extraction.
        let ranges = VelaAnnexBParser.nalUnitRanges(in: frame.annexB)

        var vclRanges: [Range<Int>] = []
        vclRanges.reserveCapacity(ranges.count)
        var nalTypes: [UInt8] = []
        nalTypes.reserveCapacity(ranges.count)
        var paramsUpdated = false

        frame.annexB.withUnsafeBytes { raw in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
            for range in ranges where !range.isEmpty {
                let firstByte = base[range.lowerBound]
                if frame.codec == .hevc {
                    let nalType = (firstByte >> 1) & 0x3F
                    nalTypes.append(nalType)
                    switch nalType {
                    case 32: // VPS
                        let d = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        if vps != d { vps = d; paramsUpdated = true }
                    case 33: // SPS
                        let d = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        if sps != d { sps = d; paramsUpdated = true }
                    case 34: // PPS
                        let d = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        if pps != d { pps = d; paramsUpdated = true }
                    case 35, 36, 37, 38: // AUD, EOS, EOB, FD (Annex-B delimiters/filler)
                        break
                    default:
                        vclRanges.append(range)
                    }
                } else {
                    let nalType = firstByte & 0x1F
                    nalTypes.append(nalType)
                    switch nalType {
                    case 7: // SPS
                        let d = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        if sps != d { sps = d; paramsUpdated = true }
                    case 8: // PPS
                        let d = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        if pps != d { pps = d; paramsUpdated = true }
                    case 9, 10, 11, 12: // AUD, End-of-Seq, End-of-Stream, Filler
                        break
                    default:
                        vclRanges.append(range)
                    }
                }
            }
        }

        if paramsUpdated || formatDescription == nil || decompressionSession == nil {
            rebuildFormatAndSession(for: frame.codec, isTenBit: frame.isTenBit)
        }

        guard let fmt = formatDescription, let session = decompressionSession else {
            awaitingKeyframe = true
            hasDecodedFrame = false
            return .needsKeyframe(reason: "missing-param-sets")
        }
        guard !vclRanges.isEmpty else {
            // A switch IDR truncated after its parameter sets cannot start a GOP.
            // A static desktop may send no further frame to expose the gap.
            guard frame.isKeyframe else { return .ignored }
            awaitingKeyframe = true
            hasDecodedFrame = false
            return .needsKeyframe(reason: "missing-keyframe-picture")
        }

        // 3. Write 4-byte length-prefixed AVCC/HVCC directly into CMBlockBuffer memory.
        var totalBytes = 0
        for r in vclRanges {
            totalBytes += 4 + r.count
        }
        guard totalBytes > 0 else { return .ignored }

        var blockBuffer: CMBlockBuffer?
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalBytes,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalBytes,
            flags: UInt32(kCMBlockBufferAssureMemoryNowFlag),
            blockBufferOut: &blockBuffer
        )
        guard createStatus == kCMBlockBufferNoErr, let blockBuffer else {
            return .decodeError(createStatus, reason: "block-buffer-alloc")
        }

        var dataPtr: UnsafeMutablePointer<CChar>?
        var lengthAtOffset = 0
        let ptrStatus = CMBlockBufferGetDataPointer(
            blockBuffer,
            atOffset: 0,
            lengthAtOffsetOut: &lengthAtOffset,
            totalLengthOut: nil,
            dataPointerOut: &dataPtr
        )
        guard ptrStatus == kCMBlockBufferNoErr, let dataPtr, lengthAtOffset >= totalBytes else {
            return .decodeError(ptrStatus, reason: "block-buffer-ptr")
        }

        let written = VelaAnnexBParser.writeLengthPrefixed(
            from: frame.annexB,
            ranges: vclRanges,
            into: UnsafeMutableRawPointer(dataPtr),
            capacity: totalBytes
        )
        guard written == totalBytes else {
            return .decodeError(-1, reason: "avcc-write-short")
        }

        var sampleSize = totalBytes
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: CMTimeValue(frame.ptsUs), timescale: 1_000_000),
            decodeTimeStamp: .invalid
        )
        var sampleBuffer: CMSampleBuffer?
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: fmt,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sbStatus == noErr, let sampleBuffer else {
            return .decodeError(sbStatus, reason: "sample-buffer-create")
        }

        // 4. Synchronous hardware decode (~2ms on Apple Silicon) with instant OSStatus check.
        final class SyncDecodeBox: @unchecked Sendable {
            var status: OSStatus = noErr
            var pixelBuffer: CVPixelBuffer?
        }
        let resultBox = SyncDecodeBox()
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sampleBuffer,
            flags: [],
            infoFlagsOut: nil
        ) { status, _, imageBuffer, _, _ in
            resultBox.status = status
            if status == noErr, let imageBuffer {
                resultBox.pixelBuffer = imageBuffer
            }
        }

        let finalStatus = (decodeStatus != noErr) ? decodeStatus : resultBox.status
        guard finalStatus == noErr, let pixelBuffer = resultBox.pixelBuffer else {
            decodeErrorCount &+= 1
            awaitingKeyframe = true
            hasDecodedFrame = false
            Self.logger.error(
                "VTDecompression failed status=\(finalStatus) gop=\(frame.gopId) fid=\(frame.frameId) kf=\(frame.isKeyframe) bytes=\(frame.annexB.count) nals=\(nalTypes.description, privacy: .public)"
            )
            // Recreate session if VideoToolbox invalidated or malfunctioned (e.g. sleep/wake/GPU reset).
            if finalStatus == kVTInvalidSessionErr
                || finalStatus == kVTVideoDecoderMalfunctionErr
                || finalStatus == kVTVideoDecoderBadDataErr {
                invalidateSession()
            }
            return .decodeError(finalStatus, reason: "vt-decode-\(finalStatus)")
        }

        if !frame.isTenBit {
            Self.normalizeSdrPixelBufferColorSpace(pixelBuffer)
        }

        decodedFrameCount &+= 1
        hasDecodedFrame = true
        awaitingKeyframe = false
        lastDecodedGopId = frame.gopId
        lastDecodedFrameId = frame.frameId
        return .decoded(pixelBuffer, isTenBit: frame.isTenBit)
    }

    // MARK: - Private Session Setup

    private func invalidateSession() {
        if let session = decompressionSession {
            VTDecompressionSessionInvalidate(session)
            decompressionSession = nil
        }
    }

    private func rebuildFormatAndSession(for codec: VelaVideoCodec, isTenBit: Bool) {
        var fmtOut: CMFormatDescription?
        let fmtStatus: OSStatus

        if codec == .hevc {
            guard let vps, let sps, let pps else { return }
            fmtStatus = vps.withUnsafeBytes { vBuf in
                sps.withUnsafeBytes { sBuf in
                    pps.withUnsafeBytes { pBuf in
                        guard let vPtr = vBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                              let sPtr = sBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                              let pPtr = pBuf.baseAddress?.assumingMemoryBound(to: UInt8.self)
                        else { return -1 }
                        let pointers: [UnsafePointer<UInt8>] = [vPtr, sPtr, pPtr]
                        let sizes: [Int] = [vBuf.count, sBuf.count, pBuf.count]
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 3,
                            parameterSetPointers: pointers,
                            parameterSetSizes: sizes,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &fmtOut
                        )
                    }
                }
            }
        } else {
            guard let sps, let pps else { return }
            fmtStatus = sps.withUnsafeBytes { sBuf in
                pps.withUnsafeBytes { pBuf in
                    guard let sPtr = sBuf.baseAddress?.assumingMemoryBound(to: UInt8.self),
                          let pPtr = pBuf.baseAddress?.assumingMemoryBound(to: UInt8.self)
                    else { return -1 }
                    let pointers: [UnsafePointer<UInt8>] = [sPtr, pPtr]
                    let sizes: [Int] = [sBuf.count, pBuf.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 2,
                        parameterSetPointers: pointers,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        formatDescriptionOut: &fmtOut
                    )
                }
            }
        }

        guard fmtStatus == noErr, let newFormat = fmtOut else {
            Self.logger.error("FormatDescription creation failed status=\(fmtStatus) codec=\(codec.rawValue, privacy: .public)")
            return
        }

        // Reuse existing hardware session when the new format is still compatible.
        if let existing = decompressionSession,
           VTDecompressionSessionCanAcceptFormatDescription(existing, formatDescription: newFormat) {
            formatDescription = newFormat
            return
        }

        invalidateSession()
        formatDescription = newFormat

        let decoderSpec: [CFString: Any] = [
            kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: kCFBooleanTrue as Any
        ]
        // 8-bit SDR -> hardware-converted 32BGRA IOSurface (displays directly on CALayer.contents
        // with zero FigVideoQueue / IQ-CA buffering or eviction).
        // 10-bit HDR -> P010 10-bit IOSurface (routed cleanly through uncompressed display layer).
        let pixelFormat: OSType = isTenBit
            ? kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            : kCVPixelFormatType_32BGRA
        let imageBufferAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: pixelFormat,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            kCVPixelBufferMetalCompatibilityKey: kCFBooleanTrue as Any,
        ]

        var sessOut: VTDecompressionSession?
        let createStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: newFormat,
            decoderSpecification: decoderSpec as CFDictionary,
            imageBufferAttributes: imageBufferAttrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &sessOut
        )
        guard createStatus == noErr, let session = sessOut else {
            Self.logger.error("VTDecompressionSessionCreate failed status=\(createStatus)")
            return
        }

        VTSessionSetProperty(session, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        decompressionSession = session
    }
}
