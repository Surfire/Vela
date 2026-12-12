package app.vela.android

import app.vela.android.diagnostics.DiagnosticLogEngine
import app.vela.android.diagnostics.VelaDiagnosticLog
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class VelaDiagnosticLogTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun redactSensitiveText_masksTokensSecretsKeysAndIps_whilePreservingDiagnostics() {
        val raw = buildString {
            append("2026-12-12T16:53:39.123Z connect remote=192.168.1.42:47890 ")
            append("fallback=10.0.0.5 public=203.0.113.99 ")
            append("v6=[2001:db8:85a3::8a2e:370:7334]:47890 link=fe80::1a2b:3c4d%wlan0 loopback=::1 ")
            append("pairing_token=VelaSecretToken999 token=abc123XYZ secret=top_secret_val key=deadbeef42 ")
            append("""{"token":"jsonSecret777","pairing_token":"pair888"} """)
            append("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig ")
            append("DisplayChanged 2960x1848@2x codec=video/hevc err=-10000 HTTP 404 v0.9.1 16:53:39")
        }

        val redacted = VelaDiagnosticLog.redactSensitiveText(raw)

        // Sensitive values must be completely removed
        assertFalse("LAN IPv4 leaked: $redacted", redacted.contains("192.168.1.42"))
        assertFalse("Private IPv4 leaked: $redacted", redacted.contains("10.0.0.5"))
        assertFalse("Public IPv4 leaked: $redacted", redacted.contains("203.0.113.99"))
        assertFalse("Global IPv6 leaked: $redacted", redacted.contains("2001:db8"))
        assertFalse("Link-local IPv6 leaked: $redacted", redacted.contains("fe80::1a2b"))
        assertFalse("Loopback IPv6 leaked: $redacted", redacted.contains("loopback=::1"))
        assertFalse("pairing_token leaked: $redacted", redacted.contains("VelaSecretToken999"))
        assertFalse("token leaked: $redacted", redacted.contains("abc123XYZ"))
        assertFalse("secret leaked: $redacted", redacted.contains("top_secret_val"))
        assertFalse("key leaked: $redacted", redacted.contains("deadbeef42"))
        assertFalse("JSON token leaked: $redacted", redacted.contains("jsonSecret777"))
        assertFalse("JSON pairing_token leaked: $redacted", redacted.contains("pair888"))
        assertFalse("Bearer token leaked: $redacted", redacted.contains("eyJhbGciOiJIUzI1NiJ9"))

        // Ports, resolutions, codecs, error codes, versions, and timestamps must remain intact
        assertTrue("IPv4 port should remain intact: $redacted", redacted.contains("x.x.x.x:47890"))
        assertTrue("IPv6 port should remain intact: $redacted", redacted.contains("[xxxx::xxxx]:47890"))
        assertTrue("Resolution 2960x1848 should remain intact: $redacted", redacted.contains("2960x1848@2x"))
        assertTrue("Codec name should remain intact: $redacted", redacted.contains("codec=video/hevc"))
        assertTrue("Error code should remain intact: $redacted", redacted.contains("err=-10000"))
        assertTrue("HTTP status should remain intact: $redacted", redacted.contains("HTTP 404"))
        assertTrue("SemVer should remain intact: $redacted", redacted.contains("v0.9.1"))
        assertTrue("ISO timestamp should remain intact: $redacted", redacted.contains("2026-12-12T16:53:39.123Z"))
        assertTrue("HH:MM:SS timestamp should remain intact: $redacted", redacted.contains("16:53:39"))
    }

    @Test
    fun ringBuffer_isBoundedAndWorksWithoutAndroidContext() {
        val engine = DiagnosticLogEngine(
            maxFileBytes = 1024L,
            maxRingEntries = 5,
            clockMs = { 1_700_000_000_000L }
        )

        for (i in 1..12) {
            engine.log("Session", "I", "event-$i remote=192.168.1.$i:47890")
        }

        val lines = engine.recentLinesSnapshot()
        assertEquals(5, lines.size)
        assertTrue(lines.first().contains("event-8"))
        assertTrue(lines.last().contains("event-12"))
        assertTrue(lines.all { !it.contains("192.168.1.") && it.contains("x.x.x.x:47890") })
    }

    @Test
    fun fileRotation_boundsEachRollingFileToMaxBytes_andExportMergesHeaderAndTail() {
        val logDir = tempFolder.newFolder("logs")
        val maxBytes = 420L
        val engine = DiagnosticLogEngine(
            maxFileBytes = maxBytes,
            maxRingEntries = 64,
            clockMs = { 1_700_000_000_000L }
        )
        engine.attachDirectory(logDir)

        for (i in 1..25) {
            engine.log(
                "Display",
                "I",
                "DisplayChanged seq=$i 2960x1848@2x remote=10.10.0.5:47890 token=secret$i"
            )
        }
        assertTrue("Background writer should flush promptly", engine.flushBlocking(5_000L))

        val activeFile = File(logDir, VelaDiagnosticLog.ACTIVE_LOG_FILENAME)
        val prevFile = File(logDir, VelaDiagnosticLog.PREV_LOG_FILENAME)
        assertTrue("Active log file should exist", activeFile.isFile)
        assertTrue("Prev rotated log file should exist", prevFile.isFile)
        assertTrue(
            "Active log file (${activeFile.length()} B) must not exceed $maxBytes B",
            activeFile.length() <= maxBytes
        )
        assertTrue(
            "Prev log file (${prevFile.length()} B) must not exceed $maxBytes B",
            prevFile.length() <= maxBytes
        )

        val exportContent = engine.buildExportContent(
            linkedMapOf(
                "Vela Version" to "0.9.1 (901)",
                "Device" to "samsung SM-X910",
                "Android" to "14 (API 34)",
                "Screen" to "2960x1848 density=2.0 (320dpi)"
            )
        )

        assertTrue(exportContent.contains("=== Vela Android Diagnostics ==="))
        assertTrue(exportContent.contains("Vela Version: 0.9.1 (901)"))
        assertTrue(exportContent.contains("Device: samsung SM-X910"))
        assertTrue(exportContent.contains("Android: 14 (API 34)"))
        assertTrue(exportContent.contains("Screen: 2960x1848 density=2.0 (320dpi)"))
        assertTrue(exportContent.contains("=== Log Tail ==="))
        assertTrue(exportContent.contains("seq=25"))
        assertTrue(exportContent.contains("2960x1848@2x"))
        assertFalse("No raw IP should appear in exported tail", exportContent.contains("10.10.0.5"))
        assertFalse("No raw token should appear in exported tail", exportContent.contains("secret25"))
    }
}
