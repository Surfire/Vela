import CoreMedia
import Foundation

/// Wire codec identifiers matching `core/vela-protocol` `AudioCodec`.
public enum VelaAudioCodec: UInt8, Sendable, Equatable {
    case opus = 1
    case pcm16 = 2
}

/// Legacy callback signature for pre-encoded audio packets.
public typealias EncodedAudioHandler = @Sendable (
    _ seq: UInt32,
    _ ptsUs: UInt64,
    _ sampleRate: UInt32,
    _ channels: UInt8,
    _ codec: UInt8,
    _ data: Data
) -> Void

/// Zero-copy borrowed callback invoked for each normalized interleaved Float32 stereo PCM chunk
/// ready for direct submission to `vela_server_submit_audio_pcm_f32` (pure-Rust `rusty-opus`
/// `RestrictedLowDelay` 128 kbps encoder + depth-3 drop-oldest ring).
/// Callers must consume the buffer synchronously and must not retain the pointer after return.
public typealias PcmAudioHandler = @Sendable (
    _ ptsUs: UInt64,
    _ sampleRate: UInt32,
    _ channels: UInt8,
    _ pcmF32: UnsafeBufferPointer<Float>,
    _ numFrames: Int
) -> Void

/// Native macOS 48kHz stereo system audio capture normalizer.
///
/// Converts `ScreenCaptureKit` (`SCStreamOutputType.audio`) `CMSampleBuffer`s (interleaved or
/// non-interleaved Float32 / Int16, mono / stereo / multi-channel, arbitrary source sample rate)
/// directly into interleaved 48kHz stereo Float32 PCM chunks with zero encoder priming delay and
/// submits them straight to Rust `vela_server_submit_audio_pcm_f32` (`rusty-opus`
/// `RestrictedLowDelay` 128 kbps, 10ms `0x19` datagrams on `ext_v3` peers / 20ms `0x03` streams on
/// legacy peers).
public final class AudioCaptureEncoder: @unchecked Sendable {
    public static let targetSampleRate: UInt32 = 48_000
    public static let targetChannels: UInt8 = 2
    /// Legacy 20ms packet frame count at 48 kHz (retained as a reference constant for tests/metrics).
    public static let framesPerPacket: Int = 960
    /// Maximum frames submitted in a single FFI call (100ms at 48 kHz, safely below the 200ms FFI cap).
    public static let maxFramesPerSubmission: Int = 4_800
    /// Silence gap / clock discontinuity threshold (250ms) triggering resampler state reset.
    public static let silenceGapResetThresholdUs: UInt64 = 250_000

    private let lock = NSLock()
    private let onPcm: PcmAudioHandler

    // Reusable scratch buffers (eliminates per-callback heap allocations on the audio hot path).
    private var interleavedScratch: [Float] = []
    private var resampledScratch: [Float] = []
    private var ablScratch: UnsafeMutableRawPointer?
    private var ablScratchCapacity: Int = 0
    private var lastExpectedNextPtsUs: UInt64?

    /// Active wire codec produced downstream by Rust `rusty-opus` (`RestrictedLowDelay`).
    public var codec: VelaAudioCodec {
        .opus
    }

    public init(onPcm: @escaping PcmAudioHandler) {
        self.onPcm = onPcm
        self.interleavedScratch.reserveCapacity(Self.framesPerPacket * Int(Self.targetChannels) * 4)
        self.resampledScratch.reserveCapacity(Self.framesPerPacket * Int(Self.targetChannels) * 4)
    }

    deinit {
        if let abl = ablScratch {
            abl.deallocate()
        }
    }

    /// Resets transient PTS continuity and scratch state cleanly (e.g. on capture restart).
    public func reset() {
        lock.withLock {
            lastExpectedNextPtsUs = nil
            interleavedScratch.removeAll(keepingCapacity: true)
            resampledScratch.removeAll(keepingCapacity: true)
        }
    }

    /// Consumes a `CMSampleBuffer` from `ScreenCaptureKit` (`SCStreamOutputType.audio`),
    /// normalizing Float32/Int16 interleaved/non-interleaved PCM to 48kHz stereo Float32 and
    /// immediately submitting it via `onPcm` with zero lookahead buffering.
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
        let sourceSampleRate: Double = (asbd.mSampleRate.isFinite && asbd.mSampleRate > 0)
            ? asbd.mSampleRate
            : Double(Self.targetSampleRate)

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

