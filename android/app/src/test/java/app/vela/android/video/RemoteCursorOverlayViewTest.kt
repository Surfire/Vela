package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RemoteCursorOverlayViewTest {

    @Test
    fun tabletDensity2xNormalizesAllCursorSizesTo20dp() {
        val density = 2.0f
        val scale32 = RemoteCursorOverlayView.computeCursorDrawScale(32, 32, density)
        val scale48 = RemoteCursorOverlayView.computeCursorDrawScale(48, 48, density)
        val scale64 = RemoteCursorOverlayView.computeCursorDrawScale(64, 64, density)

        assertEquals(1.25f, scale32, 1e-4f)
        assertEquals(40f, 32 * scale32, 1e-3f)

        assertEquals(40f / 48f, scale48, 1e-4f)
        assertEquals(40f, 48 * scale48, 1e-3f)

        assertEquals(0.625f, scale64, 1e-4f)
        assertEquals(40f, 64 * scale64, 1e-3f)
    }

    @Test
    fun phoneDensity3xPreventsOversizedCursorsAcross32_48_64PxBitmaps() {
        val density = 3.0f
        val scale32 = RemoteCursorOverlayView.computeCursorDrawScale(32, 32, density)
        val scale48 = RemoteCursorOverlayView.computeCursorDrawScale(48, 48, density)
        val scale64 = RemoteCursorOverlayView.computeCursorDrawScale(64, 64, density)

        // 32px caps cleanly at 1.45x (~46.4px / 15.5dp) instead of giant 64px (2.0x)
        assertEquals(1.45f, scale32, 1e-4f)
        assertTrue(32 * scale32 <= 47f)

        // 48px and 64px HiDPI cursors normalize cleanly to 60px (20dp) instead of 72-96px
        assertEquals(1.25f, scale48, 1e-4f)
        assertEquals(60f, 48 * scale48, 1e-3f)

        assertEquals(0.9375f, scale64, 1e-4f)
        assertEquals(60f, 64 * scale64, 1e-3f)
    }

    @Test
    fun ultraHiDpiPhoneDensity3_5xKeepsCursorsBounded() {
        val density = 3.5f
        val scale32 = RemoteCursorOverlayView.computeCursorDrawScale(32, 32, density)
        val scale48 = RemoteCursorOverlayView.computeCursorDrawScale(48, 48, density)
        val scale64 = RemoteCursorOverlayView.computeCursorDrawScale(64, 64, density)

        assertEquals(1.45f, scale32, 1e-4f)
        assertEquals(1.45f, scale48, 1e-4f)
        assertEquals(70f / 64f, scale64, 1e-4f)
        assertEquals(70f, 64 * scale64, 1e-3f)
    }

    @Test
    fun usesMaxDimensionForNonSquareCursors() {
        val density = 3.0f
        val scale = RemoteCursorOverlayView.computeCursorDrawScale(24, 64, density)
        assertEquals(60f / 64f, scale, 1e-4f)
    }

    @Test
    fun clampsExtremeDimensionsAndInvalidDensitiesSafely() {
        // Huge 128px bitmap on 2.0x tablet floors cleanly at 0.45x
        assertEquals(0.45f, RemoteCursorOverlayView.computeCursorDrawScale(128, 128, 2.0f), 1e-4f)

        // Zero or negative dimensions never divide by zero and cap at 1.45x
        assertEquals(1.45f, RemoteCursorOverlayView.computeCursorDrawScale(0, 0, 3.0f), 1e-4f)
        assertEquals(1.45f, RemoteCursorOverlayView.computeCursorDrawScale(-16, -16, 3.0f), 1e-4f)

        // Density clamps into [1f, 4f] and guards NaN/Infinity
        assertEquals(20f / 32f, RemoteCursorOverlayView.computeCursorDrawScale(32, 32, 0.5f), 1e-4f)
        assertEquals(80f / 64f, RemoteCursorOverlayView.computeCursorDrawScale(64, 64, 6.0f), 1e-4f)
        assertEquals(20f / 32f, RemoteCursorOverlayView.computeCursorDrawScale(32, 32, Float.NaN), 1e-4f)
        assertEquals(20f / 32f, RemoteCursorOverlayView.computeCursorDrawScale(32, 32, Float.POSITIVE_INFINITY), 1e-4f)
    }

    @Test
    fun predictionHoldAdaptsToLiveRttWithSafeFloorAndCeiling() {
        // Unknown / negative RTT uses safe 120ms default; 4ms Wi-Fi floors at 96ms to cover host settle + VSYNC
        assertEquals(120L, RemoteCursorOverlayView.computePredictionHoldMs(0L))
        assertEquals(120L, RemoteCursorOverlayView.computePredictionHoldMs(-50L))
        assertEquals(96L, RemoteCursorOverlayView.computePredictionHoldMs(4L))
        assertEquals(104L, RemoteCursorOverlayView.computePredictionHoldMs(12L))
        assertEquals(140L, RemoteCursorOverlayView.computePredictionHoldMs(30L))
        assertEquals(160L, RemoteCursorOverlayView.computePredictionHoldMs(40L))

        // High-RTT relay scales smoothly (`2 * 325 + 80 = 730ms`)
        assertEquals(730L, RemoteCursorOverlayView.computePredictionHoldMs(325L))

        // Extreme RTT clamps cleanly at `1200 + 200 = 1400ms`
        assertEquals(1400L, RemoteCursorOverlayView.computePredictionHoldMs(5000L))
    }

    @Test
    fun exactCausalInputEchoEliminatesWaitingAndPrematureBackSnaps() {
        assertEquals(1, RemoteCursorOverlayView.nextInputSeq(0))
        assertEquals(2, RemoteCursorOverlayView.nextInputSeq(1))
        assertEquals(1, RemoteCursorOverlayView.nextInputSeq(0xFFFF))
        assertTrue(RemoteCursorOverlayView.isSeqAtLeast(10, 10))
        assertTrue(RemoteCursorOverlayView.isSeqAtLeast(1, 0xFFFF))
        assertFalse(RemoteCursorOverlayView.isSeqAtLeast(9, 10))
        assertFalse(RemoteCursorOverlayView.isSeqAtLeast(0, 10))

        // Older echo (seq=9 < local=10): MUST hold predicted cursor even well past legacy holdMs
        val staleEcho = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.65f,
            currentYNorm = 0.50f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.30f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = 1_000L,
            nowMs = 1_120L,
            liveRttMs = 4L,
            localInputSeq = 10,
            hostEchoSeq = 9
        )
        assertEquals(0.65f, staleEcho.xNorm, 1e-6f)
        assertTrue(staleEcho.nextDelayMs > 0L)

        // Matching echo (seq=10 == local=10): reconciles with 0ms wait!
        val matchedEcho = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.65f,
            currentYNorm = 0.50f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.62f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = 1_000L,
            nowMs = 1_005L,
            liveRttMs = 4L,
            localInputSeq = 10,
            hostEchoSeq = 10
        )
        assertEquals(0.62f, matchedEcho.xNorm, 1e-6f)
        assertEquals(0L, matchedEcho.nextDelayMs)
    }

    @Test
    fun cellularRetransmitNeverSnapsBackwardToPreMotionStaleHostPosition() {
        // Reproduce live 5G regression: cursor rested at x=0.20 (last host update at t=500ms).
        // User swipes to x=0.60 at t=1000ms over 40ms 5G while a 0x05 PointerDelta retransmit
        // delays the host echo until t=1160ms. At t=1144ms (base hold = 144ms), the cached host
        // coordinate is causally OLDER than the user's swipe (`500 < 1000`), so deferred reconcile
        // MUST hold steady instead of jumping backward 0.60 -> 0.20 -> 0.60!
        val rttMs = 40L
        val lastLocalMs = 1_000L
        val staleHostUpdateMs = 500L
        val staleStep = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.60f,
            currentYNorm = 0.50f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.20f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 150L,
            liveRttMs = rttMs,
            hostUpdateAtMs = staleHostUpdateMs
        )
        assertEquals(0.60f, staleStep.xNorm, 1e-6f)
        assertTrue(
            "Pre-motion stale host state must extend deferred check past 260ms, got ${staleStep.nextDelayMs}",
            staleStep.nextDelayMs > 0L
        )

        // When the delayed real echo arrives at t=1160ms with x=0.60, cursor holds rock-steady (0px jump).
        val freshEcho = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = staleStep.xNorm,
            currentYNorm = staleStep.yNorm,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.60f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 160L,
            liveRttMs = rttMs,
            hostUpdateAtMs = lastLocalMs + 160L
        )
        assertEquals(0.60f, freshEcho.xNorm, 1e-6f)
        assertEquals(0L, freshEcho.nextDelayMs)

        // If host genuinely blocked input (e.g. Mac HID active) and zero echoes arrive past the
        // extended stale-host guard (>= 280ms), reconcile cleanly back to authoritative host state.
        val hidBlockedSnap = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.60f,
            currentYNorm = 0.50f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.20f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 290L,
            liveRttMs = rttMs,
            hostUpdateAtMs = staleHostUpdateMs
        )
        assertEquals(0.20f, hidBlockedSnap.xNorm, 1e-6f)
        assertEquals(0L, hidBlockedSnap.nextDelayMs)
    }

    @Test
    fun draggingAt325msRttCausesZeroBackwardJumpsAndSnapsCleanlyAfterStop() {
        val rttMs = 325L
        val holdMs = RemoteCursorOverlayView.computePredictionHoldMs(rttMs)
        assertEquals(730L, holdMs)

        // Simulate a smooth left-to-right drag across 40 frames (640ms, 16ms/frame) from x=0.10 -> x=0.90,
        // while authoritative host echoes arrive 325ms (~20 frames) behind!
        val localHistory = ArrayList<Pair<Long, Float>>()
        var x = 0.10f
        var y = 0.50f
        var visible = true
        var lastLocalMs = 1_000L
        var nowMs = 1_000L

        for (step in 0 until 40) {
            nowMs = 1_000L + step * 16L
            val nextPredictedX = (0.10f + step * 0.02f).coerceIn(0f, 1f)
            x = nextPredictedX
            lastLocalMs = nowMs
            localHistory.add(nowMs to nextPredictedX)

            val delayedEchoX = localHistory.lastOrNull { it.first <= nowMs - rttMs }?.second ?: 0.10f
            val beforeX = x
            val reconciled = RemoteCursorOverlayView.reconcileHostUpdate(
                currentXNorm = x,
                currentYNorm = y,
                currentVisible = visible,
                hostVisible = true,
                hostXNorm = delayedEchoX,
                hostYNorm = y,
                lastLocalPredictionMs = lastLocalMs,
                nowMs = nowMs,
                liveRttMs = rttMs
            )
            assertTrue(
                "Cursor must NEVER jump backward during active drag at 325ms RTT (before=$beforeX after=${reconciled.xNorm} echo=$delayedEchoX)",
                reconciled.xNorm >= beforeX - 1e-6f
            )
            assertEquals(beforeX, reconciled.xNorm, 1e-6f)
            x = reconciled.xNorm
            y = reconciled.yNorm
            visible = reconciled.visible
        }

        // Still inside hold window (<511ms after stop): stale echo must NOT pull cursor yet.
        val stillInHold = RemoteCursorOverlayView.reconcileHostUpdate(
            currentXNorm = x,
            currentYNorm = y,
            currentVisible = visible,
            hostVisible = true,
            hostXNorm = 0.40f,
            hostYNorm = y,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + holdMs - 10L,
            liveRttMs = rttMs
        )
        assertEquals(x, stillInHold.xNorm, 1e-6f)

        // At hold expiry: genuine >3dp offset snaps cleanly in a single frame (zero 120ms floating).
        val hostFinalX = 0.80f
        val snapped = RemoteCursorOverlayView.reconcileHostUpdate(
            currentXNorm = x,
            currentYNorm = y,
            currentVisible = visible,
            hostVisible = true,
            hostXNorm = hostFinalX,
            hostYNorm = 0.52f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + holdMs,
            liveRttMs = rttMs
        )
        assertEquals(hostFinalX, snapped.xNorm, 1e-6f)
        assertEquals(0.52f, snapped.yNorm, 1e-6f)
    }

    @Test
    fun tinySub3dpResidualAfterStopHoldsStillWithZeroPostStopDrift() {
        val lastLocalMs = 1_000L
        val rttMs = 4L
        val holdMs = RemoteCursorOverlayView.computePredictionHoldMs(rttMs)
        assertEquals(96L, holdMs)

        // On 4ms Wi-Fi, a tiny sub-3dp quantization residual (e.g. 0.003 normalized) MUST hold
        // completely still after finger lift (0px post-stop visual floating!).
        val step = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.500f,
            currentYNorm = 0.400f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.503f,
            hostYNorm = 0.398f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + holdMs,
            liveRttMs = rttMs,
            deadzoneXNorm = 0.008f,
            deadzoneYNorm = 0.004f
        )
        assertEquals(0.500f, step.xNorm, 1e-6f)
        assertEquals(0.400f, step.yNorm, 1e-6f)
        assertEquals(0L, step.nextDelayMs)
    }

    @Test
    fun hostUpdatesBeforeAnyLocalInputApplyImmediately() {
        val res = RemoteCursorOverlayView.reconcileHostUpdate(
            currentXNorm = 0.5f,
            currentYNorm = 0.5f,
            currentVisible = false,
            hostVisible = true,
            hostXNorm = 0.25f,
            hostYNorm = 0.75f,
            lastLocalPredictionMs = 0L,
            nowMs = 5_000L,
            liveRttMs = 325L
        )
        assertTrue(res.visible)
        assertEquals(0.25f, res.xNorm, 1e-6f)
        assertEquals(0.75f, res.yNorm, 1e-6f)
    }

    @Test
    fun lanStopMotionWithSingleHeldHostEchoConvergesViaDeferredReconcile() {
        // Reproduce a genuine large offset (e.g., screen-edge clamp / physical Mac motion):
        // Local prediction stops at t=1000ms at (0.72, 0.34), while the single authoritative
        // host echo arrives 20ms later at (0.58, 0.41) and the host emits 0 packets while at rest.
        val lastLocalMs = 1_000L
        val rttMs = 4L
        val holdMs = RemoteCursorOverlayView.computePredictionHoldMs(rttMs)
        assertEquals(96L, holdMs)

        val hostX = 0.58f
        val hostY = 0.41f

        // 1. Echo arrives at t=1020ms (after min physical RTT): cursor stays at predicted position,
        //    and deferred reconciliation schedules a single wake-up at hold expiry (+76ms).
        val step0 = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.72f,
            currentYNorm = 0.34f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = hostX,
            hostYNorm = hostY,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 20L,
            liveRttMs = rttMs
        )
        assertEquals(0.72f, step0.xNorm, 1e-6f)
        assertEquals(0.34f, step0.yNorm, 1e-6f)
        assertTrue(step0.visible)
        assertEquals(76L, step0.nextDelayMs)

        // 2. At hold expiry: snaps cleanly in 1 frame with zero lingering multi-frame drift.
        val step1 = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = step0.xNorm,
            currentYNorm = step0.yNorm,
            currentVisible = step0.visible,
            hostVisible = true,
            hostXNorm = hostX,
            hostYNorm = hostY,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 20L + step0.nextDelayMs,
            liveRttMs = rttMs
        )
        assertEquals(0L, step1.nextDelayMs)
        assertTrue(step1.visible)
        assertEquals(hostX, step1.xNorm, 1e-4f)
        assertEquals(hostY, step1.yNorm, 1e-4f)
    }

    @Test
    fun hiddenCursorHostUpdateSchedulesDeferredHideAfterHold() {
        val lastLocalMs = 2_000L
        val rttMs = 10L
        val holdMs = RemoteCursorOverlayView.computePredictionHoldMs(rttMs)

        // Host reports cursor left the active display 20ms after local motion:
        // stays visible during hold, schedules exact wake-up at hold expiry.
        val duringHold = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.8f,
            currentYNorm = 0.2f,
            currentVisible = true,
            hostVisible = false,
            hostXNorm = 0f,
            hostYNorm = 0f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 20L,
            liveRttMs = rttMs
        )
        assertTrue(duringHold.visible)
        assertEquals(holdMs - 20L, duringHold.nextDelayMs)

        // At hold expiry, deferred tick hides the cursor and stops the timer.
        val atExpiry = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = duringHold.xNorm,
            currentYNorm = duringHold.yNorm,
            currentVisible = duringHold.visible,
            hostVisible = false,
            hostXNorm = 0f,
            hostYNorm = 0f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 20L + duringHold.nextDelayMs,
            liveRttMs = rttMs
        )
        assertFalse(atExpiry.visible)
        assertEquals(0L, atExpiry.nextDelayMs)
    }

    @Test
    fun shouldShowCursorOnLocalDeltaSuppressesGhostCursorWhenHostHiddenOrRelativeForced() {
        // 1. Initial connect before first host cursor packet (hasAuthoritativeHostState = false):
        //    show local fallback arrow immediately unless relativeMouseForced is on.
        assertTrue(
            RemoteCursorOverlayView.shouldShowCursorOnLocalDelta(
                hasAuthoritativeHostState = false,
                latestHostVisible = false,
                relativeMouseForced = false
            )
        )
        assertFalse(
            RemoteCursorOverlayView.shouldShowCursorOnLocalDelta(
                hasAuthoritativeHostState = false,
                latestHostVisible = false,
                relativeMouseForced = true
            )
        )

        // 2. Host explicitly sent cursor.visible == false (e.g. 3D game / GTA hid OS cursor):
        //    applyLocalDelta MUST keep cursor hidden (0 ghost cursor flashing!).
        assertFalse(
            RemoteCursorOverlayView.shouldShowCursorOnLocalDelta(
                hasAuthoritativeHostState = true,
                latestHostVisible = false,
                relativeMouseForced = false
            )
        )

        // 3. Normal 2D desktop (host cursor visible, relativeMouseForced == false): show cursor.
        assertTrue(
            RemoteCursorOverlayView.shouldShowCursorOnLocalDelta(
                hasAuthoritativeHostState = true,
                latestHostVisible = true,
                relativeMouseForced = false
            )
        )

        // 4. Manual Relative Mouse (FPS) override ON: stay hidden even if host reported visible = true.
        assertFalse(
            RemoteCursorOverlayView.shouldShowCursorOnLocalDelta(
                hasAuthoritativeHostState = true,
                latestHostVisible = true,
                relativeMouseForced = true
            )
        )
    }

    @Test
    fun dirtyRectBoundsAndUnionCoverPreviousAndCurrentCursorWithoutFullScreenInvalidate() {
        // Hidden cursor yields null bounds
        assertEquals(
            null,
            RemoteCursorOverlayView.computeCursorBoundsPx(
                visible = false,
                xNorm = 0.5f,
                yNorm = 0.5f,
                viewWidth = 2560,
                viewHeight = 1600,
                density = 2.0f
            )
        )

        // Bitmap cursor at (0.5, 0.5) on 2560x1600 (4.1MP) tablet -> tiny ~48x48px dirty rect!
        val prev = RemoteCursorOverlayView.computeCursorBoundsPx(
            visible = true,
            xNorm = 0.50f,
            yNorm = 0.50f,
            viewWidth = 2560,
            viewHeight = 1600,
            density = 2.0f,
            bitmapWidth = 32,
            bitmapHeight = 32,
            hotX = 4,
            hotY = 4
        )!!
        val curr = RemoteCursorOverlayView.computeCursorBoundsPx(
            visible = true,
            xNorm = 0.51f,
            yNorm = 0.505f,
            viewWidth = 2560,
            viewHeight = 1600,
            density = 2.0f,
            bitmapWidth = 32,
            bitmapHeight = 32,
            hotX = 4,
            hotY = 4
        )!!
        val union = RemoteCursorOverlayView.computeDirtyUnionPx(prev, curr)!!
        assertEquals(minOf(prev.left, curr.left), union.left)
        assertEquals(minOf(prev.top, curr.top), union.top)
        assertEquals(maxOf(prev.right, curr.right), union.right)
        assertEquals(maxOf(prev.bottom, curr.bottom), union.bottom)
        val unionArea = (union.right - union.left) * (union.bottom - union.top)
        assertTrue(
            "Dirty union area ($unionArea px) must be tiny compared to full 4.1MP screen",
            unionArea < 25_000
        )

        // Hiding cursor returns prev bounds alone so old cursor pixels are erased cleanly
        assertEquals(prev, RemoteCursorOverlayView.computeDirtyUnionPx(prev, null))
        assertEquals(curr, RemoteCursorOverlayView.computeDirtyUnionPx(null, curr))
        assertEquals(null, RemoteCursorOverlayView.computeDirtyUnionPx(null, null))
    }

    @Test
    fun deferredReconcileTimerOnlyArmsOnStateTransitionsAcross120HzDeltas() {
        // First delta transitions unscheduled -> ARM_NEW
        assertEquals(
            RemoteCursorOverlayView.DeferredTimerTransition.ARM_NEW,
            RemoteCursorOverlayView.decideDeferredTimerTransition(
                currentlyScheduled = false,
                currentDueAtMs = 0L,
                nowMs = 1_000L,
                desiredDelayMs = 96L
            )
        )

        // Subsequent 120Hz deltas while already armed (due at 1096ms) must KEEP_EXISTING (0 reposts!)
        for (tick in 1..10) {
            val nowMs = 1_000L + tick * 8L
            assertEquals(
                RemoteCursorOverlayView.DeferredTimerTransition.KEEP_EXISTING,
                RemoteCursorOverlayView.decideDeferredTimerTransition(
                    currentlyScheduled = true,
                    currentDueAtMs = 1_096L,
                    nowMs = nowMs,
                    desiredDelayMs = 96L
                )
            )
        }

        // Materially earlier wakeup (>8ms sooner) reschedules earlier
        assertEquals(
            RemoteCursorOverlayView.DeferredTimerTransition.RESCHEDULE_EARLIER,
            RemoteCursorOverlayView.decideDeferredTimerTransition(
                currentlyScheduled = true,
                currentDueAtMs = 1_500L,
                nowMs = 1_050L,
                desiredDelayMs = 60L
            )
        )

        // Zero delay cancels active timer (and no-ops when already unscheduled)
        assertEquals(
            RemoteCursorOverlayView.DeferredTimerTransition.CANCEL,
            RemoteCursorOverlayView.decideDeferredTimerTransition(
                currentlyScheduled = true,
                currentDueAtMs = 1_096L,
                nowMs = 1_020L,
                desiredDelayMs = 0L
            )
        )
        assertEquals(
            RemoteCursorOverlayView.DeferredTimerTransition.KEEP_EXISTING,
            RemoteCursorOverlayView.decideDeferredTimerTransition(
                currentlyScheduled = false,
                currentDueAtMs = 0L,
                nowMs = 1_020L,
                desiredDelayMs = 0L
            )
        )
    }
}
