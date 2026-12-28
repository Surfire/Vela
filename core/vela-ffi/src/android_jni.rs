//! Android JNI exports for `app.vela.android.transport.VelaNativeClient` and `VelaRfbClient`.
//!
//! Safety & performance guarantees (v0.5):
//! - Sequential non-zero `jlong` handle IDs backed by thread-safe `LazyLock<RwLock<HashMap>>`
//!   tables (`Arc`-cloned under short read locks) — zero raw-pointer UAF, double-free, or UI hangs.
//! - Every `extern "system"` boundary is wrapped in `std::panic::catch_unwind` and every lock uses
//!   poison-safe recovery.
//! - JNI `JMethodID`s are cached once at session connect (zero per-frame method lookups), and every
//!   JNI emission checks & clears pending Java exceptions (`exception_check` -> `exception_clear`).
//! - Bounded ordered FIFO `control_tx` and `fast_input_tx` pumps replace per-message `rt.spawn`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};
use std::time::Duration;

use bytes::Bytes;
use jni::JNIEnv;
use jni::objects::{
    GlobalRef, JByteArray, JClass, JLongArray, JMethodID, JObject, JObjectArray, JShortArray,
    JString, JValue,
};
use jni::signature::{Primitive, ReturnType};
use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean, jfloat, jint, jlong, jlongArray, jstring, jvalue};
use tokio::sync::{Notify, mpsc};
use vela_protocol::{
    AssetFrameHeader, AudioCodec, AudioFrameHeader, ControlMessage, CursorUpdateHeader,
    FastInputOp, FastInputPacket,
};
use vela_transport::{
    DEFAULT_USB_BRIDGE_PORT, MAX_AUDIO_FRAME_BYTES, MAX_INCOMING_FILE_BYTES, ReceivedMedia,
    UsbTransportPriority, VelaSession, connect_race_with_handoff,
};

use crate::android_aaudio::{AaudioPcmSink, DirectAudioOutcome, PCM16_RING_CAPACITY};
use crate::android_ndk_codec::{
    NdkCallbacks, NdkDecoderSlot, NdkTelemetry, NdkVideoConfig, NdkVideoDecoder, SubmitOutcome,
    now_monotonic_ns,
};
use crate::{CallbackBarrier, HandleTable, SafeRuntime, parse_usb_transport_priority};

fn jni_guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(default)
}

