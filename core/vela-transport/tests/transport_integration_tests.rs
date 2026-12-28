//! Integration & QUIC loopback tests for `vela-transport` public API.
//! Extracted from `core/vela-transport/src/lib.rs` to keep the crate root lean while preserving
//! 100% of test coverage verbatim.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use vela_protocol::{
    AssetFrameHeader, AudioFrameHeader, ControlMessage, CursorUpdateHeader, FastInputOp,
    FastInputPacket, InputEvent, Orientation, PROTOCOL_VERSION, QUIC_RFC9000_MIN_UDP_PAYLOAD,
    StillFormat, StillFrameHeader, VIDEO_FLAG_KEYFRAME, VideoCodec, VideoFrameHeader,
};
use vela_transport::{
    AbrController, ClientIdentity, HostAuthManager, MAX_AUDIO_FRAME_BYTES, MAX_BINARY_ASSET_BYTES,
    ReceivedMedia, TransportError, TransportStatsSample, UsbTransportPriority, VelaServer, abr,
    connect_direct_with_identity, connect_race, connect_race_with_options,
    connect_race_with_p2p_and_usb, default_client_identity, format_fingerprint_hex, p2p, tls,
};

static TEST_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[tokio::test]
async fn quic_loopback_handshake_control_video_still_and_pinning() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let server_task = tokio::spawn(async move {
        let session = server.accept().await.expect("accept session");
        let msg = session.recv_control().await.expect("recv hello");
        assert!(matches!(msg, ControlMessage::Hello { .. }));

        session
            .send_control(&ControlMessage::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                host_name: "TestMac".into(),
                display_width: 1260,
                display_height: 2800,
                scale: 2,
                orientation: Orientation::Portrait,
                active_codec: VideoCodec::Hevc,
            })
            .await
            .unwrap();

        let text_msg = session.recv_control().await.expect("recv unicode text");
        match text_msg {
            ControlMessage::Input(InputEvent::TextCommit { text, .. }) => {
                assert_eq!(text, "你好 Vela ⛵");
            }
            other => panic!("unexpected control: {other:?}"),
        }

        // Send an IDR video frame + a 4:4:4 lossless WebP still frame
        let needs_idr = session
            .send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 1,
                    pts_us: 1000,
                    width: 1260,
                    height: 2800,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                Bytes::from_static(b"\x00\x00\x00\x01FAKE_HEVC_IDR"),
            )
            .await
            .unwrap();
        assert!(!needs_idr);

        session
            .send_still_frame(
                StillFrameHeader {
                    gop_id: 1,
                    frame_id: 1,
                    width: 1260,
                    height: 2800,
                    format: StillFormat::WebP,
                },
                Bytes::from_static(b"RIFF....WEBPVP8L"),
            )
            .await
            .unwrap();

        // Wait briefly for client to drain
        tokio::time::sleep(Duration::from_millis(100)).await;
        server.close();
    });

    // Happy Eyeballs with 1 bogus port + real loopback address, pinned to exact server FP
    let (client, connected_addr, observed_fp) =
        connect_race(&[addr], Some(&fp), Duration::from_secs(3))
            .await
            .expect("client connect");
    assert_eq!(connected_addr, addr);
    assert_eq!(observed_fp, fp);

    client
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "AndroidTest".into(),
            width: 1260,
            height: 2800,
            scale: 2,
            orientation: Orientation::Portrait,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: None,
        })
        .await
        .unwrap();

    let ack = client.recv_control().await.unwrap();
    assert!(matches!(ack, ControlMessage::HelloAck { .. }));

    client
        .send_control(&ControlMessage::Input(InputEvent::TextCommit {
            text: "你好 Vela ⛵".into(),
            bracketed_paste_if_multiline: true,
        }))
        .await
        .unwrap();

    let mut got_video = false;
    let mut got_still = false;
    for _ in 0..2 {
        match client.recv_media().await.unwrap() {
            ReceivedMedia::Video { header, payload } => {
                assert_eq!(header.gop_id, 1);
                assert!(header.is_keyframe());
                assert_eq!(&payload[..], b"\x00\x00\x00\x01FAKE_HEVC_IDR");
                got_video = true;
            }
            ReceivedMedia::Still { header, payload } => {
                assert_eq!(header.format, StillFormat::WebP);
                assert_eq!(&payload[..], b"RIFF....WEBPVP8L");
                got_still = true;
            }
            ReceivedMedia::Audio { .. } => {
                panic!("unexpected audio frame in video/still test");
            }
        }
    }
    assert!(got_video && got_still);
    client.close();
    server_task.await.unwrap();
}

#[tokio::test]
async fn pinned_cert_mismatch_is_rejected() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let wrong_fp = "00".repeat(32);

    let srv = tokio::spawn(async move {
        let _ = server.accept().await;
    });

    let err = connect_race(&[addr], Some(&wrong_fp), Duration::from_secs(2))
        .await
        .err()
        .expect("wrong fingerprint MUST fail TLS handshake");
    assert!(err.to_string().contains("failed") || err.to_string().contains("TLS"));
    srv.abort();
}

