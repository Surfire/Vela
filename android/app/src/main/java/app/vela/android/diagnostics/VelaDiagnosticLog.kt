package app.vela.android.diagnostics

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.core.content.FileProvider
import app.vela.android.BuildConfig
import java.io.File
import java.io.FileOutputStream
import java.text.SimpleDateFormat
import java.util.ArrayDeque
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * Thread-safe, bounded, privacy-redacted diagnostic logger for Vela Android.
 *
 * Design invariants:
 * - Zero hot-path tax: only invoked on low-frequency lifecycle/control/error events, NEVER per
 *   video frame or touch event.
 * - Non-blocking callers: disk appends and log rotation execute on a single background daemon
 *   thread; an in-memory bounded ring buffer ensures JVM tests work without Android Context.
 * - Privacy-first: every log line and extra export header value passes through
 *   [redactSensitiveText] before entering memory or disk.
 */
object VelaDiagnosticLog {
    const val LOG_DIR_NAME = "logs"
    const val ACTIVE_LOG_FILENAME = "vela-android.log"
    const val PREV_LOG_FILENAME = "vela-android.prev.log"
    const val EXPORT_FILE_PREFIX = "vela-android-diagnostics-"
    const val DEFAULT_MAX_FILE_BYTES = 1_024 * 1_024L // 1 MB per rolling file (~2 MB total max)
    const val DEFAULT_MAX_RING_ENTRIES = 512

    private val engine = DiagnosticLogEngine(
        maxFileBytes = DEFAULT_MAX_FILE_BYTES,
        maxRingEntries = DEFAULT_MAX_RING_ENTRIES
    )

    // Key-value secret/token redaction (URL query params, log fields, JSON pairs, Bearer tokens)
    private val SENSITIVE_KV_REGEX = Regex(
        pattern = """(?i)\b(pairing[_-]?token|access[_-]?token|refresh[_-]?token|auth[_-]?token|token|secret|api[_-]?key|private[_-]?key|key|password|passwd|auth)\b(\s*[=:]\s*)(["']?)([^"'\s,&;)}\]]+)\3"""
    )
    private val JSON_SENSITIVE_KV_REGEX = Regex(
        pattern = """(?i)"(pairing[_-]?token|access[_-]?token|refresh[_-]?token|auth[_-]?token|token|secret|api[_-]?key|private[_-]?key|key|password|passwd|auth)"(\s*:\s*)"([^"]*?)""""
    )
    private val BEARER_TOKEN_REGEX = Regex(
        pattern = """(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{4,}"""
    )

    // Strict IPv4 address (4 decimal octets 0..255), bounded so versions/numbers aren't corrupted
    private val IPV4_REGEX = Regex(
        pattern = """(?<![0-9A-Za-z._-])(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?![0-9A-Za-z._-])"""
    )

    // Bracketed IPv6 literal, e.g. [2001:db8::1]:47890 or [fe80::1%wlan0]
    private val BRACKETED_IPV6_REGEX = Regex(
        pattern = """\[([0-9a-fA-F:]*:[0-9a-fA-F:]*:[0-9a-fA-F:.]*(?:%[A-Za-z0-9_.-]+)?)\]"""
    )

    // Unbracketed IPv6: either compressed with `::` (never matches HH:MM:SS timestamps) or 4+ colon hex groups
    private val UNBRACKETED_IPV6_REGEX = Regex(
        pattern = """(?<![0-9a-fA-F:])(?:(?:[0-9a-fA-F]{1,4}:){1,7}:(?:[0-9a-fA-F]{1,4}(?::[0-9a-fA-F]{1,4})*)?|::(?:[0-9a-fA-F]{1,4}(?::[0-9a-fA-F]{1,4})*)?|(?:[0-9a-fA-F]{1,4}:){3,7}[0-9a-fA-F]{1,4})(?:%[A-Za-z0-9_.-]+)?(?![0-9a-fA-F:])"""
    )

    /**
     * Initializes file-backed rolling storage under `context.cacheDir/logs/`.
     * Safe to call multiple times (idempotent).
     */
    fun init(context: Context) {
        val logDir = File(context.applicationContext.cacheDir, LOG_DIR_NAME)
        engine.attachDirectory(logDir)
        log("Diag", "I", "VelaDiagnosticLog initialized v${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE})")
    }

