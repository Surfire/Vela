import AVFoundation
import CoreMedia
import CoreVideo
import CVelaCore
import Foundation
import os
import VideoToolbox
import XCTest
@testable import VelaHostCore

final class ExamRc7RegressionTests: XCTestCase {

    // MARK: - Helpers

    private func makeDummyPixelBuffer(width: Int = 64, height: Int = 64) throws -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary,
            &pb
        )
        XCTAssertEqual(status, kCVReturnSuccess)
        return try XCTUnwrap(pb)
    }

    private func encodeHevcSequence(frameCount: Int = 3, width: Int = 320, height: Int = 180) throws -> [Data] {
        var sessionOpt: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width),
            height: Int32(height),
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &sessionOpt
        )
        guard status == noErr, let enc = sessionOpt else {
            throw XCTSkip("HEVC hardware encoder unavailable in test environment")
        }
        defer { VTCompressionSessionInvalidate(enc) }
        VTSessionSetProperty(enc, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(enc, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTCompressionSessionPrepareToEncodeFrames(enc)

        final class SequenceBox: @unchecked Sendable {
            var frames: [Data] = []
        }
        let box = SequenceBox()

        for i in 0..<frameCount {
            var pbOpt: CVPixelBuffer?
            CVPixelBufferCreate(
                kCFAllocatorDefault,
                width,
                height,
                kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                nil,
                &pbOpt
            )
            let pb = try XCTUnwrap(pbOpt)
            CVPixelBufferLockBaseAddress(pb, [])
            if let yBase = CVPixelBufferGetBaseAddressOfPlane(pb, 0) {
                memset(yBase, Int32((i * 47 + 16) & 0xFF), CVPixelBufferGetBytesPerRowOfPlane(pb, 0) * height)
            }
            CVPixelBufferUnlockBaseAddress(pb, [])

            let props: CFDictionary? = (i == 0)
                ? ([kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary)
                : nil
            let encStatus = VTCompressionSessionEncodeFrame(
                enc,
                imageBuffer: pb,
                presentationTimeStamp: CMTime(value: CMTimeValue((i + 1) * 16_667), timescale: 1_000_000),
                duration: CMTime(value: 1, timescale: 60),
                frameProperties: props,
                infoFlagsOut: nil
            ) { cbStatus, _, sb in
                guard cbStatus == noErr,
                      let sb,
                      let dataBuf = CMSampleBufferGetDataBuffer(sb),
                      let fmt = CMSampleBufferGetFormatDescription(sb) else {
                    return
                }
                var out = Data()
                if i == 0 {
                    var paramCount = 0
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmt,
                        parameterSetIndex: 0,
                        parameterSetPointerOut: nil,
                        parameterSetSizeOut: nil,
                        parameterSetCountOut: &paramCount,
                        nalUnitHeaderLengthOut: nil
                    )
                    for idx in 0..<paramCount {
                        var p: UnsafePointer<UInt8>?
                        var sz = 0
                        if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            fmt,
                            parameterSetIndex: idx,
                            parameterSetPointerOut: &p,
                            parameterSetSizeOut: &sz,
                            parameterSetCountOut: nil,
                            nalUnitHeaderLengthOut: nil
                        ) == noErr, let p, sz > 0 {
                            out.append(contentsOf: [0, 0, 0, 1])
                            out.append(p, count: sz)
                        }
                    }
                }
                var totalLen = 0
                var rawPtr: UnsafeMutablePointer<Int8>?
                if CMBlockBufferGetDataPointer(
                    dataBuf,
                    atOffset: 0,
                    lengthAtOffsetOut: nil,
                    totalLengthOut: &totalLen,
                    dataPointerOut: &rawPtr
                ) == noErr, let rawPtr {
                    let u8 = UnsafeRawPointer(rawPtr).assumingMemoryBound(to: UInt8.self)
                    var off = 0
                    while off + 4 <= totalLen {
                        let nalLen = Int(
                            (UInt32(u8[off]) << 24)
                                | (UInt32(u8[off + 1]) << 16)
                                | (UInt32(u8[off + 2]) << 8)
                                | UInt32(u8[off + 3])
                        )
                        off += 4
                        guard nalLen > 0, off + nalLen <= totalLen else { break }
                        out.append(contentsOf: [0, 0, 0, 1])
                        out.append(u8.advanced(by: off), count: nalLen)
                        off += nalLen
                    }
                }
                box.frames.append(out)
            }
            guard encStatus == noErr else {
                throw XCTSkip("HEVC frame \(i) encode failed with status \(encStatus)")
            }
        }
        VTCompressionSessionCompleteFrames(enc, untilPresentationTimeStamp: .invalid)
        guard box.frames.count == frameCount else {
            throw XCTSkip("HEVC encoder returned \(box.frames.count)/\(frameCount) frames")
        }
        return box.frames
    }

    // MARK: - (a) PacedDecodedFrameQueue stale asyncAfter cancellation

    func testExamRc7PacedDecodedFrameQueueCancelsStaleDeadlineOnImmediateFrame() throws {
        let queue = PacedDecodedFrameQueue()
        let pacer = VelaAdaptivePlayoutPacer(initialFps: 60)
        let pb1 = try makeDummyPixelBuffer()
        let pb2 = try makeDummyPixelBuffer()
        let pb3 = try makeDummyPixelBuffer()

        let baseNs: Int64 = 10_000_000_000

        // 1. Paced frame scheduled +60ms in the future.
        let sched1 = try XCTUnwrap(
            queue.enqueue(
                pb1,
                renderTargetNs: baseNs + 60_000_000,
                nowNs: baseNs,
                generation: 1,
                clearStill: true,
                pacer: pacer
            )
        )
        XCTAssertEqual(sched1.delayNs, 60_000_000)
        XCTAssertFalse(sched1.cancelPrevious)

        // 2. Later paced frame (+75ms) while +60ms timer is pending -> does NOT reschedule.
        let sched2 = queue.enqueue(
            pb2,
            renderTargetNs: baseNs + 75_000_000,
            nowNs: baseNs + 5_000_000,
            generation: 1,
            clearStill: false,
            pacer: pacer
        )
        XCTAssertNil(sched2)

        // 3. Immediate frame (`renderTargetNs == nil`) arrives 10ms later -> MUST cancel stale
        //    +60ms timer and reschedule immediately at 0ms (`delayNs == 0, cancelPrevious == true`)!
        let sched3 = try XCTUnwrap(
            queue.enqueue(
                pb3,
                renderTargetNs: nil,
                nowNs: baseNs + 10_000_000,
                generation: 1,
                clearStill: false,
                pacer: pacer
            )
        )
        XCTAssertEqual(sched3.delayNs, 0)
        XCTAssertTrue(sched3.cancelPrevious)
        XCTAssertGreaterThan(sched3.token, sched1.token)

        // 4. Stale token from the cancelled +60ms work item MUST be ignored cleanly.
        let stalePop = queue.popDueAndNextDelay(
            expectedGeneration: 1,
            nowNs: baseNs + 10_000_000,
            token: sched1.token
        )
        XCTAssertNil(stalePop.buffer)
        XCTAssertNil(stalePop.nextSchedule)

        // 5. Active immediate token pops pb3 immediately and preserves carried `clearStill == true`.
        let livePop = queue.popDueAndNextDelay(
            expectedGeneration: 1,
            nowNs: baseNs + 10_000_000,
            token: sched3.token
        )
        XCTAssertTrue(livePop.buffer === pb3)
        XCTAssertTrue(livePop.clearStill)
        XCTAssertNil(livePop.nextSchedule)
    }

    func testExamRc7PacedDecodedFrameQueueCancelsStaleDeadlineOnEarlierPacedHead() throws {
        let queue = PacedDecodedFrameQueue()
        let pacer = VelaAdaptivePlayoutPacer(initialFps: 60)
        let pb1 = try makeDummyPixelBuffer()
        let pb2 = try makeDummyPixelBuffer()
        let pb3 = try makeDummyPixelBuffer()
        let pb4 = try makeDummyPixelBuffer()

        let baseNs: Int64 = 20_000_000_000

        // Schedule head at +70ms, followed by entries with strictly earlier deadlines (+25ms, +30ms).
        let sched1 = try XCTUnwrap(
            queue.enqueue(
                pb1,
                renderTargetNs: baseNs + 70_000_000,
                nowNs: baseNs,
                generation: 1,
                clearStill: false,
                pacer: pacer
            )
        )
        XCTAssertEqual(sched1.delayNs, 70_000_000)

        XCTAssertNil(queue.enqueue(pb2, renderTargetNs: baseNs + 25_000_000, nowNs: baseNs + 1_000_000, generation: 1, clearStill: false, pacer: pacer))
        XCTAssertNil(queue.enqueue(pb3, renderTargetNs: baseNs + 30_000_000, nowNs: baseNs + 2_000_000, generation: 1, clearStill: false, pacer: pacer))

        // Enqueue 4th frame -> evicts pb1 (+70ms), promoting pb2 (+25ms) to head!
        // Must cancel stale +70ms timer and reschedule for pb2's earlier deadline!
        let schedEarlier = try XCTUnwrap(
            queue.enqueue(
                pb4,
                renderTargetNs: baseNs + 35_000_000,
                nowNs: baseNs + 5_000_000,
                generation: 1,
                clearStill: false,
                pacer: pacer
            )
        )
        XCTAssertTrue(schedEarlier.cancelPrevious)
        XCTAssertEqual(schedEarlier.delayNs, 20_000_000)
        XCTAssertGreaterThan(schedEarlier.token, sched1.token)
    }

    @MainActor
    func testExamRc7VideoPipelineCancelsPendingAsyncAfterWhenImmediateFrameArrives() throws {
        let frames = try encodeHevcSequence(frameCount: 3)
        let hdrLayer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: hdrLayer)

        let presentExp = expectation(description: "immediate frame presents without waiting for stale 60ms timer")
        let presentedCount = OSAllocatedUnfairLock(initialState: 0)
        let latestPresentedAt = OSAllocatedUnfairLock<CFAbsoluteTime>(initialState: 0)
        pipeline.onPresentSdrPixelBuffer = { _ in
            let now = CFAbsoluteTimeGetCurrent()
            let count = presentedCount.withLock { c -> Int in
                c += 1
                return c
            }
            latestPresentedAt.withLock { $0 = now }
            if count == 2 {
                presentExp.fulfill()
            }
        }

        // Decode IDR (frame 1) -> immediate present (#1).
        let idrHdr = VelaBorrowedVideoFrameHeader(
            gopId: 1, frameId: 1, ptsUs: 16_667, width: 320, height: 180, codec: .hevc, flags: CapturePipeline.videoFlagKeyframe
        )
        frames[0].withUnsafeBytes { raw in
            pipeline.enqueueBorrowedVideoFrame(header: idrHdr, annexB: raw.bindMemory(to: UInt8.self))
        }
        pipeline.drainBackgroundQueuesForTesting()
        RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        XCTAssertEqual(presentedCount.withLock { $0 }, 1)

        // Inject a 65ms arrival stall so frame 2 arms a delayed paced timer (~65ms),
        // then immediately simulate user input + frame 3 after ~12ms (jitter < 20ms or re-anchor)
        // or directly verify via queue + pipeline reset/re-anchor immediate delivery:
        // Wait 75ms before frame 2 (pts delta 16.667ms -> excess ~58ms -> paced delay ~65ms).
        Thread.sleep(forTimeInterval: 0.075)
        let p1Hdr = VelaBorrowedVideoFrameHeader(
            gopId: 1, frameId: 2, ptsUs: 33_334, width: 320, height: 180, codec: .hevc, flags: 0
        )
        frames[1].withUnsafeBytes { raw in
            pipeline.enqueueBorrowedVideoFrame(header: p1Hdr, annexB: raw.bindMemory(to: UInt8.self))
        }
        pipeline.drainBackgroundQueuesForTesting()

        // Immediately record local user input and deliver a fresh IDR (re-anchors PTS with nil target -> 0ms immediate!).
        // If stale asyncAfter were NOT cancelled, presentation would stall ~65ms; with cancellation it presents immediately!
        pipeline.recordUserInput()
        let immediateSentAt = CFAbsoluteTimeGetCurrent()
        let idr2Hdr = VelaBorrowedVideoFrameHeader(
            gopId: 2, frameId: 1, ptsUs: 500_000, width: 320, height: 180, codec: .hevc, flags: CapturePipeline.videoFlagKeyframe
        )
        frames[0].withUnsafeBytes { raw in
            pipeline.enqueueBorrowedVideoFrame(header: idr2Hdr, annexB: raw.bindMemory(to: UInt8.self))
        }
        wait(for: [presentExp], timeout: 1.0)
        let presentLatencyMs = (latestPresentedAt.withLock { $0 } - immediateSentAt) * 1_000.0
        XCTAssertLessThan(
            presentLatencyMs,
            40.0,
            "immediate frame must cancel stale +65ms asyncAfter and present without stalling (got \(presentLatencyMs)ms)"
        )
    }

    // MARK: - (b) VelaAdaptivePlayoutPacer anchor pull-down, bounded nudge, interactive bypass

    func testExamRc7AdaptivePlayoutPacerPullDownBoundedNudgeAndInteractiveBypass() {
        // 1. Bounded late-frame anchor nudge (<= 1.5ms) + min-transit anchor pull-down.
        var pacer = VelaAdaptivePlayoutPacer(initialFps: 60)
        let baseNs: Int64 = 10_000_000_000
        let stepUs: UInt64 = 16_667
        let stepNs: Int64 = 16_667_000

        // Warm 8 clean 60fps frames so anchor locks to `baseNs`.
        for i in 0..<8 {
            let nowNs = baseNs + Int64(i) * stepNs
            XCTAssertNil(pacer.computeRenderTimestampNs(nowNs: nowNs, framePtsUs: UInt64(i) * stepUs, fallbackFps: 60))
        }
        let cleanAnchor = pacer.debugAnchorArrivalNsForTesting
        XCTAssertEqual(cleanAnchor, baseNs)

        // Inject ONE +45ms late frame (no user input -> pacer activates).
        // Anchor must NOT snap up by +45ms — nudge must be bounded to <= 1.5ms!
        let spikeIdx: Int64 = 8
        let spikeNowNs = baseNs + spikeIdx * stepNs + 45_000_000
        let spikeRender = pacer.computeRenderTimestampNs(
            nowNs: spikeNowNs,
            framePtsUs: UInt64(spikeIdx) * stepUs,
            fallbackFps: 60
        )
        XCTAssertNotNil(spikeRender)
        let anchorAfterSpike = pacer.debugAnchorArrivalNsForTesting
        XCTAssertLessThanOrEqual(
            anchorAfterSpike - cleanAnchor,
            VelaAdaptivePlayoutPacer.maxLateAnchorNudgeNs,
            "late-frame anchor nudge must be bounded to <= 1.5ms, not snap upward by full stall"
        )

        // Follow with a late burst where `ptsTargetNs < nowNs` triggers the late nudge explicitly,
        // then an early/on-time frame proving true min-transit anchor pull-down back to baseline!
        let lateIdx: Int64 = 9
        let veryLateNowNs = baseNs + lateIdx * stepNs + 120_000_000
        _ = pacer.computeRenderTimestampNs(
            nowNs: veryLateNowNs,
            framePtsUs: UInt64(lateIdx) * stepUs,
            fallbackFps: 60
        )
        let nudgedAnchor = pacer.debugAnchorArrivalNsForTesting
        XCTAssertGreaterThan(nudgedAnchor, cleanAnchor, "severe late frame should nudge anchor up slightly")
        XCTAssertLessThanOrEqual(
            nudgedAnchor - cleanAnchor,
            VelaAdaptivePlayoutPacer.maxLateAnchorNudgeNs * 2,
            "anchor nudge must remain tightly bounded (<= 1.5ms per late frame)"
        )

        // Deliver catch-up frames returning to on-time transit (monotonic wall clock).
        var lastNow = veryLateNowNs
        for k in 1...15 {
            let idx = lateIdx + Int64(k)
            let onTimeNow = max(lastNow + 4_000_000, baseNs + idx * stepNs)
            lastNow = onTimeNow
            _ = pacer.computeRenderTimestampNs(
                nowNs: onTimeNow,
                framePtsUs: UInt64(idx) * stepUs,
                fallbackFps: 60
            )
        }
        XCTAssertEqual(
            pacer.debugAnchorArrivalNsForTesting,
            cleanAnchor,
            "on-time frames must pull anchorArrivalNs back down to true min-transit baseline"
        )

        // 2. Interactive low-jitter bypass (< 20ms within 5s of user input).
        var interactivePacer = VelaAdaptivePlayoutPacer(initialFps: 60)
        var tNs: Int64 = 50_000_000_000
        var ptsUs: UInt64 = 0
        for _ in 0..<4 {
            XCTAssertNil(interactivePacer.computeRenderTimestampNs(nowNs: tNs, framePtsUs: ptsUs, fallbackFps: 60))
            tNs += stepNs
            ptsUs += stepUs
        }

        // Inject a 10ms LAN retransmission spike WITH recent user input (500ms ago) -> MUST bypass (nil)!
        tNs += 10_000_000
        let recentInputNs = tNs - 500_000_000
        XCTAssertNil(
            interactivePacer.computeRenderTimestampNs(
                nowNs: tNs,
                framePtsUs: ptsUs,
                fallbackFps: 60,
                lastUserInputNs: recentInputNs
            ),
            "10ms jitter (<20ms) during active interactive input must bypass pacing with 0ms delay"
        )

        // Same 10ms jitter WITHOUT recent user input (6s old > 5s window) -> MUST activate pacing!
        tNs += stepNs + 10_000_000
        ptsUs += stepUs
        let staleInputNs = tNs - 6_000_000_000
        XCTAssertNotNil(
            interactivePacer.computeRenderTimestampNs(
                nowNs: tNs,
                framePtsUs: ptsUs,
                fallbackFps: 60,
                lastUserInputNs: staleInputNs
            ),
            "stale user input (>5s) must allow pacer to smooth jitter"
        )

        // Severe 35ms WAN spike (>= 20ms) EVEN WITH active user input -> MUST activate pacing!
        tNs += stepNs + 35_000_000
        ptsUs += stepUs
        XCTAssertNotNil(
            interactivePacer.computeRenderTimestampNs(
                nowNs: tNs,
                framePtsUs: ptsUs,
                fallbackFps: 60,
                lastUserInputNs: tNs - 100_000_000
            ),
            "severe >=20ms WAN jitter must still activate pacing even during active input"
        )
    }

    // MARK: - (c) VelaHardwareVideoDecoder skipped disposable IDs vs real reference gaps

    func testExamRc7HardwareVideoDecoderAcceptsSkippedDisposablesAndRejectsRealRefGaps() throws {
        let frames = try encodeHevcSequence(frameCount: 3)
        let idr = frames[0]
        let p1 = frames[1]
        let p2 = frames[2]

        let decoder = VelaHardwareVideoDecoder()

        func decodeFrame(gop: UInt32, fid: UInt32, flags: UInt8, data: Data) -> VelaVideoDecodeOutcome {
            let hdr = VelaBorrowedVideoFrameHeader(
                gopId: gop,
                frameId: fid,
                ptsUs: UInt64(fid) * 16_667,
                width: 320,
                height: 180,
                codec: .hevc,
                flags: flags
            )
            return data.withUnsafeBytes { raw in
                decoder.decode(header: hdr, annexB: raw.bindMemory(to: UInt8.self))
            }
        }

        // 1. Decode IDR (gop=1, fid=1).
        guard case .decoded = decodeFrame(gop: 1, fid: 1, flags: CapturePipeline.videoFlagKeyframe, data: idr) else {
            return XCTFail("expected IDR to decode cleanly")
        }

        // 2. Confirm disposable frames (1, 2) and (1, 3) were skipped by transport/backpressure.
        decoder.recordSkippedDisposable(gopId: 1, frameId: 2)
        decoder.recordSkippedDisposable(gopId: 1, frameId: 3)
        XCTAssertEqual(decoder.debugSkippedDisposableCountForTesting, 2)

        // 3. Reference P-frame arrives at fid=4 (delta=3) -> MUST decode cleanly without requesting IDR!
        let afterSkippedOutcome = decodeFrame(gop: 1, fid: 4, flags: 0, data: p1)
        guard case .decoded = afterSkippedOutcome else {
            return XCTFail("confirmed skipped disposable gap must decode cleanly, got \(afterSkippedOutcome)")
        }
        XCTAssertEqual(decoder.continuityGapCount, 0)
        XCTAssertEqual(decoder.debugSkippedDisposableCountForTesting, 0, "consumed skipped IDs should be pruned")

        // 4. Genuine reference-frame gap: fid=5 missing (NOT skipped disposable), fid=6 arrives -> MUST request IDR!
        let realGapOutcome = decodeFrame(gop: 1, fid: 6, flags: 0, data: p2)
        guard case let .needsKeyframe(reason) = realGapOutcome else {
            return XCTFail("genuine reference gap must trigger .needsKeyframe, got \(realGapOutcome)")
        }
        XCTAssertEqual(reason, "frame-gap-1")
        XCTAssertEqual(decoder.continuityGapCount, 1)

        // 5. Partial skip (fid=2 skipped, fid=3 genuinely lost, fid=4 arrives) -> MUST still reject!
        guard case .decoded = decodeFrame(gop: 2, fid: 1, flags: CapturePipeline.videoFlagKeyframe, data: idr) else {
            return XCTFail("expected GOP 2 IDR to decode cleanly")
        }
        decoder.recordSkippedDisposable(gopId: 2, frameId: 2)
        let partialGapOutcome = decodeFrame(gop: 2, fid: 4, flags: 0, data: p1)
        guard case let .needsKeyframe(partialReason) = partialGapOutcome else {
            return XCTFail("partial unconfirmed gap must trigger .needsKeyframe, got \(partialGapOutcome)")
        }
        XCTAssertEqual(partialReason, "frame-gap-2")
        XCTAssertEqual(decoder.continuityGapCount, 2)

        // 6. Bounded tracking (<= 256) and reset cleanup.
        for i: UInt32 in 10..<400 {
            decoder.recordSkippedDisposable(gopId: 3, frameId: i)
        }
        XCTAssertLessThanOrEqual(decoder.debugSkippedDisposableCountForTesting, 256)
        decoder.reset()
        XCTAssertEqual(decoder.debugSkippedDisposableCountForTesting, 0)
    }

    func testExamRc7ClientBridgeDecodesDisposableSkippedEventStrictlyInOrder() {
        var payload = Data()
        func appendBE(_ v: UInt32) {
            payload.append(UInt8((v >> 24) & 0xFF))
            payload.append(UInt8((v >> 16) & 0xFF))
            payload.append(UInt8((v >> 8) & 0xFF))
            payload.append(UInt8(v & 0xFF))
        }
        appendBE(7)
        appendBE(10)
        appendBE(7)
        appendBE(11)

        let decoded = VelaSkippedDisposableFrame.decodePacked(payload)
        XCTAssertEqual(
            decoded,
            [
                VelaSkippedDisposableFrame(gopId: 7, frameId: 10),
                VelaSkippedDisposableFrame(gopId: 7, frameId: 11),
            ]
        )

        let receivedOrderLock = OSAllocatedUnfairLock<[String]>(initialState: [])
        let bridge = VelaClientBridge(
            onEvent: { event in
                switch event {
                case let .disposableFramesSkipped(items):
                    receivedOrderLock.withLock { $0.append("skip:\(items.map { "\($0.gopId):\($0.frameId)" }.joined(separator: ","))") }
                case .connected:
                    receivedOrderLock.withLock { $0.append("connected") }
                default:
                    break
                }
            },
            onBorrowedVideoFrame: { hdr, _ in
                receivedOrderLock.withLock { $0.append("video:\(hdr.gopId):\(hdr.frameId)") }
            }
        )

        bridge.testBeginDialing()
        bridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_CONNECTED), data: Data("{\"remote\":\"127.0.0.1:47890\",\"fingerprint\":\"abc\"}".utf8))
        bridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_DISPOSABLE_SKIPPED), data: payload)

        // Build a minimal valid 22-byte video header for (gop=7, fid=12) + 4 dummy bytes.
        var videoData = Data(repeating: 0, count: VelaDecodedVideoFrame.headerLength + 4)
        videoData[3] = 7 // gopId = 7
        videoData[7] = 12 // frameId = 12
        videoData[20] = 2 // HEVC
        bridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_VIDEO_FRAME), data: videoData)

        XCTAssertTrue(bridge.testCompleteDialingCommit())
        let order = receivedOrderLock.withLock { $0 }
        XCTAssertEqual(order, ["connected", "skip:7:10,7:11", "video:7:12"])
    }

    // MARK: - (d) enqueueBorrowedVideoFrame non-blocking + disposable backpressure

    @MainActor
    func testExamRc7EnqueueBorrowedVideoFrameNonBlockingAndDisposableBackpressure() throws {
        let frames = try encodeHevcSequence(frameCount: 2)
        let idr = frames[0]
        let p1 = frames[1]

        let hdrLayer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: hdrLayer)

        // Decode IDR first so GOP 1 is active (`lastDecodedFrameId == 1`).
        let idrHeader = VelaBorrowedVideoFrameHeader(
            gopId: 1,
            frameId: 1,
            ptsUs: 16_667,
            width: 320,
            height: 180,
            codec: .hevc,
            flags: CapturePipeline.videoFlagKeyframe
        )
        idr.withUnsafeBytes { raw in
            pipeline.enqueueBorrowedVideoFrame(header: idrHeader, annexB: raw.bindMemory(to: UInt8.self))
        }
        pipeline.drainBackgroundQueuesForTesting()
        XCTAssertEqual(pipeline.debugDecoderDecodedFrameCountForTesting, 1)

        // Block `videoQueue` with a gate to simulate slow VideoToolbox decode.
        let gateEntered = DispatchSemaphore(value: 0)
        let gateRelease = DispatchSemaphore(value: 0)
        pipeline.enqueueVideoQueueBlockForTesting {
            gateEntered.signal()
            _ = gateRelease.wait(timeout: .now() + 5.0)
        }
        XCTAssertEqual(gateEntered.wait(timeout: .now() + 2.0), .success)

        // Enqueue 4 in-flight frames (duplicate fid=1 ignored cleanly on decode so continuity stays at 1),
        // then 2 disposable frames (fid=2, fid=3) that exceed `maxInFlightBeforeDisposableDrop (4)` and
        // MUST be dropped locally without blocking the caller AND recorded as skipped disposables,
        // followed by real reference P-frame at fid=4!
        let start = CFAbsoluteTimeGetCurrent()
        let emptySlice = UnsafeBufferPointer<UInt8>(start: nil, count: 0)
        for _ in 0..<4 {
            let dupHdr = VelaBorrowedVideoFrameHeader(
                gopId: 1,
                frameId: 1,
                ptsUs: 16_667,
                width: 320,
                height: 180,
                codec: .hevc,
                flags: 0
            )
            pipeline.enqueueBorrowedVideoFrame(header: dupHdr, annexB: emptySlice)
        }
        for dispFid: UInt32 in [2, 3] {
            let dispHdr = VelaBorrowedVideoFrameHeader(
                gopId: 1,
                frameId: dispFid,
                ptsUs: UInt64(dispFid) * 16_667,
                width: 320,
                height: 180,
                codec: .hevc,
                flags: CapturePipeline.videoFlagDisposable
            )
            pipeline.enqueueBorrowedVideoFrame(header: dispHdr, annexB: emptySlice)
        }
        let pRefHdr = VelaBorrowedVideoFrameHeader(
            gopId: 1,
            frameId: 4,
            ptsUs: 4 * 16_667,
            width: 320,
            height: 180,
            codec: .hevc,
            flags: 0
        )
        p1.withUnsafeBytes { raw in
            pipeline.enqueueBorrowedVideoFrame(header: pRefHdr, annexB: raw.bindMemory(to: UInt8.self))
        }
        let enqueueElapsedMs = (CFAbsoluteTimeGetCurrent() - start) * 1_000.0

        // Caller MUST NOT have blocked on `videoQueue.sync`!
        XCTAssertLessThan(enqueueElapsedMs, 100.0, "enqueueBorrowedVideoFrame must never block caller on videoQueue")
        XCTAssertEqual(pipeline.debugDroppedDisposableCountForTesting, 2, "disposable frames above in-flight cap must drop cleanly")

        // Unblock `videoQueue` and drain: fid=4 must decode cleanly across locally skipped disposables 2 & 3!
        gateRelease.signal()
        pipeline.drainBackgroundQueuesForTesting()

        XCTAssertEqual(
            pipeline.debugDecoderContinuityGapCountForTesting,
            0,
            "locally dropped disposable frames must be registered with decoder to prevent false IDR requests"
        )
        XCTAssertEqual(pipeline.debugDecoderDecodedFrameCountForTesting, 2)
    }

    // MARK: - (e) HostSessionController Pong.rtt_us & Viewer RTT preference

    func testExamRc7HostPongUsesTransportRttAndViewerPrefersClientWallClock() throws {
        let controller = HostSessionController()
        controller.telemetry.isEnabled = true
        let capturedLock = OSAllocatedUnfairLock<[Data]>(initialState: [])
        controller.onControlSentForTest = { data in
            capturedLock.withLock { $0.append(data) }
        }

        func popLastPong() throws -> (tsUs: UInt64, rttUs: UInt32) {
            let messages = capturedLock.withLock { list -> [Data] in
                let copy = list
                list.removeAll()
                return copy
            }
            for data in messages.reversed() {
                if case let .pong(tsUs, rttUs, _, _) = ProtocolCodec.decodeHostControl(data) {
                    return (tsUs, rttUs)
                }
            }
            XCTFail("expected Pong control message")
            return (0, 0)
        }

        // 1. Before any ABR update, fast-path Ping MUST emit rtt_us == 0 (NEVER procUs or hardcoded 1),
        //    while still recording internal ping processing telemetry.
        let ping1 = try XCTUnwrap(ProtocolCodec.ping(tsUs: 100_000))
        controller.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: ping1)
        let pong1 = try popLastPong()
        XCTAssertEqual(pong1.tsUs, 100_000)
        XCTAssertEqual(pong1.rttUs, 0, "Host Pong.rtt_us must be 0 when transport RTT is unavailable, never procUs")
        XCTAssertGreaterThanOrEqual(controller.telemetry.snapshot().pingProcessingUs.count, 1)

        // 2. Fallback handleControl(.ping) path MUST also emit rtt_us == 0 (NEVER hardcoded 1).
        controller.testProcessControlSync(.ping(tsUs: 100_500))
        let pong2 = try popLastPong()
        XCTAssertEqual(pong2.tsUs, 100_500)
        XCTAssertEqual(pong2.rttUs, 0, "handleControl(.ping) must never hardcode rtt_us = 1")

        // 3. After ABR update supplies QUIC transport RTT = 18.4ms -> both paths report rtt_us == 18_400!
        let abrJson = Data("{\"target_bitrate_kbps\":16000,\"target_fps\":60,\"rtt_ms\":18.4}".utf8)
        controller.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_ABR_UPDATE), data: abrJson)

        let ping3 = try XCTUnwrap(ProtocolCodec.ping(tsUs: 200_000))
        controller.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CONTROL_JSON), data: ping3)
        let pong3 = try popLastPong()
        XCTAssertEqual(pong3.tsUs, 200_000)
        XCTAssertEqual(pong3.rttUs, 18_400)

        controller.testProcessControlSync(.ping(tsUs: 200_500))
        let pong4 = try popLastPong()
        XCTAssertEqual(pong4.tsUs, 200_500)
        XCTAssertEqual(pong4.rttUs, 18_400)

        // 4. Disconnect clears cached transport RTT back to 0.
        controller.testHandleFfiEventSync(kind: UInt32(VELA_EVENT_CLIENT_DISCONNECTED), data: Data("bye".utf8))
        controller.testProcessControlSync(.ping(tsUs: 300_000))
        let pong5 = try popLastPong()
        XCTAssertEqual(pong5.rttUs, 0)

        // 5. Viewer RTT calculation prefers client wall-clock `(nowUs - tsUs) / 1_000` over bogus `rttUs = 1`.
        controller.stop()
        let nowUs: UInt64 = 1_700_000_042_000
        let sentUs: UInt64 = 1_700_000_000_000 // 42ms ago
        XCTAssertEqual(
            VelaViewerSessionPool.computeMeasuredPongRttMs(tsUs: sentUs, rttUs: 1, nowUs: nowUs),
            42,
            "Viewer must prefer client wall-clock RTT over bogus host rttUs=1"
        )
        XCTAssertEqual(
            VelaViewerSessionPool.computeMeasuredPongRttMs(tsUs: sentUs, rttUs: 120, nowUs: nowUs),
            42,
            "Viewer must prefer client wall-clock RTT over legacy host procUs"
        )
        // Sub-1ms LAN clamps to 1ms.
        XCTAssertEqual(
            VelaViewerSessionPool.computeMeasuredPongRttMs(tsUs: nowUs - 400, rttUs: 0, nowUs: nowUs),
            1
        )
        // Fallback to rttUs ONLY when tsUs == 0.
        XCTAssertEqual(
            VelaViewerSessionPool.computeMeasuredPongRttMs(tsUs: 0, rttUs: 24_000, nowUs: nowUs),
            24
        )
        // Stale (>= 10s) or backwards clock with tsUs > 0 returns nil (does not trust bogus rttUs=1).
        XCTAssertNil(
            VelaViewerSessionPool.computeMeasuredPongRttMs(tsUs: nowUs + 5_000, rttUs: 1, nowUs: nowUs)
        )
        XCTAssertNil(
            VelaViewerSessionPool.computeMeasuredPongRttMs(tsUs: nowUs - 10_000_000, rttUs: 1, nowUs: nowUs)
        )
    }
}
