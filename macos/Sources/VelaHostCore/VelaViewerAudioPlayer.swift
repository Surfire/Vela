import AudioToolbox
import AVFoundation
import Foundation

/// Low-latency macOS remote audio decoder & playback engine for `VELA_CLIENT_EVENT_AUDIO_FRAME`.
///
/// Decodes both `VelaAudioCodec.opus` (via Apple's native `AudioToolbox` `AudioConverter`) and
/// `VelaAudioCodec.pcm16` into 48kHz stereo/mono Float32 PCM and schedules onto an `AVAudioEngine`
/// `AVAudioPlayerNode` with strict bounded-latency queue capping (<= 140ms) so audio never drifts
/// behind live video.
public final class VelaViewerAudioPlayer: @unchecked Sendable {
    private static let statusNoMoreDataNow: OSStatus = 0x5645_4C41 // 'VELA'
    private static let maxQueuedBuffers: Int = 7 // 7 * 20ms = 140ms hard ceiling
    private static let maxOpusOutputFrames: Int = 5760 // 120ms at 48kHz upper bound

    private let queue = DispatchQueue(label: "app.vela.viewer.audio", qos: .userInteractive)
    private let stateLock = NSLock()

    private var converter: AudioConverterRef?
    private var converterSampleRate: UInt32 = 0
    private var converterChannels: UInt8 = 0
    private var pcmScratch: [Float] = [Float](repeating: 0, count: 5760 * 2)

    private var engine: AVAudioEngine?
    private var playerNode: AVAudioPlayerNode?
    private var playbackFormat: AVAudioFormat?
    private var queuedBufferCount: Int = 0
    private var _isMuted: Bool = false
    private var _isRunning: Bool = false

    public init() {}

    deinit {
        stop()
        if let conv = converter {
            AudioConverterDispose(conv)
        }
    }

    public var isMuted: Bool {
        get { stateLock.withLock { _isMuted } }
        set {
            stateLock.withLock { _isMuted = newValue }
            queue.async { [weak self] in
                guard let self else { return }
                self.playerNode?.volume = newValue ? 0.0 : 1.0
            }
        }
    }

    /// Starts the playback engine lazily on the audio queue (no idle audio hardware held before needed).
    public func start() {
        queue.async { [weak self] in
            self?.stateLock.withLock { self?._isRunning = true }
        }
    }

    /// Stops playback and releases the `AVAudioEngine` & Opus converter cleanly.
    public func stop() {
        stateLock.withLock { _isRunning = false }
        queue.sync {
            playerNode?.stop()
            engine?.stop()
            playerNode = nil
            engine = nil
            playbackFormat = nil
            queuedBufferCount = 0
            if let conv = converter {
                AudioConverterReset(conv)
            }
        }
    }

    /// Enqueues a received remote audio frame asynchronously onto the dedicated audio queue.
    public func enqueue(_ frame: VelaDecodedAudioFrame) {
        let active = stateLock.withLock { _isRunning && !_isMuted }
        guard active, !frame.payload.isEmpty else { return }

        queue.async { [weak self] in
            guard let self else { return }
            guard self.stateLock.withLock({ self._isRunning && !self._isMuted }) else { return }

            // Hard latency ceiling: drop incoming frame if audio hardware queue is backed up.
            if self.queuedBufferCount >= Self.maxQueuedBuffers {
                return
            }

            let sampleRate = frame.sampleRate > 0 ? frame.sampleRate : 48_000
            let channels = max(UInt8(1), min(UInt8(2), frame.channels))
            guard let interleaved = self.decodeToInterleavedFloat32Locked(
                frame: frame,
                sampleRate: sampleRate,
                channels: channels
            ), !interleaved.isEmpty else {
                return
            }

            self.ensureEngineLocked(sampleRate: Double(sampleRate), channels: AVAudioChannelCount(channels))
            guard let playerNode = self.playerNode,
                  let format = self.playbackFormat,
                  let engine = self.engine,
                  engine.isRunning
            else { return }

            let chCount = Int(channels)
            let frameCount = interleaved.count / chCount
            guard frameCount > 0,
                  let pcmBuffer = AVAudioPCMBuffer(
                      pcmFormat: format,
                      frameCapacity: AVAudioFrameCount(frameCount)
                  )
            else { return }
            pcmBuffer.frameLength = AVAudioFrameCount(frameCount)

            guard let channelData = pcmBuffer.floatChannelData else { return }
            if chCount == 1 {
                interleaved.withUnsafeBufferPointer { src in
                    guard let base = src.baseAddress else { return }
                    channelData[0].update(from: base, count: frameCount)
                }
            } else {
                let left = channelData[0]
                let right = channelData[1]
                for i in 0..<frameCount {
                    left[i] = interleaved[i * 2]
                    right[i] = interleaved[i * 2 + 1]
                }
            }

            self.queuedBufferCount += 1
            if !playerNode.isPlaying {
                playerNode.play()
            }
            playerNode.scheduleBuffer(pcmBuffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
                self?.queue.async { [weak self] in
                    guard let self else { return }
                    self.queuedBufferCount = max(0, self.queuedBufferCount - 1)
                }
            }
        }
    }

