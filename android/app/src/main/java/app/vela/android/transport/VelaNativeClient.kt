package app.vela.android.transport

import org.json.JSONObject

interface VelaNativeCallback {
    fun onConnected(remoteAddr: String, fingerprintHex: String)
    fun onDisconnected(reason: String)
    fun onError(error: String)
    fun onControlJson(json: String)
    fun onVideoFrame(
        gopId: Int,
        frameId: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
        codec: Int,
        flags: Int,
        payload: ByteArray
    )
    fun onStillFrame(
        gopId: Int,
        frameId: Int,
        width: Int,
        height: Int,
        format: Int,
        payload: ByteArray
    )
    fun onAudioFrame(
        seq: Int,
        ptsUs: Long,
        sampleRate: Int,
        channels: Int,
        codec: Int,
        payload: ByteArray
    ) {}
}

/**
 * JNI bridge to shared Rust `libvela_ffi.so` (QUIC Stream-per-Frame, 1120B MTU,
 * TLS 1.3 SHA-256 pinning, Happy Eyeballs LAN/Tailscale concurrent connect).
 */
class VelaNativeClient {
    @Volatile
    private var handle: Long = 0L

    fun connect(endpoints: List<String>, pinnedFingerprint: String, callback: VelaNativeCallback): Boolean {
        disconnect()
        var pendingConnected: Pair<String, String>? = null
        val wrapped = object : VelaNativeCallback {
            override fun onConnected(remoteAddr: String, fingerprintHex: String) {
                // Defer delivery until `handle` is assigned below so `sendHello()` inside
                // `onConnected` can never race with `handle == 0L` and get silently dropped.
                pendingConnected = remoteAddr to fingerprintHex
            }
            override fun onDisconnected(reason: String) = callback.onDisconnected(reason)
            override fun onError(error: String) = callback.onError(error)
            override fun onControlJson(json: String) = callback.onControlJson(json)
            override fun onVideoFrame(
                gopId: Int,
                frameId: Int,
                ptsUs: Long,
                width: Int,
                height: Int,
                codec: Int,
                flags: Int,
                payload: ByteArray
            ) = callback.onVideoFrame(gopId, frameId, ptsUs, width, height, codec, flags, payload)
            override fun onStillFrame(
                gopId: Int,
                frameId: Int,
                width: Int,
                height: Int,
                format: Int,
                payload: ByteArray
            ) = callback.onStillFrame(gopId, frameId, width, height, format, payload)
            override fun onAudioFrame(
                seq: Int,
                ptsUs: Long,
                sampleRate: Int,
                channels: Int,
                codec: Int,
                payload: ByteArray
            ) = callback.onAudioFrame(seq, ptsUs, sampleRate, channels, codec, payload)
        }
        val h = nativeConnect(endpoints.toTypedArray(), pinnedFingerprint, wrapped)
        handle = h
        if (h != 0L) {
            pendingConnected?.let { (addr, fp) -> callback.onConnected(addr, fp) }
        }
        return h != 0L
    }

    fun sendControlJson(json: String): Boolean {
        val h = handle
        if (h == 0L) return false
        return nativeSendControlJson(h, json.toByteArray(Charsets.UTF_8))
    }

    fun disconnect() {
        val h = handle
        handle = 0L
        if (h != 0L) {
            nativeDisconnect(h)
        }
    }

    fun sendHello(
        clientName: String,
        width: Int,
        height: Int,
        scale: Int,
        portrait: Boolean,
        hevc: Boolean = true
    ): Boolean {
        val body = JSONObject().apply {
            put("protocol_version", 1)
            put("client_name", clientName)
            put("width", width)
            put("height", height)
            put("scale", scale)
            put("orientation", if (portrait) "Portrait" else "Landscape")
            put("prefer_codec", if (hevc) "Hevc" else "H264")
        }
        return sendControlJson(JSONObject().put("Hello", body).toString())
    }

    fun sendOrientation(portrait: Boolean, width: Int, height: Int, scale: Int) {
        val body = JSONObject().apply {
            put("orientation", if (portrait) "Portrait" else "Landscape")
            put("width", width)
            put("height", height)
            put("scale", scale)
        }
        sendControlJson(JSONObject().put("SetOrientation", body).toString())
    }

