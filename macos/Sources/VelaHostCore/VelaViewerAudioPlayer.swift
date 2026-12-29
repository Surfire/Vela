import AudioToolbox
import AVFoundation
import Foundation

/// Internal abstraction over `AVAudioEngine` + `AVAudioPlayerNode` so unit tests can
/// deterministically exercise route-change recovery, saturated-queue gating, stale
/// `.dataPlayedBack` generation fencing, and `resetStream()` without requiring live speakers.
internal protocol VelaAudioPlaybackBackend: AnyObject {
    var notificationObject: AnyObject { get }
    var format: AVAudioFormat { get }
    var isRunning: Bool { get }
    var isPlaying: Bool { get }
    var volume: Float { get set }
    func start() throws
    func play()
    func flushPlayer()
    func stopAll()
    func scheduleBuffer(_ buffer: AVAudioPCMBuffer, onPlayedBack: @escaping @Sendable () -> Void)
}

private final class LiveAVAudioPlaybackBackend: VelaAudioPlaybackBackend {
    private let engine: AVAudioEngine
    private let playerNode: AVAudioPlayerNode
    let format: AVAudioFormat

    init(format: AVAudioFormat, volume: Float) {
        let engine = AVAudioEngine()
        let node = AVAudioPlayerNode()
        node.volume = volume
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: format)
        engine.prepare()
        self.engine = engine
        self.playerNode = node
        self.format = format
    }

    var notificationObject: AnyObject { engine }
    var isRunning: Bool { engine.isRunning }
    var isPlaying: Bool { playerNode.isPlaying }

    var volume: Float {
        get { playerNode.volume }
        set { playerNode.volume = newValue }
    }

    func start() throws {
        try engine.start()
        playerNode.play()
    }

    func play() {
        if !playerNode.isPlaying {
            playerNode.play()
        }
    }

    func flushPlayer() {
        playerNode.stop()
        playerNode.reset()
    }

    func stopAll() {
        playerNode.stop()
        engine.stop()
    }

    func scheduleBuffer(_ buffer: AVAudioPCMBuffer, onPlayedBack: @escaping @Sendable () -> Void) {
        playerNode.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { _ in
            onPlayedBack()
        }
    }
}

/// Low-latency macOS remote audio decoder & playback engine for `VELA_CLIENT_EVENT_AUDIO_FRAME`.
///
/// Decodes both `VelaAudioCodec.opus` (via Apple's native `AudioToolbox` `AudioConverter`) and
/// `VelaAudioCodec.pcm16` into 48kHz stereo/mono Float32 PCM and schedules onto an `AVAudioEngine`
/// `AVAudioPlayerNode` with strict bounded-latency queue capping (<= 140ms), automatic
/// `.AVAudioEngineConfigurationChange` route recovery, monotonic generation fencing, and
/// non-blocking MainActor stop/host-switch stream resets.
public final class VelaViewerAudioPlayer: @unchecked Sendable {
    private static let statusNoMoreDataNow: OSStatus = 0x5645_4C41 // 'VELA'
    internal static let maxQueuedBuffers: Int = 7 // 7 * 20ms = 140ms hard ceiling
    private static let maxOpusOutputFrames: Int = 5760 // 120ms at 48kHz upper bound
    internal static let maxReorderWindow: Int = 6
    private static let maxReorderHoldFrames: Int = 2
    private static let maxPlcConcealmentFrames: Int = 2
    private static let fadeRampFrames: Int = 64

    internal typealias BackendFactory = @Sendable (AVAudioFormat, Float) -> any VelaAudioPlaybackBackend

    private let queue = DispatchQueue(label: "app.vela.viewer.audio", qos: .userInteractive)
    private let stateLock = NSLock()
    private let backendFactory: BackendFactory
    private let notificationCenter: NotificationCenter

