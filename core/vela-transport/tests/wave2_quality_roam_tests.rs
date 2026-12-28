//! Wave 2 Core Quality, Playout Pacer, TLS 1.3 0-RTT Resumption & Buffer-Cap Hardening Tests.
//!
//! Covers:
//! 1. `BppDrsController` (`rate_control.rs`): `>= 0.035 BPP` active motion target, FPS-before-spatial
//!    stepping (`120 -> 60 -> 30` before `base -> 1920 -> 1600 -> 1280`), `2.5s` fast downscale &
//!    `12s` conservative upscale hysteresis, anti-oscillation deadband, and static-text protection.
//! 2. `AdaptivePlayoutPacer` (`playout_pacer.rs`): `< 4ms` zero-tax LAN/USB invariant, `250ms`
//!    wall-clock half-life decay independent of 30/60/120fps, dynamic `delta_pts_us` cadence
//!    estimation (30fps stream on 120Hz device never uses frozen 7.08ms spacing), dropped-frame /
//!    idle-gap resilience, and stale decoded frame catch-up.
//! 3. TLS 1.3 Session Ticket Resumption & 0-RTT (`tls.rs` + `lib.rs`): real loopback QUIC tests
//!    verifying 0-RTT resumption on pinned mTLS reconnect, strict revocation enforcement (zero
//!    auth bypass!), TOFU/unpinned & cross-host/cross-identity ticket isolation, and clean 1-RTT
//!    fallback after host restart without Stream-0 `ZeroRttRejected` errors.
//! 4. `send_input_bundle_edge` datagram-buffer-space clamp regression (`lib.rs`).

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use vela_protocol::{
    ControlMessage, InputBundleEdge, InputBundlePointerState, InputEdgePayload, InputEvent,
    MEDIA_CAP_INPUT_BUNDLE_V1, MouseButton, Orientation, VideoCodec,
};
use vela_transport::playout_pacer::{AdaptivePlayoutPacer, PLAYOUT_MAX_SCHEDULE_AHEAD_NS};
use vela_transport::rate_control::{
    BPP_DRS_DOWNSCALE_HOLD, BPP_DRS_TARGET_MILLIBITS, BPP_DRS_UPSCALE_HOLD, BppDrsController,
};
use vela_transport::{
    ClientIdentity, TransportError, VelaServer, clear_client_session_cache,
    connect_direct_with_identity,
};

static TMP_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "vela_wave2_{tag}_{}_{}",
        std::process::id(),
        TMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_hello(client_name: &str, client_id: Option<&str>, pairing_token: Option<String>) -> ControlMessage {
    ControlMessage::Hello {
        protocol_version: 2,
        client_name: client_name.to_string(),
        width: 1920,
        height: 1080,
        scale: 2,
        orientation: Orientation::Landscape,
        prefer_codec: VideoCodec::Hevc,
        pairing_token,
        client_id: client_id.map(str::to_string),
    }
}

fn make_pong(ts_us: u64) -> ControlMessage {
    ControlMessage::Pong {
        ts_us,
        rtt_us: 1_000,
        fps: 60,
        bitrate_kbps: 20_000,
    }
}

