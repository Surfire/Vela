package app.vela.android.session

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

class HeavyControlMessageRouterTest {

    @Test
    fun classifiesHeavyControlMessagesInO1AndKeepsLightMessagesOnMainRoute() {
        assertEquals(
            HeavyControlMessageKind.DISPLAY_THUMBNAILS,
            ControlJsonClassifier.classifyHeavyKind("""{"DisplayThumbnailsResponse":{"thumbnails":[]}}""")
        )
        assertEquals(
            HeavyControlMessageKind.WINDOW_THUMBNAILS,
            ControlJsonClassifier.classifyHeavyKind("""  { "WindowThumbnailsResponse" : {"thumbnails":[]} }""")
        )
        assertEquals(
            HeavyControlMessageKind.APP_ICONS,
            ControlJsonClassifier.classifyHeavyKind("""{"AppIconsResponse":{"icons":[]}}""")
        )
        assertEquals(
            HeavyControlMessageKind.CLIPBOARD_IMAGE,
            ControlJsonClassifier.classifyHeavyKind("""{"ClipboardImage":{"mime":"image/png","data_base64":"AAAA"}}""")
        )

        // Lightweight messages must return null so they stay on the fast light route
        assertNull(ControlJsonClassifier.classifyHeavyKind("""{"HelloAck":{"display_width":1920,"display_height":1080}}"""))
        assertNull(ControlJsonClassifier.classifyHeavyKind("""{"Pong":{"ts_us":100,"rtt_us":10,"fps":120,"bitrate_kbps":5000}}"""))
        assertNull(ControlJsonClassifier.classifyHeavyKind("""{"ClipboardPush":{"text":"DisplayThumbnailsResponse"}}"""))
        assertNull(ControlJsonClassifier.classifyHeavyKind("""{"WindowListResponse":{"windows":[]}}"""))
        assertNull(ControlJsonClassifier.classifyHeavyKind(""""Disconnect""""))
    }

    @Test
    fun routesHeavyJsonParsingOffCallingThreadAndEnforcesPayloadBudgets() {
        val bgExecutor = Executors.newSingleThreadExecutor { r -> Thread(r, "test-heavy-bg") }
        try {
            val mainThread = Thread.currentThread()
            val parsedThreadName = AtomicReference<String>()
            val parsedThread = AtomicReference<Thread>()
            val parsedResult = AtomicReference<List<DisplayThumbnailPayload>>()
            val lightCount = AtomicReference(0)
            val latch = CountDownLatch(1)

            val thumbsArray = JSONArray().apply {
                put(JSONObject().put("display_id", "virtual").put("width", 480).put("height", 270).put("jpeg_base64", "A".repeat(400)))
                put(JSONObject().put("display_id", "primary").put("width", 480).put("height", 270).put("jpeg_base64", "B".repeat(400)))
                put(JSONObject().put("display_id", "secondary").put("width", 480).put("height", 270).put("jpeg_base64", "C".repeat(400)))
            }
            val heavyJson = JSONObject()
                .put("DisplayThumbnailsResponse", JSONObject().put("thumbnails", thumbsArray))
                .toString()

            val budget = ThumbnailRequestBudget(
                maxItems = 2,
                maxWidth = 480,
                maxHeight = 480,
                maxTotalEncodedBytes = 900L,
                maxSingleEntryEncodedBytes = 500L
            )

            ControlMessageRouter.route(
                json = heavyJson,
                onHeavyOffMain = { kind, raw ->
                    assertEquals(HeavyControlMessageKind.DISPLAY_THUMBNAILS, kind)
                    bgExecutor.execute {
                        parsedThreadName.set(Thread.currentThread().name)
                        parsedThread.set(Thread.currentThread())
                        parsedResult.set(HeavyControlPayloadParser.parseDisplayThumbnails(raw, budget))
                        latch.countDown()
                    }
                },
                onLightMain = {
                    lightCount.set(lightCount.get() + 1)
                }
            )

            assertTrue(latch.await(5, TimeUnit.SECONDS))
            assertEquals(0, lightCount.get())
            assertEquals("test-heavy-bg", parsedThreadName.get())
            assertNotEquals(mainThread, parsedThread.get())
            // Item cap (2) + total encoded byte budget (900) accepts first 2 entries (800 bytes) and drops 3rd
            val items = parsedResult.get()
            assertEquals(2, items.size)
            assertEquals("virtual", items[0].displayId)
            assertEquals("primary", items[1].displayId)
        } finally {
            bgExecutor.shutdownNow()
        }
    }

    @Test
    fun parsesWindowThumbnailsAppIconsAndClipboardImageWithCaps() {
        val winBudget = ThumbnailRequestBudget(
            maxItems = 2,
            maxWidth = 360,
            maxHeight = 260,
            maxTotalEncodedBytes = 600L,
            maxSingleEntryEncodedBytes = 350L
        )
        val winJson = JSONObject().put(
            "WindowThumbnailsResponse",
            JSONObject().put(
                "thumbnails",
                JSONArray().apply {
                    put(JSONObject().put("window_id", 10).put("width", 320).put("height", 200).put("jpeg_base64", "X".repeat(400))) // exceeds single-entry cap -> skipped
                    put(JSONObject().put("window_id", 11).put("width", 320).put("height", 200).put("jpeg_base64", "Y".repeat(300)))
                    put(JSONObject().put("window_id", 12).put("width", 320).put("height", 200).put("jpeg_base64", "Z".repeat(250)))
                    put(JSONObject().put("window_id", 13).put("width", 320).put("height", 200).put("jpeg_base64", "W".repeat(100))) // exceeds maxItems=2
                }
            )
        ).toString()

        val wins = HeavyControlPayloadParser.parseWindowThumbnails(winJson, winBudget)
        assertEquals(listOf(11, 12), wins.map { it.windowId })

        val iconBudget = ThumbnailRequestBudget(
            maxItems = 2,
            maxWidth = 96,
            maxHeight = 96,
            maxTotalEncodedBytes = 500L,
            maxSingleEntryEncodedBytes = 300L
        )
        val iconJson = JSONObject().put(
            "AppIconsResponse",
            JSONObject().put(
                "icons",
                JSONArray().apply {
                    put(JSONObject().put("bundle_id", "com.apple.Terminal").put("png_base64", "iVBORw0KGgo="))
                    put(JSONObject().put("bundle_id", "").put("png_base64", "iVBORw0KGgo="))
                    put(JSONObject().put("bundle_id", "com.microsoft.VSCode").put("png_base64", "iVBORw0KGgo="))
                }
            )
        ).toString()
        val icons = HeavyControlPayloadParser.parseAppIcons(iconJson, iconBudget)
        assertEquals(listOf("com.apple.Terminal", "com.microsoft.VSCode"), icons.map { it.bundleId })

        val clipJson = JSONObject().put(
            "ClipboardImage",
            JSONObject()
                .put("mime", "image/png")
                .put("data_base64", "iVBORw0KGgo=")
                .put("content_hash", "abc123")
        ).toString()
        val parsedClip = HeavyControlPayloadParser.parseClipboardImage(clipJson, maxBase64Chars = 64)
        assertNotNull(parsedClip)
        assertEquals("image/png", parsedClip?.mime)
        assertEquals("iVBORw0KGgo=", parsedClip?.dataBase64)
        assertEquals("abc123", parsedClip?.contentHash)

        // Oversized clipboard image is rejected before allocating Base64 decode buffer
        assertNull(HeavyControlPayloadParser.parseClipboardImage(clipJson, maxBase64Chars = 4))
    }
}
