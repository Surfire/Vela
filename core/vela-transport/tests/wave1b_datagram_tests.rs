//! Real loopback QUIC integration tests for Wave 1B transport datagram upgrades:
//! (a) `0x19` Audio RED recovers a dropped packet with 0 stalls
//! (b) `0x1B`/`0x1C` InputBundle delivers & deduplicates 2x clicks/keys + delivers rumble on `0x1C`
//! (c) `rtc_cwnd_floor` drops to `0` during GCC `Overusing` / high-loss congestion
//! (d) `0x06` `META_FLAG_SETTLE` cursor anchor at 25ms is NOT dropped behind `<45ms` wall clock
//! (e) `rebind_network_ex(true)` preserves GCC & roam state while `rebind_network_ex(false)` resets

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use vela_protocol::{
    AudioCodec, AudioFrameHeader, ControlMessage, CursorUpdateHeader, FastInputOp, FastInputPacket,
    InputAckRumble, InputBundleEdge, InputBundlePointerState, InputEdgePayload, InputEvent,
    MEDIA_CAP_AUDIO_DATAGRAM_V1, MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1, MEDIA_CAP_INPUT_BUNDLE_V1,
    MouseButton, POINTER_DELTA_FLAG_CUMULATIVE, RTC_MAX_DATAGRAM_BYTES, VIDEO_FLAG_KEYFRAME,
    VideoCodec, VideoFrameHeader,
};
use vela_transport::rtc::{BandwidthUsage, RtcRoutingPolicy, VideoTransportMode};
use vela_transport::{ReceivedMedia, VelaServer, VelaSession, connect_race};

struct FaultProxyControls {
    drop_next_s2c: AtomicBool,
    drop_next_c2s: AtomicBool,
    duplicate_c2s: AtomicBool,
    s2c_delay_ms: AtomicU64,
    s2c_drop_every_n: AtomicU64,
}

impl Default for FaultProxyControls {
    fn default() -> Self {
        Self {
            drop_next_s2c: AtomicBool::new(false),
            drop_next_c2s: AtomicBool::new(false),
            duplicate_c2s: AtomicBool::new(false),
            s2c_delay_ms: AtomicU64::new(0),
            s2c_drop_every_n: AtomicU64::new(0),
        }
    }
}

struct LoopbackProxy {
    proxy_addr: SocketAddr,
    controls: Arc<FaultProxyControls>,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl Drop for LoopbackProxy {
    fn drop(&mut self) {
        for h in &self.tasks {
            h.abort();
        }
    }
}

async fn start_fault_proxy(srv_addr: SocketAddr) -> LoopbackProxy {
    let front_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let proxy_addr = front_sock.local_addr().unwrap();
    let client_addr_slot: Arc<std::sync::Mutex<Option<SocketAddr>>> =
        Arc::new(std::sync::Mutex::new(None));
    let controls = Arc::new(FaultProxyControls::default());

    let front_rx = front_sock.clone();
    let back_tx = back_sock.clone();
    let client_slot_w = client_addr_slot.clone();
    let c2s_ctrl = controls.clone();
    let c2s = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = front_rx.recv_from(&mut buf).await {
            *client_slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(from);
            if c2s_ctrl.drop_next_c2s.swap(false, Ordering::AcqRel) {
                continue;
            }
            let _ = back_tx.send_to(&buf[..n], srv_addr).await;
            if c2s_ctrl.duplicate_c2s.load(Ordering::Acquire) {
                let _ = back_tx.send_to(&buf[..n], srv_addr).await;
            }
        }
    });

    let (s2c_tx, mut s2c_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let back_rx = back_sock.clone();
    let s2c_ctrl = controls.clone();
    let s2c_read = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let mut pkt_idx = 0u64;
        while let Ok((n, _)) = back_rx.recv_from(&mut buf).await {
            pkt_idx += 1;
            if s2c_ctrl.drop_next_s2c.swap(false, Ordering::AcqRel) {
                continue;
            }
            let drop_n = s2c_ctrl.s2c_drop_every_n.load(Ordering::Acquire);
            if drop_n > 0 && pkt_idx.is_multiple_of(drop_n) {
                continue;
            }
            let delay_ms = s2c_ctrl.s2c_delay_ms.load(Ordering::Acquire);
            let due = Instant::now() + Duration::from_millis(delay_ms);
            let _ = s2c_tx.send((due, buf[..n].to_vec()));
        }
    });

    let front_tx = front_sock.clone();
    let client_slot_r = client_addr_slot.clone();
    let s2c_write = tokio::spawn(async move {
        let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
        loop {
            if let Some((due, _)) = q.front().cloned() {
                tokio::select! {
                    biased;
                    msg = s2c_rx.recv() => match msg {
                        Some(item) => q.push_back(item),
                        None => break,
                    },
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                        if let Some((_, pkt)) = q.pop_front() {
                            let dst = *client_slot_r.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(dst) = dst {
                                let _ = front_tx.send_to(&pkt, dst).await;
                            }
                        }
                    }
                }
            } else {
                match s2c_rx.recv().await {
                    Some(item) => q.push_back(item),
                    None => break,
                }
            }
        }
    });

    LoopbackProxy {
        proxy_addr,
        controls,
        tasks: vec![
            c2s.abort_handle(),
            s2c_read.abort_handle(),
            s2c_write.abort_handle(),
        ],
    }
}

