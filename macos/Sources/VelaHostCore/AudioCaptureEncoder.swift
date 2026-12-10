import AudioToolbox
import CoreMedia
import Foundation

/// Wire codec identifiers matching `core/vela-protocol` `AudioCodec`.
public enum VelaAudioCodec: UInt8, Sendable, Equatable {
    case opus = 1
    case pcm16 = 2
}

/// Callback invoked for each encoded 20ms audio packet ready for QUIC uni-stream delivery.
public typealias EncodedAudioHandler = @Sendable (
    _ seq: UInt32,
    _ ptsUs: UInt64,
    _ sampleRate: UInt32,
    _ channels: UInt8,
    _ codec: UInt8,
    _ data: Data
) -> Void

/// Native macOS 48kHz stereo system audio encoder using Apple's built-in `AudioToolbox`
/// (`AudioConverterNew` -> `kAudioFormatOpus`, ~96 kbps, 20ms / 960-frame packets) with
/// automatic zero-dependency fallback to interleaved 16-bit PCM (`codec = 2`) if Opus
/// converter creation or encoding is unavailable on the current runtime.
public final class AudioCaptureEncoder: @unchecked Sendable {
    public static let targetSampleRate: UInt32 = 48_000
    public static let targetChannels: UInt8 = 2
    public static let framesPerPacket: Int = 960 // 20 ms at 48 kHz
    public static let targetBitrateBps: UInt32 = 96_000
    /// Silence gap / clock discontinuity threshold (250ms) triggering PTS re-anchor & ring reset.
    /// Avoids false AudioConverter resets on normal 40-100ms ScreenCaptureKit delivery jitter.
    public static let silenceGapResetThresholdUs: UInt64 = 250_000

    /// Sentinel OSStatus returned from the AudioConverter input callback when the current
    /// 960-frame chunk has already been handed off and no more samples are queued yet
    /// (prevents AudioConverter from interpreting 0 packets as end-of-stream flush).
    private static let statusNoMoreDataNow: OSStatus = 0x5645_4C41 // 'VELA'
    private static let floatsPerPacket: Int = framesPerPacket * Int(targetChannels) // 1920 floats
    private static let packetDurationUs: UInt64 = 20_000

    private let lock = NSLock()
    private let onEncoded: EncodedAudioHandler
    private let preferOpus: Bool

    private var converter: AudioConverterRef?
    private var maxOutputPacketSize: Int = 4096
    private var activeCodec: VelaAudioCodec = .pcm16

    // Reusable ring buffer and scratch buffers (eliminates per-20ms heap allocations).
    private var ringBuffer: [Float]
    private var ringReadIndex: Int = 0
    private var ringCount: Int = 0
    private var packetScratch: [Float]
    private var opusOutputScratch: [UInt8]
    private var interleavedScratch: [Float] = []
    private var ablScratch: UnsafeMutableRawPointer?
    private var ablScratchCapacity: Int = 0

    private var pendingBasePtsUs: UInt64?
    private var nextSeq: UInt32 = 0

    /// Currently active audio codec (`.opus` when Apple AudioToolbox Opus encoder initialized, else `.pcm16`).
    public var codec: VelaAudioCodec {
        lock.withLock { activeCodec }
    }

    public init(preferOpus: Bool = true, onEncoded: @escaping EncodedAudioHandler) {
        self.preferOpus = preferOpus
        self.onEncoded = onEncoded
        self.ringBuffer = [Float](repeating: 0, count: Self.floatsPerPacket * 8)
        self.packetScratch = [Float](repeating: 0, count: Self.floatsPerPacket)
        self.opusOutputScratch = [UInt8](repeating: 0, count: 4096)
        self.interleavedScratch.reserveCapacity(Self.floatsPerPacket * 4)
        configureConverterLocked()
        if opusOutputScratch.count < max(1024, maxOutputPacketSize) {
            opusOutputScratch = [UInt8](repeating: 0, count: max(1024, maxOutputPacketSize))
        }
    }