fn clear_jni_exception(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

fn resolve_method_id(env: &mut JNIEnv, cls: &JClass, name: &str, sig: &str) -> Option<JMethodID> {
    match env.get_method_id(cls, name, sig) {
        Ok(mid) => Some(mid),
        Err(_) => {
            clear_jni_exception(env);
            None
        }
    }
}

fn call_void_cached(
    env: &mut JNIEnv,
    cb: &GlobalRef,
    method_id: Option<JMethodID>,
    fallback_name: &str,
    fallback_sig: &str,
    args: &[JValue],
) {
    let res = if let Some(mid) = method_id {
        if args.len() <= 16 {
            let mut stack_args = [jvalue { j: 0 }; 16];
            for (dst, src) in stack_args.iter_mut().zip(args.iter()) {
                *dst = src.as_jni();
            }
            unsafe {
                env.call_method_unchecked(
                    cb.as_obj(),
                    mid,
                    ReturnType::Primitive(Primitive::Void),
                    &stack_args[..args.len()],
                )
            }
        } else {
            let raw_args: Vec<jvalue> = args.iter().map(|v| v.as_jni()).collect();
            unsafe {
                env.call_method_unchecked(
                    cb.as_obj(),
                    mid,
                    ReturnType::Primitive(Primitive::Void),
                    &raw_args,
                )
            }
        }
    } else {
        env.call_method(cb.as_obj(), fallback_name, fallback_sig, args)
    };
    if res.is_err() {
        clear_jni_exception(env);
    }
}

/// Attaches the current thread once as a JVM daemon thread (avoiding per-packet
/// `AttachCurrentThread`/`DetachCurrentThread` churn while auto-detaching on thread exit)
/// and executes `f` inside a bounded JNI local reference frame (`PushLocalFrame(16)` /
/// `PopLocalFrame`) so permanently attached Tokio worker threads never leak ART local refs.
fn with_jni_local_frame(vm: &jni::JavaVM, f: impl FnOnce(&mut JNIEnv)) {
    let Ok(mut env) = vm.attach_current_thread_as_daemon() else {
        return;
    };
    let res: jni::errors::Result<()> = env.with_local_frame(16, |env| {
        f(env);
        Ok(())
    });
    if res.is_err() {
        clear_jni_exception(&mut env);
    }
}

/// Runs a callback into Java gated by `barrier` inside a daemon-attached bounded local frame.
fn emit_gated_jni(vm: &jni::JavaVM, barrier: &CallbackBarrier, f: impl FnOnce(&mut JNIEnv)) {
    barrier.run(|| {
        with_jni_local_frame(vm, f);
    });
}

#[derive(Clone, Copy)]
struct NativeCallbackIds {
    on_connected: Option<JMethodID>,
    on_disconnected: Option<JMethodID>,
    on_error: Option<JMethodID>,
    on_control_json: Option<JMethodID>,
    on_video_frame: Option<JMethodID>,
    on_still_frame: Option<JMethodID>,
    on_audio_frame: Option<JMethodID>,
    on_file_received: Option<JMethodID>,
    on_cursor_update: Option<JMethodID>,
    /// Optional additive v0.5 callback (`onNdkFirstFrame(II)V`), skipped cleanly if absent.
    on_ndk_first_frame: Option<JMethodID>,
    /// Optional additive Wave 1B callback (`onBinaryAsset(IJI[B)V`), skipped cleanly if absent.
    on_binary_asset: Option<JMethodID>,
}

impl NativeCallbackIds {
    fn resolve(env: &mut JNIEnv, callback_obj: &JObject) -> Self {
        let Ok(cls) = env.get_object_class(callback_obj) else {
            clear_jni_exception(env);
            return Self {
                on_connected: None,
                on_disconnected: None,
                on_error: None,
                on_control_json: None,
                on_video_frame: None,
                on_still_frame: None,
                on_audio_frame: None,
                on_file_received: None,
                on_cursor_update: None,
                on_ndk_first_frame: None,
                on_binary_asset: None,
            };
        };
        Self {
            on_connected: resolve_method_id(
                env,
                &cls,
                "onConnected",
                "(Ljava/lang/String;Ljava/lang/String;)V",
            ),
            on_disconnected: resolve_method_id(
                env,
                &cls,
                "onDisconnected",
                "(Ljava/lang/String;)V",
            ),
            on_error: resolve_method_id(env, &cls, "onError", "(Ljava/lang/String;)V"),
            on_control_json: resolve_method_id(env, &cls, "onControlJson", "(Ljava/lang/String;)V"),
            on_video_frame: resolve_method_id(env, &cls, "onVideoFrame", "(IIJIIII[B)V"),
            on_still_frame: resolve_method_id(env, &cls, "onStillFrame", "(IIIII[B)V"),
            on_audio_frame: resolve_method_id(env, &cls, "onAudioFrame", "(IJIII[B)V"),
            on_file_received: resolve_method_id(
                env,
                &cls,
                "onFileReceived",
                "(JLjava/lang/String;JLjava/lang/String;)V",
            ),
            on_cursor_update: resolve_method_id(env, &cls, "onCursorUpdate", "(ZZIIIIFFJI[B)V"),
            on_ndk_first_frame: resolve_method_id(env, &cls, "onNdkFirstFrame", "(II)V"),
            on_binary_asset: resolve_method_id(env, &cls, "onBinaryAsset", "(IJI[B)V"),
        }
    }
}

#[derive(Clone, Copy)]
struct RfbCallbackIds {
    on_connected: Option<JMethodID>,
    on_frame: Option<JMethodID>,
    on_error: Option<JMethodID>,
    on_disconnected: Option<JMethodID>,
}

impl RfbCallbackIds {
    fn resolve(env: &mut JNIEnv, callback_obj: &JObject) -> Self {
        let Ok(cls) = env.get_object_class(callback_obj) else {
            clear_jni_exception(env);
            return Self {
                on_connected: None,
                on_frame: None,
                on_error: None,
                on_disconnected: None,
            };
        };
        Self {
            on_connected: resolve_method_id(env, &cls, "onRfbConnected", "(IILjava/lang/String;)V"),
            on_frame: resolve_method_id(env, &cls, "onRfbFrame", "(II[B)V"),
            on_error: resolve_method_id(env, &cls, "onRfbError", "(Ljava/lang/String;)V"),
            on_disconnected: resolve_method_id(
                env,
                &cls,
                "onRfbDisconnected",
                "(Ljava/lang/String;)V",
            ),
        }
    }
}

struct AndroidClientHandle {
    rt: SafeRuntime,
    session: Arc<VelaSession>,
    control_tx: mpsc::Sender<ControlMessage>,
    fast_input_tx: crate::FastInputSender,
    client_audio_tx: mpsc::Sender<(AudioFrameHeader, Bytes)>,
    direct_audio: Arc<RwLock<Option<Arc<AaudioPcmSink>>>>,
    inbound_audio_bytes: Arc<AtomicU64>,
    ndk_slot: Arc<NdkDecoderSlot<NdkVideoDecoder>>,
    ndk_config: Arc<Mutex<NdkVideoConfig>>,
    ndk_telemetry: Arc<NdkTelemetry>,
    download_dir: Arc<Mutex<Option<PathBuf>>>,
    download_dir_notify: Arc<Notify>,
    authorized_file_transfers: Arc<Mutex<HashMap<u64, u64>>>,
    barrier: Arc<CallbackBarrier>,
    cb_ref: GlobalRef,
    cb_ids: NativeCallbackIds,
}

static CLIENT_HANDLES: LazyLock<HandleTable<AndroidClientHandle>> =
    LazyLock::new(HandleTable::new);

fn register_client_handle(h: Arc<AndroidClientHandle>) -> jlong {
    CLIENT_HANDLES.insert_jlong(h)
}

fn lookup_client_handle(handle: jlong) -> Option<Arc<AndroidClientHandle>> {
    CLIENT_HANDLES.get_jlong(handle)
}

fn remove_client_handle(handle: jlong) -> Option<Arc<AndroidClientHandle>> {
    CLIENT_HANDLES.remove_jlong(handle)
}

fn read_jstring_opt(env: &mut JNIEnv, jstr: &JString) -> String {
    if jstr.is_null() {
        return String::new();
    }
    match env.get_string(jstr) {
        Ok(s) => s.into(),
        Err(_) => {
            clear_jni_exception(env);
            String::new()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn connect_impl(
    mut env: JNIEnv,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    p2p_endpoint_id: Option<JString>,
    p2p_enabled: bool,
    custom_relay_url: Option<JString>,
    usb_priority: UsbTransportPriority,
    handoff_addr: Option<JString>,
    callback_obj: JObject,
) -> jlong {
    if callback_obj.is_null() {
        return 0;
    }
    let Ok(vm) = env.get_java_vm() else {
        clear_jni_exception(&mut env);
        return 0;
    };
    let vm = Arc::new(vm);
    let cb_ids = NativeCallbackIds::resolve(&mut env, &callback_obj);
    let Ok(cb_ref) = env.new_global_ref(callback_obj) else {
        clear_jni_exception(&mut env);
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
    let handoff_addr = handoff_addr
        .as_ref()
        .and_then(|s| read_jstring_opt(&mut env, s).parse::<SocketAddr>().ok());

    let mut candidates = Vec::new();
    if !endpoints_arr.is_null() {
        let len = env.get_array_length(&endpoints_arr).unwrap_or_else(|_| {
            clear_jni_exception(&mut env);
            0
        });
        for i in 0..len {
            match env.get_object_array_element(&endpoints_arr, i) {
                Ok(obj) if !obj.is_null() => {
                    let jstr = JString::from(obj);
                    let s = read_jstring_opt(&mut env, &jstr);
                    if let Ok(addr) = s.trim().parse::<SocketAddr>() {
                        candidates.push(addr);
                    }
                }
                Ok(_) => {}
                Err(_) => clear_jni_exception(&mut env),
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
    let timeout = if usb_priority == UsbTransportPriority::UsbOnly {
        Duration::from_secs(3)
    } else if p2p_enabled {
        Duration::from_secs(10)
    } else {
        Duration::from_secs(5)
    };

    let connect_res = rt.block_on(async {
        connect_race_with_handoff(
            &candidates,
            pin_opt,
            p2p_id_opt,
            p2p_enabled,
            relay_opt,
            Some(DEFAULT_USB_BRIDGE_PORT),
            usb_priority,
            timeout,
            handoff_addr,
        )
        .await
    });

    let (session, connected_label, observed_fp) = match connect_res {
        Ok(ok) => ok,
        Err(e) => {
            emit_error(&vm, &cb_ref, cb_ids, &e.to_string());
            rt.shutdown_background();
            return 0;
        }
    };

    let session = Arc::new(session);
    // Fail-closed file transfer authorizer: every incoming `0x04` file stream MUST be explicitly
    // authorized via `nativeAuthorizeFileTransfer` after accepting a `FileOffer`.
    let authorized_file_transfers: Arc<Mutex<HashMap<u64, u64>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let file_auth_map = authorized_file_transfers.clone();
    session.set_file_transfer_authorizer(move |xfer_id, size_bytes| {
        let mut allowed = file_auth_map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&max_bytes) = allowed.get(&xfer_id)
            && size_bytes <= max_bytes
        {
            allowed.remove(&xfer_id);
            true
        } else {
            false
        }
    });

    let (control_tx, mut control_rx) = mpsc::channel::<ControlMessage>(256);
    let (fast_input_tx, mut fast_input_rx) = crate::fast_input_channel(256);
    let (client_audio_tx, mut client_audio_rx) = mpsc::channel::<(AudioFrameHeader, Bytes)>(64);
    let direct_audio: Arc<RwLock<Option<Arc<AaudioPcmSink>>>> = Arc::new(RwLock::new(None));
    let inbound_audio_bytes = Arc::new(AtomicU64::new(0));
    let ndk_slot = Arc::new(NdkDecoderSlot::<NdkVideoDecoder>::new());
    let ndk_config: Arc<Mutex<NdkVideoConfig>> = Arc::new(Mutex::new(NdkVideoConfig::default()));
    let ndk_telemetry = Arc::new(NdkTelemetry::default());
    let download_dir: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let download_dir_notify = Arc::new(Notify::new());
    let barrier = Arc::new(CallbackBarrier::new());
    emit_connected(
        &vm,
        &cb_ref,
        cb_ids,
        &barrier,
        &connected_label,
        &observed_fp,
    );

    // Strictly ordered bounded FIFO control sender pump (zero per-message `rt.spawn`)
    let ctrl_send_sess = session.clone();
    rt.spawn(async move {
        while let Some(msg) = control_rx.recv().await {
            if ctrl_send_sess.send_control(&msg).await.is_err() && ctrl_send_sess.is_closed() {
                break;
            }
        }
    });

    // Strictly ordered persistent 0x05 / datagram FastInput sender pump
    let fast_sess = session.clone();
    rt.spawn(async move {
        while let Some(pkt) = fast_input_rx.recv().await {
            if fast_sess.send_fast_input(pkt).await.is_err() && fast_sess.is_closed() {
                break;
            }
        }
    });

    // Strictly ordered Client -> Host virtual-microphone Opus audio pump (`0x08`)
    let mic_sess = session.clone();
    rt.spawn(async move {
        while let Some((hdr, payload)) = client_audio_rx.recv().await {
            if mic_sess
                .send_client_audio_frame(hdr, payload)
                .await
                .is_err()
                && mic_sess.is_closed()
            {
                break;
            }
        }
    });

    // Spawn 0x09 RtcCapabilities uni-stream receive loop (zero Stream-0 breakage on legacy peers)
    let rtc_caps_sess = session.clone();
    let rtc_caps_vm = vm.clone();
    let rtc_caps_cb = cb_ref.clone();
    let rtc_caps_barrier = barrier.clone();
    rt.spawn(async move {
        while let Ok(caps) = rtc_caps_sess.recv_rtc_capabilities().await {
            if let Ok(json) = serde_json::to_string(&caps.into_control_message()) {
                emit_control(&rtc_caps_vm, &rtc_caps_cb, cb_ids, &rtc_caps_barrier, &json);
            }
        }
    });

    // Spawn control receive loop
    let ctrl_files = authorized_file_transfers.clone();
    let ctrl_sess = session.clone();
    let ctrl_vm = vm.clone();
    let ctrl_cb = cb_ref.clone();
    let ctrl_barrier = barrier.clone();
    rt.spawn(async move {
        let mut sent_rtc_caps = false;
        loop {
            match ctrl_sess.recv_control().await {
                Ok(ControlMessage::Disconnect) => break,
                Ok(msg) => {
                    crate::clear_failed_upload(&msg, &ctrl_files);
                    match &msg {
                        ControlMessage::HelloAck { .. } if !sent_rtc_caps => {
                            // Advertise vela-rtc over UniStreamKind::RtcCapabilities (0x09), NEVER
                            // Stream-0 discriminant 59, so legacy v0.6/v0.7 hosts safely drop 0x09
                            // via STOP_SENDING(0) instead of failing Stream-0 postcard decode.
                            sent_rtc_caps = true;
                            let caps_sess = ctrl_sess.clone();
                            tokio::spawn(async move {
                                let _ = caps_sess
                                    .send_rtc_capabilities_stream(
                                        VelaSession::local_rtc_capabilities_header(),
                                    )
                                    .await;
                            });
                        }
                        ControlMessage::RtcMediaCapabilities {
                            version,
                            max_datagram_bytes,
                            fec_schemes,
                            adaptive_enabled,
                        } => {
                            ctrl_sess.set_peer_rtc_capabilities(
                                *version,
                                *max_datagram_bytes,
                                *fec_schemes,
                                *adaptive_enabled,
                            );
                        }
                        _ => {}
                    }
                    if let Ok(json) = serde_json::to_string(&msg) {
                        emit_control(&ctrl_vm, &ctrl_cb, cb_ids, &ctrl_barrier, &json);
                    }
                }
                Err(e) => {
                    emit_disconnected(&ctrl_vm, &ctrl_cb, cb_ids, &ctrl_barrier, &e.to_string());
                    return;
                }
            }
        }
        emit_disconnected(&ctrl_vm, &ctrl_cb, cb_ids, &ctrl_barrier, "closed");
    });

    // Spawn media receive loop (Video Stream-per-Frame + Still WebP overlays + Audio frames)
    // - When `NdkVideoDecoder` is attached, video frames enqueue non-blockingly to `vela-ndk-feeder`
    //   (ZERO byte[] / GC and ZERO Tokio blocking on `dequeueInputBuffer` or HAL `configure`).
    // - When a native `AaudioPcmSink` handle is attached (`nativeAttachAudioDirect`), matching
    //   1.0x desktop `AudioFrame`s decode directly via pure-Rust `rusty-opus` into the single
    //   lock-free SPSC ring -> AAudio with ZERO JNI hops and ZERO `byte[]` allocations.
    let media_sess = session.clone();
    let media_ndk = ndk_slot.clone();
    let media_direct_audio = direct_audio.clone();
    let media_inbound_audio_bytes = inbound_audio_bytes.clone();
    let media_ctrl_tx = control_tx.clone();
    let media_vm = vm.clone();
    let media_cb = cb_ref.clone();
    let media_barrier = barrier.clone();
    rt.spawn(async move {
        let media_clock_origin = std::time::Instant::now();
        loop {
            match media_sess.recv_media().await {
                Ok(ReceivedMedia::Video { header, payload }) => {
                    let skipped = media_sess.take_skipped_disposable_frames();
                    let outcome = media_ndk
                        .submit_frame_or_fallback(&skipped, header, &payload)
                        .await;
                    match outcome {
                        Some(SubmitOutcome::Submitted)
                        | Some(SubmitOutcome::DroppedAwaitingKeyframe) => {}
                        Some(SubmitOutcome::NeedsKeyframe) => {
                            let _ = media_ctrl_tx.try_send(ControlMessage::RequestKeyframe);
                        }
                        Some(SubmitOutcome::FallbackToJava) | None => {
                            emit_video(
                                &media_vm,
                                &media_cb,
                                cb_ids,
                                &media_barrier,
                                header,
                                &payload,
                            );
                        }
                    }
                }
                Ok(ReceivedMedia::Still { header, payload }) => {
                    emit_still(
                        &media_vm,
                        &media_cb,
                        cb_ids,
                        &media_barrier,
                        header,
                        &payload,
                    );
                }
                Ok(ReceivedMedia::Audio { header, payload }) => {
                    let direct_sink = media_direct_audio
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(sink) = direct_sink {
                        let now_ms = media_clock_origin.elapsed().as_millis() as u64;
                        match sink.ingest_audio_frame(header, &payload, now_ms) {
                            DirectAudioOutcome::Consumed => {
                                media_inbound_audio_bytes.fetch_add(
                                    (AudioFrameHeader::WIRE_LEN + payload.len()) as u64,
                                    Ordering::Relaxed,
                                );
                                continue;
                            }
                            DirectAudioOutcome::Disconnected => {
                                let mut slot = media_direct_audio
                                    .write()
                                    .unwrap_or_else(|e| e.into_inner());
                                if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &sink)) {
                                    *slot = None;
                                }
                            }
                            DirectAudioOutcome::FormatMismatch => {}
                        }
                    }
                    emit_audio(
                        &media_vm,
                        &media_cb,
                        cb_ids,
                        &media_barrier,
                        header,
                        &payload,
                    );
                }
                Err(_) => break,
            }
        }
    });

    // Spawn client-rendered cursor update receive loop (`0x06` uni-stream + QUIC datagrams)
    let cursor_sess = session.clone();
    let cursor_vm = vm.clone();
    let cursor_cb = cb_ref.clone();
    let cursor_barrier = barrier.clone();
    rt.spawn(async move {
        while let Ok((hdr, png)) = cursor_sess.recv_cursor_update().await {
            emit_cursor_update(&cursor_vm, &cursor_cb, cb_ids, &cursor_barrier, hdr, &png);
        }
    });

    // Spawn low-priority offloaded BinaryAsset (`0x07`) receive loop (AppIcon / WindowThumbnail /
    // DisplayThumbnail / ClipboardImage) keeping heavy bulk bytes off Stream 0 control channel.
    let asset_sess = session.clone();
    let asset_vm = vm.clone();
    let asset_cb = cb_ref.clone();
    let asset_barrier = barrier.clone();
    rt.spawn(async move {
        while let Ok((hdr, payload)) = asset_sess.recv_binary_asset().await {
            emit_binary_asset(&asset_vm, &asset_cb, cb_ids, &asset_barrier, hdr, &payload);
        }
    });

    // Spawn incoming file receive loop (activates once nativeSetDownloadDir is called)
    let file_sess = session.clone();
    let file_vm = vm.clone();
    let file_cb = cb_ref.clone();
    let file_barrier = barrier.clone();
    let dl_slot = download_dir.clone();
    let dl_notify = download_dir_notify.clone();
    rt.spawn(async move {
        loop {
            let maybe_dir = dl_slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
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
                        cb_ids,
                        &file_barrier,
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

    register_client_handle(Arc::new(AndroidClientHandle {
        rt: SafeRuntime::new(rt),
        session,
        control_tx,
        fast_input_tx,
        client_audio_tx,
        direct_audio,
        inbound_audio_bytes,
        ndk_slot,
        ndk_config,
        ndk_telemetry,
        download_dir,
        download_dir_notify,
        authorized_file_transfers,
        barrier,
        cb_ref,
        cb_ids,
    }))
}

static ANDROID_CTX_INITIALIZED: OnceLock<GlobalRef> = OnceLock::new();

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeInitContext(
    mut env: JNIEnv,
    _cls: JClass,
    app_context: JObject,
) {
    jni_guard((), || {
        if app_context.is_null() {
            return;
        }

        // Auto-configure persistent Ed25519 client identity under `<filesDir>/vela_identity`
        // if caller hasn't already configured an explicit identity directory.
        if vela_transport::client_identity_dir().is_none()
            && let Ok(files_dir_val) =
                env.call_method(&app_context, "getFilesDir", "()Ljava/io/File;", &[])
            && let Ok(files_dir_obj) = files_dir_val.l()
            && !files_dir_obj.is_null()
            && let Ok(path_val) = env.call_method(
                &files_dir_obj,
                "getAbsolutePath",
                "()Ljava/lang/String;",
                &[],
            )
            && let Ok(path_obj) = path_val.l()
            && !path_obj.is_null()
        {
            let jstr = JString::from(path_obj);
            let base = read_jstring_opt(&mut env, &jstr);
            if !base.is_empty() {
                let id_dir = PathBuf::from(base).join("identity");
                let _ = vela_transport::set_client_identity_dir(Some(id_dir));
            }
        }
        clear_jni_exception(&mut env);

        if ANDROID_CTX_INITIALIZED.get().is_some() {
            return;
        }
        let Ok(vm) = env.get_java_vm() else {
            clear_jni_exception(&mut env);
            return;
        };
        let Ok(global_ctx) = env.new_global_ref(app_context) else {
            clear_jni_exception(&mut env);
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
    });
}

/// Configures the persistent directory for client Ed25519 TLS & P2P identities on Android.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSetIdentityDir(
    mut env: JNIEnv,
    _cls: JClass,
    dir_path: JString,
) {
    jni_guard((), || {
        let path_str = read_jstring_opt(&mut env, &dir_path);
        let dir = if path_str.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(path_str.trim()))
        };
        let _ = vela_transport::set_client_identity_dir(dir);
    });
}

/// Returns the active client Ed25519 TLS certificate SHA-256 hex fingerprint (64 hex chars).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeGetClientFingerprint(
    mut env: JNIEnv,
    _cls: JClass,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        let Ok(id) = vela_transport::default_client_identity() else {
            return std::ptr::null_mut();
        };
        match env.new_string(id.fingerprint_hex()) {
            Ok(s) => s.into_raw(),
            Err(_) => {
                clear_jni_exception(&mut env);
                std::ptr::null_mut()
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeConnect(
    env: JNIEnv,
    _cls: JClass,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    callback_obj: JObject,
) -> jlong {
    jni_guard(0, || {
        connect_impl(
            env,
            endpoints_arr,
            pinned_fp,
            None,
            false,
            None,
            UsbTransportPriority::PreferUsb,
            None,
            callback_obj,
        )
    })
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
    jni_guard(0, || {
        connect_impl(
            env,
            endpoints_arr,
            pinned_fp,
            Some(p2p_endpoint_id),
            p2p_enabled != JNI_FALSE,
            Some(custom_relay_url),
            UsbTransportPriority::PreferUsb,
            None,
            callback_obj,
        )
    })
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeConnectWithMode(
    env: JNIEnv,
    _cls: JClass,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    p2p_endpoint_id: JString,
    p2p_enabled: jboolean,
    custom_relay_url: JString,
    usb_mode: jint,
    callback_obj: JObject,
) -> jlong {
    jni_guard(0, || {
        connect_impl(
            env,
            endpoints_arr,
            pinned_fp,
            Some(p2p_endpoint_id),
            p2p_enabled != JNI_FALSE,
            Some(custom_relay_url),
            parse_usb_transport_priority(usb_mode),
            None,
            callback_obj,
        )
    })
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeConnectForHandoff(
    env: JNIEnv,
    _cls: JClass,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    p2p_endpoint_id: JString,
    p2p_enabled: jboolean,
    custom_relay_url: JString,
    usb_mode: jint,
    handoff_addr: JString,
    callback_obj: JObject,
) -> jlong {
    jni_guard(0, || {
        connect_impl(
            env,
            endpoints_arr,
            pinned_fp,
            Some(p2p_endpoint_id),
            p2p_enabled != JNI_FALSE,
            Some(custom_relay_url),
            parse_usb_transport_priority(usb_mode),
            Some(handoff_addr),
            callback_obj,
        )
    })
}

fn rebind_network_sync(handle: jlong, same_interface: bool) -> jboolean {
    let Some(h) = lookup_client_handle(handle) else {
        return JNI_FALSE;
    };
    let Some(rt_handle) = h.rt.handle() else {
        return JNI_FALSE;
    };
    // Guard against panicking if mistakenly called from inside a Tokio worker thread.
    if tokio::runtime::Handle::try_current().is_ok() {
        return JNI_FALSE;
    }
    let sess = h.session.clone();
    let res = rt_handle.block_on(async move {
        tokio::time::timeout(
            Duration::from_millis(1_500),
            sess.rebind_network_ex(same_interface),
        )
        .await
    });
    match res {
        Ok(Ok(())) => JNI_TRUE,
        Ok(Err(_)) | Err(_) => JNI_FALSE,
    }
}

/// Triggers QUIC socket rebind / `iroh` network-change probing on Android Wi-Fi <-> 5G roaming.
/// Blocks on the caller's IO thread (up to 1500ms) and returns `JNI_TRUE` strictly on `Ok(())`
/// end-state confirmation (Anti-Regression Law #1: never fire-and-forget `JNI_TRUE`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeRebindNetwork(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || rebind_network_sync(handle, false))
}

/// Extended roaming rebind passing `same_interface` (`true` preserves GCC/NACK/pacer state on
/// minor CGNAT port churn without forcing an IDR reset; `false` resets cleanly on interface switch).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeRebindNetworkEx(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    same_interface: jboolean,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        rebind_network_sync(handle, same_interface != JNI_FALSE)
    })
}

/// Returns the live QUIC transport smoothed RTT in milliseconds (`VelaSession::live_rtt_ms()`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeGetTransportRttMs(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) -> jint {
    jni_guard(0, || {
        let Some(h) = lookup_client_handle(handle) else {
            return 0;
        };
        h.session.live_rtt_ms().min(i32::MAX as u32) as jint
    })
}

/// Applies negotiated `MediaCapabilitiesV2.media_flags` bitmask onto the active `VelaSession`
/// so transport unlocks `0x19/0x1A` Audio RED and `0x1B/0x1C` InputBundle datagrams.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSetPeerMediaFlags(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    flags: jint,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        h.session.set_peer_media_flags(flags as u32);
        JNI_TRUE
    })
}

/// Returns the live connection path label (`"ip:port"`, `"p2p:direct:<short>"`, `"p2p:relay:<short>"`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeGetCurrentPathLabel(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        let Some(h) = lookup_client_handle(handle) else {
            return std::ptr::null_mut();
        };
        let label = h.session.remote_label();
        match env.new_string(label) {
            Ok(s) => s.into_raw(),
            Err(_) => {
                clear_jni_exception(&mut env);
                std::ptr::null_mut()
            }
        }
    })
}

