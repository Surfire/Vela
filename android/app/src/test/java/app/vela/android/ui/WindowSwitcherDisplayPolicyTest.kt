package app.vela.android.ui

import app.vela.android.MacWindowItem
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class WindowSwitcherDisplayPolicyTest {

    @Test
    fun distinguishesVirtualAndPhysicalDisplaysForWindowSwitcherPolicy() {
        assertTrue(WindowSwitcherDisplayPolicy.isVirtualDisplayActive("virtual", hostSupportsDisplaySwitch = true))
        assertTrue(WindowSwitcherDisplayPolicy.isVirtualDisplayActive("VIRTUAL", hostSupportsDisplaySwitch = true))
        assertTrue(WindowSwitcherDisplayPolicy.isVirtualDisplayActive("", hostSupportsDisplaySwitch = true))
        assertTrue(WindowSwitcherDisplayPolicy.isVirtualDisplayActive("primary", hostSupportsDisplaySwitch = false))

        assertFalse(WindowSwitcherDisplayPolicy.isVirtualDisplayActive("primary", hostSupportsDisplaySwitch = true))
        assertFalse(WindowSwitcherDisplayPolicy.isVirtualDisplayActive("physical:1", hostSupportsDisplaySwitch = true))
    }

    @Test
    fun emptyVirtualDesktopPromptOnlyShowsOnVirtualDisplay() {
        val unpulledWindows = listOf(
            MacWindowItem(
                windowId = 10,
                appName = "Code",
                bundleId = "com.microsoft.VSCode",
                title = "Vela",
                displayIndex = 1,
                onVirtual = false
            )
        )
        assertTrue(
            WindowSwitcherDisplayPolicy.shouldShowEmptyVirtualDesktopPrompt(
                isVirtualDisplay = true,
                isConnected = true,
                windowsList = unpulledWindows,
                dockExpanded = true,
                showShortcutStrip = false,
                imeVisible = false,
                virtualGamepadVisible = false
            )
        )
        assertFalse(
            WindowSwitcherDisplayPolicy.shouldShowEmptyVirtualDesktopPrompt(
                isVirtualDisplay = false,
                isConnected = true,
                windowsList = unpulledWindows,
                dockExpanded = true,
                showShortcutStrip = false,
                imeVisible = false,
                virtualGamepadVisible = false
            )
        )
        assertFalse(
            WindowSwitcherDisplayPolicy.shouldShowEmptyVirtualDesktopPrompt(
                isVirtualDisplay = true,
                isConnected = true,
                windowsList = listOf(unpulledWindows.first().copy(onVirtual = true)),
                dockExpanded = true,
                showShortcutStrip = false,
                imeVisible = false,
                virtualGamepadVisible = false
            )
        )
    }

    @Test
    fun displayCopyAdaptsToVirtualVsPhysicalActiveDisplay() {
        val virtualCopy = WindowSwitcherDisplayPolicy.copyForDisplay(isVirtualDisplay = true)
        assertEquals("手机副屏", virtualCopy.activeScreenFilterLabel)
        assertEquals("副屏", virtualCopy.activeScreenBadgeLabel)
        assertEquals("点击拉入副屏", virtualCopy.pullActionDescription)

        val physicalCopy = WindowSwitcherDisplayPolicy.copyForDisplay(isVirtualDisplay = false)
        assertEquals("当前屏幕", physicalCopy.activeScreenFilterLabel)
        assertEquals("当前屏", physicalCopy.activeScreenBadgeLabel)
        assertEquals("点击拉入当前屏", physicalCopy.pullActionDescription)
        assertEquals("已将拉取窗口全部归位", physicalCopy.returnAllToast)
        assertEquals("移到此屏", physicalCopy.pullButtonLabel)
        assertEquals("正在归位窗口…", physicalCopy.returnAllInProgressToast)
    }

    @Test
    fun decouplesWindowFocusFromExplicitPullToCurrentScreen() {
        assertEquals(WindowCardTapBehavior.FOCUS_WINDOW, WindowSwitcherDisplayPolicy.cardTapBehavior(windowOnCurrentDisplay = true))
        assertEquals(WindowCardTapBehavior.FOCUS_WINDOW, WindowSwitcherDisplayPolicy.cardTapBehavior(windowOnCurrentDisplay = false))
        assertFalse(WindowSwitcherDisplayPolicy.shouldShowPullToCurrentScreenPill(windowOnCurrentDisplay = true))
        assertTrue(WindowSwitcherDisplayPolicy.shouldShowPullToCurrentScreenPill(windowOnCurrentDisplay = false))
    }
}
