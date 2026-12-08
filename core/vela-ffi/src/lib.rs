//! C-ABI (macOS Swift Host) and Android JNI bridge over `vela-transport`.

#[cfg(target_os = "android")]
mod android_jni;
mod android_ndk_codec;

use std::ffi::{CStr, c_char, c_void};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::slice;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use tokio::runtime::Runtime;
use tokio::sync::{Notify, mpsc};
use vela_protocol::{
    AudioCodec, AudioFrameHeader, ControlMessage, CursorUpdateHeader, FastInputPacket, StillFormat,
    StillFrameHeader, VideoCodec, VideoFrameHeader,
};
use vela_transport::{
    AbrAction, AbrController, MAX_AUDIO_FRAME_BYTES, MAX_CURSOR_IMAGE_BYTES, VelaServer,
    VelaSession,
};

pub const VELA_EVENT_CLIENT_CONNECTED: u32 = 1;
pub const VELA_EVENT_CLIENT_DISCONNECTED: u32 = 2;
pub const VELA_EVENT_CONTROL_JSON: u32 = 3;
pub const VELA_EVENT_ABR_UPDATE: u32 = 4;
pub const VELA_EVENT_REQUEST_KEYFRAME: u32 = 5;
pub const VELA_EVENT_FILE_RECEIVED: u32 = 6;
pub const VELA_EVENT_FAST_INPUT: u32 = 7;

pub type VelaHostEventCallback =
    extern "C" fn(userdata: *mut c_void, event_kind: u32, data: *const u8, len: usize);

#[derive(Clone, Copy)]
struct CallbackCtx {
    cb: VelaHostEventCallback,
    userdata: usize, // store raw pointer as usize for Send+Sync across tokio tasks
}

impl CallbackCtx {
    fn emit(&self, kind: u32, bytes: &[u8]) {
        (self.cb)(
            self.userdata as *mut c_void,
            kind,
            bytes.as_ptr(),
            bytes.len(),
        );
    }
}

#[derive(Clone)]
struct ActiveSessionSlot {
    session: Arc<VelaSession>,
    video_tx: mpsc::UnboundedSender<(VideoFrameHeader, Bytes)>,
    cursor_tx: mpsc::UnboundedSender<(CursorUpdateHeader, Bytes)>,
    abr: Arc<Mutex<AbrController>>,
}

/// Returns true when the peer label represents a USB-C wired bridge connection (client-side
/// `"usb:wired"` or server-side loopback `127.0.0.1:<port>` / `[::1]:<port>`).
fn is_usb_or_loopback_remote(remote: &str) -> bool {
    remote.starts_with("usb:") || remote.starts_with("127.0.0.1:") || remote.starts_with("[::1]:")
}

pub struct VelaServerHandle {
    rt: Runtime,
    server: Arc<VelaServer>,
    active_session: Arc<Mutex<Option<ActiveSessionSlot>>>,
    download_dir: Arc<Mutex<Option<PathBuf>>>,
    download_dir_notify: Arc<Notify>,
    fingerprint: String,
    p2p_endpoint_id: Option<String>,
    port: u16,
}

/// Starts the Vela QUIC host server on `bind_addr` using certificates in `cert_dir`.
///
/// # Safety
/// `bind_addr` (and `cert_dir` when non-null) must be valid NUL-terminated C strings.
/// `userdata` must remain valid for the lifetime of the server until `vela_server_stop` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_start(
    bind_addr: *const c_char,
    cert_dir: *const c_char,
    callback: VelaHostEventCallback,
    userdata: *mut c_void,
) -> *mut VelaServerHandle {
    unsafe {
        vela_server_start_ex(
            bind_addr,
            cert_dir,
            false,
            std::ptr::null(),
            callback,
            userdata,
        )
    }
}