#[tokio::test]
async fn server_accept_survives_failed_handshake_and_accepts_next_client() {
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let addr = server.local_addr().unwrap();
    let real_fp = server.fingerprint_hex();
    let wrong_fp = "ff".repeat(32);

    let srv_ref = server.clone();
    let srv_task = tokio::spawn(async move {
        let session = srv_ref
            .accept()
            .await
            .expect("accept must survive bad TLS handshake and accept the next valid client");
        let msg = session.recv_control().await.unwrap();
        assert!(matches!(msg, ControlMessage::Ping { ts_us: 42 }));
        session
            .send_control(&ControlMessage::Pong {
                ts_us: 42,
                rtt_us: 100,
                fps: 60,
                bitrate_kbps: 12_000,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    });

    // First client fails TLS pinning (mirrors aborted Happy Eyeballs loser or bad peer)
    assert!(
        connect_race(&[addr], Some(&wrong_fp), Duration::from_secs(2))
            .await
            .is_err()
    );

    // Second valid client must connect immediately without restarting server
    let (client, _, _) = connect_race(&[addr], Some(&real_fp), Duration::from_secs(2))
        .await
        .expect("second client must succeed after failed handshake");
    client
        .send_control(&ControlMessage::Ping { ts_us: 42 })
        .await
        .unwrap();
    let pong = client.recv_control().await.unwrap();
    assert!(matches!(pong, ControlMessage::Pong { ts_us: 42, .. }));
    client.close();
    srv_task.await.unwrap();
    server.close();
}

#[tokio::test]
async fn server_concurrent_accept_supersedes_idle_client_immediately() {
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let srv_ref = server.clone();
    let srv_task = tokio::spawn(async move {
        let mut accepted = 0;
        while let Some(incoming) = srv_ref.accept_incoming().await {
            accepted += 1;
            tokio::spawn(async move {
                if let Ok(sess) = incoming.accept().await
                    && let Ok(ControlMessage::Ping { ts_us }) = sess.recv_control().await
                {
                    let _ = sess
                        .send_control(&ControlMessage::Pong {
                            ts_us,
                            rtt_us: 10,
                            fps: 60,
                            bitrate_kbps: 12_000,
                        })
                        .await;
                    // Keep session alive until client closes or drains Pong
                    let _ = sess.recv_control().await;
                }
            });
            if accepted == 2 {
                break;
            }
        }
    });

    // Client 1 connects and writes 1 message then hangs open (never disconnects)
    let (c1, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(2))
        .await
        .unwrap();
    c1.send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();
    let _ = c1.recv_control().await.unwrap();

    // Client 2 must connect immediately without waiting for c1's 20s idle timeout
    let (c2, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(2))
        .await
        .expect("client 2 must connect immediately while client 1 is still open");
    c2.send_control(&ControlMessage::Ping { ts_us: 2 })
        .await
        .unwrap();
    let pong = c2.recv_control().await.unwrap();
    assert!(matches!(pong, ControlMessage::Pong { ts_us: 2, .. }));

    c1.close();
    c2.close();
    srv_task.await.unwrap();
    server.close();
}

#[tokio::test]
async fn quic_loopback_audio_frame_and_file_stream_sha256_roundtrip() {
    use vela_protocol::AudioCodec;

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let temp_root = std::env::temp_dir().join(format!(
        "vela_transport_test_{}_{}",
        std::process::id(),
        TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let src_dir = temp_root.join("src");
    let dst_dir = temp_root.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    // Multi-chunk deterministic payload (~196 KiB -> spans >3 streaming 64 KiB chunks)
    let file_bytes: Vec<u8> = (0..(196 * 1024 + 37))
        .map(|i| ((i * 31 + 17) % 251) as u8)
        .collect();
    let src_file = src_dir.join("payload.bin");
    std::fs::write(&src_file, &file_bytes).unwrap();

    let expected_sha256 = {
        let mut h = Sha256::new();
        h.update(&file_bytes);
        let digest: [u8; 32] = h.finalize().into();
        format_fingerprint_hex(&digest)
    };

    let src_for_srv = src_file.clone();
    let expected_for_srv = expected_sha256.clone();
    let server_task = tokio::spawn(async move {
        let session = server.accept().await.expect("accept session");
        let ping = session.recv_control().await.expect("recv ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 777 }));

        // 1. Send an Opus audio frame on its own uni-stream
        let audio_hdr = AudioFrameHeader {
            seq: 77,
            pts_us: 123_456_789,
            sample_rate: 48_000,
            channels: 2,
            codec: AudioCodec::Opus,
        };
        session
            .send_audio_frame(audio_hdr, Bytes::from_static(b"FAKE_OPUS_20MS_FRAME"))
            .await
            .expect("send audio frame");

        // Reject oversized audio payload (>64 KiB) locally
        let huge = Bytes::from(vec![0xAA; MAX_AUDIO_FRAME_BYTES + 1]);
        assert!(session.send_audio_frame(audio_hdr, huge).await.is_err());

        // 2. Stream a multi-chunk file over secondary bidi stream (0x04)
        let (sent_bytes, sent_sha) = session
            .send_file_stream(9001, &src_for_srv)
            .await
            .expect("send file stream");
        assert_eq!(sent_bytes, (196 * 1024 + 37) as u64);
        assert_eq!(sent_sha, expected_for_srv);

        tokio::time::sleep(Duration::from_millis(50)).await;
        server.close();
    });

    let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
        .await
        .expect("client connect");
    client
        .send_control(&ControlMessage::Ping { ts_us: 777 })
        .await
        .expect("open control stream");

    // Receive audio frame
    match client.recv_media().await.expect("recv audio") {
        ReceivedMedia::Audio { header, payload } => {
            assert_eq!(header.seq, 77);
            assert_eq!(header.pts_us, 123_456_789);
            assert_eq!(header.sample_rate, 48_000);
            assert_eq!(header.channels, 2);
            assert_eq!(header.codec, AudioCodec::Opus);
            assert_eq!(&payload[..], b"FAKE_OPUS_20MS_FRAME");
        }
        other => panic!("expected ReceivedMedia::Audio, got {other:?}"),
    }

    // Accept streamed file and verify disk bytes + SHA-256
    let (xfer_id, received_path, recv_bytes, recv_sha) = client
        .accept_file_stream(&dst_dir)
        .await
        .expect("accept file stream");
    assert_eq!(xfer_id, 9001);
    assert_eq!(recv_bytes, file_bytes.len() as u64);
    assert_eq!(recv_sha, expected_sha256);
    assert!(received_path.starts_with(&dst_dir));
    let disk_bytes = std::fs::read(&received_path).unwrap();
    assert_eq!(disk_bytes, file_bytes);

    client.close();
    server_task.await.unwrap();
    let _ = std::fs::remove_dir_all(&temp_root);
}

#[test]
fn p2p_secret_key_persists_with_0600_and_validates_relay_url() {
    let temp_dir = std::env::temp_dir().join(format!(
        "vela_p2p_key_test_{}_{}",
        std::process::id(),
        TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let k1 = p2p::load_or_generate_secret_key(Some(&temp_dir)).unwrap();
    let k2 = p2p::load_or_generate_secret_key(Some(&temp_dir)).unwrap();
    assert_eq!(k1.public(), k2.public());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(temp_dir.join("p2p_secret.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Ephemeral keys differ
    let e1 = p2p::load_or_generate_secret_key(None).unwrap();
    let e2 = p2p::load_or_generate_secret_key(None).unwrap();
    assert_ne!(e1.public(), e2.public());

    // Relay URL validation
    assert!(p2p::parse_custom_relay_url(None).unwrap().is_none());
    assert!(p2p::parse_custom_relay_url(Some("   ")).unwrap().is_none());
    assert!(
        p2p::parse_custom_relay_url(Some("https://relay.example.com"))
            .unwrap()
            .is_some()
    );
    assert!(
        p2p::parse_custom_relay_url(Some("http://127.0.0.1:3340"))
            .unwrap()
            .is_some()
    );
    assert!(p2p::parse_custom_relay_url(Some("ftp://relay.example.com")).is_err());
    assert!(p2p::parse_custom_relay_url(Some("relay.example.com")).is_err());

    let _ = std::fs::remove_dir_all(&temp_dir);
}



#[tokio::test]
async fn usb_bridge_provenance_rejects_direct_loopback_udp_and_clears_on_close() {
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    let udp_addr = server.local_addr().unwrap();
    let bridge_port = server
        .usb_bridge_port()
        .expect("ephemeral server must bind USB bridge");
    let fp = server.fingerprint_hex();

    // 1. Direct loopback UDP dialing the QUIC port directly MUST NOT claim USB bridge provenance.
    let srv_direct = Arc::clone(&server);
    let direct_accept = tokio::spawn(async move { srv_direct.accept().await.unwrap() });
    let (direct_client, _, _) = connect_race(&[udp_addr], Some(&fp), Duration::from_secs(3))
        .await
        .expect("direct loopback UDP connect");
    direct_client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();
    let direct_server_sess = direct_accept.await.unwrap();
    assert!(direct_server_sess.remote_address().ip().is_loopback());
    assert!(
        !direct_server_sess.is_via_usb_bridge(),
        "direct loopback UDP must NOT spoof USB bridge provenance"
    );
    drop(direct_client);
    drop(direct_server_sess);

    // 2. Real UsbBridgeServer connection proves provenance while open and clears on drop.
    let srv_usb = Arc::clone(&server);
    let usb_accept = tokio::spawn(async move { srv_usb.accept().await.unwrap() });
    let (usb_client, label, _) = connect_race_with_p2p_and_usb(
        &[],
        Some(&fp),
        None,
        false,
        None,
        Some(bridge_port),
        Duration::from_secs(3),
    )
    .await
    .expect("USB bridge connect");
    assert_eq!(label, "usb:wired");
    usb_client
        .send_control(&ControlMessage::Ping { ts_us: 2 })
        .await
        .unwrap();
    let usb_server_sess = usb_accept.await.unwrap();
    assert!(usb_server_sess.is_via_usb_bridge());
    drop(usb_client);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while usb_server_sess.is_via_usb_bridge() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        !usb_server_sess.is_via_usb_bridge(),
        "USB bridge provenance must clear after bridge client closes"
    );
    server.close();
    assert!(!server.is_accept_loop_alive());
}

#[tokio::test]
async fn usb_bridge_loopback_quic_handshake_control_and_video() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let bridge_port = server
        .usb_bridge_port()
        .expect("ephemeral server must bind USB bridge");
    let fp = server.fingerprint_hex();

    let server_task = tokio::spawn(async move {
        let session = server.accept().await.expect("accept usb session");
        assert!(
            session.is_via_usb_bridge(),
            "session accepted via UsbBridgeServer must report verified USB bridge provenance"
        );
        assert!(
            server.is_accept_loop_alive(),
            "accept loop must be alive while serving"
        );
        let ping = session.recv_control().await.expect("recv ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 9090 }));
        session
            .send_control(&ControlMessage::Pong {
                ts_us: 9090,
                rtt_us: 300,
                fps: 120,
                bitrate_kbps: 45_000,
            })
            .await
            .expect("send pong");
        session
            .send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 1,
                    pts_us: 8_333,
                    width: 2800,
                    height: 1752,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME | vela_protocol::VIDEO_FLAG_TEN_BIT,
                },
                Bytes::from(vec![0xAB; 16 * 1024]),
            )
            .await
            .expect("send video over usb bridge");
        tokio::time::sleep(Duration::from_millis(80)).await;
        server.close();
    });

    let (client, label, observed_fp) = connect_race_with_p2p_and_usb(
        &[],
        Some(&fp),
        None,
        false,
        None,
        Some(bridge_port),
        Duration::from_secs(3),
    )
    .await
    .expect("connect over USB bridge");
    assert_eq!(label, "usb:wired");
    assert_eq!(observed_fp, fp);
    assert!(client.is_via_usb_bridge());

    client
        .send_control(&ControlMessage::Ping { ts_us: 9090 })
        .await
        .unwrap();
    let pong = client.recv_control().await.unwrap();
    assert!(matches!(
        pong,
        ControlMessage::Pong {
            ts_us: 9090,
            fps: 120,
            ..
        }
    ));

    match client.recv_media().await.unwrap() {
        ReceivedMedia::Video { header, payload } => {
            assert!(header.is_keyframe());
            assert!(header.is_ten_bit());
            assert_eq!(payload.len(), 16 * 1024);
        }
        other => panic!("expected video over usb bridge, got {other:?}"),
    }

    client.close();
    server_task.await.unwrap();
}

#[tokio::test]
async fn concurrent_uni_demux_fast_input_cursor_and_audio_video() {
    use vela_protocol::{AudioCodec, FastInputOp};

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let server_task = tokio::spawn(async move {
        let session = server.accept().await.expect("accept session");
        let _ = session.recv_control().await.expect("recv ping");

        // Receive two binary FastInput packets from client on persistent 0x05 stream
        let p1 = session.recv_fast_input().await.expect("fast input 1");
        assert_eq!(p1.op_kind().unwrap(), FastInputOp::PointerMove);
        assert!((p1.f0 - 0.25).abs() < 1e-6);
        assert!((p1.f1 - 0.75).abs() < 1e-6);

        let p2 = session.recv_fast_input().await.expect("fast input 2");
        assert_eq!(p2.op_kind().unwrap(), FastInputOp::Stylus);
        assert_eq!(p2.flags, 0x05);
        assert!((p2.f2 - 0.9).abs() < 1e-6);

        // Send cursor update with PNG + position-only cursor update on persistent 0x06 stream
        session
            .send_cursor_update(
                CursorUpdateHeader {
                    visible: true,
                    hot_x: 3,
                    hot_y: 5,
                    width: 24,
                    height: 24,
                    x_norm: 0.4,
                    y_norm: 0.6,
                    shape_hash: 0x1122_3344_5566_7788,
                    img_len: 8,
                    in_bounds: true,
                    input_echo_seq: 0,
                },
                Bytes::from_static(b"\x89PNGDATA"),
            )
            .await
            .expect("send cursor with image");

        session
            .send_cursor_update(
                CursorUpdateHeader {
                    visible: true,
                    hot_x: 3,
                    hot_y: 5,
                    width: 24,
                    height: 24,
                    x_norm: 0.45,
                    y_norm: 0.65,
                    shape_hash: 0x1122_3344_5566_7788,
                    img_len: 0,
                    in_bounds: true,
                    input_echo_seq: 0,
                },
                Bytes::new(),
            )
            .await
            .expect("send cursor move");

        // Send a large 128KB video IDR concurrently with a 20ms Opus audio frame
        session
            .send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 1,
                    pts_us: 10_000,
                    width: 2560,
                    height: 1600,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                Bytes::from(vec![0x5A; 128 * 1024]),
            )
            .await
            .expect("send large video");

        session
            .send_audio_frame(
                AudioFrameHeader {
                    seq: 12,
                    pts_us: 20_000,
                    sample_rate: 48_000,
                    channels: 2,
                    codec: AudioCodec::Opus,
                },
                Bytes::from_static(b"OPUS_CONCURRENT"),
            )
            .await
            .expect("send audio");

        tokio::time::sleep(Duration::from_millis(100)).await;
        server.close();
    });

    let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
        .await
        .expect("client connect");
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();

    client
        .send_fast_input(FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.25,
            f1: 0.75,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        })
        .await
        .unwrap();
    client
        .send_fast_input(FastInputPacket {
            op: FastInputOp::Stylus as u8,
            flags: 0x05,
            aux: 1,
            f0: 0.3,
            f1: 0.4,
            f2: 0.9,
            f3: 10.0,
            f4: -5.0,
        })
        .await
        .unwrap();

    let mut got_png_cursor = false;
    let mut got_pos_cursor = false;
    for _ in 0..2 {
        let (c, png) = client.recv_cursor_update().await.expect("cursor update");
        assert!(c.visible);
        assert_eq!(c.shape_hash, 0x1122_3344_5566_7788);
        if !png.is_empty() {
            assert_eq!(&png[..], b"\x89PNGDATA");
            got_png_cursor = true;
        } else {
            assert_eq!(c.img_len, 0);
            assert!((c.x_norm - 0.45).abs() < 1e-6);
            got_pos_cursor = true;
        }
    }
    assert!(got_png_cursor && got_pos_cursor);

    let mut got_video = false;
    let mut got_audio = false;
    for _ in 0..2 {
        match client.recv_media().await.expect("recv media") {
            ReceivedMedia::Audio { header, payload } => {
                assert_eq!(header.seq, 12);
                assert_eq!(&payload[..], b"OPUS_CONCURRENT");
                got_audio = true;
            }
            ReceivedMedia::Video { payload, .. } => {
                assert_eq!(payload.len(), 128 * 1024);
                got_video = true;
            }
            other => panic!("unexpected media: {other:?}"),
        }
    }
    assert!(got_video && got_audio);

    client.close();
    server_task.await.unwrap();
}

#[tokio::test]
async fn mutual_auth_rejects_unauthorized_peer_and_enrolls_via_pairing_token() {
    let cert_dir = std::env::temp_dir().join(format!(
        "vela_mtls_auth_test_{}_{}",
        std::process::id(),
        TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&cert_dir);

    let server =
        Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir)).unwrap());
    assert!(
        server.is_auth_enforced(),
        "persistent host with cert_dir MUST enforce mutual auth by default"
    );
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();
    let initial_token = server.pairing_token();

    let client_a_id = ClientIdentity::generate_ephemeral().unwrap();
    let client_b_id = ClientIdentity::generate_ephemeral().unwrap();

    let active_peer = Arc::new(std::sync::Mutex::new(Option::<String>::None));
    let rejected_count = Arc::new(AtomicUsize::new(0));
    let srv = server.clone();
    let active_peer_srv = active_peer.clone();
    let rejected_srv = rejected_count.clone();
    let srv_task = tokio::spawn(async move {
        while let Some(inc) = srv.accept_incoming().await {
            let active_peer = active_peer_srv.clone();
            let rejected = rejected_srv.clone();
            tokio::spawn(async move {
                let session = match inc.accept().await {
                    Ok(s) => s,
                    Err(_) => {
                        rejected.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                };
                *active_peer.lock().unwrap_or_else(|e| e.into_inner()) =
                    session.peer_auth_id().map(str::to_string);
                while let Ok(msg) = session.recv_control().await {
                    match msg {
                        ControlMessage::Hello { .. } => {
                            let _ = session
                                .send_control(&ControlMessage::HelloAck {
                                    protocol_version: PROTOCOL_VERSION,
                                    host_name: "AuthMac".into(),
                                    display_width: 1280,
                                    display_height: 720,
                                    scale: 2,
                                    orientation: Orientation::Landscape,
                                    active_codec: VideoCodec::Hevc,
                                })
                                .await;
                        }
                        ControlMessage::Ping { ts_us } => {
                            let _ = session
                                .send_control(&ControlMessage::Pong {
                                    ts_us,
                                    rtt_us: 100,
                                    fps: 60,
                                    bitrate_kbps: 20_000,
                                })
                                .await;
                        }
                        ControlMessage::Disconnect => break,
                        _ => {}
                    }
                }
            });
        }
    });

    // 1. Unauthorized client B with wrong token is rejected
    let (bad_b, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_b_id, Duration::from_secs(2))
            .await
            .unwrap();
    bad_b
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "Intruder".into(),
            width: 1000,
            height: 1000,
            scale: 2,
            orientation: Orientation::Portrait,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some("wrong-token".into()),
            client_id: None,
        })
        .await
        .unwrap();
    let err = tokio::time::timeout(Duration::from_secs(2), bad_b.recv_control())
        .await
        .unwrap()
        .expect_err("unauthorized client MUST be closed by host");
    assert!(
        matches!(err, TransportError::Unauthorized(_))
            && err.to_string().contains("401")
            && err.to_string().contains("unauthorized"),
        "unauthorized peer must receive explicit 401 reason, got: {err}"
    );

    // 2. Client A pairs with valid pairing_token -> enrolled and Hello replayed cleanly
    let (good_a, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_a_id, Duration::from_secs(2))
            .await
            .unwrap();
    good_a
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "AuthorizedPhone".into(),
            width: 1260,
            height: 2800,
            scale: 2,
            orientation: Orientation::Portrait,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some(initial_token.clone()),
            client_id: Some("phone-a".into()),
        })
        .await
        .unwrap();
    let ack = tokio::time::timeout(Duration::from_secs(2), good_a.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ack, ControlMessage::HelloAck { .. }));

    let expected_a_peer = format!("tls:{}", client_a_id.fingerprint_hex());
    assert_eq!(
        active_peer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref(),
        Some(expected_a_peer.as_str())
    );
    // Single-use pairing token must auto-rotate immediately upon first peer enrollment!
    let auto_rotated_token = server.pairing_token();
    assert_ne!(
        auto_rotated_token, initial_token,
        "pairing token must auto-rotate immediately after enrolling a new device"
    );
    assert_eq!(server.authorized_peer_count(), 1);

    // 3. Unauthorized client B tries to connect while A is active -> rejected & CANNOT displace A
    let (bad_b2, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_b_id, Duration::from_secs(2))
            .await
            .unwrap();
    bad_b2
        .send_control(&ControlMessage::Ping { ts_us: 999 })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), bad_b2.recv_control())
            .await
            .unwrap()
            .is_err()
    );
    // Client A's active session is completely undisturbed!
    good_a
        .send_control(&ControlMessage::Ping { ts_us: 77 })
        .await
        .unwrap();
    let pong_a = tokio::time::timeout(Duration::from_secs(2), good_a.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(pong_a, ControlMessage::Pong { ts_us: 77, .. }));
    assert_eq!(
        active_peer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref(),
        Some(expected_a_peer.as_str())
    );
    good_a.close();

    // 4. Rotate pairing token: old token no longer enrolls B, while enrolled A reconnects WITHOUT token!
    let new_token = server.rotate_pairing_token().unwrap();
    assert_ne!(new_token, initial_token);

    let (bad_b3, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_b_id, Duration::from_secs(2))
            .await
            .unwrap();
    bad_b3
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "StaleToken".into(),
            width: 1000,
            height: 1000,
            scale: 2,
            orientation: Orientation::Portrait,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some(initial_token),
            client_id: None,
        })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), bad_b3.recv_control())
            .await
            .unwrap()
            .is_err()
    );

    let (reconn_a, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_a_id, Duration::from_secs(2))
            .await
            .unwrap();
    reconn_a
        .send_control(&ControlMessage::Ping { ts_us: 88 })
        .await
        .unwrap();
    let pong_reconn = tokio::time::timeout(Duration::from_secs(2), reconn_a.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        pong_reconn,
        ControlMessage::Pong { ts_us: 88, .. }
    ));
    reconn_a.close();

    // 5. Emergency revoke-all removes enrolled client A and rotates pairing token again
    let (revoked_count, post_revoke_token) =
        server.revoke_all_authorized_peers_and_rotate().unwrap();
    assert_eq!(revoked_count, 1);
    assert_eq!(server.authorized_peer_count(), 0);
    assert_ne!(post_revoke_token, new_token);

    let (revoked_a, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_a_id, Duration::from_secs(2))
            .await
            .unwrap();
    revoked_a
        .send_control(&ControlMessage::Ping { ts_us: 99 })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), revoked_a.recv_control())
            .await
            .unwrap()
            .is_err(),
        "revoked peer MUST be rejected on reconnect"
    );

    assert!(rejected_count.load(Ordering::SeqCst) >= 4);
    server.close();
    srv_task.abort();
    let _ = std::fs::remove_dir_all(&cert_dir);
}