/// Returns an 8-element `LongArray` coherent snapshot of NDK zero-GC decoder telemetry:
/// `[decoded_frames, latest_gop_id, latest_frame_id, first_frame_rendered (0/1),
///   active_width, active_height, fallback_triggered (0/1), rendered_gop_start_ns]`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeGetNdkTelemetry(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) -> jlongArray {
    jni_guard(std::ptr::null_mut(), || {
        let Some(h) = lookup_client_handle(handle) else {
            return std::ptr::null_mut();
        };
        let snap = h.ndk_telemetry.snapshot();
        let vals = [
            snap.decoded_frames as jlong,
            snap.latest_gop_id as jlong,
            snap.latest_frame_id as jlong,
            jlong::from(snap.first_frame_rendered),
            snap.active_width as jlong,
            snap.active_height as jlong,
            jlong::from(snap.fallback_triggered),
            snap.gop_start_ns,
        ];
        let Ok(arr) = env.new_long_array(vals.len() as i32) else {
            clear_jni_exception(&mut env);
            return std::ptr::null_mut();
        };
        if env.set_long_array_region(&arr, 0, &vals).is_err() {
            clear_jni_exception(&mut env);
            return std::ptr::null_mut();
        }
        arr.into_raw()
    })
}

/// Zero-allocation variant of `nativeGetNdkTelemetry`: writes the coherent snapshot directly
/// into caller-owned `out` (`LongArray(8)`, or `LongArray(7)` for backwards compatibility)
/// without allocating a new JNI array on every 250ms tick.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativePollNdkTelemetryInto(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    out: JLongArray,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if out.is_null() {
            return JNI_FALSE;
        }
        let Ok(len) = env.get_array_length(&out) else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        if len < 7 {
            return JNI_FALSE;
        }
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        let snap = h.ndk_telemetry.snapshot();
        let vals = [
            snap.decoded_frames as jlong,
            snap.latest_gop_id as jlong,
            snap.latest_frame_id as jlong,
            jlong::from(snap.first_frame_rendered),
            snap.active_width as jlong,
            snap.active_height as jlong,
            jlong::from(snap.fallback_triggered),
            snap.gop_start_ns,
        ];
        let write_len = if len >= 8 { 8 } else { 7 };
        if env
            .set_long_array_region(&out, 0, &vals[..write_len])
            .is_err()
        {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        }
        JNI_TRUE
    })
}