    private var converter: AudioConverterRef?
    private var converterSampleRate: UInt32 = 0
    private var converterChannels: UInt8 = 0
    private var pcmScratch: [Float] = [Float](repeating: 0, count: 5760 * 2)
    private var lastTailScratch: [Float] = [Float](repeating: 0, count: 960 * 2)
    private var lastTailSampleCount: Int = 0
    private var lastTailChannels: Int = 2
    private var needsRecoveryFadeIn: Bool = false

    // Compact sequence reorder state (serialized strictly on `queue`).
    private var expectedSeq: UInt32?
    private var reorderBuffer: [UInt32: VelaDecodedAudioFrame] = [:]
    private var reorderedFrameCount: UInt64 = 0
    private var plcFrameCount: UInt64 = 0

    // Audio-queue-owned playback state (serialized strictly on `queue`).
    private var backend: (any VelaAudioPlaybackBackend)?
    private var configChangeObserver: NSObjectProtocol?
    /// Monotonic token incremented ONLY when tearing down/replacing an `AVAudioEngine` instance
    /// (fences `.AVAudioEngineConfigurationChange` observers cleanly across `resetStream()`).
    private var engineGeneration: UInt64 = 0
    /// Monotonic token incremented on BOTH `resetStream()` and engine teardown
    /// (fences `.dataPlayedBack` completion closures so flushed/stale buffers never corrupt `queuedBufferCount`).
    private var bufferGeneration: UInt64 = 0
    private var engineNeedsRebuild: Bool = false
    private var queuedBufferCount: Int = 0
    private var engineBuildCount: Int = 0
    private var opusConverterResetCount: Int = 0

    // Lock-protected cross-thread state.
    private var _isMuted: Bool = false
    private var _isRunning: Bool = false
    private var _streamGeneration: UInt64 = 0

    public init() {
        self.notificationCenter = .default
        self.backendFactory = { format, volume in
            LiveAVAudioPlaybackBackend(format: format, volume: volume)
        }
    }

    internal init(
        notificationCenter: NotificationCenter = .default,
        backendFactory: @escaping BackendFactory
    ) {
        self.notificationCenter = notificationCenter
        self.backendFactory = backendFactory
    }

    deinit {
        if let obs = configChangeObserver {
            notificationCenter.removeObserver(obs)
            configChangeObserver = nil
        }
        backend?.stopAll()
        backend = nil
        if let conv = converter {
            AudioConverterDispose(conv)
            converter = nil
        }
    }

    public var isMuted: Bool {
        get { stateLock.withLock { _isMuted } }
        set {
            stateLock.withLock { _isMuted = newValue }
            queue.async { [weak self] in
                guard let self else { return }
                self.backend?.volume = newValue ? 0.0 : 1.0
            }
        }
    }

    /// Starts the playback engine lazily on the audio queue (no idle audio hardware held before needed).
    public func start() {
        stateLock.withLock {
            _isRunning = true
        }
    }

    /// Stops playback and releases the `AVAudioEngine` & Opus converter cleanly without blocking the caller
    /// (safe to invoke directly from MainActor without `queue.sync` jank or deadlock).
    public func stop() {
        stateLock.withLock {
            _isRunning = false
            _streamGeneration &+= 1
        }
        queue.async { [weak self] in
            self?.teardownBackendLocked(resetConverter: true)
        }
    }

    /// Flushes all queued/playing audio buffers, fences stale `.dataPlayedBack` callbacks, and resets
    /// Opus decoder state cleanly across multi-host switches and new dials (non-blocking for MainActor).
    public func resetStream() {
        stateLock.withLock {
            _streamGeneration &+= 1
        }
        queue.async { [weak self] in
            self?.resetStreamLocked()
        }
    }