    /// Synchronous decoder helper (also directly unit-testable without requiring live audio hardware).
    /// Returns interleaved Float32 samples in `[-1.0, 1.0]`.
    public func decodeToInterleavedFloat32(_ frame: VelaDecodedAudioFrame) -> [Float]? {
        let sampleRate = frame.sampleRate > 0 ? frame.sampleRate : 48_000
        let channels = max(UInt8(1), min(UInt8(2), frame.channels))
        return queue.sync {
            decodeToInterleavedFloat32Locked(frame: frame, sampleRate: sampleRate, channels: channels)
        }
    }

    // MARK: - Private Decoder & Engine

    private func decodeToInterleavedFloat32Locked(
        frame: VelaDecodedAudioFrame,
        sampleRate: UInt32,
        channels: UInt8
    ) -> [Float]? {
        guard !frame.payload.isEmpty else { return nil }
        if frame.codec == VelaAudioCodec.pcm16.rawValue {
            let sampleCount = frame.payload.count / 2
            guard sampleCount > 0 else { return nil }
            var out = [Float](repeating: 0, count: sampleCount)
            let scale: Float = 1.0 / 32768.0
            frame.payload.withUnsafeBytes { raw in
                guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
                for i in 0..<sampleCount {
                    let lo = UInt16(base[i * 2])
                    let hi = UInt16(base[i * 2 + 1])
                    let signed = Int16(bitPattern: lo | (hi << 8))
                    out[i] = Float(signed) * scale
                }
            }
            return out
        }

        guard frame.codec == VelaAudioCodec.opus.rawValue else { return nil }
        ensureOpusConverterLocked(sampleRate: sampleRate, channels: channels)
        guard let conv = converter else { return nil }

        let chCount = Int(channels)
        let neededFloats = Self.maxOpusOutputFrames * chCount
        if pcmScratch.count < neededFloats {
            pcmScratch = [Float](repeating: 0, count: neededFloats)
        }

        final class OpusInputState {
            var consumed = false
            let data: Data
            let channels: UInt32
            var packetDesc: AudioStreamPacketDescription

            init(data: Data, channels: UInt32) {
                self.data = data
                self.channels = channels
                self.packetDesc = AudioStreamPacketDescription(
                    mStartOffset: 0,
                    mVariableFramesInPacket: 0,
                    mDataByteSize: UInt32(data.count)
                )
            }
        }

        let inputState = OpusInputState(data: frame.payload, channels: UInt32(channels))
        var ioOutputFrames: UInt32 = UInt32(Self.maxOpusOutputFrames)

        let status: OSStatus = inputState.data.withUnsafeBytes { inRaw in
            guard let inBase = inRaw.baseAddress else { return -1 }
            return pcmScratch.withUnsafeMutableBytes { outRaw in
                guard let outBase = outRaw.baseAddress else { return -1 }
                var outABL = AudioBufferList(
                    mNumberBuffers: 1,
                    mBuffers: AudioBuffer(
                        mNumberChannels: UInt32(channels),
                        mDataByteSize: UInt32(neededFloats * MemoryLayout<Float>.size),
                        mData: outBase
                    )
                )

                var ctx = (
                    base: inBase,
                    count: inRaw.count,
                    channels: UInt32(channels),
                    consumed: false,
                    packetDesc: inputState.packetDesc
                )

                return withUnsafeMutablePointer(to: &ctx) { ctxPtr in
                    AudioConverterFillComplexBuffer(
                        conv,
                        { _, ioNumberDataPackets, ioData, outDataPacketDescription, inUserData in
                            guard let inUserData else { return -50 }
                            let p = inUserData.assumingMemoryBound(
                                to: (
                                    base: UnsafeRawPointer,
                                    count: Int,
                                    channels: UInt32,
                                    consumed: Bool,
                                    packetDesc: AudioStreamPacketDescription
                                ).self
                            )
                            if p.pointee.consumed {
                                ioNumberDataPackets.pointee = 0
                                return VelaViewerAudioPlayer.statusNoMoreDataNow
                            }
                            p.pointee.consumed = true
                            ioNumberDataPackets.pointee = 1
                            ioData.pointee.mNumberBuffers = 1
                            ioData.pointee.mBuffers.mNumberChannels = p.pointee.channels
                            ioData.pointee.mBuffers.mDataByteSize = UInt32(p.pointee.count)
                            ioData.pointee.mBuffers.mData = UnsafeMutableRawPointer(mutating: p.pointee.base)
                            if let descOut = outDataPacketDescription {
                                descOut.pointee = withUnsafeMutablePointer(to: &p.pointee.packetDesc) { $0 }
                            }
                            return noErr
                        },
                        ctxPtr,
                        &ioOutputFrames,
                        &outABL,
                        nil
                    )
                }
            }
        }

        guard (status == noErr || status == Self.statusNoMoreDataNow), ioOutputFrames > 0 else {
            return nil
        }
        let sampleCount = Int(ioOutputFrames) * chCount
        guard sampleCount <= pcmScratch.count else { return nil }
        return Array(pcmScratch.prefix(sampleCount))
    }

