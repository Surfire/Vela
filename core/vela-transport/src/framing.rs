//! Stream framing limits, RTT-adaptive stall/reorder budgets, cancel-safe Stream-0
//! `ControlFrameReader`, incremental chunk reader, and safe destination directory checks.

use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use vela_protocol::{ControlMessage, MAX_CONTROL_MSG_BYTES, decode_control};

use crate::TransportError;
use crate::quic_types::QuicRecvStream;

pub const REF_FRAME_STALL_MS: u64 = 200;
/// Maximum RTT-adaptive reference P-frame stall budget for high-latency WAN/5G paths.
pub const REF_FRAME_STALL_MAX_MS: u64 = 900;
/// Min/max size- and RTT-aware transmission budget for large IDR keyframes before flagging a stall
/// or aborting an actively draining prior IDR with `RESET_STREAM(1)`.
pub const IDR_FRAME_STALL_MIN_MS: u64 = 600;
pub const IDR_FRAME_STALL_MAX_MS: u64 = 1_800;
const IDR_MIN_DRAIN_BYTES_PER_SEC: u64 = 150_000;
/// Baseline/minimum time a disposable non-reference video frame may remain queued before being reset.
pub const DISPOSABLE_FRAME_STALL_MS: u64 = 80;
/// Maximum RTT-adaptive disposable frame stall budget so 150ms+ WAN frames survive 1 RTT.
pub const DISPOSABLE_FRAME_STALL_MAX_MS: u64 = 280;

/// Computes the RTT-adaptive stall budget in milliseconds for a reference P-frame:
/// `3 * rtt + 60ms`, clamped to `[REF_FRAME_STALL_MS, REF_FRAME_STALL_MAX_MS]` (`[200ms, 900ms]`).
pub fn compute_ref_frame_stall_budget_ms(rtt: Duration) -> u64 {
    (rtt.as_millis() as u64)
        .saturating_mul(3)
        .saturating_add(60)
        .clamp(REF_FRAME_STALL_MS, REF_FRAME_STALL_MAX_MS)
}

/// Computes the RTT-adaptive stall budget in milliseconds for a disposable non-reference frame:
/// `rtt + 40ms`, clamped to `[DISPOSABLE_FRAME_STALL_MS, DISPOSABLE_FRAME_STALL_MAX_MS]` (`[80ms, 280ms]`).
pub fn compute_disposable_frame_stall_budget_ms(rtt: Duration) -> u64 {
    (rtt.as_millis() as u64)
        .saturating_add(40)
        .clamp(DISPOSABLE_FRAME_STALL_MS, DISPOSABLE_FRAME_STALL_MAX_MS)
}

