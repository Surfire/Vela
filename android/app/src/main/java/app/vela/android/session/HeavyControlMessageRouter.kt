package app.vela.android.session

import org.json.JSONObject

/**
 * Heavy control-stream message variants whose JSON parsing and Base64 payload extraction MUST
 * execute completely off the Android main thread.
 */
enum class HeavyControlMessageKind {
    DISPLAY_THUMBNAILS,
    WINDOW_THUMBNAILS,
    APP_ICONS,
    CLIPBOARD_IMAGE
}

data class ParsedWindowThumbnailEntry(
    val windowId: Int,
    val width: Int,
    val height: Int,
    val jpegBase64: String
)

data class ParsedAppIconEntry(
    val bundleId: String,
    val pngBase64: String
)

data class ParsedClipboardImagePayload(
    val mime: String,
    val dataBase64: String,
    val contentHash: String
)

/**
 * O(1) prefix classifier detecting heavy control-stream JSON messages BEFORE constructing
 * `JSONObject(json)` so multi-hundred-KB Base64 payloads never touch the main thread.
 */
object ControlJsonClassifier {
    private const val MAX_LEADING_SCAN_CHARS = 96

    /**
     * Inspects only the leading externally-tagged JSON object key (e.g. `{"DisplayThumbnailsResponse":...}`).
     * Returns `null` for all lightweight control messages (`HelloAck`, `Pong`, `DisplayChanged`, etc.).
     */
    fun classifyHeavyKind(json: String): HeavyControlMessageKind? {
        val len = json.length
        if (len < 16) return null
        val scanLimit = minOf(len, MAX_LEADING_SCAN_CHARS)
        var i = 0
        while (i < scanLimit && json[i].isWhitespace()) i++
        if (i >= scanLimit || json[i] != '{') return null
        i++
        while (i < scanLimit && json[i].isWhitespace()) i++
        if (i >= scanLimit || json[i] != '"') return null
        val keyStart = i + 1
        val keyEnd = json.indexOf('"', startIndex = keyStart)
        if (keyEnd <= keyStart || keyEnd > scanLimit) return null
        val keyLen = keyEnd - keyStart
        return when {
            keyLen == KEY_DISPLAY_THUMBNAILS.length &&
                json.regionMatches(keyStart, KEY_DISPLAY_THUMBNAILS, 0, keyLen) ->
                HeavyControlMessageKind.DISPLAY_THUMBNAILS
            keyLen == KEY_WINDOW_THUMBNAILS.length &&
                json.regionMatches(keyStart, KEY_WINDOW_THUMBNAILS, 0, keyLen) ->
                HeavyControlMessageKind.WINDOW_THUMBNAILS
            keyLen == KEY_APP_ICONS.length &&
                json.regionMatches(keyStart, KEY_APP_ICONS, 0, keyLen) ->
                HeavyControlMessageKind.APP_ICONS
            keyLen == KEY_CLIPBOARD_IMAGE.length &&
                json.regionMatches(keyStart, KEY_CLIPBOARD_IMAGE, 0, keyLen) ->
                HeavyControlMessageKind.CLIPBOARD_IMAGE
            else -> null
        }
    }

    private const val KEY_DISPLAY_THUMBNAILS = "DisplayThumbnailsResponse"
    private const val KEY_WINDOW_THUMBNAILS = "WindowThumbnailsResponse"
    private const val KEY_APP_ICONS = "AppIconsResponse"
    private const val KEY_CLIPBOARD_IMAGE = "ClipboardImage"
}

/**
 * Pure JVM-testable background parser for heavy control JSON payloads.
 * Runs exclusively on a background dispatcher/executor and applies [ThumbnailRequestBudget] caps
 * before any Base64 or Bitmap decoding runs.
 */
object HeavyControlPayloadParser {
    /**
     * Parses `DisplayThumbnailsResponse` off-main-thread and enforces [budget] on item count and
     * encoded byte volume.
     */
    fun parseDisplayThumbnails(
        json: String,
        budget: ThumbnailRequestBudget
    ): List<DisplayThumbnailPayload> {
        val root = JSONObject(json)
        val obj = root.optJSONObject("DisplayThumbnailsResponse") ?: return emptyList()
        val raw = SessionControlParser.parseDisplayThumbnails(obj)
        return ThumbnailRequestBudgeter.enforceResponseBudget(raw, budget) { it.jpegBase64.length }
    }