async fn establish_pair(
    use_proxy: bool,
) -> (
    Arc<VelaServer>,
    VelaSession,
    VelaSession,
    Option<LoopbackProxy>,
) {
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    server.set_auth_enforced(false);
    let srv_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let (dial_addr, proxy) = if use_proxy {
        let p = start_fault_proxy(srv_addr).await;
        (p.proxy_addr, Some(p))
    } else {
        (srv_addr, None)
    };

    let srv_accept = server.clone();
    let accept_task = tokio::spawn(async move { srv_accept.accept().await });

    let candidates = [dial_addr];
    let (client, _, _) = connect_race(&candidates, Some(&fp), Duration::from_secs(5))
        .await
        .expect("client connect");
    // Write one Stream-0 control message so QUIC materializes bidi Stream 0 for `accept_bi()`.
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .expect("stream 0 ping");
    let srv_sess = tokio::time::timeout(Duration::from_secs(5), accept_task)
        .await
        .expect("server accept timeout")
        .expect("server accept join")
        .expect("server accept session");
    let ping = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_control())
        .await
        .expect("recv ping timeout")
        .expect("recv ping");
    assert!(matches!(ping, ControlMessage::Ping { ts_us: 1 }));
    (server, srv_sess, client, proxy)
}

async fn negotiate_media_flags(srv_sess: &VelaSession, client: &VelaSession, flags: u32) {
    let msg = ControlMessage::MediaCapabilitiesV2 {
        supports_unlocked_still_overlay: Some(false),
        color_range: Some("full".to_string()),
        media_flags: flags,
    };
    client.send_control(&msg).await.unwrap();
    let got_on_srv = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        got_on_srv,
        ControlMessage::MediaCapabilitiesV2 { media_flags, .. } if media_flags == flags
    ));
    assert_eq!(
        srv_sess.peer_media_flags(),
        flags,
        "recv_control must auto-update peer_media_flags"
    );

    srv_sess.send_control(&msg).await.unwrap();
    let got_on_cli = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        got_on_cli,
        ControlMessage::MediaCapabilitiesV2 { media_flags, .. } if media_flags == flags
    ));
    assert_eq!(client.peer_media_flags(), flags);
}

