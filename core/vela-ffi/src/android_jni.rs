//! Android JNI exports for `app.vela.android.transport.VelaNativeClient`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use jni::JNIEnv;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JObjectArray, JString, JValue};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jfloat, jint, jlong};
use tokio::runtime::Runtime;
use tokio::sync::{Notify, mpsc};
use vela_protocol::{ControlMessage, CursorUpdateHeader, FastInputOp, FastInputPacket};
use vela_transport::{ReceivedMedia, VelaSession, connect_race_with_p2p};

use crate::android_ndk_codec::{NdkVideoDecoder, SubmitOutcome};

struct AndroidClientHandle {
    rt: Runtime,
    session: Arc<VelaSession>,
    fast_input_tx: mpsc::UnboundedSender<FastInputPacket>,
    ndk_decoder: Arc<Mutex<Option<NdkVideoDecoder>>>,
    download_dir: Arc<Mutex<Option<PathBuf>>>,
    download_dir_notify: Arc<Notify>,
    cb_ref: GlobalRef,
}

fn read_jstring_opt(env: &mut JNIEnv, jstr: &JString) -> String {
    if jstr.is_null() {
        return String::new();
    }
    env.get_string(jstr).map(|s| s.into()).unwrap_or_default()
}

fn connect_impl(
    mut env: JNIEnv,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    p2p_endpoint_id: Option<JString>,
    p2p_enabled: bool,
    custom_relay_url: Option<JString>,
    callback_obj: JObject,
) -> jlong {
    let Ok(vm) = env.get_java_vm() else {
        return 0;
    };
    let Ok(cb_ref) = env.new_global_ref(callback_obj) else {
        return 0;
    };

    let fp_str = read_jstring_opt(&mut env, &pinned_fp);
    let p2p_id_str = p2p_endpoint_id
        .as_ref()
        .map(|s| read_jstring_opt(&mut env, s))
        .unwrap_or_default();
    let relay_str = custom_relay_url
        .as_ref()
        .map(|s| read_jstring_opt(&mut env, s))
        .unwrap_or_default();

    let mut candidates = Vec::new();
    if !endpoints_arr.is_null() {
        let len = env.get_array_length(&endpoints_arr).unwrap_or(0);
        for i in 0..len {
            if let Ok(obj) = env.get_object_array_element(&endpoints_arr, i)
                && !obj.is_null()
            {
                let jstr = JString::from(obj);
                if let Ok(s) = env.get_string(&jstr) {
                    let s: String = s.into();
                    if let Ok(addr) = s.parse::<SocketAddr>() {
                        candidates.push(addr);
                    }
                }
            }
        }
    }

    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("vela-android-quic")
        .build()
    else {
        return 0;
    };

    let pin_opt = (!fp_str.trim().is_empty()).then_some(fp_str.as_str());
    let p2p_id_opt = (!p2p_id_str.trim().is_empty()).then_some(p2p_id_str.as_str());
    let relay_opt = (!relay_str.trim().is_empty()).then_some(relay_str.as_str());
    let timeout = if p2p_enabled {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(5)
    };

    let connect_res = rt.block_on(async {
        connect_race_with_p2p(
            &candidates,
            pin_opt,
            p2p_id_opt,
            p2p_enabled,
            relay_opt,
            timeout,
        )
        .await
    });

    let (session, connected_label, observed_fp) = match connect_res {
        Ok(ok) => ok,
        Err(e) => {
            emit_error(&vm, &cb_ref, &e.to_string());
            return 0;
        }
    };

    let session = Arc::new(session);
    let (fast_input_tx, mut fast_input_rx) = mpsc::unbounded_channel::<FastInputPacket>();
    let ndk_decoder: Arc<Mutex<Option<NdkVideoDecoder>>> = Arc::new(Mutex::new(None));
    let download_dir: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let download_dir_notify = Arc::new(Notify::new());
    emit_connected(&vm, &cb_ref, &connected_label, &observed_fp);

    // Strictly ordered persistent 0x05 FastInput sender pump (zero JSON, zero reordering)
    let fast_sess = session.clone();
    rt.spawn(async move {
        while let Some(pkt) = fast_input_rx.recv().await {
            if fast_sess.send_fast_input(pkt).await.is_err() && fast_sess.is_closed() {
                break;
            }
        }
    });

    // Spawn control receive loop
    let ctrl_sess = session.clone();
    let Ok(ctrl_vm) = env.get_java_vm() else {
        session.close();
        return 0;
    };
    let ctrl_cb = cb_ref.clone();
    rt.spawn(async move {
        loop {
            match ctrl_sess.recv_control().await {
                Ok(ControlMessage::Disconnect) => break,
                Ok(msg) => {
                    if let Ok(json) = serde_json::to_string(&msg) {
                        emit_control(&ctrl_vm, &ctrl_cb, &json);
                    }
                }
                Err(e) => {
                    emit_disconnected(&ctrl_vm, &ctrl_cb, &e.to_string());
                    return;
                }
            }
        }
        emit_disconnected(&ctrl_vm, &ctrl_cb, "closed");
    });

    // Spawn media receive loop (Video Stream-per-Frame + Still WebP overlays + Audio frames)
    // When `NdkVideoDecoder` is attached, video frames bypass JNI completely (ZERO byte[] / GC).
    let media_sess = session.clone();
    let media_ndk = ndk_decoder.clone();
    let Ok(media_vm) = env.get_java_vm() else {
        session.close();
        return 0;
    };
    let media_cb = cb_ref.clone();
    rt.spawn(async move {
        loop {
            match media_sess.recv_media().await {
                Ok(ReceivedMedia::Video { header, payload }) => {
                    let outcome = {
                        let mut guard = media_ndk.lock().unwrap();
                        if let Some(dec) = guard.as_mut() {
                            let res = dec.submit_frame(header, &payload);
                            if res == SubmitOutcome::FallbackToJava {
                                *guard = None;
                            }
                            Some(res)
                        } else {
                            None
                        }
                    };
                    match outcome {
                        Some(SubmitOutcome::Submitted)
                        | Some(SubmitOutcome::DroppedAwaitingKeyframe) => {}
                        Some(SubmitOutcome::NeedsKeyframe) => {
                            let _ = media_sess
                                .send_control(&ControlMessage::RequestKeyframe)
                                .await;
                        }
                        Some(SubmitOutcome::FallbackToJava) | None => {
                            emit_video(&media_vm, &media_cb, header, &payload);
                        }
                    }
                }
                Ok(ReceivedMedia::Still { header, payload }) => {
                    emit_still(&media_vm, &media_cb, header, &payload);
                }
                Ok(ReceivedMedia::Audio { header, payload }) => {
                    emit_audio(&media_vm, &media_cb, header, &payload);
                }
                Err(_) => break,
            }
        }
    });

    // Spawn client-rendered cursor update receive loop (`0x06` persistent uni-stream)
    let cursor_sess = session.clone();
    let Ok(cursor_vm) = env.get_java_vm() else {
        session.close();
        return 0;
    };
    let cursor_cb = cb_ref.clone();
    rt.spawn(async move {
        while let Ok((hdr, png)) = cursor_sess.recv_cursor_update().await {
            emit_cursor_update(&cursor_vm, &cursor_cb, hdr, &png);
        }
    });

    // Spawn incoming file receive loop (activates once nativeSetDownloadDir is called)
    let file_sess = session.clone();
    let Ok(file_vm) = env.get_java_vm() else {
        session.close();
        return 0;
    };
    let file_cb = cb_ref.clone();
    let dl_slot = download_dir.clone();
    let dl_notify = download_dir_notify.clone();
    rt.spawn(async move {
        loop {
            let maybe_dir = dl_slot.lock().unwrap().clone();
            let Some(dir) = maybe_dir else {
                dl_notify.notified().await;
                continue;
            };
            match file_sess.accept_file_stream(&dir).await {
                Ok((transfer_id, path, size_bytes, sha256_hex)) => {
                    let path_str = path.to_string_lossy();
                    emit_file_received(
                        &file_vm,
                        &file_cb,
                        transfer_id,
                        &path_str,
                        size_bytes,
                        &sha256_hex,
                    );
                }
                Err(_) => {
                    if file_sess.is_closed() {
                        break;
                    }
                }
            }
        }
    });

    Box::into_raw(Box::new(AndroidClientHandle {
        rt,
        session,
        fast_input_tx,
        ndk_decoder,
        download_dir,
        download_dir_notify,
        cb_ref,
    })) as jlong
}