/// Enables or disables ultra-low-latency video playout (forces 0ms immediate `releaseOutputBuffer`
/// and tightens the NDK feeder queue to 2 frames).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSetVideoUltraLowLatency(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    enabled: jboolean,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        h.ndk_telemetry.set_ultra_low_latency(enabled != JNI_FALSE);
        JNI_TRUE
    })
}

/// Binds (or unbinds when `aaudio_handle <= 0`) a native AAudio sink handle directly to the
/// client's Rust media receive loop so desktop audio (`0x03` + `0x19`) decodes via pure-Rust
/// `rusty-opus` straight into the lock-free AAudio SPSC ring with zero JNI crossings.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeBindDirectAaudioSink(
    _env: JNIEnv,
    _cls: JClass,
    client_handle: jlong,
    aaudio_handle: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        attach_audio_direct_impl(client_handle, aaudio_handle)
    })
}

/// Atomically takes and resets inbound audio bytes handled directly by the bound Rust AAudio sink
/// so Kotlin's traffic monitor accounts for direct-sink audio without JNI per-packet callbacks.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeTakeInboundAudioBytes(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) -> jlong {
    jni_guard(0, || {
        let Some(h) = lookup_client_handle(handle) else {
            return 0;
        };
        h.inbound_audio_bytes.swap(0, Ordering::Relaxed) as jlong
    })
}

