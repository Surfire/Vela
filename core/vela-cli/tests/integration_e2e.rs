//! Real end-to-end QUIC + mTLS 1.3 + Unix Domain Socket daemon integration test.
//!
//! Spins up a real `VelaServer` and a real `vela-cli` local IPC daemon (zero mocks on transport,
//! TLS 1.3, postcard framing, or IPC) and verifies:
//! - Independent Ed25519 enrollment via `pairing_token`
//! - `ClientCapabilities(form_factor="agent")` + `VideoStreamControl(paused=true)` startup
//! - 1-RTT concurrent `State` (`SnapshotRequest` over `StillFrame(SNAPSHOT_GOP_ID)` + `AxTreeRequest`)
//! - Secure password field zero-read & `SECURE_FIELD_BLOCKED`
//! - Default `dry-run` vs `--execute`, high-risk `CONFIRMATION_REQUIRED` + single-use `--confirm`
//! - `STALE_ELEMENT` handling & Host-enforced `ClientPermissionTier::ObserveOnly` -> `TIER_DENIED`
//! - Six Clocks JSONL telemetry output

use std::fs;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use vela_cli::core::coords::CoordSpace;
use vela_cli::core::telemetry::{default_telemetry_path, tail_records};
use vela_cli::daemon::session::{ConnectParams, StepSpec};
use vela_cli::daemon::{DaemonRequest, run_daemon_server, send_rpc_to_socket};
use vela_cli::store::SavedCliHost;
use vela_protocol::{
    AxElementNode, ControlMessage, HostDisplayInfo, Orientation, PROTOCOL_VERSION, SNAPSHOT_GOP_ID,
    StillFormat, StillFrameHeader, VideoCodec,
};
use vela_transport::{ClientPermissionTier, VelaServer};

