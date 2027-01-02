//! Background async tasks owned by [`crate::VelaSession`]:
//! 1. Uni-stream accept/demux loop (video, still, audio, client audio, fast input, cursor, assets, RTC caps)
//! 2. Unreliable datagram receive & dispatch loop (fast input, cursor, 0x19/0x1A audio RED, 0x1B/0x1C input bundle, 0x17/0x18 RTC)
//! 3. `vela-rtc` shard reassembly timeout sweep loop
//! 4. `vela-rtc` paced datagram TX + CWND-aware queue drain loop
//! 5. `vela-rtc` periodic `0x18` feedback loop
//! 6. `InputBundle` K=6 decorrelated retransmit loop

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use tokio::sync::{Notify, mpsc};
use vela_protocol::{
    AssetFrameHeader, AudioDatagram, AudioFrameDatagram, AudioFrameHeader, ControlMessage,
    CursorPositionDatagram, CursorUpdateHeader, DatagramKind, FastInputDatagram, FastInputPacket,
    InputAckDatagram, InputBundleDatagram, MEDIA_CAP_AUDIO_DATAGRAM_V1, RTC_MAX_DATAGRAM_BYTES,
    RtcCapabilitiesHeader, StillFrameHeader, UniStreamKind, VideoFeedbackDatagram,
    VideoFrameHeader,
};

use crate::congestion::{
    QUIC_DATAGRAM_BUFFER_BYTES, RtcCwndFloorSrttTracker, compute_gated_rtc_cwnd_floor_bytes,
    compute_video_datagram_queue_cap_bytes,
};
use crate::datagram_media::{
    AudioFreshSender, AudioRedReceiverState, InputBundleRxState, InputBundleTxState,
    is_newer_dgram_seq, reconcile_reliable_cursor_with_datagram,
};
use crate::framing::{
    BINARY_ASSET_HEAVY_THRESHOLD_BYTES, MAX_AUDIO_FRAME_BYTES, MAX_BINARY_ASSET_BYTES,
    MAX_CONCURRENT_BINARY_ASSET_READS, MAX_CONCURRENT_CURSOR_UPDATE_STREAMS,
    MAX_CONCURRENT_FAST_INPUT_STREAMS, MAX_CONCURRENT_HEAVY_ASSET_READS, MAX_CURSOR_IMAGE_BYTES,
    MAX_MEDIA_FRAME_BYTES, read_exact_into_incremental,
};
use crate::quic_types::QuicConn;
use crate::rtc;

/// Sentinel stored in `rtc_last_shard_elapsed_ms` when no `0x17` `VideoShard` has been observed yet.
pub(crate) const RTC_LAST_SHARD_NONE: u64 = u64::MAX;