#[tokio::test]
async fn audio_0x19_red_recovers_dropped_packet_with_zero_stalls_over_quic_loopback() {
    let (server, srv_sess, client, proxy) = establish_pair(true).await;
    let proxy = proxy.unwrap();
    negotiate_media_flags(&srv_sess, &client, MEDIA_CAP_AUDIO_DATAGRAM_V1).await;

    // Activate VelaRtc and inject a brief 20% video shard loss so real 0x18 feedback pushes
    // server observed_loss_rate >= 1% -> enabling adaptive 1x/2x RED on 0x19 AudioDatagram.
    let caps = VelaSession::local_rtc_capabilities();
    if let ControlMessage::RtcMediaCapabilities {
        version,
        max_datagram_bytes,
        fec_schemes,
        adaptive_enabled,
    } = caps
    {
        srv_sess.set_peer_rtc_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
        client.set_peer_rtc_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
    }
    srv_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
    proxy.controls.s2c_drop_every_n.store(4, Ordering::Release);

    for fid in 0..8u32 {
        let hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: fid,
            pts_us: u64::from(fid) * 16_666,
            width: 1280,
            height: 720,
            codec: VideoCodec::Hevc,
            flags: if fid == 0 { VIDEO_FLAG_KEYFRAME } else { 0 },
        };
        let _ = srv_sess
            .send_video_frame(hdr, Bytes::from(vec![0x42u8; 6_000]))
            .await;
        tokio::time::sleep(Duration::from_millis(18)).await;
    }
    // Wait briefly for real 0x18 feedback to report observed_loss_rate >= 0.5%.
    let wait_deadline = Instant::now() + Duration::from_secs(2);
    while srv_sess.rtc_sender_telemetry().observed_loss_rate < 0.005
        && Instant::now() < wait_deadline
    {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    proxy.controls.s2c_drop_every_n.store(0, Ordering::Release);
    assert!(
        srv_sess.rtc_sender_telemetry().observed_loss_rate >= 0.005,
        "expected real 0x18 feedback to observe >=0.5% loss before audio RED test, got {}",
        srv_sess.rtc_sender_telemetry().observed_loss_rate
    );

    // Drain any queued video frames on client so audio assertions start clean.
    while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(25), client.recv_media()).await
    {
    }

    let opus_hdr = |seq: u32| AudioFrameHeader {
        seq,
        pts_us: u64::from(seq) * 20_000,
        sample_rate: 48_000,
        channels: 2,
        codec: AudioCodec::Opus,
    };

    // Send frames 1..=4 cleanly over 0x19 AudioDatagram.
    for seq in 1..=4u32 {
        let payload = Bytes::from(vec![seq as u8; 120]);
        srv_sess
            .send_audio_frame(opus_hdr(seq), payload)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Deterministically DROP the next S->C UDP packet (frame seq=5 carried over unreliable 0x19!).
    proxy.controls.drop_next_s2c.store(true, Ordering::Release);
    srv_sess
        .send_audio_frame(opus_hdr(5), Bytes::from(vec![5u8; 120]))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        !proxy.controls.drop_next_s2c.load(Ordering::Acquire),
        "UDP proxy must have dropped frame 5's 0x19 datagram"
    );

    // Send frame seq=6 (carrying seq=5 as RED inside 0x19) -> client MUST recover 5 and 6 in order!
    srv_sess
        .send_audio_frame(opus_hdr(6), Bytes::from(vec![6u8; 120]))
        .await
        .unwrap();

    let mut received_audio: Vec<(u32, u8)> = Vec::new();
    let audio_deadline = Instant::now() + Duration::from_secs(2);
    while received_audio.len() < 6 && Instant::now() < audio_deadline {
        match tokio::time::timeout(Duration::from_millis(300), client.recv_media()).await {
            Ok(Ok(ReceivedMedia::Audio { header, payload })) => {
                received_audio.push((header.seq, payload[0]));
            }
            Ok(Ok(_)) => {}
            _ => break,
        }
    }
    assert_eq!(
        received_audio,
        vec![(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6)],
        "0x19 Audio RED must recover dropped frame seq=5 in exact monotonic order with 0 stalls"
    );

    // Also verify PCM16 falls back cleanly over 0x03 uni-stream even with AUDIO_DATAGRAM_V1 set.
    let pcm_hdr = AudioFrameHeader {
        seq: 7,
        pts_us: 140_000,
        sample_rate: 48_000,
        channels: 2,
        codec: AudioCodec::Pcm16,
    };
    srv_sess
        .send_audio_frame(pcm_hdr, Bytes::from(vec![0x77u8; 1_920]))
        .await
        .unwrap();
    let got_pcm = loop {
        match tokio::time::timeout(Duration::from_secs(2), client.recv_media())
            .await
            .unwrap()
            .unwrap()
        {
            ReceivedMedia::Audio { header, payload } if header.codec == AudioCodec::Pcm16 => {
                break (header, payload);
            }
            _ => continue,
        }
    };
    assert_eq!(got_pcm.0.seq, 7);
    assert_eq!(got_pcm.1.len(), 1_920);

    client.close();
    srv_sess.close();
    server.close();
}

