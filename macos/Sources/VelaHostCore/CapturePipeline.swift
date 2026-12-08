import CoreGraphics
import CoreImage
import CoreMedia
import CoreVideo
import Foundation
import ImageIO
@preconcurrency import ScreenCaptureKit
import UniformTypeIdentifiers
import VideoToolbox

public struct EncodedVideoCallback: Sendable {
    public let onVideo: @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ ptsUs: UInt64, _ width: UInt16, _ height: UInt16, _ codec: VelaVideoCodec, _ flags: UInt8, _ annexB: Data) -> Void
    public let onStill: @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ width: UInt16, _ height: UInt16, _ format: UInt8, _ payload: Data) -> Void
    public let onAudio: EncodedAudioHandler?

    public init(
        onVideo: @escaping @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ ptsUs: UInt64, _ width: UInt16, _ height: UInt16, _ codec: VelaVideoCodec, _ flags: UInt8, _ annexB: Data) -> Void,
        onStill: @escaping @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ width: UInt16, _ height: UInt16, _ format: UInt8, _ payload: Data) -> Void,
        onAudio: EncodedAudioHandler? = nil
    ) {
        self.onVideo = onVideo
        self.onStill = onStill
        self.onAudio = onAudio
    }
}

/// Video color/chroma profile requested for VideoToolbox + ScreenCaptureKit.
public enum VelaVideoColorMode: String, Sendable, Equatable {
    case sdr8Bit420 = "8bit_420"
    case hdr10Bit420 = "10bit_420"
    case chroma444 = "444"
    case auto = "auto"

    public init(wireValue: String) {
        switch wireValue.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "10bit_420", "10bit":
            self = .hdr10Bit420
        case "444", "chroma444", "4:4:4":
            self = .chroma444
        case "auto":
            self = .auto
        default:
            self = .sdr8Bit420
        }
    }
}

