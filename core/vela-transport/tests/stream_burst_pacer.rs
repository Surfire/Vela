//! Regression tests for Item 2: LAN `StreamPerFrame` lightweight micro-burst pacing & audio protection.
//!
//! Verifies:
//! 1. Zero-tax fast path (`is_paced() == false`, `Duration::ZERO`) for normal P-frames
//!    (`<= 16 KiB` with audio active, `<= 24 KiB` without audio).
//! 2. Bounded micro-burst chunking (`16 KiB` audio-active, `24 KiB` idle), fast normal IDRs
//!    (`<= 120 KiB` in `<= 12ms`), Wi-Fi-safe peak pacing (`<= 120 Mbps`, `<= 45ms`) for oversized
//!    `250–600 KiB` cold-start/resize IDRs, and `<= 45%` frame interval for large P-frames.
//! 3. Real QUIC loopback end-to-end delivery of paced 256 KiB IDR + concurrent 10ms audio frames +
//!    obsolete GOP abort cancellation safety (`ResetOnDropStream`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use bytes::Bytes;
use vela_protocol::{
    AudioCodec, AudioFrameHeader, ControlMessage, VIDEO_FLAG_KEYFRAME, VideoCodec, VideoFrameHeader,
};
use vela_transport::{
    ReceivedMedia, STREAM_BURST_AUDIO_CHUNK_BYTES, STREAM_BURST_IDLE_CHUNK_BYTES,
    STREAM_BURST_MAX_IDR_PACING_KBPS, STREAM_BURST_MAX_IDR_SPREAD, VelaServer,
    compute_stream_burst_pacer_plan, connect_direct_with_identity, default_client_identity,
};