/// Starts the Vela QUIC host server on `bind_addr` with optional pure-Rust `iroh` P2P support.
///
/// # Safety
/// `bind_addr` (and `cert_dir` / `custom_relay_url` when non-null) must be valid NUL-terminated
/// C strings. `userdata` must remain valid for the lifetime of the server until `vela_server_stop`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_start_ex(
    bind_addr: *const c_char,
    cert_dir: *const c_char,
    p2p_enabled: bool,
    custom_relay_url: *const c_char,
    callback: VelaHostEventCallback,
    userdata: *mut c_void,
) -> *mut VelaServerHandle {
    if bind_addr.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(addr_str) = (unsafe { CStr::from_ptr(bind_addr) }).to_str() else {
        return std::ptr::null_mut();
    };
    let Ok(addr) = addr_str.parse::<SocketAddr>() else {
        return std::ptr::null_mut();
    };
    let cert_path = if cert_dir.is_null() {
        None
    } else {
        (unsafe { CStr::from_ptr(cert_dir) })
            .to_str()
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let relay_url = if custom_relay_url.is_null() {
        None
    } else {
        let Ok(s) = (unsafe { CStr::from_ptr(custom_relay_url) }).to_str() else {
            return std::ptr::null_mut();
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };

    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("vela-host-quic")
        .build()
    else {
        return std::ptr::null_mut();
    };

    let server_res = rt.block_on(async {
        VelaServer::bind_with_p2p(
            addr,
            cert_path.as_deref(),
            p2p_enabled,
            relay_url.as_deref(),
        )
        .await
    });
    let Ok(server) = server_res else {
        return std::ptr::null_mut();
    };
    let fingerprint = server.fingerprint_hex();
    let p2p_endpoint_id = server.p2p_endpoint_id();
    let port = server.local_addr().map(|a| a.port()).unwrap_or(addr.port());
    let server = Arc::new(server);
    let active_session: Arc<Mutex<Option<ActiveSessionSlot>>> = Arc::new(Mutex::new(None));
    let download_dir: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let download_dir_notify = Arc::new(Notify::new());
    let cb = CallbackCtx {
        cb: callback,
        userdata: userdata as usize,
    };

    // Non-blocking accept loop: spawn each incoming handshake & session so a stalled/dead
    // previous client or aborted Happy Eyeballs loser never blocks or kills future reconnects.
    let srv_clone = server.clone();
    let sess_slot = active_session.clone();
    let dl_dir_slot = download_dir.clone();
    let dl_notify = download_dir_notify.clone();
    rt.spawn(async move {
        while let Some(incoming) = srv_clone.accept_incoming().await {
            let sess_slot = sess_slot.clone();
            let dl_dir_slot = dl_dir_slot.clone();
            let dl_notify = dl_notify.clone();
            let cb = cb;
            tokio::spawn(async move {
                let Ok(session) = incoming.accept().await else {
                    return;
                };
                let session = Arc::new(session);
                let remote = session.remote_label();
                let (video_tx, mut video_rx) =
                    mpsc::unbounded_channel::<(VideoFrameHeader, Bytes)>();
                let (cursor_tx, mut cursor_rx) =
                    mpsc::unbounded_channel::<(CursorUpdateHeader, Bytes)>();
                // Fresh per-session ABR controller (never carries stale WAN/phone RTT across clients).
                let session_abr = Arc::new(Mutex::new(AbrController::new(20_000)));
                let last_abr_emitted = Arc::new(Mutex::new(None::<AbrAction>));
                {
                    let mut guard = sess_slot.lock().unwrap();
                    if let Some(prev) = guard.take() {
                        prev.session.close();
                    }
                    *guard = Some(ActiveSessionSlot {
                        session: session.clone(),
                        video_tx,
                        cursor_tx,
                        abr: session_abr.clone(),
                    });
                }
                cb.emit(VELA_EVENT_CLIENT_CONNECTED, remote.as_bytes());

                // Strictly ordered per-session video sender pump so consecutive IPPP frames never
                // invert across multi-threaded Tokio worker spawns.
                let video_sess = session.clone();
                let video_abr = session_abr.clone();
                let video_last_abr = last_abr_emitted.clone();
                let video_handle = tokio::spawn(async move {
                    while let Some((header, data)) = video_rx.recv().await {
                        if let Ok(stalled) = video_sess.send_video_frame(header, data).await
                            && stalled
                        {
                            let rtt = video_sess.rtt();
                            let action = video_abr.lock().unwrap().on_sample(rtt, true);
                            let changed = {
                                let mut prev = video_last_abr.lock().unwrap();
                                if *prev != Some(action) {
                                    *prev = Some(action);
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                let json = format!(
                                    "{{\"target_bitrate_kbps\":{},\"target_fps\":{},\"rtt_ms\":{:.1}}}",
                                    action.target_bitrate_kbps,
                                    action.target_fps,
                                    rtt.as_secs_f64() * 1000.0
                                );
                                cb.emit(VELA_EVENT_ABR_UPDATE, json.as_bytes());
                            }
                            cb.emit(VELA_EVENT_REQUEST_KEYFRAME, &[]);
                        }
                    }
                });

                // Strictly ordered per-session cursor update pump so rapid 120Hz cursor position
                // and shape updates never reorder across Tokio worker threads.
                let cursor_sess = session.clone();
                let cursor_handle = tokio::spawn(async move {
                    while let Some((hdr, png)) = cursor_rx.recv().await {
                        if cursor_sess.send_cursor_update(hdr, png).await.is_err()
                            && cursor_sess.is_closed()
                        {
                            break;
                        }
                    }
                });

                // Periodic RTT -> ABR loop for this session (only emits when target bitrate/fps
                // actually changes, avoiding 4Hz VideoToolbox rate-control resets).
                let abr_sess = session.clone();
                let abr_ctrl = session_abr.clone();
                let abr_last = last_abr_emitted.clone();
                let remote_is_usb = is_usb_or_loopback_remote(&remote);
                let abr_handle = tokio::spawn(async move {
                    let mut tick = tokio::time::interval(Duration::from_millis(250));
                    let mut ultra_low_rtt_boosted = false;
                    loop {
                        tick.tick().await;
                        let rtt = abr_sess.rtt();
                        let action = {
                            let mut ctrl = abr_ctrl.lock().unwrap();
                            if !ultra_low_rtt_boosted
                                && (remote_is_usb || rtt < Duration::from_micros(2_500))
                            {
                                ultra_low_rtt_boosted = true;
                                let boosted_kbps = ctrl.max_kbps().max(45_000);
                                let current_max_fps = ctrl.max_fps();
                                ctrl.set_caps(boosted_kbps, current_max_fps);
                            }
                            ctrl.on_sample(rtt, false)
                        };
                        let changed = {
                            let mut prev = abr_last.lock().unwrap();
                            if *prev != Some(action) {
                                *prev = Some(action);
                                true
                            } else {
                                false
                            }
                        };
                        if changed {
                            let json = format!(
                                "{{\"target_bitrate_kbps\":{},\"target_fps\":{},\"rtt_ms\":{:.1}}}",
                                action.target_bitrate_kbps,
                                action.target_fps,
                                rtt.as_secs_f64() * 1000.0
                            );
                            cb.emit(VELA_EVENT_ABR_UPDATE, json.as_bytes());
                        }
                    }
                });

                // High-rate zero-JSON binary FastInput receive loop (`0x05` persistent uni-stream)
                let fast_sess = session.clone();
                let fast_input_handle = tokio::spawn(async move {
                    let mut wire = [0u8; FastInputPacket::WIRE_LEN];
                    while let Ok(pkt) = fast_sess.recv_fast_input().await {
                        pkt.encode(&mut wire);
                        cb.emit(VELA_EVENT_FAST_INPUT, &wire);
                    }
                });

                // Background incoming file transfer loop (activates once download_dir is set)
                let file_sess = session.clone();
                let file_handle = tokio::spawn(async move {
                    loop {
                        let maybe_dir = dl_dir_slot.lock().unwrap().clone();
                        let Some(dir) = maybe_dir else {
                            dl_notify.notified().await;
                            continue;
                        };
                        match file_sess.accept_file_stream(&dir).await {
                            Ok((transfer_id, path, size_bytes, sha256_hex)) => {
                                let payload = serde_json::json!({
                                    "transfer_id": transfer_id,
                                    "path": path.to_string_lossy(),
                                    "size_bytes": size_bytes,
                                    "sha256_hex": sha256_hex,
                                });
                                if let Ok(json) = serde_json::to_vec(&payload) {
                                    cb.emit(VELA_EVENT_FILE_RECEIVED, &json);
                                }
                            }
                            Err(_) => {
                                if file_sess.is_closed() {
                                    break;
                                }
                            }
                        }
                    }
                });

                // Control receive loop
                loop {
                    match session.recv_control().await {
                        Ok(ControlMessage::Disconnect) => {
                            if let Ok(json) = serde_json::to_vec(&ControlMessage::Disconnect) {
                                cb.emit(VELA_EVENT_CONTROL_JSON, &json);
                            }
                            break;
                        }
                        Ok(ControlMessage::RequestKeyframe) => {
                            cb.emit(VELA_EVENT_REQUEST_KEYFRAME, &[]);
                        }
                        Ok(msg) => {
                            if let Ok(json) = serde_json::to_vec(&msg) {
                                cb.emit(VELA_EVENT_CONTROL_JSON, &json);
                            }
                        }
                        Err(_) => break,
                    }
                }

                video_handle.abort();
                cursor_handle.abort();
                abr_handle.abort();
                fast_input_handle.abort();
                file_handle.abort();
                let was_active = {
                    let mut guard = sess_slot.lock().unwrap();
                    if let Some(curr) = guard.as_ref() {
                        if Arc::ptr_eq(&curr.session, &session) {
                            *guard = None;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if was_active {
                    cb.emit(VELA_EVENT_CLIENT_DISCONNECTED, remote.as_bytes());
                }
            });
        }
    });

    Box::into_raw(Box::new(VelaServerHandle {
        rt,
        server,
        active_session,
        download_dir,
        download_dir_notify,
        fingerprint,
        p2p_endpoint_id,
        port,
    }))
}

/// Copies the host TLS SHA-256 hex fingerprint into `out_buf` (NUL-terminated).
///
/// # Safety
/// `handle` must be a live handle returned by `vela_server_start`; `out_buf` must be writable for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_fingerprint(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    if handle.is_null() || out_buf.is_null() || out_len == 0 {
        return 0;
    }
    let h = unsafe { &*handle };
    let bytes = h.fingerprint.as_bytes();
    let n = bytes.len().min(out_len - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), n);
        *out_buf.add(n) = 0;
    }
    n
}

/// Copies the host `iroh` P2P EndpointId into `out_buf` (NUL-terminated).
/// Returns bytes written, or 0 if P2P is disabled.
///
/// # Safety
/// `handle` must be a live handle returned by `vela_server_start*`; `out_buf` must be writable for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_p2p_endpoint_id(
    handle: *const VelaServerHandle,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    if handle.is_null() || out_buf.is_null() || out_len == 0 {
        return 0;
    }
    let h = unsafe { &*handle };
    let Some(ref id) = h.p2p_endpoint_id else {
        unsafe { *out_buf = 0 };
        return 0;
    };
    let bytes = id.as_bytes();
    let n = bytes.len().min(out_len - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), n);
        *out_buf.add(n) = 0;
    }
    n
}