/// Returns a 12-element `LongArray` matching `ControlMessage::ClientMediaTelemetry` 1-to-1:
/// `[ndk_decoder_active, ultra_low_latency_active, feeder_queue_depth, playout_delay_ms_x10,
///   decode_time_us_p95, rendered_fps, aaudio_direct_bound, aaudio_exclusive, aaudio_ring_ms_x10,
///   aaudio_underruns, pointer_delta_dgram_sent, pointer_delta_stream_sent]`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeGetMediaTelemetrySnapshot(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) -> jlongArray {
    jni_guard(std::ptr::null_mut(), || {
        let Some(h) = lookup_client_handle(handle) else {
            return std::ptr::null_mut();
        };
        let ndk = h.ndk_telemetry.snapshot_at(now_monotonic_ns());
        let sink_opt = h
            .direct_audio
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned();
        let (aaudio_direct_bound, aaudio_snap) = match sink_opt {
            Some(sink) => (true, sink.telemetry_snapshot()),
            None => (false, Default::default()),
        };
        let (pd_dgram, pd_stream) = h.session.pointer_delta_transport_counts();
        let vals = [
            jlong::from(ndk.ndk_decoder_active),
            jlong::from(ndk.ultra_low_latency_active),
            jlong::from(ndk.feeder_queue_depth),
            jlong::from(ndk.playout_delay_ms_x10),
            jlong::from(ndk.decode_time_us_p95),
            jlong::from(ndk.rendered_fps),
            jlong::from(aaudio_direct_bound),
            jlong::from(aaudio_snap.is_exclusive),
            jlong::from(aaudio_snap.ring_ms_x10),
            jlong::from(aaudio_snap.underruns),
            jlong::from(pd_dgram),
            jlong::from(pd_stream),
        ];
        let Ok(arr) = env.new_long_array(vals.len() as i32) else {
            clear_jni_exception(&mut env);
            return std::ptr::null_mut();
        };
        if env.set_long_array_region(&arr, 0, &vals).is_err() {
            clear_jni_exception(&mut env);
            return std::ptr::null_mut();
        }
        arr.into_raw()
    })
}

/// Updates negotiated NDK decoder FPS and color space parameters (`color_range`: 0=auto, 1=full,
/// 2=limited; `color_standard`: 1=BT.709, 6=BT.2020; `color_transfer`: 3=SDR, 6=ST2084, 7=HLG).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSetNdkVideoConfig(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    target_fps: jint,
    color_range: jint,
    color_standard: jint,
    color_transfer: jint,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        let cfg = NdkVideoConfig::sanitized(
            target_fps.clamp(30, 120) as u8,
            color_range,
            color_standard,
            color_transfer,
        );
        *h.ndk_config.lock().unwrap_or_else(|e| e.into_inner()) = cfg;
        h.ndk_slot.set_config(cfg);
        JNI_TRUE
    })
}