#[tokio::test]
async fn input_bundle_0x1b_delivers_and_deduplicates_clicks_keys_and_0x1c_delivers_rumble() {
    let (server, srv_sess, client, proxy) = establish_pair(true).await;
    let proxy = proxy.unwrap();
    let all_flags =
        MEDIA_CAP_AUDIO_DATAGRAM_V1 | MEDIA_CAP_INPUT_BUNDLE_V1 | MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1;
    negotiate_media_flags(&srv_sess, &client, all_flags).await;

    // 1. Verify `live_rtt_ms` and lock-free `try_send_fast_input_datagram`.
    assert!(client.live_rtt_ms() < 500);
    let move_pkt = FastInputPacket {
        op: FastInputOp::PointerMove as u8,
        flags: 0,
        aux: 42,
        f0: 0.25,
        f1: 0.75,
        f2: 0.0,
        f3: 0.0,
        f4: 0.0,
    };
    assert!(client.try_send_fast_input_datagram(move_pkt).unwrap());
    let cum_delta = FastInputPacket {
        op: FastInputOp::PointerDelta as u8,
        flags: POINTER_DELTA_FLAG_CUMULATIVE,
        aux: 1,
        f0: 3.0,
        f1: -2.0,
        f2: 3.0,
        f3: -2.0,
        f4: 0.0,
    };
    assert!(client.try_send_fast_input_datagram(cum_delta).unwrap());
    // Scroll & first Stylus transition require reliable 0x05 -> must return Ok(false).
    let scroll_pkt = FastInputPacket {
        op: FastInputOp::Scroll as u8,
        flags: 0,
        aux: 0,
        f0: 0.5,
        f1: 0.5,
        f2: 0.0,
        f3: -12.0,
        f4: 0.0,
    };
    assert!(!client.try_send_fast_input_datagram(scroll_pkt).unwrap());
    let stylus_down = FastInputPacket {
        op: FastInputOp::Stylus as u8,
        flags: 0x01,
        aux: 0,
        f0: 0.5,
        f1: 0.5,
        f2: 0.5,
        f3: 0.0,
        f4: 0.0,
    };
    assert!(!client.try_send_fast_input_datagram(stylus_down).unwrap());

    // Drain fast-input packets on server.
    let rx_move = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_fast_input())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rx_move.op, FastInputOp::PointerMove as u8);
    let rx_delta = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_fast_input())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rx_delta.op, FastInputOp::PointerDelta as u8);

    // 2. Enable 2x C->S duplication in the UDP proxy and send Click + Key via 0x1B InputBundle.
    proxy.controls.duplicate_c2s.store(true, Ordering::Release);
    client
        .send_input_bundle_edge(
            InputBundleEdge {
                edge_seq: 1,
                payload: InputEdgePayload::PointerButton {
                    button: MouseButton::Left,
                    down: true,
                    use_current_pos: false,
                    x_norm: 0.6,
                    y_norm: 0.4,
                },
            },
            Some(InputBundlePointerState {
                x_norm: 0.6,
                y_norm: 0.4,
                cum_dx: 0.0,
                cum_dy: 0.0,
                input_seq: 77,
            }),
            None,
        )
        .await
        .unwrap();
    client
        .send_input_bundle_edge(
            InputBundleEdge {
                edge_seq: 2,
                payload: InputEdgePayload::Key {
                    mac_keycode: 0x24,
                    modifiers: 0,
                    down: true,
                },
            },
            None,
            None,
        )
        .await
        .unwrap();

    let c1 = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_control())
        .await
        .unwrap()
        .unwrap();
    let c2 = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        c1,
        ControlMessage::Input(InputEvent::PointerButton {
            button: MouseButton::Left,
            down: true,
            ..
        })
    ));
    assert!(matches!(
        c2,
        ControlMessage::Input(InputEvent::Key {
            mac_keycode: 0x24,
            down: true,
            ..
        })
    ));
    // Duplicate wire copies MUST NOT emit duplicate Click/Key control events!
    assert!(
        tokio::time::timeout(Duration::from_millis(60), srv_sess.recv_control())
            .await
            .is_err(),
        "2x duplicated 0x1B InputBundle edges must be strictly deduplicated"
    );

    // 3. Drop the FIRST 0x1B transmission of edge_seq=3 -> 5ms decorrelated copy heals it!
    proxy.controls.duplicate_c2s.store(false, Ordering::Release);
    proxy.controls.drop_next_c2s.store(true, Ordering::Release);
    client
        .send_input_bundle_edge(
            InputBundleEdge {
                edge_seq: 3,
                payload: InputEdgePayload::PointerButton {
                    button: MouseButton::Left,
                    down: false,
                    use_current_pos: true,
                    x_norm: 0.6,
                    y_norm: 0.4,
                },
            },
            None,
            None,
        )
        .await
        .unwrap();
    let c3 = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        c3,
        ControlMessage::Input(InputEvent::PointerButton {
            button: MouseButton::Left,
            down: false,
            use_current_pos: true,
            ..
        })
    ));

    // 4. Host sends dual-motor rumble over 0x1C InputAck -> Client receives GamepadRumble!
    srv_sess
        .send_input_ack_or_rumble(Some(InputAckRumble {
            slot: 1,
            low_freq: 210,
            high_freq: 95,
            duration_ms: 300,
        }))
        .await
        .unwrap();
    let got_rumble = tokio::time::timeout(Duration::from_secs(2), client.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        got_rumble,
        ControlMessage::GamepadRumble {
            slot: 1,
            large_motor: 210,
            small_motor: 95,
            duration_ms: 300,
        }
    );

    client.close();
    srv_sess.close();
    server.close();
}

