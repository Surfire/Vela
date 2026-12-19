//! Bidirectional Client -> Host virtual microphone receiver (`UniStreamKind::ClientAudioFrame = 0x08`).
//!
//! Provides a zero-kernel-driver-bloat, lock-free-enabled telemetry & callback boundary for
//! `ControlMessage::AudioMicControl { mic_enabled }` and `0x08` Opus/PCM frames arriving from
//! Android / desktop Vela clients.

use bytes::Bytes;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::debug;
use vela_protocol::AudioFrameHeader;
use vela_transport::VelaSession;

/// Maximum accepted client virtual-microphone frame payload (matches transport 64 KiB cap).
pub const MAX_CLIENT_MIC_FRAME_BYTES: usize = 64 * 1024;

/// Point-in-time telemetry snapshot for [`ClientMicReceiver`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientMicStats {
    pub enabled: bool,
    pub frames_received: u64,
    pub bytes_received: u64,
    pub dropped_disabled: u64,
    pub last_seq: u32,
    pub last_sample_rate: u32,
    pub last_channels: u8,
}

type MicFrameSink = Box<dyn Fn(&AudioFrameHeader, &[u8]) + Send + Sync>;
/// Callback invoked on `0x08` client mic frames while Mobile Live is active.
pub type LiveMicFrameSink = std::sync::Arc<dyn Fn(&AudioFrameHeader, &[u8]) -> bool + Send + Sync>;

/// Clean, testable virtual-microphone receiver hook wired to `AudioMicControl` and `0x08` streams.
///
/// Defaults to disabled (`Zero Hot-Path Tax`) until the connected client opts in via
/// `ControlMessage::AudioMicControl { mic_enabled: true }`.
#[derive(Default)]
pub struct ClientMicReceiver {
    enabled: AtomicBool,
    frames_received: AtomicU64,
    bytes_received: AtomicU64,
    dropped_disabled: AtomicU64,
    last_seq: AtomicU32,
    last_sample_rate: AtomicU32,
    last_channels: AtomicU8,
    sink: Mutex<Option<MicFrameSink>>,
    live_sink: Mutex<Option<LiveMicFrameSink>>,
}