/// Hands a reassembled `vela-rtc` video frame to `dgram_video_tx` without blocking `0x18`
/// TWCC/NACK feedback on disposable backlog: when the channel is full and the frame is
/// strictly disposable (non-keyframe), drops cleanly and emits `(gop_id, frame_id)` onto
/// `disposable_skip_tx`; reference P-frames and keyframes preserve GOP reference integrity.
pub(crate) async fn deliver_reassembled_rtc_frame(
    dgram_video_tx: &mpsc::Sender<(VideoFrameHeader, Bytes)>,
    disposable_skip_tx: &mpsc::Sender<(u32, u32)>,
    header: VideoFrameHeader,
    payload: Bytes,
) {
    match dgram_video_tx.try_send((header, payload)) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(item)) => {
            if item.0.is_disposable() && !item.0.is_keyframe() {
                let _ = disposable_skip_tx.try_send((item.0.gop_id, item.0.frame_id));
            } else {
                let _ = dgram_video_tx.send(item).await;
            }
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

pub(crate) struct SessionTaskInputs {
    pub(crate) conn: QuicConn,
    pub(crate) session_started_at: Instant,
    pub(crate) audio_tx: AudioFreshSender,
    pub(crate) video_tx: mpsc::Sender<(VideoFrameHeader, Bytes)>,
    pub(crate) still_tx: mpsc::Sender<(StillFrameHeader, Bytes)>,
    pub(crate) disposable_skip_tx: mpsc::Sender<(u32, u32)>,
    pub(crate) fast_input_tx: mpsc::Sender<(FastInputPacket, bool)>,
    pub(crate) injected_control_tx: mpsc::Sender<ControlMessage>,
    pub(crate) peer_media_flags: Arc<AtomicU32>,
    pub(crate) cursor_tx: mpsc::Sender<(CursorUpdateHeader, Bytes)>,
    pub(crate) asset_tx: mpsc::Sender<(AssetFrameHeader, Bytes)>,
    pub(crate) client_audio_tx: AudioFreshSender,
    pub(crate) rtc_caps_tx: mpsc::Sender<RtcCapabilitiesHeader>,
    pub(crate) input_bundle_tx: Arc<std::sync::Mutex<InputBundleTxState>>,
    pub(crate) input_bundle_rx: Arc<std::sync::Mutex<InputBundleRxState>>,
    pub(crate) input_bundle_rtx_notify: Arc<Notify>,
    pub(crate) latest_video_gop: Arc<AtomicU32>,
    pub(crate) rtc_peer_capable: Arc<AtomicBool>,
    pub(crate) pending_stream_roam_idr: Arc<AtomicBool>,
    pub(crate) rtc_sender: Arc<std::sync::Mutex<rtc::RtcSenderEngine>>,
    pub(crate) rtc_active_mode: Arc<AtomicBool>,
    pub(crate) rtc_pacer_rate_bps: Arc<AtomicU64>,
    pub(crate) rtc_receiver: Arc<std::sync::Mutex<rtc::RtcReceiverEngine>>,
    pub(crate) rtc_pacer_notify: Arc<Notify>,
    pub(crate) rtc_pacer_queue_delay_ms: Arc<AtomicU32>,
    pub(crate) rtc_cwnd_floor: Arc<AtomicU64>,
    pub(crate) rtc_cwnd_srtt_tracker: Arc<std::sync::Mutex<RtcCwndFloorSrttTracker>>,
    pub(crate) rtc_last_shard_elapsed_ms: Arc<AtomicU64>,
    pub(crate) rtc_estimated_jitter_us: Arc<AtomicU64>,
    pub(crate) path_epoch: Arc<AtomicU64>,
    pub(crate) abr_action_watch: Arc<crate::AbrActionWatch>,
}

pub(crate) struct SessionTaskHandles {
    pub(crate) demux_task: tokio::task::AbortHandle,
    pub(crate) dgram_task: tokio::task::AbortHandle,
    pub(crate) rtc_rx_task: tokio::task::AbortHandle,
    pub(crate) rtc_pacer_task: tokio::task::AbortHandle,
    pub(crate) rtc_feedback_task: tokio::task::AbortHandle,
    pub(crate) input_bundle_rtx_task: tokio::task::AbortHandle,
}

pub(crate) fn spawn_session_tasks(inputs: SessionTaskInputs) -> SessionTaskHandles {
    let SessionTaskInputs {
        conn,
        session_started_at,
        audio_tx,
        video_tx,
        still_tx,
        disposable_skip_tx,
        fast_input_tx,
        injected_control_tx,
        peer_media_flags,
        cursor_tx,
        asset_tx,
        client_audio_tx,
        rtc_caps_tx,
        input_bundle_tx,
        input_bundle_rx,
        input_bundle_rtx_notify,
        latest_video_gop,
        rtc_peer_capable,
        pending_stream_roam_idr,
        rtc_sender,
        rtc_active_mode,
        rtc_pacer_rate_bps,
        rtc_receiver,
        rtc_pacer_notify,
        rtc_pacer_queue_delay_ms,
        rtc_cwnd_floor,
        rtc_cwnd_srtt_tracker,
        rtc_last_shard_elapsed_ms,
        rtc_estimated_jitter_us,
        path_epoch,
        abr_action_watch,
    } = inputs;

    let rtc_feedback_notify = Arc::new(Notify::new());
    let last_dgram_cursor_pos = Arc::new(std::sync::Mutex::new(None::<(Instant, f32, f32, u16)>));
    let dgram_video_tx = video_tx.clone();
    let dgram_audio_tx = audio_tx.clone();
    let dgram_client_audio_tx = client_audio_tx.clone();
    let rx_disposable_skip_tx = disposable_skip_tx.clone();
    let demux_rtc_active_mode = rtc_active_mode.clone();

    // Single concurrent uni-stream accept/demux loop: immediately spawns lightweight readers
    // per incoming uni-stream so a 200KB video IDR NEVER delays 20ms Opus audio (0x03/0x08),
    // CursorUpdate (0x06), FastInput (0x05), or low-priority BinaryAsset (0x07).
    let demux_conn = conn.clone();
    let demux_latest_gop = latest_video_gop.clone();
    let demux_rtc_sender = rtc_sender.clone();
    let demux_rtc_receiver = rtc_receiver.clone();
    let demux_rtc_peer_capable = rtc_peer_capable.clone();
    let demux_pending_stream_roam_idr = pending_stream_roam_idr.clone();
    let demux_abr_watch = abr_action_watch.clone();
    let uni_fast_input_tx = fast_input_tx.clone();
    let uni_cursor_tx = cursor_tx.clone();
    let uni_dgram_cursor_pos = last_dgram_cursor_pos.clone();
    let binary_asset_sem = Arc::new(tokio::sync::Semaphore::new(
        MAX_CONCURRENT_BINARY_ASSET_READS,
    ));
    let heavy_asset_sem = Arc::new(tokio::sync::Semaphore::new(
        MAX_CONCURRENT_HEAVY_ASSET_READS,
    ));
    let fast_input_sem = Arc::new(tokio::sync::Semaphore::new(
        MAX_CONCURRENT_FAST_INPUT_STREAMS,
    ));
    let cursor_update_sem = Arc::new(tokio::sync::Semaphore::new(
        MAX_CONCURRENT_CURSOR_UPDATE_STREAMS,
    ));
    let demux_handle = tokio::spawn(async move {
        loop {
            let mut uni = match demux_conn.accept_uni().await {
                Ok(u) => u,
                Err(_) => break,
            };
            let audio_tx = audio_tx.clone();
            let video_tx = video_tx.clone();
            let still_tx = still_tx.clone();
            let disposable_skip_tx = disposable_skip_tx.clone();
            let fast_input_tx = uni_fast_input_tx.clone();
            let cursor_tx = uni_cursor_tx.clone();
            let dgram_cursor_pos = uni_dgram_cursor_pos.clone();
            let asset_tx = asset_tx.clone();
            let client_audio_tx = client_audio_tx.clone();
            let rtc_caps_tx = rtc_caps_tx.clone();
            let demux_rtc_sender = demux_rtc_sender.clone();
            let demux_rtc_receiver = demux_rtc_receiver.clone();
            let demux_rtc_active_mode = demux_rtc_active_mode.clone();
            let demux_rtc_peer_capable = demux_rtc_peer_capable.clone();
            let demux_pending_stream_roam_idr = demux_pending_stream_roam_idr.clone();
            let demux_abr_watch = demux_abr_watch.clone();
            let latest_gop = demux_latest_gop.clone();
            let binary_asset_sem = binary_asset_sem.clone();
            let heavy_asset_sem = heavy_asset_sem.clone();
            let fast_input_sem = fast_input_sem.clone();
            let cursor_update_sem = cursor_update_sem.clone();
            tokio::spawn(async move {
                let mut kind_byte = [0u8; 1];
                if uni.read_exact(&mut kind_byte).await.is_err() {
                    return;
                }
                let Ok(kind) = UniStreamKind::try_from(kind_byte[0]) else {
                    uni.stop(0);
                    return;
                };
                match kind {
                    UniStreamKind::VideoFrame => {
                        let mut hdr_buf = [0u8; VideoFrameHeader::WIRE_LEN];
                        if uni.read_exact(&mut hdr_buf).await.is_err() {
                            return;
                        }
                        let Ok(header) = VideoFrameHeader::decode_body(&hdr_buf) else {
                            return;
                        };
                        let min_gop = latest_gop.load(Ordering::Acquire);
                        if !header.is_keyframe() && header.gop_id < min_gop {
                            uni.stop(0);
                            return;
                        }
                        match uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await {
                            Ok(body) => {
                                let _ = video_tx.send((header, Bytes::from(body))).await;
                            }
                            Err(_) => {
                                // If a disposable non-reference frame stream was reset mid-flight,
                                // notify the reorder buffer immediately for 0ms zero-stall skip.
                                if header.is_disposable() {
                                    let _ = disposable_skip_tx
                                        .try_send((header.gop_id, header.frame_id));
                                }
                            }
                        }
                    }
                    UniStreamKind::StillFrame => {
                        if still_tx.is_closed() || still_tx.capacity() == 0 {
                            uni.stop(0);
                            return;
                        }
                        let mut hdr_buf = [0u8; StillFrameHeader::WIRE_LEN];
                        if uni.read_exact(&mut hdr_buf).await.is_err() {
                            return;
                        }
                        let Ok(header) = StillFrameHeader::decode_body(&hdr_buf) else {
                            uni.stop(0);
                            return;
                        };
                        let Ok(body) = uni.read_to_end(MAX_MEDIA_FRAME_BYTES).await else {
                            uni.stop(0);
                            return;
                        };
                        if still_tx.try_send((header, Bytes::from(body))).is_err() {
                            uni.stop(0);
                        }
                    }
                    UniStreamKind::AudioFrame => {
                        let mut hdr_buf = [0u8; AudioFrameHeader::WIRE_LEN];
                        if uni.read_exact(&mut hdr_buf).await.is_err() {
                            return;
                        }
                        let Ok(header) = AudioFrameHeader::decode_body(&hdr_buf) else {
                            return;
                        };
                        let Ok(body) = uni.read_to_end(MAX_AUDIO_FRAME_BYTES).await else {
                            uni.stop(0);
                            return;
                        };
                        let _ = audio_tx.send_fresh((header, Bytes::from(body)));
                    }
                    UniStreamKind::FastInput => {
                        let Ok(_fast_permit) = fast_input_sem.try_acquire_owned() else {
                            uni.stop(0);
                            return;
                        };
                        let mut buf = [0u8; FastInputPacket::WIRE_LEN];
                        while uni.read_exact(&mut buf).await.is_ok() {
                            if let Ok(pkt) = FastInputPacket::decode(&buf) {
                                // Reliable `0x05` carries cumulative `PointerDelta`, scroll,
                                // button/contact transitions, and stick/trigger zero releases;
                                // apply natural backpressure rather than silently dropping.
                                if fast_input_tx.send((pkt, true)).await.is_err() {
                                    uni.stop(0);
                                    break;
                                }
                            }
                        }
                    }
                    UniStreamKind::CursorUpdate => {
                        let Ok(_cursor_permit) = cursor_update_sem.try_acquire_owned() else {
                            uni.stop(0);
                            return;
                        };
                        let mut hdr_buf = [0u8; CursorUpdateHeader::WIRE_LEN];
                        while uni.read_exact(&mut hdr_buf).await.is_ok() {
                            let Ok((mut hdr, meta)) =
                                CursorUpdateHeader::decode_body_with_meta(&hdr_buf)
                            else {
                                uni.stop(0);
                                break;
                            };
                            let img_len = hdr.img_len as usize;
                            if img_len > MAX_CURSOR_IMAGE_BYTES {
                                uni.stop(0);
                                break;
                            }
                            let png = if img_len > 0 {
                                let mut img = Vec::new();
                                if read_exact_into_incremental(&mut uni, &mut img, img_len)
                                    .await
                                    .is_err()
                                {
                                    uni.stop(0);
                                    break;
                                }
                                if meta.has_sprite_echo_trailer {
                                    let mut echo_buf =
                                        [0u8; CursorUpdateHeader::SPRITE_ECHO_TRAILER_LEN];
                                    if uni.read_exact(&mut echo_buf).await.is_err() {
                                        uni.stop(0);
                                        break;
                                    }
                                    hdr.input_echo_seq = u16::from_be_bytes(echo_buf);
                                }
                                Bytes::from(img)
                            } else {
                                Bytes::new()
                            };
                            {
                                let mut pos_guard =
                                    dgram_cursor_pos.lock().unwrap_or_else(|e| e.into_inner());
                                reconcile_reliable_cursor_with_datagram(
                                    &mut hdr,
                                    !png.is_empty(),
                                    meta.is_settle,
                                    &mut pos_guard,
                                    Instant::now(),
                                );
                            }
                            match cursor_tx.try_send((hdr, png)) {
                                Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                                Err(mpsc::error::TrySendError::Closed(_)) => {
                                    uni.stop(0);
                                    break;
                                }
                            }
                        }
                    }
                    UniStreamKind::BinaryAsset => {
                        let mut hdr_buf = [0u8; AssetFrameHeader::WIRE_LEN];
                        if uni.read_exact(&mut hdr_buf).await.is_err() {
                            return;
                        }
                        let Ok(header) = AssetFrameHeader::decode_body(&hdr_buf) else {
                            uni.stop(0);
                            return;
                        };
                        let payload_len = header.payload_len as usize;
                        if payload_len > MAX_BINARY_ASSET_BYTES {
                            uni.stop(0);
                            return;
                        }
                        if asset_tx.is_closed() || asset_tx.capacity() == 0 {
                            uni.stop(0);
                            return;
                        }
                        let Ok(_asset_permit) = binary_asset_sem.try_acquire_owned() else {
                            uni.stop(0);
                            return;
                        };
                        let _heavy_permit = if payload_len > BINARY_ASSET_HEAVY_THRESHOLD_BYTES {
                            match heavy_asset_sem.try_acquire_owned() {
                                Ok(p) => Some(p),
                                Err(_) => {
                                    uni.stop(0);
                                    return;
                                }
                            }
                        } else {
                            None
                        };
                        let mut body = Vec::new();
                        if payload_len > 0
                            && read_exact_into_incremental(&mut uni, &mut body, payload_len)
                                .await
                                .is_err()
                        {
                            uni.stop(0);
                            return;
                        }
                        if asset_tx.try_send((header, Bytes::from(body))).is_err() {
                            uni.stop(0);
                        }
                    }
                    UniStreamKind::ClientAudioFrame => {
                        if client_audio_tx.is_closed() {
                            uni.stop(0);
                            return;
                        }
                        let mut hdr_buf = [0u8; AudioFrameHeader::WIRE_LEN];
                        if uni.read_exact(&mut hdr_buf).await.is_err() {
                            return;
                        }
                        let Ok(header) = AudioFrameHeader::decode_body(&hdr_buf) else {
                            uni.stop(0);
                            return;
                        };
                        let Ok(body) = uni.read_to_end(MAX_AUDIO_FRAME_BYTES).await else {
                            uni.stop(0);
                            return;
                        };
                        if client_audio_tx
                            .send_fresh((header, Bytes::from(body)))
                            .is_err()
                        {
                            uni.stop(0);
                        }
                    }
                    UniStreamKind::RtcCapabilities => {
                        let mut hdr_buf = [0u8; RtcCapabilitiesHeader::WIRE_LEN];
                        if uni.read_exact(&mut hdr_buf).await.is_err() {
                            uni.stop(0);
                            return;
                        }
                        let Ok(caps) = RtcCapabilitiesHeader::decode_body(&hdr_buf) else {
                            uni.stop(0);
                            return;
                        };
                        let (capable, active_rtc, exited_needs_idr, abr_seq, abr_action) = {
                            let mut sender =
                                demux_rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
                            sender.set_peer_capabilities_header(caps);
                            let abr_seq = demux_abr_watch.reserve_seq();
                            (
                                sender.router().is_peer_rtc_capable(),
                                sender.video_transport_mode() == rtc::VideoTransportMode::VelaRtc,
                                sender.take_pending_stream_exit_idr(),
                                abr_seq,
                                sender.current_abr_action(),
                            )
                        };
                        demux_rtc_receiver
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .set_peer_capabilities_header(caps);
                        demux_rtc_active_mode.store(active_rtc, Ordering::Relaxed);
                        if exited_needs_idr {
                            demux_pending_stream_roam_idr.store(true, Ordering::Release);
                        }
                        demux_rtc_peer_capable.store(capable, Ordering::Release);
                        demux_abr_watch.publish(abr_seq, abr_action);
                        let _ = rtc_caps_tx.try_send(caps);
                    }
                }
            });
        }
    });

    // Dedicated bounded channel + `rtc_rx_handle` task offloading `0x17 VideoShard` FEC decode
    // and reassembly off `dgram_handle`, so urgent `0x15`/`0x16`/`0x18`/`0x19`/`0x1A`/`0x1B`/`0x1C`
    // datagrams are ALWAYS drained with zero blocking behind `fec::decode_block`.
    let (rtc_shard_tx, mut rtc_shard_rx) = mpsc::channel::<(Bytes, Instant)>(512);

    // Concurrent QUIC unreliable datagram receive loop for urgent low-latency datagrams:
    // `0x15` FastInput, `0x16` CursorPosition, `0x18` VideoFeedback, `0x19`/`0x1A` Audio RED,
    // `0x1B` InputBundle, `0x1C` InputAck/Rumble, plus non-blocking handoff of `0x17` shards.
    let dgram_conn = conn.clone();
    let dgram_rtc_sender = rtc_sender.clone();
    let dgram_rtc_active_mode = rtc_active_mode.clone();
    let dgram_rtc_pacer_rate_bps = rtc_pacer_rate_bps.clone();
    let dgram_pacer_notify = rtc_pacer_notify.clone();
    let dgram_cwnd_floor = rtc_cwnd_floor.clone();
    let dgram_srtt_tracker = rtc_cwnd_srtt_tracker.clone();
    let dgram_cursor_pos = last_dgram_cursor_pos.clone();
    let dgram_path_epoch = path_epoch.clone();
    let dgram_abr_watch = abr_action_watch;
    let dgram_peer_media_flags = peer_media_flags.clone();
    let dgram_input_bundle_tx = input_bundle_tx.clone();
    let dgram_input_bundle_rx = input_bundle_rx.clone();
    let dgram_injected_control_tx = injected_control_tx.clone();
    let dgram_handle = tokio::spawn(async move {
        let mut last_fast_seq: Option<u32> = None;
        let mut last_cursor_seq: Option<u32> = None;
        let mut last_audio_seq: Option<u32> = None;
        let mut audio_red_rx = AudioRedReceiverState::default();
        let mut client_audio_red_rx = AudioRedReceiverState::default();
        while let Ok(dgram) = dgram_conn.read_datagram().await {
            let Some(&kind_byte) = dgram.first() else {
                continue;
            };
            match DatagramKind::try_from(kind_byte) {
                Ok(DatagramKind::FastInput) => {
                    if let Ok(dg) = FastInputDatagram::decode(&dgram)
                        && is_newer_dgram_seq(dg.seq, last_fast_seq)
                    {
                        last_fast_seq = Some(dg.seq);
                        let _ = fast_input_tx.try_send((dg.packet, false));
                    }
                }
                Ok(DatagramKind::CursorPosition) => {
                    if let Ok(dg) = CursorPositionDatagram::decode(&dgram)
                        && is_newer_dgram_seq(dg.seq, last_cursor_seq)
                    {
                        last_cursor_seq = Some(dg.seq);
                        {
                            let mut pos_guard =
                                dgram_cursor_pos.lock().unwrap_or_else(|e| e.into_inner());
                            if dg.header.visible {
                                *pos_guard = Some((
                                    Instant::now(),
                                    dg.header.x_norm,
                                    dg.header.y_norm,
                                    dg.header.input_echo_seq,
                                ));
                            } else {
                                *pos_guard = None;
                            }
                        }
                        let _ = cursor_tx.try_send((dg.header, Bytes::new()));
                    }
                }
                Ok(DatagramKind::VideoShard) => {
                    // Stamp arrival immediately before channel handoff so TWCC `recv_ts_us`
                    // preserves exact network arrival timing without scheduling jitter.
                    let _ = rtc_shard_tx.try_send((dgram, Instant::now()));
                }
                Ok(DatagramKind::RtcProbePad) => {
                    // Disposable 0x1D probe pad: preserve exact network arrival timestamp on the
                    // same ordered queue as 0x17 shards; receiver counts bytes/TWCC/settled loss
                    // and never feeds it to reassembly/decoder/NACK/PLI.
                    let _ = rtc_shard_tx.try_send((dgram, Instant::now()));
                }
                Ok(DatagramKind::VideoFeedback) => {
                    if let Ok(fb) = VideoFeedbackDatagram::decode(&dgram) {
                        let fb_epoch = dgram_path_epoch.load(Ordering::Acquire);
                        let now = Instant::now();
                        let srtt = dgram_conn.rtt();
                        let srtt_jumped_2x = dgram_srtt_tracker
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .observe(now, srtt);
                        let (abr_seq, abr_action, has_pending, active_rtc, pacing_bps, cwnd_floor) = {
                            let mut sender =
                                dgram_rtc_sender.lock().unwrap_or_else(|e| e.into_inner());
                            let action = sender.on_feedback_for_epoch(fb_epoch, &fb, now, srtt);
                            let abr_seq = dgram_abr_watch.reserve_seq();
                            let tel = sender.telemetry();
                            let active = tel.mode == rtc::VideoTransportMode::VelaRtc;
                            let bps = sender.base_pacer_rate_bps();
                            let floor = compute_gated_rtc_cwnd_floor_bytes(
                                active,
                                bps,
                                srtt,
                                tel.bandwidth_usage,
                                tel.active_loss_rate(),
                                srtt_jumped_2x,
                            );
                            (
                                abr_seq,
                                action,
                                sender.next_send_deadline().is_some(),
                                active,
                                bps,
                                floor,
                            )
                        };
                        dgram_abr_watch.publish(abr_seq, abr_action);
                        dgram_rtc_active_mode.store(active_rtc, Ordering::Relaxed);
                        dgram_rtc_pacer_rate_bps.store(pacing_bps, Ordering::Relaxed);
                        dgram_cwnd_floor.store(cwnd_floor, Ordering::Relaxed);
                        if has_pending {
                            dgram_pacer_notify.notify_one();
                        }
                    }
                }
                Ok(DatagramKind::AudioFrame) => {
                    let prefer_v5_red = (dgram_peer_media_flags.load(Ordering::Acquire)
                        & MEDIA_CAP_AUDIO_DATAGRAM_V1)
                        != 0;
                    let mut delivered = false;
                    if prefer_v5_red && let Ok(dg) = AudioDatagram::decode_bytes(&dgram) {
                        let frames = audio_red_rx.on_datagram(dg, Instant::now());
                        for item in frames {
                            let _ = dgram_audio_tx.send_fresh(item);
                        }
                        delivered = true;
                    }
                    if !delivered {
                        if let Ok(dg) = AudioFrameDatagram::decode_bytes(dgram.clone())
                            && is_newer_dgram_seq(dg.seq, last_audio_seq)
                        {
                            // Zero-RTT redundancy recovery for v0.8.7 GA `0x19` audio:
                            // whenever >=1 packet was dropped (`gap in 2..=64`) and `prev_opus`
                            // is present, emit the recovered `seq - 1` frame ahead of
                            // `curr_opus` in exact seq order.
                            if let Some(prev_seq) = last_audio_seq {
                                let gap = dg.seq.wrapping_sub(prev_seq);
                                if (2..=64).contains(&gap) && dg.has_prev() {
                                    let _ = dgram_audio_tx.send_fresh((
                                        dg.prev_audio_frame_header(),
                                        dg.prev_opus.clone(),
                                    ));
                                }
                            }
                            last_audio_seq = Some(dg.seq);
                            let _ = dgram_audio_tx
                                .send_fresh((dg.to_audio_frame_header(), dg.curr_opus));
                        } else if !prefer_v5_red && let Ok(dg) = AudioDatagram::decode_bytes(&dgram)
                        {
                            let frames = audio_red_rx.on_datagram(dg, Instant::now());
                            for item in frames {
                                let _ = dgram_audio_tx.send_fresh(item);
                            }
                        }
                    }
                }
                Ok(DatagramKind::ClientAudioFrame) => {
                    if let Ok(dg) = AudioDatagram::decode_bytes(&dgram) {
                        let frames = client_audio_red_rx.on_datagram(dg, Instant::now());
                        for item in frames {
                            let _ = dgram_client_audio_tx.send_fresh(item);
                        }
                    }
                }
                Ok(DatagramKind::InputBundle) => {
                    if let Ok(bundle) = InputBundleDatagram::decode(&dgram) {
                        let (fast_pkts, controls, ack_opt) = dgram_input_bundle_rx
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .on_bundle(bundle);
                        for pkt in fast_pkts {
                            let _ = fast_input_tx.try_send(pkt);
                        }
                        for ctrl in controls {
                            let _ = dgram_injected_control_tx.try_send(ctrl);
                        }
                        if let Some(ack) = ack_opt {
                            let mut wire = [0u8; InputAckDatagram::WIRE_LEN];
                            if ack.encode(&mut wire).is_ok() {
                                let _ = dgram_conn.send_datagram(Bytes::copy_from_slice(&wire));
                            }
                        }
                    }
                }
                Ok(DatagramKind::InputAck) => {
                    if let Ok(ack) = InputAckDatagram::decode(&dgram) {
                        dgram_input_bundle_tx
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .on_ack(&ack);
                        if let Some(r) = ack.rumble {
                            let _ =
                                dgram_injected_control_tx.try_send(ControlMessage::GamepadRumble {
                                    slot: r.slot,
                                    large_motor: r.low_freq,
                                    small_motor: r.high_freq,
                                    duration_ms: r.duration_ms,
                                });
                        }
                    }
                }
                Err(_) => {}
            }
        }
    });

    // Dedicated `0x17 VideoShard` FEC reassembly task decoupled from `dgram_handle`.
    let rx_conn = conn.clone();
    let rx_rtc_receiver = rtc_receiver.clone();
    let rx_fb_notify = rtc_feedback_notify.clone();
    let rx_last_shard_elapsed_ms = rtc_last_shard_elapsed_ms.clone();
    let rx_estimated_jitter_us = rtc_estimated_jitter_us.clone();
    let rtc_rx_handle = tokio::spawn(async move {
        while let Some((dgram, recv_now)) = rtc_shard_rx.recv().await {
            let elapsed_ms = recv_now
                .saturating_duration_since(session_started_at)
                .as_millis()
                .min((RTC_LAST_SHARD_NONE - 1) as u128) as u64;
            rx_last_shard_elapsed_ms.store(elapsed_ms, Ordering::Relaxed);
            let (reassembled, prepared_fb, jitter_us) = {
                let mut rx = rx_rtc_receiver.lock().unwrap_or_else(|e| e.into_inner());
                let frame = if dgram.first().copied() == Some(DatagramKind::RtcProbePad as u8) {
                    let _ = rx.on_probe_pad_bytes(dgram, recv_now);
                    None
                } else {
                    rx.on_shard_bytes(dgram, recv_now).ok().flatten()
                };
                let fb = rx
                    .prepare_feedback_datagram(Instant::now(), rx_conn.rtt())
                    .ok()
                    .flatten();
                let jitter_us = rx.estimated_jitter().as_micros().min(u64::MAX as u128) as u64;
                (frame, fb, jitter_us)
            };
            rx_estimated_jitter_us.store(jitter_us, Ordering::Relaxed);
            if let Some(prepared) = prepared_fb {
                match rx_conn.send_datagram(prepared.bytes) {
                    Ok(()) => {
                        let mut rx = rx_rtc_receiver.lock().unwrap_or_else(|e| e.into_inner());
                        rx.commit_feedback(prepared.token);
                    }
                    Err(err) => {
                        tracing::debug!(
                            "vela-rtc 0x18 feedback send_datagram failed; preserving NACK/PLI state: {err}"
                        );
                    }
                }
            }
            rx_fb_notify.notify_one();
            if let Some(frame) = reassembled {
                deliver_reassembled_rtc_frame(
                    &dgram_video_tx,
                    &rx_disposable_skip_tx,
                    frame.header,
                    frame.payload,
                )
                .await;
            }
        }
    });

    // Background `vela-rtc` Micro-Burst pacer loop: sleeps completely idle (0 wakeups) on LAN
    // `StreamPerFrame` sessions, waking only when `VelaRtc` enqueues video shards or urgent NACKs.
    let pacer_conn = conn.clone();
    let pacer_sender = rtc_sender.clone();
    let pacer_active_mode = rtc_active_mode;
    let pacer_rate_bps_atomic = rtc_pacer_rate_bps;
    let pacer_notify = rtc_pacer_notify.clone();
    let pacer_delay_ms = rtc_pacer_queue_delay_ms.clone();
    let pacer_cwnd_floor = rtc_cwnd_floor.clone();
    let pacer_srtt_tracker = rtc_cwnd_srtt_tracker.clone();
    let rtc_pacer_handle = tokio::spawn(async move {
        let mut backpressure_backoff_us = 250u64;
        let mut ready_batch = Vec::with_capacity(16);
        loop {
            if pacer_conn.is_closed() {
                pacer_delay_ms.store(0, Ordering::Relaxed);
                pacer_cwnd_floor.store(0, Ordering::Relaxed);
                break;
            }
            let now = Instant::now();
            let srtt = pacer_conn.rtt();
            let srtt_jumped_2x = pacer_srtt_tracker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .observe(now, srtt);
            // Protect `FastInput (0x15)` / `CursorPosition (0x16)` / `VideoFeedback (0x18)`
            // AND prevent `noq-proto` 12 KB bursts inside QUIC's raw FIFO datagram buffer.
            let queue_cap = compute_video_datagram_queue_cap_bytes(pacer_conn.cwnd_bytes());
            let min_free = QUIC_DATAGRAM_BUFFER_BYTES.saturating_sub(queue_cap);
            let free_space = pacer_conn.datagram_send_buffer_space();
            if free_space < min_free {
                let cwnd_floor = {
                    let active_rtc = pacer_active_mode.load(Ordering::Relaxed);
                    if active_rtc {
                        let sender = pacer_sender.lock().unwrap_or_else(|e| e.into_inner());
                        let tel = sender.telemetry();
                        compute_gated_rtc_cwnd_floor_bytes(
                            true,
                            pacer_rate_bps_atomic.load(Ordering::Relaxed),
                            srtt,
                            tel.bandwidth_usage,
                            tel.active_loss_rate(),
                            srtt_jumped_2x,
                        )
                    } else {
                        0
                    }
                };
                pacer_cwnd_floor.store(cwnd_floor, Ordering::Relaxed);
                // Event-driven wakeup with bounded adaptive backoff (250us -> 2ms cap)
                // instead of blind 1ms sleep spinning.
                let wait = Duration::from_micros(backpressure_backoff_us);
                backpressure_backoff_us = (backpressure_backoff_us * 2).min(2_000);
                tokio::select! {
                    _ = pacer_notify.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                }
                continue;
            }
            backpressure_backoff_us = 250;
            let max_batch =
                ((free_space - min_free) / vela_protocol::RTC_MAX_DATAGRAM_BYTES).clamp(1, 16);
            // Stage paced datagrams WITHOUT burning `transport_seq` or recording them in
            // `sent_packet_ring` until QUIC `send_datagram` actually admits them.
            {
                let mut sender = pacer_sender.lock().unwrap_or_else(|e| e.into_inner());
                if sender
                    .prepare_tx_batch_into(max_batch, Instant::now(), &mut ready_batch)
                    .is_err()
                {
                    ready_batch.clear();
                }
            }

            let mut admitted_count = 0usize;
            for pkt in &ready_batch {
                match pacer_conn.send_datagram(pkt.wire.clone()) {
                    Ok(()) => admitted_count += 1,
                    Err(_) => {
                        if pacer_conn.is_closed() {
                            return;
                        }
                        break;
                    }
                }
            }
            let hit_backpressure = admitted_count < ready_batch.len();

            let (active_rtc, pacing_bps, cwnd_floor, next_deadline, queued_delay_ms) = {
                let mut sender = pacer_sender.lock().unwrap_or_else(|e| e.into_inner());
                let commit_now = Instant::now();
                for pkt in ready_batch.drain(..admitted_count) {
                    sender.commit_admitted_datagram(pkt, commit_now);
                }
                if !ready_batch.is_empty() {
                    sender.requeue_backpressured_drain(ready_batch.drain(..), commit_now);
                }
                let tel = sender.telemetry();
                let active = tel.mode == rtc::VideoTransportMode::VelaRtc;
                let bps = sender.base_pacer_rate_bps();
                let floor = compute_gated_rtc_cwnd_floor_bytes(
                    active,
                    bps,
                    srtt,
                    tel.bandwidth_usage,
                    tel.active_loss_rate(),
                    srtt_jumped_2x,
                );
                let deadline = sender.next_send_deadline();
                let delay_ms = sender.pacer_ingress_backlog_delay_ms();
                (active, bps, floor, deadline, delay_ms)
            };
            pacer_active_mode.store(active_rtc, Ordering::Relaxed);
            pacer_rate_bps_atomic.store(pacing_bps, Ordering::Relaxed);
            pacer_cwnd_floor.store(cwnd_floor, Ordering::Relaxed);
            pacer_delay_ms.store(queued_delay_ms, Ordering::Relaxed);

            if hit_backpressure {
                let wait = Duration::from_micros(backpressure_backoff_us);
                backpressure_backoff_us = (backpressure_backoff_us * 2).min(2_000);
                tokio::select! {
                    _ = pacer_notify.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                }
                continue;
            }

            match next_deadline {
                Some(deadline) => {
                    let now = Instant::now();
                    if deadline <= now {
                        tokio::task::yield_now().await;
                    } else {
                        tokio::select! {
                            _ = pacer_notify.notified() => {}
                            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
                        }
                    }
                }
                None => {
                    pacer_notify.notified().await;
                }
            }
        }
    });

    // Event-driven 5ms decorrelated retransmit task for unacked `0x1B InputBundle` edges:
    // sleeps completely idle (0 wakeups) until an edge is pushed, and sends 0 extra packets
    // on clean LAN when `0x1C InputAck` retires the edge before the 5ms deadline.
    let bundle_rtx_conn = conn.clone();
    let bundle_rtx_state = input_bundle_tx.clone();
    let bundle_rtx_notify = input_bundle_rtx_notify.clone();
    let input_bundle_rtx_handle = tokio::spawn(async move {
        loop {
            if bundle_rtx_conn.is_closed() {
                break;
            }
            let deadline = bundle_rtx_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next_deadline();
            let Some(due) = deadline else {
                bundle_rtx_notify.notified().await;
                continue;
            };
            let now = Instant::now();
            if due > now {
                tokio::select! {
                    _ = bundle_rtx_notify.notified() => continue,
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {}
                }
            }
            if bundle_rtx_conn.is_closed() {
                break;
            }
            let due_bundle = bundle_rtx_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .build_decorrelated_if_due(Instant::now(), 0);
            if let Some(bundle) = due_bundle
                && bundle_rtx_conn
                    .max_datagram_size()
                    .is_some_and(|max| bundle.wire_len() <= max.min(RTC_MAX_DATAGRAM_BYTES))
            {
                let mut buf = BytesMut::with_capacity(bundle.wire_len());
                if bundle.encode(&mut buf).is_ok() {
                    let _ = bundle_rtx_conn.send_datagram(buf.freeze());
                }
            }
        }
    });

    // Background `vela-rtc` receiver feedback timer: sleeps completely idle until `0x17` shards
    // arrive, then drives periodic NACK/PLI/TWCC timers even during sender pauses or tail loss.
    let fb_conn = conn.clone();
    let fb_receiver = rtc_receiver.clone();
    let fb_notify = rtc_feedback_notify;
    let fb_last_shard_elapsed_ms = rtc_last_shard_elapsed_ms;
    let rtc_feedback_handle = tokio::spawn(async move {
        loop {
            if fb_conn.is_closed() {
                break;
            }
            let now_elapsed_ms = session_started_at.elapsed().as_millis() as u64;
            let last_shard_ms = fb_last_shard_elapsed_ms.load(Ordering::Relaxed);
            let is_active = (last_shard_ms != RTC_LAST_SHARD_NONE
                && now_elapsed_ms.saturating_sub(last_shard_ms) < 1_000)
                || fb_receiver
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .has_pending_pli_retry();
            if !is_active {
                fb_notify.notified().await;
                continue;
            }
            tokio::select! {
                _ = fb_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if fb_conn.is_closed() {
                break;
            }
            let prepared_fb = {
                let mut rx = fb_receiver.lock().unwrap_or_else(|e| e.into_inner());
                rx.prepare_feedback_datagram(Instant::now(), fb_conn.rtt())
                    .ok()
                    .flatten()
            };
            if let Some(prepared) = prepared_fb {
                match fb_conn.send_datagram(prepared.bytes) {
                    Ok(()) => {
                        let mut rx = fb_receiver.lock().unwrap_or_else(|e| e.into_inner());
                        rx.commit_feedback(prepared.token);
                    }
                    Err(err) => {
                        tracing::debug!(
                            "vela-rtc periodic 0x18 feedback send_datagram failed; preserving NACK/PLI state: {err}"
                        );
                    }
                }
            }
        }
    });

    SessionTaskHandles {
        demux_task: demux_handle.abort_handle(),
        dgram_task: dgram_handle.abort_handle(),
        rtc_rx_task: rtc_rx_handle.abort_handle(),
        rtc_pacer_task: rtc_pacer_handle.abort_handle(),
        rtc_feedback_task: rtc_feedback_handle.abort_handle(),
        input_bundle_rtx_task: input_bundle_rtx_handle.abort_handle(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::congestion::build_transport_config;
    use crate::framing::MAX_INCOMING_FILE_BYTES;
    use crate::framing::{TEMP_FILE_SEQ, ensure_safe_dest_dir};
    use crate::quic_types::QuicRecvStream;
    use crate::tls::{self, HostIdentity};
    use crate::{ReceivedMedia, VelaServer, VelaSession, connect_race};
    use bytes::BytesMut;
    use quinn::Endpoint;
    use vela_protocol::FileStreamHeader;
    use vela_protocol::{
        FastInputOp, VIDEO_FLAG_KEYFRAME, VideoCodec, decode_control, encode_control,
    };

    #[tokio::test]
    async fn uni_stream_demux_handles_520_unpolled_binary_assets_and_truncated_8mib_header() {
        use vela_protocol::{AssetKind, AudioCodec};

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept");
            let _ = sess.recv_control().await.unwrap();

            // 1. FIRST (while asset_tx is completely empty!) send a truncated BinaryAsset header
            //    claiming full MAX_BINARY_ASSET_BYTES (8 MiB) followed immediately by stream EOF
            //    (0 payload bytes) -> exercises `read_exact_into_incremental` without allocating 8 MiB!
            {
                let mut uni = sess.conn.open_uni().await.unwrap();
                let mut head = BytesMut::new();
                AssetFrameHeader {
                    asset_kind: AssetKind::WindowThumbnail,
                    asset_id: 9999,
                    flags: 0,
                    payload_len: MAX_BINARY_ASSET_BYTES as u32,
                }
                .encode(&mut head);
                uni.write_all(&head).await.unwrap();
                uni.finish();
            }

            // 2. Flood 520 BinaryAsset (0x07) streams (> max_concurrent_uni_streams = 512)
            //    to a client that NEVER polls recv_binary_asset().
            for i in 0..520u64 {
                // Streams dropped via STOP_SENDING may return write error on large payloads,
                // so ignore per-asset send errors on shed streams.
                let _ = sess
                    .send_binary_asset(
                        AssetFrameHeader {
                            asset_kind: AssetKind::AppIcon,
                            asset_id: i,
                            flags: 0,
                            payload_len: 0,
                        },
                        Bytes::from_static(b"tiny-icon-bytes"),
                    )
                    .await;
            }

            // 3. Send real AudioFrame (0x03) + VideoFrame (0x01) — MUST be delivered promptly!
            sess.send_audio_frame(
                AudioFrameHeader {
                    seq: 42,
                    pts_us: 100_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"TIMELY_OPUS_AFTER_520_ASSETS"),
            )
            .await
            .expect("send audio after 520 unpolled BinaryAssets");

            sess.send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 0,
                    pts_us: 116_666,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                Bytes::from_static(b"TIMELY_VIDEO_AFTER_520_ASSETS"),
            )
            .await
            .expect("send video after 520 unpolled BinaryAssets");

            tokio::time::sleep(Duration::from_millis(150)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        // Client deliberately NEVER calls recv_binary_asset()!
        let mut got_audio = false;
        let mut got_video = false;
        while !(got_audio && got_video) {
            match tokio::time::timeout(Duration::from_secs(3), client.recv_media())
                .await
                .expect("AudioFrame & VideoFrame must arrive promptly despite 520 unpolled BinaryAssets")
                .expect("recv_media")
            {
                ReceivedMedia::Audio { header, payload } => {
                    assert_eq!(header.seq, 42);
                    assert_eq!(&payload[..], b"TIMELY_OPUS_AFTER_520_ASSETS");
                    got_audio = true;
                }
                ReceivedMedia::Video { header, payload } => {
                    assert_eq!((header.gop_id, header.frame_id), (1, 0));
                    assert_eq!(&payload[..], b"TIMELY_VIDEO_AFTER_520_ASSETS");
                    got_video = true;
                }
                ReceivedMedia::Still { .. } => {}
            }
        }
        assert!(got_audio && got_video);
        client.close();
        srv_task.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn accept_file_stream_rejects_symlink_dest_dir() {
        let temp_root = std::env::temp_dir().join(format!(
            "vela_symlink_dest_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let real_target = temp_root.join("real_target");
        let symlink_dest = temp_root.join("evil_link");
        let src_file = temp_root.join("payload.bin");
        std::fs::create_dir_all(&real_target).unwrap();
        std::os::unix::fs::symlink(&real_target, &symlink_dest).unwrap();
        std::fs::write(&src_file, b"must-not-write-through-symlink").unwrap();

        // Direct unit check on ensure_safe_dest_dir (both direct symlink and nested non-existent subdir)
        assert!(ensure_safe_dest_dir(&symlink_dest).is_err());
        assert!(ensure_safe_dest_dir(&symlink_dest.join("nested").join("dst")).is_err());

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let symlink_srv = symlink_dest.clone();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.unwrap();
            let _ = sess.recv_control().await.unwrap();
            let err = sess
                .accept_file_stream(&symlink_srv)
                .await
                .expect_err("accept_file_stream must reject symlink dest_dir");
            assert!(
                err.to_string().contains("symlink") || err.to_string().contains("reparse"),
                "unexpected error: {err}"
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        assert!(client.send_file_stream(77, &src_file).await.is_err());

        srv_task.await.unwrap();
        assert_eq!(
            std::fs::read_dir(&real_target).unwrap().count(),
            0,
            "zero files may be written through symlink dest_dir"
        );
        client.close();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn persistent_cursor_and_fast_input_survive_saturation_and_shed_flooded_streams() {
        use vela_protocol::AudioCodec;

        // Verify `read_exact_into_incremental` future stays compact (no 16 KiB stack array
        // bloating every 120fps VideoFrame/AudioFrame demux task).
        fn assert_compact_future<'a, 'b, F: std::future::Future>(
            _: fn(&'a mut QuicRecvStream, &'b mut Vec<u8>, usize) -> F,
        ) {
            assert!(
                std::mem::size_of::<F>() < 1024,
                "read_exact_into_incremental future must not hold a 16 KiB stack buffer (got {} bytes)",
                std::mem::size_of::<F>()
            );
        }
        assert_compact_future(read_exact_into_incremental);

        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let (drained_cursor_tx, drained_cursor_rx) = tokio::sync::oneshot::channel::<()>();
        let (drained_fast_tx, drained_fast_rx) = tokio::sync::oneshot::channel::<()>();
        let (flood_done_tx, flood_done_rx) = tokio::sync::oneshot::channel::<()>();

        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept");
            let _ = sess.recv_control().await.unwrap();

            // 1. Burst 80 reliable PNG CursorUpdates (> cursor_tx cap 64) while client pauses polling
            for i in 0..80u64 {
                sess.send_cursor_update(
                    CursorUpdateHeader {
                        visible: true,
                        hot_x: 1,
                        hot_y: 1,
                        width: 16,
                        height: 16,
                        x_norm: 0.5,
                        y_norm: 0.5,
                        shape_hash: i,
                        img_len: 4,
                        in_bounds: true,
                        input_echo_seq: 0,
                    },
                    Bytes::from_static(b"\x89PNG"),
                )
                .await
                .expect("burst cursor update");
            }
            // Wait for client to drain the 64 buffered updates, then verify the SAME persistent
            // 0x06 stream is still alive for update #81!
            drained_cursor_rx.await.unwrap();
            sess.send_cursor_update(
                CursorUpdateHeader {
                    visible: true,
                    hot_x: 2,
                    hot_y: 3,
                    width: 16,
                    height: 16,
                    x_norm: 0.75,
                    y_norm: 0.25,
                    shape_hash: 0xDEAD_BEEF,
                    img_len: 4,
                    in_bounds: true,
                    input_echo_seq: 0,
                },
                Bytes::from_static(b"LIVE"),
            )
            .await
            .expect("persistent CursorUpdate stream must stay alive after transient Full");

            // 2. Receive 256 buffered FastInput Scroll packets after client burst 270 (> cap 256),
            //    then signal client to send packet #271 and verify the persistent 0x05 stream survived.
            let mut count = 0usize;
            while count < 256 {
                let _ = tokio::time::timeout(Duration::from_secs(2), sess.recv_fast_input())
                    .await
                    .unwrap()
                    .unwrap();
                count += 1;
            }
            let _ = drained_fast_tx.send(());
            // Keep reading until sentinel packet `aux == 0xBEEF` arrives on the same persistent stream.
            loop {
                let pkt = tokio::time::timeout(Duration::from_secs(2), sess.recv_fast_input())
                    .await
                    .expect("persistent FastInput stream must stay alive after transient Full")
                    .unwrap();
                if pkt.aux == 0xBEEF {
                    break;
                }
            }

            // 3. Wait for rogue client to flood 520 extra FastInput uni-streams, then verify BOTH
            //    client->server uni-stream delivery (ClientAudioFrame) AND server->client AudioFrame
            //    remain completely healthy.
            flood_done_rx.await.unwrap();
            let (mic_hdr, mic_bytes) = tokio::time::timeout(
                Duration::from_secs(2),
                sess.recv_client_audio_frame(),
            )
            .await
            .expect(
                "client->server ClientAudioFrame must arrive after 520 flooded FastInput streams",
            )
            .unwrap();
            assert_eq!(mic_hdr.seq, 77);
            assert_eq!(&mic_bytes[..], b"MIC_AFTER_FAST_INPUT_FLOOD");
            sess.send_audio_frame(
                AudioFrameHeader {
                    seq: 99,
                    pts_us: 500_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"AUDIO_AFTER_FAST_INPUT_FLOOD"),
            )
            .await
            .expect("send audio after FastInput flood");

            tokio::time::sleep(Duration::from_millis(100)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        // Give server's 80-update cursor burst time to saturate cursor_tx (cap 64)
        tokio::time::sleep(Duration::from_millis(60)).await;
        for _ in 0..64 {
            let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
                .await
                .unwrap()
                .unwrap();
        }
        let _ = drained_cursor_tx.send(());
        loop {
            let (hdr, png) =
                tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
                    .await
                    .expect("CursorUpdate #81 must arrive on surviving persistent 0x06 stream")
                    .unwrap();
            if hdr.shape_hash == 0xDEAD_BEEF {
                assert_eq!(&png[..], b"LIVE");
                break;
            }
        }

        // Burst 270 reliable Scroll FastInput packets (> fast_input_tx cap 256)
        for i in 0..270u16 {
            client
                .send_fast_input(FastInputPacket {
                    op: FastInputOp::Scroll as u8,
                    flags: 0,
                    aux: i,
                    f0: 0.0,
                    f1: 1.0,
                    f2: 0.0,
                    f3: 0.0,
                    f4: 0.0,
                })
                .await
                .expect("burst fast input");
        }
        drained_fast_rx.await.unwrap();
        client
            .send_fast_input(FastInputPacket {
                op: FastInputOp::Scroll as u8,
                flags: 0,
                aux: 0xBEEF,
                f0: 0.0,
                f1: -1.0,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            })
            .await
            .expect("persistent FastInput stream must stay alive after transient Full");

        // Hold the remaining (MAX_CONCURRENT_FAST_INPUT_STREAMS - 1) permits open (1 is already
        // held by `client.fast_input_send`), then flood 520 excess raw FastInput (0x05) streams:
        // server MUST immediately shed every excess stream with STOP_SENDING(0), and dropping
        // each shed stream replenishes QUIC MAX_STREAMS so all 520 + ClientAudioFrame succeed!
        let mut held_fast_streams = Vec::new();
        for _ in 0..(MAX_CONCURRENT_FAST_INPUT_STREAMS - 1) {
            let mut uni = client.conn.open_uni().await.unwrap();
            uni.write_all(&[UniStreamKind::FastInput as u8])
                .await
                .unwrap();
            held_fast_streams.push(uni);
        }
        // Let server demuxer acquire all 4 FastInput permits
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Verify an excess FastInput stream immediately receives STOP_SENDING(0) from server
        {
            let mut excess = client.conn.open_uni().await.unwrap();
            excess
                .write_all(&[UniStreamKind::FastInput as u8])
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), excess.stopped())
                .await
                .expect("excess FastInput stream (> 4 concurrent) must receive STOP_SENDING(0)");
        }

        // Flood 520 excess FastInput streams (exceeding max_concurrent_uni_streams = 512)
        for _ in 0..520 {
            let mut uni = tokio::time::timeout(Duration::from_secs(2), client.conn.open_uni())
                .await
                .expect("flooded FastInput streams must be shed so uni-stream quota never exhausts")
                .unwrap();
            let _ = uni.write_all(&[UniStreamKind::FastInput as u8]).await;
            uni.finish();
        }
        let _ = flood_done_tx.send(());
        client
            .send_client_audio_frame(
                AudioFrameHeader {
                    seq: 77,
                    pts_us: 400_000,
                    sample_rate: 48_000,
                    channels: 1,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"MIC_AFTER_FAST_INPUT_FLOOD"),
            )
            .await
            .expect(
                "client->server ClientAudioFrame must succeed after 520 flooded FastInput streams",
            );

        match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .expect("AudioFrame must arrive promptly after 520 flooded FastInput streams")
            .unwrap()
        {
            ReceivedMedia::Audio { header, payload } => {
                assert_eq!(header.seq, 99);
                assert_eq!(&payload[..], b"AUDIO_AFTER_FAST_INPUT_FLOOD");
            }
            other => panic!("expected AudioFrame, got {other:?}"),
        }

        drop(held_fast_streams);
        client.close();
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn rtc_capabilities_0x09_stream_survives_strict_legacy_v07_host_and_activates_v08_peer() {
        use vela_protocol::{Orientation, PROTOCOL_VERSION, VIDEO_FLAG_KEYFRAME, VideoCodec};

        tls::install_crypto_provider();
        let identity = HostIdentity::generate_ephemeral().unwrap();
        let fp: String = identity
            .fingerprint
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut server_config = tls::build_server_config(&identity).unwrap();
        server_config.transport_config(build_transport_config());
        let legacy_ep = Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let legacy_addr = legacy_ep.local_addr().unwrap();

        let stopped_unknown_uni = Arc::new(AtomicBool::new(false));
        let saw_discriminant_59 = Arc::new(AtomicBool::new(false));
        let stopped_flag = stopped_unknown_uni.clone();
        let saw_59_flag = saw_discriminant_59.clone();

        // Simulate a strict legacy v0.7.4 host:
        // - Unknown uni-stream kind 0x09 is dropped via `uni.stop(0)` (exact v0.6.2/v0.7.0/v0.7.4 behavior).
        // - Stream 0 immediately disconnects the session if postcard discriminant >= 59 ever arrives.
        let legacy_host_task = tokio::spawn(async move {
            let incoming = legacy_ep.accept().await.expect("legacy incoming");
            let conn = incoming.await.expect("legacy handshake");
            let (mut ctrl_send, mut ctrl_recv) = conn.accept_bi().await.expect("legacy bi");

            let uni_conn = conn.clone();
            let uni_task = tokio::spawn(async move {
                while let Ok(mut uni) = uni_conn.accept_uni().await {
                    let mut kind = [0u8; 1];
                    if uni.read_exact(&mut kind).await.is_ok() && kind[0] == 0x09 {
                        stopped_flag.store(true, Ordering::SeqCst);
                        let _ = uni.stop(0u32.into());
                    }
                }
            });

            async fn read_legacy_ctrl(
                recv: &mut quinn::RecvStream,
                conn: &quinn::Connection,
                saw_59: &AtomicBool,
            ) -> Option<ControlMessage> {
                let mut len_buf = [0u8; 4];
                recv.read_exact(&mut len_buf).await.ok()?;
                let len = u32::from_be_bytes(len_buf) as usize;
                let mut body = vec![0u8; len];
                recv.read_exact(&mut body).await.ok()?;
                if body.first().copied().unwrap_or(0) >= 59 {
                    saw_59.store(true, Ordering::SeqCst);
                    conn.close(1u32.into(), b"legacy_v07_unknown_discriminant_59");
                    return None;
                }
                decode_control(&body).ok()
            }

            let first = read_legacy_ctrl(&mut ctrl_recv, &conn, &saw_59_flag).await;
            assert!(matches!(first, Some(ControlMessage::Hello { .. })));

            let ack = encode_control(&ControlMessage::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                host_name: "Legacy-v0.7.4-Host".into(),
                display_width: 1920,
                display_height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                active_codec: VideoCodec::Hevc,
            })
            .unwrap();
            ctrl_send.write_all(&ack).await.unwrap();

            // Wait for client's follow-up Ping (proving 0x09 never broke Stream 0).
            let second = read_legacy_ctrl(&mut ctrl_recv, &conn, &saw_59_flag).await;
            assert!(
                matches!(second, Some(ControlMessage::Ping { ts_us: 4242 })),
                "expected Ping after HelloAck with zero Stream-0 discriminant 59, got {second:?}"
            );
            let pong = encode_control(&ControlMessage::Pong {
                ts_us: 4242,
                rtt_us: 1000,
                fps: 60,
                bitrate_kbps: 20_000,
            })
            .unwrap();
            ctrl_send.write_all(&pong).await.unwrap();

            // Keep alive briefly until client closes cleanly.
            let _ = tokio::time::timeout(Duration::from_millis(400), conn.closed()).await;
            uni_task.abort();
        });

        let (client, _, _) = connect_race(&[legacy_addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("connect to legacy v0.7.4 host");
        client
            .send_control(&ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Vela-v0.8-Client".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                prefer_codec: VideoCodec::Hevc,
                pairing_token: None,
                client_id: None,
            })
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ack, ControlMessage::HelloAck { .. }));

        // Send v0.8 capability advertisement on 0x09 uni-stream (NOT Stream-0 discriminant 59).
        client
            .send_rtc_capabilities_stream(VelaSession::local_rtc_capabilities_header())
            .await
            .expect("0x09 capability stream must succeed or gracefully ignore legacy STOP_SENDING");

        client
            .send_control(&ControlMessage::Ping { ts_us: 4242 })
            .await
            .unwrap();
        let pong = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(pong, ControlMessage::Pong { ts_us: 4242, .. }));
        assert!(
            !client.is_closed(),
            "client must stay connected to legacy v0.7.4 host"
        );
        assert!(
            !saw_discriminant_59.load(Ordering::SeqCst),
            "legacy v0.7.4 host must NEVER observe Stream-0 discriminant 59"
        );
        assert!(
            stopped_unknown_uni.load(Ordering::SeqCst),
            "legacy v0.7.4 host must receive and harmlessly STOP_SENDING(0) the 0x09 uni-stream"
        );
        client.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: 1,
            pts_us: 16_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let _ = client
            .send_video_frame(hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        assert_eq!(
            client.video_transport_mode(),
            rtc::VideoTransportMode::StreamPerFrame,
            "v0.8 client talking to legacy v0.7.4 host must stay pinned to StreamPerFrame"
        );
        client.close();
        let _ = tokio::time::timeout(Duration::from_secs(2), legacy_host_task).await;

        // Part 2: v0.8 <-> v0.8 over 0x09 uni-stream activates VelaRtc cleanly on BOTH sides.
        let v08_server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let v08_addr = v08_server.local_addr().unwrap();
        let v08_fp = v08_server.fingerprint_hex();
        let accept_task = tokio::spawn(async move { v08_server.accept().await.unwrap() });
        let (c2, _, _) = connect_race(&[v08_addr], Some(&v08_fp), Duration::from_secs(3))
            .await
            .unwrap();
        c2.send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();
        let s2 = tokio::time::timeout(Duration::from_secs(3), accept_task)
            .await
            .expect("v0.8 server accept timeout")
            .unwrap();
        let caps = VelaSession::local_rtc_capabilities_header();
        c2.send_rtc_capabilities_stream(caps).await.unwrap();
        let srv_got = tokio::time::timeout(Duration::from_secs(2), s2.recv_rtc_capabilities())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(srv_got, caps);
        s2.send_rtc_capabilities_stream(caps).await.unwrap();
        let cli_got = tokio::time::timeout(Duration::from_secs(2), c2.recv_rtc_capabilities())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cli_got, caps);
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        c2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        let _ = s2
            .send_video_frame(hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        let _ = c2
            .send_video_frame(hdr, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        assert_eq!(s2.video_transport_mode(), rtc::VideoTransportMode::VelaRtc);
        assert_eq!(c2.video_transport_mode(), rtc::VideoTransportMode::VelaRtc);

        // Exiting an active VelaRtc stint back to StreamPerFrame MUST fence on a clean IDR so
        // pacer/NACK teardown never emits an orphaned mid-GOP P-frame that stalls the viewer,
        // and caller `ref_stalled = true` ABR notifications during that fence MUST NOT collapse bitrate.
        s2.set_abr_caps(50_000, 60);
        s2.seed_abr_rate(50_000, 60);
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceStream);
        let p_after_exit = VideoFrameHeader {
            gop_id: 1,
            frame_id: 2,
            pts_us: 33_334,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: 0,
        };
        let exit_needs_idr = s2
            .send_video_frame(p_after_exit, Bytes::from_static(&[0, 0, 0, 1, 0x02]))
            .await
            .unwrap();
        assert!(
            exit_needs_idr,
            "exiting active VelaRtc back to StreamPerFrame must request a clean IDR instead of emitting an orphaned P-frame"
        );
        let abr_during_fence = s2.on_stream_abr_sample(
            crate::TransportStatsSample {
                rtt: Duration::from_millis(2),
                ..crate::TransportStatsSample::default()
            },
            true,
        );
        assert_eq!(
            abr_during_fence.target_bitrate_kbps, 50_000,
            "handoff IDR fence must not trigger false 0.70x ref_stalled ABR collapse on clean LAN"
        );
        let idr_after_exit = VideoFrameHeader {
            gop_id: 2,
            frame_id: 3,
            pts_us: 50_000,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let idr_cleared = s2
            .send_video_frame(idr_after_exit, Bytes::from_static(&[0, 0, 0, 1, 0x26]))
            .await
            .unwrap();
        assert!(
            !idr_cleared,
            "clean IDR must clear StreamPerFrame exit fence"
        );

        // Re-entering VelaRtc on a non-keyframe P-frame MUST also fence on a clean IDR instead of
        // emitting an orphaned P-frame after abort_all_for_rtc_handoff(), and bouncing back to
        // StreamPerFrame before any RTC frame commits must preserve the StreamPerFrame IDR fence.
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceRtcIfNegotiated);
        let p_on_enter = VideoFrameHeader {
            gop_id: 2,
            frame_id: 4,
            pts_us: 66_667,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: 0,
        };
        let enter_needs_idr = s2
            .send_video_frame(p_on_enter, Bytes::from_static(&[0, 0, 0, 1, 0x02]))
            .await
            .unwrap();
        assert!(
            enter_needs_idr,
            "entering VelaRtc on a mid-GOP P-frame must request a clean IDR instead of emitting an orphaned P-frame"
        );
        s2.set_rtc_routing_policy(rtc::RtcRoutingPolicy::ForceStream);
        let bounce_needs_idr = s2
            .send_video_frame(
                VideoFrameHeader {
                    gop_id: 2,
                    frame_id: 5,
                    pts_us: 83_334,
                    width: 1280,
                    height: 720,
                    codec: VideoCodec::Hevc,
                    flags: 0,
                },
                Bytes::from_static(&[0, 0, 0, 1, 0x02]),
            )
            .await
            .unwrap();
        assert!(
            bounce_needs_idr,
            "bouncing VelaRtc -> StreamPerFrame before first RTC commit must preserve StreamPerFrame IDR fence"
        );
        c2.close();
        s2.close();
    }

    #[tokio::test]
    async fn accept_file_stream_enforces_512mib_cap_and_offer_authorizer() {
        let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();

        let temp_root = std::env::temp_dir().join(format!(
            "vela_file_auth_test_{}_{}",
            std::process::id(),
            TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let dst_dir = temp_root.join("dst");
        let src_file = temp_root.join("small.bin");
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(&src_file, b"secret-file-body").unwrap();

        let dst_srv = dst_dir.clone();
        let srv_task = tokio::spawn(async move {
            let sess = server.accept().await.expect("accept");
            let _ = sess.recv_control().await.unwrap();
            // Only authorize transfer_id == 42
            sess.set_file_transfer_authorizer(|xfer_id, _size| xfer_id == 42);

            // 1. Unauthorized transfer_id 99 must be rejected BEFORE creating any file on disk
            let err1 = sess
                .accept_file_stream(&dst_srv)
                .await
                .expect_err("unauthorized file stream must fail");
            assert!(err1.to_string().contains("not authorized"), "got {err1}");

            // 2. Oversized declared file (> 512 MiB) must be rejected BEFORE creating any file
            let err2 = sess
                .accept_file_stream(&dst_srv)
                .await
                .expect_err("oversized file stream must fail");
            assert!(err2.to_string().contains("exceeds maximum"), "got {err2}");

            tokio::time::sleep(Duration::from_millis(30)).await;
            server.close();
        });

        let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .unwrap();
        client
            .send_control(&ControlMessage::Ping { ts_us: 1 })
            .await
            .unwrap();

        // Attempt 1: unauthorized transfer_id = 99
        assert!(client.send_file_stream(99, &src_file).await.is_err());

        // Attempt 2: manually send header claiming MAX_INCOMING_FILE_BYTES + 1 with authorized id 42
        let (mut send, mut recv) = client.conn.open_bi().await.unwrap();
        let mut head = BytesMut::new();
        FileStreamHeader {
            transfer_id: 42,
            size_bytes: MAX_INCOMING_FILE_BYTES + 1,
        }
        .encode(&mut head);
        send.write_all(&head).await.unwrap();
        send.finish();
        let mut ack = [0u8; 1];
        recv.read_exact(&mut ack).await.unwrap();
        assert_eq!(ack[0], 0x00);

        srv_task.await.unwrap();
        // Verify ZERO temp files were created in dst_dir!
        assert_eq!(std::fs::read_dir(&dst_dir).unwrap().count(), 0);
        client.close();
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[tokio::test]
    async fn exam_rc7_rtc_rx_full_channel_skips_disposable_without_stalling_and_preserves_references()
     {
        use vela_protocol::VIDEO_FLAG_DISPOSABLE;

        let (video_tx, mut video_rx) = mpsc::channel::<(VideoFrameHeader, Bytes)>(1);
        let (skip_tx, mut skip_rx) = mpsc::channel::<(u32, u32)>(8);
        let mk_hdr = |gop_id, frame_id, flags| VideoFrameHeader {
            gop_id,
            frame_id,
            pts_us: u64::from(frame_id) * 16_666,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags,
        };

        // Fill capacity-1 video channel with IDR (1, 0).
        deliver_reassembled_rtc_frame(
            &video_tx,
            &skip_tx,
            mk_hdr(1, 0, VIDEO_FLAG_KEYFRAME),
            Bytes::from_static(b"idr"),
        )
        .await;

        // 1. Disposable non-keyframe (1, 1) hitting full channel MUST return immediately without
        //    stalling and emit `(1, 1)` on `disposable_skip_tx` so `0x18` feedback never stalls.
        tokio::time::timeout(
            Duration::from_millis(50),
            deliver_reassembled_rtc_frame(
                &video_tx,
                &skip_tx,
                mk_hdr(1, 1, VIDEO_FLAG_DISPOSABLE),
                Bytes::from_static(b"disp"),
            ),
        )
        .await
        .expect("disposable frame on full channel must never stall rtc_rx_handle");
        assert_eq!(skip_rx.try_recv().ok(), Some((1, 1)));

        // 2. Non-disposable reference P-frame (1, 2) hitting full channel MUST NOT be dropped or
        //    emitted as skipped; it preserves GOP reference integrity and delivers once drained.
        let video_tx_ref = video_tx.clone();
        let skip_tx_ref = skip_tx.clone();
        let ref_task = tokio::spawn(async move {
            deliver_reassembled_rtc_frame(
                &video_tx_ref,
                &skip_tx_ref,
                mk_hdr(1, 2, 0),
                Bytes::from_static(b"ref-p"),
            )
            .await;
        });
        tokio::task::yield_now().await;
        assert!(
            skip_rx.try_recv().is_err(),
            "reference P-frame must never be dropped into disposable_skip_tx"
        );
        let (first_hdr, _) = video_rx.recv().await.unwrap();
        assert_eq!((first_hdr.gop_id, first_hdr.frame_id), (1, 0));
        tokio::time::timeout(Duration::from_millis(100), ref_task)
            .await
            .expect("reference P-frame must deliver once channel frees")
            .unwrap();
        let (second_hdr, second_pay) = video_rx.recv().await.unwrap();
        assert_eq!((second_hdr.gop_id, second_hdr.frame_id), (1, 2));
        assert_eq!(&second_pay[..], b"ref-p");

        // 3. Keyframe with disposable bit defensively set MUST still preserve GOP integrity.
        deliver_reassembled_rtc_frame(
            &video_tx,
            &skip_tx,
            mk_hdr(2, 0, VIDEO_FLAG_KEYFRAME),
            Bytes::from_static(b"idr2"),
        )
        .await;
        let video_tx_kf = video_tx.clone();
        let skip_tx_kf = skip_tx.clone();
        let kf_task = tokio::spawn(async move {
            deliver_reassembled_rtc_frame(
                &video_tx_kf,
                &skip_tx_kf,
                mk_hdr(3, 0, VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_DISPOSABLE),
                Bytes::from_static(b"idr3"),
            )
            .await;
        });
        tokio::task::yield_now().await;
        assert!(skip_rx.try_recv().is_err());
        let _ = video_rx.recv().await.unwrap();
        tokio::time::timeout(Duration::from_millis(100), kf_task)
            .await
            .unwrap()
            .unwrap();
        let (third_hdr, _) = video_rx.recv().await.unwrap();
        assert_eq!((third_hdr.gop_id, third_hdr.frame_id), (3, 0));
    }
}
