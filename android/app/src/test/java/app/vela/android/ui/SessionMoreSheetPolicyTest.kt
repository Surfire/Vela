package app.vela.android.ui

import app.vela.android.session.HostSlotStatus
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
    }
}
