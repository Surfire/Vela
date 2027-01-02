import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import IOSurface
import os
import VideoToolbox

/// Resolved SMPTE ST 2086 Mastering Display Colour Volume (24B) and CTA-861.3 Content Light Level
/// Info (4B) payloads for `CMVideoFormatDescription` HDR10 static metadata attachment.
public struct VelaHdr10StaticMetadata: Sendable, Equatable, Hashable {
    /// 24-byte big-endian SMPTE ST 2086 `mastering_display_colour_volume` (`mdcv`).
    public let masteringDisplayColorVolume: Data
    /// 4-byte big-endian CTA-861.3 `content_light_level_info` (`clli`).
    public let contentLightLevelInfo: Data

    public init(masteringDisplayColorVolume: Data, contentLightLevelInfo: Data) {
        self.masteringDisplayColorVolume = masteringDisplayColorVolume
        self.contentLightLevelInfo = contentLightLevelInfo
    }

    /// Standard Display P3 1000 / 0.005 nits + MaxCLL 1000 / MaxFALL 400 nits fallback used when
    /// an HDR10 PQ stream omits HEVC Prefix SEI 137 or 144.
    public static let defaultDisplayP3_1000Nits = VelaHdr10StaticMetadata(
        masteringDisplayColorVolume: Data([
            // Green (0.265, 0.690) -> 13250, 34500
            0x33, 0xC2, 0x86, 0xC4,
            // Blue (0.150, 0.060) -> 7500, 3000
            0x1D, 0x4C, 0x0B, 0xB8,
            // Red (0.680, 0.320) -> 34000, 16000
            0x84, 0xD0, 0x3E, 0x80,
            // White D65 (0.3127, 0.3290) -> 15635, 16450
            0x3D, 0x13, 0x40, 0x42,
            // Max luminance 1000.0 nits -> 10_000_000 (0.0001 cd/m^2 units)
            0x00, 0x98, 0x96, 0x80,
            // Min luminance 0.005 nits -> 50 (0.0001 cd/m^2 units)
            0x00, 0x00, 0x00, 0x32,
        ]),
        contentLightLevelInfo: Data([
            // MaxCLL 1000 nits, MaxFALL 400 nits
            0x03, 0xE8, 0x01, 0x90,
        ])
    )
}

/// Optional HEVC Prefix SEI HDR10 payloads extracted from an incoming Annex-B IDR frame.
public struct VelaParsedHevcHdrSei: Sendable, Equatable, Hashable {
    public var masteringDisplayColorVolume: Data?
    public var contentLightLevelInfo: Data?

    public init(
        masteringDisplayColorVolume: Data? = nil,
        contentLightLevelInfo: Data? = nil
    ) {
        self.masteringDisplayColorVolume = masteringDisplayColorVolume
        self.contentLightLevelInfo = contentLightLevelInfo
    }

    public var isEmpty: Bool {
        masteringDisplayColorVolume == nil && contentLightLevelInfo == nil
    }

    public mutating func merge(_ other: VelaParsedHevcHdrSei) {
        if let mdcv = other.masteringDisplayColorVolume {
            masteringDisplayColorVolume = mdcv
        }
        if let clli = other.contentLightLevelInfo {
            contentLightLevelInfo = clli
        }
    }

    /// Resolves parsed payloads with Display P3 1000/0.005 nits + 1000/400 nits fallback for any
    /// missing SEI payload.
    public func resolvedWithFallback() -> VelaHdr10StaticMetadata {
        let fallback = VelaHdr10StaticMetadata.defaultDisplayP3_1000Nits
        return VelaHdr10StaticMetadata(
            masteringDisplayColorVolume: masteringDisplayColorVolume ?? fallback.masteringDisplayColorVolume,
            contentLightLevelInfo: contentLightLevelInfo ?? fallback.contentLightLevelInfo
        )
    }
}

/// Pure-Swift ITU-T H.265 HEVC Prefix SEI (`NAL type 39`) parser with RBSP emulation-prevention
/// unescaping (`0x00 0x00 0x03`) extracting `payloadType = 137` (Mastering Display Colour Volume,
/// 24 bytes) and `payloadType = 144` (Content Light Level Info, 4 bytes).
public enum VelaHevcHdrSeiParser {
    public static let hevcPrefixSeiNalType: UInt8 = 39
    public static let payloadTypeMasteringDisplayColorVolume: Int = 137
    public static let payloadTypeContentLightLevelInfo: Int = 144
    public static let masteringDisplayByteLength: Int = 24
    public static let contentLightLevelByteLength: Int = 4