#[test]
fn unified_ed25519_client_key_matches_tls_cert_and_iroh_endpoint_id() {
    let id = ClientIdentity::generate_ephemeral().expect("ephemeral client identity");
    let seed = id
        .ed25519_secret_seed()
        .expect("extract Ed25519 seed from PKCS#8 DER");
    let cert_pk = id
        .ed25519_pubkey()
        .expect("extract Ed25519 pubkey from X.509 DER");
    let iroh_secret = iroh::SecretKey::from_bytes(&seed);
    assert_eq!(
        iroh_secret.public().as_bytes(),
        &cert_pk,
        "iroh SecretKey derived from client_key.der MUST match SPKI Ed25519 pubkey in client_cert.der"
    );
    assert_eq!(
        iroh_secret.public().to_string(),
        format_fingerprint_hex(&cert_pk),
        "iroh EndpointId string MUST equal lowercase 64-hex Ed25519 pubkey"
    );
}



#[tokio::test]
async fn binary_asset_0x07_and_client_virtual_mic_0x08_roundtrip_over_quic() {
    use vela_protocol::{AssetKind, AudioCodec};

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.unwrap();
        let msg = sess.recv_control().await.unwrap();
        assert_eq!(msg, ControlMessage::AudioMicControl { mic_enabled: true });

        // Receive Client -> Host virtual mic audio frame (0x08)
        let (mic_hdr, mic_bytes) =
            tokio::time::timeout(Duration::from_secs(2), sess.recv_client_audio_frame())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(mic_hdr.seq, 7);
        assert_eq!(mic_hdr.sample_rate, 48_000);
        assert_eq!(mic_hdr.channels, 1);
        assert_eq!(mic_hdr.codec, AudioCodec::Opus);
        assert_eq!(&mic_bytes[..], b"opus-client-mic-frame");

        // Send Host -> Client low-priority binary assets (0x07)
        sess.send_binary_asset(
            AssetFrameHeader {
                asset_kind: AssetKind::AppIcon,
                asset_id: 1001,
                flags: 1,
                payload_len: 0,
            },
            Bytes::from_static(b"\x89PNG-app-icon-payload"),
        )
        .await
        .unwrap();

        // Receive Client -> Host clipboard image binary asset (0x07)
        let (clip_hdr, clip_bytes) =
            tokio::time::timeout(Duration::from_secs(2), sess.recv_binary_asset())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(clip_hdr.asset_kind, AssetKind::ClipboardImage);
        assert_eq!(clip_hdr.asset_id, 2002);
        assert_eq!(clip_hdr.flags, 2);
        assert_eq!(clip_hdr.payload_len as usize, clip_bytes.len());
        assert_eq!(&clip_bytes[..], b"webp-clipboard-image-bytes");

        // Oversized binary asset (> MAX_BINARY_ASSET_BYTES) must be rejected on send
        let oversized = Bytes::from(vec![0u8; MAX_BINARY_ASSET_BYTES + 1]);
        assert!(
            sess.send_binary_asset(
                AssetFrameHeader {
                    asset_kind: AssetKind::WindowThumbnail,
                    asset_id: 9999,
                    flags: 0,
                    payload_len: 0,
                },
                oversized,
            )
            .await
            .is_err()
        );

        sess.send_control(&ControlMessage::Pong {
            ts_us: 88,
            rtt_us: 100,
            fps: 120,
            bitrate_kbps: 30_000,
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        server.close();
    });

    let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
        .await
        .unwrap();
    client
        .send_control(&ControlMessage::AudioMicControl { mic_enabled: true })
        .await
        .unwrap();

    client
        .send_client_audio_frame(
            AudioFrameHeader {
                seq: 7,
                pts_us: 42_000,
                sample_rate: 48_000,
                channels: 1,
                codec: AudioCodec::Opus,
            },
            Bytes::from_static(b"opus-client-mic-frame"),
        )
        .await
        .unwrap();

    let (icon_hdr, icon_bytes) =
        tokio::time::timeout(Duration::from_secs(2), client.recv_binary_asset())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(icon_hdr.asset_kind, AssetKind::AppIcon);
    assert_eq!(icon_hdr.asset_id, 1001);
    assert_eq!(&icon_bytes[..], b"\x89PNG-app-icon-payload");

    client
        .send_binary_asset(
            AssetFrameHeader {
                asset_kind: AssetKind::ClipboardImage,
                asset_id: 2002,
                flags: 2,
                payload_len: 0,
            },
            Bytes::from_static(b"webp-clipboard-image-bytes"),
        )
        .await
        .unwrap();

    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), client.recv_control())
            .await
            .unwrap()
            .unwrap(),
        ControlMessage::Pong { ts_us: 88, .. }
    ));
    client.close();
    srv_task.await.unwrap();
}