/// Computes the size- and RTT-aware stall budget in milliseconds for an IDR keyframe:
/// `max(600ms, 4 * rtt + payload_bytes / 150_000 B/s)` clamped to `[600ms, 1800ms]`.
pub fn compute_idr_stall_budget_ms(rtt: Duration, payload_bytes: usize) -> u64 {
    let rtt_term_ms = (rtt.as_millis() as u64).saturating_mul(4);
    let tx_term_ms = (payload_bytes as u64).saturating_mul(1_000) / IDR_MIN_DRAIN_BYTES_PER_SEC;
    rtt_term_ms
        .saturating_add(tx_term_ms)
        .clamp(IDR_FRAME_STALL_MIN_MS, IDR_FRAME_STALL_MAX_MS)
}
/// Max wait on `conn.open_uni()` when transmitting a video frame so uni-stream quota exhaustion
/// never stalls keyframe recovery indefinitely.
pub const VIDEO_OPEN_UNI_TIMEOUT: Duration = Duration::from_millis(500);
/// Hard cap on pre-authentication `ControlMessage::Hello` frames on Stream-0 (16 KiB).
pub const MAX_PREAUTH_HELLO_BYTES: usize = 16 * 1024;
/// Maximum concurrent pre-authentication handshakes driven by `VelaServer::accept()`.
pub const MAX_CONCURRENT_PREAUTH_HANDSHAKES: usize = 24;
/// Bounded stack chunk size used for incremental stream reads (zero upfront `vec![0u8; len]`).
pub(crate) const INCREMENTAL_READ_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum concurrent `BinaryAsset` (`0x07`) uni-stream readers per session.
pub(crate) const MAX_CONCURRENT_BINARY_ASSET_READS: usize = 16;
/// Maximum concurrent heavy (`> 64 KiB`) `BinaryAsset` readers per session.
pub(crate) const MAX_CONCURRENT_HEAVY_ASSET_READS: usize = 4;
/// Payload size threshold above which a `BinaryAsset` stream acquires a heavy-asset permit.
pub(crate) const BINARY_ASSET_HEAVY_THRESHOLD_BYTES: usize = 64 * 1024;
/// Maximum concurrent persistent `FastInput` (`0x05`) uni-streams accepted per session.
pub(crate) const MAX_CONCURRENT_FAST_INPUT_STREAMS: usize = 4;
/// Maximum concurrent persistent `CursorUpdate` (`0x06`) uni-streams accepted per session.
pub(crate) const MAX_CONCURRENT_CURSOR_UPDATE_STREAMS: usize = 4;
/// Max out-of-order video frames buffered within a GOP to heal Wi-Fi/Tailscale 120fps stream
/// reordering without ever feeding out-of-order IPPP frames to the hardware decoder.
pub const MAX_VIDEO_REORDER_FRAMES: usize = 32;
/// Minimum & maximum reorder gap timeout for unconfirmed/reference video frames.
/// Confirmed disposable drops skip in 0ms via `disposable_skip_rx`; reference frames are
/// allowed `3 * RTT` clamped to `[80ms, 200ms]` so normal 1-RTT QUIC retransmissions on
/// Wi-Fi/5G/Tailscale heal cleanly without triggering false IDR freeze spirals.
pub const VIDEO_REORDER_TIMEOUT_MIN: Duration = Duration::from_millis(80);
pub const VIDEO_REORDER_TIMEOUT_MAX: Duration = Duration::from_millis(200);
pub const VIDEO_REORDER_TIMEOUT: Duration = VIDEO_REORDER_TIMEOUT_MIN;
/// RTT- and jitter-aware reorder gap timeout bounds for `vela-rtc` datagram sessions. Aligned
/// strictly `>= FrameReassembler::delivery_deadline_for_rtt_and_jitter` (`260..=750ms`) so
/// `VideoReorderBuffer` never skips an in-recovery reference frame early and trips Android's
/// `NdkVideoDecoder` `!continuous` keyframe freeze spiral.
pub const RTC_VIDEO_REORDER_TIMEOUT_MIN: Duration = Duration::from_millis(280);
pub const RTC_VIDEO_REORDER_TIMEOUT_MAX: Duration = Duration::from_millis(800);

pub fn compute_video_reorder_timeout(rtt: Duration) -> Duration {
    rtt.saturating_mul(3)
        .clamp(VIDEO_REORDER_TIMEOUT_MIN, VIDEO_REORDER_TIMEOUT_MAX)
}

pub fn compute_rtc_video_reorder_timeout(rtt: Duration, jitter: Duration) -> Duration {
    rtt.saturating_mul(3)
        .saturating_add(jitter.saturating_mul(3))
        .saturating_add(Duration::from_millis(40))
        .clamp(RTC_VIDEO_REORDER_TIMEOUT_MIN, RTC_VIDEO_REORDER_TIMEOUT_MAX)
}
/// Max bytes accepted for a single video/still stream payload (16 MiB safety bound).
pub const MAX_MEDIA_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Max bytes accepted for a single audio packet payload (64 KiB safety bound).
pub const MAX_AUDIO_FRAME_BYTES: usize = 64 * 1024;
/// Max bytes accepted for a single client-rendered cursor PNG payload (256 KiB safety bound).
pub const MAX_CURSOR_IMAGE_BYTES: usize = 256 * 1024;
/// Max bytes accepted for a single low-priority binary asset payload (`0x07`, 8 MiB safety bound).
pub const MAX_BINARY_ASSET_BYTES: usize = 8 * 1024 * 1024;
/// Hard ceiling on incoming peer file transfers accepted by `accept_file_stream` (512 MiB).
pub const MAX_INCOMING_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Streaming chunk size for secondary bidi QUIC file transfers (64 KiB; never buffers whole files).
pub const FILE_STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Minimum transferred bytes between throttled intermediate `FileProgress` updates (512 KiB).
pub const FILE_PROGRESS_MIN_BYTES: u64 = 512 * 1024;
/// Minimum wall-clock interval between throttled intermediate `FileProgress` updates (250ms).
pub const FILE_PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(250);
/// 1-byte acknowledgment written by file receiver when stream size & write succeed.
pub const FILE_STREAM_ACK_OK: u8 = 0x01;

