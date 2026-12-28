//! Native Windows Desktop Viewer (PC-to-PC remote desktop client for Windows -> Windows and
//! Windows -> macOS) powered directly by Rust `vela-transport`, Media Foundation hardware decode,
//! D3D11 `ID3D11VideoProcessor` GPU rendering, and WASAPI + inbox MF Opus audio playback.

pub mod audio_player;
pub mod client_conn;
pub mod discovery;
pub mod display_planner;
pub mod input_map;
pub mod renderer;
pub mod saved_hosts;
pub mod session_pool;
pub mod video_decoder;
pub mod window;

/// Options for `--probe-viewer` real end-to-end PC-to-PC verification & performance benchmark.
#[derive(Clone, Debug)]
pub struct ViewerProbeOptions {
    pub address: String,
    pub pairing_token: Option<String>,
    pub fingerprint: Option<String>,
    pub display_target: Option<String>,
    pub duration_secs: u64,
    pub enable_audio: bool,
}

/// Runs a real end-to-end Windows Desktop Viewer session against a live Vela Host (Windows or
/// macOS) using the exact same `vela-transport`, Media Foundation HW video decoder, D3D11 GPU
/// `VideoProcessor`, and WASAPI/Opus decoder code paths as the GUI Viewer, printing measured
/// FPS, decode latency, RTT, resolution, codec, audio decode count, and display targets.
pub fn run_probe_viewer(opts: ViewerProbeOptions) -> anyhow::Result<()> {
    use crate::viewer::client_conn::{ClientSlotEvent, spawn_viewer_slot};
    use crate::viewer::display_planner::{ViewerDisplayMode, ViewerDisplayTarget};
    use crate::viewer::saved_hosts::SavedHost;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    };
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use vela_protocol::{ControlMessage, Orientation};

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let host = SavedHost::from_manual_form(
        Some("probe-slot".to_string()),
        "ProbeTarget",
        &opts.address,
        opts.pairing_token.as_deref().unwrap_or(""),
        "",
        opts.fingerprint.as_deref().unwrap_or(""),
        ViewerDisplayMode::Auto,
        120,
        opts.enable_audio,
    );
    anyhow::ensure!(
        !host.candidate_socket_addrs().is_empty(),
        "invalid --probe-viewer address '{}'",
        opts.address
    );

    let initial_target = ViewerDisplayTarget {
        width: 1920,
        height: 1080,
        scale: 1,
        orientation: Orientation::Landscape,
    };

    #[cfg(windows)]
    let (vid_tx, vid_rx) =
        std::sync::mpsc::sync_channel::<(vela_protocol::VideoFrameHeader, bytes::Bytes)>(64);
    #[cfg(windows)]
    let (aud_tx, aud_rx) =
        std::sync::mpsc::sync_channel::<(vela_protocol::AudioFrameHeader, bytes::Bytes)>(128);
    #[cfg(windows)]
    let probe_stop = Arc::new(AtomicBool::new(false));

    let connected = Arc::new(AtomicBool::new(false));
    let disconnected_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let host_os = Arc::new(Mutex::new(String::from("unknown")));
    let host_name = Arc::new(Mutex::new(String::new()));
    let displays_summary = Arc::new(Mutex::new(Vec::<String>::new()));
    let rx_video_frames = Arc::new(AtomicU32::new(0));
    let rx_audio_frames = Arc::new(AtomicU32::new(0));
    let rx_cursor_updates = Arc::new(AtomicU32::new(0));
    let last_rtt_us = Arc::new(AtomicU64::new(0));
    let min_rtt_us = Arc::new(AtomicU64::new(u64::MAX));
    let pong_count = Arc::new(AtomicU32::new(0));
    let probe_is_hdr_pq = Arc::new(AtomicBool::new(false));
    let probe_explicit_color_range: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let probe_is_full_range = Arc::new(AtomicBool::new(
        crate::viewer::renderer::resolve_video_color_range(None, Some(&host.host_os))
            == crate::viewer::renderer::VideoColorRange::Full,
    ));

    let connected_c = Arc::clone(&connected);
    let disc_c = Arc::clone(&disconnected_err);
    let os_c = Arc::clone(&host_os);
    let name_c = Arc::clone(&host_name);
    let disp_c = Arc::clone(&displays_summary);
    let rx_v_c = Arc::clone(&rx_video_frames);
    let rx_a_c = Arc::clone(&rx_audio_frames);
    let rx_cur_c = Arc::clone(&rx_cursor_updates);
    let rtt_last_c = Arc::clone(&last_rtt_us);
    let rtt_min_c = Arc::clone(&min_rtt_us);
    let pongs_c = Arc::clone(&pong_count);
    let probe_hdr_c = Arc::clone(&probe_is_hdr_pq);
    let probe_range_c = Arc::clone(&probe_is_full_range);
    let probe_explicit_range_c = Arc::clone(&probe_explicit_color_range);
    let requested_display = opts.display_target.clone();
    let want_audio = opts.enable_audio;

    let slot_handle_cell: Arc<Mutex<Option<client_conn::ViewerSlotHandle>>> =
        Arc::new(Mutex::new(None));
    let slot_handle_cb = Arc::clone(&slot_handle_cell);

    let handle = spawn_viewer_slot(
        rt.handle(),
        "probe-slot".to_string(),
        host,
        initial_target,
        120,
        None,
        move |ev| match ev {
            ClientSlotEvent::Connected {
                remote_label,
                fingerprint,
                ..
            } => {
                connected_c.store(true, Ordering::SeqCst);
                println!(
                    "probe_viewer: connected remote={remote_label} fp={}...",
                    fingerprint.chars().take(16).collect::<String>()
                );
            }
            ClientSlotEvent::Disconnected { reason, .. } => {
                if !reason.is_empty()
                    && let Ok(mut g) = disc_c.lock()
                {
                    *g = Some(reason);
                }
            }
            ClientSlotEvent::Control { msg, .. } => match msg {
                ControlMessage::HelloAck {
                    host_name,
                    display_width,
                    display_height,
                    scale,
                    active_codec,
                    ..
                } => {
                    *name_c.lock().unwrap_or_else(|e| e.into_inner()) = host_name.clone();
                    println!(
                        "probe_viewer: hello_ack host='{host_name}' {display_width}x{display_height}@{scale}x codec={active_codec:?}"
                    );
                    if let Ok(g) = slot_handle_cb.lock()
                        && let Some(ref h) = *g
                    {
                        h.send_control(ControlMessage::RefreshRateControl { target_hz: 120 });
                        if want_audio {
                            h.send_control(ControlMessage::AudioControl { enabled: true });
                        }
                    }
                }
                ControlMessage::HostCapabilities {
                    host_os,
                    audio_supported,
                    ..
                } => {
                    *os_c.lock().unwrap_or_else(|e| e.into_inner()) = host_os.clone();
                    let explicit = probe_explicit_range_c
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let resolved = crate::viewer::renderer::resolve_video_color_range(
                        explicit.as_deref(),
                        Some(&host_os),
                    );
                    probe_range_c.store(
                        resolved == crate::viewer::renderer::VideoColorRange::Full,
                        Ordering::Relaxed,
                    );
                    println!(
                        "probe_viewer: host_caps os={host_os} audio_supported={audio_supported} color_range={resolved:?}"
                    );
                }
                ControlMessage::MediaCapabilitiesV2 { color_range, .. } => {
                    *probe_explicit_range_c
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = color_range.clone();
                    let cur_os = os_c.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let resolved = crate::viewer::renderer::resolve_video_color_range(
                        color_range.as_deref(),
                        Some(&cur_os),
                    );
                    probe_range_c.store(
                        resolved == crate::viewer::renderer::VideoColorRange::Full,
                        Ordering::Relaxed,
                    );
                    println!(
                        "probe_viewer: media_caps_v2 raw_range={color_range:?} resolved={resolved:?}"
                    );
                }
                ControlMessage::HostDisplaysUpdate {
                    displays,
                    active_display_id,
                    virtual_supported,
                } => {
                    let list: Vec<String> = displays
                        .iter()
                        .map(|d| format!("{}({}x{})", d.id, d.width, d.height))
                        .collect();
                    println!(
                        "probe_viewer: displays active={active_display_id} virtual_supported={virtual_supported} list={list:?}"
                    );
                    *disp_c.lock().unwrap_or_else(|e| e.into_inner()) = list;
                    if let Some(ref target) = requested_display
                        && target != &active_display_id
                        && let Ok(g) = slot_handle_cb.lock()
                        && let Some(ref h) = *g
                    {
                        println!("probe_viewer: requesting DisplayTargetControl({target})");
                        h.send_control(ControlMessage::DisplayTargetControl {
                            target: target.clone(),
                        });
                    }
                }
                ControlMessage::DisplayChanged {
                    width,
                    height,
                    scale,
                    color_primaries,
                    color_transfer,
                    ..
                } => {
                    let is_hdr_pq = crate::viewer::renderer::is_hdr_pq_color_space(
                        color_primaries.as_deref(),
                        color_transfer.as_deref(),
                    );
                    probe_hdr_c.store(is_hdr_pq, Ordering::Relaxed);
                    println!(
                        "probe_viewer: display_changed {width}x{height}@{scale}x hdr_pq={is_hdr_pq}"
                    );
                }
                ControlMessage::Pong { ts_us, rtt_us, .. } => {
                    let now_us = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_micros() as u64)
                        .unwrap_or(0);
                    let measured = if ts_us > 0 && now_us >= ts_us && now_us - ts_us < 10_000_000 {
                        now_us - ts_us
                    } else {
                        u64::from(rtt_us)
                    };
                    if measured > 0 {
                        rtt_last_c.store(measured, Ordering::Relaxed);
                        rtt_min_c.fetch_min(measured, Ordering::Relaxed);
                    }
                    pongs_c.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            },
            ClientSlotEvent::VideoFrame {
                header, payload, ..
            } => {
                rx_v_c.fetch_add(1, Ordering::Relaxed);
                #[cfg(windows)]
                {
                    let _ = vid_tx.try_send((header, payload));
                }
                #[cfg(not(windows))]
                {
                    let _ = (header, payload);
                }
            }
            ClientSlotEvent::AudioFrame {
                header, payload, ..
            } => {
                rx_a_c.fetch_add(1, Ordering::Relaxed);
                #[cfg(windows)]
                {
                    let _ = aud_tx.try_send((header, payload));
                }
                #[cfg(not(windows))]
                {
                    let _ = (header, payload);
                }
            }
            ClientSlotEvent::CursorUpdate { .. } => {
                rx_cur_c.fetch_add(1, Ordering::Relaxed);
            }
            ClientSlotEvent::StillFrame { .. } | ClientSlotEvent::FileReceived { .. } => {}
        },
    );

    *slot_handle_cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.clone());

    #[cfg(windows)]
    let decode_thread = {
        let handle_kf = handle.clone();
        let stop_v = Arc::clone(&probe_stop);
        let hdr_v = Arc::clone(&probe_is_hdr_pq);
        let range_v = Arc::clone(&probe_is_full_range);
        std::thread::spawn(move || -> (u32, u32, u64, bool, u32, u32) {
            use crate::viewer::renderer::win32::D3d11ViewerRenderer;
            use crate::viewer::video_decoder::win32::{DecodeOutcome, MfVideoDecoder};
            use windows::Win32::System::Com::{
                COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
            };

            let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let mut renderer = D3d11ViewerRenderer::new_offscreen(1920, 1080).ok();
            let mut decoder = renderer
                .as_ref()
                .and_then(|r| MfVideoDecoder::new(r.device(), r.context()).ok());
            let mut decoded_frames = 0u32;
            let mut presented_frames = 0u32;
            let mut total_decode_us = 0u64;
            let mut any_hw = false;
            let mut last_w = 0u32;
            let mut last_h = 0u32;

            while !stop_v.load(Ordering::Relaxed) {
                let (hdr, payload) = match vid_rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(item) => item,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let Some(ref mut dec) = decoder else {
                    continue;
                };
                match dec.decode(&hdr, &payload) {
                    DecodeOutcome::Decoded(frame) => {
                        decoded_frames += 1;
                        total_decode_us += frame.decode_us;
                        any_hw |= frame.is_hw_gpu;
                        last_w = frame.width;
                        last_h = frame.height;
                        let is_hdr_pq = hdr_v.load(Ordering::Relaxed);
                        let color_range = if range_v.load(Ordering::Relaxed) {
                            crate::viewer::renderer::VideoColorRange::Full
                        } else {
                            crate::viewer::renderer::VideoColorRange::Limited
                        };
                        if let Some(ref mut r) = renderer
                            && r.present_video_texture_with_range(
                                &frame.texture,
                                frame.subresource,
                                frame.width,
                                frame.height,
                                frame.is_p010,
                                is_hdr_pq,
                                color_range,
                            )
                            .is_ok()
                        {
                            presented_frames += 1;
                        }
                    }
                    DecodeOutcome::NeedsKeyframe => {
                        handle_kf.send_control(ControlMessage::RequestKeyframe);
                    }
                    DecodeOutcome::Error(err) => {
                        eprintln!("[probe-viewer] decode error: {err}");
                        handle_kf.send_control(ControlMessage::RequestKeyframe);
                    }
                    DecodeOutcome::IgnoredStale | DecodeOutcome::NoOutputYet => {}
                }
            }
            drop(decoder);
            drop(renderer);
            if co_ok {
                unsafe { CoUninitialize() };
            }
            (
                decoded_frames,
                presented_frames,
                total_decode_us,
                any_hw,
                last_w,
                last_h,
            )
        })
    };

    #[cfg(windows)]
    let audio_thread = {
        let stop_a = Arc::clone(&probe_stop);
        std::thread::spawn(move || -> (u32, usize) {
            use crate::viewer::audio_player::WindowsAudioDecoder;
            use windows::Win32::System::Com::{
                COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
            };

            let co_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let mut dec = WindowsAudioDecoder::new();
            let mut scratch = Vec::new();
            let mut ok_packets = 0u32;
            let mut total_samples = 0usize;
            while !stop_a.load(Ordering::Relaxed) {
                let (hdr, payload) = match aud_rx.recv_timeout(Duration::from_millis(80)) {
                    Ok(item) => item,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                if dec.decode_to_stereo_f32(&hdr, &payload, &mut scratch) {
                    ok_packets += 1;
                    total_samples += scratch.len();
                }
            }
            drop(dec);
            if co_ok {
                unsafe { CoUninitialize() };
            }
            (ok_packets, total_samples)
        })
    };

    let start = Instant::now();
    let deadline = start + Duration::from_secs(opts.duration_secs.max(3));
    while Instant::now() < deadline {
        if disconnected_err
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    handle.disconnect();
    #[cfg(windows)]
    probe_stop.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(150));

    let elapsed_s = start.elapsed().as_secs_f64().max(0.001);

    #[cfg(windows)]
    let (decoded_frames, presented_frames, total_decode_us, any_hw, out_w, out_h) =
        decode_thread.join().unwrap_or((0, 0, 0, false, 0, 0));
    #[cfg(not(windows))]
    let (decoded_frames, presented_frames, total_decode_us, any_hw, out_w, out_h) =
        (0u32, 0u32, 0u64, false, 0u32, 0u32);

    #[cfg(windows)]
    let (audio_decoded_pkts, audio_decoded_samples) = audio_thread.join().unwrap_or((0, 0));
    #[cfg(not(windows))]
    let (audio_decoded_pkts, audio_decoded_samples) = (0u32, 0usize);

    let err_opt = disconnected_err
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let min_rtt = min_rtt_us.load(Ordering::Relaxed);
    let avg_decode_ms = if decoded_frames > 0 {
        (total_decode_us as f64) / f64::from(decoded_frames) / 1000.0
    } else {
        0.0
    };

    println!(
        "probe_viewer_summary: connected={} host='{}' os={} rx_video={} decoded={} presented={} hw_gpu={} res={}x{} avg_decode_ms={:.2} fps={:.1} pongs={} min_rtt_ms={:.2} rx_audio={} decoded_audio={} audio_samples={} rx_cursor={} elapsed_s={:.2} err={:?}",
        connected.load(Ordering::Relaxed),
        *host_name.lock().unwrap_or_else(|e| e.into_inner()),
        *host_os.lock().unwrap_or_else(|e| e.into_inner()),
        rx_video_frames.load(Ordering::Relaxed),
        decoded_frames,
        presented_frames,
        any_hw,
        out_w,
        out_h,
        avg_decode_ms,
        f64::from(decoded_frames) / elapsed_s,
        pong_count.load(Ordering::Relaxed),
        if min_rtt == u64::MAX {
            0.0
        } else {
            min_rtt as f64 / 1000.0
        },
        rx_audio_frames.load(Ordering::Relaxed),
        audio_decoded_pkts,
        audio_decoded_samples,
        rx_cursor_updates.load(Ordering::Relaxed),
        elapsed_s,
        err_opt
    );

    if let Some(err) = err_opt
        && !connected.load(Ordering::Relaxed)
    {
        anyhow::bail!("probe_viewer failed to connect: {err}");
    }
    Ok(())
}
