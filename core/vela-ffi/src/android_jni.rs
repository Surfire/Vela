//! Android JNI exports for `app.vela.android.transport.VelaNativeClient`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use jni::JNIEnv;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JObjectArray, JString, JValue};
use jni::sys::{jboolean, jlong, JNI_FALSE, JNI_TRUE};
use tokio::runtime::Runtime;
use vela_protocol::ControlMessage;
use vela_transport::{ReceivedMedia, VelaSession, connect_race};

struct AndroidClientHandle {
    rt: Runtime,
    session: Arc<VelaSession>,
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeConnect(
    mut env: JNIEnv,
    _cls: JClass,
    endpoints_arr: JObjectArray,
    pinned_fp: JString,
    callback_obj: JObject,
) -> jlong {
    let Ok(vm) = env.get_java_vm() else {
        return 0;
    };
    let Ok(cb_ref) = env.new_global_ref(callback_obj) else {
        return 0;
    };

    let fp_str: String = env
        .get_string(&pinned_fp)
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
        .thread_name("vela-android-quic")
        .build()
    else {
        return 0;
    };

    let pin_opt = if fp_str.is_empty() {
        None
    } else {
        Some(fp_str.as_str())
    };

    let connect_res = rt.block_on(async {
        connect_race(&candidates, pin_opt, Duration::from_secs(5)).await
    });

    let (session, connected_addr, observed_fp) = match connect_res {
        Ok(ok) => ok,
        Err(e) => {
            emit_error(&vm, &cb_ref, &e.to_string());
            return 0;
        }
    };

    let session = Arc::new(session);
    emit_connected(&vm, &cb_ref, &connected_addr.to_string(), &observed_fp);

    // Spawn control receive loop
    let ctrl_sess = session.clone();
    let ctrl_vm = env.get_java_vm().unwrap();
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

    // Spawn media receive loop (Video Stream-per-Frame + Still WebP overlays)
    let media_sess = session.clone();
    let media_vm = env.get_java_vm().unwrap();
    let media_cb = cb_ref;
    rt.spawn(async move {
        loop {
            match media_sess.recv_media().await {
                Ok(ReceivedMedia::Video { header, payload }) => {
                    emit_video(&media_vm, &media_cb, header, &payload);
                }
                Ok(ReceivedMedia::Still { header, payload }) => {
                    emit_still(&media_vm, &media_cb, header, &payload);
                }
                Err(_) => break,
            }
        }
    });

    Box::into_raw(Box::new(AndroidClientHandle { rt, session })) as jlong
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
pub extern "system" fn Java_app_vela_android_transport_VelaNativeClient_nativeDisconnect(
    _env: JNIEnv,
    _cls: JClass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    let h = unsafe { Box::from_raw(handle as *mut AndroidClientHandle) };
    h.session.close();
    drop(h);
}

fn emit_connected(vm: &jni::JavaVM, cb: &GlobalRef, addr: &str, fp: &str) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let (Ok(ja), Ok(jfp)) = (env.new_string(addr), env.new_string(fp)) {
            let _ = env.call_method(
                cb.as_obj(),
                "onConnected",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&ja), JValue::Object(&jfp)],
            );
        }
    }
}

fn emit_disconnected(vm: &jni::JavaVM, cb: &GlobalRef, reason: &str) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(jr) = env.new_string(reason) {
            let _ = env.call_method(
                cb.as_obj(),
                "onDisconnected",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jr)],
            );
        }
    }
}

fn emit_error(vm: &jni::JavaVM, cb: &GlobalRef, err: &str) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(je) = env.new_string(err) {
            let _ = env.call_method(
                cb.as_obj(),
                "onError",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&je)],
            );
        }
    }
}

fn emit_control(vm: &jni::JavaVM, cb: &GlobalRef, json: &str) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(jj) = env.new_string(json) {
            let _ = env.call_method(
                cb.as_obj(),
                "onControlJson",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jj)],
            );
        }
    }
}

fn emit_video(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    h: vela_protocol::VideoFrameHeader,
    payload: &[u8],
) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(arr) = env.byte_array_from_slice(payload) {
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
}

fn emit_still(
    vm: &jni::JavaVM,
    cb: &GlobalRef,
    h: vela_protocol::StillFrameHeader,
    payload: &[u8],
) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(arr) = env.byte_array_from_slice(payload) {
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
}