    /// Enqueues a received remote audio frame asynchronously onto the dedicated audio queue.
    public func enqueue(_ frame: VelaDecodedAudioFrame) {
        let (active, capturedStreamGen): (Bool, UInt64) = stateLock.withLock {
            (_isRunning && !_isMuted, _streamGeneration)
        }
        guard active, !frame.payload.isEmpty else { return }

        queue.async { [weak self] in
            guard let self else { return }
            let stillValid: Bool = self.stateLock.withLock {
                self._isRunning && !self._isMuted && self._streamGeneration == capturedStreamGen
            }
            guard stillValid else { return }

            let sampleRate = frame.sampleRate > 0 ? frame.sampleRate : 48_000
            let channels = max(UInt8(1), min(UInt8(2), frame.channels))

            // 1. Run engine health & route-change recovery BEFORE checking the latency drop gate
            //    so an invalidated/stopped AVAudioEngine rebuilds and resets `queuedBufferCount`
            //    instead of getting permanently locked behind `queuedBufferCount >= maxQueuedBuffers`.
            self.ensureEngineLocked(sampleRate: Double(sampleRate), channels: AVAudioChannelCount(channels))
            guard let activeBackend = self.backend, activeBackend.isRunning else {
                return
            }

            // 2. Hard latency ceiling: drop incoming frame only when a healthy running engine is backed up.
            if self.queuedBufferCount >= Self.maxQueuedBuffers {
                self.needsRecoveryFadeIn = true
                return
            }

            self.ingestWithReorderAndPlcLocked(
                frame: frame,
                activeBackend: activeBackend,
                sampleRate: sampleRate,
                channels: channels
            )
        }
    }

    private func ingestWithReorderAndPlcLocked(
        frame: VelaDecodedAudioFrame,
        activeBackend: any VelaAudioPlaybackBackend,
        sampleRate: UInt32,
        channels: UInt8
    ) {
        // Unsequenced frames (seq == 0 when no sequence tracking has started) play straight through.
        if expectedSeq == nil && frame.seq == 0 && reorderBuffer.isEmpty {
            decodeAndScheduleIntoBackendLocked(
                frame: frame,
                activeBackend: activeBackend,
                sampleRate: sampleRate,
                channels: channels
            )
            return
        }

        let seq = frame.seq
        if expectedSeq == nil {
            expectedSeq = seq
        }
        guard var exp = expectedSeq else { return }

        let diff = Int32(bitPattern: seq &- exp)
        if diff < 0 {
            // Late duplicate or already-concealed packet behind playout cursor; drop cleanly.
            return
        }
        if diff == 0 {
            decodeAndScheduleIntoBackendLocked(
                frame: frame,
                activeBackend: activeBackend,
                sampleRate: sampleRate,
                channels: channels
            )
            exp = exp &+ 1
            while let buffered = reorderBuffer.removeValue(forKey: exp) {
                reorderedFrameCount &+= 1
                if queuedBufferCount < Self.maxQueuedBuffers {
                    let sr = buffered.sampleRate > 0 ? buffered.sampleRate : sampleRate
                    let ch = max(UInt8(1), min(UInt8(2), buffered.channels))
                    decodeAndScheduleIntoBackendLocked(
                        frame: buffered,
                        activeBackend: activeBackend,
                        sampleRate: sr,
                        channels: ch
                    )
                }
                exp = exp &+ 1
            }
            expectedSeq = exp
            return
        }

        // Future packet (out-of-order or small gap): buffer in compact reorder window.
        if diff > Int32(Self.maxReorderWindow) {
            // Large jump (e.g. host pause/resume or reconnect): drain and re-anchor cleanly.
            reorderBuffer.removeAll(keepingCapacity: true)
            needsRecoveryFadeIn = true
            decodeAndScheduleIntoBackendLocked(
                frame: frame,
                activeBackend: activeBackend,
                sampleRate: sampleRate,
                channels: channels
            )
            expectedSeq = seq &+ 1
            return
        }

        reorderBuffer[seq] = frame
        // Hold briefly for 1 missing packet; once window accumulates >= maxReorderHoldFrames,
        // emit gentle PLC concealment for the gap and flush ordered frames without hard clicks!
        if reorderBuffer.count >= Self.maxReorderHoldFrames {
            var concealed = 0
            while reorderBuffer[exp] == nil {
                if concealed < Self.maxPlcConcealmentFrames && queuedBufferCount < Self.maxQueuedBuffers {
                    emitGentlePlcFrameLocked(
                        attempt: concealed,
                        activeBackend: activeBackend,
                        channels: Int(channels)
                    )
                    concealed += 1
                }
                exp = exp &+ 1
                if exp == seq { break }
            }
            if concealed > 0 {
                needsRecoveryFadeIn = true
            }
            while let buffered = reorderBuffer.removeValue(forKey: exp) {
                reorderedFrameCount &+= 1
                if queuedBufferCount < Self.maxQueuedBuffers {
                    let sr = buffered.sampleRate > 0 ? buffered.sampleRate : sampleRate
                    let ch = max(UInt8(1), min(UInt8(2), buffered.channels))
                    decodeAndScheduleIntoBackendLocked(
                        frame: buffered,
                        activeBackend: activeBackend,
                        sampleRate: sr,
                        channels: ch
                    )
                }
                exp = exp &+ 1
            }
            expectedSeq = exp
        }
    }