    /**
     * Pure deterministic redactor for pairing tokens, secrets/keys, and IPv4/IPv6 addresses.
     * Preserves ports, error codes, resolutions (e.g. `2960x1848`), codec names, and timestamps.
     */
    fun redactSensitiveText(raw: String): String {
        if (raw.isEmpty()) return raw
        var out = raw
        out = JSON_SENSITIVE_KV_REGEX.replace(out) { m ->
            """"${m.groupValues[1]}"${m.groupValues[2]}"[REDACTED]""""
        }
        out = SENSITIVE_KV_REGEX.replace(out) { m ->
            val key = m.groupValues[1]
            val sep = m.groupValues[2]
            val quote = m.groupValues[3]
            "$key$sep$quote[REDACTED]$quote"
        }
        out = BEARER_TOKEN_REGEX.replace(out, "Bearer [REDACTED]")
        out = BRACKETED_IPV6_REGEX.replace(out, "[xxxx::xxxx]")
        out = IPV4_REGEX.replace(out, "x.x.x.x")
        out = UNBRACKETED_IPV6_REGEX.replace(out) { m ->
            val candidate = m.value
            // Guard against non-IPv6 edge cases like a bare "::"
            if (candidate == "::") candidate else "xxxx::xxxx"
        }
        return out
    }

    /**
     * Enqueues a redacted diagnostic log entry. Non-blocking and thread-safe.
     * NEVER call this from per-frame video or per-event touch/input hot loops.
     */
    fun log(tag: String, level: String, message: String) {
        engine.log(tag, level, message)
    }

    fun i(tag: String, message: String) = log(tag, "I", message)

    fun w(tag: String, message: String) = log(tag, "W", message)

    fun e(tag: String, message: String) = log(tag, "E", message)

    /**
     * Returns a snapshot of the in-memory ring buffer lines (already redacted).
     */
    fun recentLinesSnapshot(): List<String> = engine.recentLinesSnapshot()

    /**
     * Exports a single UTF-8 diagnostic log file into
     * `File(context.cacheDir, "logs/vela-android-diagnostics-<timestamp>.log")` containing device/app
     * metadata and the merged redacted log tail. Call from `Dispatchers.IO`.
     */
    fun exportDiagnosticsFile(
        context: Context,
        extraHeader: Map<String, String> = emptyMap()
    ): File {
        val appCtx = context.applicationContext
        val logDir = File(appCtx.cacheDir, LOG_DIR_NAME).apply { mkdirs() }
        engine.attachDirectory(logDir)
        engine.flushBlocking(timeoutMs = 2_000L)

        // Remove stale export snapshots so cacheDir/logs stays clean
        logDir.listFiles()?.forEach { old ->
            if (old.isFile && old.name.startsWith(EXPORT_FILE_PREFIX) && old.name.endsWith(".log")) {
                runCatching { old.delete() }
            }
        }

        val dm = appCtx.resources.displayMetrics
        val header = linkedMapOf(
            "Vela Version" to "${BuildConfig.VERSION_NAME} (${BuildConfig.VERSION_CODE})",
            "Device" to "${Build.MANUFACTURER} ${Build.MODEL}",
            "Android" to "${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})",
            "Screen" to "${dm.widthPixels}x${dm.heightPixels} density=${dm.density} (${dm.densityDpi}dpi)",
            "Exported At (UTC)" to formatUtcTimestamp(System.currentTimeMillis())
        )
        for ((k, v) in extraHeader) {
            header[k] = redactSensitiveText(v)
        }

        val fileTimestamp = formatExportFileTimestamp(System.currentTimeMillis())
        val exportFile = File(logDir, "$EXPORT_FILE_PREFIX$fileTimestamp.log")
        val content = engine.buildExportContent(header)
        exportFile.writeText(content, Charsets.UTF_8)
        return exportFile
    }

    /**
     * Builds a chooser [Intent] backed by [FileProvider] for sharing the exported diagnostic log.
     */
    fun buildShareIntent(context: Context, logFile: File): Intent {
        val uri = FileProvider.getUriForFile(
            context,
            "${context.packageName}.fileprovider",
            logFile
        )
        val sendIntent = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_STREAM, uri)
            putExtra(Intent.EXTRA_SUBJECT, "Vela Android 诊断日志")
            putExtra(Intent.EXTRA_TEXT, "Vela Android 诊断日志（已自动脱敏 IP 与配对令牌）")
            clipData = ClipData.newRawUri("Vela Diagnostics Log", uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        return Intent.createChooser(sendIntent, "导出诊断日志")
    }

    internal fun formatUtcTimestamp(epochMs: Long): String {
        val sdf = SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", Locale.US).apply {
            timeZone = TimeZone.getTimeZone("UTC")
        }
        return sdf.format(Date(epochMs))
    }

    internal fun formatExportFileTimestamp(epochMs: Long): String {
        val sdf = SimpleDateFormat("yyyyMMdd-HHmmss", Locale.US).apply {
            timeZone = TimeZone.getTimeZone("UTC")
        }
        return sdf.format(Date(epochMs))
    }
}

/**
 * Self-contained, JVM-testable bounded rolling log engine (in-memory ring buffer + async file
 * rotation).
 */
