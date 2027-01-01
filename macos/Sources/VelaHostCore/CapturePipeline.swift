import CoreGraphics
import CoreImage
import CoreMedia
import CoreVideo
import CVelaCore
import Foundation
import ImageIO
import os
@preconcurrency import ScreenCaptureKit
import UniformTypeIdentifiers
import VideoToolbox

public typealias EncodedVideoHandler = @Sendable (
    _ gopId: UInt32,
    _ frameId: UInt32,
    _ ptsUs: UInt64,
    _ width: UInt16,
    _ height: UInt16,
    _ codec: VelaVideoCodec,
    _ flags: UInt8,
    _ annexB: Data
) -> Void

public typealias EncodedVideoBufferHandler = @Sendable (
    _ gopId: UInt32,
    _ frameId: UInt32,
    _ ptsUs: UInt64,
    _ width: UInt16,
    _ height: UInt16,
    _ codec: VelaVideoCodec,
    _ flags: UInt8,
    _ annexB: UnsafeBufferPointer<UInt8>
) -> Void

public struct EncodedVideoCallback: Sendable {
    public typealias DataVideoHandler = EncodedVideoHandler
    public typealias BorrowedVideoHandler = EncodedVideoBufferHandler

    public let onVideo: EncodedVideoHandler?
    public let onVideoBuffer: EncodedVideoBufferHandler?
    public var onVideoBorrowed: BorrowedVideoHandler? { onVideoBuffer }
    public let onStill: @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ width: UInt16, _ height: UInt16, _ format: UInt8, _ payload: Data) -> Void
    public let onAudio: EncodedAudioHandler?
    public let onAudioPcm: PcmAudioHandler?

    public init(
        onVideo: @escaping EncodedVideoHandler,
        onStill: @escaping @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ width: UInt16, _ height: UInt16, _ format: UInt8, _ payload: Data) -> Void,
        onAudio: EncodedAudioHandler? = nil,
        onAudioPcm: PcmAudioHandler? = nil
    ) {
        self.onVideo = onVideo
        self.onVideoBuffer = nil
        self.onStill = onStill
        self.onAudio = onAudio
        self.onAudioPcm = onAudioPcm
    }

    /// Direct single-copy video callback receiving a borrowed Annex-B byte view held under
    /// `CapturePipeline.annexBLock`. Callers MUST perform only non-blocking, non-reentrant handoff
    /// (such as `vela_server_send_video_ex`) and must not retain the buffer pointer after return.
    public init(
        onVideoBuffer: @escaping EncodedVideoBufferHandler,
        onStill: @escaping @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ width: UInt16, _ height: UInt16, _ format: UInt8, _ payload: Data) -> Void,
        onAudio: EncodedAudioHandler? = nil,
        onAudioPcm: PcmAudioHandler? = nil
    ) {
        self.onVideo = nil
        self.onVideoBuffer = onVideoBuffer
        self.onStill = onStill
        self.onAudio = onAudio
        self.onAudioPcm = onAudioPcm
    }

    public init(
        onVideoBorrowed: @escaping BorrowedVideoHandler,
        onStill: @escaping @Sendable (_ gopId: UInt32, _ frameId: UInt32, _ width: UInt16, _ height: UInt16, _ format: UInt8, _ payload: Data) -> Void,
        onAudio: EncodedAudioHandler? = nil,
        onAudioPcm: PcmAudioHandler? = nil
    ) {
        self.init(onVideoBuffer: onVideoBorrowed, onStill: onStill, onAudio: onAudio, onAudioPcm: onAudioPcm)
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

/// Pure, zero-LAN-tax closed-loop VideoToolbox rate governor.
///
/// Apple Silicon hardware HEVC ignores `kVTCompressionPropertyKey_DataRateLimits` after brief
/// static pauses (VBV bucket explosion), occasionally bursting 5x–10x above ABR's target bitrate
/// and collapsing 5G/TUN/relay links. This governor tracks actual encoded bytes over a sliding
/// 500ms window:
/// Lightweight transient VBV burst-overshoot clamp for macOS VideoToolbox:
/// - High-bandwidth LAN (`targetBitrateKbps >= 25_000`): 0-tax transparent (`scale = 1.0`).
/// - Constrained links (`targetBitrateKbps < 25_000`): ONLY engages when actual 500ms output
///   genuinely busts past `1.45x` target (leaving `FramePacer`, ingress pacer-queue backpressure,
///   and tight `0.20s` `DataRateLimits` to absorb ordinary GOP/IDR variance), clamping `scaleFactor`
///   gently at `>= 0.75x` and NEVER secretly lowering `ExpectedFrameRate` behind `UnifiedRateController`.
public struct AdaptiveEncoderRateGovernor: Sendable, Equatable {
    public static let lanBypassThresholdKbps: UInt32 = 25_000
    public static let windowNs: UInt64 = 500_000_000
    public static let overshootRatioThreshold: Double = 1.45
    public static let relaxRatioThreshold: Double = 0.95
    public static let minScaleFactor: Double = 0.75
    public static let maxScaleFactor: Double = 1.0
    public static let minGovernedFps: Int = 15
    public static let minEffectiveBitrateKbps: UInt32 = 1_200
    public static let minAdjustmentIntervalNs: UInt64 = 100_000_000
    /// Grace window (250ms) after an ABR downward target step so frames already encoded under
    /// the prior higher bitrate budget do not trigger double-penalization against the new target.
    public static let stepDownGraceNs: UInt64 = 250_000_000

    public struct Decision: Sendable, Equatable {
        public let effectiveBitrateKbps: UInt32
        public let effectiveFps: Int
        public let actualEncodedKbps: UInt32
        public let scaleFactor: Double
        public let isGoverning: Bool
        public let shouldApplyEncoderRate: Bool
    }

    private struct Sample: Sendable, Equatable {
        let timestampNs: UInt64
        let byteCount: Int
    }

    private var samples: [Sample] = []
    private var headIndex: Int = 0
    private var windowBytes: Int = 0
    public private(set) var scaleFactor: Double = 1.0
    private var lastAdjustmentNs: UInt64 = 0
    private var lastAppliedEffectiveKbps: UInt32 = 0
    private var lastTargetBitrateKbps: UInt32 = 0
    private var stepDownGraceUntilNs: UInt64 = 0

    public init() {
        samples.reserveCapacity(64)
    }

    public mutating func reset() {
        samples.removeAll(keepingCapacity: true)
        headIndex = 0
        windowBytes = 0
        scaleFactor = Self.maxScaleFactor
        lastAdjustmentNs = 0
        lastAppliedEffectiveKbps = 0
        lastTargetBitrateKbps = 0
        stepDownGraceUntilNs = 0
    }

    private mutating func prune(nowNs: UInt64) {
        if let last = samples.last, nowNs < last.timestampNs {
            samples.removeAll(keepingCapacity: true)
            headIndex = 0
            windowBytes = 0
            lastAdjustmentNs = 0
            return
        }
        while headIndex < samples.count {
            let sample = samples[headIndex]
            if nowNs > sample.timestampNs && (nowNs - sample.timestampNs) > Self.windowNs {
                windowBytes = max(0, windowBytes - sample.byteCount)
                headIndex += 1
            } else {
                break
            }
        }
        if headIndex >= 64 && headIndex * 2 >= samples.count {
            samples.removeFirst(headIndex)
            headIndex = 0
        }
    }

    private func computeWindowKbps() -> UInt32 {
        guard windowBytes > 0 else { return 0 }
        let windowSec = Double(Self.windowNs) / 1_000_000_000.0
        let kbps = (Double(windowBytes) * 8.0 / windowSec) / 1000.0
        return UInt32(min(Double(UInt32.max), max(0.0, kbps.rounded())))
    }

    public mutating func actualEncodedKbps(atNowNs nowNs: UInt64) -> UInt32 {
        prune(nowNs: nowNs)
        return computeWindowKbps()
    }

    public func effectiveBitrateKbps(forTargetBitrateKbps targetBitrateKbps: UInt32) -> UInt32 {
        if targetBitrateKbps >= Self.lanBypassThresholdKbps {
            return targetBitrateKbps
        }
        let scaled = UInt32((Double(targetBitrateKbps) * scaleFactor).rounded())
        return max(Self.minEffectiveBitrateKbps, min(targetBitrateKbps, scaled))
    }

    public func effectiveFps(forTargetFps targetFps: Int, targetBitrateKbps _: UInt32) -> Int {
        // Single-source-of-truth FPS: `UnifiedRateController` owns frame rate across both
        // `StreamPerFrame` and `VelaRtc`; the VBV overshoot clamp never secretly slashes FPS.
        return max(Self.minGovernedFps, min(120, targetFps))
    }

    public mutating func onTargetChanged(
        targetBitrateKbps: UInt32,
        targetFps: Int,
        nowNs: UInt64
    ) -> Decision {
        prune(nowNs: nowNs)
        let previousTarget = lastTargetBitrateKbps
        lastTargetBitrateKbps = targetBitrateKbps
        if targetBitrateKbps >= Self.lanBypassThresholdKbps {
            let actualKbps = computeWindowKbps()
            scaleFactor = Self.maxScaleFactor
            lastAdjustmentNs = nowNs
            stepDownGraceUntilNs = 0
            lastAppliedEffectiveKbps = targetBitrateKbps
            return Decision(
                effectiveBitrateKbps: targetBitrateKbps,
                effectiveFps: max(Self.minGovernedFps, min(120, targetFps)),
                actualEncodedKbps: actualKbps,
                scaleFactor: scaleFactor,
                isGoverning: false,
                shouldApplyEncoderRate: true
            )
        }
        // When ABR itself steps target bitrate DOWN (e.g. 9098k -> 2829k -> 2044k), flush the
        // stale higher-target sliding window and grant VideoToolbox a brief reaction grace so
        // pre-backoff frames never double-penalize the new target. Preserve mild pre-damping
        // (`max(scaleFactor, 0.85)`) if the governor was already active instead of disarming to 1.0.
        if previousTarget > 0 && targetBitrateKbps < previousTarget {
            samples.removeAll(keepingCapacity: true)
            headIndex = 0
            windowBytes = 0
            stepDownGraceUntilNs = nowNs &+ Self.stepDownGraceNs
            lastAdjustmentNs = nowNs
            if UInt64(targetBitrateKbps) * 100 <= UInt64(previousTarget) * 85 {
                scaleFactor = max(scaleFactor, 0.85)
            }
        }
        let actualKbps = computeWindowKbps()
        let effKbps = effectiveBitrateKbps(forTargetBitrateKbps: targetBitrateKbps)
        let effFps = effectiveFps(forTargetFps: targetFps, targetBitrateKbps: targetBitrateKbps)
        lastAppliedEffectiveKbps = effKbps
        return Decision(
            effectiveBitrateKbps: effKbps,
            effectiveFps: effFps,
            actualEncodedKbps: actualKbps,
            scaleFactor: scaleFactor,
            isGoverning: scaleFactor < 0.999,
            shouldApplyEncoderRate: true
        )
    }

    public mutating func recordEncodedFrame(
        byteCount: Int,
        nowNs: UInt64,
        targetBitrateKbps: UInt32,
        targetFps: Int
    ) -> Decision {
        prune(nowNs: nowNs)
        let clampedBytes = max(0, byteCount)
        if clampedBytes > 0 {
            samples.append(Sample(timestampNs: nowNs, byteCount: clampedBytes))
            windowBytes += clampedBytes
        }
        let actualKbps = computeWindowKbps()

        if targetBitrateKbps >= Self.lanBypassThresholdKbps {
            let needsRestore = (scaleFactor < 0.999)
                || (lastAppliedEffectiveKbps > 0 && lastAppliedEffectiveKbps != targetBitrateKbps)
            scaleFactor = Self.maxScaleFactor
            if needsRestore {
                lastAppliedEffectiveKbps = targetBitrateKbps
                lastAdjustmentNs = nowNs
            }
            return Decision(
                effectiveBitrateKbps: targetBitrateKbps,
                effectiveFps: max(Self.minGovernedFps, min(120, targetFps)),
                actualEncodedKbps: actualKbps,
                scaleFactor: scaleFactor,
                isGoverning: false,
                shouldApplyEncoderRate: needsRestore
            )
        }

        let ratio = Double(actualKbps) / Double(max(1, targetBitrateKbps))
        let inStepDownGrace = stepDownGraceUntilNs > 0 && nowNs < stepDownGraceUntilNs
        let canAdjust = !inStepDownGrace
            && ((lastAdjustmentNs == 0)
                || (nowNs >= lastAdjustmentNs && (nowNs - lastAdjustmentNs) >= Self.minAdjustmentIntervalNs))
        if canAdjust {
            if ratio > Self.overshootRatioThreshold {
                let stepFactor = max(0.70, min(0.90, 1.0 / ratio))
                scaleFactor = max(Self.minScaleFactor, scaleFactor * stepFactor)
                lastAdjustmentNs = nowNs
            } else if ratio <= Self.relaxRatioThreshold && scaleFactor < Self.maxScaleFactor {
                // Static-screen silence (`actualKbps < 0.35 * effectiveKbps`) does not prove
                // VideoToolbox will stay disciplined during high-motion scrolling; only relax
                // `scaleFactor` upward on active, disciplined motion.
                let currentEffKbps = effectiveBitrateKbps(forTargetBitrateKbps: targetBitrateKbps)
                let activeMotionFloorKbps = UInt32((Double(currentEffKbps) * 0.35).rounded())
                if actualKbps >= activeMotionFloorKbps {
                    let elapsedSteps = (lastAdjustmentNs > 0 && nowNs > lastAdjustmentNs)
                        ? min(2, Int((nowNs - lastAdjustmentNs) / Self.minAdjustmentIntervalNs))
                        : 1
                    scaleFactor = min(Self.maxScaleFactor, scaleFactor + 0.08 * Double(max(1, elapsedSteps)))
                    lastAdjustmentNs = nowNs
                }
            }
        }

        let effKbps = effectiveBitrateKbps(forTargetBitrateKbps: targetBitrateKbps)
        let effFps = effectiveFps(forTargetFps: targetFps, targetBitrateKbps: targetBitrateKbps)
        let deltaThreshold = max(100, targetBitrateKbps / 25)
        let returnedToTarget = (effKbps == targetBitrateKbps && lastAppliedEffectiveKbps != targetBitrateKbps)
        let deltaLargeEnough = (lastAppliedEffectiveKbps == 0)
            || (UInt32(abs(Int(effKbps) - Int(lastAppliedEffectiveKbps))) >= deltaThreshold)
        let shouldApply = (effKbps != lastAppliedEffectiveKbps) && (returnedToTarget || deltaLargeEnough)
        if shouldApply {
            lastAppliedEffectiveKbps = effKbps
        }

        return Decision(
            effectiveBitrateKbps: effKbps,
            effectiveFps: effFps,
            actualEncodedKbps: actualKbps,
            scaleFactor: scaleFactor,
            isGoverning: scaleFactor < 0.999,
            shouldApplyEncoderRate: shouldApply
        )
    }
}

/// BPP-aware in-place Dynamic Resolution & Frame-Rate Scaling advice.
public struct VelaBppDrsAdvice: Sendable, Equatable {
    public let targetFps: Int
    public let maxLongEdge: Int
    public let width: UInt16
    public let height: UInt16
    public let bppMillibits: UInt32
}

/// MIT Axiomatic BPP-aware Dynamic Resolution Scaling (DRS) controller for macOS Host:
/// - Targets `>= 0.035 BPP` (`35` millibits/px) on active motion.
/// Priority policy for BPP-driven dynamic resolution/FPS scaling (1:1 parity with Rust `BppDrsPriority`).
public enum VelaBppDrsPriority: Sendable, Equatable {
    /// Desktop/productivity default: step FPS (`base -> 60 -> 30`) before reducing spatial resolution.
    case sharpness
    /// Gaming/motion parity: preserve 60fps across spatial rungs (`base -> 1920 -> 1600 -> 1280`)
    /// with 4s single-jump downscale and 15s / 52 mBPP upscale deadband before dropping to 30fps.
    case smoothMotion
}

/// - Steps FPS (`base -> 60 -> 30`) strictly BEFORE spatial scale (`base -> 1920 -> 1600 -> 1280`)
///   in `.sharpness` mode, or preserves 60fps across spatial rungs in `.smoothMotion` mode.
/// - Fast downscale hysteresis (`2.5s` sharpness / `4.0s` smoothMotion), conservative upscale hysteresis
///   (`12.0s` sharpness / `15.0s` + `52 mBPP` smoothMotion).
/// - NEVER downscales spatial resolution when `isStaticText == true` so static desktop text stays native-crisp.
public struct VelaBppDrsController: Sendable, Equatable {
    public static let targetBppMillibits: UInt32 = 35
    public static let smoothMotionUpscaleMinBppMillibits: UInt32 = 52
    public static let lanBypassThresholdKbps: UInt32 = 25_000
    public static let downscaleHysteresisNs: UInt64 = 2_500_000_000
    public static let smoothMotionDownscaleHysteresisNs: UInt64 = 4_000_000_000
    public static let upscaleHysteresisNs: UInt64 = 12_000_000_000
    public static let smoothMotionUpscaleHysteresisNs: UInt64 = 15_000_000_000
    public static let spatialLongEdgeRungs: [Int] = [1920, 1600, 1280]
    public static let fpsRungs: [Int] = [60, 30]

    public private(set) var baseWidth: Int
    public private(set) var baseHeight: Int
    public private(set) var baseFps: Int
    public private(set) var priority: VelaBppDrsPriority

    private var currentFps: Int
    private var currentMaxLongEdge: Int
    private var pendingDirection: Int = 0 // -1 downscale, +1 upscale, 0 none
    private var pendingSinceNs: UInt64 = 0

    public init(baseWidth: Int, baseHeight: Int, baseFps: Int, priority: VelaBppDrsPriority = .sharpness) {
        self.baseWidth = max(16, baseWidth)
        self.baseHeight = max(16, baseHeight)
        self.baseFps = max(30, min(120, baseFps))
        self.priority = priority
        self.currentFps = self.baseFps
        self.currentMaxLongEdge = max(self.baseWidth, self.baseHeight)
    }

    public mutating func setPriority(_ newPriority: VelaBppDrsPriority) {
        guard newPriority != priority else { return }
        priority = newPriority
        pendingDirection = 0
        pendingSinceNs = 0
    }

    public mutating func setBaseGeometry(width: Int, height: Int, fps: Int) {
        let clampedW = max(16, width)
        let clampedH = max(16, height)
        let clampedFps = max(30, min(120, fps))
        self.baseWidth = clampedW
        self.baseHeight = clampedH
        self.baseFps = clampedFps
        self.currentFps = clampedFps
        self.currentMaxLongEdge = max(clampedW, clampedH)
        self.pendingDirection = 0
        self.pendingSinceNs = 0
    }

    public func scaledDimensions(forMaxLongEdge maxLongEdge: Int) -> (width: UInt16, height: UInt16) {
        let baseLong = max(baseWidth, baseHeight)
        let cappedLong = min(baseLong, max(16, maxLongEdge))
        if cappedLong >= baseLong {
            return (UInt16(clamping: baseWidth), UInt16(clamping: baseHeight))
        }
        let scale = Double(cappedLong) / Double(baseLong)
        let w = max(16, Int((Double(baseWidth) * scale).rounded()) & ~1)
        let h = max(16, Int((Double(baseHeight) * scale).rounded()) & ~1)
        return (UInt16(clamping: w), UInt16(clamping: h))
    }

    public static func computeBppMillibits(bitrateKbps: UInt32, width: Int, height: Int, fps: Int) -> UInt32 {
        let pixelsPerSec = Double(max(1, width)) * Double(max(1, height)) * Double(max(1, fps))
        let bitsPerSec = Double(bitrateKbps) * 1000.0
        let millibits = (bitsPerSec / pixelsPerSec) * 1000.0
        return UInt32(min(Double(UInt32.max), max(0.0, millibits.rounded())))
    }

    private func orderedRungs(isStaticText: Bool) -> [(fps: Int, maxLongEdge: Int)] {
        let baseLong = max(baseWidth, baseHeight)
        var spatialCandidates: [Int] = [baseLong]
        if !isStaticText {
            for r in Self.spatialLongEdgeRungs where r < baseLong && !spatialCandidates.contains(r) {
                spatialCandidates.append(r)
            }
        }
        switch priority {
        case .sharpness:
            var fpsCandidates: [Int] = [baseFps]
            for r in Self.fpsRungs where r < baseFps && !fpsCandidates.contains(r) {
                fpsCandidates.append(r)
            }
            var rungs: [(fps: Int, maxLongEdge: Int)] = []
            for fps in fpsCandidates {
                rungs.append((fps, baseLong))
            }
            let lowestFps = fpsCandidates.last ?? 30
            for edge in spatialCandidates.dropFirst() {
                rungs.append((lowestFps, edge))
            }
            return rungs
        case .smoothMotion:
            let smoothFps = max(30, min(60, baseFps))
            var rungs: [(fps: Int, maxLongEdge: Int)] = [(baseFps, baseLong)]
            if smoothFps < baseFps {
                rungs.append((smoothFps, baseLong))
            }
            for edge in spatialCandidates.dropFirst() {
                rungs.append((smoothFps, edge))
            }
            if smoothFps > 30 {
                let lowestEdge = spatialCandidates.last ?? baseLong
                rungs.append((30, lowestEdge))
            }
            return rungs
        }
    }

    private func desiredStep(bitrateKbps: UInt32, isStaticText: Bool) -> (fps: Int, maxLongEdge: Int) {
        let baseLong = max(baseWidth, baseHeight)
        if bitrateKbps >= Self.lanBypassThresholdKbps {
            return (baseFps, baseLong)
        }
        let rungs = orderedRungs(isStaticText: isStaticText)
        for rung in rungs {
            let dims = scaledDimensions(forMaxLongEdge: rung.maxLongEdge)
            let bpp = Self.computeBppMillibits(
                bitrateKbps: bitrateKbps,
                width: Int(dims.width),
                height: Int(dims.height),
                fps: rung.fps
            )
            if bpp >= Self.targetBppMillibits {
                return rung
            }
        }
        return rungs.last ?? (30, baseLong)
    }

    public mutating func update(bitrateKbps: UInt32, isStaticText: Bool, nowNs: UInt64) -> VelaBppDrsAdvice {
        let baseLong = max(baseWidth, baseHeight)
        let desired = desiredStep(bitrateKbps: bitrateKbps, isStaticText: isStaticText)
        let downscaleHoldNs = (priority == .smoothMotion)
            ? Self.smoothMotionDownscaleHysteresisNs
            : Self.downscaleHysteresisNs
        let upscaleHoldNs = (priority == .smoothMotion)
            ? Self.smoothMotionUpscaleHysteresisNs
            : Self.upscaleHysteresisNs

        let isDownscale: Bool
        let isUpscale: Bool
        switch priority {
        case .sharpness:
            isDownscale = (desired.maxLongEdge < currentMaxLongEdge)
                || (desired.maxLongEdge == currentMaxLongEdge && desired.fps < currentFps)
            isUpscale = (desired.maxLongEdge > currentMaxLongEdge)
                || (desired.maxLongEdge == currentMaxLongEdge && desired.fps > currentFps)
        case .smoothMotion:
            let rungs = orderedRungs(isStaticText: false)
            let curIdx = rungs.firstIndex(where: { $0.fps == currentFps && $0.maxLongEdge == currentMaxLongEdge }) ?? 0
            let desIdx = rungs.firstIndex(where: { $0.fps == desired.fps && $0.maxLongEdge == desired.maxLongEdge }) ?? curIdx
            isDownscale = !isStaticText && desIdx > curIdx
            if desIdx < curIdx {
                // SmoothMotion requires >= 52 mBPP deadband at the next higher rung before upscaling.
                let nextHigher = rungs[curIdx - 1]
                let higherDims = scaledDimensions(forMaxLongEdge: nextHigher.maxLongEdge)
                let higherBpp = Self.computeBppMillibits(
                    bitrateKbps: bitrateKbps,
                    width: Int(higherDims.width),
                    height: Int(higherDims.height),
                    fps: nextHigher.fps
                )
                isUpscale = (bitrateKbps >= Self.lanBypassThresholdKbps)
                    || (higherBpp >= Self.smoothMotionUpscaleMinBppMillibits)
            } else {
                isUpscale = false
            }
        }

        if isDownscale {
            if pendingDirection != -1 {
                pendingDirection = -1
                pendingSinceNs = nowNs
            } else if nowNs >= pendingSinceNs && (nowNs - pendingSinceNs) >= downscaleHoldNs {
                currentFps = desired.fps
                currentMaxLongEdge = isStaticText ? baseLong : desired.maxLongEdge
                pendingDirection = 0
                pendingSinceNs = 0
            }
        } else if isUpscale {
            if pendingDirection != 1 {
                pendingDirection = 1
                pendingSinceNs = nowNs
            } else if nowNs >= pendingSinceNs && (nowNs - pendingSinceNs) >= upscaleHoldNs {
                if priority == .smoothMotion && bitrateKbps < Self.lanBypassThresholdKbps {
                    let rungs = orderedRungs(isStaticText: false)
                    if let curIdx = rungs.firstIndex(where: { $0.fps == currentFps && $0.maxLongEdge == currentMaxLongEdge }), curIdx > 0 {
                        let stepUp = rungs[curIdx - 1]
                        currentFps = stepUp.fps
                        currentMaxLongEdge = stepUp.maxLongEdge
                    } else {
                        currentFps = desired.fps
                        currentMaxLongEdge = desired.maxLongEdge
                    }
                } else {
                    currentFps = desired.fps
                    currentMaxLongEdge = desired.maxLongEdge
                }
                pendingDirection = 0
                pendingSinceNs = 0
            }
        } else {
            pendingDirection = 0
            pendingSinceNs = 0
        }

        if isStaticText && currentMaxLongEdge < baseLong && bitrateKbps >= Self.lanBypassThresholdKbps {
            currentMaxLongEdge = baseLong
        }

        let dims = scaledDimensions(forMaxLongEdge: currentMaxLongEdge)
        let bpp = Self.computeBppMillibits(
            bitrateKbps: bitrateKbps,
            width: Int(dims.width),
            height: Int(dims.height),
            fps: currentFps
        )
        return VelaBppDrsAdvice(
            targetFps: currentFps,
            maxLongEdge: currentMaxLongEdge,
            width: dims.width,
            height: dims.height,
            bppMillibits: bpp
        )
    }
}

/// Zero-allocation Swift wrapper over Rust `vela_transport::vision::VisionEngine` via C-ABI POD
/// (`vela_vision_*`), providing Content-Aware Budget & Single-Stream Progressive In-Stream
/// Refinement with guaranteed 1:1 parity across macOS and Windows Hosts.
public struct VelaVisionEngine: @unchecked Sendable {
    public static let lumaGridDim: Int = 16
    public static let lumaGridLen: Int = 256
    public static let lumaSampleMinIntervalNs: UInt64 = 66_000_000
    public static let refinePass1DelayMs: Int = 120
    public static let refinePass2DelayMs: Int = 320

    public static let sceneStatic: UInt8 = UInt8(VELA_VISION_SCENE_STATIC)
    public static let sceneUiLocalEdit: UInt8 = UInt8(VELA_VISION_SCENE_UI_LOCAL_EDIT)
    public static let sceneScrollPan: UInt8 = UInt8(VELA_VISION_SCENE_SCROLL_PAN)
    public static let sceneHighMotion: UInt8 = UInt8(VELA_VISION_SCENE_HIGH_MOTION)
    public static let sceneSceneCut: UInt8 = UInt8(VELA_VISION_SCENE_SCENE_CUT)

    public static let refineNone: UInt8 = UInt8(VELA_VISION_REFINE_NONE)
    public static let refinePass1: UInt8 = UInt8(VELA_VISION_REFINE_PASS1)
    public static let refinePass2: UInt8 = UInt8(VELA_VISION_REFINE_PASS2)

    internal static var ffiStateSize: Int { MemoryLayout<VelaVisionState>.size }
    internal static var ffiStateAlignment: Int { MemoryLayout<VelaVisionState>.alignment }
    internal static var ffiDirectiveSize: Int { MemoryLayout<VelaVisionDirective>.size }
    internal static var ffiDirectiveAlignment: Int { MemoryLayout<VelaVisionDirective>.alignment }

    public struct Directive: Sendable, Equatable {
        public let sceneClass: UInt8
        public let refinePass: UInt8
        public let isRefinementFrame: UInt8
        public let maxQpHint: UInt8
        public let effectiveBitrateKbps: UInt32
        public let maxFrameBytesHint: UInt32
        public let noveltyPermille: UInt16
        public let movedPermille: UInt16

        public init(
            sceneClass: UInt8 = 0,
            refinePass: UInt8 = 0,
            isRefinementFrame: UInt8 = 0,
            maxQpHint: UInt8 = 0,
            effectiveBitrateKbps: UInt32 = CapturePipeline.minBitrateKbps,
            maxFrameBytesHint: UInt32 = 64 * 1024,
            noveltyPermille: UInt16 = 0,
            movedPermille: UInt16 = 0
        ) {
            self.sceneClass = sceneClass
            self.refinePass = refinePass
            self.isRefinementFrame = isRefinementFrame
            self.maxQpHint = maxQpHint
            self.effectiveBitrateKbps = effectiveBitrateKbps
            self.maxFrameBytesHint = maxFrameBytesHint
            self.noveltyPermille = noveltyPermille
            self.movedPermille = movedPermille
        }

        internal init(raw: VelaVisionDirective) {
            self.sceneClass = raw.scene_class
            self.refinePass = raw.refine_pass
            self.isRefinementFrame = raw.is_refinement_frame
            self.maxQpHint = raw.max_qp_hint
            self.effectiveBitrateKbps = raw.effective_bitrate_kbps
            self.maxFrameBytesHint = raw.max_frame_bytes_hint
            self.noveltyPermille = raw.novelty_permille
            self.movedPermille = raw.moved_permille
        }
    }

    private var state = VelaVisionState()

    public init(width: UInt16 = 1920, height: UInt16 = 1080, targetFps: UInt8 = 60) {
        vela_vision_init(&state, width, height, targetFps)
    }

    public mutating func reset() {
        vela_vision_reset(&state)
    }

    public mutating func setGeometry(width: UInt16, height: UInt16, targetFps: UInt8) {
        vela_vision_set_geometry(&state, width, height, targetFps)
    }

    public mutating func onFrameLuma(
        nowNs: Int64,
        luma: [UInt8],
        networkBudgetKbps: UInt32,
        isLan: Bool
    ) -> Directive {
        var raw = VelaVisionDirective()
        guard luma.count >= Self.lumaGridLen else {
            return Directive(raw: raw)
        }
        _ = luma.withUnsafeBufferPointer { buf in
            vela_vision_on_frame_luma(&state, nowNs, buf.baseAddress, networkBudgetKbps, isLan, &raw)
        }
        return Directive(raw: raw)
    }

    public mutating func onFrameRects(
        nowNs: Int64,
        changedPermille: UInt16,
        movedPermille: UInt16,
        networkBudgetKbps: UInt32,
        isLan: Bool
    ) -> Directive {
        var raw = VelaVisionDirective()
        _ = vela_vision_on_frame_rects(&state, nowNs, changedPermille, movedPermille, networkBudgetKbps, isLan, &raw)
        return Directive(raw: raw)
    }

    public mutating func onEncoded(encodedBytes: UInt32, wasKeyframe: Bool, wasRefinement: Bool) {
        vela_vision_on_encoded(&state, encodedBytes, wasKeyframe, wasRefinement)
    }

    public func nextRefineDelayMs(nowNs: Int64) -> Int32 {
        withUnsafePointer(to: state) { vela_vision_next_refine_delay_ms($0, nowNs) }
    }

    public mutating func pollRefine(
        nowNs: Int64,
        networkBudgetKbps: UInt32,
        isLan: Bool,
        pacerQueueDelayMs: UInt32
    ) -> Directive {
        var raw = VelaVisionDirective()
        _ = vela_vision_poll_refine(&state, nowNs, networkBudgetKbps, isLan, pacerQueueDelayMs, &raw)
        return Directive(raw: raw)
    }

    public var lastSceneClass: UInt8 { state.last_scene_class }
    public var needsRefine: Bool { state.needs_refine != 0 }
    public var refineStageDone: UInt8 { state.refine_stage_done }
    public var lastEncodedBytes: UInt32 { state.last_encoded_bytes }
}

/// Captures a target display via ScreenCaptureKit and encodes motion frames with VideoToolbox
/// (HEVC/H.264 8-bit 4:2:0 sRGB/BT.709, or HEVC Main10 / 4:4:4 Display P3 wide-gamut).
public final class CapturePipeline: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    public nonisolated(unsafe) static let preferredColorSpaceName: CFString = CGColorSpace.sRGB
    public nonisolated(unsafe) static let wideGamutColorSpaceName: CFString = CGColorSpace.displayP3
    public static let initialBitrateKbps: UInt32 = 20_000
    public static let minBitrateKbps: UInt32 = 800
    public static let maxBitrateKbps: UInt32 = 25_000
    public static let maxHighRefreshBitrateKbps: UInt32 = 50_000
    public static let maxFrameDelayCount: Int = 0
    public static let dataRateLimitBurstMultiplier: Double = 1.35
    public static let dataRateLimitWindowSeconds: Double = 0.5
    public static let dataRateLimitConstrainedThresholdKbps: UInt32 = 6_000
    public static let dataRateLimitConstrainedBurstMultiplier: Double = 1.15
    public static let dataRateLimitConstrainedWindowSeconds: Double = 0.20
    public static let pacerBackpressureSkipThresholdMs: UInt32 = 38
    public static let pacerBackpressureMaxSkipIntervalNs: UInt64 = 120_000_000
    public static let maxKeyFrameIntervalFrames: Int = 3600
    public static let maxKeyFrameIntervalSeconds: Double = 60.0

    public static let videoFlagKeyframe: UInt8 = 0x01
    public static let videoFlagDisposable: UInt8 = 0x02
    public static let videoFlagTenBit: UInt8 = 0x04
    public static let videoFlagChroma444: UInt8 = 0x08

    /// Clamps requested ABR bitrate into the standard macOS encoder range (`800...25_000` kbps).
    public static func clampBitrateKbps(_ kbps: UInt32) -> UInt32 {
        clampBitrateKbps(kbps, maxKbps: maxBitrateKbps)
    }

    /// Clamps requested ABR bitrate into `800...maxKbps` kbps.
    public static func clampBitrateKbps(_ kbps: UInt32, maxKbps: UInt32) -> UInt32 {
        let upper = max(minBitrateKbps, maxKbps)
        return max(minBitrateKbps, min(upper, kbps))
    }

    /// Computes VideoToolbox `kVTCompressionPropertyKey_DataRateLimits` (`[bytesPerWindow, 0.5]`)
    /// at 1.35x `AverageBitRate` over a 0.5-second VBV window so IDR/motion bursts cannot dump
    /// a full second's byte budget instantaneously onto narrow 5G/WAN buffers.
    public static func dataRateLimits(forBitrateKbps kbps: UInt32) -> [NSNumber] {
        let clamped = max(minBitrateKbps, kbps)
        return dataRateLimits(forEffectiveBitrateKbps: clamped)
    }

    public static let wanEncoderHeadroomThresholdKbps: UInt32 = 18_000
    public static let wanEncoderHeadroomMultiplier: Double = 1.0
    public static let postScrollSettleGapNs: UInt64 = 80_000_000
    public static let postScrollSettleFrameBurstMultiplier: Double = 2.0
    public static let postScrollSettleMaxWireDrainSeconds: Double = 0.12

    /// Computes closed-loop VideoToolbox `(averageBitrateKbps, dataRateLimits)`:
    /// - `UnifiedRateController` already accounts for FEC/pacer overhead on WAN links, so active
    ///   motion passes `effectiveBitrateKbps` straight through (`1.0x`, no redundant `0.85x` cut).
    /// - `< 18 Mbps` post-scroll settle (`>= 80ms` quiet gap): caps the settle burst window to
    ///   `min(2.0 * frame_budget, 0.12s * bitrate)` (`<= 120ms` wire drain) so text converges
    ///   cleanly without slamming `FramePacer` with an 825ms backlog spike.
    public static func encoderBitrateProfile(
        forEffectiveBitrateKbps kbps: UInt32,
        isPostScrollSettle: Bool,
        targetFps: Int = 60
    ) -> (averageBitrateKbps: UInt32, dataRateLimits: [NSNumber]) {
        let clamped = max(AdaptiveEncoderRateGovernor.minEffectiveBitrateKbps, kbps)
        if clamped >= wanEncoderHeadroomThresholdKbps {
            return (clamped, dataRateLimits(forEffectiveBitrateKbps: clamped))
        }
        if isPostScrollSettle {
            let safeFps = Double(max(AdaptiveEncoderRateGovernor.minGovernedFps, min(120, targetFps)))
            let bytesPerSec = Double(clamped) * 1000.0 / 8.0
            let twoFrameBudget = (bytesPerSec / safeFps) * postScrollSettleFrameBurstMultiplier
            let maxDrainBudget = bytesPerSec * postScrollSettleMaxWireDrainSeconds
            let bytesPerWindow = max(1, Int(min(twoFrameBudget, maxDrainBudget).rounded()))
            let windowSec = min(postScrollSettleMaxWireDrainSeconds, 1.0 / safeFps)
            return (clamped, [NSNumber(value: bytesPerWindow), NSNumber(value: windowSec)])
        }
        return (clamped, dataRateLimits(forEffectiveBitrateKbps: clamped))
    }

    /// Computes VideoToolbox `(averageBitrateKbps, dataRateLimits)` for a single-stream progressive
    /// refinement P-frame (`Pass1` / `Pass2`) without recreating `VTCompressionSession`.
    public static func refinementEncoderProperties(
        for directive: VelaVisionEngine.Directive,
        targetFps: Int = 60
    ) -> (averageBitrateKbps: UInt32, dataRateLimits: [NSNumber]) {
        let safeFps = Double(max(AdaptiveEncoderRateGovernor.minGovernedFps, min(120, targetFps)))
        let kbps = max(AdaptiveEncoderRateGovernor.minEffectiveBitrateKbps, directive.effectiveBitrateKbps)
        let bytesPerSec = Double(kbps) * 1000.0 / 8.0
        let maxBytes = max(16 * 1024, Int(directive.maxFrameBytesHint))
        let impliedWindow = Double(maxBytes) / max(1.0, bytesPerSec)
        let windowSec = min(0.20, max(1.0 / safeFps, impliedWindow))
        return (kbps, [NSNumber(value: maxBytes), NSNumber(value: windowSec)])
    }

    /// Samples a sparse 16x16 (256-byte) luma probe directly from a `CVPixelBuffer` with zero heap
    /// allocations when `grid` is pre-allocated to 256 bytes.
    /// Supports 8-bit/10-bit planar YCbCr (Plane 0 `Y`) and packed `32BGRA`.
    public static func sampleSparseLuma16x16(from pixelBuffer: CVPixelBuffer, into grid: inout [UInt8]) -> Bool {
        if grid.count != VelaVisionEngine.lumaGridLen {
            grid = [UInt8](repeating: 0, count: VelaVisionEngine.lumaGridLen)
        }
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        guard width > 0, height > 0 else { return false }

        guard CVPixelBufferLockBaseAddress(pixelBuffer, .readOnly) == kCVReturnSuccess else {
            return false
        }
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, .readOnly) }

        let fmt = CVPixelBufferGetPixelFormatType(pixelBuffer)
        switch fmt {
        case kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
             kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
             kCVPixelFormatType_444YpCbCr8BiPlanarFullRange,
             kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange,
             kCVPixelFormatType_420YpCbCr8Planar,
             kCVPixelFormatType_420YpCbCr8PlanarFullRange:
            guard CVPixelBufferGetPlaneCount(pixelBuffer) >= 1,
                  let base = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 0)
            else { return false }
            let planeW = CVPixelBufferGetWidthOfPlane(pixelBuffer, 0)
            let planeH = CVPixelBufferGetHeightOfPlane(pixelBuffer, 0)
            let stride = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 0)
            guard planeW > 0, planeH > 0, stride >= planeW else { return false }
            let ptr = base.assumingMemoryBound(to: UInt8.self)
            grid.withUnsafeMutableBufferPointer { dst in
                guard let out = dst.baseAddress else { return }
                for gy in 0..<VelaVisionEngine.lumaGridDim {
                    let y = min(planeH - 1, ((gy * 2 + 1) * planeH) / (VelaVisionEngine.lumaGridDim * 2))
                    let rowOff = y * stride
                    let dstRow = gy * VelaVisionEngine.lumaGridDim
                    for gx in 0..<VelaVisionEngine.lumaGridDim {
                        let x = min(planeW - 1, ((gx * 2 + 1) * planeW) / (VelaVisionEngine.lumaGridDim * 2))
                        out[dstRow + gx] = ptr[rowOff + x]
                    }
                }
            }
            return true

        case kCVPixelFormatType_420YpCbCr10BiPlanarFullRange,
             kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
             kCVPixelFormatType_444YpCbCr10BiPlanarFullRange,
             kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange:
            guard CVPixelBufferGetPlaneCount(pixelBuffer) >= 1,
                  let base = CVPixelBufferGetBaseAddressOfPlane(pixelBuffer, 0)
            else { return false }
            let planeW = CVPixelBufferGetWidthOfPlane(pixelBuffer, 0)
            let planeH = CVPixelBufferGetHeightOfPlane(pixelBuffer, 0)
            let stride = CVPixelBufferGetBytesPerRowOfPlane(pixelBuffer, 0)
            guard planeW > 0, planeH > 0, stride >= planeW * 2 else { return false }
            grid.withUnsafeMutableBufferPointer { dst in
                guard let out = dst.baseAddress else { return }
                for gy in 0..<VelaVisionEngine.lumaGridDim {
                    let y = min(planeH - 1, ((gy * 2 + 1) * planeH) / (VelaVisionEngine.lumaGridDim * 2))
                    let rowOff = y * stride
                    let dstRow = gy * VelaVisionEngine.lumaGridDim
                    for gx in 0..<VelaVisionEngine.lumaGridDim {
                        let x = min(planeW - 1, ((gx * 2 + 1) * planeW) / (VelaVisionEngine.lumaGridDim * 2))
                        let sample = base.advanced(by: rowOff + x * 2).loadUnaligned(as: UInt16.self)
                        out[dstRow + gx] = UInt8(truncatingIfNeeded: sample >> 8)
                    }
                }
            }
            return true

        case kCVPixelFormatType_32BGRA:
            guard let base = CVPixelBufferGetBaseAddress(pixelBuffer) else { return false }
            let stride = CVPixelBufferGetBytesPerRow(pixelBuffer)
            guard stride >= width * 4 else { return false }
            let ptr = base.assumingMemoryBound(to: UInt8.self)
            grid.withUnsafeMutableBufferPointer { dst in
                guard let out = dst.baseAddress else { return }
                for gy in 0..<VelaVisionEngine.lumaGridDim {
                    let y = min(height - 1, ((gy * 2 + 1) * height) / (VelaVisionEngine.lumaGridDim * 2))
                    let rowOff = y * stride
                    let dstRow = gy * VelaVisionEngine.lumaGridDim
                    for gx in 0..<VelaVisionEngine.lumaGridDim {
                        let x = min(width - 1, ((gx * 2 + 1) * width) / (VelaVisionEngine.lumaGridDim * 2))
                        let off = rowOff + x * 4
                        let b = UInt32(ptr[off])
                        let g = UInt32(ptr[off + 1])
                        let r = UInt32(ptr[off + 2])
                        out[dstRow + gx] = UInt8((77 &* r &+ 150 &* g &+ 29 &* b) >> 8)
                    }
                }
            }
            return true

        default:
            return false
        }
    }

    /// Computes VideoToolbox `DataRateLimits` for a governor-scaled effective bitrate (allowing
    /// sub-2Mbps closed-loop damping down to `AdaptiveEncoderRateGovernor.minEffectiveBitrateKbps`).
    /// On constrained WAN/5G targets (`< 6_000 kbps`), tightens the VBV window to `0.20s` at `1.15x`
    /// so single-frame Retina scroll bursts cannot dump 170–300 KB into a narrow 5G/TUN pacer.
    public static func dataRateLimits(forEffectiveBitrateKbps kbps: UInt32) -> [NSNumber] {
        let clamped = max(AdaptiveEncoderRateGovernor.minEffectiveBitrateKbps, kbps)
        let isConstrained = clamped < dataRateLimitConstrainedThresholdKbps
        let burstMult = isConstrained ? dataRateLimitConstrainedBurstMultiplier : dataRateLimitBurstMultiplier
        let windowSec = isConstrained ? dataRateLimitConstrainedWindowSeconds : dataRateLimitWindowSeconds
        let bytesPerWindow = max(
            1,
            Int((Double(clamped) * 1000.0 / 8.0 * burstMult * windowSec).rounded())
        )
        return [NSNumber(value: bytesPerWindow), NSNumber(value: windowSec)]
    }

    /// Pure ingress backpressure gate: skips incoming raw `CVPixelBuffer` frames BEFORE
    /// `VTCompressionSessionEncodeFrame` whenever `VelaRtc`'s token-bucket pacer builds `> 38ms`
    /// of wire backlog (never skipping forced keyframes or starving updates beyond `120ms`).
    public static func shouldSkipIngressForPacerBackpressure(
        queueDelayMs: UInt32,
        forceKey: Bool,
        sinceLastEncodedNs: UInt64
    ) -> Bool {
        guard !forceKey, queueDelayMs > pacerBackpressureSkipThresholdMs else {
            return false
        }
        return sinceLastEncodedNs < pacerBackpressureMaxSkipIntervalNs
    }

    /// FPS-adaptive ingress backpressure gate (parity with Windows `should_skip_capture_ingress_for_pacer_for_fps`):
    /// uses `38ms` threshold at 60+ fps and `75ms` at 30 fps so a single normal 2 Mbps WAN frame
    /// draining in `40–60ms` never triggers self-inflicted frame skipping, while capping consecutive
    /// skips at `67ms` (`>= 15 fps` floor instead of `8.3 fps`).
    public static func shouldSkipIngressForPacerBackpressure(
        queueDelayMs: UInt32,
        forceKey: Bool,
        sinceLastEncodedNs: UInt64,
        targetFps: Int
    ) -> Bool {
        let clampedFps = UInt32(max(15, min(120, targetFps)))
        let thresholdMs = max(pacerBackpressureSkipThresholdMs, 2_250 / clampedFps)
        guard !forceKey, queueDelayMs > thresholdMs else {
            return false
        }
        let maxSkipMs = UInt64(max(67, min(120, 2_000 / clampedFps)))
        return sinceLastEncodedNs < (maxSkipMs * 1_000_000)
    }

    /// Resolves the ScreenCaptureKit color space for the active codec & color mode.
    /// Uses Display P3 for 10-bit and 4:4:4 HEVC modes, and sRGB for standard 8-bit 4:2:0 / H.264.
    public static func colorSpaceName(for colorMode: VelaVideoColorMode, codec: VelaVideoCodec) -> CFString {
        if codec == .hevc && (colorMode == .hdr10Bit420 || colorMode == .chroma444) {
            return wideGamutColorSpaceName
        }
        return preferredColorSpaceName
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

    /// Classifies VideoToolbox encoded sample-buffer attachments into `(isKeyframe, isDisposable, wireFlags)`.
    /// STRICT Red Line: NEVER marks a keyframe or reference P-frame disposable — emits
    /// `videoFlagDisposable (0x02)` ONLY when `NotSync == true` AND
    /// `kCMSampleAttachmentKey_IsDependedOnByOthers` is explicitly present and `false`.
    public static func classifySampleBufferFlags(
        attachments: [[CFString: Any]]?,
        colorMode: VelaVideoColorMode,
        codec: VelaVideoCodec
    ) -> (isKeyframe: Bool, isDisposable: Bool, flags: UInt8) {
        guard let first = attachments?.first else {
            let flags = videoFlagKeyframe | videoColorFlags(for: colorMode, codec: codec)
            return (true, false, flags)
        }
        let notSync = (first[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
        let dependsOnOthers = (first[kCMSampleAttachmentKey_DependsOnOthers] as? Bool) ?? false
        let isKeyframe = !notSync && !dependsOnOthers
        let isDependedOnByOthers = first[kCMSampleAttachmentKey_IsDependedOnByOthers] as? Bool
        let isDisposable = !isKeyframe && notSync && (isDependedOnByOthers == false)
        var flags = videoColorFlags(for: colorMode, codec: codec)
        if isKeyframe {
            flags |= videoFlagKeyframe
        }
        if isDisposable {
            flags |= videoFlagDisposable
        }
        return (isKeyframe, isDisposable, flags)
    }

    /// Returns desired temporal base-layer FPS for VideoToolbox on constrained WAN (`< 18 Mbps`),
    /// or `0` on clean high-bandwidth LAN/USB links (zero LAN tax).
    public static func temporalBaseLayerFps(forEffectiveBitrateKbps kbps: UInt32, targetFps: Int) -> Int {
        guard kbps < wanEncoderHeadroomThresholdKbps else { return 0 }
        let clamped = max(15, min(120, targetFps))
        guard clamped >= 30 else { return 0 }
        return max(15, clamped / 2)
    }

    fileprivate final class EncoderCallbackBox: @unchecked Sendable {
        weak var owner: CapturePipeline?
        init(_ owner: CapturePipeline) { self.owner = owner }
    }

    private static let annexBStartCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]

    private let callbacks: EncodedVideoCallback
    public let telemetry: SessionTelemetry?
    private let captureQueue = DispatchQueue(label: "app.vela.capture", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "app.vela.audio", qos: .userInteractive)
    private let audioEncoder: AudioCaptureEncoder
    private let stateLock = NSLock()
    /// Serializes `configureEncoder` and `teardownEncoder` across `enqueueStart`,
    /// `stopActiveResources`, `recoverCompressionSession`, and `deinit`.
    /// Never acquired from `vtOutputCallback` (which only uses `stateLock`/`annexBLock` and
    /// dispatches recovery asynchronously onto `captureQueue`), so `VTCompressionSessionInvalidate`
    /// can never deadlock.
    private let encoderConfigLock = NSLock()
    private let warmPausedLock = OSAllocatedUnfairLock(initialState: false)
    private let annexBLock = NSLock()
    private var reusableAnnexB: [UInt8] = {
        var buf: [UInt8] = []
        buf.reserveCapacity(256 * 1024)
        return buf
    }()

    private struct CaptureConfigSignature: Equatable {
        let displayID: CGDirectDisplayID
        let width: UInt16
        let height: UInt16
        let codec: VelaVideoCodec
        let targetFps: Int
        let colorMode: VelaVideoColorMode
        let hideCursor: Bool
    }

    private var stream: SCStream?
    private var activeFilter: SCContentFilter?
    private var activeDisplayID: CGDirectDisplayID = kCGNullDirectDisplay
    private var pendingOrActiveConfig: CaptureConfigSignature?
    private var cachedDisplays: [CGDirectDisplayID: SCDisplay] = [:]
    private var cachedShareableWindows: [SCWindow] = []

    private static let excludedHudWindowGroupsLock = OSAllocatedUnfairLock<[String: Set<CGWindowID>]>(initialState: [:])

    private struct CachedDisplayFilterEntry: @unchecked Sendable {
        let filter: SCContentFilter
        let sourceWidth: Int
        let sourceHeight: Int
        let cachedAtNs: UInt64
        let excludedHudIDs: Set<CGWindowID>
    }

    private struct WeakPipelineEntry: @unchecked Sendable {
        weak var pipeline: CapturePipeline?
    }

    private static let displayFilterCacheTTLNs: UInt64 = 30_000_000_000 // 30s soft TTL
    private static let cachedDisplayFiltersLock = OSAllocatedUnfairLock<[CGDirectDisplayID: CachedDisplayFilterEntry]>(initialState: [:])
    private static let activePipelinesLock = OSAllocatedUnfairLock<[WeakPipelineEntry]>(initialState: [])
    private struct SendableCIContextBox: @unchecked Sendable {
        let value = CIContext(options: [.useSoftwareRenderer: false])
    }
    private static let sharedCIContextBox = SendableCIContextBox()
    private static var sharedCIContext: CIContext { sharedCIContextBox.value }
    private static let warmSnapshotMinCopyIntervalNs: UInt64 = 250_000_000 // 4Hz max lightweight copy
    private static let warmSnapshotMaxAgeNs: UInt64 = 2_000_000_000 // 2s warm reuse window for on-demand snapshots

    private static let registerDisplayReconfigCallbackOnce: Void = {
        CGDisplayRegisterReconfigurationCallback({ _, flags, _ in
            if !flags.contains(.beginConfigurationFlag) {
                CapturePipeline.invalidateDisplayFilterCache()
            }
        }, nil)
    }()

    /// Invalidates all cached `SCContentFilter` entries (invoked automatically on display
    /// reconfiguration and HUD exclusion updates).
    public static func invalidateDisplayFilterCache() {
        cachedDisplayFiltersLock.withLock { $0.removeAll() }
    }

    internal static var cachedDisplayFilterCountForTesting: Int {
        cachedDisplayFiltersLock.withLock { $0.count }
    }

    private static func registerActivePipeline(_ pipeline: CapturePipeline) {
        _ = registerDisplayReconfigCallbackOnce
        activePipelinesLock.withLock { list in
            list.removeAll { $0.pipeline == nil || $0.pipeline === pipeline }
            list.append(WeakPipelineEntry(pipeline: pipeline))
        }
    }

    private static func unregisterActivePipeline(_ pipeline: CapturePipeline) {
        activePipelinesLock.withLock { list in
            list.removeAll { $0.pipeline == nil || $0.pipeline === pipeline }
        }
    }

    /// Registers or clears Vela Live HUD / Guide / Pointer window IDs for belt-and-braces
    /// ScreenCaptureKit exclusion (paired with `NSPanel.sharingType = .none`).
    public static func setExcludedHudWindowIDs(_ ids: Set<CGWindowID>, forGroup group: String) {
        excludedHudWindowGroupsLock.withLock { groups in
            if ids.isEmpty {
                groups.removeValue(forKey: group)
            } else {
                groups[group] = ids
            }
        }
        invalidateDisplayFilterCache()
    }

    public static func allExcludedHudWindowIDs() -> Set<CGWindowID> {
        excludedHudWindowGroupsLock.withLock { groups in
            var merged: Set<CGWindowID> = []
            for ids in groups.values {
                merged.formUnion(ids)
            }
            return merged
        }
    }

    /// Filters `windows` down to VelaHost HUD/overlay windows that must be excluded from
    /// `SCContentFilter(display:excludingWindows:)` (registered HUD window IDs + VelaHost floating layers).
    public static func excludedHudWindows(
        from windows: [SCWindow],
        registeredWindowIDs: Set<CGWindowID> = allExcludedHudWindowIDs(),
        selfPid: pid_t = ProcessInfo.processInfo.processIdentifier
    ) -> [SCWindow] {
        windows.filter { win in
            if registeredWindowIDs.contains(win.windowID) {
                return true
            }
            if let ownerPid = win.owningApplication?.processID,
               ownerPid == selfPid,
               win.windowLayer > 0 {
                return true
            }
            return false
        }
    }

    private func currentExcludedHudWindows() -> [SCWindow] {
        let windows = stateLock.withLock { cachedShareableWindows }
        return Self.excludedHudWindows(from: windows)
    }
    private var switchingInFlight: Bool = false
    private var compressionSession: VTCompressionSession?
    private var compressionCallbackBoxPtr: UnsafeMutableRawPointer?
    private var compressionSessionGeneration: UInt64 = 0
    private var compressionSessionDimensions: (width: Int32, height: Int32) = (0, 0)
    internal var onEncoderInvalidatedForTest: (@Sendable () -> Void)?
    private var lifecycleGeneration: UInt64 = 0
    private var lifecycleTailTask: Task<Void, Never>?
    private var codec: VelaVideoCodec = .hevc
    private var width: UInt16 = 1260
    private var height: UInt16 = 2800
    private var baseCaptureWidth: UInt16 = 1260
    private var baseCaptureHeight: UInt16 = 2800
    private var baseCaptureFps: Int = 60
    private var drsTargetFps: Int = 120
    private var bppDrsController = VelaBppDrsController(baseWidth: 1260, baseHeight: 2800, baseFps: 60)
    private var drsReconfigInFlight: Bool = false
    private var bitrateKbps: UInt32 = CapturePipeline.initialBitrateKbps
    private var drsMediaBudgetKbps: UInt32? = nil
    private var explicitMaxBitrateKbps: UInt32 = CapturePipeline.maxBitrateKbps
    private var cachedAbrTarget: (kbps: UInt32, fps: Int)?
    private var targetFps: Int = 60
    private var rateGovernor = AdaptiveEncoderRateGovernor()
    private var visionEngine = VelaVisionEngine(width: 1260, height: 2800, targetFps: 60)
    // Reusable 256-byte luma probe buffer accessed exclusively on `captureQueue` (0 heap allocations).
    private var visionLumaScratch: [UInt8] = [UInt8](repeating: 0, count: VelaVisionEngine.lumaGridLen)
    private var lastVisionSampleNs: UInt64 = 0
    private var appliedEncoderBitrateKbps: UInt32 = CapturePipeline.initialBitrateKbps
    private var appliedVisionBitrateKbps: UInt32 = CapturePipeline.initialBitrateKbps
    private var appliedVisionRefinePass: UInt8 = 0
    private var appliedTemporalBaseLayerFps: Int = 0
    private var loggedDataRateLimitsRejection: Bool = false
    private var lastLoggedGovernorStateGoverning: Bool = false
    private var activeColorModeStorage: VelaVideoColorMode = .sdr8Bit420
    private var hideCursorStorage: Bool = false
    private var audioEnabled: Bool = true
    private var encoderRecoveryInFlight: Bool = false

    // Lightweight private IOSurface-backed latest-frame snapshot (reused in-place so SCStream's
    // buffer pool is NEVER starved; used for progressive refinement P-frames, static IDRs & warm snapshots).
    private var warmSnapshotPixelBuffer: CVPixelBuffer?
    private var warmSnapshotDisplayID: CGDirectDisplayID = kCGNullDirectDisplay
    private var warmSnapshotWidth: UInt16 = 0
    private var warmSnapshotHeight: UInt16 = 0
    private var warmSnapshotLifecycleGen: UInt64 = 0
    private var warmSnapshotMotionGen: UInt64 = 0
    private var warmSnapshotCapturedAtNs: UInt64 = 0
    private var warmSnapshotIncludesCursor: Bool = false
    private var lastSubmittedPtsSeconds: Double = 0.0

    /// Wait before synthesizing a static-screen IDR keyframe via `SCScreenshotManager` when
    /// `SCStream` emits no frames (e.g. idle desktop immediately after Android resumes from background).
    public static let staticKeyframeFallbackDelayMs: Int = 40
    /// Minimum spacing between static-screen fallback IDR encodes (200ms throttle).
    public static let staticKeyframeMinIntervalNs: UInt64 = 200_000_000

    private var gopId: UInt32 = 1
    private var frameId: UInt32 = 0
    private var forceNextKeyframe = true
    private var keyframeFallbackGeneration: UInt64 = 0
    private var lastSyntheticKeyframeNs: UInt64 = 0
    private var loggedFirstKeyframe = false
    private var motionGeneration: UInt64 = 0
    private var lastEncodedFrameNs: UInt64 = 0
    private var dimensionMismatchTracker = DimensionMismatchTracker()
    private var lastDimensionMismatchRecoveryNs: UInt64 = 0
    private var onObservedDimensionMismatchStorage: (@Sendable (_ displayID: CGDirectDisplayID, _ width: UInt16, _ height: UInt16) -> Void)?
    private var pacerQueueDelayMsProviderStorage: (@Sendable () -> UInt32)?

    /// Optional callback invoked when `SCStream` delivers sustained consecutive frames whose
    /// pixel dimensions differ from the configured `(width, height)` (e.g., async WindowServer
    /// portrait/landscape rotation). When nil, `CapturePipeline` self-reconfigures via `enqueueStart`.
    public var onObservedDimensionMismatch: (@Sendable (_ displayID: CGDirectDisplayID, _ width: UInt16, _ height: UInt16) -> Void)? {
        get { stateLock.withLock { onObservedDimensionMismatchStorage } }
        set { stateLock.withLock { onObservedDimensionMismatchStorage = newValue } }
    }

    /// Lock-free `VelaRtc` pacer queue-delay getter (`0` on LAN `StreamPerFrame` sessions)
    /// consulted at capture ingress to skip raw frames before encoding when 5G/WAN builds backlog.
    public var pacerQueueDelayMsProvider: (@Sendable () -> UInt32)? {
        get { stateLock.withLock { pacerQueueDelayMsProviderStorage } }
        set { stateLock.withLock { pacerQueueDelayMsProviderStorage = newValue } }
    }

    // Accessed exclusively on `captureQueue` to schedule single-stream progressive refinement P-frames
    // (+120ms Pass 1, +320ms Pass 2) using the warm private IOSurface without touching SCStream's pool.
    private var progressiveRefineWorkItem: DispatchWorkItem?
    // Accessed exclusively on `captureQueue`: holds AT MOST 1 latest SCStream buffer for <= 40ms
    // so 60–120fps active motion incurs 0.0ms `memcpy` tax, then copies the exact final stopped
    // frame into `warmSnapshotPixelBuffer` once motion pauses for 40ms and releases the pool buffer.
    private var pendingWarmCopyWorkItem: DispatchWorkItem?
    private var pendingWarmCopyBuffer: CVPixelBuffer?

    private func cancelRefineAndWarmCopyOnCaptureQueue() {
        progressiveRefineWorkItem?.cancel()
        progressiveRefineWorkItem = nil
        pendingWarmCopyWorkItem?.cancel()
        pendingWarmCopyWorkItem = nil
        pendingWarmCopyBuffer = nil
    }
    // Accessed exclusively on `captureQueue` to emit a fast static-screen IDR when SCStream is idle.
    private var syntheticKeyframeWorkItem: DispatchWorkItem?
    private var syntheticKeyframeTask: Task<Void, Never>?

    /// Returns the currently configured encoder target bitrate in kbps.
    public var currentBitrateKbps: UInt32 {
        stateLock.withLock { bitrateKbps }
    }

    /// Returns the live closed-loop actual encoded bitrate over the trailing 500ms window in kbps.
    public var currentActualEncodedBitrateKbps: UInt32 {
        let nowNs = DispatchTime.now().uptimeNanoseconds
        return stateLock.withLock { rateGovernor.actualEncodedKbps(atNowNs: nowNs) }
    }

    /// Returns the effective bitrate currently applied to VideoToolbox (may be scaled below
    /// `currentBitrateKbps` on constrained links if VideoToolbox overshoots `DataRateLimits`).
    public var currentEffectiveBitrateKbps: UInt32 {
        stateLock.withLock { appliedEncoderBitrateKbps }
    }

    /// Returns the currently configured encoder target FPS (`15...120`).
    public var currentTargetFps: Int {
        stateLock.withLock { targetFps }
    }

    private func effectiveCaptureTargetFpsLocked() -> Int {
        max(15, min(120, min(targetFps, drsTargetFps)))
    }

    /// Returns the governor-adjusted & BPP-DRS-adjusted effective capture FPS (`15...currentTargetFps`).
    public var currentEffectiveFps: Int {
        stateLock.withLock {
            rateGovernor.effectiveFps(forTargetFps: effectiveCaptureTargetFpsLocked(), targetBitrateKbps: bitrateKbps)
        }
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

    /// Whether capture ingress is warm-paused (keeps SCStream + VTCompressionSession hot while
    /// dropping sample buffers at the very top of `didOutputSampleBuffer` with zero GPU/network work).
    public var isWarmPaused: Bool {
        warmPausedLock.withLock { $0 }
    }

    /// Toggles warm-pause state thread-safely without tearing down `SCStream` or `VTCompressionSession`.
    public func setWarmPaused(_ paused: Bool) {
        warmPausedLock.withLock { $0 = paused }
        if paused {
            stateLock.withLock {
                warmSnapshotPixelBuffer = nil
                warmSnapshotMotionGen = 0
                warmSnapshotCapturedAtNs = 0
                appliedVisionRefinePass = 0
            }
            captureQueue.async { [weak self] in
                self?.cancelRefineAndWarmCopyOnCaptureQueue()
                self?.syntheticKeyframeWorkItem?.cancel()
                self?.syntheticKeyframeWorkItem = nil
                self?.syntheticKeyframeTask?.cancel()
                self?.syntheticKeyframeTask = nil
            }
        }
    }

    /// Clears any session-cached ABR `(bitrate, fps)` target (invoked on client connect/disconnect).
    public func resetAbrTarget() {
        stateLock.withLock {
            cachedAbrTarget = nil
            bitrateKbps = Self.initialBitrateKbps
            targetFps = 60
            drsTargetFps = baseCaptureFps
            rateGovernor.reset()
            visionEngine.reset()
            lastVisionSampleNs = 0
            appliedEncoderBitrateKbps = Self.initialBitrateKbps
            appliedVisionBitrateKbps = Self.initialBitrateKbps
            appliedVisionRefinePass = 0
            lastLoggedGovernorStateGoverning = false
        }
        captureQueue.async { [weak self] in
            self?.cancelRefineAndWarmCopyOnCaptureQueue()
        }
    }

    /// Computes startup `(bitrateKbps, targetFps)` preserving the last ABR target across capture restarts.
    internal func resolvedStartupAbrTargetLocked(requestedFps: Int) -> (bitrateKbps: UInt32, targetFps: Int) {
        let clampedRequested = max(30, min(120, requestedFps))
        if let abr = cachedAbrTarget {
            let effectiveBitrate = Self.clampBitrateKbps(abr.kbps, maxKbps: Self.maxHighRefreshBitrateKbps)
            let effectiveFps = min(clampedRequested, max(15, abr.fps))
            return (effectiveBitrate, effectiveFps)
        }
        return (Self.initialBitrateKbps, clampedRequested)
    }

    internal func applyStartupAbrTargetForTesting(requestedFps: Int) -> (bitrateKbps: UInt32, targetFps: Int) {
        stateLock.withLock {
            let resolved = resolvedStartupAbrTargetLocked(requestedFps: requestedFps)
            self.bitrateKbps = resolved.bitrateKbps
            self.targetFps = resolved.targetFps
            return resolved
        }
    }

    internal var hasPendingKeyframeRequestForTest: Bool {
        stateLock.withLock { forceNextKeyframe }
    }

    internal func clearPendingKeyframeRequestForTest() {
        stateLock.withLock { forceNextKeyframe = false }
    }

    /// Returns whether the pipeline currently holds an active `SCStream` + `VTCompressionSession`
    /// matching the requested display target, resolution, and codec.
    public func isActivelyCapturing(
        displayID: CGDirectDisplayID,
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec
    ) -> Bool {
        stateLock.withLock {
            stream != nil
                && compressionSession != nil
                && activeDisplayID == displayID
                && self.width == width
                && self.height == height
                && self.codec == codec
        }
    }

    /// Returns true if an identical effective capture configuration is already active or starting.
    public func hasActiveOrPendingCapture(
        displayID: CGDirectDisplayID,
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        targetFps: Int,
        colorMode: VelaVideoColorMode,
        hideCursor: Bool
    ) -> Bool {
        let clampedFps = max(30, min(120, targetFps))
        let requestedMode: VelaVideoColorMode = (codec == .hevc && colorMode != .auto) ? colorMode : .sdr8Bit420
        let sig = CaptureConfigSignature(
            displayID: displayID,
            width: width,
            height: height,
            codec: codec,
            targetFps: clampedFps,
            colorMode: requestedMode,
            hideCursor: hideCursor
        )
        return stateLock.withLock {
            pendingOrActiveConfig == sig
        }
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

    /// Optional callback invoked when ScreenCaptureKit unexpectedly stops an active `SCStream`
    /// with an error so `HostSessionController` can run bounded self-heal recovery.
    public var onStreamStoppedWithError: (@Sendable (_ displayID: CGDirectDisplayID, _ error: NSError) -> Void)? {
        get { stateLock.withLock { onStreamStoppedWithErrorStorage } }
        set { stateLock.withLock { onStreamStoppedWithErrorStorage = newValue } }
    }
    private var onStreamStoppedWithErrorStorage: (@Sendable (_ displayID: CGDirectDisplayID, _ error: NSError) -> Void)?

    public init(callbacks: EncodedVideoCallback, telemetry: SessionTelemetry? = nil) {
        self.callbacks = callbacks
        self.telemetry = telemetry
        let audioPcmCallback = callbacks.onAudioPcm
        self.audioEncoder = AudioCaptureEncoder { ptsUs, sampleRate, channels, pcmF32, numFrames in
            audioPcmCallback?(ptsUs, sampleRate, channels, pcmF32, numFrames)
        }
        super.init()
        Self.registerActivePipeline(self)
    }

    deinit {
        Self.unregisterActivePipeline(self)
        progressiveRefineWorkItem?.cancel()
        pendingWarmCopyWorkItem?.cancel()
        pendingWarmCopyBuffer = nil
        encoderConfigLock.lock()
        let (session, boxPtr, onInvalidated): (VTCompressionSession?, UnsafeMutableRawPointer?, (@Sendable () -> Void)?) = stateLock.withLock {
            let s = compressionSession
            let p = compressionCallbackBoxPtr
            let cb = onEncoderInvalidatedForTest
            compressionSession = nil
            compressionCallbackBoxPtr = nil
            compressionSessionGeneration = 0
            compressionSessionDimensions = (0, 0)
            return (s, p, cb)
        }
        if let session {
            VTCompressionSessionInvalidate(session)
            onInvalidated?()
        }
        if let boxPtr {
            Unmanaged<EncoderCallbackBox>.fromOpaque(boxPtr).release()
        }
        encoderConfigLock.unlock()
    }

    internal var currentLifecycleGeneration: UInt64 {
        stateLock.withLock { lifecycleGeneration }
    }

    internal var activeEncoderSnapshot: (hasSession: Bool, generation: UInt64, width: Int32, height: Int32) {
        stateLock.withLock {
            (compressionSession != nil, compressionSessionGeneration, compressionSessionDimensions.width, compressionSessionDimensions.height)
        }
    }

    private func isGenerationCurrent(_ gen: UInt64) -> Bool {
        stateLock.withLock { lifecycleGeneration == gen }
    }

    /// Stops any currently installed `SCStream` and invalidates the active `VTCompressionSession`
    /// without advancing `lifecycleGeneration` or clobbering the caller's latest desired `warmPaused` state.
    /// Called strictly inside serialized lifecycle tasks.
    private func stopActiveResources() async {
        let oldStream: SCStream? = stateLock.withLock {
            let s = stream
            stream = nil
            activeFilter = nil
            activeDisplayID = kCGNullDirectDisplay
            switchingInFlight = false
            drsReconfigInFlight = false
            warmSnapshotPixelBuffer = nil
            warmSnapshotDisplayID = kCGNullDirectDisplay
            warmSnapshotWidth = 0
            warmSnapshotHeight = 0
            warmSnapshotMotionGen = 0
            warmSnapshotCapturedAtNs = 0
            lastSubmittedPtsSeconds = 0.0
            visionEngine.reset()
            lastVisionSampleNs = 0
            appliedVisionRefinePass = 0
            motionGeneration &+= 1
            keyframeFallbackGeneration &+= 1
            encoderRecoveryInFlight = false
            return s
        }
        captureQueue.async { [weak self] in
            self?.cancelRefineAndWarmCopyOnCaptureQueue()
            self?.syntheticKeyframeWorkItem?.cancel()
            self?.syntheticKeyframeWorkItem = nil
            self?.syntheticKeyframeTask?.cancel()
            self?.syntheticKeyframeTask = nil
        }
        if let oldStream {
            VelaDiagnosticLog.log("capture", "Stopping active SCStream")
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
        enqueueSerializedLifecycleStartWithGeneration(
            prepare: { _, isCurrent in
                try await prepare(isCurrent)
            },
            activate: activate,
            startResource: startResource,
            cleanup: cleanup
        )
    }

    internal func enqueueSerializedLifecycleStartWithGeneration<Resource: Sendable>(
        prepare: @escaping @Sendable (_ generation: UInt64, _ isCurrent: @escaping @Sendable () -> Bool) async throws -> Resource?,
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
                guard self.isGenerationCurrent(myGen), !self.isWarmPaused else {
                    self.stateLock.withLock {
                        if self.lifecycleGeneration == myGen {
                            self.pendingOrActiveConfig = nil
                        }
                    }
                    return false
                }

                guard let resource = try await prepare(myGen, { [weak self] in
                    guard let self else { return false }
                    return self.isGenerationCurrent(myGen) && !self.isWarmPaused
                }) else {
                    self.stateLock.withLock {
                        if self.lifecycleGeneration == myGen {
                            self.pendingOrActiveConfig = nil
                        }
                    }
                    return false
                }
                guard self.isGenerationCurrent(myGen), !self.isWarmPaused else {
                    await cleanup(resource)
                    self.stateLock.withLock {
                        if self.lifecycleGeneration == myGen {
                            self.pendingOrActiveConfig = nil
                        }
                    }
                    return false
                }

                activate(resource)
                do {
                    try await startResource(resource)
                } catch {
                    await cleanup(resource)
                    self.stateLock.withLock {
                        if self.lifecycleGeneration == myGen {
                            self.pendingOrActiveConfig = nil
                        }
                    }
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

    /// Number of consecutive same-size mismatched frames required before treating a pixel-buffer
    /// size mismatch as a sustained WindowServer mode change rather than a transient switch residual.
    public static let sustainedDimensionMismatchThreshold: Int = 3

    /// Tracks consecutive `SCStream` frames whose `CVPixelBuffer` dimensions differ from
    /// `CapturePipeline`'s expected `(width, height)`. Absorbs transient pre-switch residual frames
    /// while triggering clean reconfiguration when WindowServer settles onto a new display size
    /// (e.g., async portrait/landscape rotation) after capture start.
    public struct DimensionMismatchTracker: Sendable, Equatable {
        public private(set) var lastMismatchedWidth: Int = 0
        public private(set) var lastMismatchedHeight: Int = 0
        public private(set) var consecutiveCount: Int = 0

        public init() {}

        public mutating func reset() {
            lastMismatchedWidth = 0
            lastMismatchedHeight = 0
            consecutiveCount = 0
        }

        /// Records a frame whose pixel-buffer dimensions differed from `(expectedWidth, expectedHeight)`.
        /// Returns `(newWidth, newHeight)` once `threshold` consecutive frames arrive with the same
        /// valid non-zero dimensions, and resets the counter so recovery triggers once per burst.
        public mutating func recordMismatch(
            bufferWidth: Int,
            bufferHeight: Int,
            threshold: Int = CapturePipeline.sustainedDimensionMismatchThreshold
        ) -> (width: UInt16, height: UInt16)? {
            guard bufferWidth > 0, bufferHeight > 0,
                  bufferWidth <= Int(UInt16.max), bufferHeight <= Int(UInt16.max)
            else {
                reset()
                return nil
            }
            if bufferWidth == lastMismatchedWidth && bufferHeight == lastMismatchedHeight {
                consecutiveCount += 1
            } else {
                lastMismatchedWidth = bufferWidth
                lastMismatchedHeight = bufferHeight
                consecutiveCount = 1
            }
            if consecutiveCount >= max(1, threshold) {
                reset()
                return (UInt16(bufferWidth), UInt16(bufferHeight))
            }
            return nil
        }
    }

    /// Pure dimension-match check ensuring residual pre-switch `CVPixelBuffer` frames from an old
    /// display are dropped instead of being fed into a freshly reconfigured `VTCompressionSession`.
    public static func doesPixelBufferMatchExpectedSize(
        bufferWidth: Int,
        bufferHeight: Int,
        expectedWidth: UInt16,
        expectedHeight: UInt16
    ) -> Bool {
        bufferWidth > 0 && bufferHeight > 0
            && bufferWidth == Int(expectedWidth)
            && bufferHeight == Int(expectedHeight)
    }

    private func buildStreamConfiguration(
        width: UInt16,
        height: UInt16,
        clampedFps: Int,
        resolvedMode: VelaVideoColorMode,
        codec: VelaVideoCodec,
        hideCursor: Bool
    ) -> SCStreamConfiguration {
        let config = SCStreamConfiguration()
        config.width = Int(width)
        config.height = Int(height)
        config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(clampedFps))
        config.pixelFormat = Self.pixelFormat(for: resolvedMode, codec: codec)
        config.showsCursor = !hideCursor
        config.queueDepth = (clampedFps > 60) ? 6 : 4
        // Use Display P3 for 10-bit / 4:4:4 wide-gamut modes, sRGB for standard 8-bit 4:2:0
        config.colorSpaceName = Self.colorSpaceName(for: resolvedMode, codec: codec)
        // Native 48kHz stereo system audio capture (processed on dedicated audioQueue, zero video contention)
        config.capturesAudio = true
        config.sampleRate = Int(AudioCaptureEncoder.targetSampleRate)
        config.channelCount = Int(AudioCaptureEncoder.targetChannels)
        config.excludesCurrentProcessAudio = true
        return config
    }

    private func resolveSCDisplay(
        displayID: CGDirectDisplayID,
        allowCache: Bool,
        isCurrent: @escaping @Sendable () -> Bool
    ) async throws -> SCDisplay? {
        let registeredHudIDs = Self.allExcludedHudWindowIDs()
        if allowCache {
            let cachedSnap: (display: SCDisplay?, windowIDs: Set<CGWindowID>) = stateLock.withLock {
                (cachedDisplays[displayID], Set(cachedShareableWindows.map(\.windowID)))
            }
            if let cached = cachedSnap.display, registeredHudIDs.isSubset(of: cachedSnap.windowIDs) {
                return cached
            }
        }
        // Retry briefly so newly created CGVirtualDisplay has time to register in replayd
        // instead of silently falling back to the physical primary monitor on first race.
        var matchedDisplay: SCDisplay?
        var fallbackDisplay: SCDisplay?
        for attempt in 0..<4 {
            guard isCurrent() else { return nil }
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
            guard isCurrent() else { return nil }
            var map: [CGDirectDisplayID: SCDisplay] = [:]
            map.reserveCapacity(content.displays.count)
            for d in content.displays {
                map[d.displayID] = d
            }
            stateLock.withLock {
                cachedDisplays = map
                cachedShareableWindows = content.windows
            }
            fallbackDisplay = content.displays.first
            if let exact = map[displayID] {
                matchedDisplay = exact
                break
            }
            if attempt < 3 {
                try? await Task.sleep(nanoseconds: 50_000_000)
            }
        }
        return matchedDisplay ?? fallbackDisplay
    }

    /// Synchronously enqueues an in-place `SCStream` hot-switch (`updateContentFilter` + `updateConfiguration`)
    /// when a live stream is already running, avoiding `stopCapture`/`startCapture` teardown lag and
    /// preserving uninterrupted system audio. Automatically falls back to a full cold start if no stream
    /// is running or if ScreenCaptureKit rejects the live filter update.
    @discardableResult
    public func enqueueSwitchDisplay(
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
        let switchSig = CaptureConfigSignature(
            displayID: displayID,
            width: width,
            height: height,
            codec: codec,
            targetFps: clampedFps,
            colorMode: requestedMode,
            hideCursor: hideCursor
        )
        setWarmPaused(false)

        return stateLock.withLock {
            lifecycleGeneration &+= 1
            pendingOrActiveConfig = switchSig
            let myGen = lifecycleGeneration
            let prevTask = lifecycleTailTask
            let runner = Task<Bool, Error> { [weak self] in
                await prevTask?.value
                guard let self, self.isGenerationCurrent(myGen) else {
                    return false
                }

                let liveSnap: (stream: SCStream, width: UInt16, height: UInt16, codec: VelaVideoCodec, colorMode: VelaVideoColorMode, hasEncoder: Bool)? = self.stateLock.withLock {
                    guard let s = self.stream else { return nil }
                    return (s, self.width, self.height, self.codec, self.activeColorModeStorage, self.compressionSession != nil)
                }

                if let live = liveSnap {
                    do {
                        guard let scDisplay = try await self.resolveSCDisplay(
                            displayID: displayID,
                            allowCache: true,
                            isCurrent: { [weak self] in self?.isGenerationCurrent(myGen) ?? false }
                        ) else {
                            self.stateLock.withLock {
                                if self.lifecycleGeneration == myGen {
                                    self.pendingOrActiveConfig = nil
                                }
                            }
                            return false
                        }
                        guard self.isGenerationCurrent(myGen) else { return false }

                        self.stateLock.withLock {
                            self.switchingInFlight = true
                            self.motionGeneration &+= 1
                        }

                        let encoderNeedsRebuild = !live.hasEncoder
                            || live.width != width
                            || live.height != height
                            || live.codec != codec
                            || live.colorMode != requestedMode

                        let resolvedMode: VelaVideoColorMode
                        if encoderNeedsRebuild {
                            guard let configuredMode = try self.configureEncoder(
                                width: Int32(width),
                                height: Int32(height),
                                codec: codec,
                                colorMode: requestedMode,
                                expectedGen: myGen
                            ) else {
                                self.stateLock.withLock {
                                    self.switchingInFlight = false
                                    if self.lifecycleGeneration == myGen {
                                        self.pendingOrActiveConfig = nil
                                    }
                                }
                                return false
                            }
                            resolvedMode = configuredMode
                        } else {
                            resolvedMode = live.colorMode
                        }
                        guard self.isGenerationCurrent(myGen) else {
                            self.stateLock.withLock { self.switchingInFlight = false }
                            return false
                        }

                        let filter = SCContentFilter(display: scDisplay, excludingWindows: self.currentExcludedHudWindows())
                        let config = self.buildStreamConfiguration(
                            width: width,
                            height: height,
                            clampedFps: clampedFps,
                            resolvedMode: resolvedMode,
                            codec: codec,
                            hideCursor: hideCursor
                        )

                        try await live.stream.updateContentFilter(filter)
                        try await live.stream.updateConfiguration(config)

                        guard self.isGenerationCurrent(myGen) else {
                            self.stateLock.withLock { self.switchingInFlight = false }
                            return false
                        }

                        self.stateLock.withLock {
                            let resolvedAbr = self.resolvedStartupAbrTargetLocked(requestedFps: clampedFps)
                            self.activeFilter = filter
                            self.activeDisplayID = displayID
                            self.codec = codec
                            self.width = width
                            self.height = height
                            self.baseCaptureWidth = width
                            self.baseCaptureHeight = height
                            self.baseCaptureFps = clampedFps
                            self.drsTargetFps = clampedFps
                            self.bppDrsController.setBaseGeometry(width: Int(width), height: Int(height), fps: clampedFps)
                            self.drsReconfigInFlight = false
                            self.warmSnapshotPixelBuffer = nil
                            self.warmSnapshotMotionGen = 0
                            self.warmSnapshotCapturedAtNs = 0
                            self.lastSubmittedPtsSeconds = 0.0
                            self.visionEngine.reset()
                            self.visionEngine.setGeometry(width: width, height: height, targetFps: UInt8(clamping: resolvedAbr.targetFps))
                            self.lastVisionSampleNs = 0
                            self.appliedVisionRefinePass = 0
                            self.appliedVisionBitrateKbps = self.appliedEncoderBitrateKbps
                            self.targetFps = resolvedAbr.targetFps
                            self.hideCursorStorage = hideCursor
                            self.activeColorModeStorage = resolvedMode
                            self.gopId &+= 1
                            self.frameId = 0
                            self.forceNextKeyframe = true
                            self.loggedFirstKeyframe = false
                            self.lastEncodedFrameNs = 0
                            self.dimensionMismatchTracker.reset()
                            self.switchingInFlight = false
                        }
                        self.captureQueue.async { [weak self] in
                            self?.cancelRefineAndWarmCopyOnCaptureQueue()
                        }
                        VelaDiagnosticLog.log("capture", "Hot-switched SCStream to displayID=\(displayID) \(width)x\(height) \(clampedFps)Hz codec=\(codec.rawValue) mode=\(resolvedMode.rawValue)")
                        return true
                    } catch {
                        self.stateLock.withLock {
                            self.switchingInFlight = false
                            self.cachedDisplays.removeValue(forKey: displayID)
                        }
                        guard self.isGenerationCurrent(myGen) else { return false }
                        print("[vela-capture] In-place SCStream hot-switch failed (\(error.localizedDescription)); falling back to cold start")
                        VelaDiagnosticLog.log("capture", level: "WARN", "In-place SCStream hot-switch failed for displayID=\(displayID); falling back to cold start: \(error.localizedDescription)")
                    }
                }

                // Cold-start fallback inside the same serialized generation (preserves strict FIFO ordering).
                await self.stopActiveResources()
                guard self.isGenerationCurrent(myGen) else { return false }

                guard let scDisplay = try await self.resolveSCDisplay(
                    displayID: displayID,
                    allowCache: false,
                    isCurrent: { [weak self] in self?.isGenerationCurrent(myGen) ?? false }
                ) else {
                    self.stateLock.withLock {
                        if self.lifecycleGeneration == myGen {
                            self.pendingOrActiveConfig = nil
                        }
                    }
                    return false
                }

                self.stateLock.withLock {
                    let resolvedAbr = self.resolvedStartupAbrTargetLocked(requestedFps: clampedFps)
                    self.codec = codec
                    self.width = width
                    self.height = height
                    self.baseCaptureWidth = width
                    self.baseCaptureHeight = height
                    self.baseCaptureFps = clampedFps
                    self.drsTargetFps = clampedFps
                    self.bppDrsController.setBaseGeometry(width: Int(width), height: Int(height), fps: clampedFps)
                    self.drsReconfigInFlight = false
                    self.warmSnapshotPixelBuffer = nil
                    self.warmSnapshotMotionGen = 0
                    self.warmSnapshotCapturedAtNs = 0
                    self.lastSubmittedPtsSeconds = 0.0
                    self.visionEngine.reset()
                    self.visionEngine.setGeometry(width: width, height: height, targetFps: UInt8(clamping: resolvedAbr.targetFps))
                    self.lastVisionSampleNs = 0
                    self.appliedVisionRefinePass = 0
                    self.appliedVisionBitrateKbps = resolvedAbr.bitrateKbps
                    self.bitrateKbps = resolvedAbr.bitrateKbps
                    self.targetFps = resolvedAbr.targetFps
                    self.hideCursorStorage = hideCursor
                    self.gopId &+= 1
                    self.frameId = 0
                    self.forceNextKeyframe = true
                    self.loggedFirstKeyframe = false
                    self.lastEncodedFrameNs = 0
                    self.dimensionMismatchTracker.reset()
                }
                self.captureQueue.async { [weak self] in
                    self?.cancelRefineAndWarmCopyOnCaptureQueue()
                }

                guard let resolvedMode = try self.configureEncoder(
                    width: Int32(width),
                    height: Int32(height),
                    codec: codec,
                    colorMode: requestedMode,
                    expectedGen: myGen
                ) else {
                    self.stateLock.withLock {
                        if self.lifecycleGeneration == myGen {
                            self.pendingOrActiveConfig = nil
                        }
                    }
                    return false
                }
                let filter = SCContentFilter(display: scDisplay, excludingWindows: self.currentExcludedHudWindows())
                let config = self.buildStreamConfiguration(
                    width: width,
                    height: height,
                    clampedFps: clampedFps,
                    resolvedMode: resolvedMode,
                    codec: codec,
                    hideCursor: hideCursor
                )
                self.audioEncoder.reset()
                let scStream = SCStream(filter: filter, configuration: config, delegate: self)
                try scStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: self.captureQueue)
                try scStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: self.audioQueue)

                guard self.isGenerationCurrent(myGen) else {
                    self.teardownEncoder()
                    return false
                }

                self.stateLock.withLock {
                    self.stream = scStream
                    self.activeFilter = filter
                    self.activeDisplayID = displayID
                    self.activeColorModeStorage = resolvedMode
                }

                do {
                    try await scStream.startCapture()
                    VelaDiagnosticLog.log("capture", "Cold-started SCStream after switch displayID=\(displayID) \(width)x\(height) \(clampedFps)Hz codec=\(codec.rawValue) mode=\(resolvedMode.rawValue)")
                } catch {
                    VelaDiagnosticLog.log("capture", level: "ERROR", "Cold-start SCStream failed displayID=\(displayID): \(error.localizedDescription)")
                    self.stateLock.withLock {
                        if self.stream === scStream {
                            self.stream = nil
                            self.activeFilter = nil
                            self.activeDisplayID = kCGNullDirectDisplay
                        }
                        if self.lifecycleGeneration == myGen {
                            self.pendingOrActiveConfig = nil
                        }
                    }
                    try? await scStream.stopCapture()
                    self.audioEncoder.reset()
                    self.teardownEncoder()
                    throw error
                }
                guard self.isGenerationCurrent(myGen) else {
                    try? await scStream.stopCapture()
                    await self.stopActiveResources()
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
        let startSig = CaptureConfigSignature(
            displayID: displayID,
            width: width,
            height: height,
            codec: codec,
            targetFps: clampedFps,
            colorMode: requestedMode,
            hideCursor: hideCursor
        )
        stateLock.withLock {
            pendingOrActiveConfig = startSig
        }

        struct PreparedCapture: @unchecked Sendable {
            let stream: SCStream
            let filter: SCContentFilter
            let resolvedMode: VelaVideoColorMode
        }

        return enqueueSerializedLifecycleStartWithGeneration(
            prepare: { [weak self] myGen, isCurrent -> PreparedCapture? in
                guard let self, isCurrent() else { return nil }
                guard let scDisplay = try await self.resolveSCDisplay(
                    displayID: displayID,
                    allowCache: false,
                    isCurrent: isCurrent
                ) else {
                    guard isCurrent() else { return nil }
                    throw NSError(domain: "VelaCapture", code: -1, userInfo: [NSLocalizedDescriptionKey: "Display \(displayID) not found in SCShareableContent"])
                }

                let stillCurrent: Bool = self.stateLock.withLock {
                    guard self.lifecycleGeneration == myGen, !self.isWarmPaused else { return false }
                    self.codec = codec
                    self.width = width
                    self.height = height
                    self.baseCaptureWidth = width
                    self.baseCaptureHeight = height
                    self.baseCaptureFps = clampedFps
                    self.drsTargetFps = clampedFps
                    self.bppDrsController.setBaseGeometry(width: Int(width), height: Int(height), fps: clampedFps)
                    self.drsReconfigInFlight = false
                    self.warmSnapshotPixelBuffer = nil
                    self.warmSnapshotMotionGen = 0
                    self.warmSnapshotCapturedAtNs = 0
                    self.lastSubmittedPtsSeconds = 0.0
                    let resolvedAbr = self.resolvedStartupAbrTargetLocked(requestedFps: clampedFps)
                    self.bitrateKbps = resolvedAbr.bitrateKbps
                    self.targetFps = resolvedAbr.targetFps
                    self.rateGovernor.reset()
                    self.visionEngine.reset()
                    self.visionEngine.setGeometry(width: width, height: height, targetFps: UInt8(clamping: resolvedAbr.targetFps))
                    self.lastVisionSampleNs = 0
                    self.appliedEncoderBitrateKbps = resolvedAbr.bitrateKbps
                    self.appliedVisionBitrateKbps = resolvedAbr.bitrateKbps
                    self.appliedVisionRefinePass = 0
                    self.lastLoggedGovernorStateGoverning = false
                    self.hideCursorStorage = hideCursor
                    self.gopId &+= 1
                    self.frameId = 0
                    self.forceNextKeyframe = true
                    self.loggedFirstKeyframe = false
                    self.lastEncodedFrameNs = 0
                    self.dimensionMismatchTracker.reset()
                    return true
                }
                guard stillCurrent else { return nil }
                self.captureQueue.async { [weak self] in
                    self?.cancelRefineAndWarmCopyOnCaptureQueue()
                }

                guard let resolvedMode = try self.configureEncoder(
                    width: Int32(width),
                    height: Int32(height),
                    codec: codec,
                    colorMode: requestedMode,
                    expectedGen: myGen
                ) else {
                    return nil
                }

                let filter = SCContentFilter(display: scDisplay, excludingWindows: self.currentExcludedHudWindows())
                let config = self.buildStreamConfiguration(
                    width: width,
                    height: height,
                    clampedFps: clampedFps,
                    resolvedMode: resolvedMode,
                    codec: codec,
                    hideCursor: hideCursor
                )

                self.audioEncoder.reset()
                let scStream = SCStream(filter: filter, configuration: config, delegate: self)
                try scStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: self.captureQueue)
                try scStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: self.audioQueue)
                return PreparedCapture(stream: scStream, filter: filter, resolvedMode: resolvedMode)
            },
            activate: { [weak self] prepared in
                self?.stateLock.withLock {
                    self?.stream = prepared.stream
                    self?.activeFilter = prepared.filter
                    self?.activeDisplayID = displayID
                    self?.activeColorModeStorage = prepared.resolvedMode
                }
            },
            startResource: { prepared in
                try await prepared.stream.startCapture()
                VelaDiagnosticLog.log("capture", "Started SCStream displayID=\(displayID) \(width)x\(height) \(clampedFps)Hz codec=\(codec.rawValue) mode=\(prepared.resolvedMode.rawValue)")
            },
            cleanup: { [weak self] prepared in
                self?.stateLock.withLock {
                    if self?.stream === prepared.stream {
                        self?.stream = nil
                        self?.activeFilter = nil
                        self?.activeDisplayID = kCGNullDirectDisplay
                    }
                    self?.motionGeneration &+= 1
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
        setWarmPaused(false)
        return stateLock.withLock {
            lifecycleGeneration &+= 1
            pendingOrActiveConfig = nil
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

    /// Pure testable gate determining whether a static-screen `SCScreenshotManager` fallback IDR
    /// should be emitted when `requestKeyframe()` sees no fresh `SCStream` buffer within 40ms.
    public static func shouldEmitStaticKeyframeFallback(
        forceNextKeyframe: Bool,
        isWarmPaused: Bool,
        hasActiveStream: Bool,
        hasCompressionSession: Bool,
        nowNs: UInt64,
        lastSyntheticKeyframeNs: UInt64
    ) -> Bool {
        guard forceNextKeyframe, !isWarmPaused, hasActiveStream, hasCompressionSession else {
            return false
        }
        if lastSyntheticKeyframeNs > 0 && nowNs >= lastSyntheticKeyframeNs {
            return (nowNs - lastSyntheticKeyframeNs) >= staticKeyframeMinIntervalNs
        }
        return true
    }

    /// Converts a `CGImage` into an IOSurface-backed `32BGRA` `CVPixelBuffer` suitable for
    /// feeding directly into `VTCompressionSessionEncodeFrame`.
    internal static func makePixelBuffer(from cgImage: CGImage, width: Int, height: Int) -> CVPixelBuffer? {
        guard width >= 16, height >= 16 else { return nil }
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
            kCVPixelBufferCGImageCompatibilityKey: true,
            kCVPixelBufferCGBitmapContextCompatibilityKey: true,
        ]
        var pixelBufferOut: CVPixelBuffer?
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            attrs as CFDictionary,
            &pixelBufferOut
        )
        guard status == kCVReturnSuccess, let pixelBuffer = pixelBufferOut else {
            return nil
        }
        guard CVPixelBufferLockBaseAddress(pixelBuffer, []) == kCVReturnSuccess else {
            return nil
        }
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, []) }
        guard let baseAddr = CVPixelBufferGetBaseAddress(pixelBuffer) else {
            return nil
        }
        let bytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer)
        let colorSpace = cgImage.colorSpace ?? CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
        guard let ctx = CGContext(
            data: baseAddr,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: bytesPerRow,
            space: colorSpace,
            bitmapInfo: bitmapInfo
        ) else {
            return nil
        }
        ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
        return pixelBuffer
    }

    /// Lightweight plane-by-plane copy into a private IOSurface-backed `CVPixelBuffer` so
    /// `CapturePipeline` keeps a warm latest frame without ever retaining SCStream's pool buffers.
    internal static func copyPixelBufferToPrivateIOSurface(
        _ source: CVPixelBuffer,
        reusing existing: CVPixelBuffer?
    ) -> CVPixelBuffer? {
        let w = CVPixelBufferGetWidth(source)
        let h = CVPixelBufferGetHeight(source)
        let fmt = CVPixelBufferGetPixelFormatType(source)
        guard w >= 16, h >= 16 else { return nil }

        let dst: CVPixelBuffer
        if let existing,
           CVPixelBufferGetWidth(existing) == w,
           CVPixelBufferGetHeight(existing) == h,
           CVPixelBufferGetPixelFormatType(existing) == fmt {
            dst = existing
        } else {
            var created: CVPixelBuffer?
            let attrs: [CFString: Any] = [
                kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
                kCVPixelBufferMetalCompatibilityKey: kCFBooleanTrue as Any,
            ]
            let status = CVPixelBufferCreate(
                kCFAllocatorDefault,
                w,
                h,
                fmt,
                attrs as CFDictionary,
                &created
            )
            guard status == kCVReturnSuccess, let pb = created else { return nil }
            dst = pb
        }

        guard CVPixelBufferLockBaseAddress(source, .readOnly) == kCVReturnSuccess else { return nil }
        defer { CVPixelBufferUnlockBaseAddress(source, .readOnly) }
        guard CVPixelBufferLockBaseAddress(dst, []) == kCVReturnSuccess else { return nil }
        defer { CVPixelBufferUnlockBaseAddress(dst, []) }

        let planeCount = CVPixelBufferGetPlaneCount(source)
        if planeCount == 0 {
            guard let srcBase = CVPixelBufferGetBaseAddress(source),
                  let dstBase = CVPixelBufferGetBaseAddress(dst) else { return nil }
            let srcStride = CVPixelBufferGetBytesPerRow(source)
            let dstStride = CVPixelBufferGetBytesPerRow(dst)
            let copyBytes = min(srcStride, dstStride)
            for row in 0..<h {
                memcpy(dstBase.advanced(by: row * dstStride), srcBase.advanced(by: row * srcStride), copyBytes)
            }
        } else {
            guard planeCount == CVPixelBufferGetPlaneCount(dst) else { return nil }
            for plane in 0..<planeCount {
                guard let srcBase = CVPixelBufferGetBaseAddressOfPlane(source, plane),
                      let dstBase = CVPixelBufferGetBaseAddressOfPlane(dst, plane) else { return nil }
                let planeH = min(CVPixelBufferGetHeightOfPlane(source, plane), CVPixelBufferGetHeightOfPlane(dst, plane))
                let srcStride = CVPixelBufferGetBytesPerRowOfPlane(source, plane)
                let dstStride = CVPixelBufferGetBytesPerRowOfPlane(dst, plane)
                let copyBytes = min(srcStride, dstStride)
                for row in 0..<planeH {
                    memcpy(dstBase.advanced(by: row * dstStride), srcBase.advanced(by: row * srcStride), copyBytes)
                }
            }
        }
        return dst
    }

    /// Renders a scaled `CGImage` from this pipeline's warm private `IOSurface` if active and fresh.
    internal func warmSnapshotCGImage(
        forDisplayID displayID: CGDirectDisplayID,
        maxWidth: UInt16,
        maxPixels: Int?,
        includeCursor: Bool
    ) -> CGImage? {
        let nowNs = DispatchTime.now().uptimeNanoseconds
        let pbSnap: (pb: CVPixelBuffer, w: Int, h: Int)? = stateLock.withLock {
            guard !isWarmPaused,
                  stream != nil,
                  !switchingInFlight,
                  warmSnapshotDisplayID == displayID,
                  warmSnapshotIncludesCursor == includeCursor,
                  let pb = warmSnapshotPixelBuffer,
                  nowNs >= warmSnapshotCapturedAtNs,
                  (nowNs - warmSnapshotCapturedAtNs) <= Self.warmSnapshotMaxAgeNs
            else { return nil }
            return (pb, Int(warmSnapshotWidth), Int(warmSnapshotHeight))
        }
        guard let pbSnap else { return nil }
        let dims = Self.computeSnapshotDimensions(
            sourceWidth: pbSnap.w,
            sourceHeight: pbSnap.h,
            maxWidth: maxWidth,
            maxPixels: maxPixels
        )
        var ciImage = CIImage(cvPixelBuffer: pbSnap.pb)
        let scaleX = CGFloat(dims.width) / max(1.0, ciImage.extent.width)
        let scaleY = CGFloat(dims.height) / max(1.0, ciImage.extent.height)
        if abs(scaleX - 1.0) > 0.005 || abs(scaleY - 1.0) > 0.005 {
            ciImage = ciImage.transformed(by: CGAffineTransform(scaleX: scaleX, y: scaleY))
        }
        return Self.sharedCIContext.createCGImage(ciImage, from: CGRect(x: 0, y: 0, width: dims.width, height: dims.height))
    }

    private static func findWarmSnapshotCGImage(
        displayID: CGDirectDisplayID,
        maxWidth: UInt16,
        maxPixels: Int?,
        includeCursor: Bool
    ) -> CGImage? {
        let pipelines: [CapturePipeline] = activePipelinesLock.withLock { list in
            list.compactMap(\.pipeline)
        }
        for p in pipelines {
            if let img = p.warmSnapshotCGImage(
                forDisplayID: displayID,
                maxWidth: maxWidth,
                maxPixels: maxPixels,
                includeCursor: includeCursor
            ) {
                return img
            }
        }
        return nil
    }

    public func requestKeyframe() {
        let reqGen: UInt64 = stateLock.withLock {
            forceNextKeyframe = true
            keyframeFallbackGeneration &+= 1
            return keyframeFallbackGeneration
        }
        captureQueue.async { [weak self] in
            guard let self else { return }
            self.syntheticKeyframeWorkItem?.cancel()
            self.syntheticKeyframeWorkItem = nil
            let work = DispatchWorkItem { [weak self] in
                guard let self else { return }
                self.syntheticKeyframeWorkItem = nil
                let nowNs = DispatchTime.now().uptimeNanoseconds
                var warmPbCandidate: CVPixelBuffer? = nil
                let snap: (filter: SCContentFilter, width: UInt16, height: UInt16, codec: VelaVideoCodec, colorMode: VelaVideoColorMode, hideCursor: Bool, lifecycleGen: UInt64, governedFps: Int)? = self.stateLock.withLock {
                    guard self.keyframeFallbackGeneration == reqGen,
                          Self.shouldEmitStaticKeyframeFallback(
                              forceNextKeyframe: self.forceNextKeyframe,
                              isWarmPaused: self.isWarmPaused,
                              hasActiveStream: self.stream != nil,
                              hasCompressionSession: self.compressionSession != nil,
                              nowNs: nowNs,
                              lastSyntheticKeyframeNs: self.lastSyntheticKeyframeNs
                          ),
                          let filter = self.activeFilter,
                          !self.switchingInFlight
                    else { return nil }
                    self.lastSyntheticKeyframeNs = nowNs
                    let activeFps = self.effectiveCaptureTargetFpsLocked()
                    let governed = self.rateGovernor.effectiveFps(forTargetFps: activeFps, targetBitrateKbps: self.bitrateKbps)
                    if self.warmSnapshotLifecycleGen == self.lifecycleGeneration
                        && self.warmSnapshotDisplayID == self.activeDisplayID
                        && self.warmSnapshotWidth == self.width
                        && self.warmSnapshotHeight == self.height {
                        warmPbCandidate = self.warmSnapshotPixelBuffer
                    }
                    return (filter, self.width, self.height, self.codec, self.activeColorModeStorage, self.hideCursorStorage, self.lifecycleGeneration, governed)
                }
                guard let snap else { return }
                // Fast path: re-encode directly from our warm private IOSurface with zero cold SCScreenshotManager stream!
                if let warmPb = warmPbCandidate {
                    let encodeNowNs = DispatchTime.now().uptimeNanoseconds
                    let session: VTCompressionSession? = self.stateLock.withLock {
                        guard !self.isWarmPaused,
                              self.lifecycleGeneration == snap.lifecycleGen,
                              self.keyframeFallbackGeneration == reqGen,
                              self.forceNextKeyframe,
                              !self.switchingInFlight,
                              let s = self.compressionSession
                        else { return nil }
                        self.forceNextKeyframe = false
                        self.lastEncodedFrameNs = encodeNowNs
                        return s
                    }
                    if let session {
                        let pts = CMTime(seconds: Double(encodeNowNs) / 1_000_000_000.0, preferredTimescale: 1_000_000)
                        let duration = CMTime(value: 1, timescale: CMTimeScale(max(15, snap.governedFps)))
                        let frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
                        let status = VTCompressionSessionEncodeFrame(
                            session,
                            imageBuffer: warmPb,
                            presentationTimeStamp: pts,
                            duration: duration,
                            frameProperties: frameProps,
                            sourceFrameRefcon: nil,
                            infoFlagsOut: nil
                        )
                        if status == noErr {
                            VelaDiagnosticLog.log("capture", "Emitted warm-IOSurface fallback IDR \(snap.width)x\(snap.height)")
                            return
                        }
                    }
                }
                self.syntheticKeyframeTask?.cancel()
                let task = Task.detached(priority: .userInitiated) { [weak self] in
                    let cfg = SCStreamConfiguration()
                    cfg.width = Int(snap.width)
                    cfg.height = Int(snap.height)
                    cfg.showsCursor = !snap.hideCursor
                    cfg.capturesAudio = false
                    cfg.colorSpaceName = Self.colorSpaceName(for: snap.colorMode, codec: snap.codec)

                    guard let cgImage = try? await SCScreenshotManager.captureImage(contentFilter: snap.filter, configuration: cfg) else {
                        return
                    }
                    guard !Task.isCancelled, let self, !self.isWarmPaused else { return }
                    guard let pb = Self.makePixelBuffer(from: cgImage, width: Int(snap.width), height: Int(snap.height)) else {
                        return
                    }
                    struct SendablePixelBuffer: @unchecked Sendable { let value: CVPixelBuffer }
                    let sendablePb = SendablePixelBuffer(value: pb)
                    self.captureQueue.async { [weak self] in
                        guard let self else { return }
                        let encodeNowNs = DispatchTime.now().uptimeNanoseconds
                        let session: VTCompressionSession? = self.stateLock.withLock {
                            guard !self.isWarmPaused,
                                  self.lifecycleGeneration == snap.lifecycleGen,
                                  self.keyframeFallbackGeneration == reqGen,
                                  self.forceNextKeyframe,
                                  !self.switchingInFlight,
                                  let s = self.compressionSession
                            else { return nil }
                            self.forceNextKeyframe = false
                            self.lastEncodedFrameNs = encodeNowNs
                            return s
                        }
                        guard let session else { return }
                        let pts = CMTime(seconds: Double(encodeNowNs) / 1_000_000_000.0, preferredTimescale: 1_000_000)
                        let duration = CMTime(value: 1, timescale: CMTimeScale(max(15, snap.governedFps)))
                        let frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
                        let status = VTCompressionSessionEncodeFrame(
                            session,
                            imageBuffer: sendablePb.value,
                            presentationTimeStamp: pts,
                            duration: duration,
                            frameProperties: frameProps,
                            sourceFrameRefcon: nil,
                            infoFlagsOut: nil
                        )
                        if status == noErr {
                            VelaDiagnosticLog.log("capture", "Emitted static-screen fallback IDR \(snap.width)x\(snap.height)")
                        } else {
                            VelaDiagnosticLog.log("capture", level: "WARN", "Static-screen fallback IDR encode failed status=\(status)")
                        }
                    }
                }
                self.syntheticKeyframeTask = task
            }
            self.syntheticKeyframeWorkItem = work
            self.captureQueue.asyncAfter(deadline: .now() + .milliseconds(Self.staticKeyframeFallbackDelayMs), execute: work)
        }
    }

    @discardableResult
    public func updateBitrate(
        kbps: UInt32,
        fps: UInt8,
        wireBudgetKbps: UInt32? = nil,
        audioBitrateKbps: UInt32 = 0
    ) -> Bool {
        let clampedFps = Int(max(15, min(120, fps)))
        let nowNs = DispatchTime.now().uptimeNanoseconds
        stateLock.lock()
        // Honor ABR-provided bitrates up to `maxHighRefreshBitrateKbps` (50 Mbps) even at <=60Hz
        // so ultra-low-RTT USB 45 Mbps ABR boosts from `vela-ffi` are never clamped away.
        let effectiveMaxKbps = max(explicitMaxBitrateKbps, Self.maxHighRefreshBitrateKbps)
        let clampedKbps = Self.clampBitrateKbps(kbps, maxKbps: effectiveMaxKbps)
        let bitrateChanged = (clampedKbps != self.bitrateKbps)
        let fpsChanged = (clampedFps != self.targetFps)
        self.bitrateKbps = clampedKbps
        if let wire = wireBudgetKbps, wire > 0 {
            let mediaBudget = wire > audioBitrateKbps ? (wire - audioBitrateKbps) : Self.minBitrateKbps
            self.drsMediaBudgetKbps = Self.clampBitrateKbps(mediaBudget, maxKbps: effectiveMaxKbps)
        } else {
            self.drsMediaBudgetKbps = nil
        }
        self.targetFps = clampedFps
        self.cachedAbrTarget = (kbps: clampedKbps, fps: clampedFps)
        let decision = self.rateGovernor.onTargetChanged(
            targetBitrateKbps: clampedKbps,
            targetFps: clampedFps,
            nowNs: nowNs
        )
        let effectiveChanged = (decision.effectiveBitrateKbps != self.appliedEncoderBitrateKbps)
        let effectiveFps = min(decision.effectiveFps, self.drsTargetFps)
        if bitrateChanged || effectiveChanged {
            self.appliedEncoderBitrateKbps = decision.effectiveBitrateKbps
            self.appliedVisionBitrateKbps = decision.effectiveBitrateKbps
            self.appliedVisionRefinePass = 0
        }
        if fpsChanged {
            self.visionEngine.setGeometry(width: self.width, height: self.height, targetFps: UInt8(clamping: effectiveFps))
        }
        let session = self.compressionSession
        stateLock.unlock()

        guard bitrateChanged || fpsChanged || effectiveChanged else { return false }

        if let session {
            if bitrateChanged || effectiveChanged {
                applyEncoderBitrateProperties(
                    to: session,
                    effectiveBitrateKbps: decision.effectiveBitrateKbps,
                    isPostScrollSettle: false,
                    targetFps: effectiveFps
                )
            }
            if fpsChanged {
                VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: effectiveFps as CFNumber)
            }
        }
        return bitrateChanged || fpsChanged
    }

    private func applyEncoderBitrateProperties(
        to session: VTCompressionSession,
        effectiveBitrateKbps: UInt32,
        isPostScrollSettle: Bool = false,
        targetFps: Int? = nil
    ) {
        let resolvedFps = targetFps ?? stateLock.withLock { self.effectiveCaptureTargetFpsLocked() }
        let profile = Self.encoderBitrateProfile(
            forEffectiveBitrateKbps: effectiveBitrateKbps,
            isPostScrollSettle: isPostScrollSettle,
            targetFps: resolvedFps
        )
        let bps = Int(profile.averageBitrateKbps) * 1000
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: bps as CFNumber)
        let limits = profile.dataRateLimits
        let limitStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
        let desiredBaseLayerFps = Self.temporalBaseLayerFps(
            forEffectiveBitrateKbps: effectiveBitrateKbps,
            targetFps: resolvedFps
        )
        let shouldUpdateTemporal: Bool = stateLock.withLock {
            if self.appliedTemporalBaseLayerFps == desiredBaseLayerFps {
                return false
            }
            self.appliedTemporalBaseLayerFps = desiredBaseLayerFps
            return true
        }
        if shouldUpdateTemporal {
            // Configure temporal scalability on constrained WAN (< 18 Mbps) so VideoToolbox marks
            // enhancement frames `IsDependedOnByOthers == false` (real `videoFlagDisposable`).
            _ = VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_BaseLayerFrameRate,
                value: desiredBaseLayerFps as CFNumber
            )
        }
        if limitStatus != noErr {
            let shouldLog: Bool = stateLock.withLock {
                if self.loggedDataRateLimitsRejection { return false }
                self.loggedDataRateLimitsRejection = true
                return true
            }
            if shouldLog {
                print("[vela-capture] Warning: VTSessionSetProperty(DataRateLimits) rejected (status=\(limitStatus)) for eff=\(effectiveBitrateKbps)kbps; relying on closed-loop rate governor")
                VelaDiagnosticLog.log("capture", level: "WARN", "VTSessionSetProperty(DataRateLimits) rejected status=\(limitStatus) eff=\(effectiveBitrateKbps)kbps")
            }
        }
    }

    private func applyRefinementEncoderProperties(
        to session: VTCompressionSession,
        directive: VelaVisionEngine.Directive,
        targetFps: Int
    ) {
        let profile = Self.refinementEncoderProperties(for: directive, targetFps: targetFps)
        let bps = Int(profile.averageBitrateKbps) * 1000
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: bps as CFNumber)
        _ = VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_DataRateLimits,
            value: profile.dataRateLimits as CFArray
        )
    }

    private func applyGovernorDecisionAsync(effectiveBitrateKbps: UInt32, effectiveFps: Int, expectedGen: UInt64) {
        captureQueue.async { [weak self] in
            guard let self else { return }
            let targetSession: VTCompressionSession? = self.stateLock.withLock {
                guard self.lifecycleGeneration == expectedGen,
                      self.compressionSessionGeneration == expectedGen,
                      let session = self.compressionSession else {
                    return nil
                }
                self.appliedEncoderBitrateKbps = effectiveBitrateKbps
                self.appliedVisionBitrateKbps = effectiveBitrateKbps
                self.appliedVisionRefinePass = 0
                return session
            }
            guard let session = targetSession else { return }
            self.applyEncoderBitrateProperties(
                to: session,
                effectiveBitrateKbps: effectiveBitrateKbps,
                isPostScrollSettle: false
            )
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: effectiveFps as CFNumber)
        }
    }

    /// Applies unified ITU-R BT.709 VUI color signaling to a VideoToolbox compression session
    /// so Android MediaCodec decodes identical colors to the sRGB ScreenCaptureKit source.
    @discardableResult
    public static func applyUnifiedColorProperties(to session: VTCompressionSession) -> [OSStatus] {
        applyColorProperties(to: session, colorMode: .sdr8Bit420, codec: .hevc)
    }

    /// Applies color VUI signaling matching ScreenCaptureKit's active color space:
    /// Display P3 (`P3_D65`) for HEVC 10-bit / 4:4:4 wide-gamut modes, and ITU-R BT.709 for SDR 8-bit 4:2:0.
    @discardableResult
    public static func applyColorProperties(
        to session: VTCompressionSession,
        colorMode: VelaVideoColorMode,
        codec: VelaVideoCodec
    ) -> [OSStatus] {
        let isWideGamut = (codec == .hevc) && (colorMode == .hdr10Bit420 || colorMode == .chroma444)
        let primaries: CFTypeRef = isWideGamut
            ? kCVImageBufferColorPrimaries_P3_D65
            : kCVImageBufferColorPrimaries_ITU_R_709_2
        let matrix: CFTypeRef = kCVImageBufferYCbCrMatrix_ITU_R_709_2

        let primariesStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ColorPrimaries, value: primaries)
        if primariesStatus != noErr {
            print("[vela-capture] Warning: VTSessionSetProperty(ColorPrimaries) failed with status=\(primariesStatus)")
        }

        var transferStatus: OSStatus
        if isWideGamut {
            transferStatus = VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_TransferFunction,
                value: kCVImageBufferTransferFunction_sRGB
            )
            if transferStatus != noErr {
                transferStatus = VTSessionSetProperty(
                    session,
                    key: kVTCompressionPropertyKey_TransferFunction,
                    value: kCVImageBufferTransferFunction_ITU_R_709_2
                )
            }
        } else {
            transferStatus = VTSessionSetProperty(
                session,
                key: kVTCompressionPropertyKey_TransferFunction,
                value: kCVImageBufferTransferFunction_ITU_R_709_2
            )
        }
        if transferStatus != noErr {
            print("[vela-capture] Warning: VTSessionSetProperty(TransferFunction) failed with status=\(transferStatus)")
        }

        let matrixStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_YCbCrMatrix, value: matrix)
        if matrixStatus != noErr {
            print("[vela-capture] Warning: VTSessionSetProperty(YCbCrMatrix) failed with status=\(matrixStatus)")
        }

        return [primariesStatus, transferStatus, matrixStatus]
    }

    private func createCompressionSession(
        width: Int32,
        height: Int32,
        codec: VelaVideoCodec,
        colorMode: VelaVideoColorMode
    ) throws -> (session: VTCompressionSession, boxPtr: UnsafeMutableRawPointer) {
        let codecType: CMVideoCodecType = (codec == .hevc) ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        let encoderSpec: [CFString: Any] = [
            kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: true,
            kVTVideoEncoderSpecification_EnableLowLatencyRateControl: true,
        ]
        let pixelFmt = Self.pixelFormat(for: colorMode, codec: codec)
        let imageBufferAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: pixelFmt,
        ]

        let box = EncoderCallbackBox(self)
        let boxPtr = Unmanaged.passRetained(box).toOpaque()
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
            refcon: boxPtr,
            compressionSessionOut: &sessionOut
        )
        guard status == noErr, let session = sessionOut else {
            Unmanaged<EncoderCallbackBox>.fromOpaque(boxPtr).release()
            throw NSError(domain: "VelaCapture", code: Int(status), userInfo: [NSLocalizedDescriptionKey: "VTCompressionSessionCreate failed: \(status)"])
        }

        let (curFps, curBitrate) = stateLock.withLock {
            let eff = rateGovernor.effectiveBitrateKbps(forTargetBitrateKbps: bitrateKbps)
            appliedEncoderBitrateKbps = eff
            appliedVisionBitrateKbps = eff
            appliedVisionRefinePass = 0
            appliedTemporalBaseLayerFps = -1
            return (rateGovernor.effectiveFps(forTargetFps: effectiveCaptureTargetFpsLocked(), targetBitrateKbps: bitrateKbps), eff)
        }
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        let reorderStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        let allowFrameReorderingDisabled = (reorderStatus == noErr)
        // Request closed-GOP IDR keyframes (prevent Apple Silicon HEVC from emitting Open-GOP
        // CRA frames whose pictures can reference across GOP resets and cause brief visual artifacts
        // on Tailscale/WAN recovery — Issue #16).
        let gopStatus = VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowOpenGOP, value: kCFBooleanFalse)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaximizePowerEfficiency, value: kCFBooleanFalse)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: Self.maxFrameDelayCount as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: curFps as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: Self.maxKeyFrameIntervalFrames as CFNumber)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: Self.maxKeyFrameIntervalSeconds as CFNumber)
        applyEncoderBitrateProperties(to: session, effectiveBitrateKbps: curBitrate)
        Self.applyColorProperties(to: session, colorMode: colorMode, codec: codec)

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
            Unmanaged<EncoderCallbackBox>.fromOpaque(boxPtr).release()
            throw NSError(domain: "VelaCapture", code: Int(profileStatus), userInfo: [NSLocalizedDescriptionKey: "HEVC \(colorMode.rawValue) profile unsupported: \(profileStatus)"])
        }

        let prepStatus = VTCompressionSessionPrepareToEncodeFrames(session)
        if prepStatus != noErr {
            VTCompressionSessionInvalidate(session)
            Unmanaged<EncoderCallbackBox>.fromOpaque(boxPtr).release()
            throw NSError(domain: "VelaCapture", code: Int(prepStatus), userInfo: [NSLocalizedDescriptionKey: "VTCompressionSessionPrepareToEncodeFrames failed for \(codec.rawValue)/\(colorMode.rawValue): \(prepStatus)"])
        }

        // Check the prepared encoder once, after profile selection. Apple Silicon low-latency
        // HEVC with AllowFrameReordering == false does not expose kVTCompressionPropertyKey_AllowOpenGOP
        // (returning kVTPropertyNotSupportedErr / -12900 on both set and read) because B-frames
        // and Open-GOP CRA reordering are already disabled.
        var actual: Unmanaged<CFTypeRef>?
        let readStatus = VTSessionCopyProperty(session, key: kVTCompressionPropertyKey_AllowOpenGOP,
                                               allocator: nil, valueOut: &actual)
        let reported = actual?.takeRetainedValue() as? Bool
        let isOpen = readStatus == noErr ? reported : nil
        let gopLog = Self.videoToolboxGopLogEntry(
            codec: codec,
            width: width,
            height: height,
            setStatus: gopStatus,
            readStatus: readStatus,
            isOpen: isOpen,
            allowFrameReorderingDisabled: allowFrameReorderingDisabled
        )
        VelaDiagnosticLog.log("capture", level: gopLog.level, gopLog.message)
        return (session, boxPtr)
    }

    internal static func isVideoToolboxGopClosedByNoReordering(
        setStatus: OSStatus,
        readStatus: OSStatus,
        isOpen: Bool?,
        allowFrameReorderingDisabled: Bool
    ) -> Bool {
        allowFrameReorderingDisabled
            && setStatus == kVTPropertyNotSupportedErr
            && readStatus == kVTPropertyNotSupportedErr
            && isOpen == nil
    }

    internal static func videoToolboxGopLogLevel(
        setStatus: OSStatus,
        readStatus: OSStatus,
        isOpen: Bool?,
        allowFrameReorderingDisabled: Bool
    ) -> String {
        if setStatus == noErr && isOpen == false {
            return "INFO"
        }
        if isVideoToolboxGopClosedByNoReordering(
            setStatus: setStatus,
            readStatus: readStatus,
            isOpen: isOpen,
            allowFrameReorderingDisabled: allowFrameReorderingDisabled
        ) {
            return "INFO"
        }
        return "WARN"
    }

    internal static func videoToolboxGopLogEntry(
        codec: VelaVideoCodec,
        width: Int32,
        height: Int32,
        setStatus: OSStatus,
        readStatus: OSStatus,
        isOpen: Bool?,
        allowFrameReorderingDisabled: Bool
    ) -> (level: String, message: String) {
        let level = videoToolboxGopLogLevel(
            setStatus: setStatus,
            readStatus: readStatus,
            isOpen: isOpen,
            allowFrameReorderingDisabled: allowFrameReorderingDisabled
        )
        let openGop = isOpen.map { String($0) } ?? "unknown"
        let closedNote = isVideoToolboxGopClosedByNoReordering(
            setStatus: setStatus,
            readStatus: readStatus,
            isOpen: isOpen,
            allowFrameReorderingDisabled: allowFrameReorderingDisabled
        ) ? " closed_by_no_reordering=true" : ""
        let message = "VideoToolbox GOP codec=\(codec.rawValue) size=\(width)x\(height) set=\(setStatus) read=\(readStatus) open=\(openGop)\(closedNote)"
        return (level, message)
    }

    @discardableResult
    internal func configureEncoder(
        width: Int32,
        height: Int32,
        codec: VelaVideoCodec,
        colorMode: VelaVideoColorMode,
        expectedGen: UInt64
    ) throws -> VelaVideoColorMode? {
        encoderConfigLock.lock()
        defer { encoderConfigLock.unlock() }

        guard isGenerationCurrent(expectedGen) else { return nil }
        teardownEncoderLocked()
        guard isGenerationCurrent(expectedGen) else { return nil }

        let resolvedMode: VelaVideoColorMode
        let created: (session: VTCompressionSession, boxPtr: UnsafeMutableRawPointer)
        if codec == .hevc && (colorMode == .hdr10Bit420 || colorMode == .chroma444) {
            do {
                created = try createCompressionSession(width: width, height: height, codec: codec, colorMode: colorMode)
                resolvedMode = colorMode
            } catch {
                print("[vela-capture] \(colorMode.rawValue) unavailable (\(error.localizedDescription)); falling back to 8-bit 4:2:0")
                VelaDiagnosticLog.log("capture", level: "WARN", "Encoder \(codec.rawValue)/\(colorMode.rawValue) unavailable; falling back to sdr8Bit420: \(error.localizedDescription)")
                created = try createCompressionSession(width: width, height: height, codec: codec, colorMode: .sdr8Bit420)
                resolvedMode = .sdr8Bit420
            }
        } else {
            created = try createCompressionSession(width: width, height: height, codec: codec, colorMode: .sdr8Bit420)
            resolvedMode = .sdr8Bit420
        }

        let installResult: (installed: Bool, displacedSession: VTCompressionSession?, displacedBoxPtr: UnsafeMutableRawPointer?, onInvalidated: (@Sendable () -> Void)?) = stateLock.withLock {
            guard self.lifecycleGeneration == expectedGen else {
                return (false, nil, nil, nil)
            }
            let oldSession = self.compressionSession
            let oldBoxPtr = self.compressionCallbackBoxPtr
            let cb = self.onEncoderInvalidatedForTest
            self.compressionSession = created.session
            self.compressionCallbackBoxPtr = created.boxPtr
            self.compressionSessionGeneration = expectedGen
            self.compressionSessionDimensions = (width, height)
            self.activeColorModeStorage = resolvedMode
            return (true, oldSession, oldBoxPtr, cb)
        }

        if !installResult.installed {
            VTCompressionSessionInvalidate(created.session)
            Unmanaged<EncoderCallbackBox>.fromOpaque(created.boxPtr).release()
            return nil
        }
        if let displacedSession = installResult.displacedSession {
            VTCompressionSessionInvalidate(displacedSession)
            installResult.onInvalidated?()
        }
        if let displacedBoxPtr = installResult.displacedBoxPtr {
            Unmanaged<EncoderCallbackBox>.fromOpaque(displacedBoxPtr).release()
        }
        VelaDiagnosticLog.log("capture", "Configured encoder \(width)x\(height) codec=\(codec.rawValue) mode=\(resolvedMode.rawValue)")
        return resolvedMode
    }

    private func teardownEncoder() {
        encoderConfigLock.lock()
        defer { encoderConfigLock.unlock() }
        teardownEncoderLocked()
    }

    private func teardownEncoderLocked() {
        captureQueue.async { [weak self] in
            self?.cancelRefineAndWarmCopyOnCaptureQueue()
        }

        let (session, boxPtr, onInvalidated): (VTCompressionSession?, UnsafeMutableRawPointer?, (@Sendable () -> Void)?) = stateLock.withLock {
            let s = compressionSession
            let p = compressionCallbackBoxPtr
            let cb = onEncoderInvalidatedForTest
            compressionSession = nil
            compressionCallbackBoxPtr = nil
            compressionSessionGeneration = 0
            compressionSessionDimensions = (0, 0)
            return (s, p, cb)
        }

        if let session {
            VTCompressionSessionInvalidate(session)
            onInvalidated?()
        }
        if let boxPtr {
            Unmanaged<EncoderCallbackBox>.fromOpaque(boxPtr).release()
        }
    }

    fileprivate func recoverCompressionSession(reason: String, status: OSStatus) {
        let params: (width: Int32, height: Int32, codec: VelaVideoCodec, colorMode: VelaVideoColorMode, gen: UInt64)? = stateLock.withLock {
            guard !encoderRecoveryInFlight, stream != nil else { return nil }
            encoderRecoveryInFlight = true
            return (Int32(width), Int32(height), codec, activeColorModeStorage, lifecycleGeneration)
        }
        guard let params else { return }

        print("[vela-capture] \(reason) failed (status=\(status)); recreating VideoToolbox session + forcing IDR")
        VelaDiagnosticLog.log("capture", level: "WARN", "Encoder recovery triggered reason=\(reason) OSStatus=\(status); recreating VideoToolbox session")
        enqueueCompressionRecovery(
            width: params.width,
            height: params.height,
            codec: params.codec,
            colorMode: params.colorMode,
            expectedGen: params.gen
        )
    }

    internal func enqueueCompressionRecovery(
        width: Int32,
        height: Int32,
        codec: VelaVideoCodec,
        colorMode: VelaVideoColorMode,
        expectedGen: UInt64,
        completion: (@Sendable (Bool) -> Void)? = nil
    ) {
        captureQueue.async { [weak self] in
            guard let self else {
                completion?(false)
                return
            }
            defer {
                self.stateLock.withLock { self.encoderRecoveryInFlight = false }
            }
            guard self.isGenerationCurrent(expectedGen) else {
                completion?(false)
                return
            }
            do {
                guard let resolvedMode = try self.configureEncoder(
                    width: width,
                    height: height,
                    codec: codec,
                    colorMode: colorMode,
                    expectedGen: expectedGen
                ) else {
                    completion?(false)
                    return
                }
                let updated: Bool = self.stateLock.withLock {
                    guard self.lifecycleGeneration == expectedGen else { return false }
                    self.activeColorModeStorage = resolvedMode
                    self.gopId &+= 1
                    self.forceNextKeyframe = true
                    return true
                }
                completion?(updated)
            } catch {
                print("[vela-capture] VideoToolbox session recovery failed: \(error.localizedDescription)")
                VelaDiagnosticLog.log("capture", level: "ERROR", "VideoToolbox session recovery failed: \(error.localizedDescription)")
                completion?(false)
            }
        }
    }

    public func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        if isWarmPaused {
            return
        }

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

        let nowNs = DispatchTime.now().uptimeNanoseconds
        let observedPacerQueueDelayMs = pacerQueueDelayMsProvider?() ?? 0
        let pbWidth = CVPixelBufferGetWidth(pixelBuffer)
        let pbHeight = CVPixelBufferGetHeight(pixelBuffer)
        stateLock.lock()
        guard !switchingInFlight,
              self.stream === stream,
              let session = compressionSession
        else {
            stateLock.unlock()
            return
        }
        if !Self.doesPixelBufferMatchExpectedSize(
            bufferWidth: pbWidth,
            bufferHeight: pbHeight,
            expectedWidth: self.width,
            expectedHeight: self.height
        ) {
            var recoveryAction: (
                displayID: CGDirectDisplayID,
                newWidth: UInt16,
                newHeight: UInt16,
                expectedWidth: UInt16,
                expectedHeight: UInt16,
                codec: VelaVideoCodec,
                fps: Int,
                colorMode: VelaVideoColorMode,
                hideCursor: Bool,
                handler: (@Sendable (_ displayID: CGDirectDisplayID, _ width: UInt16, _ height: UInt16) -> Void)?
            )?
            if let observed = dimensionMismatchTracker.recordMismatch(bufferWidth: pbWidth, bufferHeight: pbHeight) {
                let cooldownElapsed = lastDimensionMismatchRecoveryNs == 0
                    || (nowNs >= lastDimensionMismatchRecoveryNs && (nowNs - lastDimensionMismatchRecoveryNs) >= 500_000_000)
                if cooldownElapsed {
                    lastDimensionMismatchRecoveryNs = nowNs
                    recoveryAction = (
                        displayID: self.activeDisplayID,
                        newWidth: observed.width,
                        newHeight: observed.height,
                        expectedWidth: self.width,
                        expectedHeight: self.height,
                        codec: self.codec,
                        fps: self.targetFps,
                        colorMode: self.activeColorModeStorage,
                        hideCursor: self.hideCursorStorage,
                        handler: self.onObservedDimensionMismatchStorage
                    )
                }
            }
            stateLock.unlock()
            if let recovery = recoveryAction {
                VelaDiagnosticLog.log(
                    "capture",
                    level: "WARN",
                    "Sustained pixel-buffer size mismatch on displayID=\(recovery.displayID): observed=\(recovery.newWidth)x\(recovery.newHeight) expected=\(recovery.expectedWidth)x\(recovery.expectedHeight); reconfiguring"
                )
                if let handler = recovery.handler {
                    handler(recovery.displayID, recovery.newWidth, recovery.newHeight)
                } else {
                    _ = enqueueStart(
                        displayID: recovery.displayID,
                        width: recovery.newWidth,
                        height: recovery.newHeight,
                        codec: recovery.codec,
                        targetFps: recovery.fps,
                        colorMode: recovery.colorMode,
                        hideCursor: recovery.hideCursor
                    )
                }
            }
            return
        }
        if dimensionMismatchTracker.consecutiveCount > 0 {
            dimensionMismatchTracker.reset()
        }
        let forceKey = forceNextKeyframe
        let activeFps = effectiveCaptureTargetFpsLocked()
        let governedFps = rateGovernor.effectiveFps(forTargetFps: activeFps, targetBitrateKbps: bitrateKbps)
        if !forceKey && lastEncodedFrameNs > 0 && governedFps < 120 {
            // Honor ABR targetFps and closed-loop rate governor pacing directly at capture ingress
            // (with 15% VSync jitter headroom) so congested links genuinely reduce frame rate
            // instead of feeding 60/120fps into VideoToolbox, while never starving keyframes.
            let minIntervalNs = UInt64((850_000_000.0 / Double(governedFps)).rounded())
            if nowNs >= lastEncodedFrameNs && (nowNs - lastEncodedFrameNs) < minIntervalNs {
                stateLock.unlock()
                return
            }
        }
        let sinceLastEncodedNs = (lastEncodedFrameNs > 0 && nowNs >= lastEncodedFrameNs)
            ? (nowNs - lastEncodedFrameNs)
            : UInt64.max
        if Self.shouldSkipIngressForPacerBackpressure(
            queueDelayMs: observedPacerQueueDelayMs,
            forceKey: forceKey,
            sinceLastEncodedNs: sinceLastEncodedNs,
            targetFps: governedFps
        ) {
            stateLock.unlock()
            telemetry?.recordDroppedFrame()
            return
        }
        lastEncodedFrameNs = nowNs
        forceNextKeyframe = false
        motionGeneration &+= 1
        let myMotionGen = motionGeneration
        let myLifecycleGen = lifecycleGeneration
        let shouldProbeVision = forceKey
            || lastVisionSampleNs == 0
            || (nowNs >= lastVisionSampleNs && (nowNs - lastVisionSampleNs) >= VelaVisionEngine.lumaSampleMinIntervalNs)
        stateLock.unlock()

        let lumaSampled = shouldProbeVision
            ? Self.sampleSparseLuma16x16(from: pixelBuffer, into: &visionLumaScratch)
            : false

        let nowNsI64 = Int64(clamping: nowNs)
        let visionStep: (
            encoderBitrateToApply: UInt32?,
            nextRefineDelayMs: Int32,
            needsRefine: Bool,
            preemptExistingRefine: Bool
        ) = stateLock.withLock {
            guard self.lifecycleGeneration == myLifecycleGen else {
                return (nil, -1, false, false)
            }
            var directive: VelaVisionEngine.Directive? = nil
            if lumaSampled {
                self.lastVisionSampleNs = nowNs
                let budgetKbps = self.appliedEncoderBitrateKbps
                let isLan = budgetKbps >= Self.wanEncoderHeadroomThresholdKbps
                directive = self.visionEngine.onFrameLuma(
                    nowNs: nowNsI64,
                    luma: self.visionLumaScratch,
                    networkBudgetKbps: budgetKbps,
                    isLan: isLan
                )
            }

            let targetBitrateKbps = directive?.effectiveBitrateKbps ?? self.appliedEncoderBitrateKbps
            let mustRestoreFromRefine = self.appliedVisionRefinePass != 0
            let contentBitrateChanged = (directive != nil) && (targetBitrateKbps != self.appliedVisionBitrateKbps)
            let encoderBitrateToApply: UInt32?
            if mustRestoreFromRefine || contentBitrateChanged {
                self.appliedVisionRefinePass = 0
                self.appliedVisionBitrateKbps = targetBitrateKbps
                encoderBitrateToApply = targetBitrateKbps
            } else {
                encoderBitrateToApply = nil
            }

            let nextDelay = self.visionEngine.nextRefineDelayMs(nowNs: nowNsI64)
            let isRealMotion = (directive?.sceneClass ?? 0) >= VelaVisionEngine.sceneScrollPan
            return (encoderBitrateToApply, nextDelay, self.visionEngine.needsRefine, isRealMotion)
        }

        if let targetBitrateKbps = visionStep.encoderBitrateToApply {
            applyEncoderBitrateProperties(
                to: session,
                effectiveBitrateKbps: targetBitrateKbps,
                isPostScrollSettle: false,
                targetFps: governedFps
            )
        }

        if forceKey {
            syntheticKeyframeWorkItem?.cancel()
            syntheticKeyframeWorkItem = nil
            syntheticKeyframeTask?.cancel()
            syntheticKeyframeTask = nil
        }

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsSec = CMTimeGetSeconds(pts)
        if ptsSec.isFinite && ptsSec > 0 {
            stateLock.withLock {
                if ptsSec > self.lastSubmittedPtsSeconds {
                    self.lastSubmittedPtsSeconds = ptsSec
                }
            }
        }
        let frameDuration = CMTime(value: 1, timescale: CMTimeScale(governedFps))
        var frameProps: CFDictionary?
        if forceKey {
            frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
        }
        let encodeStartRefcon = Self.makeEncodeRefcon(
            isRefinement: false,
            telemetryEnabled: telemetry?.isEnabled == true
        )
        let encodeStatus = VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: pts,
            duration: frameDuration,
            frameProperties: frameProps,
            sourceFrameRefcon: encodeStartRefcon,
            infoFlagsOut: nil
        )
        if encodeStatus != noErr {
            telemetry?.recordEncodeError()
            telemetry?.recordDroppedFrame()
            recoverCompressionSession(reason: "VTCompressionSessionEncodeFrame", status: encodeStatus)
            return
        }

        // Keep active 60–120fps motion 0.0ms memcpy-free: copy immediately only on forced keyframes,
        // first frame, lifecycle change, or <= 4Hz baseline. When progressive refinement is armed on
        // fast motion, hold at most 1 latest SCStream buffer for <= 40ms (immediately overwritten on
        // the next frame) and copy that exact final stopped frame once motion pauses for 40ms, then
        // release the SCStream pool buffer cleanly long before Pass 1 fires at +120ms.
        let warmCopyPlan: (shouldCopyNow: Bool, existing: CVPixelBuffer?, displayID: CGDirectDisplayID, w: UInt16, h: UInt16, gen: UInt64, includeCursor: Bool) = stateLock.withLock {
            let needImmediate = forceKey
                || warmSnapshotPixelBuffer == nil
                || warmSnapshotLifecycleGen != lifecycleGeneration
                || (nowNs >= warmSnapshotCapturedAtNs && (nowNs - warmSnapshotCapturedAtNs) >= Self.warmSnapshotMinCopyIntervalNs)
            return (needImmediate, warmSnapshotPixelBuffer, activeDisplayID, width, height, lifecycleGeneration, !hideCursorStorage)
        }
        pendingWarmCopyWorkItem?.cancel()
        pendingWarmCopyWorkItem = nil
        pendingWarmCopyBuffer = nil
        if warmCopyPlan.shouldCopyNow,
           let copied = Self.copyPixelBufferToPrivateIOSurface(pixelBuffer, reusing: warmCopyPlan.existing) {
            stateLock.withLock {
                if self.lifecycleGeneration == warmCopyPlan.gen && !self.isWarmPaused {
                    self.warmSnapshotPixelBuffer = copied
                    self.warmSnapshotDisplayID = warmCopyPlan.displayID
                    self.warmSnapshotWidth = warmCopyPlan.w
                    self.warmSnapshotHeight = warmCopyPlan.h
                    self.warmSnapshotLifecycleGen = warmCopyPlan.gen
                    self.warmSnapshotMotionGen = myMotionGen
                    self.warmSnapshotCapturedAtNs = nowNs
                    self.warmSnapshotIncludesCursor = warmCopyPlan.includeCursor
                }
            }
        } else if visionStep.needsRefine {
            pendingWarmCopyBuffer = pixelBuffer
            let copyWork = DispatchWorkItem { [weak self] in
                guard let self else { return }
                self.pendingWarmCopyWorkItem = nil
                guard let pb = self.pendingWarmCopyBuffer else { return }
                self.pendingWarmCopyBuffer = nil
                let existingSnap: CVPixelBuffer? = self.stateLock.withLock {
                    guard self.lifecycleGeneration == warmCopyPlan.gen,
                          self.motionGeneration == myMotionGen,
                          !self.isWarmPaused
                    else { return nil }
                    return self.warmSnapshotPixelBuffer
                }
                let stillMatches: Bool = self.stateLock.withLock {
                    self.lifecycleGeneration == warmCopyPlan.gen
                        && self.motionGeneration == myMotionGen
                        && !self.isWarmPaused
                }
                guard stillMatches,
                      let copied = Self.copyPixelBufferToPrivateIOSurface(pb, reusing: existingSnap)
                else { return }
                let copyNowNs = DispatchTime.now().uptimeNanoseconds
                self.stateLock.withLock {
                    if self.lifecycleGeneration == warmCopyPlan.gen
                        && self.motionGeneration == myMotionGen
                        && !self.isWarmPaused {
                        self.warmSnapshotPixelBuffer = copied
                        self.warmSnapshotDisplayID = warmCopyPlan.displayID
                        self.warmSnapshotWidth = warmCopyPlan.w
                        self.warmSnapshotHeight = warmCopyPlan.h
                        self.warmSnapshotLifecycleGen = warmCopyPlan.gen
                        self.warmSnapshotMotionGen = myMotionGen
                        self.warmSnapshotCapturedAtNs = copyNowNs
                        self.warmSnapshotIncludesCursor = warmCopyPlan.includeCursor
                    }
                }
            }
            pendingWarmCopyWorkItem = copyWork
            captureQueue.asyncAfter(deadline: .now() + .milliseconds(40), execute: copyWork)
        }

        scheduleProgressiveRefineIfNeededLocked(
            nowNs: nowNs,
            expectedStream: stream,
            lifecycleGen: myLifecycleGen,
            preemptExisting: visionStep.preemptExistingRefine,
            overrideDelayMs: Int(visionStep.nextRefineDelayMs)
        )
    }

    private static let encodeRefconRefinementBit: UInt = UInt(1) << (UInt.bitWidth - 1)

    private static func makeEncodeRefcon(isRefinement: Bool, telemetryEnabled: Bool) -> UnsafeMutableRawPointer? {
        var bits: UInt = 0
        if telemetryEnabled {
            let startUs = max(1, DispatchTime.now().uptimeNanoseconds / 1_000)
            bits = UInt(truncatingIfNeeded: startUs) & ~encodeRefconRefinementBit
        }
        if isRefinement {
            bits |= encodeRefconRefinementBit
        }
        return bits == 0 ? nil : UnsafeMutableRawPointer(bitPattern: bits)
    }

    private static func decodeEncodeRefcon(_ refcon: UnsafeMutableRawPointer?) -> (isRefinement: Bool, startUs: UInt64?) {
        guard let refcon else { return (false, nil) }
        let raw = UInt(bitPattern: refcon)
        let isRefinement = (raw & encodeRefconRefinementBit) != 0
        let tsBits = raw & ~encodeRefconRefinementBit
        return (isRefinement, tsBits > 0 ? UInt64(tsBits) : nil)
    }

    /// Schedules or cancels single-stream progressive refinement on `captureQueue`.
    /// Must be invoked exclusively on `captureQueue`.
    private func scheduleProgressiveRefineIfNeededLocked(
        nowNs: UInt64,
        expectedStream: SCStream,
        lifecycleGen: UInt64,
        preemptExisting: Bool = true,
        overrideDelayMs: Int? = nil
    ) {
        let computedDelayMs: Int = overrideDelayMs ?? Int(stateLock.withLock {
            visionEngine.nextRefineDelayMs(nowNs: Int64(clamping: nowNs))
        })
        guard computedDelayMs >= 0 else {
            progressiveRefineWorkItem?.cancel()
            progressiveRefineWorkItem = nil
            return
        }
        if !preemptExisting && progressiveRefineWorkItem != nil {
            return
        }
        progressiveRefineWorkItem?.cancel()
        progressiveRefineWorkItem = nil

        let delayMs = max(0, computedDelayMs)
        let work = DispatchWorkItem { [weak self, weak expectedStream] in
            guard let self, let expectedStream else { return }
            self.executeProgressiveRefineOnCaptureQueue(
                expectedStream: expectedStream,
                lifecycleGen: lifecycleGen
            )
        }
        progressiveRefineWorkItem = work
        captureQueue.asyncAfter(deadline: .now() + .milliseconds(delayMs), execute: work)
    }

    private func executeProgressiveRefineOnCaptureQueue(
        expectedStream: SCStream,
        lifecycleGen: UInt64
    ) {
        progressiveRefineWorkItem = nil
        let nowNs = DispatchTime.now().uptimeNanoseconds
        let nowNsI64 = Int64(clamping: nowNs)
        let observedPacerQueueDelayMs = pacerQueueDelayMsProvider?() ?? 0

        let plan: (
            session: VTCompressionSession,
            pixelBuffer: CVPixelBuffer,
            directive: VelaVisionEngine.Directive,
            governedFps: Int,
            nextDelayMs: Int32,
            ptsSeconds: Double
        )?
        var retryDelayMs: Int? = nil

        stateLock.lock()
        guard !isWarmPaused,
              !switchingInFlight,
              self.stream === expectedStream,
              self.lifecycleGeneration == lifecycleGen,
              let session = self.compressionSession,
              let warmPb = self.warmSnapshotPixelBuffer,
              self.warmSnapshotLifecycleGen == lifecycleGen,
              self.warmSnapshotMotionGen == self.motionGeneration,
              self.warmSnapshotWidth == self.width,
              self.warmSnapshotHeight == self.height
        else {
            stateLock.unlock()
            return
        }

        let networkBudgetKbps = self.appliedEncoderBitrateKbps
        let isLan = networkBudgetKbps >= Self.wanEncoderHeadroomThresholdKbps
        let directive = self.visionEngine.pollRefine(
            nowNs: nowNsI64,
            networkBudgetKbps: networkBudgetKbps,
            isLan: isLan,
            pacerQueueDelayMs: observedPacerQueueDelayMs
        )
        let nextDelayMs = self.visionEngine.nextRefineDelayMs(nowNs: nowNsI64)

        if directive.isRefinementFrame == 0 {
            if nextDelayMs >= 0 {
                retryDelayMs = observedPacerQueueDelayMs > 0 ? max(20, Int(nextDelayMs)) : max(1, Int(nextDelayMs))
            }
            plan = nil
        } else {
            let activeFps = self.effectiveCaptureTargetFpsLocked()
            let governedFps = self.rateGovernor.effectiveFps(forTargetFps: activeFps, targetBitrateKbps: self.bitrateKbps)
            self.appliedVisionRefinePass = directive.refinePass
            self.appliedVisionBitrateKbps = directive.effectiveBitrateKbps
            self.lastEncodedFrameNs = nowNs
            let candidatePts = Double(nowNs) / 1_000_000_000.0
            let monotonicPts = max(candidatePts, self.lastSubmittedPtsSeconds + 0.001)
            self.lastSubmittedPtsSeconds = monotonicPts
            plan = (session, warmPb, directive, governedFps, nextDelayMs, monotonicPts)
        }
        stateLock.unlock()

        if let retryDelayMs {
            scheduleProgressiveRefineIfNeededLocked(
                nowNs: nowNs,
                expectedStream: expectedStream,
                lifecycleGen: lifecycleGen,
                preemptExisting: true,
                overrideDelayMs: retryDelayMs
            )
            return
        }

        guard let plan else { return }

        applyRefinementEncoderProperties(
            to: plan.session,
            directive: plan.directive,
            targetFps: plan.governedFps
        )

        let pts = CMTime(seconds: plan.ptsSeconds, preferredTimescale: 1_000_000)
        let frameDuration = CMTime(value: 1, timescale: CMTimeScale(max(15, plan.governedFps)))
        let encodeRefcon = Self.makeEncodeRefcon(
            isRefinement: true,
            telemetryEnabled: telemetry?.isEnabled == true
        )
        // Strictly NON-keyframe P-frame (`frameProperties: nil`) — zero IDR overhead, zero PNG flash!
        let status = VTCompressionSessionEncodeFrame(
            plan.session,
            imageBuffer: plan.pixelBuffer,
            presentationTimeStamp: pts,
            duration: frameDuration,
            frameProperties: nil,
            sourceFrameRefcon: encodeRefcon,
            infoFlagsOut: nil
        )
        if status != noErr {
            telemetry?.recordEncodeError()
            telemetry?.recordDroppedFrame()
            recoverCompressionSession(reason: "VTCompressionSessionEncodeFrame(refine)", status: status)
            return
        }

        if plan.nextDelayMs >= 0 {
            scheduleProgressiveRefineIfNeededLocked(
                nowNs: nowNs,
                expectedStream: expectedStream,
                lifecycleGen: lifecycleGen,
                preemptExisting: true,
                overrideDelayMs: Int(plan.nextDelayMs)
            )
        }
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

    /// Encodes a crisp lossless still frame preferring native lossless WebP (`format=1`, quality=1.0)
    /// when supported by ImageIO, else lossless PNG (`format=2`) for razor-sharp 4:4:4 text.
    public static func encodeStillImage(_ cgImage: CGImage) -> (format: UInt8, formatName: String, data: Data)? {
        if supportsWebPEncoding {
            let webpData = NSMutableData()
            if let dest = CGImageDestinationCreateWithData(webpData, "org.webmproject.webp" as CFString, 1, nil) {
                CGImageDestinationAddImage(dest, cgImage, [kCGImageDestinationLossyCompressionQuality: 1.0] as CFDictionary)
                if CGImageDestinationFinalize(dest), webpData.length > 0 {
                    return (1, "WebP", webpData as Data)
                }
            }
        }

        let pngData = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(pngData, UTType.png.identifier as CFString, 1, nil) else {
            return nil
        }
        CGImageDestinationAddImage(dest, cgImage, nil)
        guard CGImageDestinationFinalize(dest), pngData.length > 0 else { return nil }
        return (2, "PNG", pngData as Data)
    }

    /// Computes even, aspect-preserving on-demand snapshot dimensions (`>= 16px`, `<= 3840px`).
    /// Passing `maxWidth == 0` uses the native source width clamped to `3840px`.
    /// When `maxPixels` is specified (`> 0`), total pixels (`width * height`) are also bounded
    /// to `<= maxPixels` so portrait displays (e.g. `1080x1920`) stay within VLM token budgets.
    public static func computeSnapshotDimensions(
        sourceWidth: Int,
        sourceHeight: Int,
        maxWidth: UInt16,
        maxPixels: Int? = nil
    ) -> (width: Int, height: Int) {
        let srcW = max(16, sourceWidth)
        let srcH = max(16, sourceHeight)
        let capW = maxWidth == 0 ? min(srcW, 3840) : max(64, min(3840, Int(maxWidth)))
        var scale = min(Double(capW) / Double(srcW), 1.0)
        if let budget = maxPixels, budget > 0 {
            let projectedPixels = Double(srcW) * scale * Double(srcH) * scale
            if projectedPixels > Double(budget) {
                let pixelScale = sqrt(Double(budget) / (Double(srcW) * Double(srcH)))
                scale = min(scale, pixelScale)
            }
        }
        var rawW = max(16, Int((Double(srcW) * scale).rounded()) & ~1)
        var rawH = max(16, Int((Double(srcH) * scale).rounded()) & ~1)
        if let budget = maxPixels, budget >= 256, rawW * rawH > budget {
            rawW = max(16, Int(floor(Double(srcW) * scale)) & ~1)
            rawH = max(16, Int(floor(Double(srcH) * scale)) & ~1)
        }
        return (width: rawW, height: rawH)
    }

    /// Encodes a CGImage in the requested `VelaStillFormat` (`WebP`, `Png`, or `Jpeg`).
    public static func encodeSnapshotImage(
        _ cgImage: CGImage,
        format: VelaStillFormat
    ) -> (formatWire: UInt8, data: Data)? {
        switch format {
        case .webp:
            if supportsWebPEncoding {
                let webpData = NSMutableData()
                if let dest = CGImageDestinationCreateWithData(webpData, "org.webmproject.webp" as CFString, 1, nil) {
                    CGImageDestinationAddImage(dest, cgImage, [kCGImageDestinationLossyCompressionQuality: 0.92] as CFDictionary)
                    if CGImageDestinationFinalize(dest), webpData.length > 0 {
                        return (VelaStillFormat.webp.wireId, webpData as Data)
                    }
                }
            }
            // Fallback cleanly to lossless PNG if ImageIO WebP is unavailable.
            return encodeSnapshotImage(cgImage, format: .png)

        case .png:
            let pngData = NSMutableData()
            guard let dest = CGImageDestinationCreateWithData(pngData, UTType.png.identifier as CFString, 1, nil) else {
                return nil
            }
            CGImageDestinationAddImage(dest, cgImage, nil)
            guard CGImageDestinationFinalize(dest), pngData.length > 0 else { return nil }
            return (VelaStillFormat.png.wireId, pngData as Data)

        case .jpeg:
            guard let data = encodeJPEG(cgImage, quality: 0.88) else { return nil }
            return (VelaStillFormat.jpeg.wireId, data)
        }
    }

    /// Resolves a cached `SCContentFilter` for `displayID` (automatically invalidated on display
    /// reconfiguration and HUD exclusion changes), falling back to `SCShareableContent` on miss.
    private static func resolveCachedDisplayFilter(
        displayID: CGDirectDisplayID,
        onScreenWindowsOnly: Bool
    ) async -> Result<(filter: SCContentFilter, srcWidth: Int, srcHeight: Int), VelaAgentErrorPayload> {
        _ = registerDisplayReconfigCallbackOnce
        let nowNs = DispatchTime.now().uptimeNanoseconds
        let hudSig = allExcludedHudWindowIDs()
        if let cached = cachedDisplayFiltersLock.withLock({ $0[displayID] }),
           cached.excludedHudIDs == hudSig,
           nowNs >= cached.cachedAtNs,
           (nowNs - cached.cachedAtNs) <= displayFilterCacheTTLNs {
            return .success((cached.filter, cached.sourceWidth, cached.sourceHeight))
        }

        let content: SCShareableContent
        do {
            content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: onScreenWindowsOnly)
        } catch {
            let nsErr = error as NSError
            let desc = nsErr.localizedDescription.lowercased()
            if nsErr.code == -3801 || desc.contains("declined") || desc.contains("permission") || desc.contains("tcc") {
                return .failure(VelaAgentErrorPayload(
                    code: "PERMISSION_DENIED",
                    message: "Grant Screen Recording permission to Vela Host in System Settings",
                    retryable: false
                ))
            }
            return .failure(VelaAgentErrorPayload(
                code: "CAPTURE_FAILED",
                message: "SCShareableContent failed: \(error.localizedDescription)",
                retryable: true
            ))
        }

        guard let scDisplay = content.displays.first(where: { $0.displayID == displayID }) else {
            return .failure(VelaAgentErrorPayload(
                code: "TARGET_NOT_FOUND",
                message: "Display \(displayID) not found in SCShareableContent",
                retryable: true
            ))
        }
        let filter = SCContentFilter(display: scDisplay, excludingWindows: Self.excludedHudWindows(from: content.windows))
        let mode = CGDisplayCopyDisplayMode(displayID)
        let srcW = max(16, mode?.pixelWidth ?? scDisplay.width)
        let srcH = max(16, mode?.pixelHeight ?? scDisplay.height)
        cachedDisplayFiltersLock.withLock { cache in
            cache[displayID] = CachedDisplayFilterEntry(
                filter: filter,
                sourceWidth: srcW,
                sourceHeight: srcH,
                cachedAtNs: nowNs,
                excludedHudIDs: hudSig
            )
        }
        return .success((filter, srcW, srcH))
    }

    /// Strictly on-demand high-resolution snapshot capture.
    /// Uses the warm latest-frame IOSurface when a live stream is active for the requested display,
    /// otherwise reuses the cached `SCContentFilter` with `SCScreenshotManager.captureImage`.
    public static func captureOnDemandSnapshot(
        displayID: CGDirectDisplayID?,
        windowId: UInt32?,
        maxWidth: UInt16,
        format: VelaStillFormat
    ) async -> Result<(width: UInt16, height: UInt16, formatWire: UInt8, data: Data), VelaAgentErrorPayload> {
        let filter: SCContentFilter
        let srcW: Int
        let srcH: Int

        if let wid = windowId {
            let content: SCShareableContent
            do {
                content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
            } catch {
                let nsErr = error as NSError
                let desc = nsErr.localizedDescription.lowercased()
                if nsErr.code == -3801 || desc.contains("declined") || desc.contains("permission") || desc.contains("tcc") {
                    return .failure(VelaAgentErrorPayload(
                        code: "PERMISSION_DENIED",
                        message: "Grant Screen Recording permission to Vela Host in System Settings",
                        retryable: false
                    ))
                }
                return .failure(VelaAgentErrorPayload(
                    code: "CAPTURE_FAILED",
                    message: "SCShareableContent failed: \(error.localizedDescription)",
                    retryable: true
                ))
            }
            guard let scWin = content.windows.first(where: { $0.windowID == wid }) else {
                return .failure(VelaAgentErrorPayload(
                    code: "TARGET_NOT_FOUND",
                    message: "Window #\(wid) not found in SCShareableContent",
                    retryable: true
                ))
            }
            filter = SCContentFilter(desktopIndependentWindow: scWin)
            srcW = max(16, Int((scWin.frame.width * 2.0).rounded()))
            srcH = max(16, Int((scWin.frame.height * 2.0).rounded()))
        } else {
            let targetDisplayID = displayID ?? CGMainDisplayID()
            if let warmImg = findWarmSnapshotCGImage(
                displayID: targetDisplayID,
                maxWidth: maxWidth,
                maxPixels: nil,
                includeCursor: false
            ), let encoded = encodeSnapshotImage(warmImg, format: format) {
                return .success((
                    width: UInt16(clamping: warmImg.width),
                    height: UInt16(clamping: warmImg.height),
                    formatWire: encoded.formatWire,
                    data: encoded.data
                ))
            }
            switch await resolveCachedDisplayFilter(displayID: targetDisplayID, onScreenWindowsOnly: false) {
            case let .failure(err):
                return .failure(err)
            case let .success(resolved):
                filter = resolved.filter
                srcW = resolved.srcWidth
                srcH = resolved.srcHeight
            }
        }

        let dims = computeSnapshotDimensions(sourceWidth: srcW, sourceHeight: srcH, maxWidth: maxWidth)
        let cfg = SCStreamConfiguration()
        cfg.width = dims.width
        cfg.height = dims.height
        cfg.showsCursor = false
        cfg.scalesToFit = true
        cfg.capturesAudio = false

        do {
            let cgImage = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: cfg)
            guard let encoded = encodeSnapshotImage(cgImage, format: format) else {
                return .failure(VelaAgentErrorPayload(
                    code: "CAPTURE_FAILED",
                    message: "Failed to encode snapshot image",
                    retryable: true
                ))
            }
            return .success((
                width: UInt16(clamping: cgImage.width),
                height: UInt16(clamping: cgImage.height),
                formatWire: encoded.formatWire,
                data: encoded.data
            ))
        } catch {
            if windowId == nil {
                invalidateDisplayFilterCache()
            }
            let nsErr = error as NSError
            let desc = nsErr.localizedDescription.lowercased()
            if nsErr.code == -3801 || desc.contains("declined") || desc.contains("permission") || desc.contains("tcc") {
                return .failure(VelaAgentErrorPayload(
                    code: "PERMISSION_DENIED",
                    message: "Screen Recording permission denied by macOS TCC",
                    retryable: false
                ))
            }
            return .failure(VelaAgentErrorPayload(
                code: "CAPTURE_FAILED",
                message: "SCScreenshotManager capture failed: \(error.localizedDescription)",
                retryable: true
            ))
        }
    }

    /// Ultra-fast in-memory `CGImage` display capture (`<35ms`, zero disk I/O,
    /// reuses warm latest-frame IOSurface when active or cached `SCContentFilter` otherwise).
    public static func captureDisplayImageInMemory(
        displayID: CGDirectDisplayID,
        maxWidth: UInt16 = 1024,
        maxPixels: Int? = nil,
        includeCursor: Bool = true
    ) async -> Result<(image: CGImage, elapsedMs: Int), VelaAgentErrorPayload> {
        let t0 = DispatchTime.now().uptimeNanoseconds
        if let warmImg = findWarmSnapshotCGImage(
            displayID: displayID,
            maxWidth: maxWidth,
            maxPixels: maxPixels,
            includeCursor: includeCursor
        ) {
            let elapsedMs = max(0, Int((DispatchTime.now().uptimeNanoseconds - t0) / 1_000_000))
            return .success((image: warmImg, elapsedMs: elapsedMs))
        }
        let resolved: (filter: SCContentFilter, srcWidth: Int, srcHeight: Int)
        switch await resolveCachedDisplayFilter(displayID: displayID, onScreenWindowsOnly: true) {
        case let .failure(err):
            return .failure(err)
        case let .success(v):
            resolved = v
        }

        let dims = computeSnapshotDimensions(
            sourceWidth: resolved.srcWidth,
            sourceHeight: resolved.srcHeight,
            maxWidth: maxWidth,
            maxPixels: maxPixels
        )

        let cfg = SCStreamConfiguration()
        cfg.width = dims.width
        cfg.height = dims.height
        cfg.showsCursor = includeCursor
        cfg.scalesToFit = true
        cfg.capturesAudio = false

        do {
            let cgImage = try await SCScreenshotManager.captureImage(contentFilter: resolved.filter, configuration: cfg)
            let elapsedMs = max(0, Int((DispatchTime.now().uptimeNanoseconds - t0) / 1_000_000))
            return .success((image: cgImage, elapsedMs: elapsedMs))
        } catch {
            invalidateDisplayFilterCache()
            let nsErr = error as NSError
            let desc = nsErr.localizedDescription.lowercased()
            if nsErr.code == -3801 || desc.contains("declined") || desc.contains("permission") || desc.contains("tcc") {
                return .failure(VelaAgentErrorPayload(
                    code: "PERMISSION_DENIED",
                    message: "Screen Recording permission denied by macOS TCC",
                    retryable: false
                ))
            }
            return .failure(VelaAgentErrorPayload(
                code: "CAPTURE_FAILED",
                message: "SCScreenshotManager capture failed: \(error.localizedDescription)",
                retryable: true
            ))
        }
    }

    /// Ultra-fast in-memory JPEG display capture for Live AI vision (`<40ms`, zero disk I/O,
    /// excludes protected Vela HUD / Guide / Pointer windows via `excludedHudWindows`).
    public static func captureDisplayJpegInMemory(
        displayID: CGDirectDisplayID,
        maxWidth: UInt16 = 1280,
        maxPixels: Int? = 960_000,
        quality: CGFloat = 0.80,
        includeCursor: Bool = true,
        includeLumaGrid: Bool = true
    ) async -> Result<(width: UInt16, height: UInt16, data: Data, lumaGrid: Data?, elapsedMs: Int), VelaAgentErrorPayload> {
        let t0 = DispatchTime.now().uptimeNanoseconds
        let imageResult = await captureDisplayImageInMemory(
            displayID: displayID,
            maxWidth: maxWidth,
            maxPixels: maxPixels,
            includeCursor: includeCursor
        )
        switch imageResult {
        case let .failure(err):
            return .failure(err)
        case let .success(captured):
            let lumaGrid: Data? = nil
            guard let jpegData = encodeJPEG(captured.image, quality: quality) else {
                return .failure(VelaAgentErrorPayload(
                    code: "CAPTURE_FAILED",
                    message: "Failed to encode in-memory JPEG",
                    retryable: true
                ))
            }
            let elapsedMs = max(0, Int((DispatchTime.now().uptimeNanoseconds - t0) / 1_000_000))
            return .success((
                width: UInt16(clamping: captured.image.width),
                height: UInt16(clamping: captured.image.height),
                data: jpegData,
                lumaGrid: lumaGrid,
                elapsedMs: elapsedMs
            ))
        }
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

    /// Computes even, aspect-preserving HD thumbnail dimensions (`>= 16px`) inside
    /// `min(maxWidth, 960) x min(maxHeight, 960)` so both landscape and portrait screens stay crisp.
    public static func computeDisplayThumbnailDimensions(
        sourceWidth: Int,
        sourceHeight: Int,
        maxWidth: UInt16,
        maxHeight: UInt16
    ) -> (width: Int, height: Int) {
        let boundW = max(16, min(960, Int(maxWidth))) & ~1
        let boundH = max(16, min(960, Int(maxHeight))) & ~1
        let srcW = max(1, sourceWidth)
        let srcH = max(1, sourceHeight)
        let scale = min(Double(boundW) / Double(srcW), Double(boundH) / Double(srcH), 1.0)
        let rawW = Int((Double(srcW) * scale).rounded()) & ~1
        let rawH = Int((Double(srcH) * scale).rounded()) & ~1
        return (
            width: max(16, min(boundW, rawW)),
            height: max(16, min(boundH, rawH))
        )
    }

    /// On-demand hardware-scaled display thumbnails via `SCScreenshotManager.captureImage`
    /// encoded as JPEG Q72 without creating persistent `SCStream` sessions.
    public static func captureDisplayThumbnails(
        targets: [(displayId: String, cgDisplayID: CGDirectDisplayID)],
        maxWidth: UInt16,
        maxHeight: UInt16
    ) async -> [VelaDisplayThumbnailEntry] {
        guard !targets.isEmpty else { return [] }
        guard let content = try? await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false) else {
            return []
        }

        var displaysByID: [CGDirectDisplayID: SCDisplay] = [:]
        displaysByID.reserveCapacity(content.displays.count)
        for d in content.displays {
            displaysByID[d.displayID] = d
        }

        let excludedHud = Self.excludedHudWindows(from: content.windows)
        struct SendableFilterBox: @unchecked Sendable {
            let filter: SCContentFilter
        }
        var indexedResults: [(Int, VelaDisplayThumbnailEntry)] = []
        await withTaskGroup(of: (Int, VelaDisplayThumbnailEntry)?.self) { group in
            for (idx, target) in targets.enumerated() {
                guard let scDisplay = displaysByID[target.cgDisplayID] else { continue }
                let dims = computeDisplayThumbnailDimensions(
                    sourceWidth: scDisplay.width,
                    sourceHeight: scDisplay.height,
                    maxWidth: maxWidth,
                    maxHeight: maxHeight
                )
                let displayId = target.displayId
                let filterBox = SendableFilterBox(
                    filter: SCContentFilter(display: scDisplay, excludingWindows: excludedHud)
                )
                group.addTask {
                    let cfg = SCStreamConfiguration()
                    cfg.width = dims.width
                    cfg.height = dims.height
                    cfg.showsCursor = false
                    cfg.scalesToFit = true
                    cfg.capturesAudio = false

                    guard let cgImage = try? await SCScreenshotManager.captureImage(contentFilter: filterBox.filter, configuration: cfg),
                          let jpegData = Self.encodeJPEG(cgImage, quality: 0.85)
                    else { return nil }

                    let entry = VelaDisplayThumbnailEntry(
                        displayId: displayId,
                        width: UInt16(clamping: cgImage.width),
                        height: UInt16(clamping: cgImage.height),
                        jpegBase64: jpegData.base64EncodedString()
                    )
                    return (idx, entry)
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

    /// Converts 4-byte length-prefixed AVCC/HVCC NALUs (plus optional keyframe parameter sets) into
    /// Annex-B in `reusableAnnexB` and dispatches via either the direct single-copy `onVideoBuffer`
    /// callback (holding `annexBLock` across the non-blocking, non-reentrant handoff) or the legacy
    /// owned-`Data` `onVideo` callback.
    @discardableResult
    public func packAndDispatchLengthPrefixedNALUs(
        basePtr: UnsafePointer<UInt8>,
        totalLen: Int,
        parameterSets: [UnsafeBufferPointer<UInt8>] = [],
        gopId: UInt32,
        frameId: UInt32,
        ptsUs: UInt64,
        width: UInt16,
        height: UInt16,
        codec: VelaVideoCodec,
        flags: UInt8
    ) -> Int {
        annexBLock.lock()
        reusableAnnexB.removeAll(keepingCapacity: true)
        let requiredCapacity = max(256 * 1024, totalLen + 256)
        if reusableAnnexB.capacity < requiredCapacity {
            reusableAnnexB.reserveCapacity(requiredCapacity)
        }

        for ps in parameterSets {
            if ps.baseAddress != nil, ps.count > 0 {
                reusableAnnexB.append(contentsOf: Self.annexBStartCode)
                reusableAnnexB.append(contentsOf: ps)
            }
        }

        var offset = 0
        while offset + 4 <= totalLen {
            let b0 = UInt32(basePtr[offset])
            let b1 = UInt32(basePtr[offset + 1])
            let b2 = UInt32(basePtr[offset + 2])
            let b3 = UInt32(basePtr[offset + 3])
            let nalLen = Int((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
            offset += 4
            guard nalLen > 0, offset + nalLen <= totalLen else { break }
            reusableAnnexB.append(contentsOf: Self.annexBStartCode)
            reusableAnnexB.append(contentsOf: UnsafeBufferPointer(start: basePtr.advanced(by: offset), count: nalLen))
            offset += nalLen
        }

        let payloadCount = reusableAnnexB.count
        if let onVideoBuffer = callbacks.onVideoBuffer {
            reusableAnnexB.withUnsafeBufferPointer { buf in
                onVideoBuffer(gopId, frameId, ptsUs, width, height, codec, flags, buf)
            }
            annexBLock.unlock()
        } else if let onVideo = callbacks.onVideo {
            // Make an independent byte snapshot before unlocking so `reusableAnnexB` keeps unique CoW
            // ownership and cannot race with concurrent VT callbacks or consumers reading `payload`.
            let payload: Data
            if reusableAnnexB.isEmpty {
                payload = Data()
            } else {
                payload = reusableAnnexB.withUnsafeBytes { raw in
                    guard let base = raw.baseAddress else { return Data() }
                    return Data(bytes: base, count: raw.count)
                }
            }
            annexBLock.unlock()
            onVideo(gopId, frameId, ptsUs, width, height, codec, flags, payload)
        } else {
            annexBLock.unlock()
        }
        return payloadCount
    }

    /// Evaluates one BPP DRS step under `stateLock`, updating `drsTargetFps` independently of ABR's
    /// `targetFps` so FPS-only steps take effect immediately and spatial downscale/upscale cycles
    /// restore full ABR FPS cleanly without permanently locking FPS to 30.
    internal func evaluateBppDrsStepLocked(
        actualEncodedKbps: UInt32,
        nowNs: UInt64
    ) -> (
        spatialResize: (w: UInt16, h: UInt16, drsFps: Int, effectiveFps: Int)?,
        fpsOnlyUpdate: (effectiveFps: Int, effectiveBitrateKbps: UInt32)?
    ) {
        // Use true link pixel media budget (`wire_budget - audio`) when reported by `vela-ffi`,
        // falling back to commanded `bitrateKbps` so `enc_gain_ewma` compensation never triggers
        // false DRS spatial downscales on healthy WAN links.
        let effectiveDrsBudgetKbps = drsMediaBudgetKbps ?? bitrateKbps
        let isStaticText = actualEncodedKbps < max(800, effectiveDrsBudgetKbps / 4)
        let advice = bppDrsController.update(
            bitrateKbps: effectiveDrsBudgetKbps,
            isStaticText: isStaticText,
            nowNs: nowNs
        )
        let clampedDrsFps = max(15, min(120, advice.targetFps))
        if advice.width != self.width || advice.height != self.height {
            drsReconfigInFlight = true
            let effectiveFps = max(15, min(120, min(self.targetFps, clampedDrsFps)))
            return (
                spatialResize: (advice.width, advice.height, clampedDrsFps, effectiveFps),
                fpsOnlyUpdate: nil
            )
        }
        if clampedDrsFps != self.drsTargetFps {
            self.drsTargetFps = clampedDrsFps
            let effectiveFps = effectiveCaptureTargetFpsLocked()
            return (
                spatialResize: nil,
                fpsOnlyUpdate: (effectiveFps: effectiveFps, effectiveBitrateKbps: appliedEncoderBitrateKbps)
            )
        }
        return (nil, nil)
    }

    /// Test helper exercising `CapturePipeline`'s real BPP DRS state transitions (FPS-only steps,
    /// spatial downscale, and full FPS recovery on upscale) without requiring a live `SCStream`.
    internal func configureBaseGeometryForDrsTesting(width: UInt16, height: UInt16, fps: Int, bitrateKbps: UInt32) {
        stateLock.withLock {
            let clamped = max(30, min(120, fps))
            self.width = width
            self.height = height
            self.baseCaptureWidth = width
            self.baseCaptureHeight = height
            self.baseCaptureFps = clamped
            self.targetFps = clamped
            self.drsTargetFps = clamped
            self.bitrateKbps = bitrateKbps
            self.drsMediaBudgetKbps = nil
            self.appliedEncoderBitrateKbps = bitrateKbps
            self.drsReconfigInFlight = false
            self.bppDrsController.setBaseGeometry(width: Int(width), height: Int(height), fps: clamped)
        }
    }

    internal func stepBppDrsForTesting(
        bitrateKbps: UInt32,
        actualEncodedKbps: UInt32,
        nowNs: UInt64
    ) -> (width: UInt16, height: UInt16, abrTargetFps: Int, drsTargetFps: Int, effectiveFps: Int, didSpatialResize: Bool, didFpsOnlyUpdate: Bool) {
        stateLock.withLock {
            self.bitrateKbps = bitrateKbps
            self.appliedEncoderBitrateKbps = bitrateKbps
            let res = evaluateBppDrsStepLocked(actualEncodedKbps: actualEncodedKbps, nowNs: nowNs)
            if let resize = res.spatialResize {
                // Mirror `applyInPlaceDrsResizeAsync` completion: updates width/height and drsTargetFps,
                // NEVER overwriting ABR's `self.targetFps`!
                self.width = resize.w
                self.height = resize.h
                self.drsTargetFps = resize.drsFps
                self.drsReconfigInFlight = false
            }
            return (
                width: self.width,
                height: self.height,
                abrTargetFps: self.targetFps,
                drsTargetFps: self.drsTargetFps,
                effectiveFps: effectiveCaptureTargetFpsLocked(),
                didSpatialResize: res.spatialResize != nil,
                didFpsOnlyUpdate: res.fpsOnlyUpdate != nil
            )
        }
    }

    private func applyDrsFpsOnlyAsync(effectiveFps: Int, effectiveBitrateKbps: UInt32, expectedGen: UInt64) {
        captureQueue.async { [weak self] in
            guard let self else { return }
            let targetSession: VTCompressionSession? = self.stateLock.withLock {
                guard self.lifecycleGeneration == expectedGen,
                      self.compressionSessionGeneration == expectedGen,
                      let session = self.compressionSession else {
                    return nil
                }
                return session
            }
            guard let session = targetSession else { return }
            self.applyEncoderBitrateProperties(
                to: session,
                effectiveBitrateKbps: effectiveBitrateKbps,
                isPostScrollSettle: false,
                targetFps: effectiveFps
            )
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: effectiveFps as CFNumber)
        }
    }

    /// Applies an in-place BPP DRS resolution & frame-rate resize via `SCStream.updateConfiguration`
    /// and `VTCompressionSession` resize WITHOUT tearing down `CGVirtualDisplay` or stopping `SCStream`.
    private func applyInPlaceDrsResizeAsync(
        newWidth: UInt16,
        newHeight: UInt16,
        drsFps: Int,
        effectiveFps: Int,
        expectedGen: UInt64
    ) {
        Task.detached(priority: .userInitiated) { [weak self] in
            guard let self else { return }
            defer {
                self.stateLock.withLock { self.drsReconfigInFlight = false }
            }
            let snap: (stream: SCStream, codec: VelaVideoCodec, colorMode: VelaVideoColorMode, hideCursor: Bool)? = self.stateLock.withLock {
                guard self.lifecycleGeneration == expectedGen,
                      !self.switchingInFlight,
                      !self.isWarmPaused,
                      let s = self.stream
                else { return nil }
                return (s, self.codec, self.activeColorModeStorage, self.hideCursorStorage)
            }
            guard let snap else { return }

            do {
                guard let resolvedMode = try self.configureEncoder(
                    width: Int32(newWidth),
                    height: Int32(newHeight),
                    codec: snap.codec,
                    colorMode: snap.colorMode,
                    expectedGen: expectedGen
                ) else { return }
                guard self.isGenerationCurrent(expectedGen) else { return }

                let config = self.buildStreamConfiguration(
                    width: newWidth,
                    height: newHeight,
                    clampedFps: max(30, min(120, effectiveFps)),
                    resolvedMode: resolvedMode,
                    codec: snap.codec,
                    hideCursor: snap.hideCursor
                )
                try await snap.stream.updateConfiguration(config)
                guard self.isGenerationCurrent(expectedGen) else { return }

                let appliedEffectiveFps: Int = self.stateLock.withLock {
                    guard self.lifecycleGeneration == expectedGen else { return effectiveFps }
                    self.width = newWidth
                    self.height = newHeight
                    // Never clobber ABR's `self.targetFps`: track BPP DRS FPS independently.
                    self.drsTargetFps = max(15, min(120, drsFps))
                    self.activeColorModeStorage = resolvedMode
                    self.gopId &+= 1
                    self.frameId = 0
                    self.forceNextKeyframe = true
                    self.dimensionMismatchTracker.reset()
                    self.warmSnapshotPixelBuffer = nil
                    self.warmSnapshotMotionGen = 0
                    self.warmSnapshotCapturedAtNs = 0
                    self.visionEngine.reset()
                    self.visionEngine.setGeometry(width: newWidth, height: newHeight, targetFps: UInt8(clamping: self.effectiveCaptureTargetFpsLocked()))
                    self.lastVisionSampleNs = 0
                    self.appliedVisionRefinePass = 0
                    return self.effectiveCaptureTargetFpsLocked()
                }
                self.captureQueue.async { [weak self] in
                    self?.cancelRefineAndWarmCopyOnCaptureQueue()
                }
                if let session = self.stateLock.withLock({ self.compressionSession }) {
                    VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: appliedEffectiveFps as CFNumber)
                }
                VelaDiagnosticLog.log("capture", "In-place BPP DRS resized capture to \(newWidth)x\(newHeight)@\(appliedEffectiveFps)Hz (drsFps=\(drsFps))")
            } catch {
                VelaDiagnosticLog.log("capture", level: "WARN", "In-place BPP DRS resize to \(newWidth)x\(newHeight) failed: \(error.localizedDescription)")
            }
        }
    }

    internal func handleEncodedSampleBuffer(_ sampleBuffer: CMSampleBuffer, sourceFrameRefcon: UnsafeMutableRawPointer?) {
        guard CMSampleBufferDataIsReady(sampleBuffer),
              let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer)
        else { return }

        let rawAttachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]]
        let preClassify = Self.classifySampleBufferFlags(
            attachments: rawAttachments,
            colorMode: .sdr8Bit420,
            codec: .hevc
        )
        let isKeyframe = preClassify.isKeyframe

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

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs = UInt64(max(0, CMTimeGetSeconds(pts) * 1_000_000.0))
        let classified = Self.classifySampleBufferFlags(
            attachments: rawAttachments,
            colorMode: curColorMode,
            codec: curCodec
        )
        let flags: UInt8 = classified.flags

        var paramSets: [UnsafeBufferPointer<UInt8>] = []
        // Prepend VPS/SPS/PPS in Annex-B format on every keyframe so MediaCodec can recover immediately.
        if isKeyframe, let fmt = CMSampleBufferGetFormatDescription(sampleBuffer) {
            if curCodec == .hevc {
                var paramCount = 0
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil)
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size = 0
                    if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr,
                       let ptr, size > 0 {
                        paramSets.append(UnsafeBufferPointer(start: ptr, count: size))
                    }
                }
            } else {
                var paramCount = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil)
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size = 0
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr,
                       let ptr, size > 0 {
                        paramSets.append(UnsafeBufferPointer(start: ptr, count: size))
                    }
                }
            }
        }

        let u8BasePtr = UnsafeRawPointer(basePtr).assumingMemoryBound(to: UInt8.self)
        let payloadCount = packAndDispatchLengthPrefixedNALUs(
            basePtr: u8BasePtr,
            totalLen: totalLen,
            parameterSets: paramSets,
            gopId: curGop,
            frameId: curFrame,
            ptsUs: ptsUs,
            width: curW,
            height: curH,
            codec: curCodec,
            flags: flags
        )

        let nowNs = DispatchTime.now().uptimeNanoseconds
        let refInfo = Self.decodeEncodeRefcon(sourceFrameRefcon)
        let governorResult: (
            decision: AdaptiveEncoderRateGovernor.Decision,
            targetKbps: UInt32,
            targetFps: Int,
            gen: UInt64,
            logTransition: Bool,
            drsResize: (w: UInt16, h: UInt16, drsFps: Int, effectiveFps: Int)?,
            drsFpsOnly: (effectiveFps: Int, effectiveBitrateKbps: UInt32)?
        ) = stateLock.withLock {
            visionEngine.onEncoded(
                encodedBytes: UInt32(clamping: payloadCount),
                wasKeyframe: isKeyframe,
                wasRefinement: refInfo.isRefinement
            )
            let effTargetFps = effectiveCaptureTargetFpsLocked()
            let d = rateGovernor.recordEncodedFrame(
                byteCount: payloadCount,
                nowNs: nowNs,
                targetBitrateKbps: bitrateKbps,
                targetFps: effTargetFps
            )
            let toggled = (d.isGoverning != lastLoggedGovernorStateGoverning)
            if toggled {
                lastLoggedGovernorStateGoverning = d.isGoverning
            }
            var pendingResize: (w: UInt16, h: UInt16, drsFps: Int, effectiveFps: Int)? = nil
            var pendingFpsOnly: (effectiveFps: Int, effectiveBitrateKbps: UInt32)? = nil
            if stream != nil && !switchingInFlight && !drsReconfigInFlight {
                let drsStep = evaluateBppDrsStepLocked(actualEncodedKbps: d.actualEncodedKbps, nowNs: nowNs)
                pendingResize = drsStep.spatialResize
                pendingFpsOnly = drsStep.fpsOnlyUpdate
            }
            return (d, bitrateKbps, effectiveCaptureTargetFpsLocked(), lifecycleGeneration, toggled, pendingResize, pendingFpsOnly)
        }
        if let resize = governorResult.drsResize {
            applyInPlaceDrsResizeAsync(
                newWidth: resize.w,
                newHeight: resize.h,
                drsFps: resize.drsFps,
                effectiveFps: resize.effectiveFps,
                expectedGen: governorResult.gen
            )
        } else if let fpsOnly = governorResult.drsFpsOnly {
            applyDrsFpsOnlyAsync(
                effectiveFps: fpsOnly.effectiveFps,
                effectiveBitrateKbps: fpsOnly.effectiveBitrateKbps,
                expectedGen: governorResult.gen
            )
        }
        if governorResult.decision.shouldApplyEncoderRate {
            applyGovernorDecisionAsync(
                effectiveBitrateKbps: governorResult.decision.effectiveBitrateKbps,
                effectiveFps: governorResult.decision.effectiveFps,
                expectedGen: governorResult.gen
            )
        }
        if governorResult.logTransition {
            VelaDiagnosticLog.log(
                "capture",
                "Rate governor \(governorResult.decision.isGoverning ? "engaged" : "released") target=\(governorResult.targetKbps)kbps eff=\(governorResult.decision.effectiveBitrateKbps)kbps encActualKbps=\(governorResult.decision.actualEncodedKbps)k scale=\(String(format: "%.2f", governorResult.decision.scaleFactor)) fps=\(governorResult.decision.effectiveFps)/\(governorResult.targetFps)"
            )
        }

        if let telemetry, telemetry.isEnabled, let startUs = refInfo.startUs {
            let nowUs = nowNs / 1_000
            let durationUs = UInt32(min(UInt64(UInt32.max), nowUs >= startUs ? (nowUs - startUs) : 0))
            telemetry.recordEncode(durationUs: durationUs, byteCount: payloadCount, timestampNs: nowNs)
        }

        if shouldLogFirstKeyframe {
            print("[vela-capture] First keyframe sent gop=\(curGop) frame=\(curFrame) \(curW)x\(curH) codec=\(curCodec.rawValue) mode=\(curColorMode.rawValue) bytes=\(payloadCount)")
        }
    }

    public func stream(_ stream: SCStream, didStopWithError error: any Error) {
        let (wasActiveStream, stoppedDisplayID, callback): (Bool, CGDirectDisplayID, (@Sendable (CGDirectDisplayID, NSError) -> Void)?) = stateLock.withLock {
            if self.stream === stream {
                let did = self.activeDisplayID
                self.stream = nil
                self.activeFilter = nil
                self.activeDisplayID = kCGNullDirectDisplay
                self.pendingOrActiveConfig = nil
                return (true, did, self.onStreamStoppedWithErrorStorage)
            }
            return (false, kCGNullDirectDisplay, nil)
        }
        print("[vela-capture] SCStream stopped with error: \(error)")
        let nsErr = error as NSError
        VelaDiagnosticLog.log("capture", level: "ERROR", "SCStream didStopWithError domain=\(nsErr.domain) code=\(nsErr.code): \(nsErr.localizedDescription)")
        if wasActiveStream {
            callback?(stoppedDisplayID, nsErr)
        }
    }
}

private func vtOutputCallback(
    outputCallbackRefCon: UnsafeMutableRawPointer?,
    sourceFrameRefCon: UnsafeMutableRawPointer?,
    status: OSStatus,
    infoFlags: VTEncodeInfoFlags,
    sampleBuffer: CMSampleBuffer?
) {
    guard let refcon = outputCallbackRefCon else { return }
    let box = Unmanaged<CapturePipeline.EncoderCallbackBox>.fromOpaque(refcon).takeUnretainedValue()
    guard let pipeline = box.owner else { return }
    if status != noErr {
        pipeline.telemetry?.recordEncodeError()
        pipeline.telemetry?.recordDroppedFrame()
        pipeline.recoverCompressionSession(reason: "vtOutputCallback", status: status)
        return
    }
    guard let sampleBuffer else { return }
    pipeline.handleEncodedSampleBuffer(sampleBuffer, sourceFrameRefcon: sourceFrameRefCon)
}