#[test]
fn stream_burst_pacer_zero_tax_on_small_frames_and_audio_chunk_bounds() {
    // 1. Audio inactive: <= 24 KiB is strictly zero-tax.
    let small_idle =
        compute_stream_burst_pacer_plan(STREAM_BURST_IDLE_CHUNK_BYTES, false, false, 45_000, 60);
    assert!(!small_idle.is_paced());
    assert_eq!(small_idle.inter_chunk_delay, Duration::ZERO);
    assert_eq!(small_idle.total_spread, Duration::ZERO);

    // 2. Audio active: <= 16 KiB is zero-tax; 20 KiB activates 16 KiB chunking to protect 10ms audio.
    let small_audio =
        compute_stream_burst_pacer_plan(STREAM_BURST_AUDIO_CHUNK_BYTES, false, true, 45_000, 60);
    assert!(!small_audio.is_paced());
    let mid_audio = compute_stream_burst_pacer_plan(20 * 1024, false, true, 45_000, 60);
    assert!(mid_audio.is_paced());
    assert_eq!(mid_audio.chunk_bytes, STREAM_BURST_AUDIO_CHUNK_BYTES);
    assert_eq!(mid_audio.chunk_count, 2);

    // 3a. Normal 120 KiB IDR: chunks <= 16 KiB (with audio) and total spread <= 12ms.
    let normal_idr = compute_stream_burst_pacer_plan(120 * 1024, true, true, 45_000, 60);
    assert!(normal_idr.is_paced());
    assert_eq!(normal_idr.chunk_bytes, STREAM_BURST_AUDIO_CHUNK_BYTES);
    assert!(
        normal_idr.total_spread <= STREAM_BURST_MAX_IDR_SPREAD,
        "120 KiB normal IDR spread {:?} exceeded 12ms ceiling",
        normal_idr.total_spread
    );

    // 3b. Oversized 503 KB & 600 KiB IDRs: MUST NOT crush into 12ms (335-410 Mbps Wi-Fi blowout!);
    //     spread dynamically up to 45ms at <= 120 Mbps while preserving 16 KiB audio-safe chunks.
    let idr_503k = compute_stream_burst_pacer_plan(503_028, true, true, 40_000, 120);
    assert!(idr_503k.is_paced());
    assert_eq!(idr_503k.chunk_bytes, STREAM_BURST_AUDIO_CHUNK_BYTES);
    assert!(
        idr_503k.total_spread >= Duration::from_millis(33)
            && idr_503k.total_spread <= Duration::from_millis(45),
        "503 KB IDR spread {:?} must pace cleanly in 33..=45ms",
        idr_503k.total_spread
    );
    let burst_503k_kbps = (503_028u128 * 8_000) / idr_503k.total_spread.as_micros().max(1);
    assert!(
        burst_503k_kbps <= u128::from(STREAM_BURST_MAX_IDR_PACING_KBPS),
        "503 KB IDR burst rate {burst_503k_kbps} kbps exceeded {} kbps ceiling",
        STREAM_BURST_MAX_IDR_PACING_KBPS
    );

    let big_idr = compute_stream_burst_pacer_plan(600 * 1024, true, true, 45_000, 60);
    assert!(big_idr.is_paced());
    assert_eq!(big_idr.chunk_bytes, STREAM_BURST_AUDIO_CHUNK_BYTES);
    assert_eq!(big_idr.chunk_count, 38);
    assert!(
        big_idr.total_spread >= Duration::from_millis(36)
            && big_idr.total_spread <= Duration::from_millis(45),
        "600 KiB IDR spread {:?} must pace cleanly in 36..=45ms at <= 120 Mbps",
        big_idr.total_spread
    );
    let burst_600k_kbps = ((600 * 1024u128) * 8_000) / big_idr.total_spread.as_micros().max(1);
    assert!(
        burst_600k_kbps <= u128::from(STREAM_BURST_MAX_IDR_PACING_KBPS),
        "600 KiB IDR burst rate {burst_600k_kbps} kbps exceeded {} kbps ceiling",
        STREAM_BURST_MAX_IDR_PACING_KBPS
    );

    // 4. Large P-frame at 60fps vs 120fps: strictly bounded <= 45% of frame interval.
    let p_60 = compute_stream_burst_pacer_plan(200 * 1024, false, false, 45_000, 60);
    assert!(p_60.is_paced());
    assert_eq!(p_60.chunk_bytes, STREAM_BURST_IDLE_CHUNK_BYTES);
    assert!(p_60.total_spread <= Duration::from_micros(7_600));

    let p_120 = compute_stream_burst_pacer_plan(200 * 1024, false, false, 45_000, 120);
    assert!(p_120.is_paced());
    assert!(p_120.total_spread <= Duration::from_micros(3_800));

    // 5. Oversized 300–593 KB scene-change P-frames at 120Hz (e.g. GTA VI high-motion spikes):
    //    MUST NOT crush into 3.75ms (640–1,265 Mbps Wi-Fi tail-drop blast!); dynamically spreads
    //    up to 30ms at <= 160 Mbps in 16 KiB audio-safe chunks.
    for p_bytes in [300 * 1024usize, 500 * 1024, 593 * 1024] {
        let mega_p = compute_stream_burst_pacer_plan(p_bytes, false, true, 50_000, 120);
        assert!(mega_p.is_paced());
        assert_eq!(mega_p.chunk_bytes, STREAM_BURST_AUDIO_CHUNK_BYTES);
        assert!(
            mega_p.total_spread >= Duration::from_millis(14)
                && mega_p.total_spread <= Duration::from_millis(30),
            "oversized {p_bytes}B P-frame spread {:?} must pace smoothly in 14..=30ms",
            mega_p.total_spread
        );
        let eff_kbps = (p_bytes as u128 * 8_000) / mega_p.total_spread.as_micros().max(1);
        assert!(
            eff_kbps <= 165_000,
            "oversized {p_bytes}B P-frame peak wire rate {eff_kbps} kbps exceeded 165 Mbps bound"
        );
    }
}