internal class DiagnosticLogEngine(
    private val maxFileBytes: Long = VelaDiagnosticLog.DEFAULT_MAX_FILE_BYTES,
    private val maxRingEntries: Int = VelaDiagnosticLog.DEFAULT_MAX_RING_ENTRIES,
    private val clockMs: () -> Long = System::currentTimeMillis
) {
    private val ringLock = Any()
    private val ringBuffer = ArrayDeque<String>(minOf(maxRingEntries.coerceAtLeast(1), 1024))

    @Volatile
    private var logDir: File? = null

    private val writerExecutor = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "vela-diag-log").apply {
            isDaemon = true
            priority = Thread.MIN_PRIORITY
        }
    }

    fun attachDirectory(dir: File) {
        logDir = dir
    }

    fun log(tag: String, level: String, message: String) {
        val cleanLevel = level.trim().ifEmpty { "I" }.uppercase(Locale.US).take(1)
        val cleanTag = tag.trim().ifEmpty { "Vela" }.replace(Regex("[\r\n]"), " ")
        val sanitized = VelaDiagnosticLog.redactSensitiveText(message)
            .replace("\r\n", "\\n")
            .replace('\n', ' ')
            .replace('\r', ' ')
        val ts = VelaDiagnosticLog.formatUtcTimestamp(clockMs())
        val line = "$ts [$cleanLevel/$cleanTag] $sanitized"

        synchronized(ringLock) {
            if (maxRingEntries > 0) {
                while (ringBuffer.size >= maxRingEntries) {
                    ringBuffer.removeFirst()
                }
                ringBuffer.addLast(line)
            }
        }

        val dir = logDir ?: return
        runCatching {
            writerExecutor.execute {
                appendLineToDisk(dir, line)
            }
        }
    }

    fun recentLinesSnapshot(): List<String> = synchronized(ringLock) {
        ringBuffer.toList()
    }

    fun flushBlocking(timeoutMs: Long = 2_000L): Boolean {
        val latch = CountDownLatch(1)
        return try {
            writerExecutor.execute { latch.countDown() }
            latch.await(timeoutMs, TimeUnit.MILLISECONDS)
        } catch (_: Throwable) {
            false
        }
    }

    fun readMergedDiskTail(): String {
        val dir = logDir ?: return ""
        val prevFile = File(dir, VelaDiagnosticLog.PREV_LOG_FILENAME)
        val activeFile = File(dir, VelaDiagnosticLog.ACTIVE_LOG_FILENAME)
        val sb = StringBuilder()
        if (prevFile.isFile && prevFile.length() > 0L) {
            runCatching { sb.append(prevFile.readText(Charsets.UTF_8)) }
        }
        if (activeFile.isFile && activeFile.length() > 0L) {
            runCatching { sb.append(activeFile.readText(Charsets.UTF_8)) }
        }
        return sb.toString()
    }

    fun buildExportContent(header: Map<String, String>): String {
        val sb = StringBuilder(4096)
        sb.append("=== Vela Android Diagnostics ===\n")
        for ((k, v) in header) {
            sb.append(k).append(": ").append(v).append('\n')
        }
        sb.append("=== Log Tail ===\n")
        val diskTail = readMergedDiskTail()
        if (diskTail.isNotEmpty()) {
            sb.append(diskTail)
            if (!diskTail.endsWith('\n')) sb.append('\n')
        } else {
            val memLines = recentLinesSnapshot()
            if (memLines.isEmpty()) {
                sb.append("(no diagnostic events recorded yet)\n")
            } else {
                for (line in memLines) {
                    sb.append(line).append('\n')
                }
            }
        }
        return sb.toString()
    }

    private fun appendLineToDisk(dir: File, line: String) {
        try {
            if (!dir.exists()) {
                dir.mkdirs()
            }
            val activeFile = File(dir, VelaDiagnosticLog.ACTIVE_LOG_FILENAME)
            val prevFile = File(dir, VelaDiagnosticLog.PREV_LOG_FILENAME)
            val encoded = (line + "\n").toByteArray(Charsets.UTF_8)

            // Truncate an overlong single line so a single write can never violate maxFileBytes.
            val payload = if (maxFileBytes > 0L && encoded.size > maxFileBytes) {
                val allowed = (maxFileBytes - 1L).coerceAtLeast(1L).toInt()
                val truncated = ByteArray(allowed + 1)
                System.arraycopy(encoded, 0, truncated, 0, allowed)
                truncated[allowed] = '\n'.code.toByte()
                truncated
            } else {
                encoded
            }

            if (maxFileBytes > 0L && activeFile.isFile && activeFile.length() + payload.size > maxFileBytes) {
                if (prevFile.exists()) {
                    prevFile.delete()
                }
                if (!activeFile.renameTo(prevFile)) {
                    runCatching {
                        activeFile.copyTo(prevFile, overwrite = true)
                        activeFile.delete()
                    }
                }
            }

            FileOutputStream(activeFile, true).use { out ->
                out.write(payload)
            }
        } catch (_: Throwable) {
            // Diagnostics must never crash or throw into the app.
        }
    }
}