#[tokio::test]
async fn send_video_4mbps_high_rtt_quic_delivers_350kb_idr_without_stall_abort_or_abr_collapse()
{
    use std::collections::VecDeque;

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let srv_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    // Real UDP rate-limiter + latency shaper proxy: 4 Mbps server->client + 60ms RTT (30ms each way).
    let front_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let proxy_addr = front_sock.local_addr().unwrap();
    let client_addr_slot: Arc<std::sync::Mutex<Option<SocketAddr>>> =
        Arc::new(std::sync::Mutex::new(None));

    let (c2s_tx, mut c2s_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let (s2c_tx, mut s2c_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();

    let front_rx_sock = front_sock.clone();
    let client_slot_w = client_addr_slot.clone();
    let c2s_read_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = front_rx_sock.recv_from(&mut buf).await {
            *client_slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(from);
            let _ = c2s_tx.send((
                Instant::now() + Duration::from_millis(30),
                buf[..n].to_vec(),
            ));
        }
    });
    let back_tx_sock = back_sock.clone();
    let c2s_write_task = tokio::spawn(async move {
        let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
        loop {
            if let Some((due, _)) = q.front().cloned() {
                tokio::select! {
                    biased;
                    msg = c2s_rx.recv() => match msg {
                        Some(item) => q.push_back(item),
                        None => break,
                    },
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                        if let Some((_, pkt)) = q.pop_front() {
                            let _ = back_tx_sock.send_to(&pkt, srv_addr).await;
                        }
                    }
                }
            } else {
                match c2s_rx.recv().await {
                    Some(item) => q.push_back(item),
                    None => break,
                }
            }
        }
    });

    // 4 Mbps = 500_000 bytes/sec downlink serialization + 30ms one-way propagation delay.
    let back_rx_sock = back_sock.clone();
    let s2c_read_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let mut next_wire_free = Instant::now();
        while let Ok((n, _)) = back_rx_sock.recv_from(&mut buf).await {
            let now = Instant::now();
            let ser_time = Duration::from_secs_f64((n as f64 * 8.0) / 4_000_000.0);
            next_wire_free = next_wire_free.max(now) + ser_time;
            let deliver_at = next_wire_free + Duration::from_millis(30);
            let _ = s2c_tx.send((deliver_at, buf[..n].to_vec()));
        }
    });
    let front_tx_sock = front_sock.clone();
    let client_slot_r = client_addr_slot.clone();
    let s2c_write_task = tokio::spawn(async move {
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
                                let _ = front_tx_sock.send_to(&pkt, dst).await;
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

    let idr_len = 350 * 1024;
    let idr_payload = Bytes::from(vec![0x5Au8; idr_len]);
    let p_payload = Bytes::from(vec![0x3Cu8; 8 * 1024]);
    let total_p_frames = 12u32;

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let idr_for_srv = idr_payload.clone();
    let p_for_srv = p_payload.clone();
    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept over 4Mbps proxy");
        let _ = sess.recv_control().await.unwrap();

        let mut abr = AbrController::new(12_000);
        let mut prev_stats = sess.connection_stats_snapshot();
        let mut min_abr_kbps = 12_000u32;

        // Feed 350 KB IDR (takes ~700ms on 4 Mbps link, well above 200ms P-frame stall timer!)
        let stalled_idr = sess
            .send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 0,
                    pts_us: 0,
                    width: 2560,
                    height: 1600,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                idr_for_srv,
            )
            .await
            .expect("send 350KB IDR");
        assert!(!stalled_idr, "initial 350KB IDR must not flag stall");

        // Follow with 33ms-paced P-frames while IDR actively drains across the 4 Mbps link.
        for fid in 1..=total_p_frames {
            tokio::time::sleep(Duration::from_millis(33)).await;
            let stalled = sess
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: fid,
                        pts_us: u64::from(fid) * 33_333,
                        width: 2560,
                        height: 1600,
                        codec: VideoCodec::Hevc,
                        flags: 0,
                    },
                    p_for_srv.clone(),
                )
                .await
                .expect("send P-frame");
            assert!(
                !stalled,
                "P-frame {fid} must NOT falsely flag needs_idr while 350KB IDR drains at 4 Mbps"
            );
            if fid % 4 == 0 {
                let cur = sess.connection_stats_snapshot();
                let action = abr.on_network_sample(
                    TransportStatsSample {
                        rtt: sess.rtt(),
                        lost_packets_delta: cur.0.saturating_sub(prev_stats.0),
                        sent_packets_delta: cur.1.saturating_sub(prev_stats.1),
                        congestion_events_delta: cur.2.saturating_sub(prev_stats.2),
                        ..Default::default()
                    },
                    stalled,
                );
                prev_stats = cur;
                min_abr_kbps = min_abr_kbps.min(action.target_bitrate_kbps);
            }
        }

        assert!(
            min_abr_kbps > crate::abr::ABR_MIN_KBPS,
            "ABR must not collapse to 2 Mbps floor during normal 350KB IDR drain (min={min_abr_kbps})"
        );

        let _ = done_rx.await;
        server.close();
    });

    let (client, _, _) = connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(5))
        .await
        .expect("connect via 4Mbps proxy");
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();

    let mut received_frames = Vec::new();
    while received_frames.len() <= total_p_frames as usize {
        if let ReceivedMedia::Video { header, payload } =
            tokio::time::timeout(Duration::from_secs(8), client.recv_media())
                .await
                .expect("complete 350KB IDR + P-frames must arrive over 4Mbps/60ms QUIC")
                .expect("recv_media")
        {
            if header.frame_id == 0 {
                assert!(header.is_keyframe());
                assert_eq!(
                    payload.len(),
                    idr_len,
                    "350KB IDR must arrive intact without RESET_STREAM(1) abort"
                );
            } else {
                assert_eq!(payload.len(), p_payload.len());
            }
            received_frames.push((header.gop_id, header.frame_id));
        }
    }
    let expected: Vec<(u32, u32)> = (0..=total_p_frames).map(|f| (1, f)).collect();
    assert_eq!(received_frames, expected);

    let _ = done_tx.send(());
    client.close();
    srv_task.await.unwrap();
    c2s_read_task.abort();
    c2s_write_task.abort();
    s2c_read_task.abort();
    s2c_write_task.abort();
}

