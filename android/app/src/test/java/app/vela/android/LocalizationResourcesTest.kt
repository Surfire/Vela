package app.vela.android

import android.content.Context
import android.content.res.Configuration
import androidx.test.core.app.ApplicationProvider
import app.vela.android.prefs.HomeHostHierarchy
import app.vela.android.prefs.SavedVelaHost
import app.vela.android.transport.DiscoveredVelaHost
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.File
import java.util.Locale
import javax.xml.parsers.DocumentBuilderFactory

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class LocalizationResourcesTest {

    private fun localizedContext(locale: Locale): Context {
        val base = ApplicationProvider.getApplicationContext<Context>()
        val config = Configuration(base.resources.configuration)
        config.setLocale(locale)
        return base.createConfigurationContext(config)
    }

    private fun findResDir(): File {
        val candidates = listOf(
            File("src/main/res"),
            File("app/src/main/res"),
            File("android/app/src/main/res")
        )
        return candidates.firstOrNull { it.isDirectory }
            ?: error("Could not locate android/app/src/main/res from working directory ${File(".").absolutePath}")
    }

    private fun parseStringsXml(file: File): LinkedHashMap<String, String> {
        val doc = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file)
        val nodes = doc.getElementsByTagName("string")
        val map = LinkedHashMap<String, String>()
        for (i in 0 until nodes.length) {
            val node = nodes.item(i)
            val name = node.attributes?.getNamedItem("name")?.nodeValue ?: continue
            assertFalse("Duplicate string key '$name' in ${file.path}", map.containsKey(name))
            map[name] = node.textContent.orEmpty()
        }
        return map
    }

    private fun extractFormatSpecifiers(value: String): List<String> {
        val regex = Regex("%(\\d+\\$)?[-#+ 0,(]*\\d*(\\.\\d+)?[a-zA-Z]")
        return regex.findAll(value)
            .map { it.value }
            .filter { it != "%%" }
            .toList()
            .sorted()
    }

    @Test
    fun englishAndSimplifiedChineseStringResourcesHaveExactKeyAndFormatParity() {
        val resDir = findResDir()
        val enFile = File(resDir, "values/strings.xml")
        val zhFile = File(resDir, "values-zh/strings.xml")

        assertTrue("Missing default English strings.xml at ${enFile.absolutePath}", enFile.isFile)
        assertTrue("Missing Simplified Chinese strings.xml at ${zhFile.absolutePath}", zhFile.isFile)

        val enStrings = parseStringsXml(enFile)
        val zhStrings = parseStringsXml(zhFile)

        assertTrue("Expected substantial localized string catalog", enStrings.size >= 300)
        assertEquals(
            "Key set mismatch between values/strings.xml and values-zh/strings.xml",
            enStrings.keys,
            zhStrings.keys
        )

        val enCtx = localizedContext(Locale.ENGLISH)
        val zhCtx = localizedContext(Locale.SIMPLIFIED_CHINESE)
        val pkg = enCtx.packageName

        for ((key, enRaw) in enStrings) {
            val zhRaw = zhStrings.getValue(key)
            assertTrue("English value for '$key' must not be blank", enRaw.isNotBlank())
            assertTrue("Simplified Chinese value for '$key' must not be blank", zhRaw.isNotBlank())
            assertEquals(
                "Format specifiers mismatch for key '$key': en='$enRaw' vs zh='$zhRaw'",
                extractFormatSpecifiers(enRaw),
                extractFormatSpecifiers(zhRaw)
            )

            val resId = enCtx.resources.getIdentifier(key, "string", pkg)
            assertTrue("Resource ID not found for '$key'", resId != 0)
            assertTrue("Resolved English string blank for '$key'", enCtx.getString(resId).isNotBlank())
            assertTrue("Resolved Chinese string blank for '$key'", zhCtx.getString(resId).isNotBlank())
        }
    }

    @Test
    fun defaultEnglishAndSimplifiedChineseResolveDistinctUserFacingCopy() {
        val enCtx = localizedContext(Locale.ENGLISH)
        val zhCtx = localizedContext(Locale.SIMPLIFIED_CHINESE)

        assertEquals("Vela", enCtx.getString(R.string.app_name))
        assertEquals("Vela", zhCtx.getString(R.string.app_name))

        assertEquals("Online on LAN", enCtx.getString(R.string.home_status_online_lan))
        assertEquals("局域网在线", zhCtx.getString(R.string.home_status_online_lan))

        assertNotEquals(
            enCtx.getString(R.string.service_notif_title),
            zhCtx.getString(R.string.service_notif_title)
        )
        assertNotEquals(
            enCtx.getString(R.string.overlay_more_advanced_settings),
            zhCtx.getString(R.string.overlay_more_advanced_settings)
        )

        val fp = "a".repeat(64)
        val host = SavedVelaHost(
            id = "host-1",
            name = "Studio Mac",
            lanIp = "192.168.1.20",
            remoteIp = "",
            fingerprint = fp,
            preferredDisplayTarget = "virtual"
        )
        val discovered = DiscoveredVelaHost(
            serviceName = "StudioMac",
            hostName = "Studio Mac",
            lanIp = "192.168.1.20",
            tailscaleIp = "",
            port = 47890,
            fingerprintPrefix = fp.take(16),
            fullFingerprint = fp,
            hostOs = "macos"
        )
        val card = HomeHostHierarchy.resolveHostCard(
            host = host,
            discoveredHosts = listOf(discovered),
            hasCachedPreview = false
        )
        assertEquals("Online on LAN", enCtx.getString(card.statusBadgeLabelRes))
        assertEquals("局域网在线", zhCtx.getString(card.statusBadgeLabelRes))
        assertEquals("Virtual Display", card.lastDisplayLabel?.resolve(enCtx))
        assertEquals("虚拟副屏", card.lastDisplayLabel?.resolve(zhCtx))
    }
}
