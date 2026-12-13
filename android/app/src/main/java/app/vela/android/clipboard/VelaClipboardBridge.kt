package app.vela.android.clipboard

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.Base64
import androidx.core.content.FileProvider
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.InputStream
import java.security.MessageDigest
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/**
 * Pure-Kotlin SHA-256 deduplication and bounded-stream payload-limit helpers for bi-directional clipboard sync.
 */
object VelaClipboardCodec {
    /** 1.2 MiB cap for synced clipboard images so control stream stays responsive. */
    const val MAX_IMAGE_BYTES: Int = 1_258_291
    const val MAX_TEXT_BYTES: Int = 512 * 1024

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        val out = StringBuilder(digest.size * 2)
        for (b in digest) {
            val v = b.toInt() and 0xFF
            out.append(HEX_CHARS[v ushr 4])
            out.append(HEX_CHARS[v and 0x0F])
        }
        return out.toString()
    }

    fun sha256Hex(text: String): String = sha256Hex(text.toByteArray(Charsets.UTF_8))

    fun isWithinImageLimit(sizeBytes: Int): Boolean = sizeBytes in 1..MAX_IMAGE_BYTES

    fun isWithinTextLimit(text: String): Boolean {
        if (text.isEmpty()) return false
        return text.toByteArray(Charsets.UTF_8).size <= MAX_TEXT_BYTES
    }

    fun utf8BytesIfWithinTextLimit(text: String): ByteArray? {
        if (text.isEmpty()) return null
        val bytes = text.toByteArray(Charsets.UTF_8)
        return if (bytes.size <= MAX_TEXT_BYTES) bytes else null
    }

    /**
     * Reads at most [maxBytes] from [input] in bounded 8 KiB chunks.
     * Returns `null` immediately without unbounded heap allocation if the stream exceeds [maxBytes].
     */
    fun readBoundedBytes(input: InputStream, maxBytes: Int = MAX_IMAGE_BYTES): ByteArray? {
        if (maxBytes <= 0) return null
        val out = ByteArrayOutputStream(minOf(maxBytes, 16 * 1024))
        val chunk = ByteArray(8 * 1024)
        var total = 0
        while (true) {
            val remaining = maxBytes - total
            // Read up to remaining + 1 so we detect overflow without buffering excess data.
            val toRead = minOf(chunk.size, remaining + 1)
            val n = input.read(chunk, 0, toRead)
            if (n <= 0) break
            if (total + n > maxBytes) {
                return null
            }
            out.write(chunk, 0, n)
            total += n
        }
        return out.toByteArray()
    }

    fun extensionForMime(mime: String): String = when (mime.trim().lowercase()) {
        "image/jpeg", "image/jpg" -> "jpg"
        "image/webp" -> "webp"
        else -> "png"
    }

    private const val HEX_CHARS = "0123456789abcdef"
}

/**
 * Thread-safe bounded 32-entry SHA-256 ring set preventing local <-> remote clipboard ping-pong
 * even across overlapping text + image updates or non-PNG/JPEG re-encoding.
 */
class ClipboardDedupTracker(
    private val capacity: Int = DEFAULT_RING_CAPACITY
) {
    private val maxEntries: Int = capacity.coerceAtLeast(1)
    private val ringOrder = ArrayDeque<String>(maxEntries)
    private val ringSet = HashSet<String>(maxEntries * 2)

    private fun recordLocked(hash: String) {
        if (hash.isEmpty()) return
        if (hash in ringSet) return
        while (ringOrder.size >= maxEntries) {
            val evicted = ringOrder.removeFirst()
            ringSet.remove(evicted)
        }
        ringOrder.addLast(hash)
        ringSet.add(hash)
    }

    @Synchronized
    fun recordRemoteApplied(hash: String) {
        recordLocked(hash)
    }

    @Synchronized
    fun recordLocalPushed(hash: String) {
        recordLocked(hash)
    }

    @Synchronized
    fun shouldPushLocal(hash: String): Boolean {
        if (hash.isEmpty() || hash in ringSet) {
            return false
        }
        recordLocked(hash)
        return true
    }

    @Synchronized
    fun shouldApplyRemote(hash: String): Boolean {
        if (hash.isEmpty() || hash in ringSet) {
            return false
        }
        recordLocked(hash)
        return true
    }

    @Synchronized
    fun contains(hash: String): Boolean = hash.isNotEmpty() && hash in ringSet

    @Synchronized
    fun size(): Int = ringSet.size

    @Synchronized
    fun reset() {
        ringOrder.clear()
        ringSet.clear()
    }

    companion object {
        const val DEFAULT_RING_CAPACITY: Int = 32
    }
}