#[tokio::test]
async fn send_file_stream_with_progress_emits_throttled_monotonic_updates() {
    let temp_root = std::env::temp_dir().join(format!(
        "vela_file_progress_test_{}_{}",
        std::process::id(),
        TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let dest_dir = temp_root.join("recv");
    std::fs::create_dir_all(&dest_dir).unwrap();
    let src_file = temp_root.join("large_2mib.bin");

    // 2 MiB + 128 KiB -> guarantees >= 4 intermediate >=512 KiB progress callbacks.
    let file_len = 2 * 1024 * 1024 + 128 * 1024;
    let payload: Vec<u8> = (0..file_len)
        .map(|i: usize| (i.wrapping_mul(31) & 0xFF) as u8)
        .collect();
    std::fs::write(&src_file, &payload).unwrap();

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let dest_for_srv = dest_dir.clone();
    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.unwrap();
        let _ = sess.recv_control().await.unwrap();
        let res = sess.accept_file_stream(&dest_for_srv).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        server.close();
        res
    });

    let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
        .await
        .unwrap();
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();

    let mut progress_events: Vec<(u64, u64)> = Vec::new();
    let (sent_bytes, sent_sha) = client
        .send_file_stream_with_progress(404, &src_file, |bytes_done, total_bytes| {
            progress_events.push((bytes_done, total_bytes));
        })
        .await
        .expect("send_file_stream_with_progress");

    assert_eq!(sent_bytes, file_len as u64);
    assert!(
        progress_events.len() >= 3,
        "expected >= 3 intermediate throttled progress events for 2.125 MiB file, got {progress_events:?}"
    );
    let mut prev_done = 0u64;
    for &(done, total) in &progress_events {
        assert_eq!(total, file_len as u64);
        assert!(done > prev_done && done < total);
        prev_done = done;
    }

    let (recv_id, recv_path, recv_bytes, recv_sha) = srv_task.await.unwrap();
    assert_eq!(recv_id, 404);
    assert_eq!(recv_bytes, file_len as u64);
    assert_eq!(recv_sha, sent_sha);
    assert_eq!(std::fs::read(&recv_path).unwrap(), payload);

    client.close();
    let _ = std::fs::remove_dir_all(&temp_root);
}


#[tokio::test]
async fn direct_quic_loopback_respects_rfc9000_1200b_floor_without_pmtud_expansion() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let host = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let relay = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let via = relay.local_addr().unwrap();
    let (size_tx, mut size_rx) = tokio::sync::mpsc::unbounded_channel::<usize>();
    let forward = tokio::spawn(async move {
        let mut buf = [0u8; 65536];
        let mut client_addr = None;
        loop {
            let Ok((n, src)) = relay.recv_from(&mut buf).await else {
                break;
            };
            let dst = if src == host {
                match client_addr {
                    Some(addr) => addr,
                    None => continue,
                }
            } else {
                client_addr.get_or_insert(src);
                host
            };
            let _ = size_tx.send(n);
            let _ = relay.send_to(&buf[..n], dst).await;
        }
    });

    let payload_len = 96 * 1024;
    let srv_task = tokio::spawn(async move {
        let s = server.accept().await.unwrap();
        let _ = s.recv_control().await.unwrap();
        s.send_video_frame(
            VideoFrameHeader {
                gop_id: 1,
                frame_id: 1,
                pts_us: 1000,
                width: 1280,
                height: 720,
                codec: VideoCodec::Hevc,
                flags: VIDEO_FLAG_KEYFRAME,
            },
            Bytes::from(vec![0x5Au8; payload_len]),
        )
        .await
        .unwrap();
        (server, s)
    });

    let (client, _, _) = connect_race(&[via], Some(&fp), Duration::from_secs(3))
        .await
        .unwrap();
    client
        .send_control(&ControlMessage::Ping { ts_us: 77 })
        .await
        .unwrap();
    match tokio::time::timeout(Duration::from_secs(3), client.recv_media())
        .await
        .unwrap()
        .unwrap()
    {
        ReceivedMedia::Video { payload, .. } => assert_eq!(payload.len(), payload_len),
        other => panic!("expected video frame, got {other:?}"),
    }

    let (server, _srv_sess) = srv_task.await.unwrap();
    let mut max_udp = 0usize;
    let mut count = 0usize;
    while let Ok(sz) = size_rx.try_recv() {
        max_udp = max_udp.max(sz);
        count += 1;
    }
    assert!(count > 50, "expected multi-packet video transfer");
    assert_eq!(
        max_udp,
        usize::from(QUIC_RFC9000_MIN_UDP_PAYLOAD),
        "PMTUD-disabled QUIC must stay pinned at the RFC 9000 1200B floor without expanding"
    );
    forward.abort();
    client.close();
    server.close();
}





#[tokio::test]
async fn usb_priority_prefer_usb_picks_wired_over_live_lan_listener() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let lan_addr = server.local_addr().unwrap();
    let bridge_port = server.usb_bridge_port().expect("ephemeral usb bridge");
    let fp = server.fingerprint_hex();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept usb session");
        let ping = sess.recv_control().await.expect("recv ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 7001 }));
        sess.send_control(&ControlMessage::Pong {
            ts_us: 7001,
            rtt_us: 100,
            fps: 120,
            bitrate_kbps: 40_000,
        })
        .await
        .expect("send pong");
        tokio::time::sleep(Duration::from_millis(30)).await;
        server.close();
    });

    let (client, label, observed_fp) = connect_race_with_options(
        &[lan_addr],
        Some(&fp),
        None,
        false,
        None,
        Some(bridge_port),
        UsbTransportPriority::PreferUsb,
        Duration::from_secs(3),
    )
    .await
    .expect("PreferUsb must connect over active USB bridge");
    assert_eq!(label, "usb:wired");
    assert_eq!(observed_fp, fp);
    assert!(client.is_via_usb_bridge());

    client
        .send_control(&ControlMessage::Ping { ts_us: 7001 })
        .await
        .unwrap();
    assert!(matches!(
        client.recv_control().await.unwrap(),
        ControlMessage::Pong { ts_us: 7001, .. }
    ));
    client.close();
    srv_task.await.unwrap();
}

#[tokio::test]
async fn usb_priority_prefer_usb_wakes_lan_immediately_on_econnrefused() {
    // Warm up TLS crypto provider and client identity so cold keygen doesn't skew latency.
    tls::install_crypto_provider();
    let _ = default_client_identity();

    // Reserve and immediately release an ephemeral localhost TCP port so it returns ECONNREFUSED.
    let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_usb_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let lan_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept lan session");
        let ping = sess.recv_control().await.expect("recv ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 7002 }));
        sess.send_control(&ControlMessage::Pong {
            ts_us: 7002,
            rtt_us: 100,
            fps: 120,
            bitrate_kbps: 40_000,
        })
        .await
        .expect("send pong");
        tokio::time::sleep(Duration::from_millis(20)).await;
        server.close();
    });

    let started = Instant::now();
    let (client, label, observed_fp) = connect_race_with_options(
        &[lan_addr],
        Some(&fp),
        None,
        false,
        None,
        Some(closed_usb_port),
        UsbTransportPriority::PreferUsb,
        Duration::from_secs(3),
    )
    .await
    .expect("PreferUsb must fall back immediately to LAN when USB port is refused");
    let elapsed = started.elapsed();

    assert_eq!(label, lan_addr.to_string());
    assert_eq!(observed_fp, fp);
    assert!(
        elapsed < Duration::from_millis(50),
        "PreferUsb must wake LAN immediately on ECONNREFUSED (<50ms, not waiting 60ms), took {elapsed:?}"
    );

    client
        .send_control(&ControlMessage::Ping { ts_us: 7002 })
        .await
        .unwrap();
    assert!(matches!(
        client.recv_control().await.unwrap(),
        ControlMessage::Pong { ts_us: 7002, .. }
    ));
    client.close();
    srv_task.await.unwrap();
}

#[tokio::test]
async fn usb_priority_prefer_lan_lets_lan_win_over_usb_bridge() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let lan_addr = server.local_addr().unwrap();
    let bridge_port = server.usb_bridge_port().expect("ephemeral usb bridge");
    let fp = server.fingerprint_hex();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept lan session");
        let ping = sess.recv_control().await.expect("recv ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 7003 }));
        sess.send_control(&ControlMessage::Pong {
            ts_us: 7003,
            rtt_us: 100,
            fps: 120,
            bitrate_kbps: 40_000,
        })
        .await
        .expect("send pong");
        tokio::time::sleep(Duration::from_millis(30)).await;
        server.close();
    });

    let (client, label, observed_fp) = connect_race_with_options(
        &[lan_addr],
        Some(&fp),
        None,
        false,
        None,
        Some(bridge_port),
        UsbTransportPriority::PreferLan,
        Duration::from_secs(3),
    )
    .await
    .expect("PreferLan must connect over LAN");
    assert_eq!(label, lan_addr.to_string());
    assert_eq!(observed_fp, fp);

    client
        .send_control(&ControlMessage::Ping { ts_us: 7003 })
        .await
        .unwrap();
    assert!(matches!(
        client.recv_control().await.unwrap(),
        ControlMessage::Pong { ts_us: 7003, .. }
    ));
    client.close();
    srv_task.await.unwrap();
}

