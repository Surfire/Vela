package app.vela.android.ui

import app.vela.android.input.GesturePreset
import app.vela.android.input.MacKeyCatalog
import app.vela.android.input.MacModifiers
import app.vela.android.input.TouchpadTuningConfig
import app.vela.android.input.VelaShortcut
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DockInputAndShortcutUiTest {

    @Test
    fun imeAccessoryBarKeysAdaptToHostOsAndExposeCoreTerminalNavigationKeys() {
        val macKeys = buildImeAccessoryKeys("macos")
        assertEquals(
            listOf("Esc", "Tab", "Ctrl", "⌘", "←", "↑", "↓", "→", "⋯"),
            macKeys.map { it.label }
        )
        val macMeta = macKeys.first { it.id == "meta" } as ImeAccessoryKey.ModifierToggle
        assertEquals(MacModifiers.COMMAND, macMeta.modifierBit)
        val macCtrl = macKeys.first { it.id == "ctrl" } as ImeAccessoryKey.ModifierToggle
        assertEquals(MacModifiers.CONTROL, macCtrl.modifierBit)

        val winKeys = buildImeAccessoryKeys("windows")
        assertEquals(
            listOf("Esc", "Tab", "Ctrl", "Win", "←", "↑", "↓", "→", "⋯"),
            winKeys.map { it.label }
        )
        assertFalse("Windows IME accessory bar must not display macOS ⌘", winKeys.any { it.label.contains("⌘") })
        val winMeta = winKeys.first { it.id == "meta" } as ImeAccessoryKey.ModifierToggle
        assertEquals(MacModifiers.COMMAND, winMeta.modifierBit)

        // Verify canonical wire keycodes for Esc, Tab, and arrow keys
        assertEquals(53, (winKeys.first { it.id == "esc" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(48, (winKeys.first { it.id == "tab" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(123, (winKeys.first { it.id == "left" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(126, (winKeys.first { it.id == "up" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(125, (winKeys.first { it.id == "down" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(124, (winKeys.first { it.id == "right" } as ImeAccessoryKey.KeyTap).macKeycode)
    }

    @Test
    fun shortcutEditorKeycapsAndComboFormattingAdaptToWindowsVsMacOs() {
        val macOpts = shortcutModifierOptionsForHostOs("macos")
        assertEquals(listOf("⌘", "⌃", "⌥", "⇧"), macOpts.map { it.first })
        assertEquals(
            listOf(MacModifiers.COMMAND, MacModifiers.CONTROL, MacModifiers.OPTION, MacModifiers.SHIFT),
            macOpts.map { it.second }
        )

        val winOpts = shortcutModifierOptionsForHostOs("Windows")
        assertEquals(listOf("Win", "Ctrl", "Alt", "Shift"), winOpts.map { it.first })
        assertEquals(
            listOf(MacModifiers.COMMAND, MacModifiers.CONTROL, MacModifiers.OPTION, MacModifiers.SHIFT),
            winOpts.map { it.second }
        )

        // Combo formatting: macOS glyphs vs Windows keycap names
        assertEquals("⌘Space", formatShortcutComboForHostOs(MacModifiers.COMMAND, 49, "macos"))
        assertEquals("Win+Space", formatShortcutComboForHostOs(MacModifiers.COMMAND, 49, "windows"))
        assertEquals("⌃C", formatShortcutComboForHostOs(MacModifiers.CONTROL, 8, "macos"))
        assertEquals("Ctrl+C", formatShortcutComboForHostOs(MacModifiers.CONTROL, 8, "windows"))
        assertEquals("⌥←", formatShortcutComboForHostOs(MacModifiers.OPTION, 123, "macos"))
        assertEquals("Alt+←", formatShortcutComboForHostOs(MacModifiers.OPTION, 123, "windows"))
        assertEquals(
            "Ctrl+Shift+P",
            formatShortcutComboForHostOs(MacModifiers.CONTROL or MacModifiers.SHIFT, 35, "windows")
        )

        // Key spec localization: Return -> Enter, Delete -> Backspace on Windows
        val returnSpec = MacKeyCatalog.findByLabel("Return")!!
        val deleteSpec = MacKeyCatalog.findByLabel("Delete")!!
        assertEquals("Return", formatKeySpecLabelForHostOs(returnSpec, "macos"))
        assertEquals("Enter", formatKeySpecLabelForHostOs(returnSpec, "windows"))
        assertEquals("Delete", formatKeySpecLabelForHostOs(deleteSpec, "macos"))
        assertEquals("Backspace", formatKeySpecLabelForHostOs(deleteSpec, "windows"))

        // Display label localizes auto-generated default labels on Windows while preserving custom names
        val defaultCtrlC = VelaShortcut("ctrl_c", "⌃C", 8, MacModifiers.CONTROL)
        val customShortcut = VelaShortcut("custom_lumen", "Lumen", 49, MacModifiers.COMMAND)
        assertEquals("⌃C", formatShortcutDisplayLabel(defaultCtrlC, "macos"))
        assertEquals("Ctrl+C", formatShortcutDisplayLabel(defaultCtrlC, "windows"))
        assertEquals("Lumen", formatShortcutDisplayLabel(customShortcut, "windows"))
    }

    @Test
    fun gestureCheatSheetMatchesCollapsedHandleEdgeTruthAndExcludesDuplicateFpsSummary() {
        val oneHandedConfig = TouchpadTuningConfig(preset = GesturePreset.ONE_HANDED_CAPSULE)

        // Horizontal edges (BOTTOM / TOP): inward swipe cleanly describes Quick Switcher (not Mission Control fork)
        val bottomSheet = buildGestureCheatSheetItems(oneHandedConfig, hostOs = "macos", collapsedHandleEdge = DockHandleEdge.BOTTOM)
        assertTrue(bottomSheet.any { it.gesture.contains("底部") && it.gesture.contains("向内滑") && it.action.contains("快速切换") })
        assertFalse(bottomSheet.any { it.action.contains("Mission Control") || it.action.contains("任务视图") })
        assertTrue(bottomSheet.any { it.gesture.contains("键盘") && it.action.contains("暂停") })

        // Vertical side edges (LEFT / RIGHT): NEVER claim inward swipe works on side-docked handles!
        for (sideEdge in listOf(DockHandleEdge.LEFT, DockHandleEdge.RIGHT)) {
            val sideSheet = buildGestureCheatSheetItems(oneHandedConfig, hostOs = "windows", collapsedHandleEdge = sideEdge)
            assertFalse(
                "Side edge $sideEdge must NEVER claim inward swipe works on side handle",
                sideSheet.any { it.gesture.contains("向内") }
            )
            assertTrue(sideSheet.any { it.gesture.contains("上下扫") && it.action.contains("Space") })
            assertTrue(sideSheet.any { it.gesture.contains("展开底栏上滑") && it.action.contains("快速切换") })
        }

        // Duplicate Relative Mouse (FPS) is removed from GestureSettingsSheet summary
        val summary = formatGestureTuningSummary(oneHandedConfig, relativeMouseForced = true)
        assertFalse("FPS toggle must not appear in GestureSettingsSheet summary", summary.contains("相对鼠标"))
        assertFalse("FPS toggle must not appear in GestureSettingsSheet summary", summary.contains("FPS"))
    }
}
