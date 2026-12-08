package app.vela.android.transport

import android.content.Context
import android.view.Surface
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
    fun onFileReceived(
        transferId: Long,
        path: String,
        sizeBytes: Long,
        sha256Hex: String
    ) {}
    fun onCursorUpdate(
        visible: Boolean,
        hotX: Int,
        hotY: Int,
        width: Int,
        height: Int,
        xNorm: Float,
        yNorm: Float,
        shapeHash: Long,
        pngBytes: ByteArray?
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
        return connectEx(
            endpoints = endpoints,
            pinnedFingerprint = pinnedFingerprint,
            p2pEndpointId = "",
            p2pEnabled = false,
            customRelayUrl = "",
            callback = callback
        )
    }

    fun connectEx(
        endpoints: List<String>,
        pinnedFingerprint: String,
        p2pEndpointId: String,
        p2pEnabled: Boolean,
        customRelayUrl: String,
        callback: VelaNativeCallback
    ): Boolean {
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
            override fun onFileReceived(
                transferId: Long,
                path: String,
                sizeBytes: Long,
                sha256Hex: String
            ) = callback.onFileReceived(transferId, path, sizeBytes, sha256Hex)
            override fun onCursorUpdate(
                visible: Boolean,
                hotX: Int,
                hotY: Int,
                width: Int,
                height: Int,
                xNorm: Float,
                yNorm: Float,
                shapeHash: Long,
                pngBytes: ByteArray?
            ) = callback.onCursorUpdate(
                visible,
                hotX,
                hotY,
                width,
                height,
                xNorm,
                yNorm,
                shapeHash,
                pngBytes
            )
        }
        val endpointArray = endpoints.toTypedArray()
        val h = try {
            nativeConnectEx(
                endpointArray,
                pinnedFingerprint,
                p2pEndpointId,
                p2pEnabled,
                customRelayUrl,
                wrapped
            )
        } catch (_: UnsatisfiedLinkError) {
            nativeConnect(endpointArray, pinnedFingerprint, wrapped)
        }
        handle = h
        if (h != 0L) {
            pendingConnected?.let { (addr, fp) -> callback.onConnected(addr, fp) }
        }
        return h != 0L
    }

    fun sendFile(transferId: Long, filePath: String): Boolean {
        val h = handle
        if (h == 0L || filePath.isBlank()) return false
        return try {
            nativeSendFile(h, transferId, filePath)
        } catch (_: UnsatisfiedLinkError) {
            false
        }
    }

    fun setDownloadDir(dirPath: String): Boolean {
        val h = handle
        if (h == 0L || dirPath.isBlank()) return false
        return try {
            nativeSetDownloadDir(h, dirPath)
        } catch (_: UnsatisfiedLinkError) {
            false
        }
    }

    fun attachVideoSurface(surface: Surface): Boolean {
        val h = handle
        if (h == 0L || !surface.isValid) return false
        return try {
            nativeAttachVideoSurface(h, surface)
        } catch (_: UnsatisfiedLinkError) {
            false
        }
    }

    fun detachVideoSurface() {
        val h = handle
        if (h == 0L) return
        try {
            nativeDetachVideoSurface(h)
        } catch (_: UnsatisfiedLinkError) {
        }
    }

    fun sendFastInput(
        op: Int,
        flags: Int,
        aux: Int,
        f0: Float,
        f1: Float,
        f2: Float,
        f3: Float,
        f4: Float
    ): Boolean {
        val h = handle
        if (h == 0L) return false
        return try {
            nativeSendFastInput(h, op, flags, aux, f0, f1, f2, f3, f4)
        } catch (_: UnsatisfiedLinkError) {
            false
        }
    }

    fun sendFastPointerMove(xNorm: Float, yNorm: Float) {
        if (!sendFastInput(FAST_INPUT_OP_POINTER_MOVE, 0, 0, xNorm, yNorm, 0f, 0f, 0f)) {
            sendPointerMove(xNorm, yNorm)
        }
    }

    fun sendFastPointerDelta(dx: Float, dy: Float) {
        if (!sendFastInput(FAST_INPUT_OP_POINTER_DELTA, 0, 0, dx, dy, 0f, 0f, 0f)) {
            sendPointerDelta(dx, dy)
        }
    }

    fun sendFastScroll(xNorm: Float, yNorm: Float, dx: Float, dy: Float, phase: String) {
        val phaseFlag = when (phase) {
            "Momentum" -> 1
            "Ended" -> 2
            "Began" -> 3
            else -> 0
        }
        if (!sendFastInput(FAST_INPUT_OP_SCROLL, phaseFlag, 0, xNorm, yNorm, dx, dy, 0f)) {
            sendScroll(xNorm, yNorm, dx, dy, phase)
        }
    }

    fun sendFastStylus(
        xNorm: Float,
        yNorm: Float,
        pressure: Float,
        tiltX: Float,
        tiltY: Float,
        flags: Int
    ) {
        if (!sendFastInput(FAST_INPUT_OP_STYLUS, flags, 0, xNorm, yNorm, pressure, tiltX, tiltY)) {
            sendPointerMove(xNorm, yNorm)
        }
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

    fun sendClipboardPush(text: String) =
        sendControlJson(
            JSONObject().put(
                "ClipboardPush",
                JSONObject().put("text", text)
            ).toString()
        )

    fun sendClipboardImage(mime: String, dataBase64: String, contentHash: String) =
        sendControlJson(
            JSONObject().put(
                "ClipboardImage",
                JSONObject()
                    .put("mime", mime)
                    .put("data_base64", dataBase64)
                    .put("content_hash", contentHash)
            ).toString()
        )

    fun sendFileOffer(transferId: Long, filename: String, sizeBytes: Long, sha256Hex: String) =
        sendControlJson(
            JSONObject().put(
                "FileOffer",
                JSONObject()
                    .put("transfer_id", transferId)
                    .put("filename", filename)
                    .put("size_bytes", sizeBytes)
                    .put("sha256_hex", sha256Hex)
            ).toString()
        )

    fun sendFileResponse(transferId: Long, accepted: Boolean, reason: String = "") =
        sendControlJson(
            JSONObject().put(
                "FileResponse",
                JSONObject()
                    .put("transfer_id", transferId)
                    .put("accepted", accepted)
                    .put("reason", reason)
            ).toString()
        )

    fun sendClientCapabilities(
        maxRefreshHz: Int,
        formFactor: String,
        displayPlacement: String,
        supportsHevc10Bit: Boolean,
        supportsHevc444: Boolean,
        supportsClientCursor: Boolean,
        supportsStylus: Boolean
    ): Boolean {
        val body = JSONObject().apply {
            put("max_refresh_hz", maxRefreshHz)
            put("form_factor", formFactor)
            put("display_placement", displayPlacement)
            put("supports_hevc_10bit", supportsHevc10Bit)
            put("supports_hevc_444", supportsHevc444)
            put("supports_client_cursor", supportsClientCursor)
            put("supports_stylus", supportsStylus)
        }
        return sendControlJson(JSONObject().put("ClientCapabilities", body).toString())
    }

    fun sendDisplayPlacement(placement: String): Boolean =
        sendControlJson(
            JSONObject().put(
                "DisplayPlacementControl",
                JSONObject().put("placement", placement)
            ).toString()
        )

    fun sendRefreshRate(targetHz: Int): Boolean =
        sendControlJson(
            JSONObject().put(
                "RefreshRateControl",
                JSONObject().put("target_hz", targetHz)
            ).toString()
        )

    fun sendVideoQuality(colorMode: String): Boolean =
        sendControlJson(
            JSONObject().put(
                "VideoQualityControl",
                JSONObject().put("color_mode", colorMode)
            ).toString()
        )

    fun sendDisconnect() = sendControlJson("\"Disconnect\"")

    companion object {
        const val FAST_INPUT_OP_POINTER_MOVE = 1
        const val FAST_INPUT_OP_POINTER_DELTA = 2
        const val FAST_INPUT_OP_SCROLL = 3
        const val FAST_INPUT_OP_STYLUS = 4

        init {
            System.loadLibrary("vela_ffi")
        }

        fun initAndroidContext(context: Context) {
            try {
                nativeInitContext(context.applicationContext)
            } catch (_: UnsatisfiedLinkError) {
            }
        }

        @JvmStatic
        private external fun nativeInitContext(appContext: Context)

        @JvmStatic
        private external fun nativeConnect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            callback: VelaNativeCallback
        ): Long

        @JvmStatic
        private external fun nativeConnectEx(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            callback: VelaNativeCallback
        ): Long

        @JvmStatic
        private external fun nativeSendControlJson(handle: Long, jsonBytes: ByteArray): Boolean

        @JvmStatic
        private external fun nativeSendFile(handle: Long, transferId: Long, filePath: String): Boolean

        @JvmStatic
        private external fun nativeSetDownloadDir(handle: Long, dirPath: String): Boolean

        @JvmStatic
        private external fun nativeAttachVideoSurface(handle: Long, surface: Surface): Boolean

        @JvmStatic
        private external fun nativeDetachVideoSurface(handle: Long)

        @JvmStatic
        private external fun nativeSendFastInput(
            handle: Long,
            op: Int,
            flags: Int,
            aux: Int,
            f0: Float,
            f1: Float,
            f2: Float,
            f3: Float,
            f4: Float
        ): Boolean

        @JvmStatic
        private external fun nativeDisconnect(handle: Long)
    }
}
