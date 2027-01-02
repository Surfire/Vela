package app.vela.android.ui

import app.vela.android.input.ChordedSecondaryRole
import app.vela.android.input.GesturePreset
import app.vela.android.input.MacModifiers
import app.vela.android.input.ThreeFingerRole
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.session.HostSlotStatus
import app.vela.android.session.ImeStickyModifierChordResolver
import app.vela.android.session.SessionHostSummary
import app.vela.android.session.SessionUiState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionMoreSheetPolicyTest {

    @Test
    fun multiHostCardShowsOnlyWhenMoreThanOneHostExists() {
        val singleHost = listOf(
            SessionHostSummary("mac-1", "MacBook Pro", "macos", HostSlotStatus.ACTIVE, isActive = true)
        )
        val dualHost = singleHost + SessionHostSummary(
            "win-1", "Windows PC", "windows", HostSlotStatus.WARM_STANDBY, isActive = false
        )
        assertFalse(shouldShowMultiHostSwitcherCard(emptyList()))
        assertFalse(shouldShowMultiHostSwitcherCard(singleHost))
        assertTrue(shouldShowMultiHostSwitcherCard(dualHost))
    }

    @Test
    fun displayPlacementHidesOnPhysicalMonitorAndShowsOnVirtualOrLegacyHost() {
        val onVirtual = SessionUiState(hostSupportsDisplaySwitch = true, activeDisplayId = "virtual")
        val onPhysicalPrimary = SessionUiState(hostSupportsDisplaySwitch = true, activeDisplayId = "primary")
        val onPhysicalSecondary = SessionUiState(hostSupportsDisplaySwitch = true, activeDisplayId = "physical:2")
        val legacyHost = SessionUiState(hostSupportsDisplaySwitch = false, activeDisplayId = "")

        assertTrue(shouldShowDisplayPlacementInMoreSheet(onVirtual))
        assertFalse(shouldShowDisplayPlacementInMoreSheet(onPhysicalPrimary))
        assertFalse(shouldShowDisplayPlacementInMoreSheet(onPhysicalSecondary))
        assertTrue(shouldShowDisplayPlacementInMoreSheet(legacyHost))
    }

    @Test
    fun advancedSummaryFormatsRefreshColorAndOptionalFlagsConcisely() {
        val defaults = SessionUiState(
            preferredRefreshHz = 0,
            videoColorMode = "auto",
            telemetryHudEnabled = false,
            clientCursorEnabled = true
        )
        assertEquals(
            "自动 120Hz · 自动画质",
            formatMoreSheetAdvancedSummary(defaults, maxPanelRefreshHz = 120)
        )

        val customized = SessionUiState(
            preferredRefreshHz = 60,
            videoColorMode = "444",
            telemetryHudEnabled = true,
            clientCursorEnabled = false
        )
        assertEquals(
            "60Hz · 4:4:4 · 遥测开 · 主机光标",
            formatMoreSheetAdvancedSummary(customized, maxPanelRefreshHz = 120)
        )

        val fixedPreset = defaults.copy(
            virtualDisplayResolutionMode = app.vela.android.prefs.VirtualDisplayResolutionMode.QHD_1440P
        )
        assertEquals(
            "自动 120Hz · 自动画质 · 1440p",
            formatMoreSheetAdvancedSummary(fixedPreset, maxPanelRefreshHz = 120)
        )

        val customRes = defaults.copy(
            virtualDisplayResolutionMode = app.vela.android.prefs.VirtualDisplayResolutionMode.CUSTOM,
            customVirtualDisplayResolution = app.vela.android.prefs.CustomVirtualDisplayResolution(2560, 1080, 1)
        )
        assertEquals(
            "自动 120Hz · 自动画质 · 2560×1080",
            formatMoreSheetAdvancedSummary(customRes, maxPanelRefreshHz = 120)
        )
    }

    @Test
    fun gestureCheatSheetAdaptsToPresetRoleAndHostOs() {
        val macNativeWorkspace = buildGestureCheatSheetItems(
            TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.WORKSPACE_GESTURES
            ),
            hostOs = "macos"
        )
        assertTrue(macNativeWorkspace.any { it.gesture.contains("三指") && it.action.contains("Mission Control") })
        assertTrue(macNativeWorkspace.any { it.action.contains("⌘[") })

        val macThreeFingerDrag = buildGestureCheatSheetItems(
            TouchpadTuningConfig(
                preset = GesturePreset.MAC_NATIVE,
                threeFingerRole = ThreeFingerRole.THREE_FINGER_DRAG
            ),
            hostOs = "macos"
        )
        assertTrue(macThreeFingerDrag.any { it.action.contains("三指拖移") })
        assertFalse(macThreeFingerDrag.any { it.action.contains("Mission Control") })

        val winChordedPrecision = buildGestureCheatSheetItems(
            TouchpadTuningConfig(
                preset = GesturePreset.CHORDED_MODIFIER,
                chordedSecondaryRole = ChordedSecondaryRole.PRECISION_DRAG
            ),
            hostOs = "windows"
        )
        assertTrue(winChordedPrecision.any { it.action.contains("精准拖移") })
        assertTrue(winChordedPrecision.any { it.action.contains("Alt+←/→") })

        val oneHanded = buildGestureCheatSheetItems(
            TouchpadTuningConfig(
                preset = GesturePreset.ONE_HANDED_CAPSULE,
                twoFingerBackForwardEnabled = false
            ),
            hostOs = "windows"
        )
        assertTrue(oneHanded.any { it.gesture.contains("悬浮胶囊") && it.action.contains("快速切换") })
        assertFalse(oneHanded.any { it.gesture.contains("双指横向快扫") })
        assertEquals("Mac 原生多指", gesturePresetTitle(GesturePreset.MAC_NATIVE))
        assertEquals("双手修饰锚点", gesturePresetTitle(GesturePreset.CHORDED_MODIFIER))
        assertEquals("单手胶囊快扫", gesturePresetTitle(GesturePreset.ONE_HANDED_CAPSULE))
    }

    @Test
    fun controlCenterPolicyGatesGamepadRelativeMouseOverflowAndSheetSwipeDismiss() {
        assertTrue(shouldShowGamepadQuickTile("windows"))
        assertFalse(shouldShowGamepadQuickTile("macos"))

        assertTrue(isRelativeMouseControlEnabled(directTouchMode = false))
        assertFalse(isRelativeMouseControlEnabled(directTouchMode = true))

        // Explicit overflow slots override width fallback; zero overlap with primary slots
        val explicit = listOf(DockActionSlot.VOICE, DockActionSlot.SHORTCUT_STRIP)
        assertEquals(
            explicit,
            resolveControlCenterOverflowSlots(explicit, availableWidthDp = 600f, hasMultipleSwitcherTargets = true)
        )
        val fallbackSpec = DockBarLayoutPolicy.resolve(availableWidthDp = 360f, hasMultipleSwitcherTargets = true)
        val fallbackOverflow = resolveControlCenterOverflowSlots(null, availableWidthDp = 360f, hasMultipleSwitcherTargets = true)
        assertEquals(fallbackSpec.overflowSlots, fallbackOverflow)
        assertTrue(fallbackOverflow.none { it in fallbackSpec.primarySlots })

        // Control Center Level 1 navigation summaries stay concise and accurate
        val state = SessionUiState(
            hostName = "Studio Mac",
            activeDisplayId = "virtual",
            preferredRefreshHz = 0,
            videoColorMode = "auto",
            remoteAudioEnabled = true,
            directTouchMode = false,
            relativeMouseForced = true
        )
        assertTrue(formatComputersAndDisplaysSummary(state).contains("Studio Mac"))
        assertTrue(formatDisplayAndAudioSummary(state, 120).contains("声音开"))
        assertTrue(formatInputAndGesturesSummary(state).contains("相对鼠标"))
        assertTrue(formatConnectionAndDiagnosticsSummary(state).contains("保活正常"))

        // Swipe-down dismiss threshold
        assertFalse(shouldDismissSheetOnDragEnd(dragOffsetPx = 40f, velocityPxPerSec = 100f, dismissDistancePx = 120f, dismissVelocityPxPerSec = 1000f))
        assertTrue(shouldDismissSheetOnDragEnd(dragOffsetPx = 130f, velocityPxPerSec = 0f, dismissDistancePx = 120f, dismissVelocityPxPerSec = 1000f))
        assertTrue(shouldDismissSheetOnDragEnd(dragOffsetPx = 20f, velocityPxPerSec = 1200f, dismissDistancePx = 120f, dismissVelocityPxPerSec = 1000f))
    }

    @Test
    fun dockOverflowSingleSourceAndStickyImeModifierWiringStayConsistent() {
        // When the Dock resolves its layout spec with real safe horizontal insets, Control Center
        // must adopt that exact overflow list (including emptyList() on wide screens) without
        // recomputing a conflicting width check.
        val insetCompactSpec = DockBarLayoutPolicy.resolve(
            availableWidthDp = 412f,
            hasMultipleSwitcherTargets = true,
            safeHorizontalInsetDp = 48f
        )
        val propagatedCompact = resolveControlCenterOverflowSlots(
            explicitOverflowSlots = insetCompactSpec.overflowSlots,
            availableWidthDp = 412f,
            hasMultipleSwitcherTargets = true
        )
        assertEquals(insetCompactSpec.overflowSlots, propagatedCompact)
        assertTrue(propagatedCompact.none { it in insetCompactSpec.primarySlots })

        val wideSpec = DockBarLayoutPolicy.resolve(
            availableWidthDp = 900f,
            hasMultipleSwitcherTargets = true
        )
        assertTrue(wideSpec.overflowSlots.isEmpty())
        assertEquals(
            emptyList<DockActionSlot>(),
            resolveControlCenterOverflowSlots(
                explicitOverflowSlots = wideSpec.overflowSlots,
                availableWidthDp = 320f,
                hasMultipleSwitcherTargets = true
            )
        )

        // Sticky IME modifier state propagates from accessory bar to chord resolution for both macOS and Windows.
        val winCopyChord = ImeStickyModifierChordResolver.resolveTextCommit("c", MacModifiers.CONTROL)
        assertEquals(MacModifiers.CONTROL, winCopyChord?.modifiers)
        val macCopyChord = ImeStickyModifierChordResolver.resolveTextCommit("c", MacModifiers.COMMAND)
        assertEquals(MacModifiers.COMMAND, macCopyChord?.modifiers)

        // Gesture cheat-sheet reflects live collapsed handle edge for each orientation.
        val leftEdgeItems = buildGestureCheatSheetItems(
            TouchpadTuningConfig.DEFAULT,
            hostOs = "macos",
            collapsedHandleEdge = DockHandleEdge.LEFT
        )
        assertTrue(leftEdgeItems.any { it.gesture.contains("左侧") })
    }

    @Test
    fun hdr10HudBadgeAndControlCenterSummariesSurfaceHdr10OnlyForPqAndKeepSdrClean() {
        assertTrue(isHdr10Negotiated("pq"))
        assertTrue(isHdr10Negotiated("  PQ "))
        assertTrue(isHdr10Negotiated("st2084"))
        assertTrue(isHdr10Negotiated("smpte2084"))
        assertEquals("HDR10", resolveHdr10StatusBadge("pq"))

        // SDR / HLG / unset never show HDR10 badge
        for (sdrOrOther in listOf(null, "", "bt709", "srgb", "sdr", "hlg", "linear")) {
            assertFalse(isHdr10Negotiated(sdrOrOther))
            org.junit.Assert.assertNull(resolveHdr10StatusBadge(sdrOrOther))
        }

        // Control Center Display & Audio summary + Advanced summary
        val pqAuto = SessionUiState(
            preferredRefreshHz = 0,
            videoColorMode = "auto",
            remoteAudioEnabled = true,
            negotiatedColorPrimaries = "bt2020",
            negotiatedColorTransfer = "pq"
        )
        assertEquals("自动 120Hz · HDR10 · 声音开", formatDisplayAndAudioSummary(pqAuto, 120))
        assertEquals("自动 120Hz · HDR10", formatMoreSheetAdvancedSummary(pqAuto, 120))

        val pqExplicit10Bit = pqAuto.copy(preferredRefreshHz = 60, videoColorMode = "10bit_420")
        assertEquals("60Hz · 10-bit HDR10 · 声音开", formatDisplayAndAudioSummary(pqExplicit10Bit, 120))

        val sdrBt709 = pqAuto.copy(
            negotiatedColorPrimaries = "bt709",
            negotiatedColorTransfer = "bt709"
        )
        assertEquals("自动 120Hz · 自动画质 · 声音开", formatDisplayAndAudioSummary(sdrBt709, 120))

        assertEquals(
            "LAN · 2.4ms (p95 3.1) · 120 FPS · 18.5 Mbps",
            formatTelemetryHudReadout(
                pathLabel = "LAN",
                rttLabel = "2.4ms",
                p95Label = "p95 3.1",
                hudFpsLabel = "120 FPS",
                formattedBitrate = "18.5 Mbps",
                showThermalTag = false
            )
        )
    }
}
