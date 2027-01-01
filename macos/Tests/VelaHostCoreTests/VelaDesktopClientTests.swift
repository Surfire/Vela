import AudioToolbox
import AVFoundation
import CoreMedia
import CoreVideo
import CVelaCore
import Foundation
import ImageIO
import UniformTypeIdentifiers
import VideoToolbox
import XCTest
@testable import VelaHostCore

final class VelaDesktopClientTests: XCTestCase {
    // MARK: - VelaViewerDisplayPlanner Tests

    func testDisplayPlannerAutoMatchesMacLogicalScaleOnWindowsAndMacHosts() {
        // Retina 14" MacBook Pro (16:10 windowed 1200×760 @ 2x) connecting to Windows:
        // Snaps to discrete 16:10 HiDPI VDD rung 2560×1600 @ 200% (no 16:9 letterboxing).
        let win16x10Target = VelaViewerDisplayPlanner.plan(
            mode: .auto,
            logicalSize: CGSize(width: 1200, height: 760),
            backingScale: 2.0,
            isFullScreen: false,
            hostOs: "windows",
            screenLogicalSize: CGSize(width: 1800, height: 1169)
        )
        XCTAssertEqual(win16x10Target, VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 2, orientation: .landscape))

        // 16:9 Retina display connecting to Windows -> 3840×2160 @ 200% DPI.
        let win16x9Target = VelaViewerDisplayPlanner.plan(
            mode: .auto,
            logicalSize: CGSize(width: 1920, height: 1080),
            backingScale: 2.0,
            isFullScreen: true,
            hostOs: "windows",
            screenLogicalSize: CGSize(width: 1920, height: 1080)
        )
        XCTAssertEqual(win16x9Target, VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape))

        // macOS Host (CGVirtualDisplay supports custom Retina dims) -> exact 1:1 native Retina pixels.
        let macTarget = VelaViewerDisplayPlanner.plan(
            mode: .auto,
            logicalSize: CGSize(width: 1512, height: 982),
            backingScale: 2.0,
            isFullScreen: true,
            hostOs: "macos",
            screenLogicalSize: CGSize(width: 1512, height: 982)
        )
        XCTAssertEqual(macTarget, VelaViewerDisplayTarget(width: 3024, height: 1964, scale: 2, orientation: .landscape))

        // Large 5K / 2560pt Studio Display connecting to Windows -> 2560×1440 @ 100% 1:1 logical match.
        let bigDisplayTarget = VelaViewerDisplayPlanner.plan(
            mode: .auto,
            logicalSize: CGSize(width: 2560, height: 1440),
            backingScale: 2.0,
            isFullScreen: true,
            hostOs: "windows",
            screenLogicalSize: CGSize(width: 2560, height: 1440)
        )
        XCTAssertEqual(bigDisplayTarget, VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape))
    }

    func testDisplayPlannerAutoSelects1080p1xOnNonRetinaMacBookOrLowBandwidth() {
        let nonRetina = VelaViewerDisplayPlanner.plan(
            mode: .auto,
            logicalSize: CGSize(width: 1920, height: 1080),
            backingScale: 1.0,
            isFullScreen: true,
            hostOs: "windows",
            screenLogicalSize: CGSize(width: 1920, height: 1080)
        )
        XCTAssertEqual(nonRetina, VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape))
    }

    func testRecommendedAutoRefreshHzSwitchesBetweenLan120AndWan60() {
        XCTAssertEqual(
            VelaViewerDisplayPlanner.recommendedAutoRefreshHz(screenMaxHz: 120, rttMs: 4, isLikelyWanRoute: false),
            120
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.recommendedAutoRefreshHz(screenMaxHz: 120, rttMs: 34, isLikelyWanRoute: true),
            60
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.recommendedAutoRefreshHz(screenMaxHz: 120, rttMs: nil, isLikelyWanRoute: true),
            60
        )
    }

    func testDisplayPlannerFixedPresets() {
        let hd = VelaViewerDisplayPlanner.plan(
            mode: .hd1080p,
            logicalSize: CGSize(width: 1200, height: 800),
            backingScale: 2.0,
            isFullScreen: false
        )
        XCTAssertEqual(hd, VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape))

        let qhd = VelaViewerDisplayPlanner.plan(
            mode: .qhd1440p,
            logicalSize: CGSize(width: 1200, height: 800),
            backingScale: 2.0,
            isFullScreen: false
        )
        XCTAssertEqual(qhd, VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape))

        let uhd = VelaViewerDisplayPlanner.plan(
            mode: .uhd4k,
            logicalSize: CGSize(width: 1200, height: 800),
            backingScale: 2.0,
            isFullScreen: false
        )
        XCTAssertEqual(uhd, VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape))
    }

    func testDisplayPlannerCorrectiveFallbackFixesOversizedDpiAndStaleProfile() {
        // Case 1: Windows VDD fell back to 1920×1080 while keeping scale=2 (960×540 logical giant icons!)
        let fix1 = VelaViewerDisplayPlanner.correctiveFallbackTarget(
            mode: .auto,
            requestedTarget: VelaViewerDisplayTarget(width: 3024, height: 1964, scale: 2, orientation: .landscape),
            resolvedWidth: 1920,
            resolvedHeight: 1080,
            resolvedScale: 2
        )
        XCTAssertEqual(fix1, VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape))

        // Case 2: Client explicitly requested scale=1, host restored stale profile scale=2 even at 3024px
        let fix2 = VelaViewerDisplayPlanner.correctiveFallbackTarget(
            mode: .native1x,
            requestedTarget: VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape),
            resolvedWidth: 2560,
            resolvedHeight: 1440,
            resolvedScale: 2
        )
        XCTAssertEqual(fix2, VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape))

        // Case 3: Client requested 4K @2x, host restored stale profile scale=1 -> must correct back to 2x!
        let fix3 = VelaViewerDisplayPlanner.correctiveFallbackTarget(
            mode: .auto,
            requestedTarget: VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape),
            resolvedWidth: 3840,
            resolvedHeight: 2160,
            resolvedScale: 1
        )
        XCTAssertEqual(fix3, VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape))

        // Case 4: Genuine 4K @2x needs NO correction
        let noFix = VelaViewerDisplayPlanner.correctiveFallbackTarget(
            mode: .auto,
            requestedTarget: VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape),
            resolvedWidth: 3840,
            resolvedHeight: 2160,
            resolvedScale: 2
        )
        XCTAssertNil(noFix)
    }

    // MARK: - VelaSavedHostsStore Tests

    func testSavedHostsStorePersistsAtomicallyWith0600AndDeduplicatesByFingerprint() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-saved-hosts-test-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let storeURL = dir.appendingPathComponent("saved-hosts.json")

        let store1 = VelaSavedHostsStore(fileURL: storeURL)
        XCTAssertTrue(store1.list().isEmpty)

        let fp = String(repeating: "a1", count: 32)
        let first = store1.upsert(
            VelaSavedHost(
                name: "SURFIRE-SERVER",
                hostOs: "windows",
                lanIp: "192.168.1.62",
                tailscaleIp: "100.64.0.12",
                port: 47890,
                fingerprint: fp,
                p2pEndpointId: "p2p-win-01",
                pairingToken: "secret-tok-1",
                displayMode: .auto,
                preferredRefreshHz: 120,
                audioEnabled: true,
                lastConnectedAt: 1000
            )
        )
        XCTAssertEqual(store1.list().count, 1)

        // Verify POSIX permissions are 0600 (owner rw only, protecting pairing tokens).
        let attrs = try FileManager.default.attributesOfItem(atPath: storeURL.path)
        let perms = (attrs[.posixPermissions] as? NSNumber)?.intValue
        XCTAssertEqual(perms, 0o600)

        // Upsert same fingerprint with updated LAN IP and empty token -> preserves ID & token!
        let merged = store1.upsert(
            VelaSavedHost(
                name: "",
                hostOs: "windows",
                lanIp: "192.168.1.88",
                port: 47890,
                fingerprint: fp.uppercased(),
                pairingToken: "",
                displayMode: .qhd1440p,
                preferredRefreshHz: 60,
                audioEnabled: false,
                lastConnectedAt: 2000
            )
        )
        XCTAssertEqual(merged.id, first.id)
        XCTAssertEqual(merged.name, "SURFIRE-SERVER")
        XCTAssertEqual(merged.lanIp, "192.168.1.88")
        XCTAssertEqual(merged.tailscaleIp, "100.64.0.12")
        XCTAssertEqual(merged.pairingToken, "secret-tok-1")
        XCTAssertEqual(merged.displayMode, .qhd1440p)
        XCTAssertEqual(merged.preferredRefreshHz, 60)
        XCTAssertFalse(merged.audioEnabled)
        XCTAssertEqual(store1.list().count, 1)

        // Reload from disk in a fresh store instance -> survives restart.
        let store2 = VelaSavedHostsStore(fileURL: storeURL)
        let loaded = store2.list()
        XCTAssertEqual(loaded.count, 1)
        XCTAssertEqual(loaded[0].id, first.id)
        XCTAssertEqual(loaded[0].lanIp, "192.168.1.88")
        XCTAssertEqual(loaded[0].candidatesCSV, "192.168.1.88:47890,100.64.0.12:47890")

        // Rename & delete work cleanly.
        XCTAssertTrue(store2.rename(id: first.id, newName: "书房工作站"))
        XCTAssertEqual(store2.list().first?.name, "书房工作站")
        XCTAssertTrue(store2.delete(id: first.id))
        XCTAssertTrue(VelaSavedHostsStore(fileURL: storeURL).list().isEmpty)
    }

    func testSavedHostsStoreRecoversGracefullyFromCorruptFile() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-corrupt-hosts-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let storeURL = dir.appendingPathComponent("saved-hosts.json")
        try Data("{not-valid-json".utf8).write(to: storeURL)

        let store = VelaSavedHostsStore(fileURL: storeURL)
        XCTAssertTrue(store.list().isEmpty)
    }

    // MARK: - Zero-Copy Annex-B Parser Tests

    func testAnnexBParserHandlesMixed3ByteAnd4ByteStartCodesAndWritesLengthPrefixed() {
        let annexB = Data([
            0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0xAA,       // 4-byte start code, 3-byte VPS
            0x00, 0x00, 0x01, 0x42, 0x01, 0xBB, 0xCC,       // 3-byte start code, 4-byte SPS
            0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xDD, 0xEE  // 4-byte start code, 4-byte IDR
        ])
        let ranges = VelaAnnexBParser.nalUnitRanges(in: annexB)
        XCTAssertEqual(ranges.count, 3)
        XCTAssertEqual(annexB[ranges[0]], Data([0x40, 0x01, 0xAA]))
        XCTAssertEqual(annexB[ranges[1]], Data([0x42, 0x01, 0xBB, 0xCC]))
        XCTAssertEqual(annexB[ranges[2]], Data([0x26, 0x01, 0xDD, 0xEE]))

        var out = [UInt8](repeating: 0, count: 4 + 3 + 4 + 4)
        let written = out.withUnsafeMutableBytes { raw in
            VelaAnnexBParser.writeLengthPrefixed(
                from: annexB,
                ranges: [ranges[0], ranges[2]],
                into: raw.baseAddress!,
                capacity: raw.count
            )
        }
        XCTAssertEqual(written, out.count)
        XCTAssertEqual(
            out,
            [
                0x00, 0x00, 0x00, 0x03, 0x40, 0x01, 0xAA,
                0x00, 0x00, 0x00, 0x04, 0x26, 0x01, 0xDD, 0xEE,
            ]
        )
    }

    // MARK: - Cursor Wire Header & Host Control Codec Tests

    func testCursorUpdateBinaryDecodingRoundTrip() {
        var bytes = Data()
        bytes.append(1) // visible = true
        bytes.append(1) // hasImage = true
        bytes.append(contentsOf: [0x00, 0x04]) // hotX = 4
        bytes.append(contentsOf: [0x00, 0x08]) // hotY = 8
        bytes.append(contentsOf: [0x00, 0x20]) // width = 32
        bytes.append(contentsOf: [0x00, 0x20]) // height = 32
        var xBits = Float(0.25).bitPattern.bigEndian
        var yBits = Float(0.75).bitPattern.bigEndian
        withUnsafeBytes(of: &xBits) { bytes.append(contentsOf: $0) }
        withUnsafeBytes(of: &yBits) { bytes.append(contentsOf: $0) }
        var hashBE = UInt64(0x1122334455667788).bigEndian
        withUnsafeBytes(of: &hashBE) { bytes.append(contentsOf: $0) }
        let fakePng = Data([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A])
        var lenBE = UInt32(fakePng.count).bigEndian
        withUnsafeBytes(of: &lenBE) { bytes.append(contentsOf: $0) }
        bytes.append(fakePng)

        let decoded = VelaDecodedCursorUpdate.decode(bytes)
        XCTAssertNotNil(decoded)
        XCTAssertEqual(decoded?.visible, true)
        XCTAssertEqual(decoded?.hasImage, true)
        XCTAssertEqual(decoded?.hotX, 4)
        XCTAssertEqual(decoded?.hotY, 8)
        XCTAssertEqual(decoded?.width, 32)
        XCTAssertEqual(decoded?.height, 32)
        XCTAssertEqual(decoded?.xNorm ?? -1, 0.25, accuracy: 0.0001)
        XCTAssertEqual(decoded?.yNorm ?? -1, 0.75, accuracy: 0.0001)
        XCTAssertEqual(decoded?.shapeHash, 0x1122334455667788)
        XCTAssertEqual(decoded?.pngData, fakePng)
    }

    func testProtocolCodecClientEncodersAndHostControlDecoders() {
        let helloAckData = ProtocolCodec.helloAck(
            hostName: "SURFIRE-SERVER",
            width: 2560,
            height: 1600,
            scale: 1,
            orientation: .landscape,
            codec: .hevc
        )!
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(helloAckData),
            .helloAck(
                hostName: "SURFIRE-SERVER",
                displayWidth: 2560,
                displayHeight: 1600,
                scale: 1,
                orientation: .landscape,
                activeCodec: .hevc
            )
        )

        let pongData = ProtocolCodec.pong(tsUs: 123_456, rttUs: 4_500, fps: 120, bitrateKbps: 18_500)!
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(pongData),
            .pong(tsUs: 123_456, rttUs: 4_500, fps: 120, bitrateKbps: 18_500)
        )

        let setOri = ProtocolCodec.setOrientation(orientation: .landscape, width: 2560, height: 1440, scale: 1)!
        if case let .setOrientation(ori, w, h, s) = ProtocolCodec.decodeControl(setOri) {
            XCTAssertEqual(ori, .landscape)
            XCTAssertEqual(w, 2560)
            XCTAssertEqual(h, 1440)
            XCTAssertEqual(s, 1)
        } else {
            XCTFail("Expected SetOrientation round-trip")
        }

        let audioCtrl = ProtocolCodec.audioControl(enabled: true)!
        if case let .audioControl(enabled) = ProtocolCodec.decodeControl(audioCtrl) {
            XCTAssertTrue(enabled)
        } else {
            XCTFail("Expected AudioControl round-trip")
        }
    }

    // MARK: - VelaViewerAudioPlayer PCM16 + Opus Decode Tests

    func testViewerAudioPlayerDecodesPCM16AndOpusPackets() {
        let player = VelaViewerAudioPlayer()

        // 1. PCM16 little-endian decode accuracy
        let pcm16 = AudioCaptureEncoder.encodePCM16LittleEndian([0.5, -0.5, 0.25, -0.25])
        let pcmFrame = VelaDecodedAudioFrame(
            seq: 1,
            ptsUs: 0,
            sampleRate: 48_000,
            channels: 2,
            codec: VelaAudioCodec.pcm16.rawValue,
            payload: pcm16
        )
        let decodedPcm = player.decodeToInterleavedFloat32(pcmFrame)
        XCTAssertEqual(decodedPcm?.count, 4)
        XCTAssertEqual(decodedPcm?[0] ?? 0, 0.5, accuracy: 0.002)
        XCTAssertEqual(decodedPcm?[1] ?? 0, -0.5, accuracy: 0.002)

        // 2. Real Apple AudioToolbox Opus encode -> decode round-trip (960 stereo frames = 1920 floats)
        var sine = [Float](repeating: 0, count: AudioCaptureEncoder.framesPerPacket * 2)
        for i in 0..<AudioCaptureEncoder.framesPerPacket {
            let v = sinf(Float(i) * 2.0 * .pi * 440.0 / 48_000.0) * 0.4
            sine[i * 2] = v
            sine[i * 2 + 1] = v
        }
        let opusPackets = Self.encodeTestOpusPackets(chunks: [sine, sine])
        XCTAssertEqual(opusPackets.count, 2)
        if opusPackets.count == 2 {
            let d1 = player.decodeToInterleavedFloat32(
                VelaDecodedAudioFrame(seq: 1, ptsUs: 0, sampleRate: 48_000, channels: 2, codec: VelaAudioCodec.opus.rawValue, payload: opusPackets[0])
            )
            XCTAssertNotNil(d1)
            XCTAssertGreaterThan(d1?.count ?? 0, 0)
            XCTAssertEqual((d1?.count ?? 1) % 2, 0)

            let d2 = player.decodeToInterleavedFloat32(
                VelaDecodedAudioFrame(seq: 2, ptsUs: 20_000, sampleRate: 48_000, channels: 2, codec: VelaAudioCodec.opus.rawValue, payload: opusPackets[1])
            )
            XCTAssertEqual(d2?.count, AudioCaptureEncoder.framesPerPacket * 2)
            let peak = d2?.map { abs($0) }.max() ?? 0
            XCTAssertGreaterThan(peak, 0.1, "Decoded Opus 440Hz sine wave should preserve real signal energy")
        }
    }

    func testViewerAudioPlayerDecodes10msAnd20msOpusAndSurvivesMidStreamCadenceSwitch() {
        let frames10ms = 480
        let frames20ms = 960

        func makeSine(frameCount: Int, startFrame: Int = 0) -> [Float] {
            var buf = [Float](repeating: 0, count: frameCount * 2)
            for i in 0..<frameCount {
                let v = sinf(Float(startFrame + i) * 2.0 * .pi * 440.0 / 48_000.0) * 0.45
                buf[i * 2] = v
                buf[i * 2 + 1] = v
            }
            return buf
        }

        // Encode real 10ms (480-frame, Windows ext_v4) and 20ms (960-frame) Opus packets via Apple AudioToolbox.
        let opus10ms = Self.encodeTestOpusPackets(
            chunks: [
                makeSine(frameCount: frames10ms, startFrame: 0),
                makeSine(frameCount: frames10ms, startFrame: frames10ms),
                makeSine(frameCount: frames10ms, startFrame: frames10ms * 2),
            ],
            framesPerPacket: UInt32(frames10ms)
        )
        let opus20ms = Self.encodeTestOpusPackets(
            chunks: [
                makeSine(frameCount: frames20ms, startFrame: 0),
                makeSine(frameCount: frames20ms, startFrame: frames20ms),
            ],
            framesPerPacket: UInt32(frames20ms)
        )
        XCTAssertEqual(opus10ms.count, 3, "AudioToolbox encoder must emit 480-frame (10ms) Opus packets")
        XCTAssertEqual(opus20ms.count, 2, "AudioToolbox encoder must emit 960-frame (20ms) Opus packets")

        // 1. Fresh player decoding 10ms (480-frame) Opus directly MUST produce non-zero 480-frame stereo PCM
        //    (fails with 0 frames under hardcoded mFramesPerPacket: 960; packet #0 trims Opus 120-frame priming).
        let player10ms = VelaViewerAudioPlayer()
        var decoded10msPeaks: [Float] = []
        for (idx, pkt) in opus10ms.enumerated() {
            let pcm = player10ms.decodeToInterleavedFloat32(
                VelaDecodedAudioFrame(
                    seq: UInt32(idx + 1),
                    ptsUs: UInt64(idx) * 10_000,
                    sampleRate: 48_000,
                    channels: 2,
                    codec: VelaAudioCodec.opus.rawValue,
                    payload: pkt
                )
            )
            if idx == 0 {
                XCTAssertGreaterThan(pcm?.count ?? 0, 0, "Initial 10ms Opus packet must decode non-empty PCM")
                XCTAssertEqual((pcm?.count ?? 1) % 2, 0)
            } else {
                XCTAssertEqual(pcm?.count, frames10ms * 2, "Steady-state 10ms Opus packet #\(idx) must decode 480 stereo frames")
            }
            decoded10msPeaks.append(pcm?.map { abs($0) }.max() ?? 0)
        }
        XCTAssertGreaterThan(decoded10msPeaks.last ?? 0, 0.1, "10ms Opus PCM must preserve non-zero audio energy")

        // 2. Single player instance surviving mid-stream 20ms -> 10ms cadence switch with zero reset/drop!
        let mixedPlayer = VelaViewerAudioPlayer()
        for (idx, pkt) in opus20ms.enumerated() {
            let pcm = mixedPlayer.decodeToInterleavedFloat32(
                VelaDecodedAudioFrame(
                    seq: UInt32(idx + 1),
                    ptsUs: UInt64(idx) * 20_000,
                    sampleRate: 48_000,
                    channels: 2,
                    codec: VelaAudioCodec.opus.rawValue,
                    payload: pkt
                )
            )
            if idx == 0 {
                XCTAssertGreaterThan(pcm?.count ?? 0, 0, "Initial 20ms Opus packet must decode non-empty PCM")
                XCTAssertEqual((pcm?.count ?? 1) % 2, 0)
            } else {
                XCTAssertEqual(pcm?.count, frames20ms * 2, "Steady-state 20ms Opus packet #\(idx) must decode 960 stereo frames")
                XCTAssertGreaterThan(pcm?.map { abs($0) }.max() ?? 0, 0.1)
            }
        }
        for (idx, pkt) in opus10ms.enumerated() {
            let pcm = mixedPlayer.decodeToInterleavedFloat32(
                VelaDecodedAudioFrame(
                    seq: UInt32(10 + idx),
                    ptsUs: UInt64(40_000 + idx * 10_000),
                    sampleRate: 48_000,
                    channels: 2,
                    codec: VelaAudioCodec.opus.rawValue,
                    payload: pkt
                )
            )
            XCTAssertEqual(pcm?.count, frames10ms * 2, "Post-switch 10ms Opus packet #\(idx) must decode 480 stereo frames")
            if idx == opus10ms.count - 1 {
                XCTAssertGreaterThan(pcm?.map { abs($0) }.max() ?? 0, 0.1)
            }
        }
    }

    private static func encodeTestOpusPackets(chunks: [[Float]], framesPerPacket: UInt32 = 960) -> [Data] {
        var inDesc = AudioStreamBasicDescription(
            mSampleRate: 48_000,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 8,
            mFramesPerPacket: 1,
            mBytesPerFrame: 8,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0
        )
        var outDesc = AudioStreamBasicDescription(
            mSampleRate: 48_000,
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: framesPerPacket,
            mBytesPerFrame: 0,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 0,
            mReserved: 0
        )
        var convOut: AudioConverterRef?
        guard AudioConverterNew(&inDesc, &outDesc, &convOut) == noErr, let conv = convOut else {
            return []
        }
        defer { AudioConverterDispose(conv) }

        struct TestCtx {
            var data: UnsafeMutableRawPointer
            var byteSize: UInt32
            var framesPerPacket: UInt32
            var consumed: Bool
        }
        var results: [Data] = []
        var outBuf = [UInt8](repeating: 0, count: 4096)
        for chunk in chunks {
            var ioPackets: UInt32 = 1
            var pktDesc = AudioStreamPacketDescription()
            let status: OSStatus = chunk.withUnsafeBytes { inRaw in
                guard let base = inRaw.baseAddress else { return -1 }
                var ctx = TestCtx(
                    data: UnsafeMutableRawPointer(mutating: base),
                    byteSize: UInt32(inRaw.count),
                    framesPerPacket: framesPerPacket,
                    consumed: false
                )
                return outBuf.withUnsafeMutableBytes { outRaw in
                    var outABL = AudioBufferList(
                        mNumberBuffers: 1,
                        mBuffers: AudioBuffer(
                            mNumberChannels: 2,
                            mDataByteSize: UInt32(outRaw.count),
                            mData: outRaw.baseAddress
                        )
                    )
                    return AudioConverterFillComplexBuffer(
                        conv,
                        { _, ioNumPackets, ioData, _, userData in
                            guard let userData else { ioNumPackets.pointee = 0; return -50 }
                            let c = userData.assumingMemoryBound(to: TestCtx.self)
                            if c.pointee.consumed {
                                ioNumPackets.pointee = 0
                                ioData.pointee.mBuffers.mData = nil
                                ioData.pointee.mBuffers.mDataByteSize = 0
                                return 0x5645_4C41
                            }
                            c.pointee.consumed = true
                            ioNumPackets.pointee = c.pointee.framesPerPacket
                            ioData.pointee.mNumberBuffers = 1
                            ioData.pointee.mBuffers.mNumberChannels = 2
                            ioData.pointee.mBuffers.mDataByteSize = c.pointee.byteSize
                            ioData.pointee.mBuffers.mData = c.pointee.data
                            return noErr
                        },
                        &ctx,
                        &ioPackets,
                        &outABL,
                        &pktDesc
                    )
                }
            }
            if (status == noErr || status == 0x5645_4C41), ioPackets > 0, pktDesc.mDataByteSize > 0 {
                results.append(Data(outBuf[0..<Int(pktDesc.mDataByteSize)]))
            }
        }
        return results
    }

    // MARK: - Real Hardware VideoToolbox HEVC Encode -> Decode -> Gap Recovery E2E Test

    func testHardwareVideoDecoderDecodesRealHevcStreamAndRecoversFromDroppedReferenceFrame() throws {
        // Encode 8 real IPPP HEVC frames using macOS hardware VTCompressionSession -> Annex-B.
        let width: Int32 = 640
        let height: Int32 = 360
        final class EncodedCollector: @unchecked Sendable {
            var frames: [(isKey: Bool, annexB: Data)] = []
        }
        let collector = EncodedCollector()

        var compSessionOpt: VTCompressionSession?
        let createSt = VTCompressionSessionCreate(
            allocator: nil,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &compSessionOpt
        )
        try XCTSkipIf(createSt != noErr || compSessionOpt == nil, "HEVC VTCompressionSession unavailable")
        let compSession = compSessionOpt!
        defer { VTCompressionSessionInvalidate(compSession) }

        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: 60 as CFNumber)
        VTCompressionSessionPrepareToEncodeFrames(compSession)

        func encodeFrame(index: Int, forceKey: Bool) throws {
            var pbOpt: CVPixelBuffer?
            let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary]
            let pbSt = CVPixelBufferCreate(
                nil, Int(width), Int(height), kCVPixelFormatType_32BGRA, attrs as CFDictionary, &pbOpt
            )
            XCTAssertEqual(pbSt, kCVReturnSuccess)
            guard let pb = pbOpt else { return }
            CVPixelBufferLockBaseAddress(pb, [])
            if let base = CVPixelBufferGetBaseAddress(pb) {
                memset(base, Int32((index * 31) & 0xFF), CVPixelBufferGetBytesPerRow(pb) * Int(height))
            }
            CVPixelBufferUnlockBaseAddress(pb, [])

            let pts = CMTime(value: CMTimeValue(index) * 16_666, timescale: 1_000_000)
            let frameProps: CFDictionary? = forceKey
                ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary
                : nil
            let st = VTCompressionSessionEncodeFrame(
                compSession,
                imageBuffer: pb,
                presentationTimeStamp: pts,
                duration: .invalid,
                frameProperties: frameProps,
                infoFlagsOut: nil
            ) { status, _, sampleBuffer in
                guard status == noErr, let sb = sampleBuffer else { return }
                let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
                let notSync = (attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
                let isKey = !notSync

                var annexB = Data()
                let sc: [UInt8] = [0, 0, 0, 1]
                if isKey, let fmt = CMSampleBufferGetFormatDescription(sb) {
                    var count = 0
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmt, parameterSetIndex: 0, parameterSetPointerOut: nil,
                        parameterSetSizeOut: nil, parameterSetCountOut: &count, nalUnitHeaderLengthOut: nil
                    )
                    for idx in 0..<count {
                        var ptr: UnsafePointer<UInt8>?
                        var sz = 0
                        if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr,
                            parameterSetSizeOut: &sz, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                        ) == noErr, let ptr {
                            annexB.append(contentsOf: sc)
                            annexB.append(ptr, count: sz)
                        }
                    }
                }
                if let bb = CMSampleBufferGetDataBuffer(sb) {
                    var totalLen = 0
                    var dataPtr: UnsafeMutablePointer<CChar>?
                    if CMBlockBufferGetDataPointer(bb, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &dataPtr) == kCMBlockBufferNoErr,
                       let dataPtr {
                        var off = 0
                        while off + 4 <= totalLen {
                            let b0 = UInt32(UInt8(bitPattern: dataPtr[off]))
                            let b1 = UInt32(UInt8(bitPattern: dataPtr[off + 1]))
                            let b2 = UInt32(UInt8(bitPattern: dataPtr[off + 2]))
                            let b3 = UInt32(UInt8(bitPattern: dataPtr[off + 3]))
                            let nalLen = Int((b0 << 24) | (b1 << 16) | (b2 << 8) | b3)
                            off += 4
                            if nalLen > 0 && off + nalLen <= totalLen {
                                annexB.append(contentsOf: sc)
                                annexB.append(UnsafeRawPointer(dataPtr.advanced(by: off)).assumingMemoryBound(to: UInt8.self), count: nalLen)
                            }
                            off += nalLen
                        }
                    }
                }
                collector.frames.append((isKey: isKey, annexB: annexB))
            }
            XCTAssertEqual(st, noErr)
        }

        // GOP 1: frames 0..5 (0 = IDR, 1..5 = P); GOP 2: frames 6..7 (6 = IDR, 7 = P)
        for i in 0..<8 {
            try encodeFrame(index: i, forceKey: i == 0 || i == 6)
        }
        VTCompressionSessionCompleteFrames(compSession, untilPresentationTimeStamp: .invalid)
        XCTAssertEqual(collector.frames.count, 8)

        let decoder = VelaHardwareVideoDecoder()

        // Feed continuous frames 0, 1, 2, 3 -> all 4 must decode into IOSurface-backed BGRA buffers!
        for idx in 0..<4 {
            let f = collector.frames[idx]
            let frame = VelaDecodedVideoFrame(
                gopId: 1,
                frameId: UInt32(idx + 1),
                ptsUs: UInt64(idx) * 16_666,
                width: UInt16(width),
                height: UInt16(height),
                codec: .hevc,
                flags: f.isKey ? 0x01 : 0x00,
                annexB: f.annexB
            )
            let outcome = decoder.decode(frame)
            if case let .decoded(pb, isTenBit) = outcome {
                XCTAssertFalse(isTenBit)
                XCTAssertEqual(CVPixelBufferGetWidth(pb), Int(width))
                XCTAssertEqual(CVPixelBufferGetHeight(pb), Int(height))
                XCTAssertNotNil(CVPixelBufferGetIOSurface(pb), "Decoded frame must be zero-copy IOSurface-backed")
            } else {
                XCTFail("Expected continuous frame \(idx) to decode cleanly, got \(outcome)")
            }
        }
        XCTAssertEqual(decoder.decodedFrameCount, 4)
        XCTAssertEqual(decoder.decodeErrorCount, 0)

        // Simulate WAN dropped reference P-frame #5 (index 4 skipped): feed frame #6 (index 5)!
        // Must detect the continuity gap BEFORE feeding broken P-frame to VideoToolbox (0 decode errors!).
        let skippedAfterGap = VelaDecodedVideoFrame(
            gopId: 1,
            frameId: 6,
            ptsUs: 5 * 16_666,
            width: UInt16(width),
            height: UInt16(height),
            codec: .hevc,
            flags: 0x00,
            annexB: collector.frames[5].annexB
        )
        if case .needsKeyframe = decoder.decode(skippedAfterGap) {
            // Expected: caught cleanly without triggering -12909!
        } else {
            XCTFail("Expected continuity guard to return .needsKeyframe on skipped reference frame")
        }
        XCTAssertEqual(decoder.continuityGapCount, 1)
        XCTAssertEqual(decoder.decodeErrorCount, 0)

        // Also start a new receiver with no reference pictures from the first GOP.
        let freshDecoder = VelaHardwareVideoDecoder()
        let recovery = collector.frames[6].annexB
        let types = VelaAnnexBParser.nalUnitRanges(in: recovery).map { (recovery[$0.lowerBound] >> 1) & 0x3f }
        print("[hevc-recovery] Forced keyframe NAL types \(types)")
        for idx in 6..<8 {
            let f = collector.frames[idx]
            let frame = VelaDecodedVideoFrame(
                gopId: 2,
                frameId: UInt32(idx + 1),
                ptsUs: UInt64(idx) * 16_666,
                width: UInt16(width),
                height: UInt16(height),
                codec: .hevc,
                flags: f.isKey ? 0x01 : 0x00,
                annexB: f.annexB
            )
            if case .decoded = freshDecoder.decode(frame) {
                // A new receiver can also start at this point.
            } else {
                XCTFail("Cannot start decoding from forced keyframe, frame \(idx), NAL types \(types)")
            }
            if case .decoded = decoder.decode(frame) {
                // Cleanly recovered!
            } else {
                XCTFail("Expected clean recovery on GOP 2 frame \(idx)")
            }
        }
        XCTAssertEqual(decoder.decodedFrameCount, 6)
        XCTAssertEqual(decoder.decodeErrorCount, 0)

        func video(_ id: UInt32, _ data: Data, key: Bool = true) -> VelaDecodedVideoFrame {
            VelaDecodedVideoFrame(
                gopId: 3, frameId: id, ptsUs: UInt64(id) * 16_666,
                width: UInt16(width), height: UInt16(height),
                codec: .hevc, flags: key ? 0x01 : 0, annexB: data
            )
        }
        let broken = Data([0, 0, 0, 1, 0x26, 1, 0])
        let failure = decoder.decode(video(9, broken))
        if case let .decodeError(status, _) = failure {
            print("[hevc-recovery] Invalid slice rejected by VT status=\(status)")
        } else {
            XCTFail("Invalid slice did not produce a VT decode error")
        }
        guard case .needsKeyframe = decoder.decode(video(10, collector.frames[7].annexB, key: false)) else {
            return XCTFail("Must discard dependent P after decode error")
        }
        guard case .decoded = decoder.decode(video(11, recovery)),
              case .decoded = decoder.decode(video(12, collector.frames[7].annexB, key: false)) else {
            return XCTFail("Failed to decode replacement IDR and P")
        }
        guard case .needsKeyframe = decoder.decode(video(13, Data([0, 0, 0, 1]))) else {
            return XCTFail("Keyframe with empty NALs requires immediate recovery")
        }
    }

    // MARK: - v0.6 Display Target, Video Stream Control & Multi-Host Warm Standby Tests

    func testProtocolCodecV06DisplayTargetAndVideoStreamRoundtrips() throws {
        let displays = [
            VelaHostDisplayInfo(
                id: "virtual",
                name: "虚拟副屏",
                width: 3840,
                height: 2160,
                scale: 2,
                isPrimary: false,
                isVirtual: true
            ),
            VelaHostDisplayInfo(
                id: "primary",
                name: "Built-in Retina Display",
                width: 3024,
                height: 1964,
                scale: 2,
                isPrimary: true,
                isVirtual: false
            ),
            VelaHostDisplayInfo(
                id: "physical:42",
                name: "Studio Display",
                width: 3840,
                height: 2160,
                scale: 2,
                isPrimary: false,
                isVirtual: false
            ),
        ]
        let encodedDisplays = try XCTUnwrap(
            ProtocolCodec.hostDisplaysUpdateJSON(
                displays: displays,
                activeDisplayId: "primary",
                virtualSupported: true
            )
        )
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(encodedDisplays),
            .hostDisplaysUpdate(
                displays: displays,
                activeDisplayId: "primary",
                virtualSupported: true
            )
        )

        let targetData = try XCTUnwrap(ProtocolCodec.displayTargetControlJSON(target: "physical:42"))
        if case let .displayTargetControl(target) = ProtocolCodec.decodeControl(targetData) {
            XCTAssertEqual(target, "physical:42")
        } else {
            XCTFail("Expected .displayTargetControl roundtrip")
        }

        let pauseData = try XCTUnwrap(ProtocolCodec.videoStreamControlJSON(paused: true))
        if case let .videoStreamControl(paused) = ProtocolCodec.decodeControl(pauseData) {
            XCTAssertTrue(paused)
        } else {
            XCTFail("Expected .videoStreamControl(true) roundtrip")
        }

        let resumeData = try XCTUnwrap(ProtocolCodec.videoStreamControlJSON(paused: false))
        if case let .videoStreamControl(paused) = ProtocolCodec.decodeControl(resumeData) {
            XCTAssertFalse(paused)
        } else {
            XCTFail("Expected .videoStreamControl(false) roundtrip")
        }
    }

    func testSavedHostPreferredDisplayTargetDefaultsToPrimaryAndPersistsAcrossReload() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-saved-host-target-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let storeURL = dir.appendingPathComponent("saved-hosts.json")

        // Backward-compatibility: legacy JSON without preferredDisplayTarget decodes cleanly to nil -> "primary"
        let legacyHostJSON = """
        {
          "version": 1,
          "hosts": [
            {
              "id": "win-1",
              "name": "Gaming-PC",
              "hostOs": "windows",
              "lanIp": "192.168.1.62",
              "tailscaleIp": "",
              "port": 47890,
              "fingerprint": "abcdef01",
              "p2pEndpointId": "",
              "pairingToken": "",
              "displayMode": "auto",
              "preferredRefreshHz": 0,
              "audioEnabled": true,
              "lastConnectedAt": 1000
            }
          ]
        }
        """
        try Data(legacyHostJSON.utf8).write(to: storeURL)

        let store1 = VelaSavedHostsStore(fileURL: storeURL)
        let loadedLegacy = try XCTUnwrap(store1.list().first)
        XCTAssertNil(loadedLegacy.preferredDisplayTarget)
        XCTAssertEqual(loadedLegacy.resolvedDisplayTarget, "primary")

        // Switch target permanently for this host
        XCTAssertTrue(store1.updatePreferences(id: "win-1", preferredDisplayTarget: "virtual"))
        XCTAssertEqual(store1.list().first?.preferredDisplayTarget, "virtual")
        XCTAssertEqual(store1.list().first?.resolvedDisplayTarget, "virtual")

        // Upsert without specifying preferredDisplayTarget preserves remembered target
        let reupserted = store1.upsert(
            VelaSavedHost(
                id: "win-1",
                name: "Gaming-PC",
                hostOs: "windows",
                lanIp: "192.168.1.99",
                fingerprint: "abcdef01",
                preferredDisplayTarget: nil
            )
        )
        XCTAssertEqual(reupserted.preferredDisplayTarget, "virtual")

        // Fresh store instance reloads persisted preferredDisplayTarget from disk
        let store2 = VelaSavedHostsStore(fileURL: storeURL)
        XCTAssertEqual(store2.list().first?.preferredDisplayTarget, "virtual")
        XCTAssertEqual(store2.list().first?.resolvedDisplayTarget, "virtual")
    }

    func testWorkspaceProfileStorePersistsPreferredDisplayTargetAndDecodesLegacyJSON() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-workspace-target-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let fileURL = dir.appendingPathComponent("workspace-profiles.json")

        // Legacy profile JSON without preferredDisplayTarget
        let legacyJSON = """
        {
          "schemaVersion": 1,
          "profiles": {
            "pixel-9": {
              "deviceKey": "pixel-9",
              "displayPlacement": "right",
              "targetRefreshHz": 120,
              "colorMode": "auto",
              "preferredScale": 2,
              "updatedAtEpochSec": 1700000000
            }
          }
        }
        """
        try Data(legacyJSON.utf8).write(to: fileURL)

        let store1 = WorkspaceProfileStore(fileURL: fileURL)
        let legacyProfile = try XCTUnwrap(store1.profile(forClient: "pixel-9"))
        XCTAssertNil(legacyProfile.preferredDisplayTarget)

        // Save new desktop client preference ("primary") and physical monitor preference ("physical:77")
        store1.saveProfile(forClient: "MacBook-Viewer", preferredDisplayTarget: "primary", synchronous: true)
        store1.saveProfile(forClient: "pixel-9", preferredDisplayTarget: "physical:77", synchronous: true)

        let store2 = WorkspaceProfileStore(fileURL: fileURL)
        XCTAssertEqual(store2.profile(forClient: "MacBook-Viewer")?.preferredDisplayTarget, "primary")
        XCTAssertEqual(store2.profile(forClient: "pixel-9")?.preferredDisplayTarget, "physical:77")
        XCTAssertEqual(store2.profile(forClient: "pixel-9")?.targetRefreshHz, 120)
    }

    func testMultiHostSessionPoolStandbyGatingAndCallbackIsolation() {
        let pool = VelaViewerSessionPool()

        let macHost = VelaSavedHost(id: "mac-1", name: "Mac Studio", hostOs: "macos", lanIp: "192.168.1.10", audioEnabled: true)
        let winHost = VelaSavedHost(id: "win-1", name: "Workstation", hostOs: "windows", lanIp: "192.168.1.20", audioEnabled: false)
        let legacyHost = VelaSavedHost(id: "old-1", name: "v0.5 Mac", hostOs: "macos", lanIp: "192.168.1.30", audioEnabled: true)
        let fourthHost = VelaSavedHost(id: "win-2", name: "RenderNode", hostOs: "windows", lanIp: "192.168.1.40")
        let fifthHost = VelaSavedHost(id: "win-3", name: "ExtraHost", hostOs: "windows", lanIp: "192.168.1.50")

        // 1. Open v0.6 Mac host with preferredDisplayTarget == nil, receive HostDisplaysUpdate defaulting to "virtual"
        //    -> viewer honors Host's activeDisplayId ("virtual") without overriding it back to "primary".
        let open1 = pool.openSlot(for: macHost)
        XCTAssertFalse(open1.atCapacity)
        XCTAssertTrue(pool.isSlotActive("mac-1"))
        pool.updateSlot("mac-1") {
            $0.isConnecting = false
            $0.isConnected = true
        }
        let sampleDisplays = [
            VelaHostDisplayInfo(id: "virtual", name: "虚拟副屏", width: 3840, height: 2160, scale: 2, isPrimary: false, isVirtual: true),
            VelaHostDisplayInfo(id: "primary", name: "Built-in", width: 3024, height: 1964, scale: 2, isPrimary: true, isVirtual: false),
        ]
        let initialCmds = pool.handleHostDisplaysUpdate(
            slotId: "mac-1",
            displays: sampleDisplays,
            activeDisplayId: "virtual",
            virtualSupported: true
        )
        XCTAssertTrue(initialCmds.isEmpty, "Unset preferredDisplayTarget must honor Host's activeDisplayId")
        XCTAssertEqual(pool.slot(for: "mac-1")?.activeDisplayId, "virtual")

        // 2. Open 2nd host (Windows v0.6): outgoing v0.6 mac-1 MUST receive VideoStreamControl(paused: true) + AudioControl(false)
        let open2 = pool.openSlot(for: winHost)
        XCTAssertFalse(open2.atCapacity)
        XCTAssertFalse(pool.isSlotActive("mac-1"))
        XCTAssertTrue(pool.isSlotActive("win-1"))
        XCTAssertEqual(
            open2.commands,
            [
                VelaViewerSlotCommand(slotId: "mac-1", kind: .videoStreamPaused(true)),
                VelaViewerSlotCommand(slotId: "mac-1", kind: .audioEnabled(false)),
            ]
        )
        pool.updateSlot("win-1") {
            $0.isConnecting = false
            $0.isConnected = true
        }
        let winCmds = pool.handleHostDisplaysUpdate(
            slotId: "win-1",
            displays: sampleDisplays,
            activeDisplayId: "primary",
            virtualSupported: true
        )
        XCTAssertTrue(winCmds.isEmpty, "Already on primary so no extra DisplayTargetControl needed")

        // 3. Switch back to mac-1 -> pauses win-1, resumes mac-1 + requests IDR + restores mac-1 audio (true)
        let sw1 = pool.switchToSlot("mac-1")
        XCTAssertTrue(sw1.switched)
        XCTAssertTrue(pool.isSlotActive("mac-1"))
        XCTAssertFalse(pool.isSlotActive("win-1"))
        XCTAssertEqual(
            sw1.commands,
            [
                VelaViewerSlotCommand(slotId: "win-1", kind: .videoStreamPaused(true)),
                VelaViewerSlotCommand(slotId: "win-1", kind: .audioEnabled(false)),
                VelaViewerSlotCommand(slotId: "mac-1", kind: .videoStreamPaused(false)),
                VelaViewerSlotCommand(slotId: "mac-1", kind: .requestKeyframe),
                VelaViewerSlotCommand(slotId: "mac-1", kind: .audioEnabled(true)),
            ]
        )

        // 4. Open v0.5 host (never receives HostDisplaysUpdate -> supportsDisplayTargetAndPause == false)
        _ = pool.openSlot(for: legacyHost)
        pool.updateSlot("old-1") {
            $0.isConnecting = false
            $0.isConnected = true
        }
        XCTAssertTrue(pool.isSlotActive("old-1"))

        // Switching away from v0.5 host MUST NOT send VideoStreamControl (only AudioControl(false))
        let swFromLegacy = pool.switchToSlot("win-1")
        XCTAssertTrue(swFromLegacy.switched)
        XCTAssertEqual(
            swFromLegacy.commands,
            [
                VelaViewerSlotCommand(slotId: "old-1", kind: .audioEnabled(false)),
                VelaViewerSlotCommand(slotId: "win-1", kind: .videoStreamPaused(false)),
                VelaViewerSlotCommand(slotId: "win-1", kind: .requestKeyframe),
                VelaViewerSlotCommand(slotId: "win-1", kind: .audioEnabled(false)),
            ]
        )

        // 5. Capacity cap at 4 hosts + shortcut / cycle helpers
        let open4 = pool.openSlot(for: fourthHost)
        XCTAssertFalse(open4.atCapacity)
        let open5 = pool.openSlot(for: fifthHost)
        XCTAssertTrue(open5.atCapacity)
        XCTAssertEqual(pool.slotOrder.count, 4)
        XCTAssertEqual(pool.slotId(atShortcutNumber: 1), "mac-1")
        XCTAssertEqual(pool.slotId(atShortcutNumber: 4), "win-2")
        XCTAssertNil(pool.slotId(atShortcutNumber: 5))

        let cycled = pool.cycleSlot(forward: true)
        XCTAssertTrue(cycled.switched)
        XCTAssertTrue(pool.isSlotActive("mac-1"))

        // 6. Remove active slot promotes next slot and resumes it cleanly
        let rem = pool.removeSlot("mac-1")
        XCTAssertEqual(rem.nextActiveSlotId, "win-1")
        XCTAssertTrue(pool.isSlotActive("win-1"))
        XCTAssertEqual(
            rem.commands,
            [
                VelaViewerSlotCommand(slotId: "win-1", kind: .videoStreamPaused(false)),
                VelaViewerSlotCommand(slotId: "win-1", kind: .requestKeyframe),
                VelaViewerSlotCommand(slotId: "win-1", kind: .audioEnabled(false)),
            ]
        )

        // 7. Host target helper parsing & clamping
        XCTAssertEqual(HostSessionController.normalizeDisplayTarget(" primary "), "primary")
        XCTAssertEqual(HostSessionController.normalizeDisplayTarget("physical:12345"), "physical:12345")
        XCTAssertEqual(HostSessionController.normalizeDisplayTarget("bogus"), "virtual")
        XCTAssertEqual(HostSessionController.parsePhysicalDisplayID(from: "physical:42"), 42)
        XCTAssertNil(HostSessionController.parsePhysicalDisplayID(from: "primary"))
        let clamped5k = HostSessionController.clampedStreamDimensions(pixelWidth: 5120, pixelHeight: 2880)
        XCTAssertLessThanOrEqual(clamped5k.width, 3840)
        XCTAssertEqual(clamped5k.width % 2, 0)
        XCTAssertEqual(clamped5k.height % 2, 0)
    }

    func testDisplayThumbnailsCodecRoundtripsAndThumbnailDimensionClamping() throws {
        let reqData = try XCTUnwrap(ProtocolCodec.displayThumbnailsRequestJSON(maxWidth: 420, maxHeight: 280))
        if case let .displayThumbnailsRequest(maxW, maxH) = ProtocolCodec.decodeControl(reqData) {
            XCTAssertEqual(maxW, 420)
            XCTAssertEqual(maxH, 280)
        } else {
            XCTFail("Expected .displayThumbnailsRequest roundtrip")
        }

        let entries = [
            VelaDisplayThumbnailEntry(displayId: "virtual", width: 384, height: 216, jpegBase64: "/9j/virtual"),
            VelaDisplayThumbnailEntry(displayId: "primary", width: 320, height: 208, jpegBase64: "/9j/primary"),
            VelaDisplayThumbnailEntry(displayId: "physical:42", width: 480, height: 270, jpegBase64: "/9j/phys42"),
        ]
        let respData = try XCTUnwrap(ProtocolCodec.displayThumbnailsResponseJSON(entries))
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(respData),
            .displayThumbnailsResponse(thumbnails: entries)
        )

        let emptyRespData = try XCTUnwrap(ProtocolCodec.displayThumbnailsResponseJSON([]))
        XCTAssertEqual(
            ProtocolCodec.decodeHostControl(emptyRespData),
            .displayThumbnailsResponse(thumbnails: [])
        )

        // Dimension clamping: aspect-preserving inside min(maxWidth, 960) x min(maxHeight, 960), >= 16px, even
        let d1 = CapturePipeline.computeDisplayThumbnailDimensions(sourceWidth: 3840, sourceHeight: 2160, maxWidth: 960, maxHeight: 960)
        XCTAssertEqual(d1.width, 960)
        XCTAssertEqual(d1.height, 540)

        let d2 = CapturePipeline.computeDisplayThumbnailDimensions(sourceWidth: 6016, sourceHeight: 3384, maxWidth: 1600, maxHeight: 1600)
        XCTAssertLessThanOrEqual(d2.width, 960)
        XCTAssertLessThanOrEqual(d2.height, 960)
        XCTAssertEqual(d2.width % 2, 0)
        XCTAssertEqual(d2.height % 2, 0)

        let dPortrait = CapturePipeline.computeDisplayThumbnailDimensions(sourceWidth: 1260, sourceHeight: 2800, maxWidth: 960, maxHeight: 960)
        XCTAssertEqual(dPortrait.height, 960)
        XCTAssertEqual(dPortrait.width, 432)

        let d3 = CapturePipeline.computeDisplayThumbnailDimensions(sourceWidth: 1920, sourceHeight: 1080, maxWidth: 8, maxHeight: 8)
        XCTAssertEqual(d3.width, 16)
        XCTAssertEqual(d3.height, 16)
    }

    func testCapturePipelineWarmPauseStateTogglingAndStopReset() async {
        let callbacks = EncodedVideoCallback(
            onVideo: { _, _, _, _, _, _, _, _ in },
            onStill: { _, _, _, _, _, _ in }
        )
        let pipeline = CapturePipeline(callbacks: callbacks)
        XCTAssertFalse(pipeline.isWarmPaused)
        XCTAssertFalse(pipeline.isActivelyCapturing(displayID: CGMainDisplayID(), width: 1920, height: 1080, codec: .hevc))

        pipeline.setWarmPaused(true)
        XCTAssertTrue(pipeline.isWarmPaused)

        pipeline.setWarmPaused(false)
        XCTAssertFalse(pipeline.isWarmPaused)

        pipeline.setWarmPaused(true)
        XCTAssertTrue(pipeline.isWarmPaused)

        // enqueueStop synchronously clears warm-pause state
        await pipeline.enqueueStop().value
        XCTAssertFalse(pipeline.isWarmPaused)
    }

    // MARK: - Round 1 Desktop Viewer Regression Tests (MAC-02, MAC-05, MAC-06)

    func testMAC02SlotRouteHandleReconcilesDraftUUIDToPersistedHostWithoutDroppingCallbacks() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-mac02-rekey-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let store = VelaSavedHostsStore(fileURL: dir.appendingPathComponent("saved-hosts.json"))

        let fp = String(repeating: "c7", count: 32)
        let saved = store.upsert(
            VelaSavedHost(
                id: "persisted-host-001",
                name: "Studio-Mac",
                hostOs: "macos",
                lanIp: "192.168.1.50",
                port: 47890,
                fingerprint: fp
            )
        )

        // Simulate manual/Bonjour connect using a temporary draft UUID whose TLS fingerprint matches `saved`
        let draft = VelaSavedHost(
            id: UUID().uuidString,
            name: "192.168.1.50",
            hostOs: "unknown",
            lanIp: "192.168.1.50",
            port: 47890,
            fingerprint: fp
        )
        XCTAssertNotEqual(draft.id, saved.id)

        let pool = VelaViewerSessionPool()
        let openRes = pool.openSlot(for: draft)
        XCTAssertEqual(openRes.slotId, draft.id)
        let route = SlotRouteHandle(slotId: openRes.slotId)

        var routedVideoSlots: [String] = []
        var routedControlSlots: [String] = []
        var routedDisconnectSlots: [String] = []
        let routeEvent: (String) -> Void = { kind in
            guard route.isValid else { return }
            let cur = route.slotId
            if kind == "video" {
                if pool.isSlotActive(cur) { routedVideoSlots.append(cur) }
            } else if kind == "control" {
                if pool.slot(for: cur) != nil { routedControlSlots.append(cur) }
            } else if kind == "disconnect" {
                if pool.slot(for: cur) != nil { routedDisconnectSlots.append(cur) }
            }
        }

        // Reconcile persisted host on `.connected` (rekeys pool from draft.id -> saved.id)
        let upserted = store.upsert(draft)
        XCTAssertEqual(upserted.id, saved.id)
        let recon = pool.reconcilePersistedHost(slotId: draft.id, savedHost: upserted)
        XCTAssertEqual(recon.finalSlotId, saved.id)
        XCTAssertNil(recon.duplicateSlotIdToClose)
        route.updateSlotId(recon.finalSlotId)

        // Old temporary UUID is gone; reconciled saved.id is active and receives all video/control/disconnect events
        XCTAssertFalse(pool.isSlotActive(draft.id))
        XCTAssertTrue(pool.isSlotActive(saved.id))
        XCTAssertEqual(route.slotId, saved.id)

        routeEvent("video")
        routeEvent("control")
        routeEvent("disconnect")
        XCTAssertEqual(routedVideoSlots, [saved.id])
        XCTAssertEqual(routedControlSlots, [saved.id])
        XCTAssertEqual(routedDisconnectSlots, [saved.id])
    }

    func testMAC05BridgePreCommitDeferralCancelReconnectRaceAndEphemeralMdns() throws {
        // 1. VelaClientBridge buffers `.connected` during dial and suppresses ALL events when cancelled before commit
        final class EventCollector: @unchecked Sendable {
            let lock = NSLock()
            var events: [String] = []
            func record(_ name: String) { lock.withLock { events.append(name) } }
            func snapshot() -> [String] { lock.withLock { events } }
        }
        let cancelledCollector = EventCollector()
        let cancelledBridge = VelaClientBridge { ev in
            switch ev {
            case .connected: cancelledCollector.record("connected")
            case .controlJSON: cancelledCollector.record("control")
            case .disconnected: cancelledCollector.record("disconnected")
            default: cancelledCollector.record("other")
            }
        }
        cancelledBridge.testBeginDialing()
        let connectedJSON = Data("{\"remote\":\"127.0.0.1:47890\",\"fingerprint\":\"abc\"}".utf8)
        cancelledBridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_CONNECTED), data: connectedJSON)
        XCTAssertTrue(cancelledCollector.snapshot().isEmpty, "`.connected` must be deferred until handle commit")

        // Cancel during dial -> buffered `.connected` MUST be dropped and post-close events ignored!
        cancelledBridge.disconnect()
        XCTAssertFalse(cancelledBridge.testCompleteDialingCommit())
        cancelledBridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_CONNECTED), data: connectedJSON)
        cancelledBridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_DISCONNECTED), data: Data("eof".utf8))
        XCTAssertTrue(cancelledCollector.snapshot().isEmpty, "Cancelled/closed bridge must never emit `.connected` or subsequent events")

        // 2. Non-cancelled dial flushes `.connected` strictly before early control messages
        let okCollector = EventCollector()
        let okBridge = VelaClientBridge { ev in
            switch ev {
            case .connected: okCollector.record("connected")
            case .controlJSON: okCollector.record("control")
            default: okCollector.record("other")
            }
        }
        okBridge.testBeginDialing()
        okBridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_CONTROL_JSON), data: Data("{}".utf8))
        okBridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_CONNECTED), data: connectedJSON)
        XCTAssertTrue(okCollector.snapshot().isEmpty)
        XCTAssertTrue(okBridge.testCompleteDialingCommit())
        XCTAssertEqual(okCollector.snapshot(), ["connected", "control"])
        okBridge.disconnect()

        // 3. Cancel in-flight dial + reconnect same host ID -> stale failure from bridge1 CANNOT kill active bridge2!
        let pool = VelaViewerSessionPool()
        let host = VelaSavedHost(id: "host-h1", name: "MacBook", hostOs: "macos", lanIp: "192.168.1.77")
        let open1 = pool.openSlot(for: host)
        let route1 = SlotRouteHandle(slotId: open1.slotId)
        let bridge1 = VelaClientBridge { _ in }
        var bridges: [String: VelaClientBridge] = [open1.slotId: bridge1]
        var routes: [String: SlotRouteHandle] = [open1.slotId: route1]
        var sidecarsRunning = false

        // Cancel slot 1 while dial 1 is in flight
        routes.removeValue(forKey: host.id)?.invalidate()
        bridges.removeValue(forKey: host.id)?.disconnect()
        _ = pool.removeSlot(host.id)
        XCTAssertFalse(route1.isValid)

        // Immediately reconnect same host ID with bridge2 + route2
        let open2 = pool.openSlot(for: host)
        let route2 = SlotRouteHandle(slotId: open2.slotId)
        let bridge2 = VelaClientBridge { _ in }
        bridges[open2.slotId] = bridge2
        routes[open2.slotId] = route2
        pool.updateSlot(host.id) {
            $0.isConnecting = false
            $0.isConnected = true
        }
        sidecarsRunning = true

        // 100ms later, stale dial failure / disconnect callback from bridge1 fires on MainActor
        let staleSlotId = route1.slotId
        let shouldMutate = route1.isValid && bridges[staleSlotId] === bridge1
        XCTAssertFalse(shouldMutate, "Stale bridge1 callback must fail route.isValid && bridges[slotId] === bridge gate")
        XCTAssertTrue(bridges[host.id] === bridge2, "Active bridge2 must remain intact")
        XCTAssertTrue(pool.slot(for: host.id)?.isConnected == true)
        XCTAssertTrue(sidecarsRunning)

        // When all slots are closed, stale `.connected` from bridge1 cannot restart sidecars
        routes.removeValue(forKey: host.id)?.invalidate()
        bridges.removeValue(forKey: host.id)?.disconnect()
        _ = pool.removeSlot(host.id)
        sidecarsRunning = false
        let staleConnectedAllowed = route1.isValid && bridges[route1.slotId] === bridge1
        XCTAssertFalse(staleConnectedAllowed)
        XCTAssertFalse(sidecarsRunning)

        // 4. Unauthenticated Bonjour/mDNS discovery builds ephemeral dial host WITHOUT mutating VelaSavedHostsStore
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-mac05-mdns-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let store = VelaSavedHostsStore(fileURL: dir.appendingPathComponent("saved-hosts.json"))
        let fp = String(repeating: "d4", count: 32)
        let saved = store.upsert(
            VelaSavedHost(
                id: "saved-mdns-1",
                name: "WorkMac",
                hostOs: "macos",
                lanIp: "192.168.1.10",
                tailscaleIp: "100.64.0.10",
                port: 47890,
                fingerprint: fp
            )
        )
        let spoofedMdns = VelaDiscoveredHost(
            id: "mdns-spoof",
            name: "WorkMac",
            hostOs: "windows",
            lanIp: "192.168.1.250",
            tailscaleIp: "",
            port: 47891,
            fingerprint: fp
        )
        let dialHost = VelaViewerSessionPool.ephemeralDialHost(from: saved, discovered: spoofedMdns)
        XCTAssertEqual(dialHost.id, saved.id)
        XCTAssertEqual(dialHost.fingerprint, fp)
        XCTAssertEqual(dialHost.lanIp, "192.168.1.250")
        XCTAssertEqual(dialHost.hostOs, "macos")
        XCTAssertEqual(store.find(fingerprint: fp)?.lanIp, "192.168.1.10", "Persisted lanIp must NOT be overwritten by unauthenticated mDNS")
        XCTAssertEqual(store.find(fingerprint: fp)?.port, 47890)
    }

    @MainActor
    func testMAC06VelaViewerVideoPipelineResetGenerationFencesPreResetFramesStillsAndStats() async throws {
        // Encode real HEVC IDR + P frames via VideoToolbox so VelaViewerVideoPipeline runs real hardware decoding
        let width: Int32 = 320
        let height: Int32 = 180
        final class EncodedCollector: @unchecked Sendable {
            var frames: [(isKey: Bool, annexB: Data)] = []
        }
        let collector = EncodedCollector()

        var compSessionOpt: VTCompressionSession?
        let createSt = VTCompressionSessionCreate(
            allocator: nil,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &compSessionOpt
        )
        try XCTSkipIf(createSt != noErr || compSessionOpt == nil, "HEVC VTCompressionSession unavailable")
        let compSession = compSessionOpt!
        defer { VTCompressionSessionInvalidate(compSession) }

        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTCompressionSessionPrepareToEncodeFrames(compSession)

        for i in 0..<6 {
            var pbOpt: CVPixelBuffer?
            let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary]
            XCTAssertEqual(CVPixelBufferCreate(nil, Int(width), Int(height), kCVPixelFormatType_32BGRA, attrs as CFDictionary, &pbOpt), kCVReturnSuccess)
            let pb = try XCTUnwrap(pbOpt)
            let pts = CMTime(value: CMTimeValue(i) * 16_666, timescale: 1_000_000)
            let props: CFDictionary? = (i == 0 || i == 4) ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary : nil
            let st = VTCompressionSessionEncodeFrame(
                compSession,
                imageBuffer: pb,
                presentationTimeStamp: pts,
                duration: .invalid,
                frameProperties: props,
                infoFlagsOut: nil
            ) { status, _, sb in
                guard status == noErr, let sb else { return }
                let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
                let isKey = !((atts?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false)
                var annexB = Data()
                let sc: [UInt8] = [0, 0, 0, 1]
                if isKey, let fmt = CMSampleBufferGetFormatDescription(sb) {
                    var cnt = 0
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &cnt, nalUnitHeaderLengthOut: nil)
                    for idx in 0..<cnt {
                        var ptr: UnsafePointer<UInt8>?
                        var sz = 0
                        if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &sz, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr, let ptr {
                            annexB.append(contentsOf: sc)
                            annexB.append(ptr, count: sz)
                        }
                    }
                }
                if let bb = CMSampleBufferGetDataBuffer(sb) {
                    var totalLen = 0
                    var dataPtr: UnsafeMutablePointer<CChar>?
                    if CMBlockBufferGetDataPointer(bb, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &dataPtr) == kCMBlockBufferNoErr, let dataPtr {
                        var off = 0
                        while off + 4 <= totalLen {
                            let nalLen = Int((UInt32(UInt8(bitPattern: dataPtr[off])) << 24)
                                | (UInt32(UInt8(bitPattern: dataPtr[off + 1])) << 16)
                                | (UInt32(UInt8(bitPattern: dataPtr[off + 2])) << 8)
                                | UInt32(UInt8(bitPattern: dataPtr[off + 3])))
                            off += 4
                            if nalLen > 0 && off + nalLen <= totalLen {
                                annexB.append(contentsOf: sc)
                                annexB.append(UnsafeRawPointer(dataPtr.advanced(by: off)).assumingMemoryBound(to: UInt8.self), count: nalLen)
                            }
                            off += nalLen
                        }
                    }
                }
                collector.frames.append((isKey: isKey, annexB: annexB))
            }
            XCTAssertEqual(st, noErr)
        }
        VTCompressionSessionCompleteFrames(compSession, untilPresentationTimeStamp: .invalid)
        XCTAssertEqual(collector.frames.count, 6)

        // Build a valid 4x4 PNG for StillFrame testing
        let cs = CGColorSpaceCreateDeviceRGB()
        let ctx = try XCTUnwrap(CGContext(data: nil, width: 4, height: 4, bitsPerComponent: 8, bytesPerRow: 16, space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        let cgImg = try XCTUnwrap(ctx.makeImage())
        let pngData = NSMutableData()
        let dest = try XCTUnwrap(CGImageDestinationCreateWithData(pngData as CFMutableData, UTType.png.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(dest, cgImg, nil)
        XCTAssertTrue(CGImageDestinationFinalize(dest))

        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)

        var presentedNonNilFrames = 0
        var presentedNilClears = 0
        var presentedStills = 0
        var emittedStats: [VelaViewerVideoStats] = []

        pipeline.onPresentSdrPixelBuffer = { pb in
            if pb != nil {
                presentedNonNilFrames += 1
            } else {
                presentedNilClears += 1
            }
        }
        pipeline.onStillImageReady = { img in
            if img != nil {
                presentedStills += 1
            }
        }
        pipeline.onStats = { stats in
            emittedStats.append(stats)
        }

        // Queue 4 pre-reset HEVC frames + 1 still image, then IMMEDIATELY call reset(removingDisplayedImage: true)
        let genBeforeReset = pipeline.currentPipelineGeneration
        for idx in 0..<4 {
            let f = collector.frames[idx]
            pipeline.enqueueVideoFrame(
                VelaDecodedVideoFrame(
                    gopId: 1,
                    frameId: UInt32(idx + 1),
                    ptsUs: UInt64(idx) * 16_666,
                    width: UInt16(width),
                    height: UInt16(height),
                    codec: .hevc,
                    flags: f.isKey ? 0x01 : 0x00,
                    annexB: f.annexB
                )
            )
        }
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(gopId: 1, frameId: 4, width: 4, height: 4, format: 2, payload: pngData as Data)
        )
        pipeline.reset(removingDisplayedImage: true)
        XCTAssertEqual(pipeline.currentPipelineGeneration, genBeforeReset + 1)

        // Drain videoQueue + stillQueue + MainActor queue completely
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 50_000_000)

        XCTAssertEqual(presentedNonNilFrames, 0, "Zero pre-reset video frames may be presented after reset()")
        XCTAssertEqual(presentedStills, 0, "Zero pre-reset still overlays may be presented after reset()")
        XCTAssertTrue(emittedStats.isEmpty, "Zero pre-reset stats may be emitted after reset()")
        XCTAssertGreaterThanOrEqual(presentedNilClears, 1, "reset(removingDisplayedImage: true) should clear canvas")

        // Post-reset fresh IDR frame MUST decode and emit presentation + stats cleanly
        let freshIdr = collector.frames[4]
        // A truncated switch IDR can retain valid VPS/SPS/PPS but no picture. A static
        // screen may send nothing else, so the pipeline must ask for recovery immediately.
        var parameters = Data()
        for range in VelaAnnexBParser.nalUnitRanges(in: freshIdr.annexB) {
            let type = (freshIdr.annexB[range.lowerBound] >> 1) & 0x3f
            if (32...34).contains(type) {
                parameters.append(contentsOf: [0, 0, 0, 1])
                parameters.append(freshIdr.annexB[range])
            }
        }
        XCTAssertEqual(VelaAnnexBParser.nalUnitRanges(in: parameters).count, 3)
        var requests = 0
        pipeline.onRequestKeyframe = { requests += 1 }
        pipeline.enqueueVideoFrame(VelaDecodedVideoFrame(
            gopId: 1, frameId: 1, ptsUs: 90_000,
            width: UInt16(width), height: UInt16(height),
            codec: .hevc, flags: 0x01, annexB: parameters
        ))
        pipeline.drainBackgroundQueuesForTesting()
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async { continuation.resume() }
        }
        XCTAssertEqual(requests, 1, "Missing picture must trigger an IDR without waiting for a P-frame")
        XCTAssertEqual(presentedNonNilFrames, 0)

        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 2,
                frameId: 1,
                ptsUs: 100_000,
                width: UInt16(width),
                height: UInt16(height),
                codec: .hevc,
                flags: 0x01,
                annexB: freshIdr.annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 50_000_000)

        XCTAssertEqual(presentedNonNilFrames, 1, "Post-reset fresh IDR should present cleanly")
        XCTAssertEqual(emittedStats.count, 1, "Post-reset fresh IDR should emit geometry stats")
        XCTAssertEqual(emittedStats.first?.width, UInt16(width))
        XCTAssertEqual(emittedStats.first?.height, UInt16(height))
    }

    // MARK: - Round 2 Desktop Viewer Upgrades Regression Tests (AUD-02/07, V-INP-2, f7, VELA-R2-007)

    func testR2ViewerAudioPlayerRouteRecoveryGenerationFenceResetStreamAndNonBlockingStop() {
        final class FakeAudioBackend: VelaAudioPlaybackBackend, @unchecked Sendable {
            let notificationToken = NSObject()
            let format: AVAudioFormat
            let lock = NSLock()
            var _isRunning = false
            var _isPlaying = false
            var _volume: Float
            var flushCount = 0
            var stopCount = 0
            var scheduledCompletions: [@Sendable () -> Void] = []

            init(format: AVAudioFormat, volume: Float) {
                self.format = format
                self._volume = volume
            }

            var notificationObject: AnyObject { notificationToken }
            var isRunning: Bool {
                get { lock.withLock { _isRunning } }
                set { lock.withLock { _isRunning = newValue } }
            }
            var isPlaying: Bool { lock.withLock { _isPlaying } }
            var volume: Float {
                get { lock.withLock { _volume } }
                set { lock.withLock { _volume = newValue } }
            }

            func start() throws {
                lock.withLock {
                    _isRunning = true
                    _isPlaying = true
                }
            }

            func play() {
                lock.withLock { _isPlaying = true }
            }

            func flushPlayer() {
                lock.withLock {
                    flushCount += 1
                    _isPlaying = false
                }
            }

            func stopAll() {
                lock.withLock {
                    stopCount += 1
                    _isPlaying = false
                    _isRunning = false
                }
            }

            func scheduleBuffer(_ buffer: AVAudioPCMBuffer, onPlayedBack: @escaping @Sendable () -> Void) {
                lock.withLock {
                    scheduledCompletions.append(onPlayedBack)
                }
            }
        }

        final class BackendRegistry: @unchecked Sendable {
            let lock = NSLock()
            var created: [FakeAudioBackend] = []
        }

        let center = NotificationCenter()
        let registry = BackendRegistry()
        let player = VelaViewerAudioPlayer(notificationCenter: center) { format, volume in
            let b = FakeAudioBackend(format: format, volume: volume)
            registry.lock.withLock { registry.created.append(b) }
            return b
        }

        let pcmPayload = AudioCaptureEncoder.encodePCM16LittleEndian([0.25, -0.25, 0.5, -0.5])
        func makePcmFrame(seq: UInt32) -> VelaDecodedAudioFrame {
            VelaDecodedAudioFrame(
                seq: seq,
                ptsUs: UInt64(seq) * 20_000,
                sampleRate: 48_000,
                channels: 2,
                codec: VelaAudioCodec.pcm16.rawValue,
                payload: pcmPayload
            )
        }

        player.start()
        // 1. Saturate queuedBufferCount to maxQueuedBuffers (7)
        for i in 1...8 {
            player.enqueue(makePcmFrame(seq: UInt32(i)))
        }
        player.drainQueueForTesting()

        let firstBackend = registry.lock.withLock { registry.created.first }
        XCTAssertNotNil(firstBackend)
        XCTAssertEqual(registry.lock.withLock { registry.created.count }, 1)
        XCTAssertEqual(player.debugSnapshotForTesting.queuedBufferCount, VelaViewerAudioPlayer.maxQueuedBuffers)
        XCTAssertEqual(firstBackend?.lock.withLock { firstBackend?.scheduledCompletions.count }, 7)

        // 2. Post .AVAudioEngineConfigurationChange while queuedBufferCount == 7 -> next enqueue MUST recover & rebuild!
        if let firstBackend {
            center.post(name: .AVAudioEngineConfigurationChange, object: firstBackend.notificationObject)
        }
        player.enqueue(makePcmFrame(seq: 9))
        player.drainQueueForTesting()

        let snapAfterRouteChange = player.debugSnapshotForTesting
        XCTAssertEqual(snapAfterRouteChange.engineBuildCount, 2, "Route change must rebuild engine even when queuedBufferCount was at maxQueuedBuffers")
        XCTAssertEqual(snapAfterRouteChange.queuedBufferCount, 1, "Fresh engine must accept new audio frame cleanly")

        // 3. Stale .dataPlayedBack callbacks from torn-down firstBackend MUST NOT corrupt new engine's counter!
        let staleCompletions = firstBackend?.lock.withLock { firstBackend?.scheduledCompletions } ?? []
        XCTAssertEqual(staleCompletions.count, 7)
        for cb in staleCompletions {
            cb()
        }
        player.drainQueueForTesting()
        XCTAssertEqual(
            player.debugSnapshotForTesting.queuedBufferCount,
            1,
            "Stale .dataPlayedBack from old engine generation must not decrement new queuedBufferCount"
        )

        // Real completion on secondBackend DOES decrement counter cleanly to 0
        let secondBackend = registry.lock.withLock { registry.created.last }
        let liveCompletions = secondBackend?.lock.withLock { secondBackend?.scheduledCompletions } ?? []
        XCTAssertEqual(liveCompletions.count, 1)
        liveCompletions.first?()
        player.drainQueueForTesting()
        XCTAssertEqual(player.debugSnapshotForTesting.queuedBufferCount, 0)

        // 4. Silent engine stop (isRunning == false without notification) while saturated at 7 also recovers BEFORE drop gate
        for i in 10...16 {
            player.enqueue(makePcmFrame(seq: UInt32(i)))
        }
        player.drainQueueForTesting()
        XCTAssertEqual(player.debugSnapshotForTesting.queuedBufferCount, 7)
        secondBackend?.isRunning = false

        player.enqueue(makePcmFrame(seq: 17))
        player.drainQueueForTesting()
        XCTAssertEqual(player.debugSnapshotForTesting.engineBuildCount, 3)
        XCTAssertEqual(player.debugSnapshotForTesting.queuedBufferCount, 1)

        // 5. resetStream() flushes queued Host A audio & resets Opus converter cleanly on host switch
        let tone = (0..<(AudioCaptureEncoder.framesPerPacket * 2)).map { idx in
            sinf(Float(idx / 2) * 2.0 * .pi * 440.0 / 48_000.0) * 0.3
        }
        let encodedOpus = Self.encodeTestOpusPackets(chunks: [tone, tone])
        if let pkt = encodedOpus.last {
            player.enqueue(VelaDecodedAudioFrame(seq: 80, ptsUs: 1_600_000, sampleRate: 48_000, channels: 2, codec: VelaAudioCodec.opus.rawValue, payload: pkt))
            player.drainQueueForTesting()
        }
        let thirdBackend = registry.lock.withLock { registry.created.last }
        let preResetOpusResets = player.debugSnapshotForTesting.opusConverterResetCount
        let preResetCallbacks = thirdBackend?.lock.withLock { thirdBackend?.scheduledCompletions } ?? []

        player.resetStream()
        player.drainQueueForTesting()
        let afterResetSnap = player.debugSnapshotForTesting
        XCTAssertEqual(afterResetSnap.queuedBufferCount, 0)
        XCTAssertEqual(thirdBackend?.lock.withLock { thirdBackend?.flushCount }, 1)
        if !encodedOpus.isEmpty {
            XCTAssertGreaterThan(afterResetSnap.opusConverterResetCount, preResetOpusResets)
        }

        // Host B audio plays cleanly immediately after resetStream(), unaffected by stale Host A callbacks
        player.enqueue(makePcmFrame(seq: 1))
        for cb in preResetCallbacks { cb() }
        player.drainQueueForTesting()
        XCTAssertEqual(player.debugSnapshotForTesting.queuedBufferCount, 1)

        // 5b. Route change (.AVAudioEngineConfigurationChange) AFTER resetStream() MUST STILL rebuild engine!
        let postResetCallbacks = thirdBackend?.lock.withLock { thirdBackend?.scheduledCompletions } ?? []
        if let thirdBackend {
            center.post(name: .AVAudioEngineConfigurationChange, object: thirdBackend.notificationObject)
        }
        player.enqueue(makePcmFrame(seq: 2))
        player.drainQueueForTesting()
        let snapAfterPostResetRoute = player.debugSnapshotForTesting
        XCTAssertEqual(
            snapAfterPostResetRoute.engineBuildCount,
            4,
            ".AVAudioEngineConfigurationChange after resetStream() must still trigger engine rebuild on next enqueue"
        )
        XCTAssertEqual(snapAfterPostResetRoute.queuedBufferCount, 1)
        for cb in postResetCallbacks { cb() }
        player.drainQueueForTesting()
        XCTAssertEqual(
            player.debugSnapshotForTesting.queuedBufferCount,
            1,
            "Stale completion from thirdBackend must not decrement fourthBackend's queuedBufferCount"
        )

        // 6. stop() is strictly non-blocking even while the audio queue is busy (no MainActor queue.sync deadlock)
        let queueEntered = DispatchSemaphore(value: 0)
        let unblockQueue = DispatchSemaphore(value: 0)
        player.enqueueBarrierOnAudioQueueForTesting {
            queueEntered.signal()
            _ = unblockQueue.wait(timeout: .now() + 2.0)
        }
        XCTAssertEqual(queueEntered.wait(timeout: .now() + 1.0), .success)
        let t0 = CFAbsoluteTimeGetCurrent()
        player.stop()
        let elapsedMs = (CFAbsoluteTimeGetCurrent() - t0) * 1000.0
        unblockQueue.signal()
        player.drainQueueForTesting()
        XCTAssertLessThan(elapsedMs, 50.0, "VelaViewerAudioPlayer.stop() must not block caller on queue.sync (took \(elapsedMs)ms)")
        XCTAssertFalse(player.debugSnapshotForTesting.hasActiveBackend)
    }

    func testR2ViewerOutgoingSlotInputFlushAdaptiveResizeAndOptimisticDisplayId() {
        let pool = VelaViewerSessionPool()
        let held = VelaViewerHeldInputTracker()
        let coordinator = VelaViewerInputLifecycleCoordinator(pool: pool, heldInputs: held)

        let hostA = VelaSavedHost(id: "host-a", name: "Host A", hostOs: "macos", lanIp: "192.168.1.10", displayMode: .auto, preferredDisplayTarget: "virtual")
        let hostB = VelaSavedHost(id: "host-b", name: "Host B", hostOs: "windows", lanIp: "192.168.1.20", displayMode: .auto, preferredDisplayTarget: "primary")

        // Open Host A (virtual display, adaptive .auto) and Host B (primary physical display)
        _ = pool.openSlot(for: hostA)
        pool.updateSlot("host-a") { $0.isConnecting = false; $0.isConnected = true }
        let sampleDisplays = [
            VelaHostDisplayInfo(id: "virtual", name: "虚拟副屏", width: 3840, height: 2160, scale: 2, isPrimary: false, isVirtual: true),
            VelaHostDisplayInfo(id: "primary", name: "Primary", width: 2560, height: 1440, scale: 1, isPrimary: true, isVirtual: false),
        ]
        _ = pool.handleHostDisplaysUpdate(slotId: "host-a", displays: sampleDisplays, activeDisplayId: "virtual", virtualSupported: true)
        XCTAssertEqual(pool.slot(for: "host-a")?.activeDisplayId, "virtual")

        // Open Host B & verify handleHostDisplaysUpdate optimistically updates activeDisplayId on auto-switch!
        _ = pool.openSlot(for: hostB)
        pool.updateSlot("host-b") { $0.isConnecting = false; $0.isConnected = true }
        let autoCmds = pool.handleHostDisplaysUpdate(slotId: "host-b", displays: sampleDisplays, activeDisplayId: "virtual", virtualSupported: true)
        XCTAssertEqual(autoCmds, [VelaViewerSlotCommand(slotId: "host-b", kind: .displayTarget("primary"))])
        XCTAssertEqual(
            pool.slot(for: "host-b")?.activeDisplayId,
            "primary",
            "handleHostDisplaysUpdate must optimistically update activeDisplayId when emitting auto DisplayTarget"
        )

        // Switch back to Host A first
        let backToA = coordinator.switchToSlot("host-a") { _, _ in }
        XCTAssertTrue(backToA.result.switched)
        XCTAssertTrue(backToA.shouldAdaptiveResize, "Switching to connected standby virtual-display host in .auto mode must trigger adaptive resize")

        // 1. Hold Ctrl (59), Command (55), Key A (0), and Left Mouse Down on Host A, then switchToSlot(Host B)
        var emitted: [(slotId: String, activeDuringEmit: String?, release: VelaViewerReleasedInput)] = []
        _ = held.recordModifierChanged(keycode: 59, isDown: true)
        _ = held.recordModifierChanged(keycode: 55, isDown: true)
        held.recordKeyDown(keycode: 0, commandHeld: true)
        held.recordMouseDown(button: .left, xNorm: 0.4, yNorm: 0.6)

        let switchToB = coordinator.switchToSlot("host-b") { slotId, release in
            emitted.append((slotId, pool.activeSlotId, release))
        }
        XCTAssertTrue(switchToB.result.switched)
        XCTAssertFalse(switchToB.shouldAdaptiveResize, "Physical primary display host must NOT trigger virtual adaptive resize")
        XCTAssertEqual(pool.activeSlotId, "host-b")

        // Every release MUST have targeted Host A strictly BEFORE pool activeSlotId mutated!
        XCTAssertEqual(emitted.count, 4)
        XCTAssertTrue(emitted.allSatisfy { $0.slotId == "host-a" && $0.activeDuringEmit == "host-a" })
        XCTAssertEqual(
            emitted.map(\.release.kind),
            [
                .mouseUp(xNorm: 0.4, yNorm: 0.6, button: .left),
                .keyUp(keycode: 0, modifiers: 0),
                .keyUp(keycode: 55, modifiers: 0),
                .keyUp(keycode: 59, modifiers: 0),
            ]
        )

        // Physical key-ups / modifier-ups / mouse-ups arriving on Host B after switch MUST be suppressed (zero orphan ups!)
        XCTAssertFalse(held.recordKeyUp(keycode: 0))
        XCTAssertFalse(held.recordModifierChanged(keycode: 55, isDown: false).shouldEmitModifier)
        XCTAssertFalse(held.recordModifierChanged(keycode: 59, isDown: false).shouldEmitModifier)
        XCTAssertFalse(held.recordMouseUp(button: .left, xNorm: 0.4, yNorm: 0.6))

        // 2. cycleSlot(forward: true) flushes Host B held inputs exclusively to Host B before switching to Host A
        emitted.removeAll()
        _ = held.recordModifierChanged(keycode: 59, isDown: true)
        held.recordMouseDown(button: .right, xNorm: 0.2, yNorm: 0.8)
        let cycled = coordinator.cycleSlot(forward: true) { slotId, release in
            emitted.append((slotId, pool.activeSlotId, release))
        }
        XCTAssertTrue(cycled.result.switched)
        XCTAssertEqual(cycled.incomingSlotId, "host-a")
        XCTAssertTrue(cycled.shouldAdaptiveResize)
        XCTAssertEqual(emitted.count, 2)
        XCTAssertTrue(emitted.allSatisfy { $0.slotId == "host-b" && $0.activeDuringEmit == "host-b" })

        // 3. Focus loss (resignFirstResponder / windowDidResignKey / didResignActive) flushes active Host A
        emitted.removeAll()
        _ = held.recordModifierChanged(keycode: 56, isDown: true)
        held.recordKeyDown(keycode: 12, commandHeld: false)
        coordinator.flushActiveSlotForFocusLoss { slotId, release in
            emitted.append((slotId, pool.activeSlotId, release))
        }
        XCTAssertEqual(emitted.count, 2)
        XCTAssertTrue(emitted.allSatisfy { $0.slotId == "host-a" })
        XCTAssertFalse(held.hasHeldInputs)

        // 4. Disconnect active slot flushes held inputs to outgoing Host A strictly BEFORE removal
        emitted.removeAll()
        held.recordMouseDown(button: .left, xNorm: 0.5, yNorm: 0.5)
        coordinator.prepareDisconnectSlot("host-a") { slotId, release in
            emitted.append((slotId, pool.activeSlotId, release))
        }
        XCTAssertEqual(emitted.count, 1)
        XCTAssertEqual(emitted.first?.slotId, "host-a")
        XCTAssertEqual(emitted.first?.activeDuringEmit, "host-a")
        _ = pool.removeSlot("host-a")
        XCTAssertEqual(pool.activeSlotId, "host-b")

        // 5. Disconnect all flushes remaining active Host B before teardown
        emitted.removeAll()
        held.recordKeyDown(keycode: 49, commandHeld: false)
        coordinator.prepareDisconnectAll { slotId, release in
            emitted.append((slotId, pool.activeSlotId, release))
        }
        XCTAssertEqual(emitted.count, 1)
        XCTAssertEqual(emitted.first?.slotId, "host-b")
        XCTAssertFalse(held.hasHeldInputs)
    }

    @MainActor
    func testR2VideoPipelineStillMainActorAnchorRaceAndNoRedundantNilChurn() async throws {
        // Encode 4 real HEVC frames (GOP 1 IDR + P, GOP 2 IDR + P) via VideoToolbox
        let width: Int32 = 320
        let height: Int32 = 180
        final class EncodedCollector: @unchecked Sendable {
            var frames: [(isKey: Bool, annexB: Data)] = []
        }
        let collector = EncodedCollector()

        var compSessionOpt: VTCompressionSession?
        let createSt = VTCompressionSessionCreate(
            allocator: nil,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &compSessionOpt
        )
        try XCTSkipIf(createSt != noErr || compSessionOpt == nil, "HEVC VTCompressionSession unavailable")
        let compSession = compSessionOpt!
        defer { VTCompressionSessionInvalidate(compSession) }

        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTCompressionSessionPrepareToEncodeFrames(compSession)

        for i in 0..<4 {
            var pbOpt: CVPixelBuffer?
            let attrs: [CFString: Any] = [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary]
            XCTAssertEqual(CVPixelBufferCreate(nil, Int(width), Int(height), kCVPixelFormatType_32BGRA, attrs as CFDictionary, &pbOpt), kCVReturnSuccess)
            let pb = try XCTUnwrap(pbOpt)
            let pts = CMTime(value: CMTimeValue(i) * 16_666, timescale: 1_000_000)
            let props: CFDictionary? = (i == 0 || i == 2) ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary : nil
            let st = VTCompressionSessionEncodeFrame(
                compSession,
                imageBuffer: pb,
                presentationTimeStamp: pts,
                duration: .invalid,
                frameProperties: props,
                infoFlagsOut: nil
            ) { status, _, sb in
                guard status == noErr, let sb else { return }
                let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
                let isKey = !((atts?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false)
                var annexB = Data()
                let sc: [UInt8] = [0, 0, 0, 1]
                if isKey, let fmt = CMSampleBufferGetFormatDescription(sb) {
                    var cnt = 0
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &cnt, nalUnitHeaderLengthOut: nil)
                    for idx in 0..<cnt {
                        var ptr: UnsafePointer<UInt8>?
                        var sz = 0
                        if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: idx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &sz, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr, let ptr {
                            annexB.append(contentsOf: sc)
                            annexB.append(ptr, count: sz)
                        }
                    }
                }
                if let bb = CMSampleBufferGetDataBuffer(sb) {
                    var totalLen = 0
                    var dataPtr: UnsafeMutablePointer<CChar>?
                    if CMBlockBufferGetDataPointer(bb, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &dataPtr) == kCMBlockBufferNoErr, let dataPtr {
                        var off = 0
                        while off + 4 <= totalLen {
                            let nalLen = Int((UInt32(UInt8(bitPattern: dataPtr[off])) << 24)
                                | (UInt32(UInt8(bitPattern: dataPtr[off + 1])) << 16)
                                | (UInt32(UInt8(bitPattern: dataPtr[off + 2])) << 8)
                                | UInt32(UInt8(bitPattern: dataPtr[off + 3])))
                            off += 4
                            if nalLen > 0 && off + nalLen <= totalLen {
                                annexB.append(contentsOf: sc)
                                annexB.append(UnsafeRawPointer(dataPtr.advanced(by: off)).assumingMemoryBound(to: UInt8.self), count: nalLen)
                            }
                            off += nalLen
                        }
                    }
                }
                collector.frames.append((isKey: isKey, annexB: annexB))
            }
            XCTAssertEqual(st, noErr)
        }
        VTCompressionSessionCompleteFrames(compSession, untilPresentationTimeStamp: .invalid)
        XCTAssertEqual(collector.frames.count, 4)

        // Build valid 4x4 PNG for StillFrame tests
        let cs = CGColorSpaceCreateDeviceRGB()
        let ctx = try XCTUnwrap(CGContext(data: nil, width: 4, height: 4, bitsPerComponent: 8, bytesPerRow: 16, space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        let cgImg = try XCTUnwrap(ctx.makeImage())
        let pngData = NSMutableData()
        let dest = try XCTUnwrap(CGImageDestinationCreateWithData(pngData as CFMutableData, UTType.png.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(dest, cgImg, nil)
        XCTAssertTrue(CGImageDestinationFinalize(dest))

        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)

        var nonNilStillCount = 0
        var nilStillCount = 0
        pipeline.onStillImageReady = { img in
            if img != nil {
                nonNilStillCount += 1
            } else {
                nilStillCount += 1
            }
        }

        // 1. Live motion frames while overlay is already nil MUST NOT invoke onStillImageReady(nil) (zero 120Hz churn!)
        for idx in 0..<2 {
            let f = collector.frames[idx]
            pipeline.enqueueVideoFrame(
                VelaDecodedVideoFrame(
                    gopId: 1,
                    frameId: UInt32(idx + 1),
                    ptsUs: UInt64(idx) * 16_666,
                    width: UInt16(width),
                    height: UInt16(height),
                    codec: .hevc,
                    flags: f.isKey ? 0x01 : 0x00,
                    annexB: f.annexB
                )
            )
        }
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(nilStillCount, 0, "onStillImageReady(nil) must be skipped when still overlay is already nil")

        // 2. Race: stillQueue finishes decoding still (1, 2) and passes stillQueue check, then video anchor
        //    advances to (1, 3) BEFORE MainActor block runs -> MainActor MUST reject the stale still!
        pipeline.setStillPreMainDispatchHookForTesting { [weak pipeline] in
            pipeline?.advanceVideoAnchorForTesting(gopId: 1, frameId: 3)
        }
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(gopId: 1, frameId: 2, width: 4, height: 4, format: 2, payload: pngData as Data)
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(nonNilStillCount, 0, "Stale stillQueue MainActor block must be rejected after latestVideoAnchor advances")
        pipeline.setStillPreMainDispatchHookForTesting(nil)

        // 3. Matching still (1, 3) IS presented, then next video frame (2, 1) clears it ONCE,
        //    and following frame (2, 2) does NOT call onStillImageReady(nil) again!
        pipeline.enqueueStillFrame(
            VelaDecodedStillFrame(gopId: 1, frameId: 3, width: 4, height: 4, format: 2, payload: pngData as Data)
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(nonNilStillCount, 1)
        XCTAssertEqual(nilStillCount, 0)

        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 2,
                frameId: 1,
                ptsUs: 50_000,
                width: UInt16(width),
                height: UInt16(height),
                codec: .hevc,
                flags: 0x01,
                annexB: collector.frames[2].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(nilStillCount, 1, "First live frame after an active still must clear overlay once")

        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 2,
                frameId: 2,
                ptsUs: 66_666,
                width: UInt16(width),
                height: UInt16(height),
                codec: .hevc,
                flags: 0x00,
                annexB: collector.frames[3].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(nilStillCount, 1, "Subsequent live frames must NOT redundantly dispatch onStillImageReady(nil)")
    }

    func testViewerSessionPoolAtomicConnectPongHelloAckGateAndRekeyEpochIsolation() {
        let pool = VelaViewerSessionPool()
        let tempHost = VelaSavedHost(
            id: "temp-slot",
            name: "Studio Mac",
            hostOs: "macos",
            lanIp: "192.168.1.50",
            preferredRefreshHz: 0, // Auto refresh triggers the former Pong re-entrancy path
            audioEnabled: true
        )
        let open1 = pool.openSlot(for: tempHost)
        XCTAssertFalse(open1.atCapacity)
        XCTAssertGreaterThan(open1.connectionEpoch, 0)
        XCTAssertTrue(pool.isEpochActive(open1.connectionEpoch))
        XCTAssertFalse(pool.isEpochActiveAndConnected(open1.connectionEpoch))

        // 1. Atomic transport connect + Pong + HelloAck MUST complete without NSLock deadlock
        let finished = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            let transport = pool.markSlotTransportConnected(
                epoch: open1.connectionEpoch,
                remote: "192.168.1.50:47890",
                fingerprint: "ABCDEF01",
                isLikelyWanRoute: false
            )
            XCTAssertNotNil(transport)
            XCTAssertTrue(transport?.isActive == true)

            // Before HelloAck, slot MUST NOT report isConnected = true or enable audio/cursor gate
            let preAck = pool.slot(for: "temp-slot")
            XCTAssertEqual(preAck?.isTransportConnected, true)
            XCTAssertEqual(preAck?.isConnected, false)
            XCTAssertEqual(preAck?.isConnecting, true)
            XCTAssertFalse(pool.isEpochActiveAndConnected(open1.connectionEpoch))

            // HelloAck promotes slot to connected atomically
            let ack = pool.markSlotHelloAcked(
                epoch: open1.connectionEpoch,
                hostName: "Mac Studio",
                displayWidth: 2560,
                displayHeight: 1440,
                scale: 2,
                codecLabel: "HEVC",
                screenMaxHz: 120
            )
            XCTAssertNotNil(ack)
            XCTAssertTrue(ack?.isActive == true)
            XCTAssertEqual(ack?.slot.isConnected, true)
            XCTAssertEqual(ack?.slot.isConnecting, false)
            XCTAssertEqual(ack?.slot.isStandby, false)
            XCTAssertEqual(ack?.slot.statusText, "已连接 · 192.168.1.50:47890")
            XCTAssertEqual(ack?.targetRefreshHz, 120)
            XCTAssertTrue(ack?.commands.isEmpty == true)
            XCTAssertTrue(pool.isEpochActiveAndConnected(open1.connectionEpoch))

            // Rekeying temp-slot -> persisted-id MUST keep epoch routing alive!
            let persisted = VelaSavedHost(
                id: "persisted-studio",
                name: "Mac Studio",
                hostOs: "macos",
                lanIp: "192.168.1.50",
                fingerprint: "abcdef01",
                preferredRefreshHz: 0,
                audioEnabled: true
            )
            let recon = pool.reconcilePersistedHost(slotId: "temp-slot", savedHost: persisted)
            XCTAssertEqual(recon.finalSlotId, "persisted-studio")
            XCTAssertNil(recon.duplicateSlotIdToClose)
            XCTAssertEqual(pool.slotId(forEpoch: open1.connectionEpoch), "persisted-studio")
            XCTAssertTrue(pool.isEpochActive(open1.connectionEpoch))
            XCTAssertTrue(pool.isEpochActiveAndConnected(open1.connectionEpoch))

            // Auto-refresh Pong MUST NOT deadlock, MUST resolve the rekeyed slot ID, and MUST
            // require sustained high RTT (5 consecutive >35ms Pongs) before downgrading 120->60Hz.
            for idx in 1...VelaViewerSessionPool.autoRefreshRequiredConsecutivePongs {
                let pong = pool.recordPong(
                    epoch: open1.connectionEpoch,
                    measuredRttMs: 42,
                    bitrateKbps: 18_500,
                    screenMaxHz: 120,
                    now: 100.0 + Double(idx * 2)
                )
                XCTAssertNotNil(pong)
                XCTAssertEqual(pong?.slotId, "persisted-studio")
                XCTAssertEqual(pong?.isActive, true)
                XCTAssertEqual(pong?.measuredRttMs, 42)
                if idx < VelaViewerSessionPool.autoRefreshRequiredConsecutivePongs {
                    XCTAssertNil(pong?.desiredRefreshHzUpdate)
                } else {
                    XCTAssertEqual(pong?.desiredRefreshHzUpdate, 60)
                }
            }

            finished.signal()
        }
        XCTAssertEqual(finished.wait(timeout: .now() + 2.0), .success, "Pool transitions deadlocked!")

        // 2. Background standby slot completing HelloAck while user switched back to host 1
        let host2 = VelaSavedHost(id: "win-2", name: "Workstation", hostOs: "windows", lanIp: "192.168.1.60")
        let open2 = pool.openSlot(for: host2)
        XCTAssertTrue(pool.isEpochActive(open2.connectionEpoch))
        XCTAssertFalse(pool.isEpochActive(open1.connectionEpoch))

        // Switch back to host 1 BEFORE host 2 finishes HelloAck
        let swBack = pool.switchToSlot("persisted-studio")
        XCTAssertTrue(swBack.switched)
        XCTAssertTrue(pool.isEpochActiveAndConnected(open1.connectionEpoch))
        XCTAssertFalse(pool.isEpochActive(open2.connectionEpoch))

        // Host 2 finishes transport + HelloAck in background -> stays standby + returns mute command
        let t2 = pool.markSlotTransportConnected(
            epoch: open2.connectionEpoch,
            remote: "192.168.1.60:47890",
            fingerprint: "11223344",
            isLikelyWanRoute: false
        )
        XCTAssertEqual(t2?.isActive, false)
        let ack2 = pool.markSlotHelloAcked(
            epoch: open2.connectionEpoch,
            hostName: "Workstation",
            displayWidth: 1920,
            displayHeight: 1080,
            scale: 1,
            codecLabel: "HEVC",
            screenMaxHz: 120
        )
        XCTAssertEqual(ack2?.isActive, false)
        XCTAssertEqual(ack2?.slot.isStandby, true)
        XCTAssertEqual(ack2?.slot.isConnected, true)
        XCTAssertEqual(ack2?.commands, [VelaViewerSlotCommand(slotId: "win-2", kind: .audioEnabled(false))])

        // 3. Stale disconnect / reconnect epoch isolation + pre-HelloAck rejection formatting
        let host3 = VelaSavedHost(id: "reject-host", name: "Locked Mac", hostOs: "macos", lanIp: "192.168.1.70")
        let open3 = pool.openSlot(for: host3)
        _ = pool.markSlotTransportConnected(
            epoch: open3.connectionEpoch,
            remote: "192.168.1.70:47890",
            fingerprint: "99887766",
            isLikelyWanRoute: false
        )
        let rejectedRem = pool.removeSlot(forEpoch: open3.connectionEpoch)
        XCTAssertNotNil(rejectedRem)
        XCTAssertEqual(rejectedRem?.wasConnected, false)
        XCTAssertEqual(rejectedRem?.wasActive, true)
        XCTAssertEqual(rejectedRem?.nextActiveSlotId, "persisted-studio")
        let rejectText = VelaViewerSessionPool.formatDisconnectMessage(
            reason: "unauthorized",
            wasConnected: rejectedRem?.wasConnected ?? true,
            hostName: rejectedRem?.hostName ?? "",
            hasRemainingSlot: true
        )
        XCTAssertTrue(rejectText.contains("拒绝"), "Expected rejection message, got: \(rejectText)")

        // Duplicate late disconnect for the already-removed epoch MUST be ignored
        XCTAssertNil(pool.removeSlot(forEpoch: open3.connectionEpoch))
        XCTAssertNil(pool.markSlotHelloAcked(
            epoch: open3.connectionEpoch,
            hostName: "Stale",
            displayWidth: 1280,
            displayHeight: 720,
            scale: 1,
            codecLabel: "HEVC",
            screenMaxHz: 60
        ))
    }

    func testViewerSessionPoolRealQuicLoopbackRejectsBadTokenAndConnectsWithoutDeadlock() throws {
        final class LoopbackServerBox: @unchecked Sendable {
            var handle: OpaquePointer?
            let lock = NSLock()
            var receivedHelloCount = 0
            var receivedPingCount = 0
        }

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-mac-viewer-loopback-\(UUID().uuidString)", isDirectory: true)
        let serverDir = tmpRoot.appendingPathComponent("server", isDirectory: true)
        let clientDir = tmpRoot.appendingPathComponent("client", isDirectory: true)
        try FileManager.default.createDirectory(at: serverDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: clientDir, withIntermediateDirectories: true)
        defer {
            _ = VelaClientBridge.setIdentityDirectory(nil)
            try? FileManager.default.removeItem(at: tmpRoot)
        }
        XCTAssertTrue(VelaClientBridge.setIdentityDirectory(clientDir.path))

        let serverBox = LoopbackServerBox()
        let boxPtr = Unmanaged.passRetained(serverBox).toOpaque()

        let serverCallback: VelaHostEventCallback = { userdata, kind, data, len in
            guard let userdata else { return }
            let box = Unmanaged<LoopbackServerBox>.fromOpaque(userdata).takeUnretainedValue()
            guard kind == UInt32(VELA_EVENT_CONTROL_JSON), let data, len > 0 else { return }
            let payload = Data(bytes: data, count: len)
            guard let msg = ProtocolCodec.decodeControl(payload), let h = box.handle else { return }
            switch msg {
            case .hello:
                box.lock.withLock { box.receivedHelloCount += 1 }
                if let ack = ProtocolCodec.helloAck(
                    hostName: "Loopback Mac",
                    width: 1920,
                    height: 1080,
                    scale: 2,
                    orientation: .landscape,
                    codec: .hevc
                ) {
                    ack.withUnsafeBytes { raw in
                        if let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) {
                            _ = vela_server_send_control_json(h, base, raw.count)
                        }
                    }
                }
            case let .ping(tsUs):
                box.lock.withLock { box.receivedPingCount += 1 }
                if let pong = ProtocolCodec.pong(tsUs: tsUs, rttUs: 2_000, fps: 120, bitrateKbps: 16_000) {
                    pong.withUnsafeBytes { raw in
                        if let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) {
                            _ = vela_server_send_control_json(h, base, raw.count)
                        }
                    }
                }
            default:
                break
            }
        }

        let serverHandle: OpaquePointer? = "127.0.0.1:0".withCString { bindPtr in
            serverDir.path.withCString { dirPtr in
                vela_server_start(bindPtr, dirPtr, serverCallback, boxPtr)
            }
        }
        guard let serverHandle else {
            Unmanaged<LoopbackServerBox>.fromOpaque(boxPtr).release()
            XCTFail("Failed to start real loopback Vela server")
            return
        }
        serverBox.handle = serverHandle
        defer {
            vela_server_stop(serverHandle)
            Unmanaged<LoopbackServerBox>.fromOpaque(boxPtr).release()
        }

        let port = vela_server_port(serverHandle)
        XCTAssertGreaterThan(port, 0)

        var fpBuf = [CChar](repeating: 0, count: 128)
        let fpLen = vela_server_fingerprint(serverHandle, &fpBuf, fpBuf.count)
        let serverFp = String(decoding: fpBuf.prefix(fpLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        XCTAssertEqual(serverFp.count, 64)

        // A dial that never obtains a handle still needs to report the terminal TLS rejection.
        let pinRejected = expectation(description: "pin rejection before dial commit")
        let wrongFingerprint = String(serverFp.first == "a" ? "b" : "a") + serverFp.dropFirst()
        let wrongPinBridge = VelaClientBridge { event in
            switch event {
            case .connected:
                XCTFail("A mismatched host fingerprint must not connect")
            case let .disconnected(reason):
                XCTAssertTrue(reason.lowercased().contains("fingerprint"), reason)
                XCTAssertTrue(VelaViewerSessionPool.isTerminalDisconnect(reason), reason)
                XCTAssertTrue(VelaViewerSessionPool.formatDisconnectMessage(
                    reason: reason, wasConnected: false
                ).contains("主机指纹"), reason)
                pinRejected.fulfill()
            default:
                break
            }
        }
        XCTAssertFalse(wrongPinBridge.connect(
            candidatesCSV: "127.0.0.1:\(port)",
            pinnedFingerprintHex: wrongFingerprint
        ))
        wait(for: [pinRejected], timeout: 1)

        var tokBuf = [CChar](repeating: 0, count: 128)
        let tokLen = vela_server_pairing_token(serverHandle, &tokBuf, tokBuf.count)
        let validToken = String(decoding: tokBuf.prefix(tokLen).map { UInt8(bitPattern: $0) }, as: UTF8.self)
        XCTAssertFalse(validToken.isEmpty)

        // Phase A: Unauthorized pairing token MUST be rejected without EVER marking slot connected.
        let pool = VelaViewerSessionPool()
        let badHost = VelaSavedHost(
            id: "bad-loopback",
            name: "Loopback Mac",
            hostOs: "macos",
            lanIp: "127.0.0.1",
            port: port,
            fingerprint: serverFp,
            pairingToken: "wrong-token-123"
        )
        let openBad = pool.openSlot(for: badHost)
        let badEpoch = openBad.connectionEpoch

        final class BadAttemptState: @unchecked Sendable {
            let lock = NSLock()
            var everConnected = false
            var sawTransportConnected = false
            var disconnectReason = ""
            var wasConnectedAtDisconnect = true
        }
        let badState = BadAttemptState()
        let badDone = DispatchSemaphore(value: 0)
        let badBridge = VelaClientBridge { event in
            switch event {
            case let .connected(remote, fp):
                let out = pool.markSlotTransportConnected(
                    epoch: badEpoch,
                    remote: remote,
                    fingerprint: fp,
                    isLikelyWanRoute: false
                )
                badState.lock.withLock {
                    badState.sawTransportConnected = (out != nil)
                    if pool.slot(for: "bad-loopback")?.isConnected == true {
                        badState.everConnected = true
                    }
                }
            case let .controlJSON(data):
                if case .helloAck = ProtocolCodec.decodeHostControl(data) {
                    badState.lock.withLock { badState.everConnected = true }
                }
            case let .disconnected(reason):
                if let rem = pool.removeSlot(forEpoch: badEpoch) {
                    badState.lock.withLock {
                        badState.disconnectReason = reason
                        badState.wasConnectedAtDisconnect = rem.wasConnected
                    }
                    badDone.signal()
                }
            default:
                break
            }
        }
        defer { badBridge.disconnect() }

        XCTAssertTrue(badBridge.connect(candidatesCSV: "127.0.0.1:\(port)", pinnedFingerprintHex: serverFp))
        let badHello = try XCTUnwrap(ProtocolCodec.hello(
            clientName: "TestMacViewer",
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: .landscape,
            preferCodec: .hevc,
            pairingToken: "wrong-token-123",
            clientId: "test-mac-viewer"
        ))
        XCTAssertTrue(badBridge.sendControlJSON(badHello))
        XCTAssertEqual(badDone.wait(timeout: .now() + 5.0), .success, "Expected host 401 disconnect on bad token")
        XCTAssertFalse(badState.everConnected, "Slot MUST NOT become connected before HelloAck")
        XCTAssertFalse(badState.wasConnectedAtDisconnect)
        badBridge.disconnect()

        // Phase B: Valid pairing token -> real QUIC Hello -> HelloAck -> Ping/Pong without deadlock!
        let goodHost = VelaSavedHost(
            id: "good-loopback",
            name: "Loopback Mac",
            hostOs: "macos",
            lanIp: "127.0.0.1",
            port: port,
            fingerprint: serverFp,
            pairingToken: validToken,
            preferredRefreshHz: 0
        )
        let openGood = pool.openSlot(for: goodHost)
        let goodEpoch = openGood.connectionEpoch

        final class GoodAttemptState: @unchecked Sendable {
            let lock = NSLock()
            var connectedBeforeAck = false
            var acked = false
            var ponged = false
        }
        let goodState = GoodAttemptState()
        let ackSem = DispatchSemaphore(value: 0)
        let pongSem = DispatchSemaphore(value: 0)

        let goodBridge = VelaClientBridge { event in
            switch event {
            case let .connected(remote, fp):
                _ = pool.markSlotTransportConnected(
                    epoch: goodEpoch,
                    remote: remote,
                    fingerprint: fp,
                    isLikelyWanRoute: false
                )
                if pool.slot(for: "good-loopback")?.isConnected == true {
                    goodState.lock.withLock { goodState.connectedBeforeAck = true }
                }
            case let .controlJSON(data):
                guard let msg = ProtocolCodec.decodeHostControl(data) else { return }
                switch msg {
                case let .helloAck(name, w, h, scale, _, codec):
                    let out = pool.markSlotHelloAcked(
                        epoch: goodEpoch,
                        hostName: name,
                        displayWidth: w,
                        displayHeight: h,
                        scale: scale,
                        codecLabel: codec.rawValue,
                        screenMaxHz: 120
                    )
                    if out?.slot.isConnected == true {
                        goodState.lock.withLock { goodState.acked = true }
                        ackSem.signal()
                    }
                case let .pong(_, rttUs, _, bitrateKbps):
                    let out = pool.recordPong(
                        epoch: goodEpoch,
                        measuredRttMs: max(1, Int(rttUs / 1_000)),
                        bitrateKbps: bitrateKbps,
                        screenMaxHz: 120
                    )
                    if out != nil {
                        goodState.lock.withLock { goodState.ponged = true }
                        pongSem.signal()
                    }
                default:
                    break
                }
            default:
                break
            }
        }
        defer { goodBridge.disconnect() }

        XCTAssertTrue(goodBridge.connect(candidatesCSV: "127.0.0.1:\(port)", pinnedFingerprintHex: serverFp))
        let goodHello = try XCTUnwrap(ProtocolCodec.hello(
            clientName: "TestMacViewer",
            width: 1920,
            height: 1080,
            scale: 2,
            orientation: .landscape,
            preferCodec: .hevc,
            pairingToken: validToken,
            clientId: "test-mac-viewer"
        ))
        XCTAssertTrue(goodBridge.sendControlJSON(goodHello))
        XCTAssertEqual(ackSem.wait(timeout: .now() + 5.0), .success, "Expected HelloAck without deadlock")
        XCTAssertFalse(goodState.connectedBeforeAck)
        XCTAssertTrue(goodState.acked)
        XCTAssertTrue(pool.isEpochActiveAndConnected(goodEpoch))

        let ping = try XCTUnwrap(ProtocolCodec.ping(tsUs: 123_456))
        XCTAssertTrue(goodBridge.sendControlJSON(ping))
        XCTAssertEqual(pongSem.wait(timeout: .now() + 5.0), .success, "Expected Pong handling without Auto-Hz deadlock")
        XCTAssertTrue(goodState.ponged)
    }

    func testViewerSessionPoolConnectingTabCancellationBumpsEpochAndRestoresOriginalTab() {
        let pool = VelaViewerSessionPool()
        let host1 = VelaSavedHost(id: "host-1", name: "Mac Mini", hostOs: "macos", lanIp: "192.168.1.11", audioEnabled: true)
        let host2 = VelaSavedHost(id: "host-2", name: "Studio PC", hostOs: "windows", lanIp: "192.168.1.12", audioEnabled: true)
        let host3 = VelaSavedHost(id: "host-3", name: "Slow Laptop", hostOs: "macos", lanIp: "192.168.1.13", audioEnabled: true)

        // Connect host-1 and host-2 (with v0.6 display target/pause support), leaving host-2 active
        let open1 = pool.openSlot(for: host1)
        _ = pool.markSlotHelloAcked(epoch: open1.connectionEpoch, hostName: "Mac Mini", displayWidth: 1920, displayHeight: 1080, scale: 2, codecLabel: "HEVC", screenMaxHz: 60)

        let open2 = pool.openSlot(for: host2)
        _ = pool.markSlotHelloAcked(epoch: open2.connectionEpoch, hostName: "Studio PC", displayWidth: 2560, displayHeight: 1440, scale: 1, codecLabel: "HEVC", screenMaxHz: 120)
        _ = pool.handleHostDisplaysUpdate(
            slotId: "host-2",
            displays: [VelaHostDisplayInfo(id: "primary", name: "Main", width: 2560, height: 1440, scale: 1, isPrimary: true, isVirtual: false)],
            activeDisplayId: "primary",
            virtualSupported: true
        )
        XCTAssertEqual(pool.activeSlotId, "host-2")

        // Open host-3 in connecting state (puts host-2 into warm standby)
        let open3 = pool.openSlot(for: host3)
        XCTAssertEqual(pool.activeSlotId, "host-3")
        XCTAssertEqual(pool.slot(for: "host-3")?.isConnecting, true)
        XCTAssertEqual(open3.commands, [
            VelaViewerSlotCommand(slotId: "host-2", kind: .videoStreamPaused(true)),
            VelaViewerSlotCommand(slotId: "host-2", kind: .audioEnabled(false)),
        ])

        // Cancelling an already-connected slot via cancelConnectingSlot is safely rejected
        XCTAssertNil(pool.cancelConnectingSlot("host-2"))

        // Immediately cancel connecting tab host-3
        let epochBeforeCancel = open3.connectionEpoch
        let cancelRes = pool.cancelConnectingSlot("host-3")
        XCTAssertNotNil(cancelRes)
        XCTAssertEqual(cancelRes?.removedSlotId, "host-3")
        XCTAssertEqual(cancelRes?.wasActive, true)
        XCTAssertEqual(cancelRes?.wasConnected, false)
        // Must restore the ORIGINAL tab (host-2), not blindly host-1!
        XCTAssertEqual(cancelRes?.nextActiveSlotId, "host-2")
        XCTAssertEqual(pool.activeSlotId, "host-2")
        XCTAssertEqual(pool.slotOrder, ["host-1", "host-2"])
        XCTAssertEqual(cancelRes?.commands, [
            VelaViewerSlotCommand(slotId: "host-2", kind: .videoStreamPaused(false)),
            VelaViewerSlotCommand(slotId: "host-2", kind: .requestKeyframe),
            VelaViewerSlotCommand(slotId: "host-2", kind: .audioEnabled(true)),
        ])

        // Epoch counter MUST have bumped cleanly and reject all late callbacks from cancelled epoch
        XCTAssertGreaterThan(pool.currentEpochCounter, epochBeforeCancel)
        XCTAssertNil(pool.slotId(forEpoch: epochBeforeCancel))
        XCTAssertFalse(pool.isEpochActive(epochBeforeCancel))
        XCTAssertNil(pool.markSlotTransportConnected(epoch: epochBeforeCancel, remote: "192.168.1.13:47890", fingerprint: "aaaa", isLikelyWanRoute: false))
        XCTAssertNil(pool.markSlotHelloAcked(epoch: epochBeforeCancel, hostName: "Late", displayWidth: 1280, displayHeight: 720, scale: 1, codecLabel: "HEVC", screenMaxHz: 60))
        XCTAssertNil(pool.markSlotFailed(forEpoch: epochBeforeCancel, message: "late timeout"))

        // Pre-cancelled VelaClientBridge must immediately refuse to dial without touching network
        let cancelledBridge = VelaClientBridge { _ in }
        cancelledBridge.cancel()
        XCTAssertTrue(cancelledBridge.isCancelled)
        XCTAssertFalse(cancelledBridge.connect(candidatesCSV: "127.0.0.1:1"))
    }

    func testViewerSessionPoolFailedConnectionInPlaceRetryEpochAndTabOrder() {
        let pool = VelaViewerSessionPool()
        let host1 = VelaSavedHost(id: "host-1", name: "MacBook", hostOs: "macos", lanIp: "192.168.1.21")
        let host2 = VelaSavedHost(id: "host-2", name: "Render Box", hostOs: "windows", lanIp: "192.168.1.22")
        let host3 = VelaSavedHost(id: "host-3", name: "Lab Mac", hostOs: "macos", lanIp: "192.168.1.23")

        let open1 = pool.openSlot(for: host1)
        _ = pool.markSlotHelloAcked(epoch: open1.connectionEpoch, hostName: "MacBook", displayWidth: 1920, displayHeight: 1080, scale: 2, codecLabel: "HEVC", screenMaxHz: 60)

        let open2 = pool.openSlot(for: host2)
        let epoch2 = open2.connectionEpoch

        let open3 = pool.openSlot(for: host3)
        _ = pool.markSlotHelloAcked(epoch: open3.connectionEpoch, hostName: "Lab Mac", displayWidth: 1920, displayHeight: 1080, scale: 2, codecLabel: "HEVC", screenMaxHz: 60)
        _ = pool.handleHostDisplaysUpdate(
            slotId: "host-3",
            displays: [VelaHostDisplayInfo(id: "primary", name: "Built-in", width: 1920, height: 1080, scale: 2, isPrimary: true, isVirtual: false)],
            activeDisplayId: "primary",
            virtualSupported: true
        )

        // Background tab host-2 fails while user is actively viewing host-3
        let failed = pool.markSlotFailed(forEpoch: epoch2, message: "连接超时")
        XCTAssertNotNil(failed)
        XCTAssertEqual(failed?.slotId, "host-2")
        XCTAssertEqual(failed?.wasActive, false)
        XCTAssertEqual(failed?.slot.isFailed, true)
        XCTAssertEqual(failed?.slot.isConnecting, false)
        XCTAssertEqual(failed?.slot.isConnected, false)
        XCTAssertEqual(failed?.slot.connectionEpoch, 0)
        XCTAssertEqual(failed?.slot.failureMessage, "连接超时")
        // Active tab host-3 MUST remain undisturbed and host-2 stays at its exact original tab index (1)
        XCTAssertEqual(pool.activeSlotId, "host-3")
        XCTAssertEqual(pool.slotOrder, ["host-1", "host-2", "host-3"])
        XCTAssertGreaterThan(failed?.bumpedEpoch ?? 0, epoch2)
        XCTAssertNil(pool.slotId(forEpoch: epoch2))

        // Retrying host-2 in place preserves tab order, pauses host-3, bumps epoch strictly higher, and focuses host-2
        let retry = pool.retrySlot("host-2")
        XCTAssertNotNil(retry)
        XCTAssertEqual(retry?.slotId, "host-2")
        XCTAssertEqual(pool.slotOrder, ["host-1", "host-2", "host-3"])
        XCTAssertEqual(pool.activeSlotId, "host-2")
        XCTAssertEqual(retry?.slot.isConnecting, true)
        XCTAssertEqual(retry?.slot.isFailed, false)
        XCTAssertNil(retry?.slot.failureMessage)
        XCTAssertGreaterThan(retry?.connectionEpoch ?? 0, failed?.bumpedEpoch ?? 0)
        XCTAssertEqual(retry?.commands, [
            VelaViewerSlotCommand(slotId: "host-3", kind: .videoStreamPaused(true)),
            VelaViewerSlotCommand(slotId: "host-3", kind: .audioEnabled(false)),
        ])

        // Stale epoch2 callbacks MUST still be rejected, while retry epoch connects cleanly
        XCTAssertNil(pool.markSlotHelloAcked(epoch: epoch2, hostName: "Stale", displayWidth: 1280, displayHeight: 720, scale: 1, codecLabel: "HEVC", screenMaxHz: 60))
        let retryEpoch = retry!.connectionEpoch
        XCTAssertTrue(pool.isEpochActive(retryEpoch))
        let ack = pool.markSlotHelloAcked(epoch: retryEpoch, hostName: "Render Box", displayWidth: 2560, displayHeight: 1440, scale: 1, codecLabel: "HEVC", screenMaxHz: 120)
        XCTAssertEqual(ack?.slot.isConnected, true)
        XCTAssertEqual(ack?.slot.isFailed, false)
        XCTAssertTrue(pool.isEpochActiveAndConnected(retryEpoch))

        // Re-failing host-2 and invoking openSlot(for: host2) also triggers in-place retry rather than stranding it
        let failedAgain = pool.markSlotFailed(forEpoch: retryEpoch, message: "网络中断")
        XCTAssertEqual(failedAgain?.slot.isFailed, true)
        XCTAssertTrue(pool.hasAnyConnectedSlot) // host-1 and host-3 are still connected

        // When the sole remaining connected host drops onto a failed retry card, hasAnyConnectedSlot MUST turn false immediately
        let soloPool = VelaViewerSessionPool()
        let soloOpen = soloPool.openSlot(for: host1)
        XCTAssertFalse(soloPool.hasAnyConnectedSlot)
        _ = soloPool.markSlotHelloAcked(epoch: soloOpen.connectionEpoch, hostName: "MacBook", displayWidth: 1920, displayHeight: 1080, scale: 2, codecLabel: "HEVC", screenMaxHz: 60)
        XCTAssertTrue(soloPool.hasAnyConnectedSlot)
        let soloFailed = soloPool.markSlotFailed(forEpoch: soloOpen.connectionEpoch, message: "网络中断")
        XCTAssertEqual(soloFailed?.slot.isFailed, true)
        XCTAssertFalse(soloPool.hasAnyConnectedSlot)

        let reopened = pool.openSlot(for: host2)
        XCTAssertFalse(reopened.didSwitchExisting)
        XCTAssertEqual(reopened.slotId, "host-2")
        XCTAssertGreaterThan(reopened.connectionEpoch, failedAgain?.bumpedEpoch ?? 0)
        XCTAssertEqual(pool.slotOrder, ["host-1", "host-2", "host-3"])
    }

    func testViewerKeyboardShortcutFullscreenExitNeverSwallowsEsc() {
        // Ctrl+Cmd+F toggles/exits fullscreen cleanly (physical keyCode 3, even with Shift or IME nil char)
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 3, charactersIgnoringModifiers: "f", hasControl: true, hasCommand: true, hasOption: false, hasShift: false),
            .toggleFullScreen
        )
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 3, charactersIgnoringModifiers: nil, hasControl: true, hasCommand: true, hasOption: false, hasShift: true),
            .toggleFullScreen
        )
        // Remapped layout sending 'f' on a different physical keyCode still works
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 16, charactersIgnoringModifiers: "F", hasControl: true, hasCommand: true, hasOption: false, hasShift: false),
            .toggleFullScreen
        )
        // Option chord does not trigger fullscreen toggle
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 3, charactersIgnoringModifiers: "f", hasControl: true, hasCommand: true, hasOption: true, hasShift: false),
            .forwardToRemote
        )

        // Esc (keyCode 53) MUST NEVER be swallowed — always forwarded to remote host (Vim, dialogs, games)
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 53, charactersIgnoringModifiers: "\u{1B}", hasControl: false, hasCommand: false, hasOption: false, hasShift: false),
            .forwardToRemote
        )
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 53, charactersIgnoringModifiers: "\u{1B}", hasControl: false, hasCommand: true, hasOption: false, hasShift: false),
            .forwardToRemote
        )

        // Host tab shortcuts
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 18, charactersIgnoringModifiers: "1", hasControl: false, hasCommand: true, hasOption: false, hasShift: false),
            .switchHostTab(1)
        )
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 48, charactersIgnoringModifiers: "\t", hasControl: true, hasCommand: false, hasOption: false, hasShift: false),
            .cycleHostTab(forward: true)
        )
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(keyCode: 48, charactersIgnoringModifiers: "\t", hasControl: true, hasCommand: false, hasOption: false, hasShift: true),
            .cycleHostTab(forward: false)
        )
    }

    func testViewerDisplaySleepAssertionLifecycleAndIdempotency() {
        final class FakeToken: NSObject, @unchecked Sendable {
            let id: Int
            init(_ id: Int) { self.id = id }
        }
        final class Spy: @unchecked Sendable {
            private let lock = NSLock()
            var nextId = 0
            var begun: [(id: Int, options: ProcessInfo.ActivityOptions, reason: String)] = []
            var endedIds: [Int] = []

            func begin(options: ProcessInfo.ActivityOptions, reason: String) -> any NSObjectProtocol {
                lock.withLock {
                    nextId += 1
                    let id = nextId
                    begun.append((id, options, reason))
                    return FakeToken(id)
                }
            }

            func end(_ token: any NSObjectProtocol) {
                let id = (token as? FakeToken)?.id ?? -1
                lock.withLock { endedIds.append(id) }
            }

            func snapshot() -> (begun: [(id: Int, options: ProcessInfo.ActivityOptions, reason: String)], endedIds: [Int]) {
                lock.withLock { (begun: begun, endedIds: endedIds) }
            }
        }

        // Pure predicate checks
        XCTAssertFalse(VelaViewerDisplaySleepAssertion.shouldHoldAssertion(hasConnectedSession: false, isWindowVisible: false))
        XCTAssertFalse(VelaViewerDisplaySleepAssertion.shouldHoldAssertion(hasConnectedSession: false, isWindowVisible: true))
        XCTAssertFalse(VelaViewerDisplaySleepAssertion.shouldHoldAssertion(hasConnectedSession: true, isWindowVisible: false))
        XCTAssertTrue(VelaViewerDisplaySleepAssertion.shouldHoldAssertion(hasConnectedSession: true, isWindowVisible: true))

        let spy = Spy()
        do {
            let coordinator = VelaViewerDisplaySleepAssertion(
                beginActivity: { opts, reason in spy.begin(options: opts, reason: reason) },
                endActivity: { tok in spy.end(tok) }
            )

            // 1. Disconnected + visible or connected + hidden must NOT acquire
            XCTAssertFalse(coordinator.sync(hasConnectedSession: false, isWindowVisible: true))
            XCTAssertFalse(coordinator.isActive)
            XCTAssertFalse(coordinator.sync(hasConnectedSession: true, isWindowVisible: false))
            XCTAssertFalse(coordinator.isActive)
            XCTAssertEqual(spy.snapshot().begun.count, 0)

            // 2. Connected + visible -> acquires single token with exact options & reason
            XCTAssertTrue(coordinator.sync(hasConnectedSession: true, isWindowVisible: true))
            XCTAssertTrue(coordinator.isActive)
            let afterAcquire = spy.snapshot()
            XCTAssertEqual(afterAcquire.begun.count, 1)
            XCTAssertEqual(afterAcquire.begun[0].options, [.idleDisplaySleepDisabled, .latencyCritical])
            XCTAssertEqual(afterAcquire.begun[0].reason, "Vela Desktop Viewer active remote streaming session")
            XCTAssertEqual(afterAcquire.endedIds, [])

            // 3. Idempotent double-sync -> still strictly a single token (never double-acquires)
            XCTAssertTrue(coordinator.sync(hasConnectedSession: true, isWindowVisible: true))
            XCTAssertTrue(coordinator.setSessionConnected(true))
            XCTAssertTrue(coordinator.setWindowVisible(true))
            XCTAssertEqual(spy.snapshot().begun.count, 1)
            XCTAssertEqual(spy.snapshot().endedIds, [])

            // 4. Miniaturized while connected -> immediately releases token #1
            XCTAssertFalse(coordinator.setWindowVisible(false))
            XCTAssertFalse(coordinator.isActive)
            XCTAssertEqual(spy.snapshot().endedIds, [1])

            // Repeated miniaturize is a strict no-op (never double-ends)
            XCTAssertFalse(coordinator.setWindowVisible(false))
            XCTAssertEqual(spy.snapshot().endedIds, [1])

            // 5. Deminiaturized while still connected -> cleanly re-acquires token #2
            XCTAssertTrue(coordinator.setWindowVisible(true))
            XCTAssertTrue(coordinator.isActive)
            XCTAssertEqual(spy.snapshot().begun.count, 2)
            XCTAssertEqual(spy.snapshot().endedIds, [1])

            // 6. All sessions disconnect -> releases token #2
            XCTAssertFalse(coordinator.setSessionConnected(false))
            XCTAssertFalse(coordinator.isActive)
            XCTAssertEqual(spy.snapshot().endedIds, [1, 2])

            // 7. Reconnect while viewer window stays open -> acquires token #3
            XCTAssertTrue(coordinator.setSessionConnected(true))
            XCTAssertTrue(coordinator.isActive)
            XCTAssertEqual(spy.snapshot().begun.count, 3)

            // 8. stopSessionSidecars() -> release(resetVisibility: false) releases token #3,
            //    and keeps window visibility so next connection in same window re-acquires cleanly.
            coordinator.release(resetVisibility: false)
            XCTAssertFalse(coordinator.isActive)
            XCTAssertEqual(spy.snapshot().endedIds, [1, 2, 3])
            coordinator.release(resetVisibility: false) // idempotent
            XCTAssertEqual(spy.snapshot().endedIds, [1, 2, 3])
            XCTAssertTrue(coordinator.setSessionConnected(true))
            XCTAssertEqual(spy.snapshot().begun.count, 4)

            // 9. Miniaturized -> disconnected while miniaturized -> deminiaturized stays released
            XCTAssertFalse(coordinator.setWindowVisible(false))
            XCTAssertEqual(spy.snapshot().endedIds, [1, 2, 3, 4])
            XCTAssertFalse(coordinator.setSessionConnected(false))
            XCTAssertFalse(coordinator.setWindowVisible(true))
            XCTAssertFalse(coordinator.isActive)
            XCTAssertEqual(spy.snapshot().begun.count, 4)

            // 10. Acquire token #5 and verify deinit releases it automatically with zero leaks
            XCTAssertTrue(coordinator.sync(hasConnectedSession: true, isWindowVisible: true))
            XCTAssertEqual(spy.snapshot().begun.count, 5)
            XCTAssertEqual(spy.snapshot().endedIds, [1, 2, 3, 4])
        }
        // `coordinator` has now deinitialized -> token #5 MUST have been ended cleanly!
        XCTAssertEqual(spy.snapshot().endedIds, [1, 2, 3, 4, 5])

        // 11. Live ProcessInfo.processInfo backend smoke test (acquire + clean release)
        let liveAssertion = VelaViewerDisplaySleepAssertion()
        XCTAssertTrue(liveAssertion.sync(hasConnectedSession: true, isWindowVisible: true))
        XCTAssertTrue(liveAssertion.isActive)
        liveAssertion.release(resetVisibility: true)
        XCTAssertFalse(liveAssertion.isActive)
    }

    func testAutoRefreshHysteresisPreventsLan60To120Oscillation() {
        let pool = VelaViewerSessionPool()
        let host = VelaSavedHost(
            id: "win-gaming",
            name: "SURFIRE-SERVER",
            hostOs: "windows",
            lanIp: "192.168.1.62",
            preferredRefreshHz: 0
        )
        let opened = pool.openSlot(for: host)
        _ = pool.markSlotTransportConnected(
            epoch: opened.connectionEpoch,
            remote: "192.168.1.62:47890",
            fingerprint: "deadbeef",
            isLikelyWanRoute: false
        )
        let ack = pool.markSlotHelloAcked(
            epoch: opened.connectionEpoch,
            hostName: "SURFIRE-SERVER",
            displayWidth: 3840,
            displayHeight: 2160,
            scale: 2,
            codecLabel: "Hevc",
            screenMaxHz: 120
        )
        XCTAssertEqual(ack?.targetRefreshHz, 120)

        // 1. Repeated LAN Wi-Fi/game RTT jitter in 16..34ms (previously >15ms) must NEVER flap 120->60Hz.
        for (i, rtt) in [16, 22, 18, 30, 35, 19, 28, 34, 17, 25].enumerated() {
            let out = pool.recordPong(
                epoch: opened.connectionEpoch,
                measuredRttMs: rtt,
                bitrateKbps: 35_000,
                screenMaxHz: 120,
                now: 1_000.0 + Double(i * 2)
            )
            XCTAssertNil(out?.desiredRefreshHzUpdate, "LAN RTT \(rtt)ms must not downgrade 120Hz")
        }

        // 2. Single isolated 60ms spike followed by clean 6ms LAN Pong resets the streak (zero flap).
        XCTAssertNil(pool.recordPong(epoch: opened.connectionEpoch, measuredRttMs: 60, bitrateKbps: 35_000, screenMaxHz: 120, now: 1_022.0)?.desiredRefreshHzUpdate)
        XCTAssertNil(pool.recordPong(epoch: opened.connectionEpoch, measuredRttMs: 6, bitrateKbps: 35_000, screenMaxHz: 120, now: 1_024.0)?.desiredRefreshHzUpdate)

        // 3. Sustained WAN-like latency (>35ms for 5 consecutive Pongs) cleanly downgrades 120->60Hz once.
        for i in 1...4 {
            XCTAssertNil(pool.recordPong(epoch: opened.connectionEpoch, measuredRttMs: 48, bitrateKbps: 15_000, screenMaxHz: 120, now: 1_030.0 + Double(i * 2))?.desiredRefreshHzUpdate)
        }
        let downgraded = pool.recordPong(epoch: opened.connectionEpoch, measuredRttMs: 48, bitrateKbps: 15_000, screenMaxHz: 120, now: 1_040.0)
        XCTAssertEqual(downgraded?.desiredRefreshHzUpdate, 60)

        // 4. Upgrading back 60->120Hz respects BOTH 5 consecutive <=15ms Pongs AND the 30s cooldown.
        for i in 1...5 {
            let tooSoon = pool.recordPong(
                epoch: opened.connectionEpoch,
                measuredRttMs: 6,
                bitrateKbps: 35_000,
                screenMaxHz: 120,
                now: 1_042.0 + Double(i * 2) // still within 30s of 1_040.0
            )
            XCTAssertNil(tooSoon?.desiredRefreshHzUpdate, "must respect 30s cooldown before upgrading back to 120Hz")
        }
        let upgraded = pool.recordPong(
            epoch: opened.connectionEpoch,
            measuredRttMs: 6,
            bitrateKbps: 35_000,
            screenMaxHz: 120,
            now: 1_071.0 // >= 30s elapsed and streak >= 5
        )
        XCTAssertEqual(upgraded?.desiredRefreshHzUpdate, 120)
    }

    func testDisconnectClassifierSeparatesEndpointPortFromAuthStatus() {
        let timeout = "all candidate endpoints failed: 127.0.0.1:54010: TLS error: QUIC handshake timed out"
        XCTAssertFalse(VelaViewerSessionPool.isTerminalDisconnect(timeout))
        XCTAssertTrue(VelaViewerSessionPool.formatDisconnectMessage(reason: timeout, wasConnected: false).contains(timeout))
        for reason in ["error 401", "401 unauthorized", "closed by peer: revoked (code 401)"] {
            XCTAssertTrue(VelaViewerSessionPool.isTerminalDisconnect(reason), reason)
            XCTAssertTrue(VelaViewerSessionPool.formatDisconnectMessage(reason: reason, wasConnected: false).contains("被主机拒绝"), reason)
        }
    }

    func testUnlockHandoffTimeoutIsBoundToWindowsConnectionAndRequest() {
        let timeout = "control closed: QUIC read error: connection lost (timed out)"
        let probeTimeout = "control closed: unlock probe timeout"
        for desktop: VelaDesktopStateKind in [.locked, .preLogon] {
            var slot = VelaViewerHostSlotState(savedHost: VelaSavedHost(id: "w", name: "desktop", hostOs: "windows", lanIp: ""), connectionEpoch: 1)
            slot.isConnected = true
            slot.remoteDesktopState = desktop
            XCTAssertFalse(slot.shouldReconnectAfterDisconnect(timeout, now: 1))
            XCTAssertNil(slot.reconnectFirstDelay(afterDisconnect: probeTimeout, now: 1))
            slot.recordUnlockSubmission(requestId: 9, now: 2)
            slot.rejectUnlock(requestId: 8)
            XCTAssertEqual(slot.reconnectFirstDelay(afterDisconnect: probeTimeout, now: 22), 0)
            XCTAssertEqual(slot.reconnectFirstDelay(afterDisconnect: timeout, now: 22), 0.20)
            XCTAssertEqual(slot.reconnectFirstDelay(afterDisconnect: "\(probeTimeout) (other)", now: 22), 0.20)
            XCTAssertTrue(slot.shouldReconnectAfterDisconnect("connection reset by peer", now: 30))
            for reason in [
                "unauthorized", "401 pairing rejected", "cancelled", "locally closed",
                "control closed: closed by peer: session handoff (code 503)",
                "control closed: closed by peer: maintenance (code 503)",
                "control closed: QUIC read error: connection lost (closed by peer: session handoff failed (code 0))",
                "control closed: unexpected server shutdown (code 0)"
            ] {
                XCTAssertFalse(slot.shouldReconnectAfterDisconnect(reason, now: 22), reason)
                XCTAssertFalse(VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(reason: reason, wasConnected: true), reason)
            }
            XCTAssertFalse(slot.shouldReconnectAfterDisconnect(timeout, now: 32.1))
            XCTAssertNil(slot.reconnectFirstDelay(afterDisconnect: probeTimeout, now: 32.1))
            slot.rejectUnlock(requestId: 9)
            XCTAssertNil(slot.reconnectFirstDelay(afterDisconnect: probeTimeout, now: 23))
            slot.recordUnlockSubmission(requestId: 10, now: 24)
            slot.connectionEpoch += 1
            XCTAssertNil(slot.reconnectFirstDelay(afterDisconnect: probeTimeout, now: 25))
            slot.hostOs = "macos"
            slot.recordUnlockSubmission(requestId: 11, now: 26)
            XCTAssertFalse(slot.shouldReconnectAfterDisconnect(timeout, now: 27))
            slot.hostOs = "windows"
            slot.remoteDesktopState = .interactive
            slot.recordUnlockSubmission(requestId: 12, now: 28)
            XCTAssertFalse(slot.shouldReconnectAfterDisconnect(timeout, now: 29))
            XCTAssertEqual(
                slot.reconnectFirstDelay(afterDisconnect: "closed by peer: session handoff (code 0)", now: 50),
                VelaViewerSessionPool.autoReconnectDelaysSec.first
            )
        }
    }

    func testUnlockFormResetsAfterLockedReconnectWithoutAResponse() throws {
        let pool = VelaViewerSessionPool()
        let host = VelaSavedHost(id: "windows", name: "Desktop", hostOs: "windows", lanIp: "")
        let opened = pool.openSlot(for: host)
        markViewerConnectedOnLockScreen(pool, id: host.id, epoch: opened.connectionEpoch, state: .locked)
        var form = VelaViewerUnlockFormState()
        form.synchronize(activeSlot: pool.activeSlot, suggestedUsername: "first-user")
        form.password = "first-password"
        form.recordQueuedSubmission(1)
        XCTAssertTrue(form.isSubmitting)
        XCTAssertTrue(form.password.isEmpty)

        _ = pool.beginAutoReconnect(forEpoch: opened.connectionEpoch)
        form.synchronize(activeSlot: pool.activeSlot)
        XCTAssertFalse(form.isSubmitting)
        XCTAssertTrue(form.username.isEmpty)
        XCTAssertNil(form.statusMessage)
        let retry = try XCTUnwrap(pool.beginScheduledReconnectDial(host.id, statusMessage: "正在重连"))
        XCTAssertFalse(form.canSubmit(to: retry.slot))
        markViewerConnectedOnLockScreen(pool, id: host.id, epoch: retry.connectionEpoch, state: .preLogon)
        form.synchronize(activeSlot: pool.activeSlot, suggestedUsername: "new-user")
        XCTAssertEqual(form.username, "new-user")
        XCTAssertTrue(form.canSubmit(to: try XCTUnwrap(pool.activeSlot)))

        form.recordQueuedSubmission(2)
        form.receiveResponse(
            slotId: host.id, epoch: opened.connectionEpoch, requestId: 2,
            accepted: true, errorCode: nil, message: "stale"
        )
        XCTAssertTrue(form.isSubmitting)
        XCTAssertNotEqual(form.statusMessage, "stale")
    }

    func testUnlockFormSwitchesBetweenLockedHostsAndIgnoresSupersededResponse() throws {
        let pool = VelaViewerSessionPool()
        let first = pool.openSlot(for: VelaSavedHost(id: "a", name: "A", hostOs: "windows", lanIp: ""))
        markViewerConnectedOnLockScreen(pool, id: "a", epoch: first.connectionEpoch, state: .locked)
        var form = VelaViewerUnlockFormState()
        form.synchronize(activeSlot: pool.activeSlot)
        form.username = "custom-a"
        form.recordQueuedSubmission(1)
        form.password = "draft-a"

        let second = pool.openSlot(for: VelaSavedHost(id: "b", name: "B", hostOs: "windows", lanIp: ""))
        markViewerConnectedOnLockScreen(pool, id: "b", epoch: second.connectionEpoch, state: .locked)
        form.synchronize(activeSlot: pool.activeSlot, suggestedUsername: "suggested-b")
        XCTAssertEqual(form.username, "suggested-b")
        XCTAssertTrue(form.password.isEmpty)
        XCTAssertFalse(form.isSubmitting)

        XCTAssertTrue(pool.switchToSlot("a").switched)
        let active = try XCTUnwrap(pool.activeSlot)
        XCTAssertEqual(active.connectionEpoch, first.connectionEpoch)
        form.synchronize(activeSlot: active, suggestedUsername: "suggested-a")
        XCTAssertEqual(form.username, "suggested-a")
        XCTAssertTrue(form.canSubmit(to: active))
        form.recordQueuedSubmission(2)
        form.password = "next-draft"
        form.receiveResponse(
            slotId: "a", epoch: first.connectionEpoch, requestId: 1,
            accepted: true, errorCode: nil, message: "stale"
        )
        XCTAssertTrue(form.isSubmitting)
        XCTAssertEqual(form.password, "next-draft")

        form.receiveResponse(
            slotId: "a", epoch: first.connectionEpoch, requestId: 2,
            accepted: false, errorCode: "AUTH_FAILED", message: ""
        )
        XCTAssertFalse(form.isSubmitting)
        XCTAssertEqual(form.password, "next-draft")
        XCTAssertTrue(form.statusIsError)
    }

    private func markViewerConnectedOnLockScreen(
        _ pool: VelaViewerSessionPool, id: String, epoch: UInt64, state: VelaDesktopStateKind
    ) {
        XCTAssertNotNil(pool.markSlotHelloAcked(
            epoch: epoch, hostName: id, displayWidth: 640, displayHeight: 480,
            scale: 1, codecLabel: "HEVC", screenMaxHz: 60
        ))
        pool.updateSlot(id) {
            $0.remoteScreenLocked = true
            $0.remoteDesktopState = state
        }
    }

    func testSessionPoolAutoReconnectOnCleanPeerShutdown() {
        // 1. Only already-connected sessions closed cleanly with `server shutdown (code 0)` qualify.
        XCTAssertTrue(
            VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(
                reason: "control closed: QUIC read error: connection lost (closed by peer: server shutdown (code 0))",
                wasConnected: true
            )
        )
        XCTAssertFalse(
            VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(
                reason: "closed by peer: server shutdown (code 0)",
                wasConnected: false
            )
        )
        XCTAssertFalse(
            VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(
                reason: "QUIC read error: connection lost (timed out)",
                wasConnected: true
            )
        )
        XCTAssertFalse(
            VelaViewerSessionPool.shouldAutoReconnectOnDisconnect(
                reason: "unauthorized pairing token",
                wasConnected: true
            )
        )

        // 2. beginAutoReconnect invalidates old epoch, preserves tab as connecting (non-failed),
        //    and beginScheduledReconnectDial allocates a fresh bumped epoch cleanly.
        let pool = VelaViewerSessionPool()
        let host = VelaSavedHost(
            id: "win-handoff",
            name: "SURFIRE-SERVER",
            hostOs: "windows",
            lanIp: "192.168.1.62"
        )
        let opened = pool.openSlot(for: host)
        _ = pool.markSlotTransportConnected(
            epoch: opened.connectionEpoch,
            remote: "192.168.1.62:47890",
            fingerprint: "abcd",
            isLikelyWanRoute: false
        )
        _ = pool.markSlotHelloAcked(
            epoch: opened.connectionEpoch,
            hostName: "SURFIRE-SERVER",
            displayWidth: 3840,
            displayHeight: 2160,
            scale: 2,
            codecLabel: "Hevc",
            screenMaxHz: 120
        )

        let recon = pool.beginAutoReconnect(forEpoch: opened.connectionEpoch, statusMessage: "正在切换远程桌面会话…")
        XCTAssertNotNil(recon)
        XCTAssertEqual(recon?.slotId, "win-handoff")
        XCTAssertTrue(recon?.wasActive ?? false)
        XCTAssertTrue(recon?.slot.isConnecting ?? false)
        XCTAssertFalse(recon?.slot.isConnected ?? true)
        XCTAssertNil(recon?.slot.failureMessage)
        XCTAssertEqual(recon?.slot.statusText, "正在切换远程桌面会话…")
        // Old epoch must now be strictly ignored
        XCTAssertNil(pool.slotId(forEpoch: opened.connectionEpoch))

        let dial = pool.beginScheduledReconnectDial("win-handoff", statusMessage: "正在切换远程桌面会话…")
        XCTAssertNotNil(dial)
        XCTAssertNotEqual(dial?.connectionEpoch, 0)
        XCTAssertNotEqual(dial?.connectionEpoch, opened.connectionEpoch)
        XCTAssertEqual(pool.slotId(forEpoch: dial!.connectionEpoch), "win-handoff")
        _ = pool.removeSlot("win-handoff")
        XCTAssertNil(pool.slotId(forEpoch: dial!.connectionEpoch))
        XCTAssertNil(pool.beginScheduledReconnectDial("win-handoff", statusMessage: "正在重连…"))
    }

    func testGamepadDriverRetryPolicyBoundsAndGatesOnLocalGamepads() {
        let total = VelaViewerSessionPool.gamepadDriverRetryDelaysSec.count
        XCTAssertGreaterThanOrEqual(total, 4)

        // When driver is ready (including normal slot detach) -> never retry
        XCTAssertFalse(
            VelaViewerSessionPool.shouldScheduleGamepadDriverRetry(
                driverReady: true,
                hasLocalGamepads: true,
                currentAttempt: 0
            )
        )
        // When no local gamepads are connected -> never retry
        XCTAssertFalse(
            VelaViewerSessionPool.shouldScheduleGamepadDriverRetry(
                driverReady: false,
                hasLocalGamepads: false,
                currentAttempt: 0
            )
        )
        // When driver unavailable with local gamepads -> bounded retries 0..<total, stops at total
        for attempt in 0..<total {
            XCTAssertTrue(
                VelaViewerSessionPool.shouldScheduleGamepadDriverRetry(
                    driverReady: false,
                    hasLocalGamepads: true,
                    currentAttempt: attempt
                )
            )
        }
        XCTAssertFalse(
            VelaViewerSessionPool.shouldScheduleGamepadDriverRetry(
                driverReady: false,
                hasLocalGamepads: true,
                currentAttempt: total
            )
        )
    }

    func testClientBridgeDecodesFileReceivedEventAndRejectsFileOpsWhenDisconnected() {
        final class EventCollector: @unchecked Sendable {
            private let lock = NSLock()
            var received: [(UInt64, String, UInt64, String)] = []
            func append(_ item: (UInt64, String, UInt64, String)) {
                lock.withLock { received.append(item) }
            }
            func snapshot() -> [(UInt64, String, UInt64, String)] {
                lock.withLock { received }
            }
        }
        let collector = EventCollector()
        let bridge = VelaClientBridge { ev in
            if case let .fileReceived(transferId, path, sizeBytes, sha256Hex) = ev {
                collector.append((transferId, path, sizeBytes, sha256Hex))
            }
        }

        // Disconnected bridge must fail closed for all file-transfer methods.
        XCTAssertFalse(bridge.setFileDownloadDir("/tmp"))
        XCTAssertFalse(bridge.authorizeFileTransfer(transferId: 1, maxSizeBytes: 1024))
        XCTAssertFalse(bridge.sendFile(transferId: 1, filePath: "/tmp/example.bin"))

        // Dispatch a valid VELA_CLIENT_EVENT_FILE_RECEIVED payload and verify typed decoding.
        let payload = Data(
            #"{"transfer_id":77,"path":"/tmp/vela_file_77.tmp","size_bytes":4096,"sha256_hex":"deadbeef"}"#.utf8
        )
        bridge.testDispatchRawEvent(kind: UInt32(VELA_CLIENT_EVENT_FILE_RECEIVED), data: payload)

        // Malformed payload (missing path) must be ignored cleanly.
        bridge.testDispatchRawEvent(
            kind: UInt32(VELA_CLIENT_EVENT_FILE_RECEIVED),
            data: Data(#"{"transfer_id":78,"size_bytes":10}"#.utf8)
        )

        let items = collector.snapshot()
        XCTAssertEqual(items.count, 1)
        XCTAssertEqual(items[0].0, 77)
        XCTAssertEqual(items[0].1, "/tmp/vela_file_77.tmp")
        XCTAssertEqual(items[0].2, 4096)
        XCTAssertEqual(items[0].3, "deadbeef")
    }

    // MARK: - Retina macOS Viewer Pillars (Bonjour LAN Merge, RTT WAN Route, Virtual Default, 16:10 Rungs, Atomic Still Dismiss)

    func testSavedHostBonjourLanMergePreservesFallbacksAndBlocksSpoofing() {
        let fpA = String(repeating: "a1", count: 32)
        let fpB = String(repeating: "b2", count: 32)
        let saved = VelaSavedHost(
            id: "win-saved-1",
            name: "Workstation",
            hostOs: "windows",
            lanIp: "192.168.1.50",
            tailscaleIp: "100.64.0.50",
            port: 47890,
            fingerprint: fpA,
            p2pEndpointId: String(repeating: "c3", count: 32)
        )

        let discoveredOther = VelaDiscoveredHost(
            id: fpB,
            name: "OtherPC",
            hostOs: "windows",
            lanIp: "192.168.1.77",
            tailscaleIp: "",
            port: 47890,
            fingerprint: fpB
        )
        let discoveredLive = VelaDiscoveredHost(
            id: fpA,
            name: "Workstation",
            hostOs: "windows",
            lanIp: "192.168.1.88",
            tailscaleIp: "",
            port: 47892,
            fingerprint: fpA
        )

        // 1. Fingerprint match merges live Bonjour LAN IP & port first while keeping Tailscale + P2P fallbacks.
        let merged = VelaViewerSessionPool.ephemeralDialHost(
            for: saved,
            mergingDiscovered: [discoveredOther, discoveredLive]
        )
        XCTAssertEqual(merged.lanIp, "192.168.1.88")
        XCTAssertEqual(merged.port, 47892)
        XCTAssertEqual(merged.tailscaleIp, "100.64.0.50")
        XCTAssertEqual(merged.p2pEndpointId, saved.p2pEndpointId)
        XCTAssertEqual(merged.candidatesCSV, "192.168.1.88:47892,100.64.0.50:47892")
        // Original saved struct is untouched (ephemeral only).
        XCTAssertEqual(saved.lanIp, "192.168.1.50")

        // 2. Pinned saved host MUST reject a spoofed mDNS advertisement with matching name but empty/wrong fingerprint.
        let spoofedSameName = VelaDiscoveredHost(
            id: "spoof-1",
            name: "Workstation",
            hostOs: "windows",
            lanIp: "192.168.1.250",
            tailscaleIp: "",
            port: 47890,
            fingerprint: ""
        )
        let unmerged = VelaViewerSessionPool.ephemeralDialHost(
            for: saved,
            mergingDiscovered: [spoofedSameName, discoveredOther]
        )
        XCTAssertEqual(unmerged.lanIp, "192.168.1.50", "Spoofed mDNS without matching fingerprint must be ignored")
        XCTAssertEqual(unmerged.port, 47890)

        // 3. Unpinned saved host (fingerprint == "") matches unique Bonjour host by name + OS.
        let unpinned = VelaSavedHost(
            id: "win-unpinned",
            name: "Workstation",
            hostOs: "windows",
            lanIp: "",
            tailscaleIp: "100.64.0.50",
            port: 47890,
            fingerprint: ""
        )
        let mergedByName = VelaViewerSessionPool.ephemeralDialHost(
            for: unpinned,
            mergingDiscovered: [discoveredLive]
        )
        XCTAssertEqual(mergedByName.lanIp, "192.168.1.88")
        XCTAssertEqual(mergedByName.tailscaleIp, "100.64.0.50")
    }

    func testMeasuredRttDrivesIsLikelyWanRouteWithHysteresis() {
        let pool = VelaViewerSessionPool()
        let host = VelaSavedHost(
            id: "win-ts",
            name: "Tailscale-PC",
            hostOs: "windows",
            tailscaleIp: "100.64.0.12"
        )
        let open = pool.openSlot(for: host)
        // Initial address hint over Tailscale CGNAT starts as WAN before first RTT sample arrives.
        let conn = pool.markSlotTransportConnected(
            epoch: open.connectionEpoch,
            remote: "100.64.0.12:47890",
            fingerprint: String(repeating: "e5", count: 32),
            isLikelyWanRoute: true
        )
        XCTAssertEqual(conn?.isLikelyWanRoute, true)
        XCTAssertEqual(pool.slot(for: "win-ts")?.isLikelyWanRoute, true)

        // 1-2 low-RTT pongs (< 10ms) do not flip yet; 3rd sustained pong flips WAN -> LAN!
        let p1 = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 3, bitrateKbps: 35_000, screenMaxHz: 120, now: 100)
        XCTAssertEqual(p1?.isLikelyWanRoute, true)
        XCTAssertEqual(p1?.didChangeWanRoute, false)

        // Deadband sample (12ms, between 10 and 15ms) resets streak and preserves current WAN state.
        let pDead = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 12, bitrateKbps: 35_000, screenMaxHz: 120, now: 102)
        XCTAssertEqual(pDead?.isLikelyWanRoute, true)
        XCTAssertEqual(pDead?.didChangeWanRoute, false)

        // 3 consecutive < 10ms samples flip isLikelyWanRoute to false (LAN).
        for i in 0..<2 {
            let p = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 4, bitrateKbps: 35_000, screenMaxHz: 120, now: 104 + Double(i * 2))
            XCTAssertEqual(p?.isLikelyWanRoute, true)
            XCTAssertEqual(p?.didChangeWanRoute, false)
        }
        let flippedLan = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 4, bitrateKbps: 35_000, screenMaxHz: 120, now: 108)
        XCTAssertEqual(flippedLan?.isLikelyWanRoute, false)
        XCTAssertEqual(flippedLan?.didChangeWanRoute, true)
        XCTAssertEqual(pool.slot(for: "win-ts")?.isLikelyWanRoute, false)

        // Single high-RTT blip (25ms) followed by 5ms does NOT flip back to WAN.
        let blip = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 25, bitrateKbps: 30_000, screenMaxHz: 120, now: 110)
        XCTAssertEqual(blip?.isLikelyWanRoute, false)
        XCTAssertEqual(blip?.didChangeWanRoute, false)
        let recover = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 5, bitrateKbps: 35_000, screenMaxHz: 120, now: 112)
        XCTAssertEqual(recover?.isLikelyWanRoute, false)

        // 3 consecutive >= 15ms samples flip LAN -> WAN.
        for i in 0..<2 {
            let p = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 18, bitrateKbps: 20_000, screenMaxHz: 120, now: 114 + Double(i * 2))
            XCTAssertEqual(p?.isLikelyWanRoute, false)
            XCTAssertEqual(p?.didChangeWanRoute, false)
        }
        let flippedWan = pool.recordPong(epoch: open.connectionEpoch, measuredRttMs: 18, bitrateKbps: 20_000, screenMaxHz: 120, now: 118)
        XCTAssertEqual(flippedWan?.isLikelyWanRoute, true)
        XCTAssertEqual(flippedWan?.didChangeWanRoute, true)
        XCTAssertEqual(pool.slot(for: "win-ts")?.isLikelyWanRoute, true)

        // Private RFC 1918 LAN socket: 15–28ms Wi-Fi jitter MUST NOT demote to WAN even across
        // 6 consecutive pongs; only sustained >= 30ms for 6 consecutive pongs demotes.
        let lanHost = VelaSavedHost(
            id: "win-lan",
            name: "LAN-PC",
            hostOs: "windows",
            lanIp: "192.168.1.42"
        )
        let lanOpen = pool.openSlot(for: lanHost)
        _ = pool.markSlotTransportConnected(
            epoch: lanOpen.connectionEpoch,
            remote: "192.168.1.42:47890",
            fingerprint: String(repeating: "f6", count: 32),
            isLikelyWanRoute: false
        )
        for i in 0..<6 {
            let p = pool.recordPong(epoch: lanOpen.connectionEpoch, measuredRttMs: 26, bitrateKbps: 48_000, screenMaxHz: 120, now: 200 + Double(i * 2))
            XCTAssertEqual(p?.isLikelyWanRoute, false, "26ms private LAN Wi-Fi jitter must stay LAN")
            XCTAssertEqual(p?.didChangeWanRoute, false)
        }
        for i in 0..<5 {
            let p = pool.recordPong(epoch: lanOpen.connectionEpoch, measuredRttMs: 35, bitrateKbps: 20_000, screenMaxHz: 120, now: 220 + Double(i * 2))
            XCTAssertEqual(p?.isLikelyWanRoute, false)
            XCTAssertEqual(p?.didChangeWanRoute, false)
        }
        let lanDemoted = pool.recordPong(epoch: lanOpen.connectionEpoch, measuredRttMs: 35, bitrateKbps: 20_000, screenMaxHz: 120, now: 230)
        XCTAssertEqual(lanDemoted?.isLikelyWanRoute, true)
        XCTAssertEqual(lanDemoted?.didChangeWanRoute, true)
    }

    func testDisplayTargetHonorsHostVirtualWhenUnsetAndRespectsExplicitChoice() {
        let pool = VelaViewerSessionPool()
        let displays = [
            VelaHostDisplayInfo(id: "virtual", name: "虚拟副屏", width: 2880, height: 1800, scale: 2, isPrimary: false, isVirtual: true),
            VelaHostDisplayInfo(id: "primary", name: "Display 1", width: 2560, height: 1440, scale: 1, isPrimary: true, isVirtual: false),
        ]

        // 1. preferredDisplayTarget == nil -> honors Windows Host's activeDisplayId == "virtual" (no override!)
        let defaultHost = VelaSavedHost(
            id: "win-default",
            name: "Win-Default",
            hostOs: "windows",
            lanIp: "192.168.1.30",
            preferredDisplayTarget: nil
        )
        XCTAssertNil(defaultHost.explicitDisplayTarget)
        _ = pool.openSlot(for: defaultHost)
        pool.updateSlot("win-default") { $0.isConnecting = false; $0.isConnected = true }
        let defaultCmds = pool.handleHostDisplaysUpdate(
            slotId: "win-default",
            displays: displays,
            activeDisplayId: "virtual",
            virtualSupported: true
        )
        XCTAssertTrue(defaultCmds.isEmpty, "Must honor Host's virtual display when preferredDisplayTarget is nil")
        XCTAssertEqual(pool.slot(for: "win-default")?.activeDisplayId, "virtual")

        // 2. Explicit preferredDisplayTarget == "primary" -> switches away from "virtual" to "primary"
        let explicitPrimary = VelaSavedHost(
            id: "win-primary",
            name: "Win-Primary",
            hostOs: "windows",
            lanIp: "192.168.1.31",
            preferredDisplayTarget: "primary"
        )
        XCTAssertEqual(explicitPrimary.explicitDisplayTarget, "primary")
        _ = pool.openSlot(for: explicitPrimary)
        pool.updateSlot("win-primary") { $0.isConnecting = false; $0.isConnected = true }
        let primaryCmds = pool.handleHostDisplaysUpdate(
            slotId: "win-primary",
            displays: displays,
            activeDisplayId: "virtual",
            virtualSupported: true
        )
        XCTAssertEqual(primaryCmds, [VelaViewerSlotCommand(slotId: "win-primary", kind: .displayTarget("primary"))])
        XCTAssertEqual(pool.slot(for: "win-primary")?.activeDisplayId, "primary")

        // 3. Explicit preferredDisplayTarget == "virtual" -> switches from "primary" to "virtual"
        let explicitVirtual = VelaSavedHost(
            id: "win-virtual",
            name: "Win-Virtual",
            hostOs: "windows",
            lanIp: "192.168.1.32",
            preferredDisplayTarget: "virtual"
        )
        _ = pool.openSlot(for: explicitVirtual)
        pool.updateSlot("win-virtual") { $0.isConnecting = false; $0.isConnected = true }
        let virtualCmds = pool.handleHostDisplaysUpdate(
            slotId: "win-virtual",
            displays: displays,
            activeDisplayId: "primary",
            virtualSupported: true
        )
        XCTAssertEqual(virtualCmds, [VelaViewerSlotCommand(slotId: "win-virtual", kind: .displayTarget("virtual"))])
        XCTAssertEqual(pool.slot(for: "win-virtual")?.activeDisplayId, "virtual")
    }

    func testDisplayPlanner16x10RetinaVddRungsAndDiscreteResizeQuantization() {
        // 16:10 / notched MacBook Pro Retina rungs on Windows Host:
        // 2560×1600@2x, 2880×1800@2x, 3200×2000@2x, 3840×2400@2x
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .auto,
                logicalSize: CGSize(width: 1200, height: 760),
                backingScale: 2.0,
                isFullScreen: false,
                hostOs: "windows",
                screenLogicalSize: CGSize(width: 1512, height: 982)
            ),
            VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 2, orientation: .landscape)
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .auto,
                logicalSize: CGSize(width: 1440, height: 900),
                backingScale: 2.0,
                isFullScreen: true,
                hostOs: "windows",
                screenLogicalSize: CGSize(width: 1440, height: 900)
            ),
            VelaViewerDisplayTarget(width: 2880, height: 1800, scale: 2, orientation: .landscape)
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .auto,
                logicalSize: CGSize(width: 1728, height: 1117),
                backingScale: 2.0,
                isFullScreen: true,
                hostOs: "windows",
                screenLogicalSize: CGSize(width: 1728, height: 1117)
            ),
            VelaViewerDisplayTarget(width: 3200, height: 2000, scale: 2, orientation: .landscape)
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .auto,
                logicalSize: CGSize(width: 1800, height: 1169),
                backingScale: 2.0,
                isFullScreen: true,
                hostOs: "windows",
                screenLogicalSize: CGSize(width: 1800, height: 1169)
            ),
            VelaViewerDisplayTarget(width: 3840, height: 2400, scale: 2, orientation: .landscape)
        )

        // 3:2 canvas maps to 16:10 family (closest standard VDD aspect, never 16:9 letterbox).
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .auto,
                logicalSize: CGSize(width: 1200, height: 800),
                backingScale: 2.0,
                isFullScreen: false,
                hostOs: "windows",
                screenLogicalSize: CGSize(width: 1512, height: 982)
            ),
            VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 2, orientation: .landscape)
        )

        // Low-bandwidth WAN windowed mode drops 16:10 to 1920×1200@1x and 16:9 to 1920×1080@1x,
        // while fullscreen retains Retina @2x.
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .auto,
                logicalSize: CGSize(width: 1200, height: 760),
                backingScale: 2.0,
                isFullScreen: false,
                hostOs: "windows",
                screenLogicalSize: CGSize(width: 1512, height: 982),
                preferLowBandwidth: true
            ),
            VelaViewerDisplayTarget(width: 1920, height: 1200, scale: 1, orientation: .landscape)
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .auto,
                logicalSize: CGSize(width: 1280, height: 720),
                backingScale: 2.0,
                isFullScreen: false,
                hostOs: "windows",
                screenLogicalSize: CGSize(width: 1920, height: 1080),
                preferLowBandwidth: true
            ),
            VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape)
        )

        // Continuous window dragging within a rung quantizes to the EXACT same discrete VDD target
        // in both `.auto` and `.retina2x` (preventing arbitrary DISP_CHANGE_BADMODE resize spam).
        let dragSizes = [
            CGSize(width: 1180, height: 740),
            CGSize(width: 1225, height: 768),
            CGSize(width: 1280, height: 800),
            CGSize(width: 1320, height: 826),
        ]
        for mode in [VelaViewerDisplayMode.auto, .retina2x] {
            let targets = dragSizes.map {
                VelaViewerDisplayPlanner.plan(
                    mode: mode,
                    logicalSize: $0,
                    backingScale: 2.0,
                    isFullScreen: false,
                    hostOs: "windows",
                    screenLogicalSize: CGSize(width: 1512, height: 982)
                )
            }
            XCTAssertEqual(Set(targets).count, 1, "Window drag within one rung must not spam distinct targets in \(mode)")
            XCTAssertEqual(targets.first, VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 2, orientation: .landscape))
        }

        // Corrective fallback MUST accept intentionally requested 2560×1600@2x rung without downscaling,
        // and MUST restore scale=2 if Windows applied a stale scale=1 profile for 2560×1600.
        let requested2560 = VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 2, orientation: .landscape)
        XCTAssertNil(
            VelaViewerDisplayPlanner.correctiveFallbackTarget(
                mode: .auto,
                requestedTarget: requested2560,
                resolvedWidth: 2560,
                resolvedHeight: 1600,
                resolvedScale: 2
            )
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.correctiveFallbackTarget(
                mode: .auto,
                requestedTarget: requested2560,
                resolvedWidth: 2560,
                resolvedHeight: 1600,
                resolvedScale: 1
            ),
            requested2560
        )
    }

    @MainActor
    func testAtomicStillDismissAndJpegStillFrameDecode() async throws {
        // 1. Encode a real JPEG still (StillFormat::Jpeg = 3) and verify wire header + ImageIO decode.
        let cs = CGColorSpaceCreateDeviceRGB()
        let ctx = try XCTUnwrap(CGContext(
            data: nil,
            width: 8,
            height: 8,
            bitsPerComponent: 8,
            bytesPerRow: 32,
            space: cs,
            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
        ))
        ctx.setFillColor(CGColor(red: 0.2, green: 0.6, blue: 0.9, alpha: 1.0))
        ctx.fill(CGRect(x: 0, y: 0, width: 8, height: 8))
        let cgImg = try XCTUnwrap(ctx.makeImage())

        let jpegData = NSMutableData()
        let dest = try XCTUnwrap(CGImageDestinationCreateWithData(
            jpegData as CFMutableData,
            UTType.jpeg.identifier as CFString,
            1,
            nil
        ))
        CGImageDestinationAddImage(dest, cgImg, nil)
        XCTAssertTrue(CGImageDestinationFinalize(dest))

        // Build 13-byte big-endian StillFrameHeader (gop=1, frame=2, 8x8, format=3 Jpeg) + JPEG payload.
        var wire = Data()
        var gopBE = UInt32(1).bigEndian
        var frameBE = UInt32(2).bigEndian
        var wBE = UInt16(8).bigEndian
        var hBE = UInt16(8).bigEndian
        wire.append(Data(bytes: &gopBE, count: 4))
        wire.append(Data(bytes: &frameBE, count: 4))
        wire.append(Data(bytes: &wBE, count: 2))
        wire.append(Data(bytes: &hBE, count: 2))
        wire.append(UInt8(3)) // StillFormat::Jpeg
        wire.append(jpegData as Data)

        let decodedStill = try XCTUnwrap(VelaDecodedStillFrame.decode(wire))
        XCTAssertEqual(decodedStill.format, 3)
        XCTAssertEqual(decodedStill.width, 8)
        XCTAssertEqual(decodedStill.height, 8)

        // 2. Encode 2 real HEVC frames via VideoToolbox.
        let width: Int32 = 320
        let height: Int32 = 180
        final class EncodedCollector: @unchecked Sendable {
            var frames: [(isKey: Bool, annexB: Data)] = []
        }
        let collector = EncodedCollector()
        var compSessionOpt: VTCompressionSession?
        let createSt = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &compSessionOpt
        )
        XCTAssertEqual(createSt, noErr)
        let compSession = try XCTUnwrap(compSessionOpt)
        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(compSession, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTCompressionSessionPrepareToEncodeFrames(compSession)

        for idx in 0..<2 {
            var pbOpt: CVPixelBuffer?
            let pbSt = CVPixelBufferCreate(
                kCFAllocatorDefault,
                Int(width),
                Int(height),
                kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                nil,
                &pbOpt
            )
            XCTAssertEqual(pbSt, noErr)
            let pb = try XCTUnwrap(pbOpt)
            let pts = CMTime(value: CMTimeValue(idx) * 16_666, timescale: 1_000_000)
            let props: CFDictionary? = idx == 0 ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary : nil
            let encSt = VTCompressionSessionEncodeFrame(
                compSession,
                imageBuffer: pb,
                presentationTimeStamp: pts,
                duration: .invalid,
                frameProperties: props,
                infoFlagsOut: nil
            ) { status, _, sb in
                guard status == noErr, let sb else { return }
                let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
                let isKey = !((atts?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false)
                var annexB = Data()
                let sc: [UInt8] = [0, 0, 0, 1]
                if isKey, let fmt = CMSampleBufferGetFormatDescription(sb) {
                    var cnt = 0
                    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &cnt, nalUnitHeaderLengthOut: nil)
                    for psIdx in 0..<cnt {
                        var ptr: UnsafePointer<UInt8>?
                        var sz = 0
                        if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fmt, parameterSetIndex: psIdx, parameterSetPointerOut: &ptr, parameterSetSizeOut: &sz, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr, let ptr {
                            annexB.append(contentsOf: sc)
                            annexB.append(ptr, count: sz)
                        }
                    }
                }
                if let bb = CMSampleBufferGetDataBuffer(sb) {
                    var totalLen = 0
                    var dataPtr: UnsafeMutablePointer<CChar>?
                    if CMBlockBufferGetDataPointer(bb, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLen, dataPointerOut: &dataPtr) == kCMBlockBufferNoErr, let dataPtr {
                        var off = 0
                        while off + 4 <= totalLen {
                            let nalLen = Int((UInt32(UInt8(bitPattern: dataPtr[off])) << 24)
                                | (UInt32(UInt8(bitPattern: dataPtr[off + 1])) << 16)
                                | (UInt32(UInt8(bitPattern: dataPtr[off + 2])) << 8)
                                | UInt32(UInt8(bitPattern: dataPtr[off + 3])))
                            off += 4
                            if nalLen > 0 && off + nalLen <= totalLen {
                                annexB.append(contentsOf: sc)
                                annexB.append(UnsafeRawPointer(dataPtr.advanced(by: off)).assumingMemoryBound(to: UInt8.self), count: nalLen)
                                off += nalLen
                            } else {
                                break
                            }
                        }
                    }
                }
                if !annexB.isEmpty {
                    collector.frames.append((isKey, annexB))
                }
            }
            XCTAssertEqual(encSt, noErr)
        }
        VTCompressionSessionCompleteFrames(compSession, untilPresentationTimeStamp: .invalid)
        VTCompressionSessionInvalidate(compSession)
        XCTAssertEqual(collector.frames.count, 2)

        // 3. Present JPEG still, then resume motion with live HEVC frame -> verify atomic combined callback!
        let layer = AVSampleBufferDisplayLayer()
        let pipeline = VelaViewerVideoPipeline(hdrDisplayLayer: layer)

        var stillImages: [CGImage?] = []
        var sdrOnlyCount = 0
        var atomicCombinedCount = 0

        pipeline.onStillImageReady = { img in
            stillImages.append(img)
        }
        pipeline.onPresentSdrPixelBuffer = { pb in
            if pb != nil { sdrOnlyCount += 1 }
        }
        pipeline.onPresentSdrPixelBufferAndClearStill = { pb in
            if pb != nil { atomicCombinedCount += 1 }
        }

        pipeline.enqueueStillFrame(decodedStill)
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(stillImages.count, 1)
        XCTAssertEqual(stillImages[0]?.width, 8)
        XCTAssertEqual(stillImages[0]?.height, 8)

        // First live SDR frame after still MUST use the atomic combined callback ONCE (no separate nil still dispatch).
        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 2,
                frameId: 1,
                ptsUs: 16_666,
                width: UInt16(width),
                height: UInt16(height),
                codec: .hevc,
                flags: 0x01,
                annexB: collector.frames[0].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(atomicCombinedCount, 1, "First live SDR frame must dismiss still overlay atomically")
        XCTAssertEqual(sdrOnlyCount, 0)
        XCTAssertEqual(stillImages.count, 1, "Must not dispatch a separate onStillImageReady(nil) when atomic callback handled it")

        // Subsequent live SDR frame uses normal onPresentSdrPixelBuffer only.
        pipeline.enqueueVideoFrame(
            VelaDecodedVideoFrame(
                gopId: 2,
                frameId: 2,
                ptsUs: 33_332,
                width: UInt16(width),
                height: UInt16(height),
                codec: .hevc,
                flags: 0x00,
                annexB: collector.frames[1].annexB
            )
        )
        pipeline.drainBackgroundQueuesForTesting()
        await Task.yield()
        try await Task.sleep(nanoseconds: 40_000_000)
        XCTAssertEqual(atomicCombinedCount, 1)
        XCTAssertEqual(sdrOnlyCount, 1)
    }

    func testHostDirectEndpointsDecodeIPv6CandidateFormattingAndPersistence() throws {
        // 1. Decode `ControlMessage::HostDirectEndpoints` JSON emitted by core/vela-ffi
        let json = """
        {"HostDirectEndpoints":{"lan_ipv4":"192.168.1.42","tailscale_ip":"100.88.1.2","global_ipv6s":["240e:390::42","240e:390::42","240e:390::43"],"port":47890}}
        """
        let decoded = ProtocolCodec.decodeHostControl(Data(json.utf8))
        XCTAssertEqual(
            decoded,
            .hostDirectEndpoints(
                lanIpv4: "192.168.1.42",
                tailscaleIp: "100.88.1.2",
                globalIpv6s: ["240e:390::42", "240e:390::43"],
                port: 47890
            )
        )

        // 2. Bracketed and bare IPv6 formatting/splitting + WAN classification
        XCTAssertEqual(VelaSavedHost.formatEndpoint(host: "240e:390::42", defaultPort: 47890), "[240e:390::42]:47890")
        XCTAssertEqual(VelaSavedHost.formatEndpoint(host: "[240e:390::42]:47899", defaultPort: 47890), "[240e:390::42]:47899")
        XCTAssertEqual(VelaSavedHost.formatEndpoint(host: "[240e:390::42]", defaultPort: 47890), "[240e:390::42]:47890")
        XCTAssertEqual(VelaSavedHost.formatEndpoint(host: "192.168.1.42", defaultPort: 47890), "192.168.1.42:47890")

        let bracketed = VelaSavedHost.splitHostPort("[240e:390::42]:47899")
        XCTAssertEqual(bracketed.host, "240e:390::42")
        XCTAssertEqual(bracketed.port, 47899)
        XCTAssertTrue(bracketed.hasExplicitPort)

        let bareV6 = VelaSavedHost.splitHostPort("240e:390::42")
        XCTAssertEqual(bareV6.host, "240e:390::42")
        XCTAssertEqual(bareV6.port, 47890)
        XCTAssertFalse(bareV6.hasExplicitPort)

        XCTAssertFalse(VelaSavedHost.isWanRemoteAddress("[::1]:47890"))
        XCTAssertFalse(VelaSavedHost.isWanRemoteAddress("::1"))
        XCTAssertFalse(VelaSavedHost.isWanRemoteAddress("[fe80::1]:47890"))
        XCTAssertFalse(VelaSavedHost.isWanRemoteAddress("[fd00::1]:47890"))
        XCTAssertTrue(VelaSavedHost.isWanRemoteAddress("[240e:390::42]:47890"))
        XCTAssertTrue(VelaSavedHost.isWanRemoteAddress("240e:390::42"))
        XCTAssertTrue(VelaSavedHost.isWanRemoteAddress("[fd7a:115c:a1e0::5]:47890"))

        // 3. applyDirectEndpoints filters non-global IPv6 and persists globalIpv6s across reload
        var host = VelaSavedHost(
            id: "srv-1",
            name: "SURFIRE-SERVER",
            hostOs: "windows",
            lanIp: "192.168.1.10",
            tailscaleIp: "100.88.1.1",
            port: 47890,
            fingerprint: String(repeating: "ab", count: 32)
        )
        let changed = host.applyDirectEndpoints(
            lanIpv4: "192.168.1.42",
            tailscaleIp: "100.88.1.2",
            globalIpv6s: ["fe80::1", "fd7a:115c:a1e0::5", "::1", "240e:390::42"],
            port: 47895
        )
        XCTAssertTrue(changed)
        XCTAssertEqual(host.globalIpv6s, ["240e:390::42"])
        XCTAssertEqual(
            host.candidatesCSV,
            "192.168.1.42:47895,[240e:390::42]:47895,100.88.1.2:47895"
        )

        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-saved-host-ipv6-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let storeURL = dir.appendingPathComponent("saved-hosts.json")
        let store = VelaSavedHostsStore(fileURL: storeURL)
        _ = store.upsert(host)

        let reloaded = VelaSavedHostsStore(fileURL: storeURL).list()
        XCTAssertEqual(reloaded.count, 1)
        XCTAssertEqual(reloaded[0].globalIpv6s, ["240e:390::42"])
        XCTAssertEqual(reloaded[0].candidatesCSV, "192.168.1.42:47895,[240e:390::42]:47895,100.88.1.2:47895")

        // 4. Bonjour discovered host safely brackets IPv6 addresses in `primaryAddress`
        let bonjourV6 = VelaDiscoveredHost(
            id: "v6-host",
            name: "V6-Host",
            hostOs: "windows",
            lanIp: "",
            tailscaleIp: "fd7a:115c:a1e0::5",
            port: 47890,
            fingerprint: ""
        )
        XCTAssertEqual(bonjourV6.primaryAddress, "[fd7a:115c:a1e0::5]:47890")
    }

    // MARK: - Exam rc.9: macOS Full-Screen Floating HUD & Menu Bar Auto-Hide

    func testExamRc9FullScreenHudStateMachineNeverStarvesAutoHideOnContinuousMouseMoves() {
        var sm = VelaFullScreenHudStateMachine()

        // 1. Entering full screen shows HUD temporarily with a single 2.4s auto-hide deadline.
        let enter = sm.setFullScreen(true)
        XCTAssertTrue(enter.isHudVisible)
        XCTAssertEqual(enter.timerAction, .schedule(delay: VelaFullScreenHudStateMachine.initialRevealDelaySec))
        XCTAssertTrue(sm.isHideTimerArmed)

        // 2. Regression for rc.7/rc.8 bug: 1,000 continuous `mouseMoved` samples anywhere below the
        // top edge (`dist > 64pt`) MUST NEVER cancel or re-arm the pending auto-hide timer.
        var lastEdge = false
        for i in 0 ..< 1_000 {
            let dist = CGFloat(80 + (i % 700))
            let nextEdge = VelaFullScreenHudStateMachine.evaluateTopEdgeHover(
                distanceFromTopPt: dist,
                currentlyHovered: lastEdge,
                pointerCaptured: false
            )
            XCTAssertFalse(nextEdge)
            lastEdge = nextEdge
            let t = sm.setTopEdgeHovered(nextEdge, pointerCaptured: false)
            XCTAssertTrue(t.isHudVisible)
            XCTAssertEqual(t.timerAction, .none, "Repeated non-top mouseMoved must never starve auto-hide timer")
            XCTAssertTrue(sm.isHideTimerArmed)
        }

        // 3. Initial 2.4s timer fires cleanly -> HUD disappears.
        let initialHide = sm.hideTimerFired()
        XCTAssertFalse(initialHide.isHudVisible)
        XCTAssertEqual(initialHide.timerAction, .none)
        XCTAssertFalse(sm.isHideTimerArmed)

        // 4. Touching top edge (<= 8pt) reveals HUD, gliding down onto capsule holds it open even
        // after leaving top edge (> 64pt or hysteresis exit), and leaving capsule arms hide ONCE.
        let edgeEnter = sm.setTopEdgeHovered(true)
        XCTAssertTrue(edgeEnter.isHudVisible)
        XCTAssertEqual(edgeEnter.timerAction, .none)

        let capsuleEnter = sm.setHudHovered(true)
        XCTAssertTrue(capsuleEnter.isHudVisible)
        XCTAssertEqual(capsuleEnter.timerAction, .none)

        let edgeLeaveWhileOnCapsule = sm.setTopEdgeHovered(false)
        XCTAssertTrue(edgeLeaveWhileOnCapsule.isHudVisible)
        XCTAssertEqual(edgeLeaveWhileOnCapsule.timerAction, .none)
        XCTAssertFalse(sm.isHideTimerArmed)

        let capsuleLeave = sm.setHudHovered(false)
        XCTAssertTrue(capsuleLeave.isHudVisible)
        XCTAssertEqual(capsuleLeave.timerAction, .schedule(delay: VelaFullScreenHudStateMachine.leaveAutoHideDelaySec))
        XCTAssertTrue(sm.isHideTimerArmed)

        // Another 500 mouse moves across the remote Windows desktop must NOT starve the 0.9s timer.
        for _ in 0 ..< 500 {
            let t = sm.setTopEdgeHovered(false)
            XCTAssertEqual(t.timerAction, .none)
            let h = sm.setHudHovered(false)
            XCTAssertEqual(h.timerAction, .none)
        }

        let postLeaveHide = sm.hideTimerFired()
        XCTAssertFalse(postLeaveHide.isHudVisible)
        XCTAssertFalse(sm.isHideTimerArmed)

        // 5. Raw FPS mouse capture suppresses top-edge HUD reveal completely.
        XCTAssertFalse(
            VelaFullScreenHudStateMachine.evaluateTopEdgeHover(
                distanceFromTopPt: 0,
                currentlyHovered: true,
                pointerCaptured: true
            )
        )
        let capturedAttempt = sm.setTopEdgeHovered(true, pointerCaptured: true)
        XCTAssertFalse(capturedAttempt.isHudVisible)
        XCTAssertEqual(capturedAttempt.timerAction, .none)

        // 6. Exiting full screen always cancels any armed timer and hides HUD.
        _ = sm.revealTemporarily()
        let exit = sm.setFullScreen(false)
        XCTAssertFalse(exit.isHudVisible)
        XCTAssertEqual(exit.timerAction, .cancel)
        XCTAssertFalse(sm.isHideTimerArmed)
    }

    func testExamRc9FullScreenHudLayoutAndPresentationOptionsStaticContract() throws {
        // Locate macos/Sources relative to this test file so regressions in the SwiftUI executable
        // target (`VelaHostApp`) are caught automatically by `swift test`.
        let macosRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
        let viewerWindowSource = try String(
            contentsOf: macosRoot.appendingPathComponent("Sources/VelaHostApp/VelaDesktopViewerWindow.swift"),
            encoding: .utf8
        )
        let mediaPipelineSource = try String(
            contentsOf: macosRoot.appendingPathComponent("Sources/VelaHostApp/VelaViewerMediaPipeline.swift"),
            encoding: .utf8
        )

        // 1. `.onHover` must bind strictly to `fullScreenFloatingHud` (never to an outer VStack+Spacer).
        XCTAssertTrue(
            viewerWindowSource.contains(".overlay(alignment: .top)"),
            "Full-screen HUD must use `.overlay(alignment: .top)` rather than a full-height VStack+Spacer wrapper"
        )
        XCTAssertTrue(
            viewerWindowSource.contains("model.handleFullScreenHudHover(hovering)"),
            "Capsule `.onHover` must route to dedicated `handleFullScreenHudHover`, not top-edge hover"
        )
        XCTAssertFalse(
            viewerWindowSource.contains("Spacer()\n                    }\n                    .transition(.move(edge: .top).combined(with: .opacity))\n                    .onHover"),
            "Forbidden anti-pattern: `.onHover` attached to a full-height VStack containing `Spacer()`"
        )

        // 2. Native macOS full-screen presentation options must explicitly auto-hide menu bar & dock.
        XCTAssertTrue(
            viewerWindowSource.contains("willUseFullScreenPresentationOptions"),
            "VelaDesktopViewerWindowController must implement `window(_:willUseFullScreenPresentationOptions:)`"
        )
        XCTAssertTrue(
            viewerWindowSource.contains("[.fullScreen, .autoHideMenuBar, .autoHideDock]"),
            "Full-screen presentation options must explicitly enable `.autoHideMenuBar` and `.autoHideDock`"
        )

        // 3. Canvas view top-edge hover must use the shared state-machine hysteresis + edge dedup.
        XCTAssertTrue(
            mediaPipelineSource.contains("VelaFullScreenHudStateMachine.evaluateTopEdgeHover"),
            "Canvas top-edge hover must delegate to `VelaFullScreenHudStateMachine.evaluateTopEdgeHover`"
        )
        XCTAssertTrue(
            mediaPipelineSource.contains("guard hovered != lastTopEdgeHovered else { return }"),
            "Canvas top-edge hover must edge-deduplicate callbacks so repeated mouseMoved cannot starve hide timers"
        )
    }

    // MARK: - Exam rc.10: Virtual Display Presets, Custom Resolution & Fullscreen HUD Readability

    func testExamRc10DisplayPresetsCustomResolutionNormalizationAndResizeLock() throws {
        // 1. All fixed presets + custom MUST lock resolution across window resize / fullscreen transitions.
        let fixedAndCustomModes: [VelaViewerDisplayMode] = [
            .hd1080p, .wuxga1200p, .qhd1440p, .wqxga1600p, .uwqhd1440p, .uhd4k1x, .uhd4k, .custom,
        ]
        for mode in fixedAndCustomModes {
            XCTAssertFalse(
                mode.adaptsToWindowResize,
                "\(mode) must have adaptsToWindowResize == false so fullscreen/resize/UAC never overrides it"
            )
        }
        for adaptiveMode in [VelaViewerDisplayMode.auto, .native1x, .retina2x] {
            XCTAssertTrue(adaptiveMode.adaptsToWindowResize, "\(adaptiveMode) must remain adaptive")
        }

        // 2. Verify all new fixed presets return exact pixel targets regardless of window size/OS/fullscreen.
        let expectedPresets: [(VelaViewerDisplayMode, VelaViewerDisplayTarget)] = [
            (.hd1080p, VelaViewerDisplayTarget(width: 1920, height: 1080, scale: 1, orientation: .landscape)),
            (.wuxga1200p, VelaViewerDisplayTarget(width: 1920, height: 1200, scale: 1, orientation: .landscape)),
            (.qhd1440p, VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape)),
            (.wqxga1600p, VelaViewerDisplayTarget(width: 2560, height: 1600, scale: 1, orientation: .landscape)),
            (.uwqhd1440p, VelaViewerDisplayTarget(width: 3440, height: 1440, scale: 1, orientation: .landscape)),
            (.uhd4k1x, VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 1, orientation: .landscape)),
            (.uhd4k, VelaViewerDisplayTarget(width: 3840, height: 2160, scale: 2, orientation: .landscape)),
        ]
        for (mode, expected) in expectedPresets {
            for isFullScreen in [false, true] {
                for hostOs in ["windows", "macos", "unknown"] {
                    let actual = VelaViewerDisplayPlanner.plan(
                        mode: mode,
                        logicalSize: CGSize(width: 1317, height: 823),
                        backingScale: 2.0,
                        isFullScreen: isFullScreen,
                        hostOs: hostOs,
                        screenLogicalSize: CGSize(width: 1512, height: 982),
                        preferLowBandwidth: true
                    )
                    XCTAssertEqual(actual, expected, "Preset \(mode) mismatch for os=\(hostOs) fs=\(isFullScreen)")
                }
            }
        }

        // 3. Custom resolution normalization: odd pixels, lower/upper bounds, scale clamping, orientation.
        XCTAssertEqual(
            VelaCustomDisplayResolution(width: 2561, height: 1441, scale: 1).normalized(),
            VelaCustomDisplayResolution(width: 2560, height: 1440, scale: 1)
        )
        XCTAssertEqual(
            VelaCustomDisplayResolution(width: 640, height: 400, scale: 0).normalized(),
            VelaCustomDisplayResolution(width: 1280, height: 720, scale: 1)
        )
        XCTAssertEqual(
            VelaCustomDisplayResolution(width: 7680, height: 4320, scale: 4).normalized(),
            VelaCustomDisplayResolution(width: 3840, height: 2400, scale: 2)
        )
        XCTAssertEqual(
            VelaCustomDisplayResolution(width: 1281, height: 721, scale: 1).normalized(),
            VelaCustomDisplayResolution(width: 1280, height: 720, scale: 1)
        )

        // Default custom resolution when omitted (`nil`) falls back to 2560×1440 @ 1x landscape.
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .custom,
                logicalSize: CGSize(width: 1440, height: 900),
                backingScale: 2.0,
                isFullScreen: true,
                hostOs: "windows"
            ),
            VelaViewerDisplayTarget(width: 2560, height: 1440, scale: 1, orientation: .landscape)
        )
        // Custom ultrawide @2x and custom portrait orientation.
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .custom,
                logicalSize: CGSize(width: 1200, height: 760),
                backingScale: 2.0,
                isFullScreen: false,
                hostOs: "windows",
                customResolution: VelaCustomDisplayResolution(width: 3441, height: 1441, scale: 2)
            ),
            VelaViewerDisplayTarget(width: 3440, height: 1440, scale: 2, orientation: .landscape)
        )
        XCTAssertEqual(
            VelaViewerDisplayPlanner.plan(
                mode: .custom,
                logicalSize: CGSize(width: 1200, height: 760),
                backingScale: 2.0,
                isFullScreen: false,
                hostOs: "macos",
                customResolution: VelaCustomDisplayResolution(width: 1280, height: 1920, scale: 1)
            ),
            VelaViewerDisplayTarget(width: 1280, height: 1920, scale: 1, orientation: .portrait)
        )

        // 4. shortBadge(customResolution:) formatting.
        XCTAssertEqual(VelaViewerDisplayMode.custom.shortBadge(customResolution: nil), "2560×1440")
        XCTAssertEqual(
            VelaViewerDisplayMode.custom.shortBadge(
                customResolution: VelaCustomDisplayResolution(width: 3440, height: 1440, scale: 2)
            ),
            "3440×1440 @2x"
        )
        XCTAssertEqual(VelaViewerDisplayMode.uwqhd1440p.shortBadge(customResolution: nil), "3440×1440")
        XCTAssertEqual(VelaViewerDisplayMode.wqxga1600p.shortBadge(customResolution: nil), "2560×1600")

        // 5. Legacy rawValues remain Codable-compatible.
        let legacyRawValues = ["auto", "hd1080p", "uhd4k", "qhd1440p", "native1x", "retina2x"]
        for raw in legacyRawValues {
            let decoded = try JSONDecoder().decode(VelaViewerDisplayMode.self, from: Data("\"\(raw)\"".utf8))
            XCTAssertEqual(decoded.rawValue, raw)
        }
    }

    func testExamRc10SavedHostsCustomDisplayResolutionRoundTripAndLegacyCompatibility() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-saved-host-custom-res-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let storeURL = dir.appendingPathComponent("saved-hosts.json")

        // 1. Legacy saved-hosts.json without `customDisplayResolution` decodes cleanly.
        let legacyJSON = """
        {
          "version": 1,
          "hosts": [
            {
              "id": "legacy-win",
              "name": "Gaming PC",
              "hostOs": "windows",
              "lanIp": "192.168.1.88",
              "tailscaleIp": "",
              "port": 47890,
              "fingerprint": "\(String(repeating: "cd", count: 32))",
              "p2pEndpointId": "",
              "pairingToken": "",
              "displayMode": "qhd1440p",
              "preferredRefreshHz": 120,
              "audioEnabled": true,
              "lastConnectedAt": 1700000000
            }
          ]
        }
        """
        try Data(legacyJSON.utf8).write(to: storeURL)
        let store = VelaSavedHostsStore(fileURL: storeURL)
        let loadedLegacy = store.list()
        XCTAssertEqual(loadedLegacy.count, 1)
        XCTAssertEqual(loadedLegacy[0].displayMode, .qhd1440p)
        XCTAssertNil(loadedLegacy[0].customDisplayResolution)

        // 2. updatePreferences persists normalized customDisplayResolution across reload.
        let updated = store.updatePreferences(
            id: "legacy-win",
            displayMode: .custom,
            customDisplayResolution: VelaCustomDisplayResolution(width: 3441, height: 1441, scale: 2)
        )
        XCTAssertTrue(updated)

        let reloaded = VelaSavedHostsStore(fileURL: storeURL).list()
        XCTAssertEqual(reloaded.count, 1)
        XCTAssertEqual(reloaded[0].displayMode, .custom)
        XCTAssertEqual(
            reloaded[0].customDisplayResolution,
            VelaCustomDisplayResolution(width: 3440, height: 1440, scale: 2)
        )

        // 3. Upsert with nil customDisplayResolution preserves previously saved custom resolution.
        let refreshedHost = VelaSavedHost(
            id: "legacy-win",
            name: "Gaming PC",
            hostOs: "windows",
            lanIp: "192.168.1.99",
            port: 47890,
            fingerprint: String(repeating: "cd", count: 32),
            displayMode: .custom,
            customDisplayResolution: nil
        )
        let merged = store.upsert(refreshedHost)
        XCTAssertEqual(merged.lanIp, "192.168.1.99")
        XCTAssertEqual(
            merged.customDisplayResolution,
            VelaCustomDisplayResolution(width: 3440, height: 1440, scale: 2)
        )
    }

    func testExamRc10FullScreenHudDarkColorSchemeAndReadableMenus() throws {
        let macosRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
        let viewerWindowSource = try String(
            contentsOf: macosRoot.appendingPathComponent("Sources/VelaHostApp/VelaDesktopViewerWindow.swift"),
            encoding: .utf8
        )

        // 1. Extract `fullScreenFloatingHud` body and verify `.environment(\.colorScheme, .dark)`.
        guard let hudStart = viewerWindowSource.range(of: "private var fullScreenFloatingHud: some View {"),
              let hudEnd = viewerWindowSource.range(
                  of: "private func gamepadToolbarPill(compact: Bool) -> some View {",
                  range: hudStart.upperBound ..< viewerWindowSource.endIndex
              ) else {
            XCTFail("Could not locate fullScreenFloatingHud block in VelaDesktopViewerWindow.swift")
            return
        }
        let hudBody = String(viewerWindowSource[hudStart.lowerBound ..< hudEnd.lowerBound])
        XCTAssertTrue(
            hudBody.contains(".environment(\\.colorScheme, .dark)"),
            "fullScreenFloatingHud must pin `.environment(\\.colorScheme, .dark)` so macOS Light Mode never renders dark text on the dark capsule"
        )

        // 2. Verify displayTargetMenu, displayModeMenu, and refreshRateMenu never use `.menuStyle(.borderlessButton)`
        // and explicitly style their compact HUD labels with bright white foreground + chevron + plain button menu style.
        let menuBounds: [(name: String, startToken: String, endToken: String)] = [
            (
                "displayTargetMenu",
                "private func displayTargetMenu(compact: Bool) -> some View {",
                "private func displayTargetMenuLabel("
            ),
            (
                "displayModeMenu",
                "private func displayModeMenu(compact: Bool) -> some View {",
                "private func refreshRateMenu(compact: Bool) -> some View {"
            ),
            (
                "refreshRateMenu",
                "private func refreshRateMenu(compact: Bool) -> some View {",
                "private func toolbarIconButton("
            ),
        ]
        for entry in menuBounds {
            guard let start = viewerWindowSource.range(of: entry.startToken),
                  let end = viewerWindowSource.range(
                      of: entry.endToken,
                      range: start.upperBound ..< viewerWindowSource.endIndex
                  ) else {
                XCTFail("Could not locate \(entry.name) in VelaDesktopViewerWindow.swift")
                return
            }
            let block = String(viewerWindowSource[start.lowerBound ..< end.lowerBound])
            XCTAssertFalse(
                block.contains(".menuStyle(.borderlessButton)"),
                "\(entry.name) must not rely on `.menuStyle(.borderlessButton)` (AppKit overrides white text to black in Light Mode)"
            )
            XCTAssertTrue(
                block.contains(".menuStyle(.button)")
                    && block.contains(".buttonStyle(.plain)")
                    && block.contains(".menuIndicator(.hidden)"),
                "\(entry.name) must style its menu with `.menuStyle(.button)` + `.buttonStyle(.plain)` + `.menuIndicator(.hidden)`"
            )
            XCTAssertTrue(
                block.contains("Color.white") && block.contains("chevron.down"),
                "\(entry.name) must render bright white text and a chevron.down indicator on compact HUD pills"
            )
        }
    }
}