static ANDROID_CTX_INITIALIZED: OnceLock<GlobalRef> = OnceLock::new();

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeInitContext(
    env: JNIEnv,
    _cls: JClass,
    app_context: JObject,
) {
    if app_context.is_null() || ANDROID_CTX_INITIALIZED.get().is_some() {
        return;
    }
    let Ok(vm) = env.get_java_vm() else {
        return;
    };
    let Ok(global_ctx) = env.new_global_ref(app_context) else {
        return;
    };
    if ANDROID_CTX_INITIALIZED.set(global_ctx).is_ok()
        && let Some(stored) = ANDROID_CTX_INITIALIZED.get()
    {
        unsafe {
            vela_transport::p2p::install_android_jni_context(
                vm.get_java_vm_pointer().cast(),
                stored.as_raw().cast(),
            );
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeConnect(
    env: JNIEnv,
    _cls: JClass,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    callback_obj: JObject,
) -> jlong {
    connect_impl(
        env,
        endpoints_arr,
        pinned_fp,
        None,
        false,
        None,
        callback_obj,
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeConnectEx(
    env: JNIEnv,
    _cls: JClass,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    p2p_endpoint_id: JString,
    p2p_enabled: jboolean,
    custom_relay_url: JString,
    callback_obj: JObject,
) -> jlong {
    connect_impl(
        env,
        endpoints_arr,
        pinned_fp,
        Some(p2p_endpoint_id),
        p2p_enabled != JNI_FALSE,
        Some(custom_relay_url),
        callback_obj,
    )
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSetDownloadDir(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    dir_path: JString,
) -> jboolean {
    if handle == 0 {
        return JNI_FALSE;
    }
    let path_str = read_jstring_opt(&mut env, &dir_path);
    if path_str.is_empty() {
        return JNI_FALSE;
    }
    let h = unsafe { &*(handle as *const AndroidClientHandle) };
    *h.download_dir.lock().unwrap() = Some(PathBuf::from(path_str));
    h.download_dir_notify.notify_waiters();
    JNI_TRUE
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSendFile(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    transfer_id: jlong,
    file_path: JString,
) -> jboolean {
    if handle == 0 {
        return JNI_FALSE;
    }
    let path_str = read_jstring_opt(&mut env, &file_path);
    if path_str.is_empty() {
        return JNI_FALSE;
    }
    let path = PathBuf::from(path_str);
    let Ok(meta) = std::fs::metadata(&path) else {
        return JNI_FALSE;
    };
    if !meta.is_file() {
        return JNI_FALSE;
    }
    let total_bytes = meta.len();
    let xfer_id = transfer_id as u64;

    let h = unsafe { &*(handle as *const AndroidClientHandle) };
    let Ok(vm) = env.get_java_vm() else {
        return JNI_FALSE;
    };
    let local_cb = h.cb_ref.clone();
    let sess = h.session.clone();
    h.rt.spawn(async move {
        let start_msg = ControlMessage::FileProgress {
            transfer_id: xfer_id,
            bytes_done: 0,
            total_bytes,
            done: false,
            error: String::new(),
        };
        let _ = sess.send_control(&start_msg).await;

        let final_msg = match sess.send_file_stream(xfer_id, &path).await {
            Ok((sent_bytes, _sha)) => ControlMessage::FileProgress {
                transfer_id: xfer_id,
                bytes_done: sent_bytes,
                total_bytes: sent_bytes,
                done: true,
                error: String::new(),
            },
            Err(e) => ControlMessage::FileProgress {
                transfer_id: xfer_id,
                bytes_done: 0,
                total_bytes,
                done: true,
                error: e.to_string(),
            },
        };
        let _ = sess.send_control(&final_msg).await;
        if let Ok(json) = serde_json::to_string(&final_msg) {
            emit_control(&vm, &local_cb, &json);
        }
    });
    JNI_TRUE
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSendControlJson(
    env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    json_bytes: JByteArray,
) -> jboolean {
    if handle == 0 {
        return JNI_FALSE;
    }
    let Ok(raw) = env.convert_byte_array(json_bytes) else {
        return JNI_FALSE;
    };
    let Ok(msg) = serde_json::from_slice::<ControlMessage>(&raw) else {
        return JNI_FALSE;
    };
    let h = unsafe { &*(handle as *const AndroidClientHandle) };
    let sess = h.session.clone();
    h.rt.spawn(async move {
        let _ = sess.send_control(&msg).await;
    });
    JNI_TRUE
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeAttachVideoSurface(
    env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    surface: JObject,
) -> jboolean {
    if handle == 0 || surface.is_null() {
        return JNI_FALSE;
    }
    let h = unsafe { &*(handle as *const AndroidClientHandle) };
    let decoder = unsafe { NdkVideoDecoder::attach(env.get_raw().cast(), surface.as_raw().cast()) };
    let Some(dec) = decoder else {
        return JNI_FALSE;
    };
    *h.ndk_decoder.lock().unwrap() = Some(dec);
    JNI_TRUE
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeDetachVideoSurface(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { &*(handle as *const AndroidClientHandle) };
    *h.ndk_decoder.lock().unwrap() = None;
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSendFastInput(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    op: jint,
    flags: jint,
    aux: jint,
    f0: jfloat,
    f1: jfloat,
    f2: jfloat,
    f3: jfloat,
    f4: jfloat,
) -> jboolean {
    if handle == 0 || !(0..=255).contains(&op) || FastInputOp::try_from(op as u8).is_err() {
        return JNI_FALSE;
    }
    let h = unsafe { &*(handle as *const AndroidClientHandle) };
    let pkt = FastInputPacket {
        op: op as u8,
        flags: (flags & 0xFF) as u8,
        aux: (aux & 0xFFFF) as u16,
        f0,
        f1,
        f2,
        f3,
        f4,
    };
    if h.fast_input_tx.send(pkt).is_ok() {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeDisconnect(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { Box::from_raw(handle as *mut AndroidClientHandle) };
    *h.ndk_decoder.lock().unwrap() = None;
    h.session.close();
    drop(h);
}

fn emit_connected(vm: &jni::JavaVM, cb: &GlobalRef, addr: &str, fp: &str) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let (Ok(ja), Ok(jfp)) = (env.new_string(addr), env.new_string(fp))
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onConnected",
            "(Ljava/lang/String;Ljava/lang/String;)V",
            &[JValue::Object(&ja), JValue::Object(&jfp)],
        );
    }
}

fn emit_disconnected(vm: &jni::JavaVM, cb: &GlobalRef, reason: &str) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(jr) = env.new_string(reason)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onDisconnected",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jr)],
        );
    }
}

fn emit_error(vm: &jni::JavaVM, cb: &GlobalRef, err: &str) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(je) = env.new_string(err)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onError",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&je)],
        );
    }
}

fn emit_control(vm: &jni::JavaVM, cb: &GlobalRef, json: &str) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(jj) = env.new_string(json)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onControlJson",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jj)],
        );
    }
}

fn emit_video(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    h: vela_protocol::VideoFrameHeader,
    payload: &[u8],
) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(arr) = env.byte_array_from_slice(payload)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onVideoFrame",
            "(IIJIIII[B)V",
            &[
                JValue::Int(h.gop_id as i32),
                JValue::Int(h.frame_id as i32),
                JValue::Long(h.pts_us as i64),
                JValue::Int(h.width as i32),
                JValue::Int(h.height as i32),
                JValue::Int(h.codec as i32),
                JValue::Int(h.flags as i32),
                JValue::Object(&arr),
            ],
        );
    }
}

