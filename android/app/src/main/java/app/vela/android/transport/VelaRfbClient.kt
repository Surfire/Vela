package app.vela.android.transport

interface VelaRfbCallback {
    fun onRfbConnected(width: Int, height: Int, serverName: String)
    fun onRfbFrame(width: Int, height: Int, rgba: ByteArray)
    fun onRfbError(message: String)
    fun onRfbDisconnected(reason: String)
}

/**
 * JNI bridge to shared Rust `vela-rfb` inside `libvela_ffi.so`:
 * Apple Screen Sharing (RFB 3.8 / 3.889, Security Type 30 4096-bit DH + AES-128)
 * for remote Mac Lock-Screen unlock and emergency hostless fallback.
 *
 * Security invariant: passwords are NEVER logged or persisted to disk.
 */
class VelaRfbClient {
    @Volatile
    private var handle: Long = 0L

    fun connect(
        endpoints: List<String>,
        username: String,
        password: String,
        autoTypeUnlock: Boolean,
        callback: VelaRfbCallback
    ): Boolean {
        ensureNativeLoaded()
        disconnect()
        val h = nativeRfbConnect(
            endpoints.toTypedArray(),
            username,
            password,
            autoTypeUnlock,
            callback
        )
        handle = h
        return h != 0L
    }

    fun typePasswordUnlock(password: String) {
        val h = handle
        if (h == 0L || password.isEmpty()) return
        nativeRfbTypePasswordUnlock(h, password)
    }

    fun sendPointer(xNorm: Float, yNorm: Float, buttonMask: Int) {
        val h = handle
        if (h == 0L) return
        nativeRfbSendPointer(h, xNorm, yNorm, buttonMask)
    }

    fun sendClick(xNorm: Float, yNorm: Float) {
        sendPointer(xNorm, yNorm, 1)
        sendPointer(xNorm, yNorm, 0)
    }

    fun sendKey(keysym: Int, down: Boolean) {
        val h = handle
        if (h == 0L) return
        nativeRfbSendKey(h, keysym, down)
    }

    fun sendKeyTap(keysym: Int) {
        sendKey(keysym, true)
        sendKey(keysym, false)
    }

    fun sendText(text: String) {
        for (ch in text) {
            val ks = charToKeysym(ch) ?: continue
            sendKeyTap(ks)
        }
    }

    fun setPaused(paused: Boolean) {
        val h = handle
        if (h == 0L) return
        nativeRfbSetPaused(h, paused)
    }

    fun disconnect() {
        val h = handle
        handle = 0L
        if (h != 0L) {
            nativeRfbDisconnect(h)
        }
    }

    companion object {
        const val KEYSYM_RETURN = 0xFF0D
        const val KEYSYM_BACKSPACE = 0xFF08
        const val KEYSYM_ESCAPE = 0xFF1B
        const val KEYSYM_SHIFT_L = 0xFFE1

        private val nativeLoaded: Boolean by lazy {
            System.loadLibrary("vela_ffi")
            true
        }

        private fun ensureNativeLoaded() {
            check(nativeLoaded)
        }

        fun buildRfbEndpoints(lanIp: String, remoteIp: String, port: Int = 5900): List<String> = buildList {
            val lan = lanIp.trim()
            val remote = remoteIp.trim()
            if (lan.isNotEmpty()) add("$lan:$port")
            if (remote.isNotEmpty() && remote != lan) add("$remote:$port")
        }

        fun charToKeysym(ch: Char): Int? = when {
            ch == '\n' || ch == '\r' -> KEYSYM_RETURN
            ch == '\t' -> 0xFF09
            ch == '\b' -> KEYSYM_BACKSPACE
            ch == '\u001B' -> KEYSYM_ESCAPE
            ch in ' '..'~' -> ch.code
            ch.code >= 0x0100 -> 0x0100_0000 or ch.code
            else -> null
        }

        @JvmStatic
        private external fun nativeRfbConnect(
            endpoints: Array<String>,
            username: String,
            password: String,
            autoTypeUnlock: Boolean,
            callback: VelaRfbCallback
        ): Long

        @JvmStatic
        private external fun nativeRfbTypePasswordUnlock(handle: Long, password: String)

        @JvmStatic
        private external fun nativeRfbSendPointer(
            handle: Long,
            xNorm: Float,
            yNorm: Float,
            buttonMask: Int
        )

        @JvmStatic
        private external fun nativeRfbSendKey(handle: Long, keysym: Int, down: Boolean)

        @JvmStatic
        private external fun nativeRfbSetPaused(handle: Long, paused: Boolean)

        @JvmStatic
        private external fun nativeRfbDisconnect(handle: Long)
    }
}