#[tokio::test]
async fn usb_priority_usb_only_dials_usb_and_never_touches_live_lan_when_closed() {
    // 1. Active USB bridge -> connects over "usb:wired".
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let lan_addr = server.local_addr().unwrap();
    let bridge_port = server.usb_bridge_port().expect("ephemeral usb bridge");
    let fp = server.fingerprint_hex();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept usb-only session");
        let ping = sess.recv_control().await.expect("recv ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 7004 }));
        sess.send_control(&ControlMessage::Pong {
            ts_us: 7004,
            rtt_us: 100,
            fps: 120,
            bitrate_kbps: 40_000,
        })
        .await
        .expect("send pong");
        tokio::time::sleep(Duration::from_millis(30)).await;
        server.close();
    });

    let (client, label, observed_fp) = connect_race_with_options(
        &[lan_addr],
        Some(&fp),
        None,
        false,
        None,
        Some(bridge_port),
        UsbTransportPriority::UsbOnly,
        Duration::from_secs(3),
    )
    .await
    .expect("UsbOnly must connect when USB bridge is active");
    assert_eq!(label, "usb:wired");
    assert_eq!(observed_fp, fp);
    assert!(client.is_via_usb_bridge());
    client
        .send_control(&ControlMessage::Ping { ts_us: 7004 })
        .await
        .unwrap();
    assert!(matches!(
        client.recv_control().await.unwrap(),
        ControlMessage::Pong { ts_us: 7004, .. }
    ));
    client.close();
    srv_task.await.unwrap();

    // 2. Closed USB bridge -> MUST fail cleanly with "usb-only: ..." WITHOUT touching a live LAN listener.
    let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_usb_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let live_server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let live_lan_addr = live_server.local_addr().unwrap();
    let live_fp = live_server.fingerprint_hex();
    let udp_sentinel = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sentinel_addr = udp_sentinel.local_addr().unwrap();

    let err = match connect_race_with_options(
        &[sentinel_addr, live_lan_addr],
        Some(&live_fp),
        None,
        false,
        None,
        Some(closed_usb_port),
        UsbTransportPriority::UsbOnly,
        Duration::from_secs(3),
    )
    .await
    {
        Ok((_, label, _)) => panic!(
            "UsbOnly must fail when USB bridge is closed even with live LAN listeners, got {label}"
        ),
        Err(e) => e,
    };
    match err {
        TransportError::AllEndpointsFailed(msg) => {
            assert!(
                msg.starts_with("usb-only:"),
                "expected descriptive usb-only error, got: {msg}"
            );
        }
        other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
    }

    // Verify zero packets hit the live UDP LAN sentinel.
    let mut buf = [0u8; 64];
    assert!(
        udp_sentinel.try_recv(&mut buf).is_err(),
        "UsbOnly MUST NEVER send UDP packets to LAN candidates"
    );

    // 3. Unconfigured USB bridge port -> clean usb-only error.
    let missing_port_err = match connect_race_with_options(
        &[live_lan_addr],
        Some(&live_fp),
        None,
        false,
        None,
        None,
        UsbTransportPriority::UsbOnly,
        Duration::from_secs(3),
    )
    .await
    {
        Ok((_, label, _)) => {
            panic!("UsbOnly with None usb_bridge_port must fail, got {label}")
        }
        Err(e) => e,
    };
    match missing_port_err {
        TransportError::AllEndpointsFailed(msg) => {
            assert!(msg.starts_with("usb-only:"), "got: {msg}");
        }
        other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
    }

    live_server.close();
}

#[tokio::test]
async fn usb_priority_usb_only_fails_fast_on_tcp_eof_instead_of_handshake_timeout() {
    tls::install_crypto_provider();
    let _ = default_client_identity();

    // Test both immediate FIN/EOF (0ms, adb reverse with no PC listener) and mid-handshake
    // FIN/EOF (30ms, after QUIC Initial packets are in flight).
    for drop_delay_ms in [0u64, 30u64] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let eof_port = listener.local_addr().unwrap().port();
        let accept_and_drop = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            if drop_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(drop_delay_ms)).await;
            }
            drop(tcp);
        });

        let started = Instant::now();
        let err = match connect_race_with_options(
            &[],
            None,
            None,
            false,
            None,
            Some(eof_port),
            UsbTransportPriority::UsbOnly,
            Duration::from_secs(5),
        )
        .await
        {
            Ok((_, label, _)) => {
                panic!("UsbOnly against immediate-EOF TCP port must fail, got {label}")
            }
            Err(e) => e,
        };
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(500),
            "UsbOnly must fail fast on TCP EOF (drop_delay={drop_delay_ms}ms, timeout=5s), took {elapsed:?}"
        );
        match err {
            TransportError::AllEndpointsFailed(msg) => {
                assert!(
                    msg.starts_with(&format!("usb-only: usb:{eof_port}:")),
                    "expected usb-only prefix, got: {msg}"
                );
                assert!(
                    msg.contains("EOF"),
                    "expected EOF error instead of handshake timeout, got: {msg}"
                );
                assert!(
                    !msg.contains("handshake timed out"),
                    "must NOT report misleading QUIC handshake timeout on TCP EOF: {msg}"
                );
            }
            other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
        }
        accept_and_drop.await.unwrap();
    }
}

#[tokio::test]
async fn usb_priority_prefer_usb_wakes_lan_immediately_on_tcp_eof() {
    tls::install_crypto_provider();
    let _ = default_client_identity();

    // 1. Live LAN server + accept-and-drop USB listener -> PreferUsb must wake LAN early on
    //    TCP EOF instead of waiting the full 60ms USB head start or 5s handshake timeout.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let eof_usb_port = listener.local_addr().unwrap().port();
    let accept_and_drop = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        drop(tcp);
    });

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let lan_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept lan fallback session");
        let ping = sess.recv_control().await.expect("recv ping");
        assert!(matches!(ping, ControlMessage::Ping { ts_us: 7005 }));
        sess.send_control(&ControlMessage::Pong {
            ts_us: 7005,
            rtt_us: 100,
            fps: 120,
            bitrate_kbps: 40_000,
        })
        .await
        .expect("send pong");
        tokio::time::sleep(Duration::from_millis(20)).await;
        server.close();
    });

    let started = Instant::now();
    let (client, label, observed_fp) = connect_race_with_options(
        &[lan_addr],
        Some(&fp),
        None,
        false,
        None,
        Some(eof_usb_port),
        UsbTransportPriority::PreferUsb,
        Duration::from_secs(5),
    )
    .await
    .expect("PreferUsb must fall back immediately to LAN when USB bridge sends immediate EOF");
    let elapsed = started.elapsed();

    assert_eq!(label, lan_addr.to_string());
    assert_eq!(observed_fp, fp);
    assert!(
        elapsed < Duration::from_millis(50),
        "PreferUsb must wake LAN immediately on USB TCP EOF (<50ms, not waiting 60ms/5s), took {elapsed:?}"
    );

    client
        .send_control(&ControlMessage::Ping { ts_us: 7005 })
        .await
        .unwrap();
    assert!(matches!(
        client.recv_control().await.unwrap(),
        ControlMessage::Pong { ts_us: 7005, .. }
    ));
    client.close();
    srv_task.await.unwrap();
    accept_and_drop.await.unwrap();

    // 2. No LAN candidates + accept-and-drop USB listener -> PreferUsb must fail fast (<500ms)
    //    with EOF instead of stalling for the full 5s connect_timeout.
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let eof_usb_port2 = listener2.local_addr().unwrap().port();
    let accept_and_drop2 = tokio::spawn(async move {
        let (tcp, _) = listener2.accept().await.unwrap();
        drop(tcp);
    });

    let started2 = Instant::now();
    let err = match connect_race_with_options(
        &[],
        None,
        None,
        false,
        None,
        Some(eof_usb_port2),
        UsbTransportPriority::PreferUsb,
        Duration::from_secs(5),
    )
    .await
    {
        Ok((_, label, _)) => panic!("expected EOF failure, got {label}"),
        Err(e) => e,
    };
    let elapsed2 = started2.elapsed();
    assert!(
        elapsed2 < Duration::from_millis(500),
        "PreferUsb with only EOF USB candidate must fail in <500ms (timeout=5s), took {elapsed2:?}"
    );
    match err {
        TransportError::AllEndpointsFailed(msg) => {
            assert!(msg.contains("EOF"), "expected EOF in error, got: {msg}");
            assert!(
                !msg.contains("handshake timed out"),
                "must NOT report handshake timeout: {msg}"
            );
        }
        other => panic!("expected TransportError::AllEndpointsFailed, got {other:?}"),
    }
    accept_and_drop2.await.unwrap();
}