fn emit_still(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    h: vela_protocol::StillFrameHeader,
    payload: &[u8],
) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(arr) = env.byte_array_from_slice(payload)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onStillFrame",
            "(IIIII[B)V",
            &[
                JValue::Int(h.gop_id as i32),
                JValue::Int(h.frame_id as i32),
                JValue::Int(h.width as i32),
                JValue::Int(h.height as i32),
                JValue::Int(h.format as i32),
                JValue::Object(&arr),
            ],
        );
    }
}

fn emit_audio(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    h: vela_protocol::AudioFrameHeader,
    payload: &[u8],
) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(arr) = env.byte_array_from_slice(payload)
    {
        let res = env.call_method(
            cb.as_obj(),
            "onAudioFrame",
            "(IJIII[B)V",
            &[
                JValue::Int(h.seq as i32),
                JValue::Long(h.pts_us as i64),
                JValue::Int(h.sample_rate as i32),
                JValue::Int(h.channels as i32),
                JValue::Int(h.codec as i32),
                JValue::Object(&arr),
            ],
        );
        if res.is_err() && env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }
}

fn emit_file_received(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    transfer_id: u64,
    path: &str,
    size_bytes: u64,
    sha256_hex: &str,
) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let (Ok(jpath), Ok(jsha)) = (env.new_string(path), env.new_string(sha256_hex))
    {
        let res = env.call_method(
            cb.as_obj(),
            "onFileReceived",
            "(JLjava/lang/String;JLjava/lang/String;)V",
            &[
                JValue::Long(transfer_id as i64),
                JValue::Object(&jpath),
                JValue::Long(size_bytes as i64),
                JValue::Object(&jsha),
            ],
        );
        if res.is_err() && env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }
}