            let sourceFrames = interleavedScratch.count / Int(Self.targetChannels)
            guard sourceFrames > 0 else { return }
            emitStereoLocked(sourceSampleRate: sourceSampleRate, ptsUs: ptsUs)
        }
    }

    /// Feeds interleaved Float32 samples (mono, stereo, or multi-channel; any positive sample rate)
    /// directly to `onPcm` as normalized 48kHz stereo Float32 PCM chunks.
    public func processInterleavedFloat32(
        samples: [Float],
        ptsUs: UInt64,
        sampleRate: UInt32 = AudioCaptureEncoder.targetSampleRate,
        channels: UInt8 = AudioCaptureEncoder.targetChannels
    ) {
        let ch = max(1, Int(channels))
        let frameCount = samples.count / ch
        guard frameCount > 0 else { return }
        let sourceRate = sampleRate > 0 ? Double(sampleRate) : Double(Self.targetSampleRate)

        lock.withLock {
            interleavedScratch.removeAll(keepingCapacity: true)
            if interleavedScratch.capacity < frameCount * 2 {
                interleavedScratch.reserveCapacity(frameCount * 2)
            }
            if ch == 2 {
                interleavedScratch.append(contentsOf: samples.prefix(frameCount * 2))
            } else if ch == 1 {
                for i in 0..<frameCount {
                    let s = samples[i]
                    interleavedScratch.append(s)
                    interleavedScratch.append(s)
                }
            } else {
                for i in 0..<frameCount {
                    let base = i * ch
                    interleavedScratch.append(samples[base])
                    interleavedScratch.append(samples[base + 1])
                }
            }
            emitStereoLocked(sourceSampleRate: sourceRate, ptsUs: ptsUs)
        }
    }

    /// Resamples `interleavedScratch` to 48kHz stereo if needed, tracks silence-gap PTS continuity,
    /// and invokes `onPcm` in chunks bounded by `maxFramesPerSubmission`.
    private func emitStereoLocked(sourceSampleRate: Double, ptsUs: UInt64) {
        let srcFrames = interleavedScratch.count / 2
        guard srcFrames > 0 else { return }

        let targetRate = Double(Self.targetSampleRate)
        let needsResample = abs(sourceSampleRate - targetRate) > 1.0

        if let expected = lastExpectedNextPtsUs {
            let gapUs = ptsUs >= expected ? (ptsUs - expected) : (expected - ptsUs)
            if gapUs > Self.silenceGapResetThresholdUs {
                lastExpectedNextPtsUs = nil
            }
        }

        if needsResample {
            let dstFrames = max(1, Int((Double(srcFrames) * targetRate / sourceSampleRate).rounded()))
            resampledScratch.removeAll(keepingCapacity: true)
            if resampledScratch.capacity < dstFrames * 2 {
                resampledScratch.reserveCapacity(dstFrames * 2)
            }
            let ratio = sourceSampleRate / targetRate
            let maxSrcIdx = srcFrames - 1
            for i in 0..<dstFrames {
                let srcPos = Double(i) * ratio
                let idx0 = min(Int(srcPos), maxSrcIdx)
                let idx1 = min(idx0 + 1, maxSrcIdx)
                let frac = Float(srcPos - Double(idx0))
                let l0 = interleavedScratch[idx0 * 2]
                let r0 = interleavedScratch[idx0 * 2 + 1]
                let l1 = interleavedScratch[idx1 * 2]
                let r1 = interleavedScratch[idx1 * 2 + 1]
                resampledScratch.append(l0 + (l1 - l0) * frac)
                resampledScratch.append(r0 + (r1 - r0) * frac)
            }
            submitChunkedLocked(buffer: resampledScratch, ptsUs: ptsUs)
            let durationUs = (UInt64(dstFrames) * 1_000_000) / UInt64(Self.targetSampleRate)
            lastExpectedNextPtsUs = ptsUs &+ durationUs
        } else {
            submitChunkedLocked(buffer: interleavedScratch, ptsUs: ptsUs)
            let durationUs = (UInt64(srcFrames) * 1_000_000) / UInt64(Self.targetSampleRate)
            lastExpectedNextPtsUs = ptsUs &+ durationUs
        }
    }

    private func submitChunkedLocked(buffer: [Float], ptsUs: UInt64) {
        let channels = Int(Self.targetChannels)
        let totalFrames = buffer.count / channels
        guard totalFrames > 0 else { return }

        buffer.withUnsafeBufferPointer { rawBuf in
            guard let base = rawBuf.baseAddress else { return }
            var frameOffset = 0
            while frameOffset < totalFrames {
                let chunkFrames = min(Self.maxFramesPerSubmission, totalFrames - frameOffset)
                let chunkPtsUs = ptsUs &+ (UInt64(frameOffset) * 1_000_000) / UInt64(Self.targetSampleRate)
                let slice = UnsafeBufferPointer(
                    start: base.advanced(by: frameOffset * channels),
                    count: chunkFrames * channels
                )
                onPcm(chunkPtsUs, Self.targetSampleRate, Self.targetChannels, slice, chunkFrames)
                frameOffset += chunkFrames
            }
        }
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