/**
 * Pure JVM-testable helper checking raw local image bytes against [ClipboardDedupTracker]
 * BEFORE MIME inspection or bitmap re-encoding so remotely applied non-PNG/JPEG images (such as
 * `image/webp`) are suppressed immediately and never re-encoded & echoed back.
 */
internal fun checkLocalRawImageForPush(rawBytes: ByteArray, dedup: ClipboardDedupTracker): String? {
    if (rawBytes.isEmpty()) return null
    val rawHash = VelaClipboardCodec.sha256Hex(rawBytes)
    return if (dedup.shouldPushLocal(rawHash)) rawHash else null
}

/**
 * Pure JVM-testable helper recording both wire `contentHash` and decoded raw bytes hash when
 * applying a remote clipboard image so local listener callbacks see the exact on-disk byte hash.
 */
internal fun acceptRemoteImageForApply(
    rawBytes: ByteArray,
    contentHash: String,
    dedup: ClipboardDedupTracker
): String? {
    if (!VelaClipboardCodec.isWithinImageLimit(rawBytes.size)) return null
    val rawBytesHash = VelaClipboardCodec.sha256Hex(rawBytes)
    val effectiveHash = contentHash.trim().lowercase().ifEmpty { rawBytesHash }
    if (!dedup.shouldApplyRemote(effectiveHash)) return null
    if (rawBytesHash != effectiveHash) {
        dedup.recordRemoteApplied(rawBytesHash)
    }
    return effectiveHash
}

/**
 * Bi-directional Android <-> Host clipboard bridge active ONLY while a session is connected
 * and `VelaAppPrefs.isClipboardSyncEnabled` is enabled.
 */