fn emit_cursor_update(vm: &jni::JavaVM, cb: &GlobalRef, hdr: CursorUpdateHeader, png: &[u8]) {
    if let Ok(mut env) = vm.attach_current_thread() {
        let png_obj = if png.is_empty() {
            JObject::null()
        } else {
            match env.byte_array_from_slice(png) {
                Ok(arr) => JObject::from(arr),
                Err(_) => return,
            }
        };
        let res = env.call_method(
            cb.as_obj(),
            "onCursorUpdate",
            "(ZIIIIFFJ[B)V",
            &[
                JValue::Bool(if hdr.visible { JNI_TRUE } else { JNI_FALSE }),
                JValue::Int(hdr.hot_x as i32),
                JValue::Int(hdr.hot_y as i32),
                JValue::Int(hdr.width as i32),
                JValue::Int(hdr.height as i32),
                JValue::Float(hdr.x_norm),
                JValue::Float(hdr.y_norm),
                JValue::Long(hdr.shape_hash as i64),
                JValue::Object(&png_obj),
            ],
        );
        if res.is_err() && env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }
}

// MARK: - Apple RFB 3.8/3.889 Lock-Screen Unlock & Screen Sharing Fallback JNI

struct AndroidRfbHandle {
    _rt: Runtime,
    client: vela_rfb::RfbClientHandle,
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbConnect(
    mut env: JNIEnv,
    _cls: JClass,
    endpoints_arr: JObjectArray,
    username: JString,
    password: JString,
    auto_type_unlock: jboolean,
    callback_obj: JObject,
) -> jlong {
    let Ok(vm) = env.get_java_vm() else {
        return 0;
    };
    let Ok(cb_ref) = env.new_global_ref(callback_obj) else {
        return 0;
    };

    let user_str: String = env
        .get_string(&username)
        .map(|s| s.into())
        .unwrap_or_default();
    let pass_str: String = env
        .get_string(&password)
        .map(|s| s.into())
        .unwrap_or_default();

    let len = env.get_array_length(&endpoints_arr).unwrap_or(0);
    let mut candidates = Vec::new();
    for i in 0..len {
        if let Ok(obj) = env.get_object_array_element(&endpoints_arr, i) {
            let jstr = JString::from(obj);
            if let Ok(s) = env.get_string(&jstr) {
                let s: String = s.into();
                if let Ok(addr) = s.parse::<SocketAddr>() {
                    candidates.push(addr);
                }
            }
        }
    }

    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("vela-android-rfb")
        .build()
    else {
        return 0;
    };

    let cb_vm = match env.get_java_vm() {
        Ok(v) => v,
        Err(_) => return 0,
    };
    let cb_clone = cb_ref.clone();
    let auto_unlock = auto_type_unlock != JNI_FALSE;

    let res = rt.block_on(async move {
        vela_rfb::connect_and_run(
            candidates,
            user_str,
            pass_str,
            auto_unlock,
            Duration::from_secs(6),
            move |ev| match ev {
                vela_rfb::RfbEvent::Connected {
                    width,
                    height,
                    server_name,
                } => emit_rfb_connected(&cb_vm, &cb_clone, width, height, &server_name),
                vela_rfb::RfbEvent::Frame {
                    width,
                    height,
                    rgba,
                } => emit_rfb_frame(&cb_vm, &cb_clone, width, height, &rgba),
                vela_rfb::RfbEvent::Error(msg) => emit_rfb_error(&cb_vm, &cb_clone, &msg),
                vela_rfb::RfbEvent::Disconnected(msg) => {
                    emit_rfb_disconnected(&cb_vm, &cb_clone, &msg)
                }
            },
        )
        .await
    });

    match res {
        Ok(client) => Box::into_raw(Box::new(AndroidRfbHandle { _rt: rt, client })) as jlong,
        Err(e) => {
            emit_rfb_error(&vm, &cb_ref, &e.to_string());
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbTypePasswordUnlock(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    password: JString,
) {
    if handle == 0 {
        return;
    }
    let pass_str: String = env
        .get_string(&password)
        .map(|s| s.into())
        .unwrap_or_default();
    if pass_str.is_empty() {
        return;
    }
    let h = unsafe { &*(handle as *const AndroidRfbHandle) };
    h.client.type_unlock_password(pass_str);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbSendPointer(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    x_norm: jni::sys::jfloat,
    y_norm: jni::sys::jfloat,
    button_mask: jni::sys::jint,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { &*(handle as *const AndroidRfbHandle) };
    h.client
        .send_pointer(x_norm, y_norm, (button_mask & 0xFF) as u8);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbSendKey(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    keysym: jni::sys::jint,
    down: jboolean,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { &*(handle as *const AndroidRfbHandle) };
    h.client.send_key(keysym as u32, down != JNI_FALSE);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbSetPaused(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    paused: jboolean,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { &*(handle as *const AndroidRfbHandle) };
    h.client.set_paused(paused != JNI_FALSE);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbDisconnect(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { Box::from_raw(handle as *mut AndroidRfbHandle) };
    h.client.close();
    drop(h);
}

fn emit_rfb_connected(vm: &jni::JavaVM, cb: &GlobalRef, width: u16, height: u16, name: &str) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(jn) = env.new_string(name)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onRfbConnected",
            "(IILjava/lang/String;)V",
            &[
                JValue::Int(width as i32),
                JValue::Int(height as i32),
                JValue::Object(&jn),
            ],
        );
    }
}

fn emit_rfb_frame(vm: &jni::JavaVM, cb: &GlobalRef, width: u16, height: u16, rgba: &[u8]) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(arr) = env.byte_array_from_slice(rgba)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onRfbFrame",
            "(II[B)V",
            &[
                JValue::Int(width as i32),
                JValue::Int(height as i32),
                JValue::Object(&arr),
            ],
        );
    }
}

fn emit_rfb_error(vm: &jni::JavaVM, cb: &GlobalRef, msg: &str) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(jm) = env.new_string(msg)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onRfbError",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jm)],
        );
    }
}

fn emit_rfb_disconnected(vm: &jni::JavaVM, cb: &GlobalRef, reason: &str) {
    if let Ok(mut env) = vm.attach_current_thread()
        && let Ok(jr) = env.new_string(reason)
    {
        let _ = env.call_method(
            cb.as_obj(),
            "onRfbDisconnected",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jr)],
        );
    }
}