#[tokio::test]
async fn rtc_cwnd_floor_drops_to_zero_during_gcc_overusing_over_live_quic() {
    let (server, srv_sess, client, proxy) = establish_pair(true).await;
    let proxy = proxy.unwrap();

    let caps = VelaSession::local_rtc_capabilities();
    if let ControlMessage::RtcMediaCapabilities {
        version,
        max_datagram_bytes,
        fec_schemes,
        adaptive_enabled,
    } = caps
    {
        srv_sess.set_peer_rtc_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
        client.set_peer_rtc_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
    }
    srv_sess.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);

    // 1. Clean baseline: floor MUST be positive (>= 16 KiB) while VelaRtc is Normal & lossless.
    let idr = VideoFrameHeader {
        gop_id: 1,
        frame_id: 0,
        pts_us: 0,
        width: 1920,
        height: 1080,
        codec: VideoCodec::Hevc,
        flags: VIDEO_FLAG_KEYFRAME,
    };
    srv_sess
        .send_video_frame(idr, Bytes::from(vec![0x5Au8; 16_000]))
        .await
        .unwrap();
    assert_eq!(srv_sess.video_transport_mode(), VideoTransportMode::VelaRtc);
    assert!(
        srv_sess.rtc_cwnd_floor_bytes() >= 16 * 1024,
        "healthy VelaRtc session must maintain positive BDP cwnd floor, got {}",
        srv_sess.rtc_cwnd_floor_bytes()
    );

    // 2. Inject sustained rising queuing delay (+12ms per frame) + drain frames on client so
    //    real 0x18 TWCC feedback trips GCC `BandwidthUsage::Overusing` -> floor MUST drop to 0!
    let rx_task = tokio::spawn(async move {
        while matches!(
            tokio::time::timeout(Duration::from_millis(800), client.recv_media()).await,
            Ok(Ok(_))
        ) {}
        client
    });

    let mut saw_overusing_and_zero_floor = false;
    for fid in 1..=45u32 {
        proxy
            .controls
            .s2c_delay_ms
            .store(u64::from(fid) * 10, Ordering::Release);
        let p_hdr = VideoFrameHeader {
            gop_id: 1,
            frame_id: fid,
            pts_us: u64::from(fid) * 20_000,
            width: 1920,
            height: 1080,
            codec: VideoCodec::Hevc,
            flags: 0,
        };
        let _ = srv_sess
            .send_video_frame(p_hdr, Bytes::from(vec![0x3Cu8; 8_000]))
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let tel = srv_sess.rtc_sender_telemetry();
        if tel.bandwidth_usage == BandwidthUsage::Overusing && srv_sess.rtc_cwnd_floor_bytes() == 0
        {
            saw_overusing_and_zero_floor = true;
            break;
        }
    }
    assert!(
        saw_overusing_and_zero_floor,
        "rtc_cwnd_floor must gate to 0 during live GCC Overusing (usage={:?}, floor={}, loss={:.3})",
        srv_sess.rtc_sender_telemetry().bandwidth_usage,
        srv_sess.rtc_cwnd_floor_bytes(),
        srv_sess.rtc_sender_telemetry().observed_loss_rate
    );

    srv_sess.close();
    let client = rx_task.await.unwrap();
    client.close();
    server.close();
}

