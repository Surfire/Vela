import Foundation
import os

/// Decoded binary audio frame from `UniStreamKind::AudioFrame (0x03)` or
/// `UniStreamKind::ClientAudioFrame (0x08)` (`18-byte big-endian AudioFrameHeader + payload`).
public struct VelaDecodedAudioFrame: Sendable, Equatable {
    public static let headerLength: Int = 18

    public let seq: UInt32
    public let ptsUs: UInt64
    public let sampleRate: UInt32
    public let channels: UInt8
    public let codec: UInt8
    public let payload: Data

    public init(seq: UInt32, ptsUs: UInt64, sampleRate: UInt32, channels: UInt8, codec: UInt8, payload: Data) {
        self.seq = seq
        self.ptsUs = ptsUs
        self.sampleRate = sampleRate
        self.channels = channels
        self.codec = codec
        self.payload = payload
    }

    public static func decode(_ data: Data) -> VelaDecodedAudioFrame? {
        guard data.count >= headerLength else { return nil }
        return data.withUnsafeBytes { raw -> VelaDecodedAudioFrame? in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self) else { return nil }
            let seq = (UInt32(base[0]) << 24)
                | (UInt32(base[1]) << 16)
                | (UInt32(base[2]) << 8)
                | UInt32(base[3])
            var ptsUs: UInt64 = 0
            for i in 4..<12 {
                ptsUs = (ptsUs << 8) | UInt64(base[i])
            }
            let sampleRate = (UInt32(base[12]) << 24)
                | (UInt32(base[13]) << 16)
                | (UInt32(base[14]) << 8)
                | UInt32(base[15])
            let channels = base[16]
            let codec = base[17]
            let payload = data.count > headerLength
                ? Data(bytes: base.advanced(by: headerLength), count: data.count - headerLength)
                : Data()
            return VelaDecodedAudioFrame(
                seq: seq,
                ptsUs: ptsUs,
                sampleRate: sampleRate,
                channels: channels,
                codec: codec,
                payload: payload
            )
        }
    }
}

/// Telemetry & active-state snapshot for incoming Client -> Host virtual microphone audio (`0x08`).
public struct ClientMicSnapshot: Sendable, Equatable {
    public let micEnabled: Bool
    public let receivedFrames: UInt64
    public let droppedWhileDisabled: UInt64
    public let malformedPackets: UInt64
    public let receivedBytes: UInt64
    public let lastSeq: UInt32
    public let lastPtsUs: UInt64
    public let lastSampleRate: UInt32
    public let lastChannels: UInt8
    public let lastCodec: UInt8
}

/// Clean, zero-driver-bloat receiver boundary for `VELA_EVENT_CLIENT_AUDIO (8)` (`0x08` ClientAudioFrame)
/// and `ControlMessage::AudioMicControl`. Tracks active mic gating, packet stats, and forwards accepted
/// audio frames to an optional downstream sink without requiring a kernel AudioServerPlugIn.
public final class ClientMicReceiver: @unchecked Sendable {
    private struct State {
        var micEnabled: Bool = false
        var receivedFrames: UInt64 = 0
        var droppedWhileDisabled: UInt64 = 0
        var malformedPackets: UInt64 = 0
        var receivedBytes: UInt64 = 0
        var lastSeq: UInt32 = 0
        var lastPtsUs: UInt64 = 0
        var lastSampleRate: UInt32 = 0
        var lastChannels: UInt8 = 0
        var lastCodec: UInt8 = 0
        var onFrame: (@Sendable (VelaDecodedAudioFrame) -> Void)?
    }

    private let state = OSAllocatedUnfairLock(initialState: State())

    public init(onFrame: (@Sendable (VelaDecodedAudioFrame) -> Void)? = nil) {
        state.withLock { $0.onFrame = onFrame }
    }

    public var isMicEnabled: Bool {
        state.withLock { $0.micEnabled }
    }

    public func setFrameHandler(_ handler: (@Sendable (VelaDecodedAudioFrame) -> Void)?) {
        state.withLock { $0.onFrame = handler }
    }

    public func setMicEnabled(_ enabled: Bool) {
        state.withLock { $0.micEnabled = enabled }
    }

    /// Resets active mic state and counters cleanly on client disconnect.
    public func reset() {
        state.withLock { s in
            s.micEnabled = false
            s.receivedFrames = 0
            s.droppedWhileDisabled = 0
            s.malformedPackets = 0
            s.receivedBytes = 0
            s.lastSeq = 0
            s.lastPtsUs = 0
            s.lastSampleRate = 0
            s.lastChannels = 0
            s.lastCodec = 0
        }
    }

    /// Decodes and ingests one raw `VELA_EVENT_CLIENT_AUDIO` packet (`18B header + payload`).
    /// Returns `true` when decoded and accepted while `micEnabled == true`.
    @discardableResult
    public func ingestPacketData(_ data: Data) -> Bool {
        guard let frame = VelaDecodedAudioFrame.decode(data) else {
            state.withLock { $0.malformedPackets &+= 1 }
            return false
        }

        let result: (accepted: Bool, handler: (@Sendable (VelaDecodedAudioFrame) -> Void)?) = state.withLock { s in
            guard s.micEnabled else {
                s.droppedWhileDisabled &+= 1
                return (false, nil)
            }
            s.receivedFrames &+= 1
            s.receivedBytes &+= UInt64(frame.payload.count)
            s.lastSeq = frame.seq
            s.lastPtsUs = frame.ptsUs
            s.lastSampleRate = frame.sampleRate
            s.lastChannels = frame.channels
            s.lastCodec = frame.codec
            return (true, s.onFrame)
        }

        if result.accepted, let handler = result.handler {
            handler(frame)
        }
        return result.accepted
    }

    public func snapshot() -> ClientMicSnapshot {
        state.withLock { s in
            ClientMicSnapshot(
                micEnabled: s.micEnabled,
                receivedFrames: s.receivedFrames,
                droppedWhileDisabled: s.droppedWhileDisabled,
                malformedPackets: s.malformedPackets,
                receivedBytes: s.receivedBytes,
                lastSeq: s.lastSeq,
                lastPtsUs: s.lastPtsUs,
                lastSampleRate: s.lastSampleRate,
                lastChannels: s.lastChannels,
                lastCodec: s.lastCodec
            )
        }
    }
}