    deinit {
        if let conv = converter {
            AudioConverterDispose(conv)
        }
        if let abl = ablScratch {
            abl.deallocate()
        }
    }

    /// Resets accumulated PCM frames and AudioConverter state cleanly (e.g. on capture restart).
    public func reset() {
        lock.withLock {
            ringReadIndex = 0
            ringCount = 0
            pendingBasePtsUs = nil
            if let conv = converter {
                AudioConverterReset(conv)
            }
        }
    }

    /// Consumes a `CMSampleBuffer` from `ScreenCaptureKit` (`SCStreamOutputType.audio`),
    /// handling both interleaved and non-interleaved Float32 / Int16 PCM cleanly with reusable buffers.
    public func process(sampleBuffer: CMSampleBuffer) {
        guard CMSampleBufferIsValid(sampleBuffer),
              CMSampleBufferDataIsReady(sampleBuffer),
              let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(formatDesc)
        else { return }

        let asbd = asbdPtr.pointee
        guard asbd.mFormatID == kAudioFormatLinearPCM else { return }

        let numSamples = CMSampleBufferGetNumSamples(sampleBuffer)
        guard numSamples > 0 else { return }

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsSec = CMTimeGetSeconds(pts)
        let ptsUs: UInt64 = (ptsSec.isFinite && ptsSec > 0) ? UInt64((ptsSec * 1_000_000.0).rounded()) : 0

        // Query exact AudioBufferList size needed (non-interleaved stereo requires 2 AudioBuffers).
        var bufferListSizeNeeded = 0
        let sizeStatus = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: &bufferListSizeNeeded,
            bufferListOut: nil,
            bufferListSize: 0,
            blockBufferAllocator: nil,
            blockBufferMemoryAllocator: nil,
            flags: 0,
            blockBufferOut: nil
        )
        guard (sizeStatus == noErr || sizeStatus == kCMSampleBufferError_BufferHasNoSampleSizes),
              bufferListSizeNeeded >= MemoryLayout<AudioBufferList>.size
        else { return }

        var emitted: [(seq: UInt32, ptsUs: UInt64, codec: UInt8, data: Data)] = []

        lock.withLock {
            if ablScratchCapacity < bufferListSizeNeeded {
                ablScratch?.deallocate()
                let newCap = max(bufferListSizeNeeded, 256)
                ablScratch = UnsafeMutableRawPointer.allocate(
                    byteCount: newCap,
                    alignment: MemoryLayout<AudioBufferList>.alignment
                )
                ablScratchCapacity = newCap
            }
            guard let rawABL = ablScratch else { return }
            let ablPtr = rawABL.assumingMemoryBound(to: AudioBufferList.self)

            var retainedBlockBuffer: CMBlockBuffer?
            let fillStatus = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
                sampleBuffer,
                bufferListSizeNeededOut: nil,
                bufferListOut: ablPtr,
                bufferListSize: bufferListSizeNeeded,
                blockBufferAllocator: kCFAllocatorDefault,
                blockBufferMemoryAllocator: kCFAllocatorDefault,
                flags: UInt32(kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment),
                blockBufferOut: &retainedBlockBuffer
            )
            guard fillStatus == noErr else { return }
            _ = retainedBlockBuffer // Keep CMBlockBuffer alive until copy finishes.

            let buffers = UnsafeMutableAudioBufferListPointer(ablPtr)
            guard !buffers.isEmpty else { return }

            let isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0
            let isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
            let channelCount = max(1, Int(asbd.mChannelsPerFrame))

            interleavedScratch.removeAll(keepingCapacity: true)
            if interleavedScratch.capacity < numSamples * 2 {
                interleavedScratch.reserveCapacity(numSamples * 2)
            }