class VelaClipboardBridge(
    private val context: Context,
    private val isEnabled: () -> Boolean,
    private val onPushText: (String) -> Unit,
    private val onPushImage: (mime: String, dataBase64: String, contentHash: String) -> Unit
) {
    private val appContext = context.applicationContext
    private val mainHandler = Handler(Looper.getMainLooper())
    private val clipboardManager =
        appContext.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
    private val dedup = ClipboardDedupTracker()
    private val ioExecutor: ExecutorService = Executors.newSingleThreadExecutor { r ->
        Thread(r, "vela-clipboard-io").apply { isDaemon = true }
    }

    @Volatile
    private var started = false

    private val listener = ClipboardManager.OnPrimaryClipChangedListener {
        handleLocalClipChanged()
    }

    fun start() {
        if (started || !isEnabled()) return
        val cm = clipboardManager ?: return
        started = true
        dedup.reset()
        // Seed current clipboard text AND image hashes so starting a session never pushes stale history.
        seedInitialClipHash(cm)
        mainHandler.post {
            if (started) {
                try {
                    cm.addPrimaryClipChangedListener(listener)
                } catch (_: Throwable) {
                }
            }
        }
    }

    fun stop() {
        if (!started) return
        started = false
        dedup.reset()
        val cm = clipboardManager ?: return
        mainHandler.post {
            try {
                cm.removePrimaryClipChangedListener(listener)
            } catch (_: Throwable) {
            }
        }
    }

    fun release() {
        stop()
        ioExecutor.shutdownNow()
    }

    fun applyRemoteText(text: String) {
        if (!started || !isEnabled()) return
        if (!VelaClipboardCodec.isWithinTextLimit(text)) return
        val hash = VelaClipboardCodec.sha256Hex(text)
        if (!dedup.shouldApplyRemote(hash)) return
        val cm = clipboardManager ?: return
        mainHandler.post {
            try {
                cm.setPrimaryClip(ClipData.newPlainText("Vela", text))
            } catch (_: Throwable) {
            }
        }
    }

    fun applyRemoteImage(mime: String, dataBase64: String, contentHash: String) {
        if (!started || !isEnabled() || dataBase64.isBlank()) return
        // Reject obviously oversized base64 strings BEFORE allocating decoded ByteArray.
        val maxBase64Chars = ((VelaClipboardCodec.MAX_IMAGE_BYTES + 2) / 3) * 4 + 1024
        if (dataBase64.length > maxBase64Chars) return
        val cm = clipboardManager ?: return
        ioExecutor.execute {
            try {
                val bytes = Base64.decode(dataBase64, Base64.DEFAULT)
                val effectiveHash = acceptRemoteImageForApply(bytes, contentHash, dedup) ?: return@execute

                val clipDir = File(appContext.cacheDir, CLIPBOARD_CACHE_DIR).apply { mkdirs() }
                clipDir.listFiles()?.forEach { old ->
                    if (old.isFile) old.delete()
                }
                val ext = VelaClipboardCodec.extensionForMime(mime)
                val outFile = File(clipDir, "vela_clip_${effectiveHash.take(12)}.$ext")
                outFile.writeBytes(bytes)

                val uri = FileProvider.getUriForFile(
                    appContext,
                    "${appContext.packageName}.fileprovider",
                    outFile
                )
                mainHandler.post {
                    try {
                        cm.setPrimaryClip(ClipData.newUri(appContext.contentResolver, "Vela Image", uri))
                    } catch (_: Throwable) {
                    }
                }
            } catch (_: Throwable) {
            }
        }
    }

    private fun seedInitialClipHash(cm: ClipboardManager) {
        try {
            val clip = cm.primaryClip ?: return
            if (clip.itemCount <= 0) return
            val item = clip.getItemAt(0) ?: return
            val uri = item.uri
            if (uri != null && isImageUri(clip, uri)) {
                ioExecutor.execute {
                    try {
                        val rawBytes = appContext.contentResolver.openInputStream(uri)?.use {
                            VelaClipboardCodec.readBoundedBytes(it, VelaClipboardCodec.MAX_IMAGE_BYTES)
                        }
                        if (rawBytes != null && rawBytes.isNotEmpty()) {
                            dedup.recordRemoteApplied(VelaClipboardCodec.sha256Hex(rawBytes))
                        }
                    } catch (_: Throwable) {
                    }
                }
            }
            ioExecutor.execute {
                try {
                    val text = item.coerceToText(appContext)?.toString().orEmpty()
                    val utf8 = VelaClipboardCodec.utf8BytesIfWithinTextLimit(text)
                    if (utf8 != null) {
                        dedup.recordRemoteApplied(VelaClipboardCodec.sha256Hex(utf8))
                    }
                } catch (_: Throwable) {
                }
            }
        } catch (_: Throwable) {
        }
    }

    private fun handleLocalClipChanged() {
        if (!started || !isEnabled()) return
        val cm = clipboardManager ?: return
        val clip = try {
            cm.primaryClip
        } catch (_: Throwable) {
            null
        } ?: return
        if (clip.itemCount <= 0) return

        val item = clip.getItemAt(0) ?: return
        val uri = item.uri
        if (uri != null && isImageUri(clip, uri)) {
            pushLocalImageUriAsync(uri)
            return
        }

        // Offload up to 512 KiB text coercion, UTF-8 byte sizing, and SHA-256 off the Android main thread.
        ioExecutor.execute {
            try {
                if (!started || !isEnabled()) return@execute
                val text = try {
                    item.coerceToText(appContext)?.toString().orEmpty()
                } catch (_: Throwable) {
                    ""
                }
                val utf8 = VelaClipboardCodec.utf8BytesIfWithinTextLimit(text) ?: return@execute
                val hash = VelaClipboardCodec.sha256Hex(utf8)
                if (!dedup.shouldPushLocal(hash)) return@execute
                onPushText(text)
            } catch (_: Throwable) {
            }
        }
    }

    private fun isImageUri(clip: ClipData, uri: Uri): Boolean {
        val resolverMime = try {
            appContext.contentResolver.getType(uri)
        } catch (_: Throwable) {
            null
        }
        if (resolverMime != null && resolverMime.startsWith("image/", ignoreCase = true)) {
            return true
        }
        val desc = clip.description ?: return false
        for (i in 0 until desc.mimeTypeCount) {
            if (desc.getMimeType(i).startsWith("image/", ignoreCase = true)) {
                return true
            }
        }
        return false
    }

    private fun pushLocalImageUriAsync(uri: Uri) {
        ioExecutor.execute {
            try {
                if (!started || !isEnabled()) return@execute
                // Strictly bound raw stream read to MAX_IMAGE_BYTES BEFORE allocation (prevents OOM on huge photos).
                val boundedRaw = appContext.contentResolver.openInputStream(uri)?.use {
                    VelaClipboardCodec.readBoundedBytes(it, VelaClipboardCodec.MAX_IMAGE_BYTES)
                }

                if (boundedRaw != null) {
                    val rawHash = checkLocalRawImageForPush(boundedRaw, dedup) ?: return@execute
                    val mime = appContext.contentResolver.getType(uri).orEmpty().lowercase()
                    if (mime == "image/png" || mime == "image/jpeg" || mime == "image/jpg") {
                        val normalizedMime = if (mime == "image/png") "image/png" else "image/jpeg"
                        val b64 = Base64.encodeToString(boundedRaw, Base64.NO_WRAP)
                        onPushImage(normalizedMime, b64, rawHash)
                        return@execute
                    }
                    val decoded = BitmapFactory.decodeByteArray(boundedRaw, 0, boundedRaw.size) ?: return@execute
                    try {
                        encodeAndPushBitmap(decoded)
                    } finally {
                        if (!decoded.isRecycled) decoded.recycle()
                    }
                    return@execute
                }

                // Oversized local image (> MAX_IMAGE_BYTES): probe dimensions with inJustDecodeBounds and
                // subsample directly from InputStream without ever buffering the full raw file in memory.
                val boundsOpts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                appContext.contentResolver.openInputStream(uri)?.use {
                    BitmapFactory.decodeStream(it, null, boundsOpts)
                }
                if (boundsOpts.outWidth <= 0 || boundsOpts.outHeight <= 0) return@execute
                var sampleSize = 1
                var maxDim = maxOf(boundsOpts.outWidth, boundsOpts.outHeight)
                while (maxDim / sampleSize > 1600) {
                    sampleSize *= 2
                }
                val decodeOpts = BitmapFactory.Options().apply { inSampleSize = sampleSize }
                val decoded = appContext.contentResolver.openInputStream(uri)?.use {
                    BitmapFactory.decodeStream(it, null, decodeOpts)
                } ?: return@execute
                try {
                    encodeAndPushBitmap(decoded)
                } finally {
                    if (!decoded.isRecycled) decoded.recycle()
                }
            } catch (_: Throwable) {
            }
        }
    }

    private fun encodeAndPushBitmap(decoded: Bitmap) {
        val encoded = compressBitmapWithinLimit(decoded) ?: return
        val (outMime, outBytes) = encoded
        val outHash = VelaClipboardCodec.sha256Hex(outBytes)
        if (!dedup.shouldPushLocal(outHash)) return
        val b64 = Base64.encodeToString(outBytes, Base64.NO_WRAP)
        onPushImage(outMime, b64, outHash)
    }

    private fun compressBitmapWithinLimit(source: Bitmap): Pair<String, ByteArray>? {
        val baos = ByteArrayOutputStream()
        if (source.width * source.height <= 1280 * 1280) {
            source.compress(Bitmap.CompressFormat.PNG, 100, baos)
            val pngBytes = baos.toByteArray()
            if (VelaClipboardCodec.isWithinImageLimit(pngBytes.size)) {
                return "image/png" to pngBytes
            }
        }
        for (quality in intArrayOf(88, 75, 60)) {
            baos.reset()
            source.compress(Bitmap.CompressFormat.JPEG, quality, baos)
            val jpgBytes = baos.toByteArray()
            if (VelaClipboardCodec.isWithinImageLimit(jpgBytes.size)) {
                return "image/jpeg" to jpgBytes
            }
        }
        val maxSide = maxOf(source.width, source.height)
        if (maxSide > 1600) {
            val scale = 1600f / maxSide.toFloat()
            val scaled = Bitmap.createScaledBitmap(
                source,
                (source.width * scale).toInt().coerceAtLeast(1),
                (source.height * scale).toInt().coerceAtLeast(1),
                true
            )
            try {
                baos.reset()
                scaled.compress(Bitmap.CompressFormat.JPEG, 75, baos)
                val jpgBytes = baos.toByteArray()
                if (VelaClipboardCodec.isWithinImageLimit(jpgBytes.size)) {
                    return "image/jpeg" to jpgBytes
                }
            } finally {
                if (scaled !== source) scaled.recycle()
            }
        }
        return null
    }

    companion object {
        private const val CLIPBOARD_CACHE_DIR = "clipboard"
    }
}