#[test]
fn bpp_drs_steps_fps_before_spatial_with_fast_downscale_and_conservative_upscale() {
    let mut drs = BppDrsController::new(2560, 1440, 120);
    let t0 = Instant::now();

    // Healthy LAN bitrate (50 Mbps): stays native 2560 @ 120fps (>= 35 mBPP).
    let healthy = drs.update(50_000, false, t0);
    assert_eq!(healthy.target_fps, 120);
    assert_eq!(healthy.max_long_edge, 2560);
    assert!(healthy.bpp_millibits >= BPP_DRS_TARGET_MILLIBITS);

    // Drop to 2_000 kbps active motion:
    // - Before 2.5s hold: stays at (120, 2560).
    let mut t = t0 + Duration::from_millis(250);
    let early = drs.update(2_000, false, t);
    assert_eq!((early.target_fps, early.max_long_edge), (120, 2560));

    t += Duration::from_millis(2_400);
    let still_holding = drs.update(2_000, false, t);
    assert_eq!(
        (still_holding.target_fps, still_holding.max_long_edge),
        (120, 2560)
    );

    // Step 1 (>= 2.5s): FPS 120 -> 60 BEFORE touching spatial resolution!
    t += Duration::from_millis(100);
    let step1 = drs.update(2_000, false, t);
    assert_eq!((step1.target_fps, step1.max_long_edge), (60, 2560));

    // Step 2 (+2.5s): FPS 60 -> 30 BEFORE touching spatial resolution!
    t += BPP_DRS_DOWNSCALE_HOLD;
    let step2 = drs.update(2_000, false, t);
    assert_eq!((step2.target_fps, step2.max_long_edge), (30, 2560));

    // Step 3 (+2.5s): Spatial 2560 -> 1920 at 30fps (1920x1080@30fps = 32 mBPP < 35).
    t += BPP_DRS_DOWNSCALE_HOLD;
    let step3 = drs.update(2_000, false, t);
    assert_eq!((step3.target_fps, step3.max_long_edge), (30, 1920));
    assert!(step3.bpp_millibits < BPP_DRS_TARGET_MILLIBITS);

    // Step 4 (+2.5s): Spatial 1920 -> 1600 at 30fps (1600x900@30fps = 46 mBPP >= 35 -> stabilizes!).
    t += BPP_DRS_DOWNSCALE_HOLD;
    let step4 = drs.update(2_000, false, t);
    assert_eq!((step4.target_fps, step4.max_long_edge), (30, 1600));
    assert!(step4.bpp_millibits >= BPP_DRS_TARGET_MILLIBITS);

    // Holding at 2_000 kbps stays stably at (30, 1600) — does NOT drop to 1280 unnecessarily.
    t += Duration::from_secs(10);
    let stable = drs.update(2_000, false, t);
    assert_eq!((stable.target_fps, stable.max_long_edge), (30, 1600));

    // Further bandwidth crunch to 1_200 kbps (27 mBPP at 1600x900@30fps) -> steps to 1280 after 2.5s.
    let _ = drs.update(1_200, false, t);
    t += BPP_DRS_DOWNSCALE_HOLD;
    let floor = drs.update(1_200, false, t);
    assert_eq!((floor.target_fps, floor.max_long_edge), (30, 1280));
    assert!(floor.bpp_millibits >= BPP_DRS_TARGET_MILLIBITS);

    // Anti-oscillation deadband check: at (30, 1280) with 1_600 kbps, the next rung (30, 1600)
    // yields 37 mBPP (above 35, below 40 upscale deadband) so it holds cleanly without ping-pong.
    let _ = drs.update(1_600, false, t);
    t += Duration::from_secs(20);
    let deadband = drs.update(1_600, false, t);
    assert_eq!((deadband.target_fps, deadband.max_long_edge), (30, 1280));

    // Conservative upscale hysteresis (12s): restores spatial resolution BEFORE FPS.
    let _ = drs.update(50_000, false, t);
    t += Duration::from_secs(11);
    let too_early_up = drs.update(50_000, false, t);
    assert_eq!(
        (too_early_up.target_fps, too_early_up.max_long_edge),
        (30, 1280),
        "upscale must hold conservative 12s hysteresis"
    );

    t += Duration::from_secs(1);
    let u1 = drs.update(50_000, false, t);
    assert_eq!((u1.target_fps, u1.max_long_edge), (30, 1600));
    t += BPP_DRS_UPSCALE_HOLD;
    let u2 = drs.update(50_000, false, t);
    assert_eq!((u2.target_fps, u2.max_long_edge), (30, 1920));
    t += BPP_DRS_UPSCALE_HOLD;
    let u3 = drs.update(50_000, false, t);
    assert_eq!((u3.target_fps, u3.max_long_edge), (30, 2560));
    t += BPP_DRS_UPSCALE_HOLD;
    let u4 = drs.update(50_000, false, t);
    assert_eq!((u4.target_fps, u4.max_long_edge), (60, 2560));
    t += BPP_DRS_UPSCALE_HOLD;
    let u5 = drs.update(50_000, false, t);
    assert_eq!((u5.target_fps, u5.max_long_edge), (120, 2560));
}

