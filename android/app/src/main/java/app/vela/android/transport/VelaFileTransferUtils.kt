package app.vela.android.transport

import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest

/**
 * Pure helpers for safe file-transfer naming, streaming SHA-256 copy, and human-readable byte sizes.
 */
object VelaFileTransferUtils {
    private const val HEX_CHARS = "0123456789abcdef"
    private const val DEFAULT_FALLBACK_FILENAME = "vela_file.bin"
    private const val MAX_FILENAME_UTF8_BYTES = 200
    private const val MAX_PRESERVED_EXT_UTF8_BYTES = 16

    private val WINDOWS_RESERVED_STEMS: Set<String> = setOf(
        "CON", "PRN", "AUX", "NUL",
        "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
        "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"
    )

    /**
     * Sanitizes an untrusted peer-supplied filename into a safe single path component matching
     * `core/vela-domain::sanitize_filename`:
     * - Delegates to `VelaNativeClient.sanitizeFilenameNative(raw)` when `libvela_ffi.so` is loaded.
     * - Falls back cleanly in pure-JVM tests to an exact-parity sanitizer that strips directory
     *   traversal, control chars, Unicode bidi/RTLO overrides, OS-illegal characters, prefixes
     *   Windows reserved stems (`CON`..`LPT9`), and truncates to `<=200` UTF-8 bytes on Unicode
     *   code-point boundaries while preserving short extensions (`<=16` UTF-8 bytes).
     */
    fun sanitizeFilename(raw: String, fallback: String = DEFAULT_FALLBACK_FILENAME): String =
        sanitizeFilenameWithNative(raw, fallback) { VelaNativeClient.sanitizeFilenameNative(it) }

    internal fun sanitizeFilenameWithNative(
        raw: String,
        fallback: String = DEFAULT_FALLBACK_FILENAME,
        nativeSanitizer: (String) -> String?
    ): String {
        val nativeClean = try {
            nativeSanitizer(raw)
        } catch (_: UnsatisfiedLinkError) {
            null
        } catch (_: Throwable) {
            null
        }
        if (!nativeClean.isNullOrBlank()) {
            return nativeClean
        }
        return sanitizeFilenameJvm(raw, fallback)
    }

    internal fun sanitizeFilenameJvm(raw: String, fallback: String = DEFAULT_FALLBACK_FILENAME): String {
        val base = raw
            .split('/', '\\')
            .lastOrNull { it.trim().isNotEmpty() }
            .orEmpty()

        val filtered = StringBuilder(base.length)
        var i = 0
        while (i < base.length) {
            val cp = base.codePointAt(i)
            i += Character.charCount(cp)
            if (!isForbiddenCodePoint(cp)) {
                filtered.appendCodePoint(cp)
            }
        }

        var clean = filtered.toString()
            .trim()
            .trimEnd('.', ' ')
            .trimStart('.')
            .trim()

        if (clean.isEmpty() || clean == "." || clean == "..") {
            return fallback
        }

        val stem = clean.substringBefore('.')
        if (isWindowsReservedStem(stem)) {
            clean = "_$clean"
        }

        if (utf8Length(clean) > MAX_FILENAME_UTF8_BYTES) {
            val dotIdx = clean.lastIndexOf('.')
            val stemPart: String
            val extPart: String?
            if (dotIdx > 0 && dotIdx < clean.length - 1) {
                val candidateExt = clean.substring(dotIdx + 1)
                if (utf8Length(candidateExt) <= MAX_PRESERVED_EXT_UTF8_BYTES) {
                    stemPart = clean.substring(0, dotIdx)
                    extPart = candidateExt
                } else {
                    stemPart = clean
                    extPart = null
                }
            } else {
                stemPart = clean
                extPart = null
            }

            val suffixBytes = if (extPart != null) utf8Length(extPart) + 1 else 0
            val budget = (MAX_FILENAME_UTF8_BYTES - suffixBytes).coerceAtLeast(0)
            var truncated = truncateUtf8Bytes(stemPart, budget).trimEnd('.', ' ')
            if (extPart != null) {
                truncated = if (truncated.isNotEmpty()) {
                    "$truncated.$extPart"
                } else {
                    val fallbackBase = fallback.substringBefore('.').ifEmpty { "vela_file" }
                    "$fallbackBase.$extPart"
                }
            }
            clean = truncated
        }

        return if (clean.isEmpty() || clean == "." || clean == "..") {
            fallback
        } else {
            clean
        }
    }