#[tokio::test]
async fn wan_150ms_1pct_quic_loopback_avoids_false_idr_storm_and_abr_collapse() {
    use std::collections::VecDeque;

    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let srv_addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let front_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back_sock = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let proxy_addr = front_sock.local_addr().unwrap();
    let client_addr_slot: Arc<std::sync::Mutex<Option<SocketAddr>>> =
        Arc::new(std::sync::Mutex::new(None));

    let (c2s_tx, mut c2s_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let (s2c_tx, mut s2c_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();

    // 75ms each way = 150ms RTT + deterministic 1% packet drop after initial handshake (first 8 pkts clean).
    let front_rx_sock = front_sock.clone();
    let client_slot_w = client_addr_slot.clone();
    let c2s_read_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = front_rx_sock.recv_from(&mut buf).await {
            *client_slot_w.lock().unwrap_or_else(|e| e.into_inner()) = Some(from);
            let _ = c2s_tx.send((
                Instant::now() + Duration::from_millis(75),
                buf[..n].to_vec(),
            ));
        }
    });
    let back_tx_sock = back_sock.clone();
    let c2s_write_task = tokio::spawn(async move {
        let mut q: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
        loop {
            if let Some((due, _)) = q.front().cloned() {
                tokio::select! {
                    biased;
                    msg = c2s_rx.recv() => match msg {
                        Some(item) => q.push_back(item),
                        None => break,
                    },
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due)) => {
                        if let Some((_, pkt)) = q.pop_front() {
                            let _ = back_tx_sock.send_to(&pkt, srv_addr).await;
                        }
                    }
                }
            } else {
                match c2s_rx.recv().await {
                    Some(item) => q.push_back(item),
                    None => break,
                }
            }
        }
    });

    let back_rx_sock = back_sock.clone();
    let s2c_read_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let mut pkt_seq: u64 = 0;
        while let Ok((n, _)) = back_rx_sock.recv_from(&mut buf).await {
            pkt_seq += 1;
            // Drop 1% of packets deterministically (every 100th packet after initial handshake)
            if pkt_seq > 12 && pkt_seq % 100 == 50 {
                continue;
            }
            let _ = s2c_tx.send((
                Instant::now() + Duration::from_millis(75),
                buf[..n].to_vec(),
            ));
        }
    });
    let front_tx_sock = front_sock.clone();
    let client_slot_r = client_addr_slot.clone();
    let s2c_write_task = tokio::spawn(async move {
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
                                let _ = front_tx_sock.send_to(&pkt, dst).await;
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

    let idr_payload = Bytes::from(vec![0x5Au8; 64 * 1024]);
    let p_payload = Bytes::from(vec![0x3Cu8; 12 * 1024]);
    let total_p_frames = 24u32;

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let srv_task = tokio::spawn(async move {
        let sess = server.accept().await.expect("accept over 150ms proxy");
        let _ = sess.recv_control().await.unwrap();

        let mut abr = AbrController::new(20_000);
        let mut prev_stats = sess.connection_stats_snapshot();
        let mut min_abr_kbps = 20_000u32;
        let mut false_idr_count = 0usize;

        let stalled_idr = sess
            .send_video_frame(
                VideoFrameHeader {
                    gop_id: 1,
                    frame_id: 0,
                    pts_us: 0,
                    width: 1920,
                    height: 1080,
                    codec: VideoCodec::Hevc,
                    flags: VIDEO_FLAG_KEYFRAME,
                },
                idr_payload,
            )
            .await
            .expect("send IDR");
        if stalled_idr {
            false_idr_count += 1;
        }

        for fid in 1..=total_p_frames {
            tokio::time::sleep(Duration::from_millis(33)).await;
            let stalled = sess
                .send_video_frame(
                    VideoFrameHeader {
                        gop_id: 1,
                        frame_id: fid,
                        pts_us: u64::from(fid) * 33_333,
                        width: 1920,
                        height: 1080,
                        codec: VideoCodec::Hevc,
                        flags: 0,
                    },
                    p_payload.clone(),
                )
                .await
                .expect("send P-frame");
            if stalled {
                false_idr_count += 1;
            }
            if fid % 6 == 0 {
                let cur = sess.connection_stats_snapshot();
                let action = abr.on_network_sample(
                    TransportStatsSample {
                        rtt: sess.rtt(),
                        lost_packets_delta: cur.0.saturating_sub(prev_stats.0),
                        sent_packets_delta: cur.1.saturating_sub(prev_stats.1),
                        congestion_events_delta: cur.2.saturating_sub(prev_stats.2),
                        ..Default::default()
                    },
                    stalled,
                );
                prev_stats = cur;
                min_abr_kbps = min_abr_kbps.min(action.target_bitrate_kbps);
            }
        }

        assert_eq!(
            false_idr_count, 0,
            "150ms RTT + 1% loss must trigger 0 false IDR storms"
        );
        assert!(
            min_abr_kbps >= 12_000,
            "ABR must not collapse on 150ms RTT + 1% loss: min_abr_kbps={min_abr_kbps}"
        );

        let _ = done_rx.await;
        server.close();
    });

    let (client, _, _) = connect_race(&[proxy_addr], Some(&fp), Duration::from_secs(5))
        .await
        .expect("connect via 150ms WAN proxy");
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();

    let mut received = 0usize;
    while received <= total_p_frames as usize {
        match tokio::time::timeout(Duration::from_secs(6), client.recv_media()).await {
            Ok(Ok(ReceivedMedia::Video { .. })) => received += 1,
            Ok(Ok(_)) => {}
            other => panic!("unexpected recv_media result after {received} frames: {other:?}"),
        }
    }
    assert_eq!(received, total_p_frames as usize + 1);

    let _ = done_tx.send(());
    client.close();
    srv_task.await.unwrap();
    c2s_read_task.abort();
    c2s_write_task.abort();
    s2c_read_task.abort();
    s2c_write_task.abort();
}

#[tokio::test]
async fn abr_stats_snapshot_reports_live_cwnd_and_monotonic_fast_input_and_cursor_dgrams() {
    let server = VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap();
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();
    let accept_task = tokio::spawn(async move { server.accept().await.unwrap() });
    let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
        .await
        .unwrap();
    client
        .send_control(&ControlMessage::Ping { ts_us: 1 })
        .await
        .unwrap();
    let srv_sess = tokio::time::timeout(Duration::from_secs(3), accept_task)
        .await
        .expect("accept timeout")
        .unwrap();

    let snap0 = srv_sess.connection_abr_stats_snapshot();
    assert!(
        snap0.cwnd_bytes > 0,
        "live QUIC session must report positive cwnd_bytes, got {snap0:?}"
    );

    // Send a video burst alongside rapid pointer + cursor updates and confirm cwnd/sent_bytes
    // track live traffic while pointer/cursor datagrams stay strictly monotonic.
    let hdr = VideoFrameHeader {
        gop_id: 1,
        frame_id: 0,
        pts_us: 0,
        width: 1920,
        height: 1080,
        codec: VideoCodec::Hevc,
        flags: VIDEO_FLAG_KEYFRAME,
    };
    let _ = srv_sess
        .send_video_frame(hdr, Bytes::from(vec![0x5Au8; 16_000]))
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(3), client.recv_media())
        .await
        .expect("video timeout")
        .expect("video frame");
    let snap1 = srv_sess.connection_abr_stats_snapshot();
    assert!(
        snap1.sent_bytes > snap0.sent_bytes,
        "sent_bytes must advance after video transmission: before={} after={}",
        snap0.sent_bytes,
        snap1.sent_bytes
    );

    for i in 1..=32u32 {
        client
            .send_fast_input(FastInputPacket {
                op: FastInputOp::PointerMove as u8,
                flags: 0,
                aux: 0,
                f0: i as f32,
                f1: i as f32,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            })
            .await
            .unwrap();
        srv_sess
            .send_cursor_update(
                CursorUpdateHeader {
                    visible: true,
                    x_norm: (i as f32) / 32.0,
                    y_norm: 0.5,
                    hot_x: 0,
                    hot_y: 0,
                    width: 16,
                    height: 16,
                    shape_hash: 1,
                    img_len: 0,
                    in_bounds: true,
                    input_echo_seq: 0,
                },
                Bytes::new(),
            )
            .await
            .unwrap();
    }

    let mut last_x = 0.0f32;
    let mut received_inputs = 0u32;
    while received_inputs < 16 {
        let pkt = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_fast_input())
            .await
            .expect("fast input timeout")
            .expect("fast input");
        assert!(
            pkt.f0 >= last_x,
            "FastInput datagrams must arrive strictly monotonically: prev={last_x} cur={}",
            pkt.f0
        );
        last_x = pkt.f0;
        received_inputs += 1;
    }

    let mut last_cx = 0.0f32;
    let mut received_cursors = 0u32;
    while received_cursors < 16 {
        let (chdr, _) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_cursor_update())
                .await
                .expect("cursor timeout")
                .expect("cursor update");
        assert!(
            chdr.x_norm >= last_cx,
            "CursorPosition datagrams must arrive strictly monotonically: prev={last_cx} cur={}",
            chdr.x_norm
        );
        last_cx = chdr.x_norm;
        received_cursors += 1;
    }

    client.close();
    srv_sess.close();
}

