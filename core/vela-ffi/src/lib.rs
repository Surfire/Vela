//! C-ABI (macOS Swift Host) and Android JNI bridge over `vela-transport`.

#[cfg(target_os = "android")]
mod android_jni;

use std::ffi::{CStr, c_char, c_void};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::slice;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use tokio::runtime::Runtime;
use vela_protocol::{ControlMessage, StillFormat, StillFrameHeader, VideoCodec, VideoFrameHeader};
use vela_transport::{AbrController, VelaServer, VelaSession};

pub const VELA_EVENT_CLIENT_CONNECTED: u32 = 1;
pub const VELA_EVENT_CLIENT_DISCONNECTED: u32 = 2;
pub const VELA_EVENT_CONTROL_JSON: u32 = 3;
pub const VELA_EVENT_ABR_UPDATE: u32 = 4;
pub const VELA_EVENT_REQUEST_KEYFRAME: u32 = 5;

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

pub struct VelaServerHandle {
    rt: Runtime,
    server: Arc<VelaServer>,
    active_session: Arc<Mutex<Option<Arc<VelaSession>>>>,
    fingerprint: String,
    port: u16,
    abr: Arc<Mutex<AbrController>>,
    cb: CallbackCtx,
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

    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("vela-host-quic")
        .build()
    else {
        return std::ptr::null_mut();
    };

    let server_res = rt.block_on(async { VelaServer::bind(addr, cert_path.as_deref()) });
    let Ok(server) = server_res else {
        return std::ptr::null_mut();
    };
    let fingerprint = server.fingerprint_hex();
    let port = server.local_addr().map(|a| a.port()).unwrap_or(addr.port());
    let server = Arc::new(server);
    let active_session: Arc<Mutex<Option<Arc<VelaSession>>>> = Arc::new(Mutex::new(None));
    let abr = Arc::new(Mutex::new(AbrController::new(12_000)));
    let cb = CallbackCtx {
        cb: callback,
        userdata: userdata as usize,
    };

    // Non-blocking accept loop: spawn each incoming handshake & session so a stalled/dead
    // previous client or aborted Happy Eyeballs loser never blocks or kills future reconnects.
    let srv_clone = server.clone();
    let sess_slot = active_session.clone();
    let abr_clone = abr.clone();
    rt.spawn(async move {
        while let Some(incoming) = srv_clone.accept_incoming().await {
            let sess_slot = sess_slot.clone();
            let abr_clone = abr_clone.clone();
            let cb = cb;
            tokio::spawn(async move {
                let Ok(session) = incoming.accept().await else {
                    return;
                };
                let session = Arc::new(session);
                let remote = session.remote_address().to_string();
                {
                    let mut guard = sess_slot.lock().unwrap();
                    if let Some(prev) = guard.take() {
                        prev.close();
                    }
                    *guard = Some(session.clone());
                }
                cb.emit(VELA_EVENT_CLIENT_CONNECTED, remote.as_bytes());

                // Periodic RTT -> ABR loop for this session
                let abr_sess = session.clone();
                let abr_ctrl = abr_clone.clone();
                let abr_handle = tokio::spawn(async move {
                    let mut tick = tokio::time::interval(Duration::from_millis(250));
                    loop {
                        tick.tick().await;
                        let rtt = abr_sess.rtt();
                        let action = abr_ctrl.lock().unwrap().on_sample(rtt, false);
                        let json = format!(
                            "{{\"target_bitrate_kbps\":{},\"target_fps\":{},\"rtt_ms\":{:.1}}}",
                            action.target_bitrate_kbps,
                            action.target_fps,
                            rtt.as_secs_f64() * 1000.0
                        );
                        cb.emit(VELA_EVENT_ABR_UPDATE, json.as_bytes());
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

                abr_handle.abort();
                let was_active = {
                    let mut guard = sess_slot.lock().unwrap();
                    if let Some(curr) = guard.as_ref() {
                        if Arc::ptr_eq(curr, &session) {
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
        fingerprint,
        port,
        abr,
        cb,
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
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf as *mut u8, n);
        *out_buf.add(n) = 0;
    }
    n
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
    let Some(sess) = h.active_session.lock().unwrap().clone() else {
        return false;
    };
    h.rt.spawn(async move {
        let _ = sess.send_control(&msg).await;
    });
    true
}

/// Enqueues a single encoded video frame on a unidirectional QUIC stream.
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
    let Some(sess) = h.active_session.lock().unwrap().clone() else {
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
    let abr = h.abr.clone();
    let cb = h.cb;
    h.rt.spawn(async move {
        if let Ok(stalled) = sess.send_video_frame(header, data).await
            && stalled
        {
            let rtt = sess.rtt();
            let _ = abr.lock().unwrap().on_sample(rtt, true);
            cb.emit(VELA_EVENT_REQUEST_KEYFRAME, &[]);
        }
    });
    true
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
    let Some(sess) = h.active_session.lock().unwrap().clone() else {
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
    if let Some(sess) = h.active_session.lock().unwrap().take() {
        sess.close();
    }
    h.server.close();
    drop(h);
}