    private func decodeAndScheduleIntoBackendLocked(
        frame: VelaDecodedAudioFrame,
        activeBackend: any VelaAudioPlaybackBackend,
        sampleRate: UInt32,
        channels: UInt8
    ) {
        let sampleCount = decodeIntoScratchLocked(
            frame: frame,
            sampleRate: sampleRate,
            channels: channels
        )
        let chCount = Int(channels)
        let frameCount = sampleCount / chCount
        guard sampleCount > 0, frameCount > 0 else { return }

        // Apply gentle 64-frame fade-in after PLC concealment or queue-cap recovery to avoid clicks.
        if needsRecoveryFadeIn {
            let ramp = min(Self.fadeRampFrames, frameCount)
            for i in 0..<ramp {
                let gain = Float(i) / Float(max(1, ramp))
                for c in 0..<chCount {
                    pcmScratch[i * chCount + c] *= gain
                }
            }
            needsRecoveryFadeIn = false
        }

        // Save tail snapshot into pre-allocated `lastTailScratch` for zero-alloc PLC concealment.
        if lastTailScratch.count < sampleCount {
            lastTailScratch = [Float](repeating: 0, count: sampleCount)
        }
        for i in 0..<sampleCount {
            lastTailScratch[i] = pcmScratch[i]
        }
        lastTailSampleCount = sampleCount
        lastTailChannels = chCount

        scheduleScratchSamplesLocked(
            sampleCount: sampleCount,
            channels: chCount,
            activeBackend: activeBackend
        )
    }

    private func emitGentlePlcFrameLocked(
        attempt: Int,
        activeBackend: any VelaAudioPlaybackBackend,
        channels: Int
    ) {
        guard lastTailSampleCount > 0, lastTailChannels == channels else { return }
        let sampleCount = min(lastTailSampleCount, pcmScratch.count)
        let frameCount = sampleCount / channels
        guard frameCount > 0 else { return }

        let startGain: Float = (attempt == 0) ? 0.65 : 0.30
        let endGain: Float = (attempt == 0) ? 0.30 : 0.0
        for i in 0..<frameCount {
            let t = Float(i) / Float(max(1, frameCount - 1))
            let gain = startGain + (endGain - startGain) * t
            for c in 0..<channels {
                pcmScratch[i * channels + c] = lastTailScratch[i * channels + c] * gain
            }
        }
        plcFrameCount &+= 1
        scheduleScratchSamplesLocked(
            sampleCount: sampleCount,
            channels: channels,
            activeBackend: activeBackend
        )
    }

