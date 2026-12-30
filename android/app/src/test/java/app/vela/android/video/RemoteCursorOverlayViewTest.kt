package app.vela.android.video

import android.graphics.Bitmap
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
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

    @Test
    fun staleInputEchoSeqUpdatesShapeBitmapYetPreservesCursorPositionWithZeroSnapBack() {
        val view = RemoteCursorOverlayView(ApplicationProvider.getApplicationContext())
        val shape1 = Bitmap.createBitmap(32, 32, Bitmap.Config.ARGB_8888)
        val shape2 = Bitmap.createBitmap(32, 32, Bitmap.Config.ARGB_8888)

        // Establish authoritative position at x=0.75 with causal echo seq=55
        view.applyLocalPosition(0.75f, 0.40f, inputSeq = 55)
        view.updateFromHost(
            visible = true,
            hotX = 4,
            hotY = 4,
            width = 32,
            height = 32,
            xNorm = 0.75f,
            yNorm = 0.40f,
            shapeHash = 0x1001L,
            decodedBitmap = shape1,
            inBounds = true,
            inputEchoSeq = 55
        )
        assertEquals(0.75f, view.currentXNorm, 1e-6f)
        assertEquals(55, view.currentLastEchoedInputSeq)

        // Delayed out-of-order 0x06 packet arrives with stale inputEchoSeq=50 (< 55) and old x=0.40:
        // MUST cache the new shape bitmap & active hash, yet preserve cursorXNorm=0.75 (0px snap-back!).
        view.updateFromHost(
            visible = true,
            hotX = 8,
            hotY = 8,
            width = 32,
            height = 32,
            xNorm = 0.40f,
            yNorm = 0.15f,
            shapeHash = 0x2002L,
            decodedBitmap = shape2,
            inBounds = true,
            inputEchoSeq = 50
        )
        assertEquals(0.75f, view.currentXNorm, 1e-6f)
        assertEquals(0.40f, view.currentYNorm, 1e-6f)
        assertEquals(55, view.currentLastEchoedInputSeq)
        assertEquals(0x2002L, view.currentActiveShapeHash)
        assertTrue(view.hasCachedShape(0x2002L))
    }

    @Test
    fun inputEchoSeqWraparound65535To1AcceptsNewerAndRejectsOlder() {
        val view = RemoteCursorOverlayView(ApplicationProvider.getApplicationContext())

        view.applyLocalPosition(0.60f, 0.50f, inputSeq = 65535)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.60f,
            yNorm = 0.50f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 65535
        )
        assertEquals(65535, view.currentLastEchoedInputSeq)
        assertEquals(0.60f, view.currentXNorm, 1e-6f)

        // Wraparound 65535 -> 1 MUST advance lastEchoedInputSeq to 1 and apply coordinate cleanly.
        val wrappedSeq = RemoteCursorOverlayView.nextInputSeq(65535)
        assertEquals(1, wrappedSeq)
        view.applyLocalPosition(0.80f, 0.55f, inputSeq = wrappedSeq)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.80f,
            yNorm = 0.55f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 1
        )
        assertEquals(1, view.currentLastEchoedInputSeq)
        assertEquals(0.80f, view.currentXNorm, 1e-6f)

        // Stale pre-wrap seq=65534 arriving after seq=1 MUST be ignored for position!
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.10f,
            yNorm = 0.10f,
            shapeHash = 2L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 65534
        )
        assertEquals(1, view.currentLastEchoedInputSeq)
        assertEquals(0.80f, view.currentXNorm, 1e-6f)
        assertEquals(2L, view.currentActiveShapeHash)
    }

    @Test
    fun midSwipePngShapePacketWithZeroEchoSeqUpdatesShapeWithoutSnappingPositionBackward() {
        val view = RemoteCursorOverlayView(ApplicationProvider.getApplicationContext())
        val ibeamBitmap = Bitmap.createBitmap(32, 32, Bitmap.Config.ARGB_8888)

        // Establish causal tracking: echo seq=55 at x=0.45
        view.applyLocalPosition(0.45f, 0.50f, inputSeq = 55)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.45f,
            yNorm = 0.50f,
            shapeHash = 0xAA01L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 55
        )
        assertEquals(55, view.currentLastEchoedInputSeq)

        // User is mid-swipe: localInputSeq=60 > lastEchoedInputSeq=55 at x=0.82
        view.applyLocalDelta(0.37f, 0.0f, inputSeq = 60)
        assertEquals(0.82f, view.currentXNorm, 1e-5f)
        assertEquals(60, view.currentLastLocalInputSeq)

        // A 0x06 PNG shape packet arrives with inputEchoSeq=0 (stripped on wire) and stale x=0.45:
        // MUST cache the new shape bitmap and keep cursorXNorm at 0.82 with zero snap-back!
        view.updateFromHost(
            visible = true,
            hotX = 6,
            hotY = 12,
            width = 32,
            height = 32,
            xNorm = 0.45f,
            yNorm = 0.50f,
            shapeHash = 0xBB02L,
            decodedBitmap = ibeamBitmap,
            inBounds = true,
            inputEchoSeq = 0
        )
        assertEquals(0.82f, view.currentXNorm, 1e-5f)
        assertEquals(0xBB02L, view.currentActiveShapeHash)
        assertTrue(view.hasCachedShape(0xBB02L))
    }

    @Test
    fun offDisplayReentryResumesFromLastKnownInBoundsPositionInsteadOfTeleportingToCenter() {
        val view = RemoteCursorOverlayView(ApplicationProvider.getApplicationContext())

        // Brand-new session before any coordinate has ever been seen: starts at (0.5, 0.5)
        view.applyLocalDelta(0.05f, -0.05f, inputSeq = 1)
        assertEquals(0.55f, view.currentXNorm, 1e-5f)
        assertEquals(0.45f, view.currentYNorm, 1e-5f)

        // Host reports authoritative in-bounds cursor at (0.82, 0.25)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.82f,
            yNorm = 0.25f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 1
        )
        assertEquals(0.82f, view.currentXNorm, 1e-5f)
        assertEquals(0.25f, view.currentYNorm, 1e-5f)

        // Cursor temporarily leaves virtual display (visible=false, inBounds=false)
        view.updateFromHost(
            visible = false,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0f,
            yNorm = 0f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = false,
            inputEchoSeq = 1
        )
        assertFalse(view.isCursorVisible)

        // Next trackpad swipe MUST resume from last known in-bounds (0.82, 0.25) -> (0.85, 0.30),
        // matching Windows VirtualCursorState::resolve_effective_point instead of warping to (0.5, 0.5)!
        view.applyLocalDelta(0.03f, 0.05f, inputSeq = 2)
        assertEquals(0.85f, view.currentXNorm, 1e-5f)
        assertEquals(0.30f, view.currentYNorm, 1e-5f)

        // Resetting prediction hold (display switch) restores fresh-display center default
        view.resetLocalPredictionHold()
        view.clearShapes()
        view.applyLocalDelta(0.04f, 0.02f, inputSeq = 3)
        assertEquals(0.54f, view.currentXNorm, 1e-5f)
        assertEquals(0.52f, view.currentYNorm, 1e-5f)
    }

    @Test
    fun zeroSeqQueuedDeltaNeverWipesCausalSeqAndHoldsUntilFlushStampsSeq() {
        val view = RemoteCursorOverlayView(ApplicationProvider.getApplicationContext())

        view.applyLocalPosition(0.40f, 0.50f, inputSeq = 10)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.40f,
            yNorm = 0.50f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 10
        )
        assertEquals(10, view.currentLastLocalInputSeq)

        // Queued delta before VSYNC flush passes inputSeq=0 -> keeps lastLocalInputSeq=10 AND holds
        // against a concurrent echo=10 packet so cursor never snaps back mid-VSYNC!
        view.applyLocalDelta(0.20f, 0.0f, inputSeq = 0)
        assertEquals(10, view.currentLastLocalInputSeq)
        assertEquals(0.60f, view.currentXNorm, 1e-5f)

        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.40f,
            yNorm = 0.50f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 10
        )
        assertEquals(0.60f, view.currentXNorm, 1e-5f)

        // Flush allocates contiguous seq=11 and stamps view -> matching host echo=11 reconciles cleanly.
        view.updateLastLocalInputSeq(11)
        assertEquals(11, view.currentLastLocalInputSeq)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.62f,
            yNorm = 0.50f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 11
        )
        assertEquals(0.62f, view.currentXNorm, 1e-5f)
    }

    @Test
    fun exam_rc5_5g_rtt_spike_958ms_never_snaps_cursor_backward_at_500ms() {
        // Reproduces v0.9.0-rc.5 5G field log (2026-12-30T09:16:45Z): baseline RTT was 31ms
        // (old fallback = max(500ms, 3*31+180) = 500ms), then 5G spiked to 958ms right after
        // finger lift. Because NO physical host mouse moved after prediction, the cursor MUST NOT
        // snap backward to pre-swipe x=0.20 at +500ms or +958ms!
        val lastLocalMs = 10_000L
        val preSwipeHostMs = 9_900L
        val baselineRttMs = 31L

        // At +500ms (old bug threshold): MUST hold predicted x=0.78!
        val at500 = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.78f,
            currentYNorm = 0.50f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.20f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 500L,
            liveRttMs = baselineRttMs,
            hostUpdateAtMs = preSwipeHostMs,
            localInputSeq = 42,
            hostEchoSeq = 41,
            hostMovedAfterPrediction = false
        )
        assertEquals(0.78f, at500.xNorm, 1e-6f)
        assertTrue("in-flight 5G echo must keep holding past 500ms", at500.nextDelayMs >= 1_500L)

        // At +958ms (live 5G RTT spike): STILL holds x=0.78!
        val at958 = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = at500.xNorm,
            currentYNorm = at500.yNorm,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.20f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 958L,
            liveRttMs = baselineRttMs,
            hostUpdateAtMs = preSwipeHostMs,
            localInputSeq = 42,
            hostEchoSeq = 41,
            hostMovedAfterPrediction = false
        )
        assertEquals(0.78f, at958.xNorm, 1e-6f)

        // When delayed causal echo seq=42 finally lands at +970ms -> zero-wait immediate reconcile!
        val arrived = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = at958.xNorm,
            currentYNorm = at958.yNorm,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.77f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 970L,
            liveRttMs = baselineRttMs,
            hostUpdateAtMs = lastLocalMs + 970L,
            localInputSeq = 42,
            hostEchoSeq = 42,
            hostMovedAfterPrediction = false
        )
        assertEquals(0.77f, arrived.xNorm, 1e-6f)
        assertEquals(0L, arrived.nextDelayMs)
    }

    @Test
    fun exam_rc5_real_physical_host_mouse_motion_and_focus_notice_reconcile_promptly() {
        // 1. When physical host mouse independently moved AFTER local prediction, fallback stays fast (500ms).
        val lastLocalMs = 20_000L
        val fastSnap = RemoteCursorOverlayView.stepDeferredReconcile(
            currentXNorm = 0.80f,
            currentYNorm = 0.50f,
            currentVisible = true,
            hostVisible = true,
            hostXNorm = 0.30f,
            hostYNorm = 0.50f,
            lastLocalPredictionMs = lastLocalMs,
            nowMs = lastLocalMs + 500L,
            liveRttMs = 30L,
            hostUpdateAtMs = lastLocalMs + 40L,
            localInputSeq = 60,
            hostEchoSeq = 55,
            hostMovedAfterPrediction = true
        )
        assertEquals(0.30f, fastSnap.xNorm, 1e-6f)
        assertEquals(0L, fastSnap.nextDelayMs)

        // 2. When host emits FocusRequiredNotice (genuine physical HID active), onFocusRequiredNotice()
        //    reconciles to authoritative host cursor immediately (0ms wait!).
        val view = RemoteCursorOverlayView(ApplicationProvider.getApplicationContext())
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.25f,
            yNorm = 0.35f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 70
        )
        view.applyLocalDelta(0.40f, 0.10f, inputSeq = 71)
        assertEquals(0.65f, view.currentXNorm, 1e-5f)

        view.onFocusRequiredNotice()
        assertEquals(0.25f, view.currentXNorm, 1e-5f)
        assertEquals(0.35f, view.currentYNorm, 1e-5f)
        assertEquals(0, view.currentLastLocalInputSeq)
    }

    @Test
    fun exam_rc5_drs_same_orientation_resize_preserves_cursor_prediction_hold() {
        // Same-monitor, same-orientation DRS scaling (2600x1200 -> 1920x886 -> 1600x738 -> 1280x590):
        // normalized [0, 1] cursor space is invariant -> MUST NOT reset local prediction hold!
        assertFalse(
            RemoteCursorOverlayView.shouldResetPredictionOnDisplayChanged(
                prevWidth = 2600,
                prevHeight = 1200,
                incomingWidth = 1920,
                incomingHeight = 886,
                isDisplaySwitchTransition = false,
                isRotationTransition = false
            )
        )
        assertFalse(
            RemoteCursorOverlayView.shouldResetPredictionOnDisplayChanged(
                prevWidth = 1600,
                prevHeight = 738,
                incomingWidth = 1280,
                incomingHeight = 590,
                isDisplaySwitchTransition = false,
                isRotationTransition = false
            )
        )

        // Real display switch or orientation flip MUST reset local prediction hold!
        assertTrue(
            RemoteCursorOverlayView.shouldResetPredictionOnDisplayChanged(
                prevWidth = 2600,
                prevHeight = 1200,
                incomingWidth = 1200,
                incomingHeight = 2600,
                isDisplaySwitchTransition = false,
                isRotationTransition = false
            )
        )
        assertTrue(
            RemoteCursorOverlayView.shouldResetPredictionOnDisplayChanged(
                prevWidth = 1920,
                prevHeight = 1080,
                incomingWidth = 2560,
                incomingHeight = 1440,
                isDisplaySwitchTransition = true,
                isRotationTransition = false
            )
        )
        assertTrue(
            RemoteCursorOverlayView.shouldResetPredictionOnDisplayChanged(
                prevWidth = 1920,
                prevHeight = 1080,
                incomingWidth = 1080,
                incomingHeight = 1920,
                isDisplaySwitchTransition = false,
                isRotationTransition = true
            )
        )
    }

    @Test
    fun exam_rc5_direct_touch_button_never_poisons_causal_input_seq() {
        val view = RemoteCursorOverlayView(ApplicationProvider.getApplicationContext())

        // Establish causal sync at (0.30, 0.50) with seq=20
        view.applyLocalPosition(0.30f, 0.50f, inputSeq = 20)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.30f,
            yNorm = 0.50f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 20
        )
        assertEquals(20, view.currentLastLocalInputSeq)
        assertEquals(20, view.currentLastEchoedInputSeq)

        // Direct-touch click at (0.80, 0.40) sends PointerButton (no wire input_seq):
        // MUST move cursor locally WITHOUT writing a phantom unsent seq into lastLocalInputSeq!
        view.applyLocalPosition(0.80f, 0.40f, inputSeq = 0, expectCausalSeq = false)
        assertEquals(0.80f, view.currentXNorm, 1e-5f)
        assertEquals(0.40f, view.currentYNorm, 1e-5f)
        assertEquals(
            "PointerButton without wire input_seq must not pollute lastLocalInputSeq",
            0,
            view.currentLastLocalInputSeq
        )

        // Stale pre-click host echo (seq=20 at x=0.30) arriving right after tap MUST NOT snap cursor back!
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.30f,
            yNorm = 0.50f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 20
        )
        assertEquals(0.80f, view.currentXNorm, 1e-5f)

        // Subsequent swipe with seq=21 resumes exact causal tracking cleanly!
        view.applyLocalDelta(0.05f, 0.0f, inputSeq = 21)
        assertEquals(21, view.currentLastLocalInputSeq)
        view.updateFromHost(
            visible = true,
            hotX = 0,
            hotY = 0,
            width = 32,
            height = 32,
            xNorm = 0.85f,
            yNorm = 0.40f,
            shapeHash = 1L,
            decodedBitmap = null,
            inBounds = true,
            inputEchoSeq = 21
        )
        assertEquals(0.85f, view.currentXNorm, 1e-5f)
    }
}