    /**
     * Parses `WindowThumbnailsResponse` off-main-thread and enforces [budget] on item count and
     * encoded byte volume.
     */
    fun parseWindowThumbnails(
        json: String,
        budget: ThumbnailRequestBudget
    ): List<ParsedWindowThumbnailEntry> {
        val root = JSONObject(json)
        val arr = root.optJSONObject("WindowThumbnailsResponse")?.optJSONArray("thumbnails")
            ?: return emptyList()
        if (arr.length() == 0) return emptyList()
        val parsed = ArrayList<ParsedWindowThumbnailEntry>(arr.length())
        for (i in 0 until arr.length()) {
            val item = arr.optJSONObject(i) ?: continue
            val winId = item.optInt("window_id", -1)
            val jpegBase64 = item.optString("jpeg_base64", "").trim()
            if (winId <= 0 || jpegBase64.isEmpty()) continue
            parsed.add(
                ParsedWindowThumbnailEntry(
                    windowId = winId,
                    width = item.optInt("width", 0).coerceAtLeast(0),
                    height = item.optInt("height", 0).coerceAtLeast(0),
                    jpegBase64 = jpegBase64
                )
            )
        }
        return ThumbnailRequestBudgeter.enforceResponseBudget(parsed, budget) { it.jpegBase64.length }
    }

    /**
     * Parses `AppIconsResponse` off-main-thread and enforces [budget] on item count and
     * encoded byte volume.
     */
    fun parseAppIcons(
        json: String,
        budget: ThumbnailRequestBudget
    ): List<ParsedAppIconEntry> {
        val root = JSONObject(json)
        val arr = root.optJSONObject("AppIconsResponse")?.optJSONArray("icons")
            ?: return emptyList()
        if (arr.length() == 0) return emptyList()
        val parsed = ArrayList<ParsedAppIconEntry>(arr.length())
        for (i in 0 until arr.length()) {
            val item = arr.optJSONObject(i) ?: continue
            val bundleId = item.optString("bundle_id", "").trim()
            val pngBase64 = item.optString("png_base64", "").trim()
            if (bundleId.isEmpty() || pngBase64.isEmpty()) continue
            parsed.add(ParsedAppIconEntry(bundleId = bundleId, pngBase64 = pngBase64))
        }
        return ThumbnailRequestBudgeter.enforceResponseBudget(parsed, budget) { it.pngBase64.length }
    }

    /**
     * Parses `ClipboardImage` off-main-thread while enforcing a maximum Base64 character ceiling
     * before handing off to `VelaClipboardBridge`.
     */
    fun parseClipboardImage(
        json: String,
        maxBase64Chars: Int = DEFAULT_MAX_CLIPBOARD_BASE64_CHARS
    ): ParsedClipboardImagePayload? {
        val root = JSONObject(json)
        val obj = root.optJSONObject("ClipboardImage") ?: return null
        val dataBase64 = obj.optString("data_base64", "").trim()
        if (dataBase64.isEmpty() || dataBase64.length > maxBase64Chars) return null
        return ParsedClipboardImagePayload(
            mime = obj.optString("mime", "image/png").trim().ifEmpty { "image/png" },
            dataBase64 = dataBase64,
            contentHash = obj.optString("content_hash", "").trim()
        )
    }

    const val DEFAULT_MAX_CLIPBOARD_BASE64_CHARS = ((1_258_291 + 2) / 3) * 4 + 1024
}

/**
 * Pure JVM-testable control-message routing helper guaranteeing that heavy control payloads are
 * dispatched to [onHeavyOffMain] (background executor/dispatcher) while lightweight messages go
 * to [onLightMain] — never constructing `JSONObject(json)` on the main thread for heavy payloads.
 */
object ControlMessageRouter {
    fun route(
        json: String,
        onHeavyOffMain: (HeavyControlMessageKind, String) -> Unit,
        onLightMain: (String) -> Unit
    ) {
        val heavyKind = ControlJsonClassifier.classifyHeavyKind(json)
        if (heavyKind != null) {
            onHeavyOffMain(heavyKind, json)
        } else {
            onLightMain(json)
        }
    }
}
