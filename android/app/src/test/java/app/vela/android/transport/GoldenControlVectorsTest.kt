package app.vela.android.transport

import android.view.Surface
import app.vela.android.input.GamepadButtons
import app.vela.android.input.GamepadSnapshot
import app.vela.android.input.GamepadTargetKind
import app.vela.android.session.SessionControlParser
import app.vela.android.session.SessionStateStore
import org.json.JSONObject
import org.json.JSONTokener
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File

/**
 * Cross-language protocol lockstep test verifying Android Kotlin (`VelaNativeClient` &
 * `SessionControlParser`) stays 100% aligned with Rust's frozen control vectors in
 * `core/vela-protocol/tests/golden_control_vectors.json` across all 60 `ControlMessage`
 * discriminants (`0..59`) and all 8 `InputEvent` variants.
 */
class GoldenControlVectorsTest {

    companion object {
        private val EXPECTED_DISCRIMINANTS: Map<String, Int> = mapOf(
            "Hello" to 0,
            "HelloAck" to 1,
            "SetOrientation" to 2,
            "DisplayChanged" to 3,
            "Input" to 4,
            "FocusRequiredNotice" to 5,
            "ActiveAppChanged" to 6,
            "RequestKeyframe" to 7,
            "WindowListRequest" to 8,
            "WindowListResponse" to 9,
            "PullWindow" to 10,
            "ReturnWindow" to 11,
            "AxInspectRequest" to 12,
            "AxInspectResponse" to 13,
            "ClipboardPush" to 14,
            "Ping" to 15,
            "Pong" to 16,
            "Disconnect" to 17,
            "ReturnAllWindows" to 18,
            "FocusWindow" to 19,
            "AppIconsResponse" to 20,
            "TextInputFocus" to 21,
            "WindowThumbnailsRequest" to 22,
            "WindowThumbnailsResponse" to 23,
            "ScreenLockState" to 24,
            "HostCapabilities" to 25,
            "SwitchSpace" to 26,
            "PinchZoom" to 27,
            "AudioControl" to 28,
            "ClipboardImage" to 29,
            "FileOffer" to 30,
            "FileResponse" to 31,
            "FileProgress" to 32,
            "ClientCapabilities" to 33,
            "DisplayPlacementControl" to 34,
            "RefreshRateControl" to 35,
            "VideoQualityControl" to 36,
            "AudioMicControl" to 37,
            "HostDisplaysUpdate" to 38,
            "DisplayTargetControl" to 39,
            "VideoStreamControl" to 40,
            "DisplayThumbnailsRequest" to 41,
            "DisplayThumbnailsResponse" to 42,
            "GamepadConnect" to 43,
            "GamepadDisconnect" to 44,
            "GamepadStatus" to 45,
            "GamepadRumble" to 46,
            "SnapshotRequest" to 47,
            "AxTreeRequest" to 48,
            "AxTreeResponse" to 49,
            "AxActionRequest" to 50,
            "AxActionResponse" to 51,
            "AgentError" to 52,
            "GuideOverlay" to 53,
            "LiveSessionControl" to 54,
            "LiveSessionEvent" to 55,
            "WindowLocationsRequest" to 56,
            "WindowLocationsResponse" to 57,
            "MoveWindowToDisplay" to 58,
            "RtcMediaCapabilities" to 59
        )

        private val ALL_8_INPUT_VARIANTS: Set<String> = setOf(
            "PointerMove",
            "PointerDelta",
            "PointerButton",
            "Scroll",
            "Key",
            "TextCommit",
            "SemanticTap",
            "ConfirmFocusBorrow"
        )
    }

    private data class FastInputCall(
        val op: Int,
        val flags: Int,
        val aux: Int,
        val f0: Float,
        val f1: Float,
        val f2: Float,
        val f3: Float,
        val f4: Float
    )

    private class CapturingBridge : VelaNativeBridge {
        var lastJson: String = ""
        var lastFastInput: FastInputCall? = null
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
        ): Boolean {
            lastFastInput = FastInputCall(op, flags, aux, f0, f1, f2, f3, f4)
            return true
        }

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

    private fun JSONObject.optNullableString(key: String): String? =
        if (has(key) && !isNull(key)) optString(key) else null