fn make_minimal_rgba_png(width: u32, height: u32) -> Vec<u8> {
    let sig: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let row_bytes = (width as usize) * 4;
    let mut row = Vec::with_capacity(row_bytes + 1);
    row.push(0u8);
    for _ in 0..width {
        row.extend_from_slice(&[24, 32, 48, 255]);
    }
    let mut raw = Vec::with_capacity(row.len() * (height as usize));
    for _ in 0..height {
        raw.extend_from_slice(&row);
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw).unwrap();
    let idat = enc.finish().unwrap();

    fn push_chunk(dst: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
        dst.extend_from_slice(tag);
        dst.extend_from_slice(data);
        let mut h = crc32fast::Hasher::new();
        h.update(tag);
        h.update(data);
        dst.extend_from_slice(&h.finalize().to_be_bytes());
    }

    let mut out = Vec::new();
    out.extend_from_slice(&sig);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6; // RGBA
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &idat);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(unix)]
#[tokio::test]
async fn real_quic_mtls_and_unix_daemon_end_to_end_contract() {
    let base_dir = std::env::temp_dir().join(format!("vela_cli_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base_dir);
    let host_dir = base_dir.join("host");
    let cfg_dir = base_dir.join("cli-config");
    let state_dir = base_dir.join("cli-state");
    fs::create_dir_all(&host_dir).unwrap();
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&state_dir).unwrap();

    // Isolate CLI identity/hosts/telemetry into temp directories for this test process
    unsafe {
        std::env::set_var("VELA_CLI_CONFIG_DIR", &cfg_dir);
        std::env::set_var("VELA_CLI_STATE_DIR", &state_dir);
    }

    let server =
        Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), Some(&host_dir)).unwrap());
    let addr = server.local_addr().unwrap();
    let fp = server.fingerprint_hex();
    let pairing_token = server.pairing_token();

    let saw_agent_caps = Arc::new(AtomicBool::new(false));
    let saw_video_paused = Arc::new(AtomicBool::new(false));
    let live_input_count = Arc::new(AtomicUsize::new(0));
    let png_bytes = Bytes::from(make_minimal_rgba_png(320, 200));

    let srv_bg = Arc::clone(&server);
    let saw_caps_bg = Arc::clone(&saw_agent_caps);
    let saw_paused_bg = Arc::clone(&saw_video_paused);
    let input_cnt_bg = Arc::clone(&live_input_count);
    let png_bg = png_bytes.clone();

    let server_task = tokio::spawn(async move {
        let Some(incoming) = srv_bg.accept_incoming().await else {
            return;
        };
        let sess = incoming
            .accept()
            .await
            .expect("mTLS + pairing_token accept");
        let peer_id = sess.peer_auth_id().unwrap_or("").to_string();

        while let Ok(msg) = sess.recv_control().await {
            let live_tier = srv_bg.peer_permission_tier(&peer_id);
            match msg {
                ControlMessage::Hello { .. } => {
                    sess.send_control(&ControlMessage::HelloAck {
                        protocol_version: PROTOCOL_VERSION,
                        host_name: "Test Mac Studio".into(),
                        display_width: 1440,
                        display_height: 900,
                        scale: 2,
                        orientation: Orientation::Landscape,
                        active_codec: VideoCodec::Hevc,
                    })
                    .await
                    .unwrap();
                    sess.send_control(&ControlMessage::HostCapabilities {
                        host_os: "macos".into(),
                        audio_supported: true,
                        p2p_endpoint_id: String::new(),
                        file_transfer_supported: true,
                    })
                    .await
                    .unwrap();
                    sess.send_control(&ControlMessage::HostDisplaysUpdate {
                        displays: vec![
                            HostDisplayInfo {
                                id: "virtual".into(),
                                name: "虚拟副屏".into(),
                                width: 1440,
                                height: 900,
                                scale: 2,
                                is_primary: false,
                                is_virtual: true,
                            },
                            HostDisplayInfo {
                                id: "primary".into(),
                                name: "Built-in Display".into(),
                                width: 3008,
                                height: 1692,
                                scale: 2,
                                is_primary: true,
                                is_virtual: false,
                            },
                        ],
                        active_display_id: "virtual".into(),
                        virtual_supported: true,
                    })
                    .await
                    .unwrap();
                }
                ControlMessage::ClientCapabilities { form_factor, .. } => {
                    if form_factor == "agent" {
                        saw_caps_bg.store(true, Ordering::SeqCst);
                    }
                }
                ControlMessage::VideoStreamControl { paused } => {
                    if paused {
                        saw_paused_bg.store(true, Ordering::SeqCst);
                    }
                }
                ControlMessage::SnapshotRequest {
                    request_id, format, ..
                } => {
                    sess.send_still_frame(
                        StillFrameHeader {
                            gop_id: SNAPSHOT_GOP_ID,
                            frame_id: request_id,
                            width: 320,
                            height: 200,
                            format,
                        },
                        png_bg.clone(),
                    )
                    .await
                    .unwrap();
                }
                ControlMessage::AxTreeRequest { request_id, .. } => {
                    sess.send_control(&ControlMessage::AxTreeResponse {
                        request_id,
                        generation: 1,
                        window_id: Some(77),
                        truncated: false,
                        elapsed_ms: 9,
                        elements: vec![
                            AxElementNode {
                                token: "s00000001:0".into(),
                                role: "AXButton".into(),
                                subrole: String::new(),
                                name: "Open Docs".into(),
                                value: String::new(),
                                rect_norm: [0.1, 0.1, 0.2, 0.1],
                                actions: vec!["AXPress".into()],
                                enabled: true,
                                focused: false,
                                is_secure: false,
                            },
                            AxElementNode {
                                token: "s00000001:1".into(),
                                role: "AXButton".into(),
                                subrole: String::new(),
                                name: "Delete Account".into(),
                                value: String::new(),
                                rect_norm: [0.5, 0.5, 0.2, 0.1],
                                actions: vec!["AXPress".into()],
                                enabled: true,
                                focused: false,
                                is_secure: false,
                            },
                            AxElementNode {
                                token: "s00000001:2".into(),
                                role: "AXTextField".into(),
                                subrole: "AXSecureTextField".into(),
                                name: "Password".into(),
                                value: String::new(),
                                rect_norm: [0.1, 0.6, 0.3, 0.08],
                                actions: vec![],
                                enabled: true,
                                focused: false,
                                is_secure: true,
                            },
                        ],
                    })
                    .await
                    .unwrap();
                }
                ControlMessage::AxActionRequest {
                    request_id, token, ..
                } => {
                    if live_tier == ClientPermissionTier::ObserveOnly {
                        sess.send_control(&ControlMessage::AgentError {
                            request_id,
                            code: "TIER_DENIED".into(),
                            message: "observe_only tier blocks AxActionRequest".into(),
                            retryable: false,
                        })
                        .await
                        .unwrap();
                        continue;
                    }
                    if !token.starts_with("s00000001:") {
                        sess.send_control(&ControlMessage::AxActionResponse {
                            request_id,
                            ok: false,
                            error_code: Some("STALE_ELEMENT".into()),
                            message: "outdated snapshot token".into(),
                            retryable: true,
                        })
                        .await
                        .unwrap();
                    } else {
                        input_cnt_bg.fetch_add(1, Ordering::SeqCst);
                        sess.send_control(&ControlMessage::AxActionResponse {
                            request_id,
                            ok: true,
                            error_code: None,
                            message: String::new(),
                            retryable: false,
                        })
                        .await
                        .unwrap();
                    }
                }
                ControlMessage::Input(_) => {
                    if live_tier == ClientPermissionTier::ObserveOnly {
                        sess.send_control(&ControlMessage::AgentError {
                            request_id: 0,
                            code: "TIER_DENIED".into(),
                            message: "observe_only tier blocks write input".into(),
                            retryable: false,
                        })
                        .await
                        .unwrap();
                        continue;
                    }
                    input_cnt_bg.fetch_add(1, Ordering::SeqCst);
                }
                ControlMessage::WindowLocationsRequest {
                    request_id,
                    app_filter,
                } => {
                    let all_windows = vec![
                        vela_protocol::WindowLocationEntry {
                            window_id: 77,
                            pid: 4201,
                            app_name: "Safari".into(),
                            bundle_id: "com.apple.Safari".into(),
                            title: "Start Page".into(),
                            display_id: "primary".into(),
                            display_name: "Built-in Retina Display".into(),
                            is_on_virtual_display: false,
                            moved_by_vela: false,
                            original_display_id: None,
                            is_frontmost: true,
                        },
                        vela_protocol::WindowLocationEntry {
                            window_id: 88,
                            pid: 4202,
                            app_name: "Terminal".into(),
                            bundle_id: "com.apple.Terminal".into(),
                            title: "zsh".into(),
                            display_id: "virtual".into(),
                            display_name: "Vela Virtual Display".into(),
                            is_on_virtual_display: true,
                            moved_by_vela: true,
                            original_display_id: Some("primary".into()),
                            is_frontmost: false,
                        },
                    ];
                    let filtered = match app_filter {
                        Some(ref f) if !f.trim().is_empty() => {
                            let needle = f.trim().to_ascii_lowercase();
                            all_windows
                                .into_iter()
                                .filter(|w| w.app_name.to_ascii_lowercase().contains(&needle))
                                .collect()
                        }
                        _ => all_windows,
                    };
                    sess.send_control(&ControlMessage::WindowLocationsResponse {
                        request_id,
                        windows: filtered,
                    })
                    .await
                    .unwrap();
                }
                ControlMessage::MoveWindowToDisplay {
                    request_id,
                    window_id,
                    target_display,
                    fit_to_display,
                } => {
                    if live_tier == ClientPermissionTier::ObserveOnly {
                        sess.send_control(&ControlMessage::AgentError {
                            request_id,
                            code: "TIER_DENIED".into(),
                            message: "observe_only tier blocks MoveWindowToDisplay".into(),
                            retryable: false,
                        })
                        .await
                        .unwrap();
                        continue;
                    }
                    input_cnt_bg.fetch_add(1, Ordering::SeqCst);
                    sess.send_control(&ControlMessage::AxActionResponse {
                        request_id,
                        ok: true,
                        error_code: None,
                        message: format!(
                            "moved window {window_id} to {target_display} (fit={fit_to_display})"
                        ),
                        retryable: false,
                    })
                    .await
                    .unwrap();
                }
                ControlMessage::ReturnWindow { window_id: _ } => {
                    if live_tier != ClientPermissionTier::ObserveOnly {
                        input_cnt_bg.fetch_add(1, Ordering::SeqCst);
                    }
                }
                ControlMessage::Disconnect => break,
                _ => {}
            }
        }
    });

    // Spawn real Unix Domain Socket daemon in background
    let sock_path = state_dir.join("test-daemon.sock");
    let sock_srv = sock_path.clone();
    let daemon_task = tokio::spawn(async move {
        let _ = run_daemon_server(Some(sock_srv)).await;
    });
    for _ in 0..40 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(sock_path.exists(), "Unix domain daemon socket must bind");

    // 1. Connect & enroll with independent Ed25519 identity (default dry-run mode!)
    let connect_resp = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Connect(ConnectParams {
            host: SavedCliHost {
                id: "test-mac".into(),
                name: "Test Mac Studio".into(),
                host_os: "macos".into(),
                addresses: vec![addr.ip().to_string()],
                port: addr.port(),
                fingerprint: fp.clone(),
                p2p_endpoint_id: String::new(),
                last_connected_unix: 0,
            },
            pairing_token: Some(pairing_token),
            display: Some("virtual".into()),
            width: 1440,
            height: 900,
            live: false, // default dry-run
            idle_timeout_secs: 120,
        }),
    )
    .await
    .unwrap();
    assert!(connect_resp.ok, "connect failed: {connect_resp:?}");
    assert_eq!(connect_resp.data.as_ref().unwrap()["mode"], "dry-run");
    assert!(saw_agent_caps.load(Ordering::SeqCst));
    assert!(saw_video_paused.load(Ordering::SeqCst));

    // 2. 1-RTT hybrid State (gridded PNG snapshot + sparse AX tree with secure field)
    let shot_out = base_dir.join("state_grid.png");
    let state_resp = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::State {
            out_path: Some(shot_out.clone()),
            display_id: Some("virtual".into()),
            window_id: None,
            max_width: 1280,
            max_depth: 5,
            max_nodes: 120,
            format: StillFormat::Png,
            grid: true,
        },
    )
    .await
    .unwrap();
    assert!(state_resp.ok, "state observe failed: {state_resp:?}");
    let state_data = state_resp.data.unwrap();
    assert_eq!(state_data["snapshot"]["gridded"], true);
    assert!(shot_out.is_file());
    assert_eq!(state_data["tree"]["count"], 3);
    let secure_elem = &state_data["tree"]["elements"][2];
    assert_eq!(secure_elem["is_secure"], true);
    assert_eq!(secure_elem["value"], "");

    // 3. Default dry-run: click does NOT send any packet to host
    let dry_click = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Click {
            x: 200.0,
            y: 150.0,
            coord_space: CoordSpace::Norm1000,
            button: "left".into(),
            double: false,
            ladder: "auto".into(),
            force_borrow: false,
            execute: false,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(dry_click.ok);
    assert_eq!(dry_click.data.unwrap()["dry_run"], true);
    assert_eq!(live_input_count.load(Ordering::SeqCst), 0);

    // 4. --execute unlocks L1 semantic action on low-risk "Open Docs"
    let live_act = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Act {
            token: "s00000001:0".into(),
            action: "press".into(),
            text: None,
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(live_act.ok, "live act failed: {live_act:?}");
    assert_eq!(live_input_count.load(Ordering::SeqCst), 1);

    // 5. High-risk "Delete Account" requires CONFIRMATION_REQUIRED even with --execute
    let high_blocked = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Act {
            token: "s00000001:1".into(),
            action: "press".into(),
            text: None,
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(!high_blocked.ok);
    let err = high_blocked.error.unwrap();
    assert_eq!(err.code, "CONFIRMATION_REQUIRED");
    let cfm = err
        .confirm_token
        .expect("must issue ephemeral confirm_token");
    assert_eq!(live_input_count.load(Ordering::SeqCst), 1);

    // Re-submit with single-use confirm token -> executes!
    let high_confirmed = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Act {
            token: "s00000001:1".into(),
            action: "press".into(),
            text: None,
            execute: true,
            dry_run: false,
            confirm: Some(cfm),
        },
    )
    .await
    .unwrap();
    assert!(
        high_confirmed.ok,
        "confirmed high-risk act failed: {high_confirmed:?}"
    );
    assert_eq!(live_input_count.load(Ordering::SeqCst), 2);

    // 6. Secure password node is hard-blocked even with --execute
    let sec_blocked = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Act {
            token: "s00000001:2".into(),
            action: "focus".into(),
            text: None,
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(!sec_blocked.ok);
    assert_eq!(sec_blocked.error.unwrap().code, "SECURE_FIELD_BLOCKED");

    // 7. Stale token returns STALE_ELEMENT (retryable=true)
    let stale_resp = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Act {
            token: "s00000099:0".into(),
            action: "press".into(),
            text: None,
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(!stale_resp.ok);
    let stale_err = stale_resp.error.unwrap();
    assert_eq!(stale_err.code, "STALE_ELEMENT");
    assert!(stale_err.retryable);

    // 8. run-steps executes 1ms instant command + end observation
    let steps_resp = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::RunSteps {
            steps: vec![StepSpec {
                action: "instant".into(),
                command: Some("scroll-down".into()),
                x: None,
                y: None,
                x2: None,
                y2: None,
                dx: None,
                dy: None,
                coord_space: None,
                token: None,
                ax_action: None,
                text: None,
                combo: None,
                button: None,
                double: None,
                ladder: None,
                force_borrow: None,
                wait_ms: None,
                window_id: None,
                display: None,
            }],
            observe_end: true,
            out_path: Some(base_dir.join("after_step.png")),
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(steps_resp.ok, "run-steps failed: {steps_resp:?}");
    assert!(base_dir.join("after_step.png").is_file());

    // 8b. Spatial window protocol 56/57/58: list_window_locations + move_window_to_display + app-resolved return
    let win_locs = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::WindowLocations {
            app_filter: Some("Safari".into()),
        },
    )
    .await
    .unwrap();
    assert!(win_locs.ok, "WindowLocations failed: {win_locs:?}");
    let win_arr = win_locs.data.as_ref().unwrap()["windows"]
        .as_array()
        .unwrap();
    assert_eq!(win_arr.len(), 1);
    assert_eq!(win_arr[0]["window_id"], 77);
    assert_eq!(win_arr[0]["app_name"], "Safari");

    let move_resp = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::MoveWindow {
            window_id: None,
            app: Some("Safari".into()),
            target_display: "virtual".into(),
            fit: true,
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(move_resp.ok, "MoveWindow failed: {move_resp:?}");
    assert_eq!(move_resp.data.as_ref().unwrap()["window_id"], 77);
    assert_eq!(
        move_resp.data.as_ref().unwrap()["target_display"],
        "virtual"
    );

    let ret_resp = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Window {
            op: "return".into(),
            window_id: None,
            app: Some("Safari".into()),
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(
        ret_resp.ok,
        "app-resolved Window return failed: {ret_resp:?}"
    );
    assert_eq!(ret_resp.data.as_ref().unwrap()["window_id"], 77);

    // 9. Host-enforced mid-session downgrade to ObserveOnly blocks writes with TIER_DENIED
    let enrolled = server.authorized_peers();
    assert_eq!(enrolled.len(), 1);
    assert!(
        server
            .set_peer_permission_tier(&enrolled[0].peer_id, ClientPermissionTier::ObserveOnly)
            .unwrap()
    );
    let denied_act = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Act {
            token: "s00000001:0".into(),
            action: "press".into(),
            text: None,
            execute: true,
            dry_run: false,
            confirm: None,
        },
    )
    .await
    .unwrap();
    assert!(!denied_act.ok);
    assert_eq!(denied_act.error.unwrap().code, "TIER_DENIED");

    // Snapshot STILL succeeds under ObserveOnly!
    let obs_shot = send_rpc_to_socket(
        &sock_path,
        &DaemonRequest::Shot {
            out_path: Some(base_dir.join("observe_only.png")),
            display_id: None,
            window_id: None,
            max_width: 1280,
            format: StillFormat::Png,
            grid: false,
        },
    )
    .await
    .unwrap();
    assert!(obs_shot.ok);

    // 10. Six Clocks JSONL telemetry recorded every operation
    let tel = tail_records(&default_telemetry_path(&state_dir), 50).unwrap();
    assert!(
        tel.len() >= 5,
        "expected Six Clocks JSONL entries, got {}",
        tel.len()
    );
    assert!(
        tel.iter()
            .any(|r| r.cmd == "state" && r.clocks.capture_ms.is_some())
    );

    // Clean disconnect & shutdown
    let disc = send_rpc_to_socket(&sock_path, &DaemonRequest::Disconnect)
        .await
        .unwrap();
    assert!(disc.ok);

    let _ = tokio::time::timeout(Duration::from_secs(3), daemon_task).await;
    server.close();
    let _ = tokio::time::timeout(Duration::from_secs(3), server_task).await;
    let _ = fs::remove_dir_all(&base_dir);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_stop_and_unexpected_disconnect_kill_managed_process_group_under_50ms() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::Instant;
    use vela_cli::daemon::session::{ConnectParams, RemoteAgentSession};
    use vela_cli::process_group::unix_process_exists;

    for trigger_unexpected_disconnect in [false, true] {
        let server = Arc::new(VelaServer::bind("127.0.0.1:0".parse().unwrap(), None).unwrap());
        let addr = server.local_addr().unwrap();
        let fp = server.fingerprint_hex();
        let token = server.active_pairing_token();

        let (trigger_tx, trigger_rx) = tokio::sync::oneshot::channel::<()>();
        let srv_ref = Arc::clone(&server);
        let srv_task = tokio::spawn(async move {
            let sess = srv_ref.accept().await.unwrap();
            let _ = sess.recv_control().await.unwrap(); // Hello
            sess.send_control(&ControlMessage::HelloAck {
                protocol_version: PROTOCOL_VERSION,
                host_name: "EmergencyStop-MockHost".into(),
                display_width: 1920,
                display_height: 1080,
                scale: 2,
                orientation: Orientation::Landscape,
                active_codec: VideoCodec::Hevc,
            })
            .await
            .unwrap();
            let _ = trigger_rx.await;
            if trigger_unexpected_disconnect {
                sess.close();
            } else {
                sess.send_control(&ControlMessage::AgentError {
                    request_id: 0,
                    code: "EMERGENCY_STOP".into(),
                    message: "Double-Esc emergency stop".into(),
                    retryable: false,
                })
                .await
                .unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                sess.close();
            }
        });

        let host = SavedCliHost {
            id: format!("emerg-host-{trigger_unexpected_disconnect}"),
            name: "EmergencyStop-MockHost".into(),
            host_os: "windows".into(),
            addresses: vec![addr.ip().to_string()],
            port: addr.port(),
            fingerprint: fp,
            p2p_endpoint_id: String::new(),
            last_connected_unix: 0,
        };
        let remote_sess = RemoteAgentSession::connect(ConnectParams {
            host,
            pairing_token: token,
            display: None,
            width: 1440,
            height: 900,
            live: true,
            idle_timeout_secs: 60,
        })
        .await
        .expect("connect to mock host for emergency stop test");

        // Spawn a real parent shell + grandchild sleep 60 in an isolated Unix process group.
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg("sleep 60 & echo $!; wait")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = remote_sess
            .process_supervisor()
            .spawn_and_return_child(&mut cmd)
            .expect("spawn managed parent+grandchild process group");
        let parent_pid = child.id();
        let stdout = child.stdout.take().unwrap();
        let mut pid_line = String::new();
        BufReader::new(stdout).read_line(&mut pid_line).unwrap();
        let grandchild_pid: u32 = pid_line
            .trim()
            .parse()
            .expect("must capture grandchild sleep PID");

        assert!(unix_process_exists(parent_pid));
        assert!(unix_process_exists(grandchild_pid));

        let closed_notify = remote_sess.closed_notify();
        let closed_fut = closed_notify.notified();
        tokio::pin!(closed_fut);
        closed_fut.as_mut().enable();

        let t_trigger = Instant::now();
        let _ = trigger_tx.send(());
        tokio::time::timeout(Duration::from_secs(2), closed_fut)
            .await
            .expect("session must close upon emergency stop or disconnect");
        let _ = child.wait();
        let elapsed = t_trigger.elapsed();

        assert!(
            elapsed < Duration::from_millis(50),
            "emergency kill took {:?} (mode disconnect={trigger_unexpected_disconnect}), expected <50ms",
            elapsed
        );
        if !trigger_unexpected_disconnect {
            assert!(remote_sess.is_emergency_stopped());
        }
        assert_eq!(remote_sess.process_supervisor().active_count(), 0);

        let reap_deadline = Instant::now() + Duration::from_millis(20);
        while (unix_process_exists(parent_pid) || unix_process_exists(grandchild_pid))
            && Instant::now() < reap_deadline
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            !unix_process_exists(parent_pid),
            "parent PID {parent_pid} survived (disconnect={trigger_unexpected_disconnect})"
        );
        assert!(
            !unix_process_exists(grandchild_pid),
            "grandchild orphan PID {grandchild_pid} survived (disconnect={trigger_unexpected_disconnect})"
        );

        let _ = srv_task.await;
        server.close();
    }
}
