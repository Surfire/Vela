package app.vela.android.transport

import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest

/**
 * Pure helpers for safe file-transfer naming, streaming SHA-256 copy, and human-readable byte sizes.
 */
object VelaFileTransferUtils {
    private const val HEX_CHARS = "0123456789abcdef"

    /**
     * Strips any directory traversal segments, control characters, or path separators.
     */
    fun sanitizeFilename(raw: String, fallback: String = "vela_file.bin"): String {
        val base = raw
            .replace('\\', '/')
            .substringAfterLast('/')
            .trim()
            .filter { ch -> ch >= ' ' && ch != '\u007F' && ch != '/' && ch != '\\' && ch != ':' }
        if (base.isEmpty() || base == "." || base == "..") {
            return fallback
        }
        return base.take(180)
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
