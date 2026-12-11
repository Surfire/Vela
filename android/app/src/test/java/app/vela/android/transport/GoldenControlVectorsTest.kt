package app.vela.android.transport

import android.view.Surface
import app.vela.android.session.SessionControlParser
import app.vela.android.session.SessionStateStore
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * Cross-language protocol lockstep test verifying Android Kotlin (`VelaNativeClient` &
 * `SessionControlParser`) stays 100% aligned with Rust's frozen 34 control vectors in
 * `core/vela-protocol/tests/golden_control_vectors.json`.
 */
class GoldenControlVectorsTest {

    private class CapturingBridge : VelaNativeBridge {
        var lastJson: String = ""
        override fun connect(
            endpoints: Array<String>,
            pinnedFingerprint: String,
            p2pEndpointId: String,
            p2pEnabled: Boolean,
            customRelayUrl: String,
            callback: VelaNativeCallback
        ): Long = 1L

        override fun sendControlJson(handle: Long, jsonBytes: ByteArray): Boolean {
            lastJson = String(jsonBytes, Charsets.UTF_8)
            return true
        }

        override fun sendFile(handle: Long, transferId: Long, filePath: String): Boolean = true
        override fun setDownloadDir(handle: Long, dirPath: String): Boolean = true
        override fun attachVideoSurface(handle: Long, surface: Surface): Boolean = true
        override fun detachVideoSurface(handle: Long) {}
        override fun sendFastInput(
            handle: Long,
            op: Int,
            flags: Int,
            aux: Int,
            f0: Float,
            f1: Float,
            f2: Float,
            f3: Float,
            f4: Float
        ): Boolean = true

        override fun rebindNetwork(handle: Long): Boolean = true
        override fun pollNdkTelemetry(handle: Long): LongArray? = null
        override fun disconnect(handle: Long) {}
    }

    private val noopCallback = object : VelaNativeCallback {
        override fun onConnected(remoteAddr: String, fingerprintHex: String) {}
        override fun onDisconnected(reason: String) {}
        override fun onError(error: String) {}
        override fun onControlJson(json: String) {}
        override fun onVideoFrame(gopId: Int, frameId: Int, ptsUs: Long, width: Int, height: Int, codec: Int, flags: Int, payload: ByteArray) {}
        override fun onStillFrame(gopId: Int, frameId: Int, width: Int, height: Int, format: Int, payload: ByteArray) {}
    }

    private fun loadGoldenJson(): JSONObject {
        val candidates = listOf(
            File("../../core/vela-protocol/tests/golden_control_vectors.json"),
            File("../core/vela-protocol/tests/golden_control_vectors.json"),
            File("core/vela-protocol/tests/golden_control_vectors.json")
        )
        val file = candidates.firstOrNull { it.isFile }
            ?: error("Could not locate core/vela-protocol/tests/golden_control_vectors.json from ${File(".").absolutePath}")
        return JSONObject(file.readText(Charsets.UTF_8))
    }