            if isFloat && asbd.mBitsPerChannel == 32 {
                if isNonInterleaved {
                    let leftBuf = buffers[0]
                    guard let leftRaw = leftBuf.mData else { return }
                    let leftCount = min(numSamples, Int(leftBuf.mDataByteSize) / MemoryLayout<Float>.size)
                    let leftPtr = leftRaw.assumingMemoryBound(to: Float.self)

                    if buffers.count >= 2, let rightRaw = buffers[1].mData {
                        let rightCount = min(leftCount, Int(buffers[1].mDataByteSize) / MemoryLayout<Float>.size)
                        let rightPtr = rightRaw.assumingMemoryBound(to: Float.self)
                        for i in 0..<rightCount {
                            interleavedScratch.append(leftPtr[i])
                            interleavedScratch.append(rightPtr[i])
                        }
                    } else {
                        for i in 0..<leftCount {
                            let s = leftPtr[i]
                            interleavedScratch.append(s)
                            interleavedScratch.append(s)
                        }
                    }
                } else {
                    let buf = buffers[0]
                    guard let raw = buf.mData else { return }
                    let totalFloats = Int(buf.mDataByteSize) / MemoryLayout<Float>.size
                    let frameCount = min(numSamples, totalFloats / channelCount)
                    let ptr = raw.assumingMemoryBound(to: Float.self)
                    if channelCount == 2 {
                        interleavedScratch.append(contentsOf: UnsafeBufferPointer(start: ptr, count: frameCount * 2))
                    } else if channelCount == 1 {
                        for i in 0..<frameCount {
                            let s = ptr[i]
                            interleavedScratch.append(s)
                            interleavedScratch.append(s)
                        }
                    } else {
                        for i in 0..<frameCount {
                            let base = i * channelCount
                            interleavedScratch.append(ptr[base])
                            interleavedScratch.append(ptr[base + 1])
                        }
                    }
                }
            } else if !isFloat && asbd.mBitsPerChannel == 16 {
                let scale: Float = 1.0 / 32768.0
                if isNonInterleaved {
                    let leftBuf = buffers[0]
                    guard let leftRaw = leftBuf.mData else { return }
                    let leftCount = min(numSamples, Int(leftBuf.mDataByteSize) / MemoryLayout<Int16>.size)
                    let leftPtr = leftRaw.assumingMemoryBound(to: Int16.self)

                    if buffers.count >= 2, let rightRaw = buffers[1].mData {
                        let rightCount = min(leftCount, Int(buffers[1].mDataByteSize) / MemoryLayout<Int16>.size)
                        let rightPtr = rightRaw.assumingMemoryBound(to: Int16.self)
                        for i in 0..<rightCount {
                            interleavedScratch.append(Float(leftPtr[i]) * scale)
                            interleavedScratch.append(Float(rightPtr[i]) * scale)
                        }
                    } else {
                        for i in 0..<leftCount {
                            let s = Float(leftPtr[i]) * scale
                            interleavedScratch.append(s)
                            interleavedScratch.append(s)
                        }
                    }
                } else {
                    let buf = buffers[0]
                    guard let raw = buf.mData else { return }
                    let totalInt16 = Int(buf.mDataByteSize) / MemoryLayout<Int16>.size
                    let frameCount = min(numSamples, totalInt16 / channelCount)
                    let ptr = raw.assumingMemoryBound(to: Int16.self)
                    if channelCount == 1 {
                        for i in 0..<frameCount {
                            let s = Float(ptr[i]) * scale
                            interleavedScratch.append(s)
                            interleavedScratch.append(s)
                        }
                    } else {
                        for i in 0..<frameCount {
                            let base = i * channelCount
                            interleavedScratch.append(Float(ptr[base]) * scale)
                            interleavedScratch.append(Float(ptr[base + 1]) * scale)
                        }
                    }
                }
            } else {
                return
            }