/// Authorizes an incoming file transfer (`transfer_id`, `max_size_bytes <= 512 MiB`) before
/// `accept_file_stream` writes any bytes to disk.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeAuthorizeFileTransfer(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    transfer_id: jlong,
    max_size_bytes: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if max_size_bytes < 0 || (max_size_bytes as u64) > MAX_INCOMING_FILE_BYTES {
            return JNI_FALSE;
        }
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        let mut allowed = h
            .authorized_file_transfers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        allowed.insert(transfer_id as u64, max_size_bytes as u64);
        JNI_TRUE
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSetDownloadDir(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    dir_path: JString,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        let path_str = read_jstring_opt(&mut env, &dir_path);
        if path_str.is_empty() {
            return JNI_FALSE;
        }
        *h.download_dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(PathBuf::from(path_str));
        h.download_dir_notify.notify_waiters();
        JNI_TRUE
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSendFile(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    transfer_id: jlong,
    file_path: JString,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        let Some(rt_handle) = h.rt.handle() else {
            return JNI_FALSE;
        };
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

        let Ok(vm) = env.get_java_vm() else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        let local_cb = h.cb_ref.clone();
        let cb_ids = h.cb_ids;
        let barrier = h.barrier.clone();
        let sess = h.session.clone();
        let control_tx = h.control_tx.clone();
        rt_handle.spawn(async move {
            let start_msg = ControlMessage::FileProgress {
                transfer_id: xfer_id,
                bytes_done: 0,
                total_bytes,
                done: false,
                error: String::new(),
            };
            let _ = control_tx.send(start_msg).await;

            let final_msg = match sess
                .send_file_stream_with_progress(xfer_id, &path, |bytes_done, total| {
                    let progress_msg = ControlMessage::FileProgress {
                        transfer_id: xfer_id,
                        bytes_done,
                        total_bytes: total,
                        done: false,
                        error: String::new(),
                    };
                    let _ = control_tx.try_send(progress_msg.clone());
                    if let Ok(json) = serde_json::to_string(&progress_msg) {
                        emit_control(&vm, &local_cb, cb_ids, &barrier, &json);
                    }
                })
                .await
            {
                Ok((sent_bytes, _sha)) => ControlMessage::FileProgress {
                    transfer_id: xfer_id,
                    bytes_done: sent_bytes,
                    total_bytes: sent_bytes,
                    done: false, // 0x01 confirms staging. Only the receiver can confirm final save.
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
            let _ = control_tx.send(final_msg.clone()).await;
            if let Ok(json) = serde_json::to_string(&final_msg) {
                emit_control(&vm, &local_cb, cb_ids, &barrier, &json);
            }
        });
        JNI_TRUE
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSendControlJson(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    json_bytes: JByteArray,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        let Ok(raw) = env.convert_byte_array(json_bytes) else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        let Some(msg) = crate::parse_control_json(&raw) else {
            eprintln!(
                "[vela-ffi] nativeSendControlJson rejected invalid ControlMessage JSON: {}",
                crate::summarize_invalid_control_json_for_log(&raw)
            );
            return JNI_FALSE;
        };

        // Keep negotiated target_fps synchronized with RefreshRateControl automatically.
        if let ControlMessage::RefreshRateControl { target_hz } = &msg {
            let mut cfg = h.ndk_config.lock().unwrap_or_else(|e| e.into_inner());
            cfg.target_fps = (*target_hz).clamp(30, 120) as u8;
            let updated = *cfg;
            drop(cfg);
            h.ndk_slot.set_config(updated);
        } else if matches!(
            msg,
            ControlMessage::Input(_)
                | ControlMessage::PinchZoom { .. }
                | ControlMessage::SwitchSpace { .. }
        ) {
            h.ndk_telemetry.record_user_input_ns(now_monotonic_ns());
        }

        if h.control_tx.try_send(msg).is_ok() {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeAttachVideoSurface(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    surface: JObject,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if surface.is_null() {
            return JNI_FALSE;
        }
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        if h.barrier.is_stopped() {
            return JNI_FALSE;
        }
        let Ok(vm) = env.get_java_vm() else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        let initial_cfg = *h.ndk_config.lock().unwrap_or_else(|e| e.into_inner());
        let kf_tx = h.control_tx.clone();
        let cb_ref = h.cb_ref.clone();
        let cb_ids = h.cb_ids;
        let first_frame_barrier = h.barrier.clone();
        let callbacks = NdkCallbacks {
            on_needs_keyframe: Arc::new(move || {
                let _ = kf_tx.try_send(ControlMessage::RequestKeyframe);
            }),
            on_first_frame: Arc::new(move |w, h_px| {
                emit_ndk_first_frame(&vm, &cb_ref, cb_ids, &first_frame_barrier, w, h_px);
            }),
        };

        let env_raw = env.get_raw().cast();
        let surface_raw = surface.as_raw().cast();
        let telemetry = h.ndk_telemetry.clone();
        let attached = h.ndk_slot.attach_with(&h.barrier, || unsafe {
            NdkVideoDecoder::attach(env_raw, surface_raw, initial_cfg, telemetry, callbacks)
        });
        if attached { JNI_TRUE } else { JNI_FALSE }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeDetachVideoSurface(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    jni_guard((), || {
        let Some(h) = lookup_client_handle(handle) else {
            return;
        };
        h.ndk_slot.detach_and_join();
        h.ndk_telemetry.set_decoder_active(false);
    });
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
    jni_guard(JNI_FALSE, || {
        if !(0..=255).contains(&op) || FastInputOp::try_from(op as u8).is_err() {
            return JNI_FALSE;
        }
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        h.ndk_telemetry.record_user_input_ns(now_monotonic_ns());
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
        if h.fast_input_tx
            .send_or_enqueue(pkt, |p| h.session.try_send_fast_input_datagram(p))
        {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSendClientAudio(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    seq: jint,
    pts_us: jlong,
    sample_rate: jint,
    channels: jint,
    payload: JByteArray,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if payload.is_null() || sample_rate <= 0 || !(1..=8).contains(&channels) {
            return JNI_FALSE;
        }
        let Some(h) = lookup_client_handle(handle) else {
            return JNI_FALSE;
        };
        let Ok(bytes) = env.convert_byte_array(&payload) else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        if bytes.is_empty() || bytes.len() > MAX_AUDIO_FRAME_BYTES {
            return JNI_FALSE;
        }
        let hdr = AudioFrameHeader {
            seq: seq as u32,
            pts_us: pts_us.max(0) as u64,
            sample_rate: sample_rate as u32,
            channels: channels as u8,
            codec: AudioCodec::Opus,
        };
        if h.client_audio_tx
            .try_send((hdr, Bytes::from(bytes)))
            .is_ok()
        {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeVerifyManifestEd25519(
    mut env: JNIEnv,
    _cls: JClass,
    public_key: JByteArray,
    message: JByteArray,
    signature: JByteArray,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        if public_key.is_null() || message.is_null() || signature.is_null() {
            return JNI_FALSE;
        }
        let Ok(pk) = env.convert_byte_array(&public_key) else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        let Ok(msg) = env.convert_byte_array(&message) else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        let Ok(sig) = env.convert_byte_array(&signature) else {
            clear_jni_exception(&mut env);
            return JNI_FALSE;
        };
        if crate::verify_ed25519_flexible(&pk, &msg, &sig) {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeSanitizeFilename(
    mut env: JNIEnv,
    _cls: JClass,
    raw_name: JString,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        let raw = read_jstring_opt(&mut env, &raw_name);
        let clean = vela_domain::sanitize_filename(&raw);
        match env.new_string(clean) {
            Ok(s) => s.into_raw(),
            Err(_) => {
                clear_jni_exception(&mut env);
                std::ptr::null_mut()
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeDisconnect(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    jni_guard((), || {
        let Some(h) = remove_client_handle(handle) else {
            return;
        };
        // 1. Mark stopped BEFORE closing session or tearing down NDK so intentional disconnect
        //    suppresses spurious `onDisconnected` and late `onNdkFirstFrame` emissions.
        h.barrier.mark_stopped();
        // 1b. Detach any direct Rust AAudio pipeline reference immediately.
        *h.direct_audio.write().unwrap_or_else(|e| e.into_inner()) = None;
        h.ndk_telemetry.set_decoder_active(false);
        // 2. Close QUIC session so background receive/send loops wake and exit promptly.
        h.session.close();
        // 3. Serialize against concurrent surface attach/detach and synchronously join NDK
        //    feeder/drain threads BEFORE draining the callback barrier so an in-flight
        //    `onNdkFirstFrame` cannot stall shutdown.
        h.ndk_slot.detach_and_join();
        // 4. Wait deterministically for every sibling in-flight JNI callback to exit.
        h.barrier.drain();
        // 5. Shut down the Tokio runtime cleanly.
        h.rt.shutdown();
        drop(h);
    });
}

fn emit_connected(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    addr: &str,
    fp: &str,
) {
    emit_gated_jni(vm, barrier, |env| {
        match (env.new_string(addr), env.new_string(fp)) {
            (Ok(ja), Ok(jfp)) => {
                call_void_cached(
                    env,
                    cb,
                    ids.on_connected,
                    "onConnected",
                    "(Ljava/lang/String;Ljava/lang/String;)V",
                    &[JValue::Object(&ja), JValue::Object(&jfp)],
                );
            }
            _ => clear_jni_exception(env),
        }
    });
}

fn emit_disconnected(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    reason: &str,
) {
    emit_gated_jni(vm, barrier, |env| match env.new_string(reason) {
        Ok(jr) => {
            call_void_cached(
                env,
                cb,
                ids.on_disconnected,
                "onDisconnected",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jr)],
            );
        }
        Err(_) => clear_jni_exception(env),
    });
}

fn emit_error(vm: &jni::JavaVM, cb: &GlobalRef, ids: NativeCallbackIds, err: &str) {
    with_jni_local_frame(vm, |env| match env.new_string(err) {
        Ok(je) => {
            call_void_cached(
                env,
                cb,
                ids.on_error,
                "onError",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&je)],
            );
        }
        Err(_) => clear_jni_exception(env),
    });
}

fn emit_control(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    json: &str,
) {
    emit_gated_jni(vm, barrier, |env| match env.new_string(json) {
        Ok(jj) => {
            call_void_cached(
                env,
                cb,
                ids.on_control_json,
                "onControlJson",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jj)],
            );
        }
        Err(_) => clear_jni_exception(env),
    });
}

fn emit_ndk_first_frame(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    width: u32,
    height: u32,
) {
    let Some(mid) = ids.on_ndk_first_frame else {
        return;
    };
    emit_gated_jni(vm, barrier, |env| {
        call_void_cached(
            env,
            cb,
            Some(mid),
            "onNdkFirstFrame",
            "(II)V",
            &[JValue::Int(width as i32), JValue::Int(height as i32)],
        );
    });
}

fn emit_video(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    h: vela_protocol::VideoFrameHeader,
    payload: &[u8],
) {
    emit_gated_jni(vm, barrier, |env| {
        match env.byte_array_from_slice(payload) {
            Ok(arr) => {
                call_void_cached(
                    env,
                    cb,
                    ids.on_video_frame,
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
            Err(_) => clear_jni_exception(env),
        }
    });
}

fn emit_still(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    h: vela_protocol::StillFrameHeader,
    payload: &[u8],
) {
    emit_gated_jni(vm, barrier, |env| {
        match env.byte_array_from_slice(payload) {
            Ok(arr) => {
                call_void_cached(
                    env,
                    cb,
                    ids.on_still_frame,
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
            Err(_) => clear_jni_exception(env),
        }
    });
}

fn emit_audio(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    h: vela_protocol::AudioFrameHeader,
    payload: &[u8],
) {
    emit_gated_jni(vm, barrier, |env| {
        match env.byte_array_from_slice(payload) {
            Ok(arr) => {
                call_void_cached(
                    env,
                    cb,
                    ids.on_audio_frame,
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
            }
            Err(_) => clear_jni_exception(env),
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_file_received(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    transfer_id: u64,
    path: &str,
    size_bytes: u64,
    sha256_hex: &str,
) {
    emit_gated_jni(vm, barrier, |env| {
        match (env.new_string(path), env.new_string(sha256_hex)) {
            (Ok(jpath), Ok(jsha)) => {
                call_void_cached(
                    env,
                    cb,
                    ids.on_file_received,
                    "onFileReceived",
                    "(JLjava/lang/String;JLjava/lang/String;)V",
                    &[
                        JValue::Long(transfer_id as i64),
                        JValue::Object(&jpath),
                        JValue::Long(size_bytes as i64),
                        JValue::Object(&jsha),
                    ],
                );
            }
            _ => clear_jni_exception(env),
        }
    });
}

fn emit_cursor_update(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    hdr: CursorUpdateHeader,
    png: &[u8],
) {
    emit_gated_jni(vm, barrier, |env| {
        let png_obj = if png.is_empty() {
            JObject::null()
        } else {
            match env.byte_array_from_slice(png) {
                Ok(arr) => JObject::from(arr),
                Err(_) => {
                    clear_jni_exception(env);
                    return;
                }
            }
        };
        call_void_cached(
            env,
            cb,
            ids.on_cursor_update,
            "onCursorUpdate",
            "(ZZIIIIFFJI[B)V",
            &[
                JValue::Bool(if hdr.visible { JNI_TRUE } else { JNI_FALSE }),
                JValue::Bool(if hdr.in_bounds || hdr.visible {
                    JNI_TRUE
                } else {
                    JNI_FALSE
                }),
                JValue::Int(hdr.hot_x as i32),
                JValue::Int(hdr.hot_y as i32),
                JValue::Int(hdr.width as i32),
                JValue::Int(hdr.height as i32),
                JValue::Float(hdr.x_norm),
                JValue::Float(hdr.y_norm),
                JValue::Long(hdr.shape_hash as i64),
                JValue::Int(hdr.input_echo_seq as i32),
                JValue::Object(&png_obj),
            ],
        );
    });
}

fn emit_binary_asset(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: NativeCallbackIds,
    barrier: &CallbackBarrier,
    hdr: AssetFrameHeader,
    payload: &[u8],
) {
    let Some(mid) = ids.on_binary_asset else {
        return;
    };
    emit_gated_jni(vm, barrier, |env| {
        match env.byte_array_from_slice(payload) {
            Ok(arr) => {
                call_void_cached(
                    env,
                    cb,
                    Some(mid),
                    "onBinaryAsset",
                    "(IJI[B)V",
                    &[
                        JValue::Int(hdr.asset_kind as i32),
                        JValue::Long(hdr.asset_id as i64),
                        JValue::Int(hdr.flags as i32),
                        JValue::Object(&arr),
                    ],
                );
            }
            Err(_) => clear_jni_exception(env),
        }
    });
}

// MARK: - Apple RFB 3.8/3.889 Lock-Screen Unlock & Screen Sharing Fallback JNI

struct AndroidRfbHandle {
    rt: SafeRuntime,
    client: vela_rfb::RfbClientHandle,
    barrier: Arc<CallbackBarrier>,
}

static RFB_HANDLES: LazyLock<HandleTable<AndroidRfbHandle>> = LazyLock::new(HandleTable::new);

fn register_rfb_handle(h: Arc<AndroidRfbHandle>) -> jlong {
    RFB_HANDLES.insert_jlong(h)
}

fn lookup_rfb_handle(handle: jlong) -> Option<Arc<AndroidRfbHandle>> {
    RFB_HANDLES.get_jlong(handle)
}

fn remove_rfb_handle(handle: jlong) -> Option<Arc<AndroidRfbHandle>> {
    RFB_HANDLES.remove_jlong(handle)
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
    jni_guard(0, || {
        if callback_obj.is_null() {
            return 0;
        }
        let Ok(vm) = env.get_java_vm() else {
            clear_jni_exception(&mut env);
            return 0;
        };
        let cb_ids = RfbCallbackIds::resolve(&mut env, &callback_obj);
        let Ok(cb_ref) = env.new_global_ref(callback_obj) else {
            clear_jni_exception(&mut env);
            return 0;
        };

        let user_str = read_jstring_opt(&mut env, &username);
        let pass_str = read_jstring_opt(&mut env, &password);

        let mut candidates = Vec::new();
        if !endpoints_arr.is_null() {
            let len = env.get_array_length(&endpoints_arr).unwrap_or_else(|_| {
                clear_jni_exception(&mut env);
                0
            });
            for i in 0..len {
                match env.get_object_array_element(&endpoints_arr, i) {
                    Ok(obj) if !obj.is_null() => {
                        let jstr = JString::from(obj);
                        let s = read_jstring_opt(&mut env, &jstr);
                        if let Ok(addr) = s.parse::<SocketAddr>() {
                            candidates.push(addr);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => clear_jni_exception(&mut env),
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

        let Ok(cb_vm) = env.get_java_vm() else {
            clear_jni_exception(&mut env);
            rt.shutdown_background();
            return 0;
        };
        let cb_clone = cb_ref.clone();
        let barrier = Arc::new(CallbackBarrier::new());
        let cb_barrier = barrier.clone();
        let auto_unlock = auto_type_unlock != JNI_FALSE;

        let res = rt.block_on(async move {
            vela_rfb::connect_and_run(
                candidates,
                user_str,
                pass_str,
                auto_unlock,
                Duration::from_secs(10),
                move |ev| match ev {
                    vela_rfb::RfbEvent::Connected {
                        width,
                        height,
                        server_name,
                    } => emit_rfb_connected(
                        &cb_vm,
                        &cb_clone,
                        cb_ids,
                        &cb_barrier,
                        width,
                        height,
                        &server_name,
                    ),
                    vela_rfb::RfbEvent::Frame {
                        width,
                        height,
                        rgba,
                    } => {
                        emit_rfb_frame(&cb_vm, &cb_clone, cb_ids, &cb_barrier, width, height, &rgba)
                    }
                    vela_rfb::RfbEvent::Error(msg) => {
                        emit_rfb_error(&cb_vm, &cb_clone, cb_ids, &cb_barrier, &msg)
                    }
                    vela_rfb::RfbEvent::Disconnected(msg) => {
                        emit_rfb_disconnected(&cb_vm, &cb_clone, cb_ids, &cb_barrier, &msg)
                    }
                },
            )
            .await
        });

        match res {
            Ok(client) => register_rfb_handle(Arc::new(AndroidRfbHandle {
                rt: SafeRuntime::new(rt),
                client,
                barrier,
            })),
            Err(e) => {
                emit_rfb_error(&vm, &cb_ref, cb_ids, &barrier, &e.to_string());
                barrier.mark_stopped();
                barrier.drain();
                rt.shutdown_background();
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbTypePasswordUnlock(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    password: JString,
) {
    jni_guard((), || {
        let Some(h) = lookup_rfb_handle(handle) else {
            return;
        };
        let pass_str = read_jstring_opt(&mut env, &password);
        if pass_str.is_empty() {
            return;
        }
        h.client.type_unlock_password(pass_str);
    });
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
    jni_guard((), || {
        let Some(h) = lookup_rfb_handle(handle) else {
            return;
        };
        h.client
            .send_pointer(x_norm, y_norm, (button_mask & 0xFF) as u8);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbSendKey(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    keysym: jni::sys::jint,
    down: jboolean,
) {
    jni_guard((), || {
        let Some(h) = lookup_rfb_handle(handle) else {
            return;
        };
        h.client.send_key(keysym as u32, down != JNI_FALSE);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbSetPaused(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    paused: jboolean,
) {
    jni_guard((), || {
        let Some(h) = lookup_rfb_handle(handle) else {
            return;
        };
        h.client.set_paused(paused != JNI_FALSE);
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaRfbClient_nativeRfbDisconnect(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    jni_guard((), || {
        let Some(h) = remove_rfb_handle(handle) else {
            return;
        };
        // Mark stopped BEFORE closing client so intentional disconnect suppresses spurious
        // `onRfbDisconnected` and deterministically drains all in-flight RFB callbacks.
        h.barrier.mark_stopped();
        h.client.close();
        h.barrier.drain();
        h.rt.shutdown();
        drop(h);
    });
}

fn emit_rfb_connected(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: RfbCallbackIds,
    barrier: &CallbackBarrier,
    width: u16,
    height: u16,
    name: &str,
) {
    emit_gated_jni(vm, barrier, |env| match env.new_string(name) {
        Ok(jn) => {
            call_void_cached(
                env,
                cb,
                ids.on_connected,
                "onRfbConnected",
                "(IILjava/lang/String;)V",
                &[
                    JValue::Int(width as i32),
                    JValue::Int(height as i32),
                    JValue::Object(&jn),
                ],
            );
        }
        Err(_) => clear_jni_exception(env),
    });
}

fn emit_rfb_frame(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: RfbCallbackIds,
    barrier: &CallbackBarrier,
    width: u16,
    height: u16,
    rgba: &[u8],
) {
    emit_gated_jni(vm, barrier, |env| match env.byte_array_from_slice(rgba) {
        Ok(arr) => {
            call_void_cached(
                env,
                cb,
                ids.on_frame,
                "onRfbFrame",
                "(II[B)V",
                &[
                    JValue::Int(width as i32),
                    JValue::Int(height as i32),
                    JValue::Object(&arr),
                ],
            );
        }
        Err(_) => clear_jni_exception(env),
    });
}

fn emit_rfb_error(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: RfbCallbackIds,
    barrier: &CallbackBarrier,
    msg: &str,
) {
    emit_gated_jni(vm, barrier, |env| match env.new_string(msg) {
        Ok(jm) => {
            call_void_cached(
                env,
                cb,
                ids.on_error,
                "onRfbError",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jm)],
            );
        }
        Err(_) => clear_jni_exception(env),
    });
}

fn emit_rfb_disconnected(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    ids: RfbCallbackIds,
    barrier: &CallbackBarrier,
    reason: &str,
) {
    emit_gated_jni(vm, barrier, |env| match env.new_string(reason) {
        Ok(jr) => {
            call_void_cached(
                env,
                cb,
                ids.on_disconnected,
                "onRfbDisconnected",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jr)],
            );
        }
        Err(_) => clear_jni_exception(env),
    });
}

// ============================================================================
// Native Android AAudio Low-Latency PCM16 Sink (`app.vela.android.audio.VelaNativeAudio`)
// ============================================================================

static AAUDIO_HANDLES: LazyLock<HandleTable<AaudioPcmSink>> = LazyLock::new(HandleTable::new);

fn register_aaudio_handle(sink: Arc<AaudioPcmSink>) -> jlong {
    AAUDIO_HANDLES.insert_jlong(sink)
}

fn lookup_aaudio_handle(handle: jlong) -> Option<Arc<AaudioPcmSink>> {
    AAUDIO_HANDLES.get_jlong(handle)
}

fn remove_aaudio_handle(handle: jlong) -> Option<Arc<AaudioPcmSink>> {
    AAUDIO_HANDLES.remove_jlong(handle)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeOpen(
    _env: JNIEnv,
    _cls: JClass,
    sample_rate: jint,
    channels: jint,
) -> jlong {
    jni_guard(0, || {
        let Some(sink) = AaudioPcmSink::open(sample_rate, channels) else {
            return 0;
        };
        register_aaudio_handle(Arc::new(sink))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeOpenEx(
    _env: JNIEnv,
    _cls: JClass,
    sample_rate: jint,
    channels: jint,
    allow_exclusive: jboolean,
) -> jlong {
    jni_guard(0, || {
        let Some(sink) =
            AaudioPcmSink::open_with_options(sample_rate, channels, allow_exclusive != JNI_FALSE)
        else {
            return 0;
        };
        register_aaudio_handle(Arc::new(sink))
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeWritePcm16(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    pcm: JShortArray,
    count: jint,
) -> jint {
    jni_guard(-1, || {
        let Some(sink) = lookup_aaudio_handle(handle) else {
            return -1;
        };
        if count <= 0 || pcm.is_null() {
            return 0;
        }
        let Ok(arr_len) = env.get_array_length(&pcm) else {
            clear_jni_exception(&mut env);
            return -1;
        };
        let to_copy = (count as usize)
            .min(arr_len.max(0) as usize)
            .min(PCM16_RING_CAPACITY);
        if to_copy == 0 {
            return 0;
        }
        // Stack fast-path covers standard 20ms stereo frames (1,920 samples) with ZERO heap allocs.
        if to_copy <= 2048 {
            let mut stack_buf = [0i16; 2048];
            if env
                .get_short_array_region(&pcm, 0, &mut stack_buf[..to_copy])
                .is_err()
            {
                clear_jni_exception(&mut env);
                return -1;
            }
            return sink.write_pcm16(&stack_buf[..to_copy]);
        }
        let mut heap_buf = vec![0i16; to_copy];
        if env
            .get_short_array_region(&pcm, 0, &mut heap_buf[..to_copy])
            .is_err()
        {
            clear_jni_exception(&mut env);
            return -1;
        }
        sink.write_pcm16(&heap_buf[..to_copy])
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeAaudioWriteOpus(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    opus_bytes: JByteArray,
    sample_rate: jint,
    channels: jint,
) -> jint {
    jni_guard(-1, || {
        let Some(sink) = lookup_aaudio_handle(handle) else {
            return -1;
        };
        if opus_bytes.is_null() {
            return sink.write_opus(None, sample_rate, channels);
        }
        let Ok(arr_len) = env.get_array_length(&opus_bytes) else {
            clear_jni_exception(&mut env);
            return -2;
        };
        if arr_len <= 0 {
            return sink.write_opus(None, sample_rate, channels);
        }
        let len = arr_len as usize;
        // Stack fast-path covers standard 20ms Opus packets (typically 80..640B; RFC 6716 max 1275B).
        if len <= 2_048 {
            let mut stack_buf = [0i8; 2_048];
            if env
                .get_byte_array_region(&opus_bytes, 0, &mut stack_buf[..len])
                .is_err()
            {
                clear_jni_exception(&mut env);
                return -2;
            }
            let bytes = unsafe { std::slice::from_raw_parts(stack_buf.as_ptr().cast::<u8>(), len) };
            return sink.write_opus(Some(bytes), sample_rate, channels);
        }
        let Ok(bytes) = env.convert_byte_array(&opus_bytes) else {
            clear_jni_exception(&mut env);
            return -2;
        };
        sink.write_opus(Some(&bytes), sample_rate, channels)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeSetMuted(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    muted: jboolean,
) {
    jni_guard((), || {
        if let Some(sink) = lookup_aaudio_handle(handle) {
            sink.set_muted(muted != JNI_FALSE);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeFlush(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    jni_guard((), || {
        if let Some(sink) = lookup_aaudio_handle(handle) {
            sink.flush();
        }
    });
}

/// Returns a 6-element `LongArray` of live AAudio hardware/ring telemetry:
/// `[performance_mode, sharing_mode, frames_per_burst, ring_ms_x10, underruns, is_exclusive]`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeGetTelemetry(
    mut env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) -> jlongArray {
    jni_guard(std::ptr::null_mut(), || {
        let Some(sink) = lookup_aaudio_handle(handle) else {
            return std::ptr::null_mut();
        };
        let snap = sink.telemetry_snapshot();
        let vals = [
            jlong::from(snap.performance_mode),
            jlong::from(snap.sharing_mode),
            jlong::from(snap.frames_per_burst),
            jlong::from(snap.ring_ms_x10),
            jlong::from(snap.underruns),
            jlong::from(snap.is_exclusive),
        ];
        let Ok(arr) = env.new_long_array(vals.len() as i32) else {
            clear_jni_exception(&mut env);
            return std::ptr::null_mut();
        };
        if env.set_long_array_region(&arr, 0, &vals).is_err() {
            clear_jni_exception(&mut env);
            return std::ptr::null_mut();
        }
        arr.into_raw()
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeClose(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    jni_guard((), || {
        if let Some(sink) = remove_aaudio_handle(handle) {
            sink.close();
            drop(sink);
        }
    });
}

fn attach_audio_direct_impl(client_handle: jlong, aaudio_handle: jlong) -> jboolean {
    let Some(client) = lookup_client_handle(client_handle) else {
        return JNI_FALSE;
    };
    if aaudio_handle <= 0 {
        *client
            .direct_audio
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        return JNI_TRUE;
    }
    let Some(sink) = lookup_aaudio_handle(aaudio_handle) else {
        return JNI_FALSE;
    };
    if sink.is_disconnected_or_stopped() {
        return JNI_FALSE;
    }
    // Defense-in-depth: a direct-bound AAudio sink bypasses Kotlin `VelaAudioPlayer::ensurePlaying()`,
    // so explicitly clear any prior `pauseAndFlush()` mute flag before binding to prevent permanent silence.
    sink.shared_state().set_muted(false);
    *client
        .direct_audio
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some(sink);
    JNI_TRUE
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_audio_VelaNativeAudio_nativeAttachAudioDirect(
    _env: JNIEnv,
    _cls: JClass,
    client_handle: jlong,
    aaudio_handle: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        attach_audio_direct_impl(client_handle, aaudio_handle)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeAttachAudioDirect(
    _env: JNIEnv,
    _cls: JClass,
    client_handle: jlong,
    aaudio_handle: jlong,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        attach_audio_direct_impl(client_handle, aaudio_handle)
    })
}

// ============================================================================
// Shared `vela-domain::updater` JNI Bindings (`app.vela.android.update.VelaUpdateChecker`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_update_VelaUpdateChecker_nativePlanFeedUrls(
    mut env: JNIEnv,
    _cls: JClass,
    channel: JString,
    platform: JString,
    mirror_prefixes_json: JString,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        let ch = read_jstring_opt(&mut env, &channel);
        let plat = read_jstring_opt(&mut env, &platform);
        let mirrors_raw = read_jstring_opt(&mut env, &mirror_prefixes_json);
        let mirrors = (!mirrors_raw.trim().is_empty()).then_some(mirrors_raw.as_str());
        let Ok(urls) = vela_domain::plan_feed_urls(&ch, &plat, mirrors) else {
            return std::ptr::null_mut();
        };
        let Ok(json) = serde_json::to_string(&urls) else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => {
                clear_jni_exception(&mut env);
                std::ptr::null_mut()
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_update_VelaUpdateChecker_nativeValidateDownloadUrl(
    mut env: JNIEnv,
    _cls: JClass,
    url: JString,
    allowed_mirrors_json: JString,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let url_str = read_jstring_opt(&mut env, &url);
        let mirrors_raw = read_jstring_opt(&mut env, &allowed_mirrors_json);
        let mirrors = (!mirrors_raw.trim().is_empty()).then_some(mirrors_raw.as_str());
        if vela_domain::validate_download_url(&url_str, mirrors).is_ok() {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_update_VelaUpdateChecker_nativeVerifyManifest(
    mut env: JNIEnv,
    _cls: JClass,
    manifest_json: JString,
    signature_b64: JString,
    expected_channel: JString,
    expected_platform: JString,
) -> jstring {
    jni_guard(std::ptr::null_mut(), || {
        let manifest = read_jstring_opt(&mut env, &manifest_json);
        let sig = read_jstring_opt(&mut env, &signature_b64);
        let ch = read_jstring_opt(&mut env, &expected_channel);
        let plat = read_jstring_opt(&mut env, &expected_platform);
        let Ok(normalized) = vela_domain::parse_and_verify_manifest(&manifest, &sig, &ch, &plat)
        else {
            return std::ptr::null_mut();
        };
        match env.new_string(normalized) {
            Ok(s) => s.into_raw(),
            Err(_) => {
                clear_jni_exception(&mut env);
                std::ptr::null_mut()
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_update_VelaUpdateChecker_nativeWatchdogNew(
    _env: JNIEnv,
    _cls: JClass,
    min_bytes_per_sec: jlong,
    grace_ms: jlong,
    stall_window_ms: jlong,
) -> jlong {
    jni_guard(0, || {
        crate::updater_ffi::watchdog_new_jlong(
            min_bytes_per_sec.max(0) as u64,
            grace_ms.max(0) as u64,
            stall_window_ms.max(0) as u64,
        )
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_update_VelaUpdateChecker_nativeWatchdogStep(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
    now_ms: jlong,
    total_bytes: jlong,
) -> jint {
    jni_guard(crate::updater_ffi::VELA_WATCHDOG_CONTINUE, || {
        crate::updater_ffi::watchdog_step_jlong(
            handle,
            now_ms.max(0) as u64,
            total_bytes.max(0) as u64,
        )
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_update_VelaUpdateChecker_nativeWatchdogFree(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    jni_guard((), || {
        crate::updater_ffi::watchdog_free_jlong(handle);
    });
}
