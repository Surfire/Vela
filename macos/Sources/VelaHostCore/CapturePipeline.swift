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

/// Captures a target display via ScreenCaptureKit and encodes motion frames with VideoToolbox
/// (HEVC/H.264 4:2:0 low-latency) using a unified sRGB / ITU-R BT.709 Full-Range color pipeline.
public final class CapturePipeline: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    public nonisolated(unsafe) static let preferredColorSpaceName: CFString = CGColorSpace.sRGB
    public static let initialBitrateKbps: UInt32 = 20_000
    public static let minBitrateKbps: UInt32 = 2_000
    public static let maxBitrateKbps: UInt32 = 25_000
    public static let maxKeyFrameIntervalFrames: Int = 600
    public static let maxKeyFrameIntervalSeconds: Double = 10.0
    public static let idlePolishDelayMs: Int = 140
    public static let autoStillOverlayEnabled = false

    /// Clamps requested ABR bitrate into the supported macOS encoder range (`2_000...25_000` kbps).
    public static func clampBitrateKbps(_ kbps: UInt32) -> UInt32 {
        max(minBitrateKbps, min(maxBitrateKbps, kbps))
    }

    private let callbacks: EncodedVideoCallback
    private let captureQueue = DispatchQueue(label: "app.vela.capture", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "app.vela.audio", qos: .userInteractive)
    private let audioEncoder: AudioCaptureEncoder
    private let stateLock = NSLock()

    private var stream: SCStream?
    private var compressionSession: VTCompressionSession?
    private var codec: VelaVideoCodec = .hevc
    private var width: UInt16 = 1260
    private var height: UInt16 = 2800
    private var bitrateKbps: UInt32 = CapturePipeline.initialBitrateKbps
    private var targetFps: Int = 60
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

    public func start(displayID: CGDirectDisplayID, width: UInt16, height: UInt16, codec: VelaVideoCodec) async throws {
        await stop()

        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        guard let scDisplay = content.displays.first(where: { $0.displayID == displayID }) ?? content.displays.first else {
            throw NSError(domain: "VelaCapture", code: -1, userInfo: [NSLocalizedDescriptionKey: "Display \(displayID) not found in SCShareableContent"])
        }

        stateLock.withLock {
            self.codec = codec
            self.width = width
            self.height = height
            self.gopId &+= 1
            self.frameId = 0
            self.forceNextKeyframe = true
            self.loggedFirstKeyframe = false
        }

        try configureEncoder(width: Int32(width), height: Int32(height), codec: codec)

        let filter = SCContentFilter(display: scDisplay, excludingWindows: [])
        let config = SCStreamConfiguration()
        config.width = Int(width)
        config.height = Int(height)
        config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(targetFps))
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        config.showsCursor = true
        config.queueDepth = 3
        // Unify capture to sRGB / ITU-R BT.709 Full-Range so VideoToolbox VUI & Android MediaCodec match 1:1
        config.colorSpaceName = Self.preferredColorSpaceName
        // Native 48kHz stereo system audio capture (processed on dedicated audioQueue, zero video contention)
        config.capturesAudio = true
        config.sampleRate = Int(AudioCaptureEncoder.targetSampleRate)
        config.channelCount = Int(AudioCaptureEncoder.targetChannels)
        config.excludesCurrentProcessAudio = true

        audioEncoder.reset()
        let scStream = SCStream(filter: filter, configuration: config, delegate: self)
        try scStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: captureQueue)
        try scStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue)
        try await scStream.startCapture()

        stateLock.withLock {
            self.stream = scStream
        }
    }

    public func stop() async {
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

    public func requestKeyframe() {
        stateLock.lock()
        forceNextKeyframe = true
        stateLock.unlock()
    }

    @discardableResult
    public func updateBitrate(kbps: UInt32, fps: UInt8) -> Bool {
        let clampedKbps = Self.clampBitrateKbps(kbps)
        let clampedFps = Int(max(15, min(60, fps)))
        stateLock.lock()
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

    private func configureEncoder(width: Int32, height: Int32, codec: VelaVideoCodec) throws {
        teardownEncoder()

        let codecType: CMVideoCodecType = (codec == .hevc) ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        let encoderSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true,
            kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true,
        ]

        var sessionOut: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: codecType,
            encoderSpecification: encoderSpec as CFDictionary,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: vtOutputCallback,
            refcon: Unmanaged.passUnretained(self).toOpaque(),
            compressionSessionOut: &sessionOut
        )
        guard status == noErr, let session = sessionOut else {
            throw NSError(domain: "VelaCapture", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "VTCompressionSessionCreate failed: \(status)"])
        }

        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: 1 as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: targetFps as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: Self.maxKeyFrameIntervalFrames as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: Self.maxKeyFrameIntervalSeconds as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: (Int(bitrateKbps) * 1000) as CFNumber)
        Self.applyUnifiedColorProperties(to: session)

        if codec == .hevc {
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_HEVC_Main_AutoLevel)
        } else {
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
        }

        VTCompressionSessionPrepareToEncodeFrames(session)

        stateLock.lock()
        self.compressionSession = session
        stateLock.unlock()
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
            guard isAudioEnabled else { return }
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
        guard let session = compressionSession else {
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
        let polishWork = DispatchWorkItem { [weak self] in
            guard let self, let buf = self.lastPixelBuffer else { return }
            let basePts = self.lastFramePts
            self.lastPixelBuffer = nil
            self.idlePolishWorkItem = nil

            self.stateLock.lock()
            let activeSession = self.compressionSession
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
        stateLock.unlock()

        var annexB = Data()
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]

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
                        annexB.append(contentsOf: startCode)
                        annexB.append(ptr, count: size)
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
                        annexB.append(contentsOf: startCode)
                        annexB.append(ptr, count: size)
                    }
                }
            }
        }

        // Convert AVCC/HVCC 4-byte length-prefixed NALUs to Annex-B
        var totalLen = 0
        var rawPtr: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(dataBuffer, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &rawPtr) == noErr,
              let basePtr = rawPtr else { return }

        var offset = 0
        while offset + 4 <= totalLen {
            let b0 = UInt32(UInt8(bitPattern: basePtr[offset]))
            let b1 = UInt32(UInt8(bitPattern: basePtr[offset + 1]))
            let b2 = UInt32(UInt8(bitPattern: basePtr[offset + 2]))
            let b3 = UInt32(UInt8(bitPattern: basePtr[offset + 3]))
            let nalLen = Int((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
            offset += 4
            guard nalLen > 0, offset + nalLen <= totalLen else { break }
            annexB.append(contentsOf: startCode)
            annexB.append(UnsafeRawPointer(basePtr.advanced(by: offset)).assumingMemoryBound(to: UInt8.self), count: nalLen)
            offset += nalLen
        }

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs = UInt64(max(0, CMTimeGetSeconds(pts) * 1_000_000.0))
        let flags: UInt8 = isKeyframe ? 0x01 : 0x00

        callbacks.onVideo(curGop, curFrame, ptsUs, curW, curH, curCodec, flags, annexB)
        if shouldLogFirstKeyframe {
            print("[vela-capture] First keyframe sent gop=\(curGop) frame=\(curFrame) \(curW)x\(curH) codec=\(curCodec.rawValue) bytes=\(annexB.count)")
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
