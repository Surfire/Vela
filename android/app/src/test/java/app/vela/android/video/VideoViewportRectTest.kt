package app.vela.android.video

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class VideoViewportRectTest {

    @Test
    fun exactAspectMatchFillsContainerWithoutOffsets() {
        val rect = VideoViewportRect.computeFitRect(
            containerW = 1080,
            containerH = 2400,
            remoteW = 1080,
            remoteH = 2400
        )
        assertEquals(VideoViewportRect(left = 0, top = 0, width = 1080, height = 2400), rect)
        assertTrue(rect.isValid)

        val (nx, ny) = rect.mapTouchToNormalized(540f, 1200f)
        assertEquals(0.5f, nx, 1e-4f)
        assertEquals(0.5f, ny, 1e-4f)
    }

    @Test
    fun portraitRemoteInWiderContainerProducesCenteredPillarbox() {
        // Remote aspect = 1260 / 2800 = 0.45; container = 1440 x 2400 (aspect 0.6)
        // Expected fitH = 2400, fitW = 2400 * 0.45 = 1080, left = (1440 - 1080) / 2 = 180
        val rect = VideoViewportRect.computeFitRect(
            containerW = 1440,
            containerH = 2400,
            remoteW = 1260,
            remoteH = 2800
        )
        assertEquals(VideoViewportRect(left = 180, top = 0, width = 1080, height = 2400), rect)

        // Edges of active video map to 0.0 and 1.0
        val (leftNx, topNy) = rect.mapTouchToNormalized(180f, 0f)
        assertEquals(0f, leftNx, 1e-5f)
        assertEquals(0f, topNy, 1e-5f)

        val (rightNx, bottomNy) = rect.mapTouchToNormalized(1260f, 2400f)
        assertEquals(1f, rightNx, 1e-5f)
        assertEquals(1f, bottomNy, 1e-5f)

        // Touches in pillarbox black bars clamp cleanly and are outside contains()
        assertFalse(rect.contains(50f, 1200f))
        assertFalse(rect.contains(1350f, 1200f))
        assertTrue(rect.contains(180f, 0f))
        assertTrue(rect.contains(1260f, 2400f))

        val (clampedLeft, midY) = rect.mapTouchToNormalized(50f, 1200f)
        assertEquals(0f, clampedLeft, 1e-5f)
        assertEquals(0.5f, midY, 1e-5f)

        val (clampedRight, _) = rect.mapTouchToNormalized(1400f, 1200f)
        assertEquals(1f, clampedRight, 1e-5f)
    }

    @Test
    fun landscapeRemoteInPortraitContainerProducesCenteredLetterbox() {
        // Remote 1920 x 1080 (16:9) inside 1080 x 2400 portrait container
        // fitW = 1080, fitH = round(1080 * 1080 / 1920) = 608, top = (2400 - 608) / 2 = 896
        val rect = VideoViewportRect.computeFitRect(
            containerW = 1080,
            containerH = 2400,
            remoteW = 1920,
            remoteH = 1080
        )
        assertEquals(VideoViewportRect(left = 0, top = 896, width = 1080, height = 608), rect)

        // Center of container maps to exact center (0.5, 0.5) of remote display
        val (cx, cy) = rect.mapTouchToNormalized(540f, 1200f)
        assertEquals(0.5f, cx, 1e-4f)
        assertEquals(0.5f, cy, 1e-4f)

        // Quarter point inside video viewport
        val (qx, qy) = rect.mapTouchToNormalized(270f, 896f + 152f)
        assertEquals(0.25f, qx, 1e-4f)
        assertEquals(0.25f, qy, 1e-4f)

        // Top/bottom letterbox bars clamp to 0.0 / 1.0
        assertFalse(rect.contains(540f, 400f))
        assertFalse(rect.contains(540f, 2000f))
        assertEquals(0f, rect.mapTouchToNormalized(540f, 400f).second, 1e-5f)
        assertEquals(1f, rect.mapTouchToNormalized(540f, 2000f).second, 1e-5f)
    }

    @Test
    fun landscapeRemoteInLandscapeContainerFitsAccurately() {
        // Remote 2560 x 1600 (16:10) inside 2400 x 1080 (20:9) container
        // Container is wider than remote -> pillarbox: fitH = 1080, fitW = round(1080 * 1.6) = 1728, left = 336
        val rect = VideoViewportRect.computeFitRect(
            containerW = 2400,
            containerH = 1080,
            remoteW = 2560,
            remoteH = 1600
        )
        assertEquals(VideoViewportRect(left = 336, top = 0, width = 1728, height = 1080), rect)
        assertTrue(rect.contains(1200f, 540f))
        val (nx, ny) = rect.mapTouchToNormalized(336f + 864f, 540f)
        assertEquals(0.5f, nx, 1e-4f)
        assertEquals(0.5f, ny, 1e-4f)
    }

    @Test
    fun zeroOrNegativeRemoteDimensionsFallbackToFullContainer() {
        assertEquals(
            VideoViewportRect(0, 0, 1080, 2200),
            VideoViewportRect.computeFitRect(1080, 2200, 0, 0)
        )
        assertEquals(
            VideoViewportRect(0, 0, 1080, 2200),
            VideoViewportRect.computeFitRect(1080, 2200, -100, 1920)
        )
        assertEquals(
            VideoViewportRect(0, 0, 1080, 2200),
            VideoViewportRect.computeFitRect(1080, 2200, 1080, 0)
        )
    }

    @Test
    fun zeroContainerDimensionsReturnInvalidRectSafely() {
        val rect = VideoViewportRect.computeFitRect(0, 0, 1260, 2800)
        assertFalse(rect.isValid)
        assertFalse(rect.contains(0f, 0f))
        assertEquals(0f to 0f, rect.mapTouchToNormalized(100f, 100f))
    }

    @Test
    fun imeShiftReturnsZeroWhenKeyboardHiddenOrInputAboveKeyboard() {
        val viewport = VideoViewportRect(left = 3, top = 0, width = 1254, height = 2666)
        assertEquals(0f, VideoViewportRect.computeImeShiftYPx(viewport, 2666, 0, 0.90f, 200), 1e-3f)
        // Top browser URL bar (yNorm=0.08) stays completely steady when keyboard opens
        assertEquals(0f, VideoViewportRect.computeImeShiftYPx(viewport, 2666, 920, 0.08f, 200), 1e-3f)
    }

    @Test
    fun imeShiftPansViewportUpwardWhenBottomInputCoveredByKeyboard() {
        val viewport = VideoViewportRect(left = 3, top = 0, width = 1254, height = 2666)
        // visibleBottom = 2666 - 920 - 200 = 1546; focusY = 0.85 * 2666 = 2266.1 -> shift = 720.1
        val shift = VideoViewportRect.computeImeShiftYPx(viewport, 2666, 920, 0.85f, 200)
        assertEquals(720.1f, shift, 0.2f)
        // Extreme bottom (yNorm=1.0) clamps smoothly at imeBottomInsetPx (920)
        val clamped = VideoViewportRect.computeImeShiftYPx(viewport, 2666, 920, 1.0f, 200)
        assertEquals(920f, clamped, 1e-3f)
    }

    @Test
    fun imeShiftPushesLetterboxedViewportIntoTopBlackSpaceAndComputesWindowOverlap() {
        // 16:9 landscape remote desktop letterboxed inside a 1080x2400 portrait phone
        val letterboxed = VideoViewportRect.computeFitRect(1080, 2400, 1920, 1080)
        assertTrue(letterboxed.top > 800)
        // With a tall 1350px IME + 216px clearance, visibleBottom = 834 (< letterboxed.top=896).
        // Viewport must glide UP into the empty top black space instead of stalling at viewport.top!
        val shift = VideoViewportRect.computeImeShiftYPx(letterboxed, 2400, 1350, 0.50f, 216)
        assertTrue("Expected positive shift into top letterbox area, got $shift", shift > 300f)

        // Edge-to-edge Android 11+: rawImeBottom=900, root spans [100..2400] (cutout top=100, rootH=2300)
        assertEquals(
            900,
            VideoViewportRect.computeEffectiveImeOverlapPx(
                decorHeight = 2400,
                rootTopInWindow = 100,
                rootHeight = 2300,
                rawImeBottomPx = 900,
                visibleFrameBottomPx = 2400,
                navBarBottomPx = 0
            )
        )
        // Android 11+ (API 30+, allowVisibleFrameFallback=false): when rawImeBottomPx == 0,
        // stale OEM visibleFrame (e.g. vivo API 37 visibleFrameBottom=1746 after IME close)
        // MUST NEVER re-lock overlap non-zero!
        assertEquals(
            0,
            VideoViewportRect.computeEffectiveImeOverlapPx(
                decorHeight = 2772,
                rootTopInWindow = 106,
                rootHeight = 2666,
                rawImeBottomPx = 0,
                visibleFrameBottomPx = 1746,
                navBarBottomPx = 63,
                allowVisibleFrameFallback = false
            )
        )
        // Android 10 (API 29, allowVisibleFrameFallback=true): visible frame fallback still works
        assertEquals(
            900,
            VideoViewportRect.computeEffectiveImeOverlapPx(
                decorHeight = 2400,
                rootTopInWindow = 0,
                rootHeight = 2400,
                rawImeBottomPx = 0,
                visibleFrameBottomPx = 1500,
                navBarBottomPx = 0,
                allowVisibleFrameFallback = true
            )
        )
        // adjustResize already shrank root to 0..1500 above keyboard -> overlap is 0 (zero double-shift!)
        assertEquals(
            0,
            VideoViewportRect.computeEffectiveImeOverlapPx(
                decorHeight = 2400,
                rootTopInWindow = 0,
                rootHeight = 1500,
                rawImeBottomPx = 900,
                visibleFrameBottomPx = 1500,
                navBarBottomPx = 0
            )
        )
    }

    @Test
    fun imeViewportSyncTracksOverlappingAnimationsAndRecoversDroppedOnEnd() {
        val sync = ImeViewportSyncState()

        // Overlapping OEM animations (e.g. vivo PHASE_CLIENT_ON_CONTROLS_CHANGED):
        // ending anim1 while anim2 is still running must NOT clear animation-active prematurely.
        sync.onAnimationPrepare(token = 1, nowMs = 1000L)
        sync.onAnimationPrepare(token = 2, nowMs = 1010L)
        assertFalse(sync.onAnimationEnd(token = 1, nowMs = 1020L))
        assertTrue(sync.isAnimationActive)
        assertEquals(
            ImeViewportSyncState.ApplyDecision.DEFER_TO_ANIMATION,
            sync.onApplyWindowInsets(imeReportedVisible = false, rawImeBottomPx = 0, nowMs = 1030L)
        )
        assertTrue(sync.onAnimationEnd(token = 2, nowMs = 1200L))
        assertFalse(sync.isAnimationActive)
        assertEquals(
            ImeViewportSyncState.ApplyDecision.APPLY_IMMEDIATE,
            sync.onApplyWindowInsets(imeReportedVisible = false, rawImeBottomPx = 0, nowMs = 1210L)
        )
        // Post-onShown OEM overshoot settle (e.g. vivo 1068 -> 1026 within 250ms) applies immediately without reverse bounce
        assertEquals(
            ImeViewportSyncState.ApplyDecision.APPLY_IMMEDIATE,
            sync.onApplyWindowInsets(imeReportedVisible = true, rawImeBottomPx = 1026, nowMs = 1350L)
        )
        assertFalse(
            ImeViewportShiftPolicy.shouldApplyTextFocusShift(
                imeVisible = true,
                focusActive = false,
                currentShiftPx = 921f,
                targetShiftPx = 0f,
                hysteresisPx = 48f
            )
        )
        assertFalse(
            ImeViewportShiftPolicy.shouldApplyTextFocusShift(
                imeVisible = true,
                focusActive = true,
                currentShiftPx = 849f,
                targetShiftPx = 847f,
                hysteresisPx = 48f
            )
        )
        assertTrue(
            ImeViewportShiftPolicy.shouldApplyTextFocusShift(
                imeVisible = true,
                focusActive = true,
                currentShiftPx = 849f,
                targetShiftPx = 192f,
                hysteresisPx = 48f
            )
        )

        // Dropped `onEnd`: while fresh (<450ms), touch self-heal does NOT disrupt active animation.
        sync.onAnimationPrepare(token = 3, nowMs = 2000L)
        assertFalse(
            sync.shouldSelfHealOnUserInput(
                apiAtLeastR = true,
                rootImeVisible = false,
                rootImeBottomPx = 0,
                currentShiftY = 920f,
                surfaceTranslationY = -920f,
                cursorTranslationY = -920f,
                nowMs = 2100L
            )
        )
        // Once stale (>450ms with no progress/onEnd), both watchdog expiry and touch-time self-heal
        // immediately clear the stuck token and zero out raw IME bottom & view shift!
        assertTrue(
            sync.shouldSelfHealOnUserInput(
                apiAtLeastR = true,
                rootImeVisible = false,
                rootImeBottomPx = 0,
                currentShiftY = 920f,
                surfaceTranslationY = -920f,
                cursorTranslationY = -920f,
                nowMs = 2500L
            )
        )
        assertFalse(sync.isAnimationActive)
        assertEquals(
            0,
            sync.resolveRawImeBottomPx(
                apiAtLeastR = true,
                imeReportedVisible = false,
                rawInsetsBottomPx = 1026,
                nowMs = 2500L
            )
        )

        // Zero hot-path work when already settled at 0f:
        assertFalse(
            sync.shouldSelfHealOnUserInput(
                apiAtLeastR = true,
                rootImeVisible = false,
                rootImeBottomPx = 0,
                currentShiftY = 0f,
                surfaceTranslationY = 0f,
                cursorTranslationY = 0f,
                nowMs = 2600L
            )
        )
    }

    @Test
    fun remotePointerDeltaSpaceMatchesMacLogicalPointsAndWindowsPhysicalPixels() {
        // macOS @2x virtual display (1056x2240 px = 528x1120 logical pt) displayed in 1257x2666 phone viewport:
        // local cursor delta MUST divide by 528x1120 (NOT 1257x2666, which caused 2.38x slowdown/offset!).
        val (macDnx, macDny) = RemotePointerDeltaSpace.computeNormalizedDelta(
            dx = 52.8f,
            dy = 112.0f,
            hostOs = "macos",
            remoteWidth = 1056,
            remoteHeight = 2240,
            remoteScale = 2,
            viewportWidth = 1257,
            viewportHeight = 2666
        )
        assertEquals(0.10f, macDnx, 1e-4f)
        assertEquals(0.10f, macDny, 1e-4f)

        // Windows host moves in physical Win32 desktop pixels regardless of DPI scale.
        val (winDnx, winDny) = RemotePointerDeltaSpace.computeNormalizedDelta(
            dx = 256.0f,
            dy = 144.0f,
            hostOs = "windows",
            remoteWidth = 2560,
            remoteHeight = 1440,
            remoteScale = 2,
            viewportWidth = 1257,
            viewportHeight = 707
        )
        assertEquals(0.10f, winDnx, 1e-4f)
        assertEquals(0.10f, winDny, 1e-4f)

        // Unknown remote dimensions fall back safely to viewport dimensions.
        val (fbDnx, fbDny) = RemotePointerDeltaSpace.computeNormalizedDelta(
            dx = 100f,
            dy = 200f,
            hostOs = "macos",
            remoteWidth = 0,
            remoteHeight = 0,
            remoteScale = 2,
            viewportWidth = 1000,
            viewportHeight = 2000
        )
        assertEquals(0.10f, fbDnx, 1e-4f)
        assertEquals(0.10f, fbDny, 1e-4f)
    }
}
