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

    /// Sentinel OSStatus returned from the AudioConverter input callback when the current
    /// 960-frame chunk has already been handed off and no more samples are queued yet
    /// (prevents AudioConverter from interpreting 0 packets as end-of-stream flush).
    private static let statusNoMoreDataNow: OSStatus = 0x5645_4C41 // 'VELA'

    private let lock = NSLock()
    private let onEncoded: EncodedAudioHandler
    private let preferOpus: Bool

    private var converter: AudioConverterRef?
    private var maxOutputPacketSize: Int = 4096
    private var activeCodec: VelaAudioCodec = .pcm16
    private var pendingInterleaved: [Float] = []
    private var pendingBasePtsUs: UInt64?
    private var nextSeq: UInt32 = 0

    /// Currently active audio codec (`.opus` when Apple AudioToolbox Opus encoder initialized, else `.pcm16`).
    public var codec: VelaAudioCodec {
        lock.withLock { activeCodec }
    }

    public init(preferOpus: Bool = true, onEncoded: @escaping EncodedAudioHandler) {
        self.preferOpus = preferOpus
        self.onEncoded = onEncoded
        self.pendingInterleaved.reserveCapacity(Self.framesPerPacket * Int(Self.targetChannels) * 4)
        configureConverterLocked()
    }

    deinit {
        if let conv = converter {
            AudioConverterDispose(conv)
        }
    }

    /// Resets accumulated PCM frames and AudioConverter state cleanly (e.g. on capture restart).
    public func reset() {
        lock.withLock {
            pendingInterleaved.removeAll(keepingCapacity: true)
            pendingBasePtsUs = nil
            if let conv = converter {
                AudioConverterReset(conv)
            }
        }
    }

    /// Consumes a `CMSampleBuffer` from `ScreenCaptureKit` (`SCStreamOutputType.audio`),
    /// handling both interleaved and non-interleaved Float32 / Int16 PCM cleanly.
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
        let ptsUs: UInt64 = (ptsSec.isFinite && ptsSec > 0) ? UInt64(ptsSec * 1_000_000.0) : 0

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

        let rawABL = UnsafeMutableRawPointer.allocate(
            byteCount: bufferListSizeNeeded,
            alignment: MemoryLayout<AudioBufferList>.alignment
        )
        defer { rawABL.deallocate() }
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

        var interleaved = [Float]()
        interleaved.reserveCapacity(numSamples * 2)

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
                        interleaved.append(leftPtr[i])
                        interleaved.append(rightPtr[i])
                    }
                } else {
                    // Mono non-interleaved -> duplicate to stereo
                    for i in 0..<leftCount {
                        let s = leftPtr[i]
                        interleaved.append(s)
                        interleaved.append(s)
                    }
                }
            } else {
                let buf = buffers[0]
                guard let raw = buf.mData else { return }
                let totalFloats = Int(buf.mDataByteSize) / MemoryLayout<Float>.size
                let frameCount = min(numSamples, totalFloats / channelCount)
                let ptr = raw.assumingMemoryBound(to: Float.self)
                if channelCount == 2 {
                    interleaved.append(contentsOf: UnsafeBufferPointer(start: ptr, count: frameCount * 2))
                } else if channelCount == 1 {
                    for i in 0..<frameCount {
                        let s = ptr[i]
                        interleaved.append(s)
                        interleaved.append(s)
                    }
                } else {
                    for i in 0..<frameCount {
                        let base = i * channelCount
                        interleaved.append(ptr[base])
                        interleaved.append(ptr[base + 1])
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
                        interleaved.append(Float(leftPtr[i]) * scale)
                        interleaved.append(Float(rightPtr[i]) * scale)
                    }
                } else {
                    for i in 0..<leftCount {
                        let s = Float(leftPtr[i]) * scale
                        interleaved.append(s)
                        interleaved.append(s)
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
                        interleaved.append(s)
                        interleaved.append(s)
                    }
                } else {
                    for i in 0..<frameCount {
                        let base = i * channelCount
                        interleaved.append(Float(ptr[base]) * scale)
                        interleaved.append(Float(ptr[base + 1]) * scale)
                    }
                }
            }
        } else {
            return
        }

        if !interleaved.isEmpty {
            processInterleavedFloat32(samples: interleaved, ptsUs: ptsUs)
        }
    }

    /// Feeds interleaved 48kHz stereo Float32 samples (`[L0, R0, L1, R1, ...]`), accumulating
    /// exact 960-frame (20ms) packets and invoking `onEncoded` for every produced packet.
    public func processInterleavedFloat32(samples: [Float], ptsUs: UInt64) {
        let usableFloats = (samples.count / 2) * 2
        guard usableFloats > 0 else { return }

        var emitted: [(seq: UInt32, ptsUs: UInt64, codec: UInt8, data: Data)] = []

        lock.withLock {
            if pendingInterleaved.isEmpty {
                pendingBasePtsUs = ptsUs
            }
            if usableFloats == samples.count {
                pendingInterleaved.append(contentsOf: samples)
            } else {
                pendingInterleaved.append(contentsOf: samples[..<usableFloats])
            }

            let floatsPerPacket = Self.framesPerPacket * Int(Self.targetChannels) // 1920 floats
            let packetDurationUs: UInt64 = 20_000

            while pendingInterleaved.count >= floatsPerPacket {
                let chunk = Array(pendingInterleaved[0..<floatsPerPacket])
                pendingInterleaved.removeFirst(floatsPerPacket)

                let packetPts = pendingBasePtsUs ?? ptsUs
                pendingBasePtsUs = packetPts &+ packetDurationUs

                if let encoded = encodePacketLocked(interleavedChunk: chunk) {
                    nextSeq &+= 1
                    emitted.append((nextSeq, packetPts, encoded.codec.rawValue, encoded.data))
                }
            }

            if pendingInterleaved.isEmpty {
                pendingBasePtsUs = nil
            }
        }

        for pkt in emitted {
            onEncoded(pkt.seq, pkt.ptsUs, Self.targetSampleRate, Self.targetChannels, pkt.codec, pkt.data)
        }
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

    private func encodePacketLocked(interleavedChunk: [Float]) -> (codec: VelaAudioCodec, data: Data)? {
        if activeCodec == .opus, let conv = converter {
            var outputBytes = [UInt8](repeating: 0, count: max(1024, maxOutputPacketSize))
            var ioOutputPackets: UInt32 = 1
            var outPacketDesc = AudioStreamPacketDescription()

            let encodeStatus: OSStatus = interleavedChunk.withUnsafeBytes { inputRawBuf in
                guard let inputBase = inputRawBuf.baseAddress else { return -1 }
                var ctx = OpusInputContext(
                    data: UnsafeMutableRawPointer(mutating: inputBase),
                    byteSize: UInt32(inputRawBuf.count),
                    frameCount: UInt32(Self.framesPerPacket),
                    channels: UInt32(Self.targetChannels),
                    consumed: false
                )

                return outputBytes.withUnsafeMutableBytes { outRawBuf in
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
                if ioOutputPackets > 0 && producedLen > 0 && producedLen <= outputBytes.count {
                    return (.opus, Data(outputBytes[0..<producedLen]))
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

        return (.pcm16, Self.encodePCM16LittleEndian(interleavedChunk))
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