#[tokio::test]
async fn cursor_0x06_meta_flag_settle_at_25ms_and_sprite_echo_trailer_accepted() {
    let (server, srv_sess, client, _proxy) = establish_pair(false).await;
    negotiate_media_flags(&srv_sess, &client, MEDIA_CAP_INPUT_BUNDLE_V1).await;

    let base_hdr = |x: f32, y: f32, echo: u16| CursorUpdateHeader {
        visible: true,
        hot_x: 4,
        hot_y: 4,
        width: 24,
        height: 24,
        x_norm: x,
        y_norm: y,
        shape_hash: 0xDEAD_BEEF_1234_5678,
        img_len: 0,
        in_bounds: true,
        input_echo_seq: echo,
    };

    // 1. Prime reliable 0x06 state, then send live 0x16 motion datagram at (0.40, 0.40) echo=10.
    srv_sess
        .send_cursor_update(base_hdr(0.20, 0.20, 9), Bytes::new())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
        .await
        .unwrap()
        .unwrap();

    srv_sess
        .send_cursor_update(base_hdr(0.40, 0.40, 10), Bytes::new())
        .await
        .unwrap();
    let (moved_hdr, moved_png) =
        tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();
    assert!(moved_png.is_empty());
    assert!((moved_hdr.x_norm - 0.40).abs() < 1e-4);
    assert_eq!(moved_hdr.input_echo_seq, 10);

    // 2. Wait ONLY 25ms (< 45ms old wall-clock cutoff) and emit explicit `META_FLAG_SETTLE`
    //    at (0.45, 0.45) with `input_echo_seq = 10`. MUST be accepted, NOT overwritten with 0.40!
    tokio::time::sleep(Duration::from_millis(25)).await;
    srv_sess
        .send_cursor_settle(base_hdr(0.45, 0.45, 10))
        .await
        .unwrap();
    let (settle_hdr, settle_png) =
        tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();
    assert!(settle_png.is_empty());
    assert!(
        (settle_hdr.x_norm - 0.45).abs() < 1e-4 && (settle_hdr.y_norm - 0.45).abs() < 1e-4,
        "META_FLAG_SETTLE anchor at 25ms must NOT be dropped/overwritten by <45ms wall-clock cutoff, got ({}, {})",
        settle_hdr.x_norm,
        settle_hdr.y_norm
    );
    assert_eq!(settle_hdr.input_echo_seq, 10);

    // 3. Send PNG sprite update carrying `input_echo_seq = 11` (HAS_IMAGE_FLAG_ECHO_TRAILER)
    //    -> client must preserve `input_echo_seq == 11` (never zeroed!) and exact PNG bytes.
    let fake_png = Bytes::from_static(b"\x89PNG\r\n\x1a\nFAKE_CURSOR_SPRITE");
    let mut sprite_hdr = base_hdr(0.50, 0.55, 11);
    sprite_hdr.shape_hash = 0xCAFE_BABE_0000_0001;
    srv_sess
        .send_cursor_update(sprite_hdr, fake_png.clone())
        .await
        .unwrap();
    let (got_sprite_hdr, got_png) =
        tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(got_png, fake_png);
    assert_eq!(
        got_sprite_hdr.input_echo_seq, 11,
        "0x06 sprite echo trailer must preserve input_echo_seq without zeroing"
    );
    assert!((got_sprite_hdr.x_norm - 0.50).abs() < 1e-4);

    client.close();
    srv_sess.close();
    server.close();
}