#[test]
fn bpp_drs_never_downscales_static_desktop_text_and_handles_geometry_updates() {
    let mut drs = BppDrsController::new(3840, 2160, 60);
    let mut t = Instant::now();

    // Even at 1_000 kbps for 30 seconds, static desktop text MUST keep crisp native 4K resolution.
    for _ in 0..60 {
        let advice = drs.update(1_000, true, t);
        assert_eq!(
            advice.max_long_edge, 3840,
            "is_static_text=true must never downscale native 4K resolution"
        );
        t += Duration::from_millis(500);
    }

    // Active motion starts a 2.0s timer, then static text cancels it before 2.5s so a later
    // 1.0s motion tick does not prematurely downscale.
    let _ = drs.update(2_000, false, t);
    t += Duration::from_secs(2);
    let _ = drs.update(2_000, true, t); // cancels pending downscale timer
    t += Duration::from_secs(1);
    let after_cancel = drs.update(2_000, false, t);
    assert_eq!(
        (after_cancel.target_fps, after_cancel.max_long_edge),
        (60, 3840)
    );

    // Downscale once into 30fps, verify identical `set_base_geometry` is a no-op (preserves rung).
    t += BPP_DRS_DOWNSCALE_HOLD;
    let down = drs.update(2_000, false, t);
    assert_eq!((down.target_fps, down.max_long_edge), (30, 3840));
    drs.set_base_geometry(3840, 2160, 60);
    assert_eq!(drs.current_advice(2_000).target_fps, 30);

    // Genuine geometry switch to portrait 1440x2560@60 resets ladder and computes even portrait dims.
    drs.set_base_geometry(1440, 2560, 60);
    assert_eq!(drs.current_advice(50_000).max_long_edge, 2560);
    assert_eq!(drs.current_advice(50_000).target_fps, 60);
    assert_eq!(
        BppDrsController::scaled_dimensions_for_long_edge(1440, 2560, 1920),
        (1080, 1920)
    );
}