/// Sets the destination directory for incoming peer file transfers.
/// When set, each active session accepts incoming file streams and emits `VELA_EVENT_FILE_RECEIVED`.
///
/// # Safety
/// `handle` must be a live server handle; `dir_path` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_set_file_download_dir(
    handle: *const VelaServerHandle,
    dir_path: *const c_char,
) -> bool {
    if handle.is_null() || dir_path.is_null() {
        return false;
    }
    let Ok(path_str) = (unsafe { CStr::from_ptr(dir_path) }).to_str() else {
        return false;
    };
    if path_str.is_empty() {
        return false;
    }
    let h = unsafe { &*handle };
    *h.download_dir.lock().unwrap() = Some(PathBuf::from(path_str));
    h.download_dir_notify.notify_waiters();
    true
}

/// Streams a local file to the active client over a secondary bidi QUIC stream,
/// sending `ControlMessage::FileProgress` at start and completion/failure.
///
/// # Safety
/// `handle` must be a live server handle; `file_path` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_file(
    handle: *const VelaServerHandle,
    transfer_id: u64,
    file_path: *const c_char,
) -> bool {
    if handle.is_null() || file_path.is_null() {
        return false;
    }
    let Ok(path_str) = (unsafe { CStr::from_ptr(file_path) }).to_str() else {
        return false;
    };
    if path_str.is_empty() {
        return false;
    }
    let path = PathBuf::from(path_str);
    let Ok(meta) = std::fs::metadata(&path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let total_bytes = meta.len();

    let h = unsafe { &*handle };
    let Some(sess) = h
        .active_session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.session.clone())
    else {
        return false;
    };

    h.rt.spawn(async move {
        let _ = sess
            .send_control(&ControlMessage::FileProgress {
                transfer_id,
                bytes_done: 0,
                total_bytes,
                done: false,
                error: String::new(),
            })
            .await;

        match sess.send_file_stream(transfer_id, &path).await {
            Ok((sent_bytes, _sha)) => {
                let _ = sess
                    .send_control(&ControlMessage::FileProgress {
                        transfer_id,
                        bytes_done: sent_bytes,
                        total_bytes: sent_bytes,
                        done: true,
                        error: String::new(),
                    })
                    .await;
            }
            Err(e) => {
                let _ = sess
                    .send_control(&ControlMessage::FileProgress {
                        transfer_id,
                        bytes_done: 0,
                        total_bytes,
                        done: true,
                        error: e.to_string(),
                    })
                    .await;
            }
        }
    });
    true
}

