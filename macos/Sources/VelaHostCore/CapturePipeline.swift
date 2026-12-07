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
}

/// Captures a target display via ScreenCaptureKit, encodes motion frames with VideoToolbox
/// (HEVC/H.264 4:2:0 low-latency), and emits a crisp WebP/JPEG Q93 still overlay after
/// 380ms idle (Hybrid Still-Sharpness).
public final class CapturePipeline: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let callbacks: EncodedVideoCallback
    private let captureQueue = DispatchQueue(label: "app.vela.capture", qos: .userInteractive)
    private let stillQueue = DispatchQueue(label: "app.vela.still", qos: .utility)
    private let stateLock = NSLock()

    private var stream: SCStream?
    private var compressionSession: VTCompressionSession?
    private var codec: VelaVideoCodec = .hevc
    private var width: UInt16 = 1260
    private var height: UInt16 = 2800
    private var bitrateKbps: UInt32 = 12_000
    private var targetFps: Int = 60

    private var gopId: UInt32 = 1
    private var frameId: UInt32 = 0
    private var forceNextKeyframe = true
    private var loggedFirstKeyframe = false

    // Hybrid Still-Sharpness state: hold latest CVPixelBuffer, fire crisp still image after 380ms idle.
    private var latestPixelBuffer: CVPixelBuffer?
    private var stillWorkItem: DispatchWorkItem?
    private let ciContext = CIContext(options: [.useSoftwareRenderer: false])

    /// Checked once per process whether this macOS ImageIO runtime supports native WebP encoding.
    public static let supportsWebPEncoding: Bool = {
        let types = (CGImageDestinationCopyTypeIdentifiers() as? [String]) ?? []
        return types.contains("org.webmproject.webp")
    }()

    public init(callbacks: EncodedVideoCallback) {
        self.callbacks = callbacks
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
        // Preserve wide color gamut (Display P3) when available
        config.colorSpaceName = CGColorSpace.displayP3

        let scStream = SCStream(filter: filter, configuration: config, delegate: self)
        try scStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: captureQueue)
        try await scStream.startCapture()

        stateLock.withLock {
            self.stream = scStream
        }
    }

    public func stop() async {
        let oldStream: SCStream? = stateLock.withLock {
            let s = stream
            stream = nil
            stillWorkItem?.cancel()
            stillWorkItem = nil
            latestPixelBuffer = nil
            return s
        }

        if let oldStream {
            try? await oldStream.stopCapture()
        }
        teardownEncoder()
    }

    public func requestKeyframe() {
        stateLock.lock()
        forceNextKeyframe = true
        stateLock.unlock()
    }

    public func updateBitrate(kbps: UInt32, fps: UInt8) {
        stateLock.lock()
        self.bitrateKbps = kbps
        self.targetFps = Int(max(15, min(60, fps)))
        let session = self.compressionSession
        stateLock.unlock()

        if let session {
            let bps = Int(kbps) * 1000
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: bps as CFNumber)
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
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: 180 as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: 3.0 as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: (Int(bitrateKbps) * 1000) as CFNumber)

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
        stateLock.lock()
        let session = compressionSession
        compressionSession = nil
        stateLock.unlock()

        if let session {
            VTCompressionSessionInvalidate(session)
        }
    }

    public func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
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
        latestPixelBuffer = pixelBuffer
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
    }

    private func scheduleStillSharpnessFrame(gopId: UInt32, frameId: UInt32) {
        stateLock.lock()
        stillWorkItem?.cancel()
        let item = DispatchWorkItem { [weak self] in
            self?.emitCrispStillFrame(gopId: gopId, frameId: frameId)
        }
        stillWorkItem = item
        stateLock.unlock()
        stillQueue.asyncAfter(deadline: .now() + 0.38, execute: item)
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

    /// Emits a crisp WebP/JPEG still frame after 380ms idle so text stays razor-sharp without 4:4:4 SW decode.
    private func emitCrispStillFrame(gopId: UInt32, frameId: UInt32) {
        stateLock.lock()
        guard self.gopId == gopId, self.frameId == frameId, let pb = latestPixelBuffer else {
            stateLock.unlock()
            return
        }
        let w = width
        let h = height
        stateLock.unlock()

        let ciImage = CIImage(cvPixelBuffer: pb)
        guard let cgImage = ciContext.createCGImage(ciImage, from: ciImage.extent),
              let encoded = Self.encodeStillImage(cgImage)
        else { return }

        callbacks.onStill(gopId, frameId, w, h, encoded.format, encoded.data)
        print("[vela-capture] Still frame sent gop=\(gopId) frame=\(frameId) \(w)x\(h) fmt=\(encoded.formatName) bytes=\(encoded.data.count)")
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
        scheduleStillSharpnessFrame(gopId: curGop, frameId: curFrame)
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