    private fun verifyControlVector(
        name: String,
        canonicalRaw: String,
        legacyRaw: String?,
        expectedDiscriminant: Int?,
        client: VelaNativeClient,
        bridge: CapturingBridge,
        store: SessionStateStore,
        seenDiscriminants: MutableSet<Int>,
        seenInputVariants: MutableSet<String>
    ) {
        val parsedTop = JSONTokener(canonicalRaw).nextValue()
        val variantName: String
        val payloadObj: JSONObject?
        when (parsedTop) {
            is String -> {
                variantName = parsedTop
                payloadObj = null
            }
            is JSONObject -> {
                val keys = parsedTop.keys().asSequence().toList()
                assertEquals("Vector '$name' must have a single top-level variant key", 1, keys.size)
                variantName = keys.single()
                payloadObj = parsedTop.optJSONObject(variantName)
            }
            else -> {
                fail("Vector '$name' has unsupported top-level JSON type: $parsedTop")
                return
            }
        }

        val frozenDiscriminant: Int = EXPECTED_DISCRIMINANTS[variantName]
            ?: throw AssertionError("Unknown ControlMessage variant '$variantName' in vector '$name'")
        if (expectedDiscriminant != null) {
            assertEquals("Discriminant mismatch for '$name' ($variantName)", frozenDiscriminant, expectedDiscriminant)
        }
        seenDiscriminants.add(frozenDiscriminant)

        when (variantName) {
            "Hello" -> {
                val exp = payloadObj!!
                val pairingToken = exp.optNullableString("pairing_token")
                val clientId = exp.optNullableString("client_id")
                assertTrue(
                    client.sendHello(
                        clientName = exp.getString("client_name"),
                        width = exp.getInt("width"),
                        height = exp.getInt("height"),
                        scale = exp.getInt("scale"),
                        portrait = exp.getString("orientation") == "Portrait",
                        hevc = exp.getString("prefer_codec") == "Hevc",
                        pairingToken = pairingToken,
                        clientId = clientId
                    )
                )
                val actual = JSONObject(bridge.lastJson).getJSONObject("Hello")
                assertEquals(exp.getInt("protocol_version"), actual.getInt("protocol_version"))
                assertEquals(exp.getString("client_name"), actual.getString("client_name"))
                assertEquals(exp.getInt("width"), actual.getInt("width"))
                assertEquals(exp.getInt("height"), actual.getInt("height"))
                assertEquals(exp.getInt("scale"), actual.getInt("scale"))
                assertEquals(exp.getString("orientation"), actual.getString("orientation"))
                assertEquals(exp.getString("prefer_codec"), actual.getString("prefer_codec"))
                if (pairingToken != null) {
                    assertEquals(pairingToken, actual.getString("pairing_token"))
                } else {
                    assertFalse(actual.has("pairing_token"))
                }
                if (clientId != null) {
                    assertEquals(clientId, actual.getString("client_id"))
                } else {
                    assertFalse(actual.has("client_id"))
                }
                if (legacyRaw != null) {
                    val legacy = JSONObject(legacyRaw).getJSONObject("Hello")
                    assertEquals(legacy.getString("client_name"), actual.getString("client_name"))
                }
            }
            "HelloAck" -> {
                val o = payloadObj!!
                assertTrue(o.getInt("protocol_version") >= 1)
                assertTrue(o.getString("host_name").isNotEmpty())
                assertTrue(o.getInt("display_width") > 0)
                assertTrue(o.getInt("display_height") > 0)
                assertTrue(o.getInt("scale") >= 1)
                assertTrue(o.getString("orientation") in setOf("Portrait", "Landscape"))
                assertTrue(o.getString("active_codec") in setOf("Hevc", "H264"))
            }
            "SetOrientation" -> {
                val exp = payloadObj!!
                assertTrue(
                    client.sendOrientation(
                        portrait = exp.getString("orientation") == "Portrait",
                        width = exp.getInt("width"),
                        height = exp.getInt("height"),
                        scale = exp.getInt("scale")
                    )
                )
                val actual = JSONObject(bridge.lastJson).getJSONObject("SetOrientation")
                assertEquals(exp.getString("orientation"), actual.getString("orientation"))
                assertEquals(exp.getInt("width"), actual.getInt("width"))
                assertEquals(exp.getInt("height"), actual.getInt("height"))
                assertEquals(exp.getInt("scale"), actual.getInt("scale"))
            }
            "DisplayChanged" -> {
                val exp = payloadObj!!
                val parsedCanonical = SessionControlParser.parseDisplayChanged(exp)
                assertEquals(exp.getInt("width"), parsedCanonical.width)
                assertEquals(exp.getInt("height"), parsedCanonical.height)
                assertEquals(exp.getInt("scale"), parsedCanonical.scale)
                assertEquals(exp.getString("orientation"), parsedCanonical.orientation)
                assertEquals(exp.optNullableString("color_primaries"), parsedCanonical.colorPrimaries)
                assertEquals(exp.optNullableString("color_transfer"), parsedCanonical.colorTransfer)
                if (legacyRaw != null) {
                    val parsedLegacy = SessionControlParser.parseDisplayChanged(JSONObject(legacyRaw).getJSONObject("DisplayChanged"))
                    assertEquals(parsedCanonical, parsedLegacy)
                }
                store.onDisplayColorSpaceChanged(parsedCanonical.colorPrimaries, parsedCanonical.colorTransfer)
                assertEquals(parsedCanonical.colorPrimaries, store.current.negotiatedColorPrimaries)
                assertEquals(parsedCanonical.colorTransfer, store.current.negotiatedColorTransfer)
            }
            "Input" -> {
                val inputObj = payloadObj!!
                val inputKeys = inputObj.keys().asSequence().toList()
                assertEquals("Input vector '$name' must have a single variant key", 1, inputKeys.size)
                val inputVariant = inputKeys.single()
                val body = inputObj.getJSONObject(inputVariant)
                seenInputVariants.add(inputVariant)
                when (inputVariant) {
                    "PointerMove" -> {
                        client.sendPointerMove(body.getDouble("x_norm").toFloat(), body.getDouble("y_norm").toFloat())
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("PointerMove")
                        assertEquals(body.getDouble("x_norm"), act.getDouble("x_norm"), 0.001)
                        assertEquals(body.getDouble("y_norm"), act.getDouble("y_norm"), 0.001)
                    }
                    "PointerDelta" -> {
                        client.sendPointerDelta(body.getDouble("dx").toFloat(), body.getDouble("dy").toFloat())
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("PointerDelta")
                        assertEquals(body.getDouble("dx"), act.getDouble("dx"), 0.001)
                        assertEquals(body.getDouble("dy"), act.getDouble("dy"), 0.001)
                    }
                    "PointerButton" -> {
                        client.sendPointerButton(
                            xNorm = body.getDouble("x_norm").toFloat(),
                            yNorm = body.getDouble("y_norm").toFloat(),
                            button = body.getString("button"),
                            down = body.getBoolean("down"),
                            useCurrentPos = body.getBoolean("use_current_pos")
                        )
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("PointerButton")
                        assertEquals(body.getDouble("x_norm"), act.getDouble("x_norm"), 0.001)
                        assertEquals(body.getDouble("y_norm"), act.getDouble("y_norm"), 0.001)
                        assertEquals(body.getString("button"), act.getString("button"))
                        assertEquals(body.getBoolean("down"), act.getBoolean("down"))
                        assertEquals(body.getBoolean("use_current_pos"), act.getBoolean("use_current_pos"))
                    }
                    "Scroll" -> {
                        client.sendScroll(
                            xNorm = body.getDouble("x_norm").toFloat(),
                            yNorm = body.getDouble("y_norm").toFloat(),
                            dx = body.getDouble("dx").toFloat(),
                            dy = body.getDouble("dy").toFloat(),
                            phase = body.getString("phase")
                        )
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("Scroll")
                        assertEquals(body.getDouble("x_norm"), act.getDouble("x_norm"), 0.001)
                        assertEquals(body.getDouble("y_norm"), act.getDouble("y_norm"), 0.001)
                        assertEquals(body.getDouble("dx"), act.getDouble("dx"), 0.001)
                        assertEquals(body.getDouble("dy"), act.getDouble("dy"), 0.001)
                        assertEquals(body.getString("phase"), act.getString("phase"))
                    }
                    "Key" -> {
                        client.sendKey(
                            macKeycode = body.getInt("mac_keycode"),
                            modifiers = body.getInt("modifiers"),
                            down = body.getBoolean("down")
                        )
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("Key")
                        assertEquals(body.getInt("mac_keycode"), act.getInt("mac_keycode"))
                        assertEquals(body.getInt("modifiers"), act.getInt("modifiers"))
                        assertEquals(body.getBoolean("down"), act.getBoolean("down"))
                    }
                    "TextCommit" -> {
                        client.sendTextCommit(
                            text = body.getString("text"),
                            bracketedPasteIfMultiline = body.getBoolean("bracketed_paste_if_multiline")
                        )
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("TextCommit")
                        assertEquals(body.getString("text"), act.getString("text"))
                        assertEquals(body.getBoolean("bracketed_paste_if_multiline"), act.getBoolean("bracketed_paste_if_multiline"))
                    }
                    "SemanticTap" -> {
                        client.sendSemanticTap(body.getDouble("x_norm").toFloat(), body.getDouble("y_norm").toFloat())
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("SemanticTap")
                        assertEquals(body.getDouble("x_norm"), act.getDouble("x_norm"), 0.001)
                        assertEquals(body.getDouble("y_norm"), act.getDouble("y_norm"), 0.001)
                    }
                    "ConfirmFocusBorrow" -> {
                        client.sendConfirmFocusBorrow(
                            xNorm = body.getDouble("x_norm").toFloat(),
                            yNorm = body.getDouble("y_norm").toFloat(),
                            button = body.getString("button")
                        )
                        val act = JSONObject(bridge.lastJson).getJSONObject("Input").getJSONObject("ConfirmFocusBorrow")
                        assertEquals(body.getDouble("x_norm"), act.getDouble("x_norm"), 0.001)
                        assertEquals(body.getDouble("y_norm"), act.getDouble("y_norm"), 0.001)
                        assertEquals(body.getString("button"), act.getString("button"))
                    }
                    else -> fail("Unhandled InputEvent variant '$inputVariant' in vector '$name'")
                }
            }
            "FocusRequiredNotice" -> {
                val o = payloadObj!!
                assertTrue(o.getString("reason").isNotEmpty())
                assertTrue(o.has("x_norm") && o.has("y_norm"))
            }
            "ActiveAppChanged" -> {
                val o = payloadObj!!
                store.onActiveAppChanged(o.getString("bundle_id"), o.getString("app_name"), o.getBoolean("is_terminal"))
                assertEquals(o.getString("bundle_id"), store.current.activeAppBundleId)
                assertEquals(o.getString("app_name"), store.current.activeAppName)
                assertEquals(o.getBoolean("is_terminal"), store.current.activeAppIsTerminal)
            }
            "RequestKeyframe" -> {
                assertTrue(client.requestKeyframe())
                assertEquals(canonicalRaw, bridge.lastJson)
            }
            "WindowListRequest" -> {
                assertTrue(client.requestWindows())
                assertEquals(canonicalRaw, bridge.lastJson)
            }
            "WindowListResponse" -> {
                val arr = payloadObj!!.getJSONArray("windows")
                assertTrue(arr.length() >= 1)
                val first = arr.getJSONObject(0)
                assertTrue(first.has("window_id") && first.has("app_name") && first.has("bundle_id") && first.has("title"))
            }
            "PullWindow" -> {
                val exp = payloadObj!!
                assertTrue(client.pullWindow(exp.getInt("window_id")))
                assertEquals(exp.getInt("window_id"), JSONObject(bridge.lastJson).getJSONObject("PullWindow").getInt("window_id"))
            }
            "ReturnWindow" -> {
                val exp = payloadObj!!
                assertTrue(client.returnWindow(exp.getInt("window_id")))
                assertEquals(exp.getInt("window_id"), JSONObject(bridge.lastJson).getJSONObject("ReturnWindow").getInt("window_id"))
            }
            "AxInspectRequest" -> {
                val exp = payloadObj!!
                assertTrue(client.inspectAx(exp.getDouble("x_norm").toFloat(), exp.getDouble("y_norm").toFloat()))
                val act = JSONObject(bridge.lastJson).getJSONObject("AxInspectRequest")
                assertEquals(exp.getDouble("x_norm"), act.getDouble("x_norm"), 0.001)
                assertEquals(exp.getDouble("y_norm"), act.getDouble("y_norm"), 0.001)
            }
            "AxInspectResponse" -> {
                val exp = payloadObj!!
                val snap = SessionControlParser.parseAxInspectResponse(exp)
                assertTrue(snap.hasContent)
                assertEquals(exp.getString("role"), snap.role)
                assertEquals(exp.getString("title"), snap.title)
                assertEquals(exp.getString("text"), snap.text)
                assertEquals(exp.getJSONArray("actions").length(), snap.actions.size)
            }
            "ClipboardPush" -> {
                val exp = payloadObj!!
                assertTrue(client.sendClipboardPush(exp.getString("text")))
                assertEquals(exp.getString("text"), JSONObject(bridge.lastJson).getJSONObject("ClipboardPush").getString("text"))
            }
            "Ping" -> {
                val exp = payloadObj!!
                assertTrue(client.sendPing(exp.getLong("ts_us")))
                assertEquals(exp.getLong("ts_us"), JSONObject(bridge.lastJson).getJSONObject("Ping").getLong("ts_us"))
            }
            "Pong" -> {
                val exp = payloadObj!!
                val sample = SessionControlParser.parsePong(exp)
                assertEquals(exp.getLong("ts_us"), sample.tsUs)
                assertEquals(exp.getLong("rtt_us"), sample.hostRttUs)
                assertEquals(exp.getInt("fps"), sample.hostFps)
                assertEquals(exp.getInt("bitrate_kbps"), sample.bitrateKbps)
                store.onPongReceived(sample, nowUs = sample.tsUs + sample.hostRttUs)
                assertEquals(sample.hostRttUs / 1000f, store.current.telemetry.rttMs, 0.01f)
            }
            "Disconnect" -> {
                assertTrue(client.sendDisconnect())
                assertEquals(canonicalRaw, bridge.lastJson)
            }
            "ReturnAllWindows" -> {
                assertTrue(client.returnAllWindows())
                assertEquals(canonicalRaw, bridge.lastJson)
            }
            "FocusWindow" -> {
                val exp = payloadObj!!
                assertTrue(client.focusWindow(exp.getInt("window_id")))
                assertEquals(exp.getInt("window_id"), JSONObject(bridge.lastJson).getJSONObject("FocusWindow").getInt("window_id"))
            }
            "AppIconsResponse" -> {
                val arr = payloadObj!!.getJSONArray("icons")
                assertNotNull(arr)
                if (arr.length() > 0) {
                    val icon = arr.getJSONObject(0)
                    assertTrue(icon.getString("bundle_id").isNotEmpty())
                    assertTrue(icon.has("png_base64"))
                }
            }
            "TextInputFocus" -> {
                val o = payloadObj!!
                assertTrue(o.has("active") && o.has("y_norm"))
            }
            "WindowThumbnailsRequest" -> {
                val exp = payloadObj!!
                assertTrue(client.requestWindowThumbnails(exp.getInt("max_width"), exp.getInt("max_height")))
                val act = JSONObject(bridge.lastJson).getJSONObject("WindowThumbnailsRequest")
                assertEquals(exp.getInt("max_width"), act.getInt("max_width"))
                assertEquals(exp.getInt("max_height"), act.getInt("max_height"))
            }
            "WindowThumbnailsResponse" -> {
                val arr = payloadObj!!.getJSONArray("thumbnails")
                assertNotNull(arr)
                if (arr.length() > 0) {
                    val entry = arr.getJSONObject(0)
                    assertTrue(entry.getInt("window_id") > 0)
                    assertTrue(entry.getInt("width") > 0 && entry.getInt("height") > 0)
                    assertTrue(entry.has("jpeg_base64"))
                }
            }
            "ScreenLockState" -> {
                val o = payloadObj!!
                assertTrue(o.has("locked") && o.has("screen_sharing_available") && o.has("suggested_username"))
            }
            "HostCapabilities" -> {
                val o = payloadObj!!
                store.onHostCapabilities(
                    hostOs = o.getString("host_os"),
                    audioSupported = o.getBoolean("audio_supported"),
                    p2pEndpointId = o.getString("p2p_endpoint_id"),
                    fileTransferSupported = o.getBoolean("file_transfer_supported")
                )
                assertEquals(o.getString("host_os"), store.current.hostOs)
                assertEquals(o.getBoolean("audio_supported"), store.current.hostAudioSupported)
                assertEquals(o.getBoolean("file_transfer_supported"), store.current.hostFileTransferSupported)
            }
            "SwitchSpace" -> {
                val exp = payloadObj!!
                assertTrue(client.sendSwitchSpace(exp.getInt("direction")))
                assertEquals(exp.getInt("direction"), JSONObject(bridge.lastJson).getJSONObject("SwitchSpace").getInt("direction"))
            }
            "PinchZoom" -> {
                val exp = payloadObj!!
                assertTrue(
                    client.sendPinchZoom(
                        exp.getDouble("scale_delta").toFloat(),
                        exp.getDouble("x_norm").toFloat(),
                        exp.getDouble("y_norm").toFloat()
                    )
                )
                val act = JSONObject(bridge.lastJson).getJSONObject("PinchZoom")
                assertEquals(exp.getDouble("scale_delta"), act.getDouble("scale_delta"), 0.001)
                assertEquals(exp.getDouble("x_norm"), act.getDouble("x_norm"), 0.001)
                assertEquals(exp.getDouble("y_norm"), act.getDouble("y_norm"), 0.001)
            }
            "AudioControl" -> {
                val exp = payloadObj!!
                assertTrue(client.sendAudioControl(exp.getBoolean("enabled")))
                assertEquals(exp.getBoolean("enabled"), JSONObject(bridge.lastJson).getJSONObject("AudioControl").getBoolean("enabled"))
            }
            "ClipboardImage" -> {
                val exp = payloadObj!!
                assertTrue(client.sendClipboardImage(exp.getString("mime"), exp.getString("data_base64"), exp.getString("content_hash")))
                val act = JSONObject(bridge.lastJson).getJSONObject("ClipboardImage")
                assertEquals(exp.getString("mime"), act.getString("mime"))
                assertEquals(exp.getString("data_base64"), act.getString("data_base64"))
                assertEquals(exp.getString("content_hash"), act.getString("content_hash"))
            }
            "FileOffer" -> {
                val exp = payloadObj!!
                assertTrue(
                    client.sendFileOffer(
                        exp.getLong("transfer_id"),
                        exp.getString("filename"),
                        exp.getLong("size_bytes"),
                        exp.getString("sha256_hex")
                    )
                )
                val act = JSONObject(bridge.lastJson).getJSONObject("FileOffer")
                assertEquals(exp.getLong("transfer_id"), act.getLong("transfer_id"))
                assertEquals(exp.getString("filename"), act.getString("filename"))
                assertEquals(exp.getLong("size_bytes"), act.getLong("size_bytes"))
                assertEquals(exp.getString("sha256_hex"), act.getString("sha256_hex"))
            }
            "FileResponse" -> {
                val exp = payloadObj!!
                assertTrue(client.sendFileResponse(exp.getLong("transfer_id"), exp.getBoolean("accepted"), exp.getString("reason")))
                val act = JSONObject(bridge.lastJson).getJSONObject("FileResponse")
                assertEquals(exp.getLong("transfer_id"), act.getLong("transfer_id"))
                assertEquals(exp.getBoolean("accepted"), act.getBoolean("accepted"))
                assertEquals(exp.getString("reason"), act.getString("reason"))
            }
            "FileProgress" -> {
                val exp = payloadObj!!
                assertTrue(
                    client.sendFileProgress(
                        transferId = exp.getLong("transfer_id"),
                        bytesDone = exp.getLong("bytes_done"),
                        totalBytes = exp.getLong("total_bytes"),
                        done = exp.getBoolean("done"),
                        error = exp.getString("error")
                    )
                )
                val act = JSONObject(bridge.lastJson).getJSONObject("FileProgress")
                assertEquals(exp.getLong("transfer_id"), act.getLong("transfer_id"))
                assertEquals(exp.getLong("bytes_done"), act.getLong("bytes_done"))
                assertEquals(exp.getLong("total_bytes"), act.getLong("total_bytes"))
                assertEquals(exp.getBoolean("done"), act.getBoolean("done"))
                assertEquals(exp.getString("error"), act.getString("error"))
            }
            "ClientCapabilities" -> {
                val exp = payloadObj!!
                val primaries = exp.optNullableString("color_primaries")
                val transfer = exp.optNullableString("color_transfer")
                assertTrue(
                    client.sendClientCapabilities(
                        maxRefreshHz = exp.getInt("max_refresh_hz"),
                        formFactor = exp.getString("form_factor"),
                        displayPlacement = exp.getString("display_placement"),
                        supportsHevc10Bit = exp.getBoolean("supports_hevc_10bit"),
                        supportsHevc444 = exp.getBoolean("supports_hevc_444"),
                        supportsClientCursor = exp.getBoolean("supports_client_cursor"),
                        supportsStylus = exp.getBoolean("supports_stylus"),
                        supportsClientMic = exp.optBoolean("supports_client_mic", false),
                        colorPrimaries = primaries,
                        colorTransfer = transfer
                    )
                )
                val act = JSONObject(bridge.lastJson).getJSONObject("ClientCapabilities")
                assertEquals(exp.getInt("max_refresh_hz"), act.getInt("max_refresh_hz"))
                assertEquals(exp.getString("form_factor"), act.getString("form_factor"))
                assertEquals(exp.getString("display_placement"), act.getString("display_placement"))
                assertEquals(exp.getBoolean("supports_hevc_10bit"), act.getBoolean("supports_hevc_10bit"))
                assertEquals(exp.getBoolean("supports_hevc_444"), act.getBoolean("supports_hevc_444"))
                assertEquals(exp.getBoolean("supports_client_cursor"), act.getBoolean("supports_client_cursor"))
                assertEquals(exp.getBoolean("supports_stylus"), act.getBoolean("supports_stylus"))
                assertEquals(exp.optBoolean("supports_client_mic", false), act.getBoolean("supports_client_mic"))
                if (primaries != null) {
                    assertEquals(primaries, act.getString("color_primaries"))
                } else {
                    assertFalse(act.has("color_primaries"))
                }
                if (transfer != null) {
                    assertEquals(transfer, act.getString("color_transfer"))
                } else {
                    assertFalse(act.has("color_transfer"))
                }
            }
            "DisplayPlacementControl" -> {
                val exp = payloadObj!!
                assertTrue(client.sendDisplayPlacement(exp.getString("placement")))
                assertEquals(exp.getString("placement"), JSONObject(bridge.lastJson).getJSONObject("DisplayPlacementControl").getString("placement"))
            }
            "RefreshRateControl" -> {
                val exp = payloadObj!!
                assertTrue(client.sendRefreshRate(exp.getInt("target_hz")))
                assertEquals(exp.getInt("target_hz"), JSONObject(bridge.lastJson).getJSONObject("RefreshRateControl").getInt("target_hz"))
            }
            "VideoQualityControl" -> {
                val exp = payloadObj!!
                assertTrue(client.sendVideoQuality(exp.getString("color_mode")))
                assertEquals(exp.getString("color_mode"), JSONObject(bridge.lastJson).getJSONObject("VideoQualityControl").getString("color_mode"))
            }
            "AudioMicControl" -> {
                val exp = payloadObj!!
                if (legacyRaw != null) {
                    val legacy = JSONObject(legacyRaw).getJSONObject("AudioMicControl")
                    assertFalse(legacy.optBoolean("mic_enabled", false))
                }
                assertTrue(client.sendAudioMicControl(exp.getBoolean("mic_enabled")))
                assertEquals(exp.getBoolean("mic_enabled"), JSONObject(bridge.lastJson).getJSONObject("AudioMicControl").getBoolean("mic_enabled"))
            }
            "HostDisplaysUpdate" -> {
                val exp = payloadObj!!
                val parsed = SessionControlParser.parseHostDisplaysUpdate(exp)
                assertEquals(exp.getJSONArray("displays").length(), parsed.displays.size)
                assertEquals(exp.getString("active_display_id"), parsed.activeDisplayId)
                assertEquals(exp.getBoolean("virtual_supported"), parsed.virtualSupported)
                store.onHostDisplaysUpdate(parsed.displays, parsed.activeDisplayId, parsed.virtualSupported)
                assertTrue(store.current.hostSupportsDisplaySwitch)
                assertEquals(parsed.activeDisplayId, store.current.activeDisplayId)
                assertEquals(parsed.displays.size, store.current.hostDisplays.size)
            }
            "DisplayTargetControl" -> {
                val exp = payloadObj!!
                assertTrue(client.sendDisplayTarget(exp.getString("target")))
                assertEquals(exp.getString("target"), JSONObject(bridge.lastJson).getJSONObject("DisplayTargetControl").getString("target"))
            }
            "VideoStreamControl" -> {
                val exp = payloadObj!!
                assertTrue(client.sendVideoStreamControl(exp.getBoolean("paused")))
                assertEquals(exp.getBoolean("paused"), JSONObject(bridge.lastJson).getJSONObject("VideoStreamControl").getBoolean("paused"))
            }
            "DisplayThumbnailsRequest" -> {
                val exp = payloadObj!!
                assertTrue(
                    client.requestDisplayThumbnails(
                        maxWidth = exp.getInt("max_width"),
                        maxHeight = exp.getInt("max_height")
                    )
                )
                val act = JSONObject(bridge.lastJson).getJSONObject("DisplayThumbnailsRequest")
                assertEquals(exp.getInt("max_width"), act.getInt("max_width"))
                assertEquals(exp.getInt("max_height"), act.getInt("max_height"))
            }
            "DisplayThumbnailsResponse" -> {
                val exp = payloadObj!!
                val parsed = SessionControlParser.parseDisplayThumbnails(exp)
                assertEquals(exp.getJSONArray("thumbnails").length(), parsed.size)
                if (parsed.isNotEmpty()) {
                    val first = exp.getJSONArray("thumbnails").getJSONObject(0)
                    assertEquals(first.getString("display_id"), parsed[0].displayId)
                    assertEquals(first.getInt("width"), parsed[0].width)
                    assertEquals(first.getInt("height"), parsed[0].height)
                    assertEquals(first.getString("jpeg_base64"), parsed[0].jpegBase64)
                }
            }
            "GamepadConnect" -> {
                val exp = payloadObj!!
                val kind = GamepadTargetKind.fromWire(exp.getString("kind"))
                assertEquals(exp.getString("kind"), kind.wireValue)
                if (legacyRaw != null) {
                    val legacy = JSONObject(legacyRaw).getJSONObject("GamepadConnect")
                    assertEquals(exp.getInt("slot"), legacy.getInt("slot"))
                    assertEquals(GamepadTargetKind.XBOX_360, GamepadTargetKind.fromWire(legacy.optNullableString("kind")))
                    assertEquals("", legacy.optString("name", ""))
                }
                assertTrue(
                    client.sendGamepadConnect(
                        slot = exp.getInt("slot"),
                        kind = kind,
                        name = exp.getString("name")
                    )
                )
                val act = JSONObject(bridge.lastJson).getJSONObject("GamepadConnect")
                assertEquals(exp.getInt("slot"), act.getInt("slot"))
                assertEquals(exp.getString("kind"), act.getString("kind"))
                assertEquals(exp.getString("name"), act.getString("name"))
            }
            "GamepadDisconnect" -> {
                val exp = payloadObj!!
                assertTrue(client.sendGamepadDisconnect(exp.getInt("slot")))
                val act = JSONObject(bridge.lastJson).getJSONObject("GamepadDisconnect")
                assertEquals(exp.getInt("slot"), act.getInt("slot"))
            }
            "GamepadStatus" -> {
                val exp = payloadObj!!
                val parsedCanonical = SessionControlParser.parseGamepadStatus(exp)
                assertEquals(exp.getInt("slot"), parsedCanonical.slot)
                assertEquals(exp.getBoolean("connected"), parsedCanonical.connected)
                assertEquals(exp.getBoolean("driver_ready"), parsedCanonical.driverReady)
                assertEquals(GamepadTargetKind.fromWire(exp.getString("kind")), parsedCanonical.kind)
                assertEquals(exp.getString("message"), parsedCanonical.message)
                if (legacyRaw != null) {
                    val parsedLegacy = SessionControlParser.parseGamepadStatus(
                        JSONObject(legacyRaw).getJSONObject("GamepadStatus")
                    )
                    assertEquals(parsedCanonical, parsedLegacy)
                }
                store.onGamepadStatusReceived(parsedCanonical)
                assertEquals(parsedCanonical.driverReady, store.current.gamepadDriverReady)
                assertEquals(
                    parsedCanonical.message.takeIf { it.isNotBlank() },
                    store.current.gamepadStatusMessage
                )
            }
            "GamepadRumble" -> {
                val exp = payloadObj!!
                val parsedCanonical = SessionControlParser.parseGamepadRumble(exp)
                assertEquals(exp.getInt("slot"), parsedCanonical.slot)
                assertEquals(exp.getInt("large_motor"), parsedCanonical.largeMotor)
                assertEquals(exp.getInt("small_motor"), parsedCanonical.smallMotor)
                assertEquals(exp.getInt("duration_ms"), parsedCanonical.durationMs)
                if (legacyRaw != null) {
                    val parsedLegacy = SessionControlParser.parseGamepadRumble(
                        JSONObject(legacyRaw).getJSONObject("GamepadRumble")
                    )
                    assertEquals(parsedCanonical, parsedLegacy)
                }
                val cmd = parsedCanonical.toCommand()
                assertEquals(parsedCanonical.slot, cmd.slot)
                assertEquals(parsedCanonical.largeMotor, cmd.largeMotor)
                assertEquals(parsedCanonical.smallMotor, cmd.smallMotor)
                assertEquals(parsedCanonical.durationMs, cmd.durationMs)
            }
            "SnapshotRequest" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                assertTrue(exp.getString("format") in setOf("WebP", "Png", "Jpeg"))
            }
            "AxTreeRequest" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                assertTrue(exp.getInt("max_depth") in 0..6)
                assertTrue(exp.getInt("max_nodes") in 0..150)
            }
            "AxTreeResponse" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                val elements = exp.getJSONArray("elements")
                assertTrue(elements.length() >= 1)
                for (idx in 0 until elements.length()) {
                    val node = elements.getJSONObject(idx)
                    if (node.optBoolean("is_secure", false)) {
                        assertEquals("", node.optString("value", ""))
                    }
                }
            }
            "AxActionRequest" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                assertTrue(exp.getString("token").startsWith("s"))
                assertTrue(exp.getString("action").isNotEmpty())
            }
            "AxActionResponse" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                assertTrue(exp.has("ok"))
            }
            "AgentError" -> {
                val exp = payloadObj!!
                assertTrue(exp.getString("code").isNotEmpty())
            }
            "GuideOverlay" -> {
                val exp = payloadObj!!
                assertTrue(exp.has("annotations") && exp.has("clear"))
            }
            "LiveSessionControl" -> {
                val exp = payloadObj!!
                assertTrue(exp.has("active") && exp.has("barge_in"))
                val followField = if (exp.has("follow_agent_display") && !exp.isNull("follow_agent_display")) {
                    exp.getBoolean("follow_agent_display")
                } else {
                    null
                }
                assertTrue(
                    client.sendLiveSessionControl(
                        active = exp.getBoolean("active"),
                        provider = exp.optNullableString("provider"),
                        ttsModel = exp.optNullableString("tts_model"),
                        controlMode = exp.optNullableString("control_mode"),
                        textInput = exp.optNullableString("text_input"),
                        bargeIn = exp.getBoolean("barge_in"),
                        confirmToken = exp.optNullableString("confirm_token"),
                        followAgentDisplay = followField
                    )
                )
                val act = JSONObject(bridge.lastJson).getJSONObject("LiveSessionControl")
                assertEquals(exp.getBoolean("active"), act.getBoolean("active"))
                assertEquals(exp.optNullableString("provider"), act.optNullableString("provider"))
                assertEquals(exp.optNullableString("tts_model"), act.optNullableString("tts_model"))
                assertEquals(exp.optNullableString("control_mode"), act.optNullableString("control_mode"))
                assertEquals(exp.optNullableString("text_input"), act.optNullableString("text_input"))
                assertEquals(exp.getBoolean("barge_in"), act.getBoolean("barge_in"))
                assertEquals(exp.optNullableString("confirm_token"), act.optNullableString("confirm_token"))
                val actFollow = if (act.has("follow_agent_display") && !act.isNull("follow_agent_display")) {
                    act.getBoolean("follow_agent_display")
                } else {
                    null
                }
                assertEquals(followField, actFollow)
                if (legacyRaw != null) {
                    val legacy = JSONObject(legacyRaw).getJSONObject("LiveSessionControl")
                    assertEquals(exp.getBoolean("active"), legacy.getBoolean("active"))
                    assertFalse(legacy.optBoolean("barge_in", false))
                }
            }
            "LiveSessionEvent" -> {
                val exp = payloadObj!!
                val parsed = SessionControlParser.parseLiveSessionEvent(exp)
                assertNotNull(parsed)
                assertEquals(exp.getString("event_json"), parsed!!.eventJson)
            }
            "WindowLocationsRequest" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                if (legacyRaw != null) {
                    val legacy = JSONObject(legacyRaw).getJSONObject("WindowLocationsRequest")
                    assertEquals(exp.getLong("request_id"), legacy.getLong("request_id"))
                    assertNull(legacy.optNullableString("app_filter"))
                }
            }
            "WindowLocationsResponse" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                val windows = exp.getJSONArray("windows")
                assertTrue(windows.length() >= 1)
                val w0 = windows.getJSONObject(0)
                assertTrue(w0.has("window_id") && w0.has("app_name") && w0.has("display_id"))
            }
            "MoveWindowToDisplay" -> {
                val exp = payloadObj!!
                assertTrue(exp.getLong("request_id") > 0L)
                assertTrue(exp.getLong("window_id") > 0L)
                assertTrue(exp.getString("target_display").isNotEmpty())
                if (legacyRaw != null) {
                    val legacy = JSONObject(legacyRaw).getJSONObject("MoveWindowToDisplay")
                    assertEquals(exp.getLong("request_id"), legacy.getLong("request_id"))
                    assertEquals(exp.getLong("window_id"), legacy.getLong("window_id"))
                    assertEquals(exp.getString("target_display"), legacy.getString("target_display"))
                    assertTrue(legacy.optBoolean("fit_to_display", true))
                }
            }
            "RtcMediaCapabilities" -> {
                val exp = payloadObj!!
                assertTrue(
                    client.sendRtcMediaCapabilities(
                        version = exp.getInt("version"),
                        maxDatagramBytes = exp.getInt("max_datagram_bytes"),
                        fecSchemes = exp.getInt("fec_schemes"),
                        adaptiveEnabled = exp.getBoolean("adaptive_enabled")
                    )
                )
                val actual = JSONObject(bridge.lastJson).getJSONObject("RtcMediaCapabilities")
                assertEquals(exp.getInt("version"), actual.getInt("version"))
                assertEquals(exp.getInt("max_datagram_bytes"), actual.getInt("max_datagram_bytes"))
                assertEquals(exp.getInt("fec_schemes"), actual.getInt("fec_schemes"))
                assertEquals(exp.getBoolean("adaptive_enabled"), actual.getBoolean("adaptive_enabled"))
                if (legacyRaw != null) {
                    val legacy = JSONObject(legacyRaw).getJSONObject("RtcMediaCapabilities")
                    assertEquals(exp.getInt("version"), legacy.getInt("version"))
                    assertEquals(exp.getInt("max_datagram_bytes"), legacy.getInt("max_datagram_bytes"))
                    assertEquals(exp.getInt("fec_schemes"), legacy.getInt("fec_schemes"))
                    assertEquals(exp.getBoolean("adaptive_enabled"), legacy.optBoolean("adaptive_enabled", true))
                }
            }
            else -> fail("Unhandled ControlMessage variant '$variantName' in vector '$name'")
        }
    }

    @Test
    fun allGoldenControlVectorsDynamicallyMatchKotlinClientAndHostSchemas() {
        val doc = loadGoldenJson()
        val schemaVersion = doc.getString("schema_version")
        assertEquals("Expected golden schema_version 0.8.0", "0.8.0", schemaVersion)
        val vectors = doc.getJSONArray("vectors")
        assertTrue("Expected at least 79 golden vectors, got ${vectors.length()}", vectors.length() >= 79)

        val bridge = CapturingBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("127.0.0.1:47890"), "", noopCallback))

        val store = SessionStateStore()
        store.onConnected("127.0.0.1:47890", "已连接")

        val seenDiscriminants = HashSet<Int>()
        val seenInputVariants = HashSet<String>()

        for (i in 0 until vectors.length()) {
            val v = vectors.getJSONObject(i)
            val name = v.getString("name")
            val canonicalRaw = v.getString("canonical_json")
            val legacyRaw = if (v.has("legacy_json") && !v.isNull("legacy_json")) v.getString("legacy_json") else null
            val expectedDiscriminant = if (v.has("expected_discriminant") && !v.isNull("expected_discriminant")) {
                v.getInt("expected_discriminant")
            } else {
                null
            }
            verifyControlVector(
                name = name,
                canonicalRaw = canonicalRaw,
                legacyRaw = legacyRaw,
                expectedDiscriminant = expectedDiscriminant,
                client = client,
                bridge = bridge,
                store = store,
                seenDiscriminants = seenDiscriminants,
                seenInputVariants = seenInputVariants
            )
        }

        assertEquals(
            "0.8.0 golden file must cover all 60 ControlMessage discriminants (0..59)",
            (0..59).toSet(),
            seenDiscriminants
        )
        assertEquals(
            "0.7.0 golden file must cover all 8 InputEvent variants",
            ALL_8_INPUT_VARIANTS,
            seenInputVariants
        )

        client.disconnect()
    }

    @Test
    fun all47ControlDiscriminantsAnd8InputEventsVerifiedAgainstKotlinClientAndParsers() {
        val doc = loadGoldenJson()
        val vectors = doc.getJSONArray("vectors")
        val bridge = CapturingBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("127.0.0.1:47890"), "", noopCallback))

        val store = SessionStateStore()
        store.onConnected("127.0.0.1:47890", "已连接")

        val seenDiscriminants = HashSet<Int>()
        val seenInputVariants = HashSet<String>()

        for (i in 0 until vectors.length()) {
            val v = vectors.getJSONObject(i)
            verifyControlVector(
                name = v.getString("name"),
                canonicalRaw = v.getString("canonical_json"),
                legacyRaw = if (v.has("legacy_json") && !v.isNull("legacy_json")) v.getString("legacy_json") else null,
                expectedDiscriminant = if (v.has("expected_discriminant") && !v.isNull("expected_discriminant")) v.getInt("expected_discriminant") else null,
                client = client,
                bridge = bridge,
                store = store,
                seenDiscriminants = seenDiscriminants,
                seenInputVariants = seenInputVariants
            )
        }

        assertEquals("All 60 ControlMessage discriminants (0..59) must be verified", (0..59).toSet(), seenDiscriminants)
        assertEquals("All 8 InputEvent variants must be verified", ALL_8_INPUT_VARIANTS, seenInputVariants)
        client.disconnect()
    }

    @Test
    fun sendFastGamepadStatePacksOpFlagsButtonsAxesAndTriggersMatchingRustWireFormat() {
        val bridge = CapturingBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("127.0.0.1:47890"), "", noopCallback))

        val snapshot = GamepadSnapshot(
            slot = 2,
            buttons = GamepadButtons.SOUTH or GamepadButtons.RIGHT_SHOULDER or GamepadButtons.TOUCHPAD,
            lx = -0.5f,
            ly = 0.75f,
            rx = 0.25f,
            ry = -1.0f,
            lt = 192,
            rt = 255
        )
        assertTrue(client.sendFastGamepadState(snapshot, reliableEdge = true))
        val edgeCall = bridge.lastFastInput
        assertNotNull(edgeCall)
        assertEquals(VelaNativeClient.FAST_INPUT_OP_GAMEPAD_STATE, edgeCall!!.op)
        assertEquals(5, edgeCall.op)
        assertEquals(0x12, edgeCall.flags)
        assertEquals(snapshot.buttons, edgeCall.aux)
        assertEquals(-0.5f, edgeCall.f0, 0.0001f)
        assertEquals(0.75f, edgeCall.f1, 0.0001f)
        assertEquals(0.25f, edgeCall.f2, 0.0001f)
        assertEquals(-1.0f, edgeCall.f3, 0.0001f)
        assertEquals((((192 shl 8) or 255)).toFloat(), edgeCall.f4, 0.0001f)

        // Analog non-edge frame clears reliable-edge flag bit 0x10 and sanitizes dirty values
        val dirty = GamepadSnapshot(
            slot = 99,
            buttons = 0x1_FFFF,
            lx = Float.NaN,
            ly = 2.5f,
            rx = -3.0f,
            ry = Float.POSITIVE_INFINITY,
            lt = 300,
            rt = -5
        )
        assertTrue(client.sendFastGamepadState(dirty, reliableEdge = false))
        val analogCall = bridge.lastFastInput!!
        assertEquals(5, analogCall.op)
        assertEquals(3, analogCall.flags)
        assertEquals(0xFFFF, analogCall.aux)
        assertEquals(0f, analogCall.f0, 0.0001f)
        assertEquals(1f, analogCall.f1, 0.0001f)
        assertEquals(-1f, analogCall.f2, 0.0001f)
        assertEquals(0f, analogCall.f3, 0.0001f)
        assertEquals((255 shl 8).toFloat(), analogCall.f4, 0.0001f)

        // Control JSON slot clamping
        assertTrue(client.sendGamepadConnect(slot = 99, kind = GamepadTargetKind.DUALSHOCK_4, name = "PS5"))
        assertEquals(3, JSONObject(bridge.lastJson).getJSONObject("GamepadConnect").getInt("slot"))
        assertTrue(client.sendGamepadDisconnect(slot = -4))
        assertEquals(0, JSONObject(bridge.lastJson).getJSONObject("GamepadDisconnect").getInt("slot"))

        client.disconnect()
    }

    @Test
    fun protocolExtensionCapabilitiesAndDisplayGeometryV2MatchRustWireSchema() {
        val bridge = CapturingBridge()
        val client = VelaNativeClient(bridge)
        assertTrue(client.connect(listOf("127.0.0.1:47890"), "", noopCallback))

        // 1. Outbound ProtocolExtensionCapabilities (discriminant 63) JSON contract
        assertTrue(
            client.sendProtocolExtensionCapabilities(
                version = 1,
                supportsDesktopStateV2 = false,
                supportsDisplayGeometryV2 = true
            )
        )
        val capsRoot = JSONObject(bridge.lastJson)
        assertEquals(listOf("ProtocolExtensionCapabilities"), capsRoot.keys().asSequence().toList())
        val capsObj = capsRoot.getJSONObject("ProtocolExtensionCapabilities")
        assertEquals(1, capsObj.getInt("version"))
        assertFalse(capsObj.getBoolean("supports_desktop_state_v2"))
        assertTrue(capsObj.getBoolean("supports_display_geometry_v2"))

        val parsedCaps = SessionControlParser.parseProtocolExtensionCapabilities(capsObj)
        assertEquals(1, parsedCaps.version)
        assertFalse(parsedCaps.supportsDesktopStateV2)
        assertTrue(parsedCaps.supportsDisplayGeometryV2)

        // 2. Inbound DisplayGeometryV2 (discriminant 62) JSON contract matching core/vela-protocol/src/lib.rs
        val rustDisplayGeometryJson = """
            {
              "DisplayGeometryV2": {
                "displays": [
                  {
                    "epoch": 7,
                    "stable_device_id": "ccd:0:1234:1",
                    "display_id": "physical:\\\\.\\DISPLAY2",
                    "desktop_epoch": 3,
                    "monitor_rect_px": [-1920, 0, 1920, 1080],
                    "work_area_px": [-1920, 0, 1920, 1040],
                    "virtual_desktop_rect_px": [-1920, 0, 5760, 2160],
                    "dpi_x": 144,
                    "dpi_y": 144,
                    "dpi_percent": 150,
                    "rotation": 90,
                    "capture_rect_px": [-1920, 0, 1920, 1080],
                    "encoded_width": 1920,
                    "encoded_height": 1080,
                    "content_viewport_px": [0, 0, 1920, 1080],
                    "is_primary": false,
                    "is_virtual": false
                  },
                  {
                    "epoch": 8,
                    "stable_device_id": "vdd:mtt:5",
                    "display_id": "virtual",
                    "desktop_epoch": 3,
                    "monitor_rect_px": [3840, 2160, 2600, 1200],
                    "work_area_px": [3840, 2160, 2600, 1200],
                    "virtual_desktop_rect_px": [-1920, 0, 6440, 3360],
                    "dpi_x": 192,
                    "dpi_y": 192,
                    "dpi_percent": 200,
                    "rotation": 0,
                    "capture_rect_px": [3840, 2160, 2600, 1200],
                    "encoded_width": 1600,
                    "encoded_height": 738,
                    "content_viewport_px": [0, 0, 1600, 738],
                    "is_primary": false,
                    "is_virtual": true
                  }
                ],
                "active_stable_device_id": "vdd:mtt:5",
                "target_reselect_required": false
              }
            }
        """.trimIndent()

        val geomObj = JSONObject(rustDisplayGeometryJson).getJSONObject("DisplayGeometryV2")
        val parsedGeom = SessionControlParser.parseDisplayGeometryV2(geomObj)
        assertEquals(2, parsedGeom.displays.size)
        assertEquals("vdd:mtt:5", parsedGeom.activeStableDeviceId)
        assertFalse(parsedGeom.targetReselectRequired)

        val d0 = parsedGeom.displays[0]
        assertEquals(7L, d0.epoch)
        assertEquals("ccd:0:1234:1", d0.stableDeviceId)
        assertEquals("physical:\\\\.\\DISPLAY2", d0.displayId)
        assertEquals(-1920, d0.monitorRectPx.left)
        assertEquals(1920, d0.physicalWidth)
        assertEquals(1080, d0.physicalHeight)
        assertEquals(150, d0.effectiveDpiPercent)
        assertEquals(90, d0.rotation)

        val d1 = parsedGeom.displays[1]
        assertEquals("virtual", d1.displayId)
        assertEquals(2600, d1.physicalWidth)
        assertEquals(1200, d1.physicalHeight)
        assertEquals(200, d1.effectiveDpiPercent)
        assertEquals(1600, d1.encodedWidth)
        assertEquals(738, d1.encodedHeight)
        assertTrue(d1.isVirtual)

        // 3. sendFastPointerDelta cumulative (0x02) + rawRelative (0x01) flag packing and independent seq
        client.sendFastPointerDelta(dx = 12.5f, dy = -4.0f, inputSeq = 42, rawRelative = false)
        val autoDelta = bridge.lastFastInput!!
        assertEquals(VelaNativeClient.FAST_INPUT_OP_POINTER_DELTA, autoDelta.op)
        assertEquals(VelaNativeClient.POINTER_DELTA_FLAG_CUMULATIVE, autoDelta.flags)
        assertEquals(1, autoDelta.aux)
        assertEquals(12.5f, autoDelta.f0, 1e-5f)
        assertEquals(-4.0f, autoDelta.f1, 1e-5f)
        assertEquals(12.5f, autoDelta.f2, 1e-5f)
        assertEquals(-4.0f, autoDelta.f3, 1e-5f)

        client.sendFastPointerDelta(dx = 12.5f, dy = -4.0f, inputSeq = 43, rawRelative = true)
        val rawDelta = bridge.lastFastInput!!
        assertEquals(VelaNativeClient.FAST_INPUT_OP_POINTER_DELTA, rawDelta.op)
        assertEquals(
            VelaNativeClient.POINTER_DELTA_FLAG_RAW_RELATIVE or VelaNativeClient.POINTER_DELTA_FLAG_CUMULATIVE,
            rawDelta.flags
        )
        assertEquals(2, rawDelta.aux)
        assertEquals(25.0f, rawDelta.f2, 1e-5f)
        assertEquals(-8.0f, rawDelta.f3, 1e-5f)

        client.disconnect()
    }
}