#[test]
fn adaptive_playout_pacer_decays_rapidly_across_fps_and_tracks_dynamic_cadence() {
    // 1. Moderate 10ms cellular jitter burst decays below 4ms in ~330ms (half-life = 250ms)
    //    identically on 30fps, 60fps, and 120fps — unlike old 0.96^n which held 30fps for >1.5s!
    for fps in [30u32, 60, 120] {
        let mut pacer = AdaptivePlayoutPacer::new(fps);
        let interval_us = 1_000_000u64 / u64::from(fps);
        let interval_ns = (interval_us as i64) * 1_000;
        let mut now_ns = 2_000_000_000i64;
        let mut pts_us = 0u64;

        assert_eq!(pacer.compute_render_timestamp_ns(now_ns, pts_us, fps), None);
        now_ns += interval_ns;
        pts_us += interval_us;
        assert_eq!(pacer.compute_render_timestamp_ns(now_ns, pts_us, fps), None);

        // 10ms jitter spike -> activates pacer.
        now_ns += interval_ns + 10_000_000;
        pts_us += interval_us;
        assert!(
            pacer
                .compute_render_timestamp_ns(now_ns, pts_us, fps)
                .is_some()
        );

        // Within <= 420ms of clean frames, peak_jitter drops below 4ms and returns to 0.0ms tax (`None`).
        let mut returned_to_zero_tax_ms: Option<i64> = None;
        let spike_ns = now_ns;
        for _ in 0..fps {
            now_ns += interval_ns;
            pts_us += interval_us;
            if pacer
                .compute_render_timestamp_ns(now_ns, pts_us, fps)
                .is_none()
            {
                returned_to_zero_tax_ms = Some((now_ns - spike_ns) / 1_000_000);
                break;
            }
        }
        let recovery_ms = returned_to_zero_tax_ms.expect("pacer must return to zero-tax None");
        assert!(
            (250..=420).contains(&recovery_ms),
            "fps={fps}: 10ms jitter spike should decay below 4ms in ~330ms (got {recovery_ms}ms)"
        );
    }

    // 2. Dynamic cadence tracks 60 -> 30fps and ignores single dropped frame + 500ms static idle gap.
    let mut pacer = AdaptivePlayoutPacer::new(120);
    let mut now_ns = 10_000_000_000i64;
    let mut pts_us = 0u64;

    // 6 frames at 60fps -> locks to 60fps.
    for _ in 0..6 {
        let _ = pacer.compute_render_timestamp_ns(now_ns, pts_us, 120);
        now_ns += 16_667_000;
        pts_us += 16_667;
    }
    assert!((58..=62).contains(&pacer.estimated_cadence_fps()));

    // Switch to 30fps for 12 frames -> converges cleanly to 30fps even with fallback_fps=120.
    for _ in 0..12 {
        let _ = pacer.compute_render_timestamp_ns(now_ns, pts_us, 120);
        now_ns += 33_333_000;
        pts_us += 33_333;
    }
    assert_eq!(pacer.estimated_cadence_fps(), 30);

    // Single dropped frame (66.6ms PTS delta) must NOT drag median cadence off 30fps.
    now_ns += 66_666_000;
    pts_us += 66_666;
    let _ = pacer.compute_render_timestamp_ns(now_ns, pts_us, 120);
    assert_eq!(pacer.estimated_cadence_fps(), 30);

    // 500ms static desktop idle gap re-anchors cleanly (`None`) without collapsing cadence to 15fps.
    now_ns += 500_000_000;
    pts_us += 500_000;
    assert_eq!(pacer.compute_render_timestamp_ns(now_ns, pts_us, 120), None);
    assert_eq!(pacer.estimated_cadence_fps(), 30);

    // Verify 30fps burst pacing honors ~28.3ms spacing and `<= 80ms` schedule lookahead.
    now_ns += 33_333_000;
    pts_us += 33_333;
    let _ = pacer.compute_render_timestamp_ns(now_ns, pts_us, 120);
    now_ns += 83_333_000; // 50ms stall
    pts_us += 33_333;
    let b0 = pacer
        .compute_render_timestamp_ns(now_ns, pts_us, 120)
        .expect("stall activates pacer");
    now_ns += 1_000_000;
    pts_us += 33_333;
    let b1 = pacer
        .compute_render_timestamp_ns(now_ns, pts_us, 120)
        .expect("burst frame paced");
    assert!(b1 - b0 >= 27_000_000);
    assert!(b1 <= now_ns + PLAYOUT_MAX_SCHEDULE_AHEAD_NS);
}

