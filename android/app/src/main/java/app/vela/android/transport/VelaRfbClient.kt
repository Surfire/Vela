package app.vela.android.transport

import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.locks.ReentrantReadWriteLock

interface VelaRfbCallback {
    fun onRfbConnected(width: Int, height: Int, serverName: String)
    fun onRfbFrame(width: Int, height: Int, rgba: ByteArray)
    fun onRfbError(message: String)
    fun onRfbDisconnected(reason: String)
}

internal interface VelaRfbBridge {
    fun connect(
        endpoints: Array<String>,
        username: String,
        password: String,
        autoTypeUnlock: Boolean,
        callback: VelaRfbCallback
    ): Long

    fun typePasswordUnlock(handle: Long, password: String)
    fun sendPointer(handle: Long, xNorm: Float, yNorm: Float, buttonMask: Int)
    fun sendKey(handle: Long, keysym: Int, down: Boolean)
    fun setPaused(handle: Long, paused: Boolean)
    fun disconnect(handle: Long)
}

/**
 * JNI bridge to shared Rust `vela-rfb` inside `libvela_ffi.so`:
 * Apple Screen Sharing (RFB 3.8 / 3.889, Security Type 30 4096-bit DH + AES-128)
 * for remote Mac Lock-Screen unlock and emergency hostless fallback.
 *
 * Security & memory-safety invariants:
 * - Passwords are NEVER logged or persisted to disk.
 * - `handle` is guarded by a `ReentrantReadWriteLock`: shared read lock around every `nativeRfb*`
 *   call and exclusive write lock around `handle = 0L` + `nativeRfbDisconnect`.
 */
class VelaRfbClient internal constructor(
    private val bridge: VelaRfbBridge
) {
    constructor() : this(JniRfbBridge)

    private val handleLock = ReentrantReadWriteLock()
    private val closing = AtomicBoolean(false)

    @Volatile
    private var handle: Long = 0L

    private var disconnectEpoch: Long = 0L

    private inline fun withHandleReadLock(block: (Long) -> Unit) {
        if (closing.get() || handle == 0L) return
        val readLock = handleLock.readLock()
        readLock.lock()
        try {
            val h = handle
            if (h != 0L && !closing.get()) {
                block(h)
            }
        } finally {
            readLock.unlock()
        }
    }

    fun connect(
        endpoints: List<String>,
        username: String,
        password: String,
        autoTypeUnlock: Boolean,
        callback: VelaRfbCallback
    ): Boolean {
        disconnect()
        val epochBeforeConnect = handleLock.readLock().let { rl ->
            rl.lock()
            try {
                disconnectEpoch
            } finally {
                rl.unlock()
            }
        }
        val h = bridge.connect(
            endpoints = endpoints.toTypedArray(),
            username = username,
            password = password,
            autoTypeUnlock = autoTypeUnlock,
            callback = callback
        )
        if (h == 0L) return false

        var staleHandle = 0L
        val writeLock = handleLock.writeLock()
        writeLock.lock()
        try {
            if (disconnectEpoch != epochBeforeConnect || closing.get()) {
                staleHandle = h
            } else {
                staleHandle = handle
                handle = h
            }
        } finally {
            writeLock.unlock()
        }

        if (staleHandle != 0L) {
            bridge.disconnect(staleHandle)
            if (staleHandle == h) return false
        }
        return true
    }

    fun typePasswordUnlock(password: String) {
        if (password.isEmpty()) return
        withHandleReadLock { h -> bridge.typePasswordUnlock(h, password) }
    }

    fun sendPointer(xNorm: Float, yNorm: Float, buttonMask: Int) {
        withHandleReadLock { h -> bridge.sendPointer(h, xNorm, yNorm, buttonMask) }
    }

    fun sendClick(xNorm: Float, yNorm: Float) {
        sendPointer(xNorm, yNorm, 1)
        sendPointer(xNorm, yNorm, 0)
    }

    fun sendKey(keysym: Int, down: Boolean) {
        withHandleReadLock { h -> bridge.sendKey(h, keysym, down) }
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
        withHandleReadLock { h -> bridge.setPaused(h, paused) }
    }

    fun disconnect() {
        closing.set(true)
        val writeLock = handleLock.writeLock()
        writeLock.lock()
        try {
            disconnectEpoch += 1L
            val h = handle
            handle = 0L
            if (h != 0L) {
                bridge.disconnect(h)
            }
        } finally {
            closing.set(false)
            writeLock.unlock()
        }
    }

    private object JniRfbBridge : VelaRfbBridge {
        override fun connect(
            endpoints: Array<String>,
            username: String,
            password: String,
            autoTypeUnlock: Boolean,
            callback: VelaRfbCallback
        ): Long {
            ensureNativeLoaded()
            return nativeRfbConnect(endpoints, username, password, autoTypeUnlock, callback)
        }

        override fun typePasswordUnlock(handle: Long, password: String) =
            nativeRfbTypePasswordUnlock(handle, password)

        override fun sendPointer(handle: Long, xNorm: Float, yNorm: Float, buttonMask: Int) =
            nativeRfbSendPointer(handle, xNorm, yNorm, buttonMask)

        override fun sendKey(handle: Long, keysym: Int, down: Boolean) =
            nativeRfbSendKey(handle, keysym, down)

        override fun setPaused(handle: Long, paused: Boolean) =
            nativeRfbSetPaused(handle, paused)

        override fun disconnect(handle: Long) =
            nativeRfbDisconnect(handle)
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