    private func scheduleScratchSamplesLocked(
        sampleCount: Int,
        channels chCount: Int,
        activeBackend: any VelaAudioPlaybackBackend
    ) {
        let format = activeBackend.format
        let frameCount = sampleCount / chCount
        guard frameCount > 0,
              let pcmBuffer = AVAudioPCMBuffer(
                  pcmFormat: format,
                  frameCapacity: AVAudioFrameCount(frameCount)
              )
        else { return }
        pcmBuffer.frameLength = AVAudioFrameCount(frameCount)

        guard let channelData = pcmBuffer.floatChannelData else { return }
        if chCount == 1 {
            pcmScratch.withUnsafeBufferPointer { src in
                guard let base = src.baseAddress else { return }
                channelData[0].update(from: base, count: frameCount)
            }
        } else {
            let left = channelData[0]
            let right = channelData[1]
            for i in 0..<frameCount {
                left[i] = pcmScratch[i * 2]
                right[i] = pcmScratch[i * 2 + 1]
            }
        }

        let scheduledGeneration = self.bufferGeneration
        self.queuedBufferCount += 1
        if !activeBackend.isPlaying {
            activeBackend.play()
        }
        activeBackend.scheduleBuffer(pcmBuffer) { [weak self] in
            self?.handleBufferPlayedBack(generation: scheduledGeneration)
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

    // MARK: - Testing Inspection Helpers

    internal func drainQueueForTesting() {
        queue.sync {}
    }

    internal func enqueueBarrierOnAudioQueueForTesting(_ work: @escaping @Sendable () -> Void) {
        queue.async(execute: work)
    }

    internal var debugSnapshotForTesting: (
        queuedBufferCount: Int,
        engineGeneration: UInt64,
        bufferGeneration: UInt64,
        engineBuildCount: Int,
        engineNeedsRebuild: Bool,
        hasActiveBackend: Bool,
        opusConverterResetCount: Int
    ) {
        queue.sync {
            (
                queuedBufferCount,
                engineGeneration,
                bufferGeneration,
                engineBuildCount,
                engineNeedsRebuild,
                backend != nil,
                opusConverterResetCount
            )
        }
    }

    internal var debugReorderPlcSnapshotForTesting: (
        reorderedFrameCount: UInt64,
        plcFrameCount: UInt64,
        bufferedCount: Int
    ) {
        queue.sync {
            (reorderedFrameCount, plcFrameCount, reorderBuffer.count)
        }
    }

    // MARK: - Private Decoder & Engine

    private func handleBufferPlayedBack(generation: UInt64) {
        queue.async { [weak self] in
            guard let self, self.bufferGeneration == generation else { return }
            self.queuedBufferCount = max(0, self.queuedBufferCount - 1)
        }
    }

    private func handleEngineConfigurationChange(forGeneration observedGen: UInt64) {
        queue.async { [weak self] in
            guard let self, self.engineGeneration == observedGen else { return }
            self.engineNeedsRebuild = true
            self.teardownBackendLocked(resetConverter: false)
        }
    }

    private func resetStreamLocked() {
        // Bump `bufferGeneration` ONLY so flushed Host A `.dataPlayedBack` completions are fenced
        // while keeping `engineGeneration` intact so the live engine's `.AVAudioEngineConfigurationChange`
        // observer stays active across host switches.
        bufferGeneration &+= 1
        queuedBufferCount = 0
        expectedSeq = nil
        reorderBuffer.removeAll(keepingCapacity: true)
        lastTailSampleCount = 0
        needsRecoveryFadeIn = false
        if let activeBackend = backend {
            activeBackend.flushPlayer()
            if !activeBackend.isRunning {
                engineNeedsRebuild = true
            }
        }
        if let conv = converter {
            AudioConverterReset(conv)
            opusConverterResetCount += 1
        }
    }

    private func teardownBackendLocked(resetConverter: Bool) {
        engineGeneration &+= 1
        bufferGeneration &+= 1
        if let obs = configChangeObserver {
            notificationCenter.removeObserver(obs)
            configChangeObserver = nil
        }
        backend?.stopAll()
        backend = nil
        queuedBufferCount = 0
        expectedSeq = nil
        reorderBuffer.removeAll(keepingCapacity: true)
        lastTailSampleCount = 0
        needsRecoveryFadeIn = false
        if resetConverter, let conv = converter {
            AudioConverterReset(conv)
            opusConverterResetCount += 1
        }
    }

    private func decodeToInterleavedFloat32Locked(
        frame: VelaDecodedAudioFrame,
        sampleRate: UInt32,
        channels: UInt8
    ) -> [Float]? {
        let count = decodeIntoScratchLocked(frame: frame, sampleRate: sampleRate, channels: channels)
        guard count > 0, count <= pcmScratch.count else { return nil }
        return Array(pcmScratch.prefix(count))
    }

    /// Zero-allocation decode directly into pre-allocated `pcmScratch`, returning total interleaved
    /// Float32 samples written (0 on failure).
    private func decodeIntoScratchLocked(
        frame: VelaDecodedAudioFrame,
        sampleRate: UInt32,
        channels: UInt8
    ) -> Int {
        guard !frame.payload.isEmpty else { return 0 }
        if frame.codec == VelaAudioCodec.pcm16.rawValue {
            let sampleCount = frame.payload.count / 2
            guard sampleCount > 0 else { return 0 }
            if pcmScratch.count < sampleCount {
                pcmScratch = [Float](repeating: 0, count: sampleCount)
            }
            let scale: Float = 1.0 / 32768.0
            frame.payload.withUnsafeBytes { raw in
                guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return }
                for i in 0..<sampleCount {
                    let lo = UInt16(base[i * 2])
                    let hi = UInt16(base[i * 2 + 1])
                    let signed = Int16(bitPattern: lo | (hi << 8))
                    pcmScratch[i] = Float(signed) * scale
                }
            }
            return sampleCount
        }

        guard frame.codec == VelaAudioCodec.opus.rawValue else { return 0 }
        ensureOpusConverterLocked(sampleRate: sampleRate, channels: channels)
        guard let conv = converter else { return 0 }

        let chCount = Int(channels)
        let neededFloats = Self.maxOpusOutputFrames * chCount
        if pcmScratch.count < neededFloats {
            pcmScratch = [Float](repeating: 0, count: neededFloats)
        }

        var ioOutputFrames: UInt32 = UInt32(Self.maxOpusOutputFrames)
        let packetDesc = AudioStreamPacketDescription(
            mStartOffset: 0,
            mVariableFramesInPacket: 0,
            mDataByteSize: UInt32(frame.payload.count)
        )

        let status: OSStatus = frame.payload.withUnsafeBytes { inRaw in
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
                    packetDesc: packetDesc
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
            return 0
        }
        let sampleCount = Int(ioOutputFrames) * chCount
        guard sampleCount <= pcmScratch.count else { return 0 }
        return sampleCount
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
            // 0 = variable frames per Opus packet (decodes both 10ms/480-frame ext_v4 and 20ms/960-frame packets).
            mFramesPerPacket: 0,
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
        if !engineNeedsRebuild,
           let existing = backend,
           existing.isRunning,
           abs(existing.format.sampleRate - sampleRate) < 1.0,
           existing.format.channelCount == channels {
            return
        }

        teardownBackendLocked(resetConverter: false)

        guard let format = AVAudioFormat(standardFormatWithSampleRate: sampleRate, channels: channels) else {
            return
        }
        let initialVolume: Float = stateLock.withLock { _isMuted ? 0.0 : 1.0 }
        let newBackend = backendFactory(format, initialVolume)
        let observedGen = engineGeneration
        configChangeObserver = notificationCenter.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: newBackend.notificationObject,
            queue: nil
        ) { [weak self] _ in
            self?.handleEngineConfigurationChange(forGeneration: observedGen)
        }

        do {
            try newBackend.start()
            self.backend = newBackend
            self.engineNeedsRebuild = false
            self.engineBuildCount += 1
        } catch {
            if let obs = configChangeObserver {
                notificationCenter.removeObserver(obs)
                configChangeObserver = nil
            }
            newBackend.stopAll()
            self.backend = nil
            self.engineNeedsRebuild = true
        }
    }
}