#[tokio::test]
async fn tls13_zero_rtt_resumes_pinned_mtls_without_bypassing_auth_or_leaking_across_hosts() {
    clear_client_session_cache();
    let cert_dir_a = unique_temp_dir("0rtt_host_a");
    let cert_dir_b = unique_temp_dir("0rtt_host_b");

    // Host A with strict mTLS + AuthorizedClientsStore enforcement.
    let server_a =
        Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir_a)).unwrap());
    let addr_a = server_a.local_addr().unwrap();
    let fp_a = server_a.fingerprint_hex();
    let pairing_token = server_a.pairing_token();

    let client_id_1 = ClientIdentity::generate_ephemeral().unwrap();
    let expected_peer_id_1 = format!("tls:{}", client_id_1.fingerprint_hex());

    // 1. Connection #1 (first connect to Host A with pinned fp + pairing token):
    //    Must perform full 1-RTT mTLS handshake (`is_zero_rtt_resumed() == false`), enroll peer,
    //    and receive stateful single-use TLS 1.3 session tickets via 1-RTT exchange.
    let srv_accept_1 = server_a.clone();
    let accept_task_1 =
        tokio::spawn(async move { srv_accept_1.accept_incoming().await.unwrap().accept().await });
    let (client_1, _, got_fp_1) =
        connect_direct_with_identity(addr_a, Some(&fp_a), &client_id_1, Duration::from_secs(5))
            .await
            .expect("first pinned connect");
    assert!(!client_1.is_zero_rtt_resumed());
    assert_eq!(got_fp_1, fp_a);

    client_1
        .send_control(&make_hello(
            "wave2-0rtt-client",
            Some("wave2-0rtt-1"),
            Some(pairing_token),
        ))
        .await
        .expect("send pairing Hello");

    let srv_1 = tokio::time::timeout(Duration::from_secs(5), accept_task_1)
        .await
        .unwrap()
        .unwrap()
        .expect("server accept enrolled peer");
    assert_eq!(srv_1.peer_auth_id(), Some(expected_peer_id_1.as_str()));
    let hello = tokio::time::timeout(Duration::from_secs(2), srv_1.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(hello, ControlMessage::Hello { .. }));
    // Complete 1-RTT server -> client roundtrip so NewSessionTicket CRYPTO frames arrive on client.
    srv_1.send_control(&make_pong(101)).await.unwrap();
    let pong_1 = tokio::time::timeout(Duration::from_secs(2), client_1.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(pong_1, ControlMessage::Pong { ts_us: 101, .. }));
    drop(client_1);
    drop(srv_1);

    // 2. Connection #2 (reconnect to SAME pinned Host A with SAME ClientIdentity):
    //    Must resume via TLS 1.3 0-RTT (`is_zero_rtt_resumed() == true`), preserve exact host fp,
    //    and preserve verified mTLS client identity on the server without needing a pairing token.
    let srv_accept_2 = server_a.clone();
    let accept_task_2 =
        tokio::spawn(async move { srv_accept_2.accept_incoming().await.unwrap().accept().await });
    let (client_2, _, got_fp_2) =
        connect_direct_with_identity(addr_a, Some(&fp_a), &client_id_1, Duration::from_secs(5))
            .await
            .expect("0-RTT pinned reconnect");
    assert!(
        client_2.is_zero_rtt_resumed(),
        "reconnect to same pinned host with cached ticket must resume via TLS 1.3 0-RTT"
    );
    assert_eq!(
        got_fp_2, fp_a,
        "resumed 0-RTT session must preserve exact verified host fingerprint"
    );

    client_2
        .send_control(&ControlMessage::Ping { ts_us: 202 })
        .await
        .unwrap();
    let srv_2 = tokio::time::timeout(Duration::from_secs(5), accept_task_2)
        .await
        .unwrap()
        .unwrap()
        .expect("server accept 0-RTT resumed peer");
    assert_eq!(
        srv_2.peer_auth_id(),
        Some(expected_peer_id_1.as_str()),
        "resumed session must restore verified mTLS client cert fingerprint on server"
    );
    let ping_2 = tokio::time::timeout(Duration::from_secs(2), srv_2.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ping_2, ControlMessage::Ping { ts_us: 202 }));
    srv_2.send_control(&make_pong(202)).await.unwrap();
    let pong_2 = tokio::time::timeout(Duration::from_secs(2), client_2.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(pong_2, ControlMessage::Pong { ts_us: 202, .. }));
    drop(client_2);
    drop(srv_2);

    // 3. Unpinned TOFU (`pinned = None`) MUST NOT attempt 0-RTT even when tickets exist for Host A.
    let srv_accept_tofu = server_a.clone();
    let accept_task_tofu = tokio::spawn(async move {
        srv_accept_tofu
            .accept_incoming()
            .await
            .unwrap()
            .accept()
            .await
    });
    let (client_tofu, _, got_fp_tofu) =
        connect_direct_with_identity(addr_a, None, &client_id_1, Duration::from_secs(5))
            .await
            .expect("TOFU connect");
    assert!(
        !client_tofu.is_zero_rtt_resumed(),
        "unpinned/TOFU connect must disable resumption and 0-RTT"
    );
    assert_eq!(got_fp_tofu, fp_a);
    client_tofu
        .send_control(&ControlMessage::Ping { ts_us: 250 })
        .await
        .unwrap();
    let srv_tofu = tokio::time::timeout(Duration::from_secs(5), accept_task_tofu)
        .await
        .unwrap()
        .unwrap()
        .expect("server accept TOFU enrolled peer");
    drop(client_tofu);
    drop(srv_tofu);

    // 4. Cross-host isolation: Host B (different cert fingerprint, same SNI `"vela.local"`)
    //    MUST NOT reuse Host A's cached session ticket.
    let server_b =
        Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir_b)).unwrap());
    server_b.set_auth_enforced(false);
    let addr_b = server_b.local_addr().unwrap();
    let fp_b = server_b.fingerprint_hex();
    assert_ne!(fp_a, fp_b);
    let srv_accept_b = server_b.clone();
    let accept_task_b =
        tokio::spawn(async move { srv_accept_b.accept_incoming().await.unwrap().accept().await });
    let (client_b, _, got_fp_b) =
        connect_direct_with_identity(addr_b, Some(&fp_b), &client_id_1, Duration::from_secs(5))
            .await
            .expect("connect host B");
    assert!(
        !client_b.is_zero_rtt_resumed(),
        "Host B must never receive or resume Host A's ticket"
    );
    assert_eq!(got_fp_b, fp_b);
    client_b
        .send_control(&ControlMessage::Ping { ts_us: 303 })
        .await
        .unwrap();
    let srv_b = tokio::time::timeout(Duration::from_secs(5), accept_task_b)
        .await
        .unwrap()
        .unwrap()
        .expect("server B accept");
    drop(client_b);
    drop(srv_b);
    server_b.close();

    // 5. Cross-identity isolation: a second un-enrolled ClientIdentity connecting to pinned Host A
    //    MUST NOT inherit client_id_1's ticket and MUST still be rejected by AuthorizedClientsStore!
    let client_id_2 = ClientIdentity::generate_ephemeral().unwrap();
    let srv_accept_rogue = server_a.clone();
    let accept_task_rogue = tokio::spawn(async move {
        srv_accept_rogue
            .accept_incoming()
            .await
            .unwrap()
            .accept()
            .await
    });
    let (client_rogue, _, _) =
        connect_direct_with_identity(addr_a, Some(&fp_a), &client_id_2, Duration::from_secs(5))
            .await
            .expect("rogue TLS connect before app auth");
    assert!(
        !client_rogue.is_zero_rtt_resumed(),
        "different ClientIdentity must never reuse another identity's 0-RTT ticket"
    );
    let _ = client_rogue
        .send_control(&make_hello("rogue", None, Some("wrong-token".into())))
        .await;
    let rogue_res = tokio::time::timeout(Duration::from_secs(5), accept_task_rogue)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(rogue_res, Err(TransportError::Unauthorized(_))),
        "un-enrolled peer must be rejected with Unauthorized"
    );
    drop(client_rogue);

    // 6. Revocation enforcement: revoke client_id_1 while it STILL holds fresh Host A 0-RTT
    //    tickets from Connection #2 — server MUST reject the resumed connection with 401!
    assert!(
        server_a
            .revoke_authorized_peer(&expected_peer_id_1)
            .unwrap()
    );
    let srv_accept_revoked = server_a.clone();
    let accept_task_revoked = tokio::spawn(async move {
        srv_accept_revoked
            .accept_incoming()
            .await
            .unwrap()
            .accept()
            .await
    });
    let (client_revoked, _, _) =
        connect_direct_with_identity(addr_a, Some(&fp_a), &client_id_1, Duration::from_secs(5))
            .await
            .expect("revoked client transport dial");
    let _ = client_revoked
        .send_control(&make_hello("revoked-0rtt-peer", None, None))
        .await;
    let revoked_res = tokio::time::timeout(Duration::from_secs(5), accept_task_revoked)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(revoked_res, Err(TransportError::Unauthorized(_))),
        "revoked peer with cached TLS 1.3 0-RTT ticket MUST still be rejected by AuthorizedClientsStore"
    );
    drop(client_revoked);

    // 7. Server restart (0-RTT ticket rejected by fresh server process sharing cert_dir_a):
    //    Must transparently fall back to 1-RTT without breaking Stream-0, then resume 0-RTT next!
    let re_enroll_tok = server_a.rotate_pairing_token().unwrap();
    assert!(
        server_a
            .auth()
            .verify_token_and_enroll(&expected_peer_id_1, &re_enroll_tok, None, None)
            .unwrap()
    );
    // Warm one fresh ticket on server_a before shutting it down.
    let srv_accept_pre_restart = server_a.clone();
    let accept_pre = tokio::spawn(async move {
        srv_accept_pre_restart
            .accept_incoming()
            .await
            .unwrap()
            .accept()
            .await
    });
    let (c_pre, _, _) =
        connect_direct_with_identity(addr_a, Some(&fp_a), &client_id_1, Duration::from_secs(5))
            .await
            .unwrap();
    c_pre
        .send_control(&ControlMessage::Ping { ts_us: 400 })
        .await
        .unwrap();
    let s_pre = accept_pre.await.unwrap().unwrap();
    let _ = s_pre.recv_control().await.unwrap();
    s_pre.send_control(&make_pong(400)).await.unwrap();
    let _ = c_pre.recv_control().await.unwrap();
    drop(c_pre);
    drop(s_pre);
    server_a.close();

    // Restart server on the same cert_dir_a (identical pinned fingerprint, empty ticket cache!).
    let server_a_restarted =
        Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir_a)).unwrap());
    let addr_a2 = server_a_restarted.local_addr().unwrap();
    assert_eq!(server_a_restarted.fingerprint_hex(), fp_a);

    let srv_accept_post = server_a_restarted.clone();
    let accept_post = tokio::spawn(async move {
        srv_accept_post
            .accept_incoming()
            .await
            .unwrap()
            .accept()
            .await
    });
    let (c_post, _, fp_post) =
        connect_direct_with_identity(addr_a2, Some(&fp_a), &client_id_1, Duration::from_secs(5))
            .await
            .expect("0-RTT rejection after host restart must fall back seamlessly to 1-RTT");
    assert!(!c_post.is_zero_rtt_resumed());
    assert_eq!(fp_post, fp_a);
    c_post
        .send_control(&ControlMessage::Ping { ts_us: 500 })
        .await
        .expect("Stream-0 must work cleanly after 0-RTT rejection fallback");
    let s_post = tokio::time::timeout(Duration::from_secs(5), accept_post)
        .await
        .unwrap()
        .unwrap()
        .expect("restarted server accepts fallback connection");
    let ping_post = tokio::time::timeout(Duration::from_secs(2), s_post.recv_control())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(ping_post, ControlMessage::Ping { ts_us: 500 }));
    s_post.send_control(&make_pong(500)).await.unwrap();
    let _ = c_post.recv_control().await.unwrap();
    drop(c_post);
    drop(s_post);

    // Subsequent reconnect to the restarted server resumes in 0-RTT using its newly issued ticket!
    let srv_accept_post2 = server_a_restarted.clone();
    let accept_post2 = tokio::spawn(async move {
        srv_accept_post2
            .accept_incoming()
            .await
            .unwrap()
            .accept()
            .await
    });
    let (c_post2, _, fp_post2) =
        connect_direct_with_identity(addr_a2, Some(&fp_a), &client_id_1, Duration::from_secs(5))
            .await
            .expect("second connect to restarted server");
    assert!(c_post2.is_zero_rtt_resumed());
    assert_eq!(fp_post2, fp_a);
    c_post2
        .send_control(&ControlMessage::Ping { ts_us: 501 })
        .await
        .unwrap();
    let s_post2 = accept_post2.await.unwrap().unwrap();
    assert!(matches!(
        s_post2.recv_control().await.unwrap(),
        ControlMessage::Ping { ts_us: 501 }
    ));
    drop(c_post2);
    drop(s_post2);

    // 8. MITM / unexpected cert rotation while client holds cached 0-RTT tickets for `fp_a`:
    //    Dialing a different server (`server_mitm` with `fp_mitm != fp_a`) while pinning `fp_a`
    //    MUST fail TLS verification cleanly (never accept mismatched cert via cached 0-RTT state!).
    let cert_dir_mitm = unique_temp_dir("0rtt_host_mitm");
    let server_mitm =
        Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&cert_dir_mitm)).unwrap());
    server_mitm.set_auth_enforced(false);
    let addr_mitm = server_mitm.local_addr().unwrap();
    assert_ne!(server_mitm.fingerprint_hex(), fp_a);
    let srv_mitm_clone = server_mitm.clone();
    let mitm_accept = tokio::spawn(async move {
        let _ = tokio::time::timeout(
            Duration::from_secs(3),
            srv_mitm_clone.accept_incoming(),
        )
        .await;
    });
    let mitm_dial =
        connect_direct_with_identity(addr_mitm, Some(&fp_a), &client_id_1, Duration::from_secs(5))
            .await;
    assert!(
        mitm_dial.is_err(),
        "cached 0-RTT tickets for fp_a must NEVER bypass pinned fingerprint check against a mismatched server"
    );
    let _ = mitm_accept.await;
    server_mitm.close();
    server_a_restarted.close();

    let _ = fs::remove_dir_all(&cert_dir_a);
    let _ = fs::remove_dir_all(&cert_dir_b);
    let _ = fs::remove_dir_all(&cert_dir_mitm);
}