/// Returns the bound UDP port of the server.
///
/// # Safety
/// `handle` must be null or a live handle returned by `vela_server_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_port(handle: *const VelaServerHandle) -> u16 {
    if handle.is_null() {
        return 0;
    }
    (unsafe { &*handle }).port
}

/// Sends a JSON-encoded `ControlMessage` to the active client session.
///
/// # Safety
/// `handle` must be a live server handle; `json_utf8` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_control_json(
    handle: *const VelaServerHandle,
    json_utf8: *const u8,
    len: usize,
) -> bool {
    if handle.is_null() || json_utf8.is_null() || len == 0 {
        return false;
    }
    let h = unsafe { &*handle };
    let raw = unsafe { slice::from_raw_parts(json_utf8, len) };
    let Ok(msg) = serde_json::from_slice::<ControlMessage>(raw) else {
        return false;
    };
    let Some(sess) = h
        .active_session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.session.clone())
    else {
        return false;
    };
    h.rt.spawn(async move {
        let _ = sess.send_control(&msg).await;
    });
    true
}

/// Enqueues a single encoded video frame on a unidirectional QUIC stream in strict call order.
///
/// # Safety
/// `handle` must be a live server handle; `payload` must be readable for `payload_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_video(
    handle: *const VelaServerHandle,
    gop_id: u32,
    frame_id: u32,
    pts_us: u64,
    width: u16,
    height: u16,
    codec: u8,
    flags: u8,
    payload: *const u8,
    payload_len: usize,
) -> bool {
    if handle.is_null() || payload.is_null() || payload_len == 0 {
        return false;
    }
    let Ok(codec) = VideoCodec::try_from(codec) else {
        return false;
    };
    let h = unsafe { &*handle };
    let Some(video_tx) = h
        .active_session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.video_tx.clone())
    else {
        return false;
    };
    let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, payload_len) });
    let header = VideoFrameHeader {
        gop_id,
        frame_id,
        pts_us,
        width,
        height,
        codec,
        flags,
    };
    video_tx.send((header, data)).is_ok()
}

/// Enqueues a crisp still-sharpness frame on a unidirectional QUIC stream.
///
/// # Safety
/// `handle` must be a live server handle; `payload` must be readable for `payload_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_still(
    handle: *const VelaServerHandle,
    gop_id: u32,
    frame_id: u32,
    width: u16,
    height: u16,
    format: u8,
    payload: *const u8,
    payload_len: usize,
) -> bool {
    if handle.is_null() || payload.is_null() || payload_len == 0 {
        return false;
    }
    let Ok(format) = StillFormat::try_from(format) else {
        return false;
    };
    let h = unsafe { &*handle };
    let Some(sess) = h
        .active_session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.session.clone())
    else {
        return false;
    };
    let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, payload_len) });
    let header = StillFrameHeader {
        gop_id,
        frame_id,
        width,
        height,
        format,
    };
    h.rt.spawn(async move {
        let _ = sess.send_still_frame(header, data).await;
    });
    true
}

