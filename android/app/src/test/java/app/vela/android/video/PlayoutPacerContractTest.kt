package app.vela.android.video

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * Cross-platform golden contract test executing the shared
 * `core/vela-transport/tests/playout_pacer_contract_vectors.json` fixture against Kotlin's
 * [AdaptivePlayoutPacer], guaranteeing 1:1 behavioral parity with Rust `playout_pacer.rs` and
 * macOS Swift (`vela_playout_pacer_*`).
 */
class PlayoutPacerContractTest {

    private fun locateContractFile(): File {
        val relative = "core/vela-transport/tests/playout_pacer_contract_vectors.json"
        var dir: File? = File(System.getProperty("user.dir") ?: ".").canonicalFile
        repeat(6) {
            if (dir != null) {
                val candidate = File(dir, relative)
                if (candidate.isFile) return candidate
                dir = dir?.parentFile
            }
        }
        error("Could not locate shared contract vectors file ($relative) from ${System.getProperty("user.dir")}")
    }

    @Test
    fun kotlinAdaptivePlayoutPacerMatchesSharedContractVectors() {
        val jsonText = locateContractFile().readText(Charsets.UTF_8)
        val root = JSONObject(jsonText)
        assertEquals(1, root.getInt("schema_version"))
        val scenarios = root.getJSONArray("scenarios")
        assertTrue("expected non-empty contract scenarios", scenarios.length() > 0)

        for (sIdx in 0 until scenarios.length()) {
            val scenario = scenarios.getJSONObject(sIdx)
            val name = scenario.getString("name")
            val pacer = AdaptivePlayoutPacer(initialFps = scenario.getInt("initial_fps"))
            val steps = scenario.getJSONArray("steps")
            var prevTs: Long? = null

            for (i in 0 until steps.length()) {
                val step = steps.getJSONObject(i)
                val nowNs = step.getLong("now_ns")
                val ptsUs = step.getLong("pts_us")
                val fallbackFps = step.getInt("fallback_fps")
                val ull = step.getBoolean("ull")
                val lastInputNs = step.getLong("last_input_ns")
                val expectPaced = step.getBoolean("expect_paced")

                pacer.ultraLowLatencyMode = ull
                val out = pacer.computeRenderTimestampNs(
                    nowNs = nowNs,
                    ptsUs = ptsUs,
                    fallbackFps = fallbackFps,
                    arrivalNs = nowNs,
                    lastUserInputNs = lastInputNs
                )
                assertEquals(
                    "scenario=$name step #$i: expected paced=$expectPaced, got $out",
                    expectPaced,
                    out != null
                )
                if (out != null) {
                    assertTrue("scenario=$name step #$i: render ts $out < now $nowNs", out >= nowNs)
                    val offset = out - nowNs
                    if (step.has("expect_min_offset_ns") && !step.isNull("expect_min_offset_ns")) {
                        val minOff = step.getLong("expect_min_offset_ns")
                        assertTrue("scenario=$name step #$i: offset $offset < min $minOff", offset >= minOff)
                    }
                    if (step.has("expect_max_offset_ns") && !step.isNull("expect_max_offset_ns")) {
                        val maxOff = step.getLong("expect_max_offset_ns")
                        assertTrue("scenario=$name step #$i: offset $offset > max $maxOff", offset <= maxOff)
                    }
                    if (step.has("expect_min_gap_from_prev_ns") && !step.isNull("expect_min_gap_from_prev_ns") && prevTs != null) {
                        val minGap = step.getLong("expect_min_gap_from_prev_ns")
                        assertTrue(
                            "scenario=$name step #$i: gap ${out - prevTs} < min $minGap",
                            out - prevTs >= minGap
                        )
                    }
                    prevTs = out
                } else {
                    prevTs = null
                }
            }

            if (scenario.has("expect_estimated_fps") && !scenario.isNull("expect_estimated_fps")) {
                assertEquals(
                    "scenario=$name: estimatedCadenceFps mismatch",
                    scenario.getInt("expect_estimated_fps"),
                    pacer.estimatedCadenceFps()
                )
            }
            if (scenario.has("expect_peak_jitter_ms_max") && !scenario.isNull("expect_peak_jitter_ms_max")) {
                val maxJitter = scenario.getDouble("expect_peak_jitter_ms_max")
                assertTrue(
                    "scenario=$name: peakJitterMs=${pacer.peakJitterMs()} > max=$maxJitter",
                    pacer.peakJitterMs() <= maxJitter
                )
            }
            if (scenario.has("expect_anchor_arrival_ns") && !scenario.isNull("expect_anchor_arrival_ns")) {
                assertEquals(
                    "scenario=$name: anchorArrivalNs mismatch",
                    scenario.getLong("expect_anchor_arrival_ns"),
                    pacer.debugAnchorArrivalNsForTesting()
                )
            }
            if (scenario.has("stale_checks")) {
                val checks = scenario.getJSONArray("stale_checks")
                for (cIdx in 0 until checks.length()) {
                    val check = checks.getJSONObject(cIdx)
                    assertEquals(
                        "scenario=$name stale_check #$cIdx",
                        check.getBoolean("expect_drop"),
                        pacer.shouldDropStaleDecodedFrame(
                            backlogFrames = check.getInt("backlog"),
                            frameAgeMs = check.getInt("age_ms")
                        )
                    )
                }
            }
        }
    }
}