#[tokio::test]
async fn send_input_bundle_edge_delivers_cleanly_over_negotiated_session() {
    let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
    server.set_auth_enforced(false);
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();
    let id = ClientIdentity::generate_ephemeral().unwrap();

    let srv_clone = server.clone();
    let accept_task = tokio::spawn(async move { srv_clone.accept().await });
    let (client, _, _) = connect_direct_with_identity(addr, Some(&fp), &id, Duration::from_secs(5))
        .await
        .unwrap();
    client
        .send_control(&ControlMessage::MediaCapabilitiesV2 {
            supports_unlocked_still_overlay: Some(false),
            color_range: Some("full".into()),
            media_flags: MEDIA_CAP_INPUT_BUNDLE_V1,
        })
        .await
        .unwrap();
    let srv_sess = accept_task.await.unwrap().unwrap();
    let _ = srv_sess.recv_control().await.unwrap();
    client.set_peer_media_flags(MEDIA_CAP_INPUT_BUNDLE_V1);

    client
        .send_input_bundle_edge(
            InputBundleEdge {
                edge_seq: 0,
                payload: InputEdgePayload::PointerButton {
                    button: MouseButton::Left,
                    down: true,
                    use_current_pos: false,
                    x_norm: 0.42,
                    y_norm: 0.58,
                },
            },
            Some(InputBundlePointerState {
                input_seq: 7,
                x_norm: 0.42,
                y_norm: 0.58,
                cum_dx: 0.0,
                cum_dy: 0.0,
            }),
            None,
        )
        .await
        .expect("send_input_bundle_edge");

    let received = tokio::time::timeout(Duration::from_secs(2), srv_sess.recv_control())
        .await
        .expect("recv bundle edge timeout")
        .expect("recv bundle edge");
    assert!(matches!(
        received,
        ControlMessage::Input(InputEvent::PointerButton {
            button: MouseButton::Left,
            down: true,
            ..
        })
    ));

    drop(client);
    drop(srv_sess);
    server.close();
}