    private func ensureOpusConverterLocked(sampleRate: UInt32, channels: UInt8) {
        if converter != nil && converterSampleRate == sampleRate && converterChannels == channels {
            return
        }
        if let existing = converter {
            AudioConverterDispose(existing)
            converter = nil
        }

        var inDesc = AudioStreamBasicDescription(
            mSampleRate: Float64(sampleRate),
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 960,
            mBytesPerFrame: 0,
            mChannelsPerFrame: UInt32(channels),
            mBitsPerChannel: 0,
            mReserved: 0
        )
        var outDesc = AudioStreamBasicDescription(
            mSampleRate: Float64(sampleRate),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: UInt32(channels) * 4,
            mFramesPerPacket: 1,
            mBytesPerFrame: UInt32(channels) * 4,
            mChannelsPerFrame: UInt32(channels),
            mBitsPerChannel: 32,
            mReserved: 0
        )

        var convOut: AudioConverterRef?
        let status = AudioConverterNew(&inDesc, &outDesc, &convOut)
        guard status == noErr, let conv = convOut else { return }
        converter = conv
        converterSampleRate = sampleRate
        converterChannels = channels
    }

    private func ensureEngineLocked(sampleRate: Double, channels: AVAudioChannelCount) {
        if let existing = engine,
           let fmt = playbackFormat,
           existing.isRunning,
           abs(fmt.sampleRate - sampleRate) < 1.0,
           fmt.channelCount == channels {
            return
        }

        playerNode?.stop()
        engine?.stop()
        queuedBufferCount = 0

        guard let format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: channels) else {
            return
        }
        let newEngine = AVAudioEngine()
        let node = AVAudioPlayerNode()
        node.volume = stateLock.withLock { _isMuted ? 0.0 : 1.0 }
        newEngine.attach(node)
        newEngine.connect(node, to: newEngine.mainMixerNode, format: format)
        newEngine.prepare()
        do {
            try newEngine.start()
            node.play()
            self.engine = newEngine
            self.playerNode = node
            self.playbackFormat = format
        } catch {
            self.engine = nil
            self.playerNode = nil
            self.playbackFormat = nil
        }
    }
}