#[tokio::test]
async fn stream_burst_pacer_loopback_delivers_large_idr_and_protects_audio_and_gop_cancel() {
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = VelaServer::bind(bind_addr, None).expect("bind server");
    let fp = server.fingerprint_hex();
    let server_addr = server.local_addr().expect("server local addr");

    let accept_task =
        tokio::spawn(async move { server.accept().await.expect("accept host session") });

    let client_id = default_client_identity().expect("client id");
    let (client, _, _) =
        connect_direct_with_identity(server_addr, Some(&fp), &client_id, Duration::from_secs(5))
            .await
            .expect("connect direct");
    // Open Stream 0 from the client so `VelaServer::accept()` finishes pre-auth handshake immediately.
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .expect("send client ping");
    let host = accept_task.await.expect("host session");
    let _ = host.recv_control().await.expect("host recv client ping");

    // Mark audio active and send a 256 KiB IDR + 4 concurrent 10ms audio frames.
    host.set_audio_bitrate_kbps(128);
    host.seed_abr_rate(45_000, 60);

    let big_payload = Bytes::from(vec![0x5Au8; 256 * 1024]);
    let idr_header = VideoFrameHeader {
        gop_id: 1,
        frame_id: 0,
        pts_us: 16_667,
        width: 2560,
        height: 1440,
        codec: VideoCodec::Hevc,
        flags: VIDEO_FLAG_KEYFRAME,
    };

    let t0 = Instant::now();
    let needs_idr = host
        .send_video_frame(idr_header, big_payload.clone())
        .await
        .expect("send paced IDR");
    assert!(!needs_idr);
    // Spawning the paced stream task must NOT block `send_video_frame` caller!
    assert!(
        t0.elapsed() < Duration::from_millis(25),
        "send_video_frame must return promptly while pacing runs in spawned stream task"
    );

    // Send 4 audio frames immediately alongside the pacing 256 KiB IDR.
    for seq in 1..=4u32 {
        host.send_audio_frame_with_cadence(
            AudioFrameHeader {
                seq,
                pts_us: u64::from(seq) * 10_000,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::Opus,
            },
            Bytes::from_static(&[0xAA; 160]),
            true,
        )
        .await
        .expect("send audio frame");
    }

    // Receive all 4 audio frames and the complete byte-exact 256 KiB IDR on the client.
    let mut got_idr = false;
    let mut audio_received = 0u32;
    let deadline = Instant::now() + Duration::from_secs(3);
    while (!got_idr || audio_received < 4) && Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), client.recv_media()).await {
            Ok(Ok(ReceivedMedia::Video { header, payload })) => {
                assert_eq!(header.gop_id, 1);
                assert_eq!(header.frame_id, 0);
                assert_eq!(payload.len(), big_payload.len());
                assert_eq!(payload, big_payload);
                got_idr = true;
            }
            Ok(Ok(ReceivedMedia::Audio { .. })) => {
                audio_received += 1;
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("recv_media error: {e}"),
            Err(_) => break,
        }
    }
    assert!(
        got_idr,
        "client must receive complete byte-exact paced 256 KiB IDR"
    );
    assert_eq!(
        audio_received, 4,
        "all 4 concurrent audio frames must arrive cleanly"
    );

    // Verify GOP preemption: start a large 512 KiB P-frame in GOP 1 and immediately supersede it
    // with GOP 2 IDR; GOP 2 IDR must arrive intact without blocking.
    let stale_p = VideoFrameHeader {
        gop_id: 1,
        frame_id: 1,
        pts_us: 33_334,
        width: 2560,
        height: 1440,
        codec: VideoCodec::Hevc,
        flags: 0,
    };
    let _ = host
        .send_video_frame(stale_p, Bytes::from(vec![0x11u8; 512 * 1024]))
        .await
        .expect("send large P-frame");

    let gop2_payload = Bytes::from(vec![0x77u8; 64 * 1024]);
    let gop2_idr = VideoFrameHeader {
        gop_id: 2,
        frame_id: 0,
        pts_us: 50_001,
        width: 2560,
        height: 1440,
        codec: VideoCodec::Hevc,
        flags: VIDEO_FLAG_KEYFRAME,
    };
    let _ = host
        .send_video_frame(gop2_idr, gop2_payload.clone())
        .await
        .expect("send GOP 2 IDR");

    let mut got_gop2 = false;
    let deadline2 = Instant::now() + Duration::from_secs(3);
    while !got_gop2 && Instant::now() < deadline2 {
        if let Ok(Ok(ReceivedMedia::Video { header, payload })) =
            tokio::time::timeout(Duration::from_millis(500), client.recv_media()).await
            && header.gop_id == 2
        {
            assert_eq!(payload, gop2_payload);
            got_gop2 = true;
        }
    }
    assert!(
        got_gop2,
        "GOP 2 IDR must arrive cleanly after aborting mid-pacing GOP 1 P-frame"
    );
}