impl ClientMicReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches an optional downstream audio sink callback invoked for accepted `0x08` frames.
    pub fn set_sink<F>(&self, sink: Option<F>)
    where
        F: Fn(&AudioFrameHeader, &[u8]) + Send + Sync + 'static,
    {
        if let Ok(mut guard) = self.sink.lock() {
            *guard = sink.map(|f| Box::new(f) as MicFrameSink);
        }
    }

    /// Attaches a Mobile Vela Live uplink callback invoked for `0x08` frames while Live is active.
    pub fn set_live_sink(&self, sink: Option<LiveMicFrameSink>) {
        if let Ok(mut guard) = self.live_sink.lock() {
            *guard = sink;
        }
    }

    /// Updates virtual microphone active state from `ControlMessage::AudioMicControl`.
    pub fn set_enabled(&self, enabled: bool) {
        let prev = self.enabled.swap(enabled, Ordering::SeqCst);
        if prev != enabled {
            debug!("Client virtual mic state changed: {prev} -> {enabled}");
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Processes one incoming `UniStreamKind::ClientAudioFrame (0x08)` packet.
    /// Returns `true` if the frame was accepted (mic enabled and payload within bounds).
    pub fn on_audio_frame(&self, header: &AudioFrameHeader, payload: &[u8]) -> bool {
        if payload.is_empty() || payload.len() > MAX_CLIENT_MIC_FRAME_BYTES {
            return false;
        }
        let mic_enabled = self.enabled.load(Ordering::Relaxed);
        let live_cb = self.live_sink.lock().ok().and_then(|g| g.clone());
        let live_consumed = live_cb
            .as_ref()
            .map(|cb| cb(header, payload))
            .unwrap_or(false);
        if !mic_enabled && !live_consumed {
            self.dropped_disabled.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.frames_received.fetch_add(1, Ordering::Relaxed);
        self.bytes_received
            .fetch_add(payload.len() as u64, Ordering::Relaxed);
        self.last_seq.store(header.seq, Ordering::Relaxed);
        self.last_sample_rate
            .store(header.sample_rate, Ordering::Relaxed);
        self.last_channels.store(header.channels, Ordering::Relaxed);

        if mic_enabled
            && let Ok(guard) = self.sink.lock()
            && let Some(cb) = guard.as_ref()
        {
            cb(header, payload);
        }
        true
    }

    /// Disables the mic cleanly on session disconnect while preserving diagnostic counters until
    /// `clear_stats()` is called (or resets active state safely between sessions).
    pub fn on_session_ended(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.live_sink.lock() {
            *guard = None;
        }
    }

    /// Resets active flag and all frame/byte counters.
    pub fn reset(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        self.frames_received.store(0, Ordering::Relaxed);
        self.bytes_received.store(0, Ordering::Relaxed);
        self.dropped_disabled.store(0, Ordering::Relaxed);
        self.last_seq.store(0, Ordering::Relaxed);
        self.last_sample_rate.store(0, Ordering::Relaxed);
        self.last_channels.store(0, Ordering::Relaxed);
    }

    /// Returns a lock-free snapshot of virtual-microphone reception stats.
    pub fn stats(&self) -> ClientMicStats {
        ClientMicStats {
            enabled: self.enabled.load(Ordering::Relaxed),
            frames_received: self.frames_received.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
            dropped_disabled: self.dropped_disabled.load(Ordering::Relaxed),
            last_seq: self.last_seq.load(Ordering::Relaxed),
            last_sample_rate: self.last_sample_rate.load(Ordering::Relaxed),
            last_channels: self.last_channels.load(Ordering::Relaxed),
        }
    }
}

/// Spawns the per-session Client -> Host virtual-microphone (`0x08`) receive loop.
pub(crate) fn spawn_client_mic_task(
    session: Arc<VelaSession>,
    receiver: Arc<ClientMicReceiver>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((hdr, payload)) = session.recv_client_audio_frame().await {
            let _: &Bytes = &payload;
            let _ = receiver.on_audio_frame(&hdr, &payload);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use vela_protocol::AudioCodec;

    fn sample_header(seq: u32) -> AudioFrameHeader {
        AudioFrameHeader {
            seq,
            pts_us: u64::from(seq) * 20_000,
            sample_rate: 48_000,
            channels: 1,
            codec: AudioCodec::Opus,
        }
    }

    #[test]
    fn client_mic_receiver_gates_on_enabled_tracks_stats_and_invokes_sink() {
        let rx = ClientMicReceiver::new();
        let sink_hits = Arc::new(AtomicUsize::new(0));
        let sink_hits_bg = Arc::clone(&sink_hits);
        rx.set_sink(Some(move |_hdr: &AudioFrameHeader, payload: &[u8]| {
            if !payload.is_empty() {
                sink_hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        }));

        // Default OFF drops incoming packets cleanly.
        assert!(!rx.on_audio_frame(&sample_header(1), b"opus-frame-1"));
        assert_eq!(rx.stats().dropped_disabled, 1);
        assert_eq!(rx.stats().frames_received, 0);

        // Enable -> accepts valid packets, rejects empty & oversized packets.
        rx.set_enabled(true);
        assert!(rx.on_audio_frame(&sample_header(2), b"opus-frame-2"));
        assert!(!rx.on_audio_frame(&sample_header(3), b""));
        let too_big = vec![0u8; MAX_CLIENT_MIC_FRAME_BYTES + 1];
        assert!(!rx.on_audio_frame(&sample_header(4), &too_big));

        let st = rx.stats();
        assert!(st.enabled);
        assert_eq!(st.frames_received, 1);
        assert_eq!(st.bytes_received, b"opus-frame-2".len() as u64);
        assert_eq!(st.last_seq, 2);
        assert_eq!(st.last_sample_rate, 48_000);
        assert_eq!(st.last_channels, 1);
        assert_eq!(sink_hits.load(Ordering::SeqCst), 1);

        rx.on_session_ended();
        assert!(!rx.is_enabled());
        rx.reset();
        assert_eq!(rx.stats(), ClientMicStats::default());
    }
}