            let count = (interleavedScratch.count / 2) * 2
            guard count > 0 else { return }
            interleavedScratch.withUnsafeBufferPointer { buf in
                guard let base = buf.baseAddress else { return }
                emitted = ingestInterleavedLocked(ptr: base, floatCount: count, ptsUs: ptsUs)
            }
        }

        for pkt in emitted {
            onEncoded(pkt.seq, pkt.ptsUs, Self.targetSampleRate, Self.targetChannels, pkt.codec, pkt.data)
        }
    }

    /// Feeds interleaved 48kHz stereo Float32 samples (`[L0, R0, L1, R1, ...]`), anchoring packet PTS
    /// to the incoming sample clock (resetting on >40ms silence gaps) and emitting exact 960-frame (20ms) packets.
    public func processInterleavedFloat32(samples: [Float], ptsUs: UInt64) {
        let usableFloats = (samples.count / 2) * 2
        guard usableFloats > 0 else { return }

        let emitted: [(seq: UInt32, ptsUs: UInt64, codec: UInt8, data: Data)] = lock.withLock {
            samples.withUnsafeBufferPointer { buf in
                guard let base = buf.baseAddress else { return [] }
                return ingestInterleavedLocked(ptr: base, floatCount: usableFloats, ptsUs: ptsUs)
            }
        }

        for pkt in emitted {
            onEncoded(pkt.seq, pkt.ptsUs, Self.targetSampleRate, Self.targetChannels, pkt.codec, pkt.data)
        }
    }

    private func ensureRingCapacityLocked(additional: Int) {
        let needed = ringCount + additional
        guard needed > ringBuffer.count else { return }
        var newCap = max(ringBuffer.count * 2, needed)
        newCap = max(newCap, Self.floatsPerPacket * 8)
        var grown = [Float](repeating: 0, count: newCap)
        if ringCount > 0 {
            let firstSpan = min(ringCount, ringBuffer.count - ringReadIndex)
            for i in 0..<firstSpan {
                grown[i] = ringBuffer[ringReadIndex + i]
            }
            let secondSpan = ringCount - firstSpan
            for i in 0..<secondSpan {
                grown[firstSpan + i] = ringBuffer[i]
            }
        }
        ringBuffer = grown
        ringReadIndex = 0
    }

    private func appendToRingLocked(ptr: UnsafePointer<Float>, count: Int) {
        ensureRingCapacityLocked(additional: count)
        let cap = ringBuffer.count
        let writeIndex = (ringReadIndex + ringCount) % cap
        let firstSpan = min(count, cap - writeIndex)
        for i in 0..<firstSpan {
            ringBuffer[writeIndex + i] = ptr[i]
        }
        let secondSpan = count - firstSpan
        for i in 0..<secondSpan {
            ringBuffer[i] = ptr[firstSpan + i]
        }
        ringCount += count
    }

    private func popPacketIntoScratchLocked() {
        let cap = ringBuffer.count
        let count = Self.floatsPerPacket
        let firstSpan = min(count, cap - ringReadIndex)
        for i in 0..<firstSpan {
            packetScratch[i] = ringBuffer[ringReadIndex + i]
        }
        let secondSpan = count - firstSpan
        for i in 0..<secondSpan {
            packetScratch[firstSpan + i] = ringBuffer[i]
        }
        ringReadIndex = (ringReadIndex + count) % cap
        ringCount -= count
        if ringCount == 0 {
            ringReadIndex = 0
        }
    }

    private func ingestInterleavedLocked(
        ptr: UnsafePointer<Float>,
        floatCount: Int,
        ptsUs: UInt64
    ) -> [(seq: UInt32, ptsUs: UInt64, codec: UInt8, data: Data)] {
        let bufferedFrames = UInt64(ringCount / Int(Self.targetChannels))
        let bufferedDurationUs = (bufferedFrames * 1_000_000) / UInt64(Self.targetSampleRate)

        if let basePts = pendingBasePtsUs {
            let expectedIncomingPtsUs = basePts &+ bufferedDurationUs
            let gapUs = ptsUs >= expectedIncomingPtsUs
                ? (ptsUs - expectedIncomingPtsUs)
                : (expectedIncomingPtsUs - ptsUs)
            if gapUs > Self.silenceGapResetThresholdUs {
                // >40ms silence gap or clock discontinuity: discard stale buffered remainder,
                // reset AudioConverter state, and re-anchor cleanly to the incoming sample clock.
                ringReadIndex = 0
                ringCount = 0
                if let conv = converter {
                    AudioConverterReset(conv)
                }
                pendingBasePtsUs = ptsUs
            } else {
                // Continuous stream: smoothly anchor base PTS to the live sample clock so rounding never drifts.
                pendingBasePtsUs = ptsUs >= bufferedDurationUs ? (ptsUs - bufferedDurationUs) : ptsUs
            }
        } else {
            pendingBasePtsUs = ptsUs
        }

        appendToRingLocked(ptr: ptr, count: floatCount)

        var emitted: [(seq: UInt32, ptsUs: UInt64, codec: UInt8, data: Data)] = []
        while ringCount >= Self.floatsPerPacket {
            popPacketIntoScratchLocked()

            let packetPts = pendingBasePtsUs ?? ptsUs
            pendingBasePtsUs = packetPts &+ Self.packetDurationUs

            if let encoded = encodePacketScratchLocked() {
                nextSeq &+= 1
                emitted.append((nextSeq, packetPts, encoded.codec.rawValue, encoded.data))
            }
        }

        if ringCount == 0 {
            // Keep pendingBasePtsUs anchored to next expected sample timestamp so a silence gap
            // on the subsequent buffer is still detected accurately even when ring emptied on exact boundary.
        }
        return emitted
    }

    // MARK: - Private AudioToolbox Opus / PCM16 Encoder

    private func configureConverterLocked() {
        if let existing = converter {
            AudioConverterDispose(existing)
            converter = nil
        }

        guard preferOpus else {
            activeCodec = .pcm16
            return
        }

        var inDesc = AudioStreamBasicDescription(
            mSampleRate: Float64(Self.targetSampleRate),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 8,
            mFramesPerPacket: 1,
            mBytesPerFrame: 8,
            mChannelsPerFrame: UInt32(Self.targetChannels),
            mBitsPerChannel: 32,
            mReserved: 0
        )

        var outDesc = AudioStreamBasicDescription(
            mSampleRate: Float64(Self.targetSampleRate),
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: UInt32(Self.framesPerPacket),
            mBytesPerFrame: 0,
            mChannelsPerFrame: UInt32(Self.targetChannels),
            mBitsPerChannel: 0,
            mReserved: 0
        )

        var convOut: AudioConverterRef?
        let status = AudioConverterNew(&inDesc, &outDesc, &convOut)
        guard status == noErr, let conv = convOut else {
            print("[vela-audio] AudioConverterNew(kAudioFormatOpus) unavailable (status=\(status)); falling back to PCM16")
            activeCodec = .pcm16
            return
        }

        var bitrate: UInt32 = Self.targetBitrateBps
        _ = AudioConverterSetProperty(
            conv,
            kAudioConverterEncodeBitRate,
            UInt32(MemoryLayout<UInt32>.size),
            &bitrate
        )

        var maxPktSize: UInt32 = 0
        var propSize = UInt32(MemoryLayout<UInt32>.size)
        if AudioConverterGetProperty(conv, kAudioConverterPropertyMaximumOutputPacketSize, &propSize, &maxPktSize) == noErr,
           maxPktSize > 0 {
            self.maxOutputPacketSize = Int(maxPktSize)
        } else {
            self.maxOutputPacketSize = 4096
        }

        self.converter = conv
        self.activeCodec = .opus
    }

    private func encodePacketScratchLocked() -> (codec: VelaAudioCodec, data: Data)? {
        if activeCodec == .opus, let conv = converter {
            let requiredOut = max(1024, maxOutputPacketSize)
            if opusOutputScratch.count < requiredOut {
                opusOutputScratch = [UInt8](repeating: 0, count: requiredOut)
            }
            var ioOutputPackets: UInt32 = 1
            var outPacketDesc = AudioStreamPacketDescription()

            let encodeStatus: OSStatus = packetScratch.withUnsafeBytes { inputRawBuf in
                guard let inputBase = inputRawBuf.baseAddress else { return -1 }
                var ctx = OpusInputContext(
                    data: UnsafeMutableRawPointer(mutating: inputBase),
                    byteSize: UInt32(inputRawBuf.count),
                    frameCount: UInt32(Self.framesPerPacket),
                    channels: UInt32(Self.targetChannels),
                    consumed: false
                )

                return opusOutputScratch.withUnsafeMutableBytes { outRawBuf in
                    var outABL = AudioBufferList(
                        mNumberBuffers: 1,
                        mBuffers: AudioBuffer(
                            mNumberChannels: UInt32(Self.targetChannels),
                            mDataByteSize: UInt32(outRawBuf.count),
                            mData: outRawBuf.baseAddress
                        )
                    )
                    return AudioConverterFillComplexBuffer(
                        conv,
                        opusConverterInputProc,
                        &ctx,
                        &ioOutputPackets,
                        &outABL,
                        &outPacketDesc
                    )
                }
            }

            if encodeStatus == noErr || encodeStatus == Self.statusNoMoreDataNow {
                let producedLen = Int(outPacketDesc.mDataByteSize)
                if ioOutputPackets > 0 && producedLen > 0 && producedLen <= opusOutputScratch.count {
                    return (.opus, Data(opusOutputScratch[0..<producedLen]))
                }
                // Initial Opus lookahead buffering may consume 1 chunk before emitting the first packet.
                if encodeStatus == Self.statusNoMoreDataNow {
                    return nil
                }
            }

            // Unexpected AudioConverter failure: gracefully downgrade to PCM16 so audio never drops silently.
            print("[vela-audio] Opus AudioConverterFillComplexBuffer failed (status=\(encodeStatus)); switching to PCM16 fallback")
            AudioConverterDispose(conv)
            self.converter = nil
            self.activeCodec = .pcm16
        }

        return (.pcm16, Self.encodePCM16LittleEndian(packetScratch))
    }

    /// Converts interleaved Float32 samples `[-1.0, 1.0]` into packed little-endian Int16 PCM bytes.
    public static func encodePCM16LittleEndian(_ interleaved: [Float]) -> Data {
        var out = Data(capacity: interleaved.count * 2)
        for sample in interleaved {
            let clamped = max(-1.0, min(1.0, sample))
            let scaled = clamped < 0 ? clamped * 32768.0 : clamped * 32767.0
            var le = Int16(scaled.rounded()).littleEndian
            withUnsafeBytes(of: &le) { out.append(contentsOf: $0) }
        }
        return out
    }
}