    /// Removes H.265 emulation-prevention `0x03` bytes immediately following `0x00 0x00`.
    public static func unescapeRbsp(_ bytes: UnsafeBufferPointer<UInt8>) -> [UInt8] {
        guard !bytes.isEmpty else { return [] }
        var out: [UInt8] = []
        out.reserveCapacity(bytes.count)
        var zeroCount = 0
        for byte in bytes {
            if zeroCount == 2 && byte == 0x03 {
                zeroCount = 0
                continue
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

    /// Removes H.265 emulation-prevention `0x03` bytes from a `Data` buffer.
    public static func unescapeRbsp(_ data: Data) -> [UInt8] {
        data.withUnsafeBytes { raw in
            unescapeRbsp(raw.bindMemory(to: UInt8.self))
        }
    }

    /// Parses a single HEVC Prefix SEI NAL unit (starting at its 2-byte HEVC NAL header, excluding
    /// Annex-B start code) and extracts SEI payload types 137 and 144 if present.
    public static func parsePrefixSeiNal(_ nalBytes: UnsafeBufferPointer<UInt8>) -> VelaParsedHevcHdrSei {
        guard nalBytes.count > 2, let base = nalBytes.baseAddress else {
            return VelaParsedHevcHdrSei()
        }
        let nalType = (base[0] >> 1) & 0x3F
        guard nalType == hevcPrefixSeiNalType else {
            return VelaParsedHevcHdrSei()
        }
        let payloadSlice = UnsafeBufferPointer(start: base.advanced(by: 2), count: nalBytes.count - 2)
        let rbsp = unescapeRbsp(payloadSlice)
        return parseSeiRbsp(rbsp)
    }

    /// Scans an Annex-B HEVC frame for all Prefix SEI (`NAL type 39`) units and merges any parsed
    /// SEI 137 and 144 payloads.
    public static func parseHdr10SeiFromAnnexB(_ annexB: UnsafeBufferPointer<UInt8>) -> VelaParsedHevcHdrSei {
        let count = annexB.count
        guard count >= 6, let base = annexB.baseAddress else {
            return VelaParsedHevcHdrSei()
        }
        var result = VelaParsedHevcHdrSei()
        var i = 0
        var nalStart = -1

        func inspectNal(_ start: Int, _ end: Int) {
            let len = end - start
            guard len > 2 else { return }
            let nalType = (base[start] >> 1) & 0x3F
            guard nalType == hevcPrefixSeiNalType else { return }
            let slice = UnsafeBufferPointer(start: base.advanced(by: start), count: len)
            result.merge(parsePrefixSeiNal(slice))
        }

        while i < count {
            if base[i] != 0 {
                i += 1
                continue
            }
            let is4Byte = (i + 3 < count) && base[i + 1] == 0 && base[i + 2] == 0 && base[i + 3] == 1
            let is3Byte = !is4Byte && (i + 2 < count) && base[i + 1] == 0 && base[i + 2] == 1
            if is4Byte || is3Byte {
                if nalStart >= 0 && i > nalStart {
                    inspectNal(nalStart, i)
                }
                i += is4Byte ? 4 : 3
                nalStart = i
            } else {
                i += 1
            }
        }
        if nalStart >= 0 && nalStart < count {
            inspectNal(nalStart, count)
        }
        return result
    }

    /// Convenience `Data` overload for parsing HDR10 Prefix SEI payloads from an Annex-B frame.
    public static func parseHdr10SeiFromAnnexB(_ annexB: Data) -> VelaParsedHevcHdrSei {
        annexB.withUnsafeBytes { raw in
            parseHdr10SeiFromAnnexB(raw.bindMemory(to: UInt8.self))
        }
    }

    private static func parseSeiRbsp(_ rbsp: [UInt8]) -> VelaParsedHevcHdrSei {
        var result = VelaParsedHevcHdrSei()
        var idx = 0
        let count = rbsp.count

        while idx < count {
            // Stop cleanly on `rbsp_trailing_bits` (`0x80` followed by zero padding).
            if rbsp[idx] == 0x80 {
                var allTrailingZero = true
                if idx + 1 < count {
                    for k in (idx + 1)..<count where rbsp[k] != 0 {
                        allTrailingZero = false
                        break
                    }
                }
                if allTrailingZero {
                    break
                }
            }

            var payloadType = 0
            while idx < count && rbsp[idx] == 0xFF {
                payloadType += 255
                idx += 1
            }
            guard idx < count else { break }
            payloadType += Int(rbsp[idx])
            idx += 1

            var payloadSize = 0
            while idx < count && rbsp[idx] == 0xFF {
                payloadSize += 255
                idx += 1
            }
            guard idx < count else { break }
            payloadSize += Int(rbsp[idx])
            idx += 1

            guard payloadSize >= 0, idx + payloadSize <= count else { break }
            if payloadType == payloadTypeMasteringDisplayColorVolume
                && payloadSize == masteringDisplayByteLength {
                result.masteringDisplayColorVolume = Data(rbsp[idx..<(idx + payloadSize)])
            } else if payloadType == payloadTypeContentLightLevelInfo
                && payloadSize == contentLightLevelByteLength {
                result.contentLightLevelInfo = Data(rbsp[idx..<(idx + payloadSize)])
            }
            idx += payloadSize
        }

        return result
    }
}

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
    /// Latest HDR10 Prefix SEI (137/144) parsed from the most recent HEVC keyframe, or `nil` when
    /// absent (cleared on reset / codec switch / SDR keyframes without SEI).
    public private(set) var latestParsedHdrSei: VelaParsedHevcHdrSei?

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
        latestParsedHdrSei = nil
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
        var keyframeHdrSei = VelaParsedHevcHdrSei()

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
                case VelaHevcHdrSeiParser.hevcPrefixSeiNalType:
                    if header.isKeyframe {
                        let seiSlice = UnsafeBufferPointer(
                            start: base.advanced(by: range.lowerBound),
                            count: range.count
                        )
                        keyframeHdrSei.merge(VelaHevcHdrSeiParser.parsePrefixSeiNal(seiSlice))
                    }
                    reusableVclRanges.append(range)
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
        if header.isKeyframe {
            if header.codec == .hevc && !keyframeHdrSei.isEmpty {
                latestParsedHdrSei = keyframeHdrSei
            } else {
                latestParsedHdrSei = nil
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