#[tokio::test]
async fn dual_stack_server_accepts_ipv4_ipv6_and_usb_bridge_clients() {
    // Binding `0.0.0.0:0` must bind dual-stack `[::]:port` (IPV6_V6ONLY=false) when IPv6 is
    // available, accepting IPv4 (`127.0.0.1`), native IPv6 (`[::1]`), and USB bridge clients
    // on the SAME server instance.
    for bind_spec in ["0.0.0.0:0", "[::]:0"] {
        let server = VelaServer::bind(bind_spec.parse().unwrap(), None)
            .unwrap_or_else(|e| panic!("VelaServer::bind({bind_spec}) failed: {e}"));
        let local_addr = server.local_addr().unwrap();
        let port = local_addr.port();
        let fp = server.fingerprint_hex();
        let usb_port = server
            .usb_bridge_port()
            .expect("dual-stack server must expose UsbBridgeServer port");

        // 1. IPv4 client (`127.0.0.1:port`)
        let v4_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let v4_cands = [v4_addr];
        let ((v4_cli, v4_connected), v4_srv_res) = tokio::join!(
            async {
                let (cli, connected, _) =
                    connect_race(&v4_cands, Some(&fp), Duration::from_secs(3))
                        .await
                        .expect("IPv4 client must connect");
                cli.send_control(&ControlMessage::Ping { ts_us: 101 })
                    .await
                    .unwrap();
                (cli, connected)
            },
            tokio::time::timeout(Duration::from_secs(5), server.accept())
        );
        let v4_srv = v4_srv_res
            .expect("IPv4 accept timeout")
            .expect("server must accept IPv4 client");
        assert_eq!(v4_connected, v4_addr);
        assert!(
            v4_srv.remote_address().is_ipv4(),
            "IPv4-mapped address must normalize to IPv4, got {}",
            v4_srv.remote_address()
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), v4_srv.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Ping { ts_us: 101 }
        );
        v4_cli.close();
        v4_srv.close();

        // 2. Native IPv6 client (`[::1]:port`) when OS bound dual-stack IPv6
        if local_addr.is_ipv6() {
            let v6_addr: SocketAddr = format!("[::1]:{port}").parse().unwrap();
            let v6_cands = [v6_addr];
            let ((v6_cli, v6_connected), v6_srv_res) = tokio::join!(
                async {
                    let (cli, connected, _) =
                        connect_race(&v6_cands, Some(&fp), Duration::from_secs(3))
                            .await
                            .expect("IPv6 client must connect");
                    cli.send_control(&ControlMessage::Ping { ts_us: 202 })
                        .await
                        .unwrap();
                    (cli, connected)
                },
                tokio::time::timeout(Duration::from_secs(5), server.accept())
            );
            let v6_srv = v6_srv_res
                .expect("IPv6 accept timeout")
                .expect("server must accept IPv6 client");
            assert_eq!(v6_connected, v6_addr);
            assert!(
                v6_srv.remote_address().is_ipv6(),
                "native IPv6 client must keep IPv6 remote_address, got {}",
                v6_srv.remote_address()
            );
            assert!(
                v6_srv.remote_label().starts_with("[::1]:"),
                "expected [::1]:<port> label, got {}",
                v6_srv.remote_label()
            );
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), v6_srv.recv_control())
                    .await
                    .unwrap()
                    .unwrap(),
                ControlMessage::Ping { ts_us: 202 }
            );
            v6_cli.close();
            v6_srv.close();
        }

        // 3. USB wired bridge client (`UsbOnly`) must still work seamlessly on dual-stack server.
        let ((usb_cli, usb_label), usb_srv_res) = tokio::join!(
            async {
                let (cli, label, _) = connect_race_with_options(
                    &[],
                    Some(&fp),
                    None,
                    false,
                    None,
                    Some(usb_port),
                    UsbTransportPriority::UsbOnly,
                    Duration::from_secs(3),
                )
                .await
                .expect("USB bridge client must connect");
                cli.send_control(&ControlMessage::Ping { ts_us: 303 })
                    .await
                    .unwrap();
                (cli, label)
            },
            tokio::time::timeout(Duration::from_secs(5), server.accept())
        );
        let usb_srv = usb_srv_res
            .expect("USB accept timeout")
            .expect("server must accept USB bridge client");
        assert_eq!(usb_label, "usb:wired");
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), usb_srv.recv_control())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::Ping { ts_us: 303 }
        );
        usb_cli.close();
        usb_srv.close();
        server.close();
    }
}

#[tokio::test]
async fn pairing_ttl_expiry_and_persist_failure_close_quic_401_without_hello_replay_or_token_leak()
 {
    let cert_dir = std::env::temp_dir().join(format!(
        "vela_quic_ttl_fault_test_{}_{}",
        std::process::id(),
        TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&cert_dir);

    let base = Instant::now();
    let elapsed_secs = Arc::new(AtomicU64::new(0));
    let clock_secs = elapsed_secs.clone();
    let clock: tls::MonotonicClock =
        Arc::new(move || base + Duration::from_secs(clock_secs.load(Ordering::SeqCst)));

    let auth = Arc::new(
        HostAuthManager::new_with_hooks(
            Some(&cert_dir),
            true,
            tls::DEFAULT_PAIRING_TOKEN_TTL,
            clock,
            Arc::new(tls::generate_pairing_token),
            tls::AuthPersistOps::real(),
        )
        .unwrap(),
    );
    let server = Arc::new(
        VelaServer::bind_with_auth_manager(
            "127.0.0.1:0".parse().unwrap(),
            Some(&cert_dir),
            auth.clone(),
        )
        .unwrap(),
    );
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();

    let client_a = ClientIdentity::generate_ephemeral().unwrap();
    let client_b = ClientIdentity::generate_ephemeral().unwrap();
    let client_c = ClientIdentity::generate_ephemeral().unwrap();

    let hello_replayed_count = Arc::new(AtomicUsize::new(0));
    let srv = server.clone();
    let hello_replayed_srv = hello_replayed_count.clone();
    let srv_task = tokio::spawn(async move {
        while let Some(inc) = srv.accept_incoming().await {
            let hello_counter = hello_replayed_srv.clone();
            tokio::spawn(async move {
                let Ok(session) = inc.accept().await else {
                    return;
                };
                while let Ok(msg) = session.recv_control().await {
                    match msg {
                        ControlMessage::Hello { .. } => {
                            hello_counter.fetch_add(1, Ordering::SeqCst);
                            let _ = session
                                .send_control(&ControlMessage::HelloAck {
                                    protocol_version: PROTOCOL_VERSION,
                                    host_name: "TtlHost".into(),
                                    display_width: 1280,
                                    display_height: 720,
                                    scale: 2,
                                    orientation: Orientation::Landscape,
                                    active_codec: VideoCodec::Hevc,
                                })
                                .await;
                        }
                        ControlMessage::Ping { ts_us } => {
                            let _ = session
                                .send_control(&ControlMessage::Pong {
                                    ts_us,
                                    rtt_us: 50,
                                    fps: 60,
                                    bitrate_kbps: 10_000,
                                })
                                .await;
                        }
                        _ => {}
                    }
                }
            });
        }
    });

    // 1. Enroll Client A within TTL (t=10s).
    elapsed_secs.store(10, Ordering::SeqCst);
    let tok_a = server.active_pairing_token().unwrap();
    let (sess_a, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_a, Duration::from_secs(2))
            .await
            .unwrap();
    sess_a
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "ClientA".into(),
            width: 1280,
            height: 720,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some(tok_a),
            client_id: Some("a".into()),
        })
        .await
        .unwrap();
    let ack_a = tokio::time::timeout(Duration::from_secs(2), sess_a.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ack_a, ControlMessage::HelloAck { .. }));
    assert_eq!(hello_replayed_count.load(Ordering::SeqCst), 1);
    sess_a.close();

    // 2. Advance past TTL boundary (t=130s >= 10s+120s): Client B with expired token MUST be closed with 401.
    let tok_b = server.active_pairing_token().unwrap();
    elapsed_secs.store(130, Ordering::SeqCst);
    assert_eq!(server.active_pairing_token(), None);
    let (sess_b, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_b, Duration::from_secs(2))
            .await
            .unwrap();
    sess_b
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "ExpiredB".into(),
            width: 1280,
            height: 720,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some(tok_b.clone()),
            client_id: None,
        })
        .await
        .unwrap();
    let err_b = tokio::time::timeout(Duration::from_secs(2), sess_b.recv_control())
        .await
        .unwrap()
        .expect_err("expired pairing token must be closed with 401");
    assert!(
        matches!(err_b, TransportError::Unauthorized(_))
            && err_b.to_string().contains("401")
            && !err_b.to_string().contains(&tok_b),
        "expired rejection must return 401 without leaking token, got: {err_b}"
    );
    assert_eq!(hello_replayed_count.load(Ordering::SeqCst), 1);
    assert_eq!(server.authorized_peer_count(), 1);

    // 3. Manually rotate token, inject atomic rename failure -> Client C MUST get 401, zero Hello replay, zero ghost auth!
    let tok_c = server.rotate_pairing_token().unwrap();
    auth.set_persist_ops(tls::AuthPersistOps {
        write_tmp: Arc::new(|p, b| std::fs::write(p, b)),
        rename: Arc::new(|_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected rename failure",
            ))
        }),
    });
    let (sess_c, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_c, Duration::from_secs(2))
            .await
            .unwrap();
    sess_c
        .send_control(&ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "FaultC".into(),
            width: 1280,
            height: 720,
            scale: 2,
            orientation: Orientation::Landscape,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some(tok_c.clone()),
            client_id: None,
        })
        .await
        .unwrap();
    let err_c = tokio::time::timeout(Duration::from_secs(2), sess_c.recv_control())
        .await
        .unwrap()
        .expect_err("persist failure must close QUIC connection with 401");
    assert!(
        matches!(err_c, TransportError::Unauthorized(_))
            && err_c.to_string().contains("401")
            && !err_c.to_string().contains(&tok_c),
        "persist failure must close with 401 and never leak token, got: {err_c}"
    );
    assert_eq!(
        hello_replayed_count.load(Ordering::SeqCst),
        1,
        "failed enrollment must NEVER replay Hello"
    );
    assert_eq!(server.authorized_peer_count(), 1);
    assert_eq!(
        server.active_pairing_token(),
        None,
        "failed enrollment must disable pairing rather than restoring old token"
    );

    // 4. Already-enrolled Client A STILL reconnects cleanly over Direct QUIC even while pairing is Disabled!
    let (reconn_a, _, _) =
        connect_direct_with_identity(addr, Some(&fp), &client_a, Duration::from_secs(2))
            .await
            .unwrap();
    reconn_a
        .send_control(&ControlMessage::Ping { ts_us: 9001 })
        .await
        .unwrap();
    let pong = tokio::time::timeout(Duration::from_secs(2), reconn_a.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(pong, ControlMessage::Pong { ts_us: 9001, .. }));
    reconn_a.close();

    // Also confirm unified P2P identity authorization for Client A survived unchanged.
    let a_pk_hex = tls::format_fingerprint_hex(&client_a.ed25519_pubkey().unwrap());
    assert!(auth.is_authorized(&format!("p2p:{a_pk_hex}")));

    server.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), srv_task).await;
    let _ = std::fs::remove_dir_all(&cert_dir);
}