#[tokio::test]
async fn rebind_network_ex_same_interface_preserves_gcc_and_false_resets_roam_state() {
    let (server, srv_sess, client, _proxy) = establish_pair(false).await;

    let caps = VelaSession::local_rtc_capabilities();
    if let ControlMessage::RtcMediaCapabilities {
        version,
        max_datagram_bytes,
        fec_schemes,
        adaptive_enabled,
    } = caps
    {
        client.set_peer_rtc_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
        srv_sess.set_peer_rtc_capabilities(
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled,
        );
    }
    client.set_rtc_routing_policy(RtcRoutingPolicy::ForceRtcIfNegotiated);
    client.set_abr_caps(30_000, 60);
    // Seed a distinctive GCC target rate (`14_500 kbps`) so any unwanted reset is immediately visible.
    client.seed_rtc_rate(14_500, 60);
    let before = client.rtc_sender_telemetry();
    assert_eq!(before.target_bitrate_kbps, 14_500);
    assert!(!client.take_pending_stream_roam_idr());

    // 1. `rebind_network_ex(true)` (same-interface CGNAT port churn): rebinds UDP socket cleanly
    //    WITHOUT tearing down GCC target rate or setting `pending_stream_roam_idr`.
    client.rebind_network_ex(true).await.unwrap();
    let after_same = client.rtc_sender_telemetry();
    assert_eq!(
        after_same.target_bitrate_kbps, 14_500,
        "rebind_network_ex(true) must preserve GCC target_bitrate_kbps"
    );
    assert!(
        !client.take_pending_stream_roam_idr(),
        "rebind_network_ex(true) must NOT force pending_stream_roam_idr"
    );

    // Verify QUIC connection still delivers control frames over the rebound UDP port!
    client
        .send_control(&ControlMessage::Ping { ts_us: 12345 })
        .await
        .unwrap();
    let ping = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ping, ControlMessage::Ping { ts_us: 12345 }));

    // 2. `rebind_network_ex(false)` (real interface roam): resets GCC & flags roam IDR!
    client.rebind_network_ex(false).await.unwrap();
    assert!(
        client.take_pending_stream_roam_idr(),
        "rebind_network_ex(false) must flag pending_stream_roam_idr"
    );
    let after_roam = client.rtc_sender_telemetry();
    assert_ne!(
        after_roam.target_bitrate_kbps, 14_500,
        "rebind_network_ex(false) must re-anchor GCC to path policy initial rate"
    );
    const {
        assert!(RTC_MAX_DATAGRAM_BYTES == 1080);
    }

    client.close();
    srv_sess.close();
    server.close();
}