    private fun isWindowsReservedStem(stem: String): Boolean =
        stem.uppercase(java.util.Locale.US) in WINDOWS_RESERVED_STEMS

    private fun isForbiddenCodePoint(cp: Int): Boolean {
        if (Character.isISOControl(cp)) return true
        return when (cp) {
            '<'.code, '>'.code, ':'.code, '"'.code, '/'.code, '\\'.code, '|'.code, '?'.code, '*'.code -> true
            in 0x202A..0x202E, in 0x2066..0x2069 -> true
            else -> false
        }
    }

    private fun utf8ByteLength(cp: Int): Int = when {
        cp <= 0x7F -> 1
        cp <= 0x7FF -> 2
        cp <= 0xFFFF -> 3
        else -> 4
    }

    private fun utf8Length(s: String): Int {
        var total = 0
        var i = 0
        while (i < s.length) {
            val cp = s.codePointAt(i)
            total += utf8ByteLength(cp)
            i += Character.charCount(cp)
        }
        return total
    }

    private fun truncateUtf8Bytes(input: String, maxBytes: Int): String {
        if (maxBytes <= 0) return ""
        val sb = StringBuilder()
        var used = 0
        var i = 0
        while (i < input.length) {
            val cp = input.codePointAt(i)
            val cpBytes = utf8ByteLength(cp)
            if (used + cpBytes > maxBytes) break
            sb.appendCodePoint(cp)
            used += cpBytes
            i += Character.charCount(cp)
        }
        return sb.toString()
    }

    /**
     * Streams bytes from `input` into `output` while computing SHA-256 in a single pass.
     * Returns `(totalBytes, sha256Hex)`.
     */
    fun copyAndHash(input: InputStream, output: OutputStream): Pair<Long, String> {
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
            val n = input.read(buffer)
            if (n <= 0) break
            digest.update(buffer, 0, n)
            output.write(buffer, 0, n)
            total += n
        }
        output.flush()
        val hashBytes = digest.digest()
        val hex = StringBuilder(hashBytes.size * 2)
        for (b in hashBytes) {
            val v = b.toInt() and 0xFF
            hex.append(HEX_CHARS[v ushr 4])
            hex.append(HEX_CHARS[v and 0x0F])
        }
        return total to hex.toString()
    }

    /**
     * Verifies an incoming file's computed SHA-256 against the expected SHA-256 from its accepted
     * `FileOffer`. When `expectedSha256Hex` is non-blank, fails closed if `actualSha256Hex` is
     * blank or does not match (case-insensitive).
     */
    fun verifyIncomingFileSha256(expectedSha256Hex: String, actualSha256Hex: String): Boolean {
        val expected = expectedSha256Hex.trim().lowercase()
        if (expected.isEmpty()) return true
        val actual = actualSha256Hex.trim().lowercase()
        if (actual.length != 64 || !actual.all { it in '0'..'9' || it in 'a'..'f' }) return false
        return actual == expected
    }

    fun formatByteSize(bytes: Long): String {
        val safe = bytes.coerceAtLeast(0L)
        return when {
            safe < 1024L -> "${safe} B"
            safe < 1024L * 1024L -> String.format("%.1f KB", safe / 1024.0)
            safe < 1024L * 1024L * 1024L -> String.format("%.1f MB", safe / (1024.0 * 1024.0))
            else -> String.format("%.2f GB", safe / (1024.0 * 1024.0 * 1024.0))
        }
    }
}
