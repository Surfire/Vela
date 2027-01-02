package app.vela.android.ui

import app.vela.android.session.HostSlotStatus
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QuickSwitcherAndLockOverlayPolicyTest {

    @Test
    fun groupsQuickSwitcherItemsByComputerWithCleanCaptions() {
        val items = listOf(
            QuickSwitcherItem.DisplayItem(
                hostId = "mac-1",
                displayId = "virtual",
                displayName = "虚拟副屏",
                isActive = true,
                isVirtual = true,
                width = 1280,
                height = 2560,
                hostName = "MacBook Pro",
                hostOs = "macos",
                hostStatus = HostSlotStatus.ACTIVE,
                showHostPrefix = true
            ),
            QuickSwitcherItem.DisplayItem(
                hostId = "mac-1",
                displayId = "primary",
                displayName = "Built-in Retina",
                isActive = false,
                isVirtual = false,
                isPrimary = true,
                width = 3024,
                height = 1964,
                hostName = "MacBook Pro",
                hostOs = "macos",
                hostStatus = HostSlotStatus.ACTIVE,
                showHostPrefix = true
            ),
            QuickSwitcherItem.HostItem(
                hostId = "win-1",
                hostName = "Studio PC",
                hostOs = "windows",
                status = HostSlotStatus.WARM_STANDBY,
                isActive = false
            )
        )

        val groups = groupQuickSwitcherItemsByComputer(items)
        assertEquals(2, groups.size)
        assertEquals("mac-1", groups[0].hostId)
        assertEquals("MacBook Pro", groups[0].hostName)
        assertEquals("Mac", groups[0].osShortTag)
        assertEquals("当前连接", groups[0].statusLabel)
        assertTrue(groups[0].isActiveHost)
        assertEquals(2, groups[0].items.size)

        assertEquals("win-1", groups[1].hostId)
        assertEquals("Studio PC", groups[1].hostName)
        assertEquals("Win", groups[1].osShortTag)
        assertEquals("待机 · 秒切", groups[1].statusLabel)
        assertFalse(groups[1].isActiveHost)

        val (displayTitle, displayRes) = formatTapSwitcherCardCaption(items[0])
        assertEquals("虚拟副屏", displayTitle)
        assertEquals("1280×2560", displayRes)

        val (hostTitle, hostRes) = formatTapSwitcherCardCaption(items[2])
        assertEquals("Studio PC", hostTitle)
        assertNull(hostRes)
    }

    @Test
    fun lockUnlockOverlayCopyGeneralizesHostOsWithoutHardcodedMacOnWindows() {
        val winCopy = resolveLockUnlockOverlayCopy(
            hostOs = "windows",
            hostName = "Workstation",
            isLocked = true,
            isPreLogon = false,
            screenSharingAvailable = false,
            isQuicMode = true
        )
        val allWinStrings = listOf(
            winCopy.osDisplayLabel,
            winCopy.liveImageDescription,
            winCopy.loadingLiveHint,
            winCopy.liveStatusLocked,
            winCopy.liveStatusUnlocked,
            winCopy.cardTitle,
            winCopy.cardSubtitle,
            winCopy.usernameLabel,
            winCopy.passwordLabel,
            winCopy.primaryUnlockButtonLabel
        )
        allWinStrings.forEach { text ->
            assertFalse("Windows lock copy must never contain hardcoded 'Mac': $text", text.contains("Mac", ignoreCase = true))
        }
        assertEquals("Windows 用户名", winCopy.usernameLabel)
        assertEquals("Windows 密码 / PIN", winCopy.passwordLabel)
        assertEquals("解锁 Windows", winCopy.primaryUnlockButtonLabel)

        val genericCopy = resolveLockUnlockOverlayCopy(
            hostOs = "",
            hostName = "Office PC",
            isLocked = true,
            isPreLogon = true,
            screenSharingAvailable = true,
            isQuicMode = false
        )
        assertFalse(genericCopy.usernameLabel.contains("Mac"))
        assertFalse(genericCopy.primaryUnlockButtonLabel.contains("Mac"))
        assertEquals("Office PC 登录界面", genericCopy.cardTitle)

        val macCopy = resolveLockUnlockOverlayCopy(
            hostOs = "macos",
            hostName = "MacBook Pro",
            isLocked = true,
            isPreLogon = false,
            screenSharingAvailable = true,
            isQuicMode = true
        )
        assertEquals("Mac 用户名", macCopy.usernameLabel)
        assertEquals("解锁 Mac", macCopy.primaryUnlockButtonLabel)
    }

    @Test
    fun editorialLightAndDarkPalettesMatchCanonicalDesignTokens() {
        val light = VelaEditorialPalettes.resolve(darkTheme = false)
        assertFalse(light.isDark)
        assertEquals(0xFFFAF8F5.toInt(), light.canvas.value.shr(32).toInt())
        assertEquals(0xFFFFFFFF.toInt(), light.card.value.shr(32).toInt())
        assertEquals(0xFF1C1917.toInt(), light.inkPrimary.value.shr(32).toInt())
        assertEquals(0xFF0C7C94.toInt(), light.ctaBg.value.shr(32).toInt())
        assertEquals(0xFFFFFFFF.toInt(), light.ctaInk.value.shr(32).toInt())

        val dark = VelaEditorialPalettes.resolve(darkTheme = true)
        assertTrue(dark.isDark)
        assertEquals(0xFF1C1C1F.toInt(), dark.canvas.value.shr(32).toInt())
        assertEquals(0xFF232327.toInt(), dark.card.value.shr(32).toInt())
        assertEquals(0xFFF4F4F6.toInt(), dark.inkPrimary.value.shr(32).toInt())
        assertEquals(0xFF149EB8.toInt(), dark.ctaBg.value.shr(32).toInt())
        assertEquals(0xFF04161B.toInt(), dark.ctaInk.value.shr(32).toInt())
    }
}
