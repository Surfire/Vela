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
/// 3. Outputs zero-copy `IOSurface`-backed `CVPixelBuffer` (`420f` bi-planar full-range YUV for
///    8-bit SDR = 2.67x less VRAM bandwidth than `32BGRA`, `P010` for 10-bit HDR) so
///    `CALayer.contents = IOSurface` displays every decoded frame with zero `FigVideoQueue` lag.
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

    /// Output pixel format for 8-bit SDR hardware decoding (`420f` = 12bpp vs 32bpp `32BGRA`).
    public static let sdrOutputPixelFormat: OSType = kCVPixelFormatType_420YpCbCr8BiPlanarFullRange

    private var formatDescription: CMVideoFormatDescription?
    private var decompressionSession: VTDecompressionSession?
    private var activeCodec: VelaVideoCodec?
    private var activeTenBit: Bool = false

    private var vps: Data?
    private var sps: Data?
    private var pps: Data?

    private final class ReusableSyncDecodeSlot: @unchecked Sendable {
        var status: OSStatus = noErr
        var pixelBuffer: CVPixelBuffer?
    }

    // Single reusable synchronous decode output slot (zero per-frame heap `SyncDecodeBox` allocation).
    private let syncDecodeSlot = ReusableSyncDecodeSlot()
    private var reusableNalRanges: [Range<Int>] = []
    private var reusableVclRanges: [Range<Int>] = []

    // Strict IPPP GOP continuity state.
    private static let maxTrackedSkippedDisposableIds: Int = 256
    private var hasDecodedFrame: Bool = false
    private var awaitingKeyframe: Bool = true
    private var lastDecodedGopId: UInt32 = 0
    private var lastDecodedFrameId: UInt32 = 0
    private var skippedDisposableGopId: UInt32 = 0
    private var skippedDisposableFrames: Set<UInt32> = []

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
        skippedDisposableGopId = 0
        skippedDisposableFrames.removeAll(keepingCapacity: true)
    }

    /// Records a confirmed skipped disposable (non-reference) frame ID from transport or local
    /// backpressure so the IPPP continuity guard accepts the resulting `frameId` jump cleanly
    /// without falsely triggering `.needsKeyframe`.
    public func recordSkippedDisposable(gopId: UInt32, frameId: UInt32) {
        if hasDecodedFrame && gopId != lastDecodedGopId && gopId < lastDecodedGopId {
            return
        }
        if skippedDisposableGopId != gopId {
            skippedDisposableGopId = gopId
            skippedDisposableFrames.removeAll(keepingCapacity: true)
        }
        if skippedDisposableFrames.count >= Self.maxTrackedSkippedDisposableIds {
            if hasDecodedFrame && lastDecodedGopId == gopId {
                skippedDisposableFrames = skippedDisposableFrames.filter { $0 > lastDecodedFrameId }
            }
            if skippedDisposableFrames.count >= Self.maxTrackedSkippedDisposableIds,
               let minId = skippedDisposableFrames.min() {
                skippedDisposableFrames.remove(minId)
            }
        }
        skippedDisposableFrames.insert(frameId)
    }

    internal var debugSkippedDisposableCountForTesting: Int {
        skippedDisposableFrames.count
    }

    /// Decodes a single `VelaDecodedVideoFrame` synchronously on the caller's dedicated video queue.
    public func decode(_ frame: VelaDecodedVideoFrame) -> VelaVideoDecodeOutcome {
        let header = VelaBorrowedVideoFrameHeader(
            gopId: frame.gopId,
            frameId: frame.frameId,
            ptsUs: frame.ptsUs,
            width: frame.width,
            height: frame.height,
            codec: frame.codec,
            flags: frame.flags
        )
        return frame.annexB.withUnsafeBytes { raw in
            let buf = raw.bindMemory(to: UInt8.self)
            return decode(header: header, annexB: buf)
        }
    }

    /// 1-copy direct decode path: scans borrowed `annexB` bytes straight into a length-prefixed
    /// `CMBlockBuffer` with zero intermediate `Data` copies, zero happy-path `nalTypes` allocations,
    /// and zero per-frame `SyncDecodeBox` heap allocations.
    public func decode(
        header: VelaBorrowedVideoFrameHeader,
        annexB: UnsafeBufferPointer<UInt8>
    ) -> VelaVideoDecodeOutcome {
        if activeCodec != header.codec || activeTenBit != header.isTenBit {
            let oldCodec = activeCodec
            reset()
            activeCodec = header.codec
            activeTenBit = header.isTenBit
            if oldCodec != nil {
                Self.logger.info("Decoder mode changed -> codec=\(header.codec.rawValue, privacy: .public) tenBit=\(header.isTenBit)")
            }
        }

        // 1. Strict IPPP GOP continuity guard BEFORE touching VideoToolbox.
        if !header.isKeyframe {
            if awaitingKeyframe || !hasDecodedFrame {
                return .needsKeyframe(reason: "awaiting-idr")
            }
            if header.gopId != lastDecodedGopId {
                continuityGapCount &+= 1
                awaitingKeyframe = true
                hasDecodedFrame = false
                Self.logger.warning(
                    "GOP jump without IDR: prev=(\(self.lastDecodedGopId),\(self.lastDecodedFrameId)) got=(\(header.gopId),\(header.frameId))"
                )
                return .needsKeyframe(reason: "gop-jump")
            }
            let delta = header.frameId &- lastDecodedFrameId
            if delta == 0 {
                return .ignored
            }
            if delta != 1 {
                let allSkippedDisposable = isConfirmedSkippedDisposableGap(
                    gopId: header.gopId,
                    fromFrameId: lastDecodedFrameId,
                    toFrameId: header.frameId,
                    delta: delta
                )
                if allSkippedDisposable {
                    pruneConsumedSkippedDisposables(
                        gopId: header.gopId,
                        fromFrameId: lastDecodedFrameId,
                        toFrameId: header.frameId
                    )
                } else {
                    continuityGapCount &+= 1
                    awaitingKeyframe = true
                    hasDecodedFrame = false
                    Self.logger.warning(
                        "Reference frame gap detected: gop=\(header.gopId) prev=\(self.lastDecodedFrameId) got=\(header.frameId) missing=\(delta &- 1)"
                    )
                    return .needsKeyframe(reason: "frame-gap-\(delta &- 1)")
                }
            }
        }

        // 2. Zero-copy Annex-B NAL scan directly over borrowed buffer (no intermediate Data or nalTypes alloc).
        let count = annexB.count
        guard count >= 4, let base = annexB.baseAddress else {
            guard header.isKeyframe else { return .ignored }
            awaitingKeyframe = true
            hasDecodedFrame = false
            return .needsKeyframe(reason: "missing-keyframe-picture")
        }

        reusableNalRanges.removeAll(keepingCapacity: true)
        var i = 0
        var nalStart = -1
        while i < count {
            if base[i] != 0 {
                i += 1
                continue
            }
            let is4Byte = (i + 3 < count) && base[i + 1] == 0 && base[i + 2] == 0 && base[i + 3] == 1
            let is3Byte = !is4Byte && (i + 2 < count) && base[i + 1] == 0 && base[i + 2] == 1
            if is4Byte || is3Byte {
                if nalStart >= 0 && i > nalStart {
                    reusableNalRanges.append(nalStart..<i)
                }
                i += is4Byte ? 4 : 3
                nalStart = i
            } else {
                i += 1
            }
        }
        if nalStart >= 0 && nalStart < count {
            reusableNalRanges.append(nalStart..<count)
        }
        guard !reusableNalRanges.isEmpty else {
            guard header.isKeyframe else { return .ignored }
            awaitingKeyframe = true
            hasDecodedFrame = false
            return .needsKeyframe(reason: "missing-keyframe-picture")
        }

        reusableVclRanges.removeAll(keepingCapacity: true)
        var paramsUpdated = false

        @inline(__always)
        func paramSetEquals(_ existing: Data?, start: Int, len: Int) -> Bool {
            guard let existing, existing.count == len else { return false }
            return existing.withUnsafeBytes { raw in
                guard let ptr = raw.baseAddress else { return false }
                return memcmp(ptr, base.advanced(by: start), len) == 0
            }
        }

        for range in reusableNalRanges where !range.isEmpty {
            let firstByte = base[range.lowerBound]
            if header.codec == .hevc {
                let nalType = (firstByte >> 1) & 0x3F
                switch nalType {
                case 32: // VPS
                    if !paramSetEquals(vps, start: range.lowerBound, len: range.count) {
                        vps = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        paramsUpdated = true
                    }
                case 33: // SPS
                    if !paramSetEquals(sps, start: range.lowerBound, len: range.count) {
                        sps = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        paramsUpdated = true
                    }
                case 34: // PPS
                    if !paramSetEquals(pps, start: range.lowerBound, len: range.count) {
                        pps = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        paramsUpdated = true
                    }
                case 35, 36, 37, 38: // AUD, EOS, EOB, FD (Annex-B delimiters/filler)
                    break
                default:
                    reusableVclRanges.append(range)
                }
            } else {
                let nalType = firstByte & 0x1F
                switch nalType {
                case 7: // SPS
                    if !paramSetEquals(sps, start: range.lowerBound, len: range.count) {
                        sps = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        paramsUpdated = true
                    }
                case 8: // PPS
                    if !paramSetEquals(pps, start: range.lowerBound, len: range.count) {
                        pps = Data(bytes: base.advanced(by: range.lowerBound), count: range.count)
                        paramsUpdated = true
                    }
                case 9, 10, 11, 12: // AUD, End-of-Seq, End-of-Stream, Filler
                    break
                default:
                    reusableVclRanges.append(range)
                }
            }
        }

        if paramsUpdated || formatDescription == nil || decompressionSession == nil {
            rebuildFormatAndSession(for: header.codec, isTenBit: header.isTenBit)
        }

        guard let fmt = formatDescription, let session = decompressionSession else {
            awaitingKeyframe = true
            hasDecodedFrame = false
            return .needsKeyframe(reason: "missing-param-sets")
        }
        guard !reusableVclRanges.isEmpty else {
            // A switch IDR truncated after its parameter sets cannot start a GOP.
            // A static desktop may send no further frame to expose the gap.
            guard header.isKeyframe else { return .ignored }
            awaitingKeyframe = true
            hasDecodedFrame = false
            return .needsKeyframe(reason: "missing-keyframe-picture")
        }

        // 3. Single copy: write 4-byte length-prefixed AVCC/HVCC directly from borrowed pointer into CMBlockBuffer.
        var totalBytes = 0
        for r in reusableVclRanges {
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

        let dstBase = UnsafeMutableRawPointer(dataPtr).assumingMemoryBound(to: UInt8.self)
        var written = 0
        for range in reusableVclRanges {
            let len = range.count
            guard len > 0, written + 4 + len <= totalBytes else { continue }
            let u32 = UInt32(len)
            dstBase[written] = UInt8((u32 >> 24) & 0xFF)
            dstBase[written + 1] = UInt8((u32 >> 16) & 0xFF)
            dstBase[written + 2] = UInt8((u32 >> 8) & 0xFF)
            dstBase[written + 3] = UInt8(u32 & 0xFF)
            written += 4
            memcpy(dstBase.advanced(by: written), base.advanced(by: range.lowerBound), len)
            written += len
        }
        guard written == totalBytes else {
            return .decodeError(-1, reason: "avcc-write-short")
        }

        var sampleSize = totalBytes
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: CMTimeValue(header.ptsUs), timescale: 1_000_000),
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

        // 4. Synchronous hardware decode (~2ms on Apple Silicon) with zero per-frame SyncDecodeBox alloc.
        let slot = syncDecodeSlot
        slot.status = noErr
        slot.pixelBuffer = nil
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sampleBuffer,
            flags: [],
            infoFlagsOut: nil
        ) { status, _, imageBuffer, _, _ in
            slot.status = status
            if status == noErr, let imageBuffer {
                slot.pixelBuffer = imageBuffer
            }
        }

        let finalStatus = (decodeStatus != noErr) ? decodeStatus : slot.status
        let decodedPb = slot.pixelBuffer
        slot.pixelBuffer = nil
        guard finalStatus == noErr, let pixelBuffer = decodedPb else {
            decodeErrorCount &+= 1
            awaitingKeyframe = true
            hasDecodedFrame = false
            // Only allocate `nalTypes` on the error path!
            let nalTypes: [UInt8] = reusableNalRanges.compactMap { r in
                guard !r.isEmpty else { return nil }
                let b = base[r.lowerBound]
                return header.codec == .hevc ? ((b >> 1) & 0x3F) : (b & 0x1F)
            }
            Self.logger.error(
                "VTDecompression failed status=\(finalStatus) gop=\(header.gopId) fid=\(header.frameId) kf=\(header.isKeyframe) bytes=\(count) nals=\(nalTypes.description, privacy: .public)"
            )
            // Recreate session if VideoToolbox invalidated or malfunctioned (e.g. sleep/wake/GPU reset).
            if finalStatus == kVTInvalidSessionErr
                || finalStatus == kVTVideoDecoderMalfunctionErr
                || finalStatus == kVTVideoDecoderBadDataErr {
                invalidateSession()
            }
            return .decodeError(finalStatus, reason: "vt-decode-\(finalStatus)")
        }

        if !header.isTenBit {
            Self.normalizeSdrPixelBufferColorSpace(pixelBuffer)
        }

        decodedFrameCount &+= 1
        hasDecodedFrame = true
        awaitingKeyframe = false
        if header.gopId != lastDecodedGopId && skippedDisposableGopId != header.gopId {
            skippedDisposableGopId = header.gopId
            skippedDisposableFrames.removeAll(keepingCapacity: true)
        }
        lastDecodedGopId = header.gopId
        lastDecodedFrameId = header.frameId
        return .decoded(pixelBuffer, isTenBit: header.isTenBit)
    }

    private func isConfirmedSkippedDisposableGap(
        gopId: UInt32,
        fromFrameId: UInt32,
        toFrameId: UInt32,
        delta: UInt32
    ) -> Bool {
        guard delta > 1,
              delta <= UInt32(Self.maxTrackedSkippedDisposableIds + 1),
              skippedDisposableGopId == gopId,
              !skippedDisposableFrames.isEmpty else {
            return false
        }
        var missing = fromFrameId &+ 1
        while missing != toFrameId {
            if !skippedDisposableFrames.contains(missing) {
                return false
            }
            missing &+= 1
        }
        return true
    }

    private func pruneConsumedSkippedDisposables(
        gopId: UInt32,
        fromFrameId: UInt32,
        toFrameId: UInt32
    ) {
        guard skippedDisposableGopId == gopId else { return }
        var missing = fromFrameId &+ 1
        while missing != toFrameId {
            skippedDisposableFrames.remove(missing)
            missing &+= 1
        }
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
        // 8-bit SDR -> 420f bi-planar full-range IOSurface (12bpp vs 32bpp 32BGRA = 2.67x less VRAM
        // bandwidth, natively scanned out by Apple Silicon CoreAnimation CALayer.contents!).
        // 10-bit HDR -> P010 10-bit IOSurface (routed cleanly through uncompressed display layer).
        let pixelFormat: OSType = isTenBit
            ? kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            : Self.sdrOutputPixelFormat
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