/// Captures a target display via ScreenCaptureKit and encodes motion frames with VideoToolbox
/// (HEVC/H.264 8-bit 4:2:0, HEVC Main10 10-bit 4:2:0, or HEVC 4:4:4 low-latency) using a
/// unified sRGB / ITU-R BT.709 Full-Range color pipeline.
public final class CapturePipeline: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    public nonisolated(unsafe) static let preferredColorSpaceName: CFString = CGColorSpace.sRGB
    public static let initialBitrateKbps: UInt32 = 20_000
    public static let minBitrateKbps: UInt32 = 2_000
    public static let maxBitrateKbps: UInt32 = 25_000
    public static let maxHighRefreshBitrateKbps: UInt32 = 50_000
    public static let maxKeyFrameIntervalFrames: Int = 600
    public static let maxKeyFrameIntervalSeconds: Double = 10.0
    public static let idlePolishDelayMs: Int = 140
    public static let autoStillOverlayEnabled = false

    public static let videoFlagKeyframe: UInt8 = 0x01
    public static let videoFlagDisposable: UInt8 = 0x02
    public static let videoFlagTenBit: UInt8 = 0x04
    public static let videoFlagChroma444: UInt8 = 0x08

    /// Clamps requested ABR bitrate into the standard macOS encoder range (`2_000...25_000` kbps).
    public static func clampBitrateKbps(_ kbps: UInt32) -> UInt32 {
        clampBitrateKbps(kbps, maxKbps: maxBitrateKbps)
    }

    /// Clamps requested ABR bitrate into `2_000...maxKbps` kbps.
    public static func clampBitrateKbps(_ kbps: UInt32, maxKbps: UInt32) -> UInt32 {
        let upper = max(minBitrateKbps, maxKbps)
        return max(minBitrateKbps, min(upper, kbps))
    }

    /// Resolves the ScreenCaptureKit CVPixelBuffer format for the active codec & color mode.
    public static func pixelFormat(for colorMode: VelaVideoColorMode, codec: VelaVideoCodec) -> OSType {
        guard codec == .hevc else {
            return kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        }
        switch colorMode {
        case .hdr10Bit420:
            return kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
        case .chroma444:
            return kCVPixelFormatType_444YpCbCr8BiPlanarFullRange
        case .sdr8Bit420, .auto:
            return kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        }
    }

    /// Returns the v0.3 video header color flags (`0x04` = 10-bit, `0x08` = 4:4:4) for the active mode.
    public static func videoColorFlags(for colorMode: VelaVideoColorMode, codec: VelaVideoCodec) -> UInt8 {
        guard codec == .hevc else { return 0x00 }
        switch colorMode {
        case .hdr10Bit420: return videoFlagTenBit
        case .chroma444: return videoFlagChroma444
        case .sdr8Bit420, .auto: return 0x00
        }
    }

    private let callbacks: EncodedVideoCallback
    private let captureQueue = DispatchQueue(label: "app.vela.capture", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "app.vela.audio", qos: .userInteractive)
    private let audioEncoder: AudioCaptureEncoder
    private let stateLock = NSLock()
    private let annexBLock = NSLock()
    private var reusableAnnexB = Data(capacity: 256 * 1024)

    private var stream: SCStream?
    private var compressionSession: VTCompressionSession?
    private var lifecycleGeneration: UInt64 = 0
    private var lifecycleTailTask: Task<Void, Never>?
    private var codec: VelaVideoCodec = .hevc
    private var width: UInt16 = 1260
    private var height: UInt16 = 2800
    private var bitrateKbps: UInt32 = CapturePipeline.initialBitrateKbps
    private var explicitMaxBitrateKbps: UInt32 = CapturePipeline.maxBitrateKbps
    private var targetFps: Int = 60
    private var activeColorModeStorage: VelaVideoColorMode = .sdr8Bit420
    private var hideCursorStorage: Bool = false
    private var audioEnabled: Bool = true

    private var gopId: UInt32 = 1
    private var frameId: UInt32 = 0
    private var forceNextKeyframe = true
    private var loggedFirstKeyframe = false

    // Accessed exclusively on `captureQueue` to emit a single zero-flash HEVC polish frame
    // shortly after motion stops, then immediately release the pixel buffer back to SCStream.
    private var lastPixelBuffer: CVPixelBuffer?
    private var lastFramePts: CMTime = .invalid
    private var idlePolishWorkItem: DispatchWorkItem?

    /// Returns the currently configured encoder target bitrate in kbps.
    public var currentBitrateKbps: UInt32 {
        stateLock.withLock { bitrateKbps }
    }

    /// Returns the currently configured encoder target FPS (`15...120`).
    public var currentTargetFps: Int {
        stateLock.withLock { targetFps }
    }

    /// Returns the actually active video color mode (after any hardware fallback).
    public var activeColorMode: VelaVideoColorMode {
        stateLock.withLock { activeColorModeStorage }
    }

    /// Dynamic maximum bitrate ceiling in kbps. Automatically raises to `50_000` kbps when
    /// `targetFps > 60`, and may also be explicitly raised/lowered by the host controller.
    public var dynamicMaxBitrateKbps: UInt32 {
        get {
            stateLock.withLock {
                let fpsCeiling = (targetFps > 60) ? Self.maxHighRefreshBitrateKbps : Self.maxBitrateKbps
                return max(explicitMaxBitrateKbps, fpsCeiling)
            }
        }
        set {
            stateLock.withLock {
                explicitMaxBitrateKbps = max(Self.minBitrateKbps, min(Self.maxHighRefreshBitrateKbps, newValue))
            }
        }
    }

    /// Whether live 48kHz system audio emission is currently active.
    public var isAudioEnabled: Bool {
        stateLock.withLock { audioEnabled }
    }

    /// Gates audio encoding/emission live without restarting the video SCStream.
    public func setAudioEnabled(_ enabled: Bool) {
        let shouldReset: Bool = stateLock.withLock {
            let changed = (audioEnabled != enabled)
            audioEnabled = enabled
            return changed && !enabled
        }
        if shouldReset {
            audioEncoder.reset()
        }
    }

    /// Checked once per process whether this macOS ImageIO runtime supports native WebP encoding.
    public static let supportsWebPEncoding: Bool = {
        let types = (CGImageDestinationCopyTypeIdentifiers() as? [String]) ?? []
        return types.contains("org.webmproject.webp")
    }()

    public init(callbacks: EncodedVideoCallback) {
        self.callbacks = callbacks
        let audioCallback = callbacks.onAudio
        self.audioEncoder = AudioCaptureEncoder { seq, ptsUs, sampleRate, channels, codec, data in
            audioCallback?(seq, ptsUs, sampleRate, channels, codec, data)
        }
        super.init()
    }

    private func isGenerationCurrent(_ gen: UInt64) -> Bool {
        stateLock.withLock { lifecycleGeneration == gen }
    }

    /// Stops any currently installed `SCStream` and invalidates the active `VTCompressionSession`
    /// without advancing `lifecycleGeneration`. Called strictly inside serialized lifecycle tasks.
    private func stopActiveResources() async {
        let oldStream: SCStream? = stateLock.withLock {
            let s = stream
            stream = nil
            return s
        }
        if let oldStream {
            try? await oldStream.stopCapture()
        }
        audioEncoder.reset()
        teardownEncoder()
    }

    /// Core serialized start-lifecycle engine shared by `enqueueStart(...)` and unit tests.
    /// Synchronously reserves the next generation token and chains onto `lifecycleTailTask` BEFORE
    /// returning, preventing cooperative-executor reordering, concurrent starts, or leaked streams.
    internal func enqueueSerializedLifecycleStart<Resource: Sendable>(
        prepare: @escaping @Sendable (_ isCurrent: @escaping @Sendable () -> Bool) async throws -> Resource?,
        activate: @escaping @Sendable (Resource) -> Void,
        startResource: @escaping @Sendable (Resource) async throws -> Void,
        cleanup: @escaping @Sendable (Resource) async -> Void
    ) -> Task<Bool, Error> {
        stateLock.withLock {
            lifecycleGeneration &+= 1
            let myGen = lifecycleGeneration
            let prevTask = lifecycleTailTask
            let runner = Task<Bool, Error> { [weak self] in
                await prevTask?.value
                guard let self, self.isGenerationCurrent(myGen) else {
                    return false
                }

                await self.stopActiveResources()
                guard self.isGenerationCurrent(myGen) else {
                    return false
                }

                guard let resource = try await prepare({ [weak self] in
                    self?.isGenerationCurrent(myGen) ?? false
                }) else {
                    return false
                }
                guard self.isGenerationCurrent(myGen) else {
                    await cleanup(resource)
                    return false
                }

                activate(resource)
                do {
                    try await startResource(resource)
                } catch {
                    await cleanup(resource)
                    throw error
                }

                guard self.isGenerationCurrent(myGen) else {
                    await cleanup(resource)
                    return false
                }
                return true
            }
            lifecycleTailTask = Task<Void, Never> {
                _ = try? await runner.value
            }
            return runner
        }
    }

    /// Synchronously enqueues a serialized capture start so callers on a serial dispatch queue
    /// preserve exact FIFO ordering and automatically supersede any older in-flight start.
    @discardableResult
    public func enqueueStart(
        displayID: CGDirectDisplayID,
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        targetFps: Int = 60,
        colorMode: VelaVideoColorMode = .sdr8Bit420,
        hideCursor: Bool = false
    ) -> Task<Bool, Error> {
        let clampedFps = max(30, min(120, targetFps))
        let requestedMode: VelaVideoColorMode = (codec == .hevc && colorMode != .auto) ? colorMode : .sdr8Bit420

        struct PreparedCapture: @unchecked Sendable {
            let stream: SCStream
            let resolvedMode: VelaVideoColorMode
        }

        return enqueueSerializedLifecycleStart(
            prepare: { [weak self] isCurrent -> PreparedCapture? in
                guard let self, isCurrent() else { return nil }
                let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
                guard isCurrent() else { return nil }
                guard let scDisplay = content.displays.first(where: { $0.displayID == displayID }) ?? content.displays.first else {
                    throw NSError(domain: "VelaCapture", code: -1, userInfo: [NSLocalizedDescriptionKey: "Display \(displayID) not found in SCShareableContent"])
                }

                self.stateLock.withLock {
                    self.codec = codec
                    self.width = width
                    self.height = height
                    self.targetFps = clampedFps
                    self.hideCursorStorage = hideCursor
                    self.gopId &+= 1
                    self.frameId = 0
                    self.forceNextKeyframe = true
                    self.loggedFirstKeyframe = false
                }

                let resolvedMode = try self.configureEncoder(
                    width: Int32(width),
                    height: Int32(height),
                    codec: codec,
                    colorMode: requestedMode
                )
                self.stateLock.withLock {
                    self.activeColorModeStorage = resolvedMode
                }

                let filter = SCContentFilter(display: scDisplay, excludingWindows: [])
                let config = SCStreamConfiguration()
                config.width = Int(width)
                config.height = Int(height)
                config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(clampedFps))
                config.pixelFormat = Self.pixelFormat(for: resolvedMode, codec: codec)
                config.showsCursor = !hideCursor
                config.queueDepth = (clampedFps > 60) ? 6 : 4
                // Unify capture to sRGB / ITU-R BT.709 Full-Range so VideoToolbox VUI & Android MediaCodec match 1:1
                config.colorSpaceName = Self.preferredColorSpaceName
                // Native 48kHz stereo system audio capture (processed on dedicated audioQueue, zero video contention)
                config.capturesAudio = true
                config.sampleRate = Int(AudioCaptureEncoder.targetSampleRate)
                config.channelCount = Int(AudioCaptureEncoder.targetChannels)
                config.excludesCurrentProcessAudio = true

                self.audioEncoder.reset()
                let scStream = SCStream(filter: filter, configuration: config, delegate: self)
                try scStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: self.captureQueue)
                try scStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: self.audioQueue)
                return PreparedCapture(stream: scStream, resolvedMode: resolvedMode)
            },
            activate: { [weak self] prepared in
                self?.stateLock.withLock {
                    self?.stream = prepared.stream
                    self?.activeColorModeStorage = prepared.resolvedMode
                }
            },
            startResource: { prepared in
                try await prepared.stream.startCapture()
            },
            cleanup: { [weak self] prepared in
                self?.stateLock.withLock {
                    if self?.stream === prepared.stream {
                        self?.stream = nil
                    }
                }
                try? await prepared.stream.stopCapture()
                self?.audioEncoder.reset()
                self?.teardownEncoder()
            }
        )
    }

    @discardableResult
    public func start(
        displayID: CGDirectDisplayID,
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        targetFps: Int = 60,
        colorMode: VelaVideoColorMode = .sdr8Bit420,
        hideCursor: Bool = false
    ) async throws -> Bool {
        try await enqueueStart(
            displayID: displayID,
            width: width,
            height: height,
            codec: codec,
            targetFps: targetFps,
            colorMode: colorMode,
            hideCursor: hideCursor
        ).value
    }

    /// Synchronously invalidates any in-flight start and enqueues a serialized stop.
    @discardableResult
    public func enqueueStop() -> Task<Void, Never> {
        stateLock.withLock {
            lifecycleGeneration &+= 1
            let prevTask = lifecycleTailTask
            let runner = Task<Void, Never> { [weak self] in
                await prevTask?.value
                await self?.stopActiveResources()
            }
            lifecycleTailTask = runner
            return runner
        }
    }

    public func stop() async {
        await enqueueStop().value
    }

    public func requestKeyframe() {
        stateLock.lock()
        forceNextKeyframe = true
        stateLock.unlock()
    }

    @discardableResult
    public func updateBitrate(kbps: UInt32, fps: UInt8) -> Bool {
        let clampedFps = Int(max(15, min(120, fps)))
        stateLock.lock()
        let effectiveMaxKbps = max(
            explicitMaxBitrateKbps,
            clampedFps > 60 ? Self.maxHighRefreshBitrateKbps : Self.maxBitrateKbps
        )
        let clampedKbps = Self.clampBitrateKbps(kbps, maxKbps: effectiveMaxKbps)
        let bitrateChanged = (clampedKbps != self.bitrateKbps)
        let fpsChanged = (clampedFps != self.targetFps)
        self.bitrateKbps = clampedKbps
        self.targetFps = clampedFps
        let session = self.compressionSession
        stateLock.unlock()

        guard bitrateChanged || fpsChanged else { return false }

        if let session {
            if bitrateChanged {
                let bps = Int(clampedKbps) * 1000
                VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: bps as CFNumber)
            }
            if fpsChanged {
                VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: clampedFps as CFNumber)
            }
        }
        return true
    }

    /// Applies unified ITU-R BT.709 VUI color signaling to a VideoToolbox compression session
    /// so Android MediaCodec decodes identical colors to the sRGB ScreenCaptureKit source.
    @discardableResult
    public static func applyUnifiedColorProperties(to session: VTCompressionSession) -> [OSStatus] {
        let properties: [(CFString, CFTypeRef)] = [
            (kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2),
            (kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2),
            (kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
        ]
        return properties.map { key, value in
            let status = VTSessionSetProperty(session, key: key, value: value)
            if status != noErr {
                print("[vela-capture] Warning: VTSessionSetProperty(\(key)) failed with status=\(status)")
            }
            return status
        }
    }

    private func createCompressionSession(
        width: Int32,
        height: Int32,
        codec: VelaVideoCodec,
        colorMode: VelaVideoColorMode
    ) throws -> VTCompressionSession {
        let codecType: CMVideoCodecType = (codec == .hevc) ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        let encoderSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true,
            kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true,
        ]
        let pixelFmt = Self.pixelFormat(for: colorMode, codec: codec)
        let imageBufferAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: pixelFmt,
        ]

        var sessionOut: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: codecType,
            encoderSpecification: encoderSpec as CFDictionary,
            imageBufferAttributes: imageBufferAttrs as CFDictionary,
            compressedDataAllocator: nil,
            outputCallback: vtOutputCallback,
            refcon: Unmanaged.passUnretained(self).toOpaque(),
            compressionSessionOut: &sessionOut
        )
        guard status == noErr, let session = sessionOut else {
            throw NSError(domain: "VelaCapture", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "VTCompressionSessionCreate failed: \(status)"])
        }

        let (curFps, curBitrate) = stateLock.withLock { (targetFps, bitrateKbps) }
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: 1 as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: curFps as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: Self.maxKeyFrameIntervalFrames as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: Self.maxKeyFrameIntervalSeconds as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: (Int(curBitrate) * 1000) as CFNumber)
        Self.applyUnifiedColorProperties(to: session)

        let profileStatus: OSStatus
        if codec == .hevc {
            switch colorMode {
            case .hdr10Bit420:
                profileStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_HEVC_Main10_AutoLevel)
            case .chroma444:
                // Symbol exported in VideoToolbox.tbd as kVTProfileLevel_HEVC_Main444_AutoLevel ("HEVC_Main444_AutoLevel")
                profileStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: "HEVC_Main444_AutoLevel" as CFString)
            case .sdr8Bit420, .auto:
                profileStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_HEVC_Main_AutoLevel)
            }
        } else {
            profileStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
        }

        if colorMode != .sdr8Bit420 && profileStatus != noErr {
            VTCompressionSessionInvalidate(session)
            throw NSError(domain: "VelaCapture", code: Int(profileStatus), userInfo: [NSLocalizedDescriptionKey: "HEVC \(colorMode.rawValue) profile unsupported: \(profileStatus)"])
        }

        let prepStatus = VTCompressionSessionPrepareToEncodeFrames(session)
        if colorMode != .sdr8Bit420 && prepStatus != noErr {
            VTCompressionSessionInvalidate(session)
            throw NSError(domain: "VelaCapture", code: Int(prepStatus), userInfo: [NSLocalizedDescriptionKey: "VTCompressionSessionPrepareToEncodeFrames failed for \(colorMode.rawValue): \(prepStatus)"])
        }

        return session
    }

    private func configureEncoder(
        width: Int32,
        height: Int32,
        codec: VelaVideoCodec,
        colorMode: VelaVideoColorMode
    ) throws -> VelaVideoColorMode {
        teardownEncoder()

        let resolvedMode: VelaVideoColorMode
        let session: VTCompressionSession
        if codec == .hevc && (colorMode == .hdr10Bit420 || colorMode == .chroma444) {
            do {
                session = try createCompressionSession(width: width, height: height, codec: codec, colorMode: colorMode)
                resolvedMode = colorMode
            } catch {
                print("[vela-capture] \(colorMode.rawValue) unavailable (\(error.localizedDescription)); falling back to 8-bit 4:2:0")
                session = try createCompressionSession(width: width, height: height, codec: codec, colorMode: .sdr8Bit420)
                resolvedMode = .sdr8Bit420
            }
        } else {
            session = try createCompressionSession(width: width, height: height, codec: codec, colorMode: .sdr8Bit420)
            resolvedMode = .sdr8Bit420
        }

        stateLock.lock()
        self.compressionSession = session
        stateLock.unlock()
        return resolvedMode
    }

    private func teardownEncoder() {
        captureQueue.async { [weak self] in
            self?.idlePolishWorkItem?.cancel()
            self?.idlePolishWorkItem = nil
            self?.lastPixelBuffer = nil
            self?.lastFramePts = .invalid
        }

        stateLock.lock()
        let session = compressionSession
        compressionSession = nil
        stateLock.unlock()

        if let session {
            VTCompressionSessionInvalidate(session)
        }
    }

    public func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        if type == .audio {
            let allowAudio: Bool = stateLock.withLock { self.stream === stream && audioEnabled }
            guard allowAudio else { return }
            audioEncoder.process(sampleBuffer: sampleBuffer)
            return
        }

        guard type == .screen,
              CMSampleBufferIsValid(sampleBuffer),
              let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer)
        else { return }

        // Only encode frames that actually have new display content (zero-fps idle power saving)
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
           let statusRaw = attachments.first?[.status] as? Int,
           let status = SCFrameStatus(rawValue: statusRaw),
           status != .complete {
            return
        }

        stateLock.lock()
        guard self.stream === stream, let session = compressionSession else {
            stateLock.unlock()
            return
        }
        let forceKey = forceNextKeyframe
        forceNextKeyframe = false
        stateLock.unlock()

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        var frameProps: CFDictionary?
        if forceKey {
            frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
        }
        VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: pts,
            duration: .invalid,
            frameProperties: frameProps,
            sourceFrameRefcon: nil,
            infoFlagsOut: nil
        )

        // Schedule a single zero-flash HEVC polish P-frame 140ms after motion settles so the
        // final frame of a scroll/drag sharpens immediately within the identical BT.709 pipeline,
        // then releases the pixel buffer cleanly (0 fps & 0 retained memory while idle).
        idlePolishWorkItem?.cancel()
        lastPixelBuffer = pixelBuffer
        lastFramePts = pts
        let polishWork = DispatchWorkItem { [weak self, weak stream] in
            guard let self, let expectedStream = stream, let buf = self.lastPixelBuffer else { return }
            let basePts = self.lastFramePts
            self.lastPixelBuffer = nil
            self.idlePolishWorkItem = nil

            self.stateLock.lock()
            let activeSession = (self.stream === expectedStream) ? self.compressionSession : nil
            self.stateLock.unlock()
            guard let activeSession else { return }

            let polishPts = basePts.isValid
                ? CMTimeAdd(basePts, CMTime(value: 1, timescale: 30))
                : CMTime(seconds: ProcessInfo.processInfo.systemUptime, preferredTimescale: 600)
            VTCompressionSessionEncodeFrame(
                activeSession,
                imageBuffer: buf,
                presentationTimeStamp: polishPts,
                duration: .invalid,
                frameProperties: nil,
                sourceFrameRefcon: nil,
                infoFlagsOut: nil
            )
        }
        idlePolishWorkItem = polishWork
        captureQueue.asyncAfter(deadline: .now() + .milliseconds(Self.idlePolishDelayMs), execute: polishWork)
    }

    /// Encodes a CGImage to JPEG via ImageIO at the requested lossy quality (`0.0...1.0`).
    public static func encodeJPEG(_ cgImage: CGImage, quality: CGFloat) -> Data? {
        let jpgData = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(jpgData, UTType.jpeg.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, cgImage, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
        guard CGImageDestinationFinalize(dest), jpgData.length > 0 else { return nil }
        return jpgData as Data
    }

    /// Encodes a crisp still frame preferring native WebP (`format=1`, Q94) when supported by
    /// ImageIO, else fast compact JPEG Q93 (`format=3`), falling back to PNG (`format=2`) only
    /// if JPEG encoding fails.
    public static func encodeStillImage(_ cgImage: CGImage) -> (format: UInt8, formatName: String, data: Data)? {
        if supportsWebPEncoding {
            let webpData = NSMutableData()
            if let dest = CGImageDestinationCreateWithData(webpData, "org.webmproject.webp" as CFString, 1, nil) {
                CGImageDestinationAddImage(dest, cgImage, [kCGImageDestinationLossyCompressionQuality: 0.94] as CFDictionary)
                if CGImageDestinationFinalize(dest), webpData.length > 0 {
                    return (1, "WebP", webpData as Data)
                }
            }
        }

        if let jpgData = encodeJPEG(cgImage, quality: 0.93) {
            return (3, "JPEG", jpgData)
        }

        let pngData = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(pngData, UTType.png.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, cgImage, nil)
        guard CGImageDestinationFinalize(dest), pngData.length > 0 else { return nil }
        return (2, "PNG", pngData as Data)
    }

    private static let excludedThumbnailBundleIds: Set<String> = [
        "com.apple.WindowManager",
        "com.apple.dock",
        "com.apple.Wallpaper",
    ]

    /// Strictly on-demand parallel capture of up to 16 visible layer-0 window thumbnails (`>=120x80`)
    /// using `SCScreenshotManager.captureImage`, aspect-fitted within `maxWidth x maxHeight` and
    /// encoded as compact JPEG Q72. Creates zero persistent capture streams.
    public static func captureWindowThumbnails(maxWidth: UInt16, maxHeight: UInt16) async -> [VelaWindowThumbnail] {
        guard let content = try? await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true) else {
            return []
        }

        let clampedMaxW = max(64, min(1024, Int(maxWidth)))
        let clampedMaxH = max(64, min(1024, Int(maxHeight)))

        let eligible: [SCWindow] = content.windows.filter { win in
            guard win.windowLayer == 0, win.isOnScreen else { return false }
            guard win.frame.width >= 120 && win.frame.height >= 80 else { return false }
            let bundleId = win.owningApplication?.bundleIdentifier ?? ""
            if excludedThumbnailBundleIds.contains(bundleId) || bundleId.lowercased().hasPrefix("com.apple.wallpaper") {
                return false
            }
            return true
        }
        let targets = Array(eligible.prefix(16))
        guard !targets.isEmpty else { return [] }

        var indexedResults: [(Int, VelaWindowThumbnail)] = []
        await withTaskGroup(of: (Int, VelaWindowThumbnail)?.self) { group in
            for (idx, scWin) in targets.enumerated() {
                let winId = scWin.windowID
                let winW = max(1.0, Double(scWin.frame.width))
                let winH = max(1.0, Double(scWin.frame.height))
                let ratio = min(Double(clampedMaxW) / winW, Double(clampedMaxH) / winH, 2.0)
                let targetW = max(2, Int((winW * ratio).rounded()) & ~1)
                let targetH = max(2, Int((winH * ratio).rounded()) & ~1)

                group.addTask {
                    let filter = SCContentFilter(desktopIndependentWindow: scWin)
                    let cfg = SCStreamConfiguration()
                    cfg.width = targetW
                    cfg.height = targetH
                    cfg.showsCursor = false
                    cfg.scalesToFit = true
                    cfg.capturesAudio = false

                    guard let cgImage = try? await SCScreenshotManager.captureImage(contentFilter: filter, configuration: cfg),
                          let jpegData = Self.encodeJPEG(cgImage, quality: 0.72)
                    else { return nil }

                    let thumb = VelaWindowThumbnail(
                        windowId: winId,
                        width: UInt16(clamping: cgImage.width),
                        height: UInt16(clamping: cgImage.height),
                        jpegBase64: jpegData.base64EncodedString()
                    )
                    return (idx, thumb)
                }
            }

            for await item in group {
                if let item {
                    indexedResults.append(item)
                }
            }
        }

        indexedResults.sort { $0.0 < $1.0 }
        return indexedResults.map { $0.1 }
    }

    fileprivate func handleEncodedSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard CMSampleBufferDataIsReady(sampleBuffer),
              let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer)
        else { return }

        let isKeyframe: Bool = {
            guard let arr = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]],
                  let first = arr.first else { return true }
            let notSync = (first[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
            return !notSync
        }()

        stateLock.lock()
        var shouldLogFirstKeyframe = false
        if isKeyframe {
            gopId &+= 1
            if !loggedFirstKeyframe {
                loggedFirstKeyframe = true
                shouldLogFirstKeyframe = true
            }
        }
        frameId &+= 1
        let curGop = gopId
        let curFrame = frameId
        let curCodec = codec
        let curW = width
        let curH = height
        let curColorMode = activeColorModeStorage
        stateLock.unlock()

        // Convert AVCC/HVCC 4-byte length-prefixed NALUs to Annex-B using a pre-allocated reusable buffer
        // to eliminate per-frame heap thrashing at 120fps.
        var totalLen = 0
        var rawPtr: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(dataBuffer, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &rawPtr) == noErr,
              let basePtr = rawPtr else { return }

        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs = UInt64(max(0, CMTimeGetSeconds(pts) * 1_000_000.0))
        let flags: UInt8 = (isKeyframe ? Self.videoFlagKeyframe : 0x00) | Self.videoColorFlags(for: curColorMode, codec: curCodec)

        annexBLock.lock()
        reusableAnnexB.removeAll(keepingCapacity: true)
        reusableAnnexB.reserveCapacity(max(256 * 1024, totalLen + 256))

        // Prepend VPS/SPS/PPS in Annex-B format on every keyframe so MediaCodec can recover immediately.
        if isKeyframe, let fmt = CMSampleBufferGetFormatDescription(sampleBuffer) {
            if curCodec == .hevc {
                var paramCount = 0
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil)
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size = 0
                    if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr,
                       let ptr {
                        reusableAnnexB.append(contentsOf: startCode)
                        reusableAnnexB.append(ptr, count: size)
                    }
                }
            } else {
                var paramCount = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil)
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size = 0
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr,
                       let ptr {
                        reusableAnnexB.append(contentsOf: startCode)
                        reusableAnnexB.append(ptr, count: size)
                    }
                }
            }
        }

        var offset = 0
        while offset + 4 <= totalLen {
            let b0 = UInt32(UInt8(bitPattern: basePtr[offset]))
            let b1 = UInt32(UInt8(bitPattern: basePtr[offset + 1]))
            let b2 = UInt32(UInt8(bitPattern: basePtr[offset + 2]))
            let b3 = UInt32(UInt8(bitPattern: basePtr[offset + 3]))
            let nalLen = Int((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
            offset += 4
            guard nalLen > 0, offset + nalLen <= totalLen else { break }
            reusableAnnexB.append(contentsOf: startCode)
            reusableAnnexB.append(UnsafeRawPointer(basePtr.advanced(by: offset)).assumingMemoryBound(to: UInt8.self), count: nalLen)
            offset += nalLen
        }

        let payload = reusableAnnexB
        let payloadCount = payload.count
        annexBLock.unlock()

        callbacks.onVideo(curGop, curFrame, ptsUs, curW, curH, curCodec, flags, payload)
        if shouldLogFirstKeyframe {
            print("[vela-capture] First keyframe sent gop=\(curGop) frame=\(curFrame) \(curW)x\(curH) codec=\(curCodec.rawValue) mode=\(curColorMode.rawValue) bytes=\(payloadCount)")
        }
    }

    public func stream(_ stream: SCStream, didStopWithError error: any Error) {
        print("[vela-capture] SCStream stopped with error: \(error)")
    }
}

private func vtOutputCallback(
    outputCallbackRefCon: UnsafeMutableRawPointer?,
    sourceFrameRefCon: UnsafeMutableRawPointer?,
    status: OSStatus,
    infoFlags: VTEncodeInfoFlags,
    sampleBuffer: CMSampleBuffer?
) {
    guard status == noErr, let refcon = outputCallbackRefCon, let sampleBuffer else { return }
    let pipeline = Unmanaged<CapturePipeline>.fromOpaque(refcon).takeUnretainedValue()
    pipeline.handleEncodedSampleBuffer(sampleBuffer)
}