/// Enqueues a single encoded audio frame (Opus or PCM16) on a dedicated unidirectional QUIC stream.
///
/// # Safety
/// `handle` must be a live server handle; `payload` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_send_audio_frame(
    handle: *const VelaServerHandle,
    seq: u32,
    pts_us: u64,
    sample_rate: u32,
    channels: u8,
    codec: u8,
    payload: *const u8,
    len: usize,
) -> bool {
    if handle.is_null() || payload.is_null() || len == 0 || len > MAX_AUDIO_FRAME_BYTES {
        return false;
    }
    let Ok(codec) = AudioCodec::try_from(codec) else {
        return false;
    };
    let h = unsafe { &*handle };
    let Some(sess) = h
        .active_session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.session.clone())
    else {
        return false;
    };
    let data = Bytes::copy_from_slice(unsafe { slice::from_raw_parts(payload, len) });
    let header = AudioFrameHeader {
        seq,
        pts_us,
        sample_rate,
        channels,
        codec,
    };
    h.rt.spawn(async move {
        let _ = sess.send_audio_frame(header, data).await;
    });
    true
}

/// Sends a client-rendered cursor update (position/visibility + optional PNG bitmap) over the
/// persistent `0x06` uni-stream. `png_bytes` may be null when `png_len == 0`.
///
/// # Safety
/// `handle` must be a live server handle; when `png_len > 0`, `png_bytes` must be readable for `png_len` bytes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vela_server_send_cursor_update(
    handle: *const VelaServerHandle,
    visible: bool,
    hot_x: u16,
    hot_y: u16,
    width: u16,
    height: u16,
    x_norm: f32,
    y_norm: f32,
    shape_hash: u64,
    png_bytes: *const u8,
    png_len: usize,
) -> bool {
    if handle.is_null() || png_len > MAX_CURSOR_IMAGE_BYTES || (png_len > 0 && png_bytes.is_null())
    {
        return false;
    }
    let h = unsafe { &*handle };
    let Some(cursor_tx) = h
        .active_session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.cursor_tx.clone())
    else {
        return false;
    };
    let png = if png_len > 0 {
        Bytes::copy_from_slice(unsafe { slice::from_raw_parts(png_bytes, png_len) })
    } else {
        Bytes::new()
    };
    let hdr = CursorUpdateHeader {
        visible,
        hot_x,
        hot_y,
        width,
        height,
        x_norm,
        y_norm,
        shape_hash,
        img_len: png.len() as u32,
    };
    cursor_tx.send((hdr, png)).is_ok()
}

/// Dynamically updates the active session's ABR frame-rate and bitrate ceilings
/// (up to 120 fps / 50_000 kbps).
///
/// # Safety
/// `handle` must be a live server handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_set_target_fps_cap(
    handle: *const VelaServerHandle,
    max_fps: u8,
    max_bitrate_kbps: u32,
) -> bool {
    if handle.is_null() || max_fps == 0 || max_bitrate_kbps == 0 {
        return false;
    }
    let h = unsafe { &*handle };
    let Some(abr) = h
        .active_session
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.abr.clone())
    else {
        return false;
    };
    abr.lock().unwrap().set_caps(max_bitrate_kbps, max_fps);
    true
}