    @Test
    fun all39GoldenVectorsParseAndMatchKotlinClientAndHostSchemas() {
        val doc = loadGoldenJson()
        assertEquals("0.5.0", doc.getString("schema_version"))
        val vectors = doc.getJSONArray("vectors")
        assertEquals(39, vectors.length())

        val bridge = CapturingBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("127.0.0.1:47890"), "", noopCallback))

        val store = SessionStateStore()
        store.onConnected("127.0.0.1:47890", "已连接")

        var checkedClientVectors = 0
        var checkedHostVectors = 0

        for (i in 0 until vectors.length()) {
            val v = vectors.getJSONObject(i)
            val name = v.getString("name")
            val canonicalRaw = v.getString("canonical_json")
            val legacyRaw = if (v.has("legacy_json") && !v.isNull("legacy_json")) v.getString("legacy_json") else null

            when (name) {
                "hello_legacy_without_optional_auth_fields" -> {
                    val expected = JSONObject(legacyRaw!!).getJSONObject("Hello")
                    client.sendHello("Pixel 9", 1280, 2856, 2, portrait = true, hevc = true)
                    val actual = JSONObject(bridge.lastJson).getJSONObject("Hello")
                    assertEquals(expected.getInt("protocol_version"), actual.getInt("protocol_version"))
                    assertEquals(expected.getString("client_name"), actual.getString("client_name"))
                    assertEquals(expected.getInt("width"), actual.getInt("width"))
                    assertEquals(expected.getInt("height"), actual.getInt("height"))
                    assertEquals(expected.getString("orientation"), actual.getString("orientation"))
                    assertEquals(expected.getString("prefer_codec"), actual.getString("prefer_codec"))
                    checkedClientVectors++
                }
                "hello_with_pairing_token_and_client_id" -> {
                    val expected = JSONObject(canonicalRaw).getJSONObject("Hello")
                    client.sendHello(
                        clientName = "Pixel 9 Pro",
                        width = 1280,
                        height = 2856,
                        scale = 2,
                        portrait = true,
                        hevc = true,
                        pairingToken = "vela-pair-9f3a",
                        clientId = "android-pixel9"
                    )
                    val actual = JSONObject(bridge.lastJson).getJSONObject("Hello")
                    assertEquals(expected.getString("pairing_token"), actual.getString("pairing_token"))
                    assertEquals(expected.getString("client_id"), actual.getString("client_id"))
                    checkedClientVectors++
                }
                "hello_ack" -> {
                    val o = JSONObject(canonicalRaw).getJSONObject("HelloAck")
                    assertEquals(2800, o.getInt("display_width"))
                    assertEquals(1752, o.getInt("display_height"))
                    checkedHostVectors++
                }
                "set_orientation" -> {
                    val expected = JSONObject(canonicalRaw).getJSONObject("SetOrientation")
                    client.sendOrientation(portrait = false, width = 2800, height = 1260, scale = 2)
                    val actual = JSONObject(bridge.lastJson).getJSONObject("SetOrientation")
                    assertEquals(expected.getString("orientation"), actual.getString("orientation"))
                    assertEquals(expected.getInt("width"), actual.getInt("width"))
                    assertEquals(expected.getInt("height"), actual.getInt("height"))
                    assertEquals(expected.getInt("scale"), actual.getInt("scale"))
                    checkedClientVectors++
                }
                "display_changed_legacy_without_color_space" -> {
                    val parsedLegacy = SessionControlParser.parseDisplayChanged(JSONObject(legacyRaw!!).getJSONObject("DisplayChanged"))
                    val parsedCanonical = SessionControlParser.parseDisplayChanged(JSONObject(canonicalRaw).getJSONObject("DisplayChanged"))
                    assertEquals(2800, parsedLegacy.width)
                    assertEquals(1752, parsedLegacy.height)
                    assertNull(parsedLegacy.colorPrimaries)
                    assertNull(parsedLegacy.colorTransfer)
                    assertEquals(parsedLegacy, parsedCanonical)
                    checkedHostVectors++
                }
                "display_changed_with_hdr_p3" -> {
                    val parsed = SessionControlParser.parseDisplayChanged(JSONObject(canonicalRaw).getJSONObject("DisplayChanged"))
                    assertEquals(2800, parsed.width)
                    assertEquals("display_p3", parsed.colorPrimaries)
                    assertEquals("pq", parsed.colorTransfer)
                    store.onDisplayColorSpaceChanged(parsed.colorPrimaries, parsed.colorTransfer)
                    assertEquals("display_p3", store.current.negotiatedColorPrimaries)
                    assertEquals("pq", store.current.negotiatedColorTransfer)
                    checkedHostVectors++
                }
                "input_text_commit_unicode_bracketed_paste" -> {
                    val expected = JSONObject(canonicalRaw).getJSONObject("Input").getJSONObject("TextCommit")
                    client.sendTextCommit(expected.getString("text"), bracketedPasteIfMultiline = true)
                    val actual = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("TextCommit")
                    assertEquals(expected.getString("text"), actual.getString("text"))
                    assertEquals(true, actual.getBoolean("bracketed_paste_if_multiline"))
                    checkedClientVectors++
                }
                "input_pointer_button" -> {
                    val expected = JSONObject(canonicalRaw).getJSONObject("Input").getJSONObject("PointerButton")
                    client.sendPointerButton(0.5f, 0.25f, "Left", down = true, useCurrentPos = false)
                    val actual = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("PointerButton")
                    assertEquals(expected.getString("button"), actual.getString("button"))
                    assertEquals(expected.getBoolean("down"), actual.getBoolean("down"))
                    assertEquals(expected.getBoolean("use_current_pos"), actual.getBoolean("use_current_pos"))
                    checkedClientVectors++
                }
                "focus_required_notice" -> {
                    val o = JSONObject(canonicalRaw).getJSONObject("FocusRequiredNotice")
                    assertEquals("Mac keyboard active", o.getString("reason"))
                    checkedHostVectors++
                }
                "active_app_changed" -> {
                    val o = JSONObject(canonicalRaw).getJSONObject("ActiveAppChanged")
                    store.onActiveAppChanged(o.getString("bundle_id"), o.getString("app_name"), o.getBoolean("is_terminal"))
                    assertEquals("com.apple.Terminal", store.current.activeAppBundleId)
                    assertTrue(store.current.activeAppIsTerminal)
                    checkedHostVectors++
                }
                "request_keyframe" -> {
                    client.requestKeyframe()
                    assertEquals(canonicalRaw, bridge.lastJson)
                    checkedClientVectors++
                }
                "window_list_request" -> {
                    client.requestWindows()
                    assertEquals(canonicalRaw, bridge.lastJson)
                    checkedClientVectors++
                }
                "window_list_response" -> {
                    val arr = JSONObject(canonicalRaw).getJSONObject("WindowListResponse").getJSONArray("windows")
                    assertEquals(1, arr.length())
                    assertEquals(42, arr.getJSONObject(0).getInt("window_id"))
                    checkedHostVectors++
                }
                "ax_inspect_response" -> {
                    val snap = SessionControlParser.parseAxInspectResponse(JSONObject(canonicalRaw).getJSONObject("AxInspectResponse"))
                    assertTrue(snap.hasContent)
                    assertEquals("AXButton", snap.role)
                    assertEquals("Run", snap.title)
                    assertEquals("Run tests", snap.text)
                    assertEquals(listOf("AXPress"), snap.actions)
                    checkedHostVectors++
                }
                "clipboard_push" -> {
                    val expected = JSONObject(canonicalRaw).getJSONObject("ClipboardPush")
                    client.sendClipboardPush(expected.getString("text"))
                    assertEquals(expected.getString("text"), JSONObject(bridge.lastJson).getJSONObject("ClipboardPush").getString("text"))
                    checkedClientVectors++
                }
                "ping" -> {
                    val expected = JSONObject(canonicalRaw).getJSONObject("Ping")
                    client.sendPing(expected.getLong("ts_us"))
                    assertEquals(expected.getLong("ts_us"), JSONObject(bridge.lastJson).getJSONObject("Ping").getLong("ts_us"))
                    checkedClientVectors++
                }
                "pong" -> {
                    val sample = SessionControlParser.parsePong(JSONObject(canonicalRaw).getJSONObject("Pong"))
                    assertEquals(1700000000123456L, sample.tsUs)
                    assertEquals(2400L, sample.hostRttUs)
                    assertEquals(120, sample.hostFps)
                    assertEquals(38000, sample.bitrateKbps)
                    store.onPongReceived(sample, nowUs = sample.tsUs + 2400L)
                    assertEquals(2.4f, store.current.telemetry.rttMs, 0.01f)
                    checkedHostVectors++
                }
                "disconnect" -> {
                    client.sendDisconnect()
                    assertEquals(canonicalRaw, bridge.lastJson)
                    checkedClientVectors++
                }
                "screen_lock_state" -> {
                    val o = JSONObject(canonicalRaw).getJSONObject("ScreenLockState")
                    assertTrue(o.getBoolean("locked"))
                    assertEquals("alice", o.getString("suggested_username"))
                    checkedHostVectors++
                }
                "host_capabilities" -> {
                    val o = JSONObject(canonicalRaw).getJSONObject("HostCapabilities")
                    store.onHostCapabilities(
                        hostOs = o.getString("host_os"),
                        audioSupported = o.getBoolean("audio_supported"),
                        p2pEndpointId = o.getString("p2p_endpoint_id"),
                        fileTransferSupported = o.getBoolean("file_transfer_supported")
                    )
                    assertEquals("macos", store.current.hostOs)
                    assertTrue(store.current.hostAudioSupported)
                    assertTrue(store.current.hostFileTransferSupported)
                    checkedHostVectors++
                }
                "switch_space" -> {
                    client.sendSwitchSpace(-1)
                    assertEquals(-1, JSONObject(bridge.lastJson).getJSONObject("SwitchSpace").getInt("direction"))
                    checkedClientVectors++
                }
                "pinch_zoom" -> {
                    client.sendPinchZoom(0.25f, 0.5f, 0.5f)
                    val o = JSONObject(bridge.lastJson).getJSONObject("PinchZoom")
                    assertEquals(0.25, o.getDouble("scale_delta"), 0.001)
                    checkedClientVectors++
                }
                "audio_control" -> {
                    client.sendAudioControl(true)
                    assertEquals(true, JSONObject(bridge.lastJson).getJSONObject("AudioControl").getBoolean("enabled"))
                    checkedClientVectors++
                }
                "clipboard_image" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("ClipboardImage")
                    client.sendClipboardImage(exp.getString("mime"), exp.getString("data_base64"), exp.getString("content_hash"))
                    val act = JSONObject(bridge.lastJson).getJSONObject("ClipboardImage")
                    assertEquals(exp.getString("mime"), act.getString("mime"))
                    assertEquals(exp.getString("content_hash"), act.getString("content_hash"))
                    checkedClientVectors++
                }
                "file_offer" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("FileOffer")
                    client.sendFileOffer(exp.getLong("transfer_id"), exp.getString("filename"), exp.getLong("size_bytes"), exp.getString("sha256_hex"))
                    val act = JSONObject(bridge.lastJson).getJSONObject("FileOffer")
                    assertEquals(9001L, act.getLong("transfer_id"))
                    assertEquals("report.pdf", act.getString("filename"))
                    checkedClientVectors++
                }
                "file_response" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("FileResponse")
                    client.sendFileResponse(exp.getLong("transfer_id"), exp.getBoolean("accepted"), exp.getString("reason"))
                    val act = JSONObject(bridge.lastJson).getJSONObject("FileResponse")
                    assertEquals(9001L, act.getLong("transfer_id"))
                    assertTrue(act.getBoolean("accepted"))
                    checkedClientVectors++
                }
                "file_progress" -> {
                    val o = JSONObject(canonicalRaw).getJSONObject("FileProgress")
                    assertEquals(524288L, o.getLong("bytes_done"))
                    assertEquals(1048576L, o.getLong("total_bytes"))
                    checkedHostVectors++
                }
                "client_capabilities_legacy_v03" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("ClientCapabilities")
                    client.sendClientCapabilities(120, "tablet", "right", true, false, true, true)
                    val act = JSONObject(bridge.lastJson).getJSONObject("ClientCapabilities")
                    assertEquals(exp.getInt("max_refresh_hz"), act.getInt("max_refresh_hz"))
                    assertEquals(false, act.getBoolean("supports_client_mic"))
                    checkedClientVectors++
                }
                "client_capabilities_v05_hdr_and_mic" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("ClientCapabilities")
                    client.sendClientCapabilities(
                        maxRefreshHz = 120,
                        formFactor = "tablet",
                        displayPlacement = "right",
                        supportsHevc10Bit = true,
                        supportsHevc444 = true,
                        supportsClientCursor = true,
                        supportsStylus = true,
                        supportsClientMic = true,
                        colorPrimaries = "display_p3",
                        colorTransfer = "pq"
                    )
                    val act = JSONObject(bridge.lastJson).getJSONObject("ClientCapabilities")
                    assertEquals(true, act.getBoolean("supports_client_mic"))
                    assertEquals(exp.getString("color_primaries"), act.getString("color_primaries"))
                    assertEquals(exp.getString("color_transfer"), act.getString("color_transfer"))
                    checkedClientVectors++
                }
                "display_placement_control" -> {
                    client.sendDisplayPlacement("left")
                    assertEquals("left", JSONObject(bridge.lastJson).getJSONObject("DisplayPlacementControl").getString("placement"))
                    checkedClientVectors++
                }
                "refresh_rate_control" -> {
                    client.sendRefreshRate(120)
                    assertEquals(120, JSONObject(bridge.lastJson).getJSONObject("RefreshRateControl").getInt("target_hz"))
                    checkedClientVectors++
                }
                "video_quality_control" -> {
                    client.sendVideoQuality("10bit_420")
                    assertEquals("10bit_420", JSONObject(bridge.lastJson).getJSONObject("VideoQualityControl").getString("color_mode"))
                    checkedClientVectors++
                }
                "audio_mic_control_default_false" -> {
                    client.sendAudioMicControl(false)
                    assertEquals(false, JSONObject(bridge.lastJson).getJSONObject("AudioMicControl").getBoolean("mic_enabled"))
                    checkedClientVectors++
                }
                "audio_mic_control_enabled" -> {
                    client.sendAudioMicControl(true)
                    assertEquals(true, JSONObject(bridge.lastJson).getJSONObject("AudioMicControl").getBoolean("mic_enabled"))
                    checkedClientVectors++
                }
                "host_displays_update" -> {
                    val parsed = SessionControlParser.parseHostDisplaysUpdate(
                        JSONObject(canonicalRaw).getJSONObject("HostDisplaysUpdate")
                    )
                    assertEquals(2, parsed.displays.size)
                    assertEquals("virtual", parsed.displays[0].id)
                    assertEquals("虚拟副屏", parsed.displays[0].name)
                    assertTrue(parsed.displays[0].isVirtual)
                    assertEquals("primary", parsed.displays[1].id)
                    assertTrue(parsed.displays[1].isPrimary)
                    assertEquals("primary", parsed.activeDisplayId)
                    assertTrue(parsed.virtualSupported)
                    store.onHostDisplaysUpdate(parsed.displays, parsed.activeDisplayId, parsed.virtualSupported)
                    assertTrue(store.current.hostSupportsDisplaySwitch)
                    assertEquals("primary", store.current.activeDisplayId)
                    assertEquals(2, store.current.hostDisplays.size)
                    checkedHostVectors++
                }
                "display_target_control" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("DisplayTargetControl")
                    assertTrue(client.sendDisplayTarget(exp.getString("target")))
                    assertEquals(
                        exp.getString("target"),
                        JSONObject(bridge.lastJson).getJSONObject("DisplayTargetControl").getString("target")
                    )
                    checkedClientVectors++
                }
                "video_stream_control_paused" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("VideoStreamControl")
                    assertTrue(client.sendVideoStreamControl(exp.getBoolean("paused")))
                    assertEquals(
                        exp.getBoolean("paused"),
                        JSONObject(bridge.lastJson).getJSONObject("VideoStreamControl").getBoolean("paused")
                    )
                    assertTrue(client.sendVideoStreamControl(false))
                    assertEquals(
                        false,
                        JSONObject(bridge.lastJson).getJSONObject("VideoStreamControl").getBoolean("paused")
                    )
                    checkedClientVectors++
                }
                "display_thumbnails_request" -> {
                    val exp = JSONObject(canonicalRaw).getJSONObject("DisplayThumbnailsRequest")
                    assertTrue(
                        client.requestDisplayThumbnails(
                            maxWidth = exp.getInt("max_width"),
                            maxHeight = exp.getInt("max_height")
                        )
                    )
                    val act = JSONObject(bridge.lastJson).getJSONObject("DisplayThumbnailsRequest")
                    assertEquals(exp.getInt("max_width"), act.getInt("max_width"))
                    assertEquals(exp.getInt("max_height"), act.getInt("max_height"))
                    checkedClientVectors++
                }
                "display_thumbnails_response" -> {
                    val parsed = SessionControlParser.parseDisplayThumbnails(
                        JSONObject(canonicalRaw).getJSONObject("DisplayThumbnailsResponse")
                    )
                    assertEquals(1, parsed.size)
                    assertEquals("primary", parsed[0].displayId)
                    assertEquals(384, parsed[0].width)
                    assertEquals(216, parsed[0].height)
                    assertEquals("/9j/4AAQ", parsed[0].jpegBase64)
                    checkedHostVectors++
                }
                else -> {
                    assertNotNull("Unexpected golden vector $name must still parse cleanly", canonicalRaw)
                }
            }
        }

        client.disconnect()
        assertEquals(39, checkedClientVectors + checkedHostVectors)
    }
}