private struct OpusInputContext {
    var data: UnsafeMutableRawPointer
    var byteSize: UInt32
    var frameCount: UInt32
    var channels: UInt32
    var consumed: Bool
}

private func opusConverterInputProc(
    _ inAudioConverter: AudioConverterRef,
    _ ioNumberDataPackets: UnsafeMutablePointer<UInt32>,
    _ ioData: UnsafeMutablePointer<AudioBufferList>,
    _ outDataPacketDescription: UnsafeMutablePointer<UnsafeMutablePointer<AudioStreamPacketDescription>?>?,
    _ inUserData: UnsafeMutableRawPointer?
) -> OSStatus {
    guard let inUserData else {
        ioNumberDataPackets.pointee = 0
        return -50
    }
    let ctx = inUserData.assumingMemoryBound(to: OpusInputContext.self)
    if ctx.pointee.consumed {
        ioNumberDataPackets.pointee = 0
        ioData.pointee.mBuffers.mData = nil
        ioData.pointee.mBuffers.mDataByteSize = 0
        return 0x5645_4C41 // 'VELA' - no more data in this chunk (do not flush/EOF)
    }
    ctx.pointee.consumed = true
    ioNumberDataPackets.pointee = ctx.pointee.frameCount
    ioData.pointee.mNumberBuffers = 1
    ioData.pointee.mBuffers.mNumberChannels = ctx.pointee.channels
    ioData.pointee.mBuffers.mDataByteSize = ctx.pointee.byteSize
    ioData.pointee.mBuffers.mData = ctx.pointee.data
    return noErr
}