pub(crate) static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn is_symlink_or_reparse_point(meta: &std::fs::Metadata) -> bool {
    let is_symlink = meta.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        is_symlink || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        is_symlink
    }
}

pub(crate) fn ensure_safe_dest_dir(dest_dir: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dest_dir) {
        Ok(meta) => {
            if is_symlink_or_reparse_point(&meta) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "destination directory must not be a symlink or reparse point",
                ));
            }
            if !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "destination path exists and is not a directory",
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut cur = dest_dir.parent();
            while let Some(parent) = cur {
                if parent.as_os_str().is_empty() {
                    break;
                }
                match std::fs::symlink_metadata(parent) {
                    Ok(meta) => {
                        if is_symlink_or_reparse_point(&meta) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "destination parent directory is a symlink or reparse point",
                            ));
                        }
                        if !meta.is_dir() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidInput,
                                "destination parent exists and is not a directory",
                            ));
                        }
                        break;
                    }
                    Err(pe) if pe.kind() == std::io::ErrorKind::NotFound => {
                        cur = parent.parent();
                    }
                    Err(pe) => return Err(pe),
                }
            }
            std::fs::create_dir_all(dest_dir)?;
            let meta = std::fs::symlink_metadata(dest_dir)?;
            if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "created destination directory is a symlink or reparse point",
                ));
            }
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(crate) fn format_read_exact_error(err: &quinn::ReadExactError) -> String {
    match err {
        quinn::ReadExactError::ReadError(quinn::ReadError::ConnectionLost(conn_err)) => {
            format!("connection lost ({conn_err})")
        }
        other => other.to_string(),
    }
}

pub(crate) async fn read_exact_into_incremental(
    recv: &mut QuicRecvStream,
    out: &mut Vec<u8>,
    target_len: usize,
) -> Result<(), TransportError> {
    let remaining = target_len.saturating_sub(out.len());
    if remaining == 0 {
        return Ok(());
    }
    let mut chunk = vec![0u8; remaining.min(INCREMENTAL_READ_CHUNK_BYTES)];
    while out.len() < target_len {
        let want = (target_len - out.len()).min(chunk.len());
        match recv.read(&mut chunk[..want]).await? {
            Some(0) | None => {
                return Err(TransportError::Read(quinn::ReadExactError::FinishedEarly(
                    out.len(),
                )));
            }
            Some(n) => {
                let needed = out.len() + n;
                if needed > out.capacity() {
                    let grown = out.capacity().saturating_mul(2).max(needed).min(target_len);
                    out.reserve_exact(grown - out.len());
                }
                out.extend_from_slice(&chunk[..n]);
            }
        }
    }
    Ok(())
}

/// Cancel-safe incremental length-prefixed Stream-0 control frame reader.
///
/// Persists partial 4-byte length prefix and body bytes inside `VelaSession`'s `ctrl_recv` guard
/// so cancelling `VelaSession::recv_control()` inside `tokio::select!` or `tokio::time::timeout`
/// mid-header or mid-body never loses bytes or desynchronizes Stream-0 framing, while growing
/// `body` incrementally in bounded chunks (zero upfront multi-MiB allocation on declared length).
pub(crate) struct ControlFrameReader {
    recv: QuicRecvStream,
    len_buf: [u8; 4],
    len_filled: usize,
    body: Vec<u8>,
    body_filled: usize,
}

impl ControlFrameReader {
    pub(crate) fn new(recv: QuicRecvStream) -> Self {
        Self {
            recv,
            len_buf: [0u8; 4],
            len_filled: 0,
            body: Vec::new(),
            body_filled: 0,
        }
    }

    pub(crate) fn into_inner(self) -> QuicRecvStream {
        self.recv
    }

    fn reset_frame_state(&mut self) {
        self.len_filled = 0;
        self.body_filled = 0;
        // Release oversized temporary buffers (e.g. large clipboard pushes) after decoding so
        // steady-state sessions do not retain large allocations indefinitely.
        if self.body.capacity() > 64 * 1024 {
            self.body = Vec::new();
        } else {
            self.body.clear();
        }
    }

    fn eof_error(&self, bytes_read: usize) -> TransportError {
        match &self.recv {
            QuicRecvStream::Direct(_) => {
                TransportError::Read(quinn::ReadExactError::FinishedEarly(bytes_read))
            }
            QuicRecvStream::P2p(_) => TransportError::P2p("control stream finished early".into()),
        }
    }