    fun sendPointerMove(xNorm: Float, yNorm: Float) {
        val ev = JSONObject().put(
            "PointerMove",
            JSONObject().put("x_norm", xNorm.toDouble()).put("y_norm", yNorm.toDouble())
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendPointerDelta(dx: Float, dy: Float) {
        val ev = JSONObject().put(
            "PointerDelta",
            JSONObject().put("dx", dx.toDouble()).put("dy", dy.toDouble())
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendPointerButton(
        xNorm: Float,
        yNorm: Float,
        button: String,
        down: Boolean,
        useCurrentPos: Boolean
    ) {
        val ev = JSONObject().put(
            "PointerButton",
            JSONObject()
                .put("x_norm", xNorm.toDouble())
                .put("y_norm", yNorm.toDouble())
                .put("button", button)
                .put("down", down)
                .put("use_current_pos", useCurrentPos)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        val ev = JSONObject().put(
            "Scroll",
            JSONObject()
                .put("x_norm", xNorm.toDouble())
                .put("y_norm", yNorm.toDouble())
                .put("dx", dx.toDouble())
                .put("dy", dy.toDouble())
                .put("phase", phase)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendKey(macKeycode: Int, modifiers: Int, down: Boolean) {
        val ev = JSONObject().put(
            "Key",
            JSONObject()
                .put("mac_keycode", macKeycode)
                .put("modifiers", modifiers)
                .put("down", down)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendKeyTap(macKeycode: Int, modifiers: Int = 0) {
        sendKey(macKeycode, modifiers, true)
        sendKey(macKeycode, modifiers, false)
    }

    fun sendTextCommit(text: String, bracketedPasteIfMultiline: Boolean = true) {
        if (text.isEmpty()) return
        val ev = JSONObject().put(
            "TextCommit",
            JSONObject()
                .put("text", text)
                .put("bracketed_paste_if_multiline", bracketedPasteIfMultiline)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendSemanticTap(xNorm: Float, yNorm: Float) {
        val ev = JSONObject().put(
            "SemanticTap",
            JSONObject().put("x_norm", xNorm.toDouble()).put("y_norm", yNorm.toDouble())
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun sendConfirmFocusBorrow(xNorm: Float, yNorm: Float, button: String = "Left") {
        val ev = JSONObject().put(
            "ConfirmFocusBorrow",
            JSONObject()
                .put("x_norm", xNorm.toDouble())
                .put("y_norm", yNorm.toDouble())
                .put("button", button)
        )
        sendControlJson(JSONObject().put("Input", ev).toString())
    }

    fun requestWindows() = sendControlJson("\"WindowListRequest\"")

    fun requestWindowThumbnails(maxWidth: Int = 360, maxHeight: Int = 260) =
        sendControlJson(
            JSONObject().put(
                "WindowThumbnailsRequest",
                JSONObject()
                    .put("max_width", maxWidth)
                    .put("max_height", maxHeight)
            ).toString()
        )

    fun pullWindow(windowId: Int) =
        sendControlJson(JSONObject().put("PullWindow", JSONObject().put("window_id", windowId)).toString())

    fun returnWindow(windowId: Int) =
        sendControlJson(JSONObject().put("ReturnWindow", JSONObject().put("window_id", windowId)).toString())

    fun returnAllWindows() = sendControlJson("\"ReturnAllWindows\"")

    fun focusWindow(windowId: Int) =
        sendControlJson(JSONObject().put("FocusWindow", JSONObject().put("window_id", windowId)).toString())

    fun inspectAx(xNorm: Float, yNorm: Float) =
        sendControlJson(
            JSONObject().put(
                "AxInspectRequest",
                JSONObject().put("x_norm", xNorm.toDouble()).put("y_norm", yNorm.toDouble())
            ).toString()
        )

    fun requestKeyframe() = sendControlJson("\"RequestKeyframe\"")

    fun sendSwitchSpace(direction: Int) =
        sendControlJson(
            JSONObject().put(
                "SwitchSpace",
                JSONObject().put("direction", direction)
            ).toString()
        )

    fun sendPinchZoom(scaleDelta: Float, xNorm: Float, yNorm: Float) =
        sendControlJson(
            JSONObject().put(
                "PinchZoom",
                JSONObject()
                    .put("scale_delta", scaleDelta.toDouble())
                    .put("x_norm", xNorm.toDouble())
                    .put("y_norm", yNorm.toDouble())
            ).toString()
        )

    fun sendAudioControl(enabled: Boolean) =
        sendControlJson(
            JSONObject().put(
                "AudioControl",
                JSONObject().put("enabled", enabled)
            ).toString()
        )

    fun sendDisconnect() = sendControlJson("\"Disconnect\"")

    companion object {
        init {
            System.loadLibrary("vela_ffi")
        }

        @JvmStatic
        private external fun nativeConnect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            callback: VelaNativeCallback
        ): Long

        @JvmStatic
        private external fun nativeSendControlJson(handle: Long, jsonBytes: ByteArray): Boolean

        @JvmStatic
        private external fun nativeDisconnect(handle: Long)
    }
}