/// Stops and frees a server handle returned by `vela_server_start`.
///
/// # Safety
/// `handle` must be null or a unique pointer previously returned by `vela_server_start` and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_server_stop(handle: *mut VelaServerHandle) {
    if handle.is_null() {
        return;
    }
    let h = unsafe { Box::from_raw(handle) };
    if let Some(slot) = h.active_session.lock().unwrap().take() {
        slot.session.close();
    }
    h.server.close();
    drop(h);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::sync::atomic::{AtomicBool, Ordering};
    use vela_transport::{ReceivedMedia, connect_race};

    extern "C" fn test_cb(userdata: *mut c_void, event_kind: u32, _data: *const u8, _len: usize) {
        if event_kind == VELA_EVENT_CLIENT_CONNECTED && !userdata.is_null() {
            let flag = unsafe { &*(userdata as *const AtomicBool) };
            flag.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn v02_control_json_schema_matches_swift_and_kotlin() {
        let samples = vec![
            (
                r#"{"HostCapabilities":{"host_os":"macos","audio_supported":true,"p2p_endpoint_id":"ep1","file_transfer_supported":false}}"#,
                ControlMessage::HostCapabilities {
                    host_os: "macos".into(),
                    audio_supported: true,
                    p2p_endpoint_id: "ep1".into(),
                    file_transfer_supported: false,
                },
            ),
            (
                r#"{"SwitchSpace":{"direction":-1}}"#,
                ControlMessage::SwitchSpace { direction: -1 },
            ),
            (
                r#"{"PinchZoom":{"scale_delta":0.15,"x_norm":0.5,"y_norm":0.5}}"#,
                ControlMessage::PinchZoom {
                    scale_delta: 0.15,
                    x_norm: 0.5,
                    y_norm: 0.5,
                },
            ),
            (
                r#"{"AudioControl":{"enabled":true}}"#,
                ControlMessage::AudioControl { enabled: true },
            ),
            (
                r#"{"ClipboardImage":{"mime":"image/png","data_base64":"AAAA","content_hash":"deadbeef"}}"#,
                ControlMessage::ClipboardImage {
                    mime: "image/png".into(),
                    data_base64: "AAAA".into(),
                    content_hash: "deadbeef".into(),
                },
            ),
            (
                r#"{"FileOffer":{"transfer_id":7,"filename":"a.txt","size_bytes":12,"sha256_hex":"abc"}}"#,
                ControlMessage::FileOffer {
                    transfer_id: 7,
                    filename: "a.txt".into(),
                    size_bytes: 12,
                    sha256_hex: "abc".into(),
                },
            ),
            (
                r#"{"FileResponse":{"transfer_id":7,"accepted":true,"reason":""}}"#,
                ControlMessage::FileResponse {
                    transfer_id: 7,
                    accepted: true,
                    reason: String::new(),
                },
            ),
            (
                r#"{"FileProgress":{"transfer_id":7,"bytes_done":6,"total_bytes":12,"done":false,"error":""}}"#,
                ControlMessage::FileProgress {
                    transfer_id: 7,
                    bytes_done: 6,
                    total_bytes: 12,
                    done: false,
                    error: String::new(),
                },
            ),
        ];
        for (json, expected) in samples {
            let parsed: ControlMessage = serde_json::from_str(json).unwrap();
            assert_eq!(parsed, expected);
            let encoded = serde_json::to_string(&expected).unwrap();
            let reparsed: ControlMessage = serde_json::from_str(&encoded).unwrap();
            assert_eq!(reparsed, expected);
        }
    }

    #[test]
    fn ffi_send_audio_frame_validates_inputs_and_delivers_over_loopback() {
        let connected = Box::new(AtomicBool::new(false));
        let connected_ptr = &*connected as *const AtomicBool as *mut c_void;
        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle =
            unsafe { vela_server_start(bind.as_ptr(), std::ptr::null(), test_cb, connected_ptr) };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let fp_len = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        assert_eq!(fp_len, 64);
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Reject invalid inputs before client connects
        let sample = b"OPUS_FRAME";
        assert!(!unsafe {
            vela_server_send_audio_frame(
                std::ptr::null(),
                1,
                100,
                48_000,
                2,
                AudioCodec::Opus as u8,
                sample.as_ptr(),
                sample.len(),
            )
        });
        assert!(!unsafe {
            vela_server_send_audio_frame(
                handle,
                1,
                100,
                48_000,
                2,
                99, // invalid codec
                sample.as_ptr(),
                sample.len(),
            )
        });
        assert!(!unsafe {
            vela_server_send_audio_frame(
                handle,
                1,
                100,
                48_000,
                2,
                AudioCodec::Opus as u8,
                sample.as_ptr(),
                0,
            )
        });

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect client");

            // QUIC bidi stream-0 opens on the wire upon first write, completing server accept_bi().
            client
                .send_control(&ControlMessage::Ping { ts_us: 1 })
                .await
                .expect("open control stream");

            // Wait briefly for server accept callback to register active_session
            for _ in 0..50 {
                if connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(connected.load(Ordering::SeqCst));

            let ok = unsafe {
                vela_server_send_audio_frame(
                    handle,
                    5,
                    55_555,
                    48_000,
                    2,
                    AudioCodec::Opus as u8,
                    sample.as_ptr(),
                    sample.len(),
                )
            };
            assert!(ok);

            match client.recv_media().await.expect("recv audio") {
                ReceivedMedia::Audio { header, payload } => {
                    assert_eq!(header.seq, 5);
                    assert_eq!(header.pts_us, 55_555);
                    assert_eq!(header.sample_rate, 48_000);
                    assert_eq!(header.channels, 2);
                    assert_eq!(header.codec, AudioCodec::Opus);
                    assert_eq!(&payload[..], sample);
                }
                other => panic!("expected audio, got {other:?}"),
            }
            client.close();
        });

        unsafe { vela_server_stop(handle) };
    }

    #[test]
    fn ffi_p2p_start_ex_and_file_transfer_callbacks_roundtrip() {
        struct CaptureState {
            connected: AtomicBool,
            file_received_json: Mutex<Option<String>>,
        }

        extern "C" fn capture_cb(
            userdata: *mut c_void,
            event_kind: u32,
            data: *const u8,
            len: usize,
        ) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const CaptureState) };
            match event_kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_EVENT_FILE_RECEIVED if !data.is_null() && len > 0 => {
                    let s = String::from_utf8_lossy(unsafe { slice::from_raw_parts(data, len) })
                        .into_owned();
                    *st.file_received_json.lock().unwrap() = Some(s);
                }
                _ => {}
            }
        }

        let state = Box::new(CaptureState {
            connected: AtomicBool::new(false),
            file_received_json: Mutex::new(None),
        });
        let state_ptr = &*state as *const CaptureState as *mut c_void;

        let temp_root =
            std::env::temp_dir().join(format!("vela_ffi_p2p_file_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_root);
        let cert_dir = temp_root.join("certs");
        let server_dl = temp_root.join("srv_dl");
        let client_dl = temp_root.join("cli_dl");
        std::fs::create_dir_all(&server_dl).unwrap();
        std::fs::create_dir_all(&client_dl).unwrap();

        let bind = CString::new("127.0.0.1:0").unwrap();
        let cert_c = CString::new(cert_dir.to_str().unwrap()).unwrap();
        let handle = unsafe {
            vela_server_start_ex(
                bind.as_ptr(),
                cert_c.as_ptr(),
                true,
                std::ptr::null(),
                capture_cb,
                state_ptr,
            )
        };
        assert!(!handle.is_null());

        let mut p2p_buf = [0 as c_char; 128];
        let p2p_len =
            unsafe { vela_server_p2p_endpoint_id(handle, p2p_buf.as_mut_ptr(), p2p_buf.len()) };
        assert!(p2p_len > 0, "expected non-empty P2P endpoint ID");
        let p2p_id = unsafe { CStr::from_ptr(p2p_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(p2p_id.len(), p2p_len);

        let srv_dl_c = CString::new(server_dl.to_str().unwrap()).unwrap();
        assert!(unsafe { vela_server_set_file_download_dir(handle, srv_dl_c.as_ptr()) });

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Prepare files for both directions
        let cli_src = temp_root.join("from_client.bin");
        let srv_src = temp_root.join("from_server.bin");
        let cli_payload = b"hello from android client over file stream!".repeat(64);
        let srv_payload = b"hello from mac host over vela_server_send_file!".repeat(64);
        std::fs::write(&cli_src, &cli_payload).unwrap();
        std::fs::write(&srv_src, &srv_payload).unwrap();

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect");
            client
                .send_control(&ControlMessage::Ping { ts_us: 7 })
                .await
                .unwrap();

            for _ in 0..50 {
                if state.connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(state.connected.load(Ordering::SeqCst));

            // 1. Client -> Host file stream should emit VELA_EVENT_FILE_RECEIVED
            let (sent_bytes, sent_sha) = client.send_file_stream(101, &cli_src).await.unwrap();
            assert_eq!(sent_bytes, cli_payload.len() as u64);

            for _ in 0..100 {
                if state.file_received_json.lock().unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let json_str = state
                .file_received_json
                .lock()
                .unwrap()
                .clone()
                .expect("expected VELA_EVENT_FILE_RECEIVED");
            let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
            assert_eq!(parsed["transfer_id"], 101);
            assert_eq!(parsed["size_bytes"], cli_payload.len() as u64);
            assert_eq!(parsed["sha256_hex"], sent_sha);
            let recv_path = parsed["path"].as_str().unwrap();
            assert_eq!(std::fs::read(recv_path).unwrap(), cli_payload);

            // 2. Host -> Client via vela_server_send_file emits FileProgress + streams file
            let srv_src_c = CString::new(srv_src.to_str().unwrap()).unwrap();
            assert!(unsafe { vela_server_send_file(handle, 202, srv_src_c.as_ptr()) });

            let (xfer_id, cli_recv_path, cli_recv_bytes, _sha) =
                client.accept_file_stream(&client_dl).await.unwrap();
            assert_eq!(xfer_id, 202);
            assert_eq!(cli_recv_bytes, srv_payload.len() as u64);
            assert_eq!(std::fs::read(&cli_recv_path).unwrap(), srv_payload);

            let p1 = client.recv_control().await.unwrap();
            let p2 = client.recv_control().await.unwrap();
            assert!(matches!(
                p1,
                ControlMessage::FileProgress {
                    transfer_id: 202,
                    done: false,
                    ..
                }
            ));
            assert!(matches!(
                p2,
                ControlMessage::FileProgress {
                    transfer_id: 202,
                    done: true,
                    ..
                }
            ));

            client.close();
        });

        unsafe { vela_server_stop(handle) };
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn v03_control_json_schema_matches_swift_and_kotlin() {
        let samples = vec![
            (
                r#"{"ClientCapabilities":{"max_refresh_hz":120,"form_factor":"tablet","display_placement":"right","supports_hevc_10bit":true,"supports_hevc_444":false,"supports_client_cursor":true,"supports_stylus":true}}"#,
                ControlMessage::ClientCapabilities {
                    max_refresh_hz: 120,
                    form_factor: "tablet".into(),
                    display_placement: "right".into(),
                    supports_hevc_10bit: true,
                    supports_hevc_444: false,
                    supports_client_cursor: true,
                    supports_stylus: true,
                },
            ),
            (
                r#"{"DisplayPlacementControl":{"placement":"left"}}"#,
                ControlMessage::DisplayPlacementControl {
                    placement: "left".into(),
                },
            ),
            (
                r#"{"RefreshRateControl":{"target_hz":120}}"#,
                ControlMessage::RefreshRateControl { target_hz: 120 },
            ),
            (
                r#"{"VideoQualityControl":{"color_mode":"10bit_420"}}"#,
                ControlMessage::VideoQualityControl {
                    color_mode: "10bit_420".into(),
                },
            ),
        ];
        for (json, expected) in samples {
            let parsed: ControlMessage = serde_json::from_str(json).unwrap();
            assert_eq!(parsed, expected);
            let encoded = serde_json::to_string(&expected).unwrap();
            let reparsed: ControlMessage = serde_json::from_str(&encoded).unwrap();
            assert_eq!(reparsed, expected);
        }
    }

    #[test]
    fn ffi_v03_fast_input_cursor_update_and_fps_cap_roundtrip() {
        use vela_protocol::FastInputOp;

        struct V03State {
            connected: AtomicBool,
            fast_input: Mutex<Option<[u8; FastInputPacket::WIRE_LEN]>>,
        }

        extern "C" fn v03_cb(userdata: *mut c_void, event_kind: u32, data: *const u8, len: usize) {
            if userdata.is_null() {
                return;
            }
            let st = unsafe { &*(userdata as *const V03State) };
            match event_kind {
                VELA_EVENT_CLIENT_CONNECTED => {
                    st.connected.store(true, Ordering::SeqCst);
                }
                VELA_EVENT_FAST_INPUT if !data.is_null() && len == FastInputPacket::WIRE_LEN => {
                    let bytes = unsafe { slice::from_raw_parts(data, len) };
                    let mut arr = [0u8; FastInputPacket::WIRE_LEN];
                    arr.copy_from_slice(bytes);
                    *st.fast_input.lock().unwrap() = Some(arr);
                }
                _ => {}
            }
        }

        let state = Box::new(V03State {
            connected: AtomicBool::new(false),
            fast_input: Mutex::new(None),
        });
        let state_ptr = &*state as *const V03State as *mut c_void;
        let bind = CString::new("127.0.0.1:0").unwrap();
        let handle =
            unsafe { vela_server_start(bind.as_ptr(), std::ptr::null(), v03_cb, state_ptr) };
        assert!(!handle.is_null());

        let port = unsafe { vela_server_port(handle) };
        let mut fp_buf = [0 as c_char; 128];
        let _ = unsafe { vela_server_fingerprint(handle, fp_buf.as_mut_ptr(), fp_buf.len()) };
        let fp = unsafe { CStr::from_ptr(fp_buf.as_ptr()) }
            .to_str()
            .unwrap()
            .to_string();

        // Validation checks before client connects
        assert!(!unsafe { vela_server_set_target_fps_cap(handle, 120, 50_000) });
        assert!(!unsafe {
            vela_server_send_cursor_update(
                handle,
                true,
                0,
                0,
                16,
                16,
                0.5,
                0.5,
                1,
                std::ptr::null(),
                4, // non-zero len with null ptr must fail
            )
        });

        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        client_rt.block_on(async {
            let (client, _, _) = connect_race(&[addr], Some(&fp), Duration::from_secs(3))
                .await
                .expect("connect");
            client
                .send_control(&ControlMessage::Ping { ts_us: 3 })
                .await
                .unwrap();
            for _ in 0..50 {
                if state.connected.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(state.connected.load(Ordering::SeqCst));

            // 1. Update ABR cap up to 120 fps / 50_000 kbps
            assert!(unsafe { vela_server_set_target_fps_cap(handle, 120, 50_000) });

            // 2. Client -> Host binary FastInput triggers VELA_EVENT_FAST_INPUT (24B, zero JSON)
            let sent_pkt = FastInputPacket {
                op: FastInputOp::PointerDelta as u8,
                flags: 1,
                aux: 7,
                f0: 3.5,
                f1: -2.25,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            };
            client.send_fast_input(sent_pkt).await.unwrap();
            for _ in 0..50 {
                if state.fast_input.lock().unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let raw = state
                .fast_input
                .lock()
                .unwrap()
                .expect("expected VELA_EVENT_FAST_INPUT");
            assert_eq!(FastInputPacket::decode(&raw).unwrap(), sent_pkt);

            // 3. Host -> Client cursor update with PNG + position-only (NULL png_bytes)
            let png = b"\x89PNGCURSOR";
            assert!(unsafe {
                vela_server_send_cursor_update(
                    handle,
                    true,
                    2,
                    4,
                    32,
                    32,
                    0.2,
                    0.8,
                    0xABCD,
                    png.as_ptr(),
                    png.len(),
                )
            });
            let (hdr, recv_png) = client.recv_cursor_update().await.expect("cursor png");
            assert!(hdr.visible);
            assert_eq!(
                (hdr.hot_x, hdr.hot_y, hdr.width, hdr.height),
                (2, 4, 32, 32)
            );
            assert_eq!(hdr.shape_hash, 0xABCD);
            assert_eq!(&recv_png[..], png);

            assert!(unsafe {
                vela_server_send_cursor_update(
                    handle,
                    false,
                    0,
                    0,
                    0,
                    0,
                    0.5,
                    0.5,
                    0xABCD,
                    std::ptr::null(),
                    0,
                )
            });
            let (hdr2, recv_png2) = client.recv_cursor_update().await.expect("cursor hide");
            assert!(!hdr2.visible);
            assert_eq!(hdr2.img_len, 0);
            assert!(recv_png2.is_empty());

            client.close();
        });

        unsafe { vela_server_stop(handle) };
    }

    #[test]
    fn usb_or_loopback_remote_detection_covers_bridge_and_excludes_lan_p2p() {
        assert!(is_usb_or_loopback_remote("usb:wired"));
        assert!(is_usb_or_loopback_remote("127.0.0.1:64509"));
        assert!(is_usb_or_loopback_remote("[::1]:47891"));
        assert!(!is_usb_or_loopback_remote("192.168.1.50:47890"));
        assert!(!is_usb_or_loopback_remote("10.0.0.2:47890"));
        assert!(!is_usb_or_loopback_remote("p2p:direct:abcd1234"));
        assert!(!is_usb_or_loopback_remote("p2p:relay:abcd1234"));
    }
}