    pub(crate) async fn read_frame(&mut self) -> Result<ControlMessage, TransportError> {
        self.read_frame_bounded(MAX_CONTROL_MSG_BYTES, false).await
    }

    pub(crate) async fn read_preauth_hello_frame(
        &mut self,
    ) -> Result<ControlMessage, TransportError> {
        self.read_frame_bounded(MAX_PREAUTH_HELLO_BYTES, true).await
    }

    async fn read_frame_bounded(
        &mut self,
        max_bytes: usize,
        require_hello_discriminant: bool,
    ) -> Result<ControlMessage, TransportError> {
        while self.len_filled < 4 {
            match self
                .recv
                .read_control_chunk(&mut self.len_buf[self.len_filled..])
                .await?
            {
                Some(0) => continue,
                Some(n) => self.len_filled += n,
                None => return Err(self.eof_error(self.len_filled)),
            }
        }

        let len = u32::from_be_bytes(self.len_buf) as usize;
        if len > max_bytes {
            self.reset_frame_state();
            return Err(TransportError::Protocol(
                vela_protocol::ProtocolError::MessageTooLarge(len),
            ));
        }

        if require_hello_discriminant {
            if len == 0 {
                self.reset_frame_state();
                return Err(TransportError::Unauthorized(
                    "empty pre-auth control frame".into(),
                ));
            }
            if self.body_filled == 0 {
                // Verify leading postcard enum discriminant == 0 (`ControlMessage::Hello`) BEFORE
                // allocating/reading the remaining body or running full deserialization.
                let mut first = [0u8; 1];
                loop {
                    match self.recv.read_control_chunk(&mut first).await? {
                        Some(0) => continue,
                        Some(_) => break,
                        None => return Err(self.eof_error(0)),
                    }
                }
                if first[0] != 0 {
                    self.reset_frame_state();
                    return Err(TransportError::Unauthorized(format!(
                        "pre-auth control frame must be Hello (discriminant 0), got 0x{:02x}",
                        first[0]
                    )));
                }
                self.body.resize(1, 0);
                self.body[0] = first[0];
                self.body_filled = 1;
            }
        }

        while self.body_filled < len {
            let target = (self.body_filled + INCREMENTAL_READ_CHUNK_BYTES).min(len);
            if self.body.len() < target {
                self.body.resize(target, 0);
            }
            match self
                .recv
                .read_control_chunk(&mut self.body[self.body_filled..target])
                .await?
            {
                Some(0) => continue,
                Some(n) => self.body_filled += n,
                None => return Err(self.eof_error(self.body_filled)),
            }
        }

        let res = decode_control(&self.body[..len]);
        self.reset_frame_state();
        Ok(res?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{VelaServer, connect_race};
    use vela_protocol::encode_control;

    #[test]
    fn transport_error_read_preserves_inner_connection_lost_reason() {
        let timed_out = TransportError::Read(quinn::ReadExactError::ReadError(
            quinn::ReadError::ConnectionLost(quinn::ConnectionError::TimedOut),
        ));
        let msg = timed_out.to_string();
        assert!(
            msg.contains("connection lost") && msg.contains("timed out"),
            "expected inner TimedOut detail in TransportError::Read Display, got: {msg}"
        );

        let reset = TransportError::Read(quinn::ReadExactError::ReadError(
            quinn::ReadError::ConnectionLost(quinn::ConnectionError::Reset),
        ));
        let reset_msg = reset.to_string();
        assert!(
            reset_msg.contains("connection lost") && reset_msg.contains("reset"),
            "expected inner Reset detail in TransportError::Read Display, got: {reset_msg}"
        );
    }

    #[tokio::test]
    async fn recv_control_is_cancel_safe_under_select_timer_with_256kib_clipboard_and_ping() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        const ITERATIONS: usize = 6;
        const PAYLOAD_BYTES: usize = 256 * 1024;

        let make_payload = |tag: &str, iter: usize| -> String {
            let prefix = format!("{tag}-{iter:02}-");
            let fill = ((b'a' + (iter as u8 % 26)) as char).to_string();
            let mut s = String::with_capacity(PAYLOAD_BYTES);
            s.push_str(&prefix);
            s.push_str(&fill.repeat(PAYLOAD_BYTES - prefix.len()));
            assert_eq!(s.len(), PAYLOAD_BYTES);
            s
        };

        let srv_task = tokio::spawn(async move {
            let srv = server.accept().await.expect("accept loopback client");
            // QUIC `open_bi()` materializes Stream 0 on the peer upon the client's first write.
            let init = srv
                .recv_control()
                .await
                .expect("receive client Stream-0 kickoff Ping");
            assert!(matches!(init, ControlMessage::Ping { ts_us: 1 }));

            // Phase 1: Standard `send_control` 256 KiB ClipboardPush + Ping with 8ms timer active.
            for i in 0..ITERATIONS {
                let text = make_payload("std", i);
                srv.send_control(&ControlMessage::ClipboardPush { text })
                    .await
                    .expect("send standard 256KiB clipboard");
                tokio::time::sleep(Duration::from_millis(12)).await;
                srv.send_control(&ControlMessage::Ping {
                    ts_us: 10_000 + i as u64,
                })
                .await
                .expect("send standard ping");
            }

            // Phase 2: Fragmented wire writes forcing deterministic mid-header & mid-body
            // cancellations of `VelaSession::recv_control()` across an 8ms select timer.
            for i in 0..ITERATIONS {
                let text = make_payload("frag", i);
                let clip_wire = encode_control(&ControlMessage::ClipboardPush { text }).unwrap();
                let ping_wire = encode_control(&ControlMessage::Ping {
                    ts_us: 20_000 + i as u64,
                })
                .unwrap();
                assert!(clip_wire.len() > 256 * 1024);
                assert!(ping_wire.len() > 4);

                let mid = 4 + 128 * 1024;
                let mut combined = Vec::with_capacity(clip_wire.len() + ping_wire.len());
                combined.extend_from_slice(&clip_wire);
                combined.extend_from_slice(&ping_wire);

                let cuts = [2usize, 4 + 19, mid, clip_wire.len() + 1, combined.len()];
                let mut offset = 0usize;
                for end in cuts {
                    {
                        let mut send = srv.ctrl_send.lock().await;
                        send.write_all(&combined[offset..end])
                            .await
                            .expect("write fragmented control chunk");
                    }
                    offset = end;
                    if offset < combined.len() {
                        tokio::time::sleep(Duration::from_millis(12)).await;
                    }
                }
            }

            // Hold server open until client finishes reading and closes.
            let _ = tokio::time::timeout(Duration::from_secs(5), srv.recv_control()).await;
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(5))
            .await
            .expect("connect loopback client");
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .expect("open Stream 0 toward server");

        let mut ticker = tokio::time::interval(Duration::from_millis(8));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let expected_total = ITERATIONS * 2 * 2;
        let mut received = Vec::with_capacity(expected_total);
        let mut ticks: usize = 0;

        let recv_loop = async {
            while received.len() < expected_total {
                tokio::select! {
                    msg = client.recv_control() => {
                        received.push(msg.expect("recv_control must never error on cancellation"));
                    }
                    _ = ticker.tick() => {
                        // Branch wins -> drops & cancels in-flight `client.recv_control()` future.
                        ticks += 1;
                    }
                }
            }
        };

        tokio::time::timeout(Duration::from_secs(10), recv_loop)
            .await
            .expect("cancel-safe recv_control loop must complete without hanging");

        assert!(
            ticks > 0,
            "8ms select timer must fire at least once to exercise recv_control cancellation"
        );
        assert_eq!(received.len(), expected_total);

        let mut idx = 0usize;
        for (tag, base_ts) in [("std", 10_000u64), ("frag", 20_000u64)] {
            for i in 0..ITERATIONS {
                let expected_text = make_payload(tag, i);
                match &received[idx] {
                    ControlMessage::ClipboardPush { text } => {
                        assert_eq!(
                            text.len(),
                            expected_text.len(),
                            "clipboard length mismatch at {tag} iter {i}"
                        );
                        assert_eq!(
                            text.as_str(),
                            expected_text.as_str(),
                            "clipboard payload mismatch at {tag} iter {i}"
                        );
                    }
                    other => panic!("expected ClipboardPush at {tag} iter {i}, got {other:?}"),
                }
                idx += 1;
                match &received[idx] {
                    ControlMessage::Ping { ts_us } => {
                        assert_eq!(
                            *ts_us,
                            base_ts + i as u64,
                            "ping ts_us mismatch at {tag} iter {i}"
                        );
                    }
                    other => panic!("expected Ping at {tag} iter {i}, got {other:?}"),
                }
                idx += 1;
            }
        }

        client.close();
        srv_task.await.unwrap();
    }
}
