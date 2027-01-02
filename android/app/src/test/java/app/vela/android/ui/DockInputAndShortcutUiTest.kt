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
    fun imeAccessoryBarKeysAdaptToHostOsUsingHonestMacAdaptiveModifiers() {
        val macKeys = buildImeAccessoryKeys("macos")
        assertEquals(
            listOf("Esc", "Tab", "Ctrl", "⌘", "←", "↑", "↓", "→", "⋯"),
            macKeys.map { it.label }
        )
        val macMeta = macKeys.first { it.id == "meta" } as ImeAccessoryKey.ModifierToggle
        assertEquals(MacModifiers.COMMAND, macMeta.modifierBit)
        val macCtrl = macKeys.first { it.id == "ctrl" } as ImeAccessoryKey.ModifierToggle
        assertEquals(MacModifiers.CONTROL, macCtrl.modifierBit)

        // Windows hosts use KeyTranslationMode::MacAdaptive where bare COMMAND remaps to Ctrl;
        // the 4th slot therefore exposes Alt (OPTION bit) rather than a dishonest "Win" chip.
        val winKeys = buildImeAccessoryKeys("windows")
        assertEquals(
            listOf("Esc", "Tab", "Ctrl", "Alt", "←", "↑", "↓", "→", "⋯"),
            winKeys.map { it.label }
        )
        assertFalse("Windows IME accessory bar must not display macOS ⌘", winKeys.any { it.label.contains("⌘") })
        assertFalse("Windows IME accessory bar must not expose dishonest bare Win", winKeys.any { it.label == "Win" })
        val winAlt = winKeys.first { it.id == "alt" } as ImeAccessoryKey.ModifierToggle
        assertEquals(MacModifiers.OPTION, winAlt.modifierBit)

        // Verify canonical wire keycodes for Esc, Tab, and arrow keys
        assertEquals(53, (winKeys.first { it.id == "esc" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(48, (winKeys.first { it.id == "tab" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(123, (winKeys.first { it.id == "left" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(126, (winKeys.first { it.id == "up" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(125, (winKeys.first { it.id == "down" } as ImeAccessoryKey.KeyTap).macKeycode)
        assertEquals(124, (winKeys.first { it.id == "right" } as ImeAccessoryKey.KeyTap).macKeycode)
    }

    @Test
    fun imeAccessoryBarLayoutFitsAllBaseKeysWithoutScrollingAt320To900DpAndPinsExpand() {
        for (width in listOf(320f, 360f, 390f, 393f, 412f, 600f, 900f)) {
            val spec = ImeAccessoryBarLayoutPolicy.resolve(width)
            assertEquals(40f, spec.barHeightDp, 0.01f)
            assertEquals(44f, spec.pinnedExpandWidthDp, 0.01f)
            assertFalse("All 8 base keys must fit without scrolling at ${width}dp", spec.requiresHorizontalScroll)
            val totalWidth = 4f * spec.textKeyWidthDp + 4f * spec.arrowKeyWidthDp +
                spec.dividerWidthDp + spec.pinnedExpandWidthDp
            assertEquals("Full-width zero-dead-gap bar at ${width}dp", width, totalWidth, 0.05f)
            assertTrue("Text keys have generous width at ${width}dp", spec.textKeyWidthDp >= 38f)
            assertTrue("Arrow keys have clean width at ${width}dp", spec.arrowKeyWidthDp >= 30f)
        }

        // Only ultra-narrow split-screen (< 320dp) enables horizontal scroll while keeping `⋯` pinned
        val ultraNarrow = ImeAccessoryBarLayoutPolicy.resolve(280f)
        assertTrue(ultraNarrow.requiresHorizontalScroll)
        assertEquals(44f, ultraNarrow.pinnedExpandWidthDp, 0.01f)
    }

    @Test
    fun shortcutEditorKeycapsAndComboFormattingPinExactlyToWindowsMacAdaptiveKeymapTable() {
        val macOpts = shortcutModifierOptionsForHostOs("macos")
        assertEquals(listOf("⌘", "⌃", "⌥", "⇧"), macOpts.map { it.first })
        assertEquals(
            listOf(MacModifiers.COMMAND, MacModifiers.CONTROL, MacModifiers.OPTION, MacModifiers.SHIFT),
            macOpts.map { it.second }
        )

        // Windows exposes only honest standalone modifiers (Ctrl / Alt / Shift); no bare Win -> COMMAND
        val winOpts = shortcutModifierOptionsForHostOs("Windows")
        assertEquals(listOf("Ctrl", "Alt", "Shift"), winOpts.map { it.first })
        assertEquals(
            listOf(MacModifiers.CONTROL, MacModifiers.OPTION, MacModifiers.SHIFT),
            winOpts.map { it.second }
        )
        assertFalse(winOpts.any { it.first == "Win" || it.second == MacModifiers.COMMAND })

        // Exact MacAdaptive translation table parity with windows/src/keymap.rs (L280-353):
        // 1. Special COMMAND chords
        assertEquals("Alt+F4", formatShortcutComboForHostOs(MacModifiers.COMMAND, 12, "windows")) // ⌘Q
        assertEquals("Alt+Tab", formatShortcutComboForHostOs(MacModifiers.COMMAND, 48, "windows")) // ⌘Tab
        assertEquals("Alt+Shift+Tab", formatShortcutComboForHostOs(MacModifiers.COMMAND or MacModifiers.SHIFT, 48, "windows")) // ⌘⇧Tab
        assertEquals("Win+S", formatShortcutComboForHostOs(MacModifiers.COMMAND, 49, "windows")) // ⌘Space -> Windows Search
        assertEquals("Home", formatShortcutComboForHostOs(MacModifiers.COMMAND, 123, "windows")) // ⌘←
        assertEquals("Shift+Home", formatShortcutComboForHostOs(MacModifiers.COMMAND or MacModifiers.SHIFT, 123, "windows")) // ⌘⇧←
        assertEquals("End", formatShortcutComboForHostOs(MacModifiers.COMMAND, 124, "windows")) // ⌘→
        assertEquals("Shift+End", formatShortcutComboForHostOs(MacModifiers.COMMAND or MacModifiers.SHIFT, 124, "windows")) // ⌘⇧→
        assertEquals("Ctrl+Home", formatShortcutComboForHostOs(MacModifiers.COMMAND, 126, "windows")) // ⌘↑
        assertEquals("Ctrl+Shift+Home", formatShortcutComboForHostOs(MacModifiers.COMMAND or MacModifiers.SHIFT, 126, "windows")) // ⌘⇧↑
        assertEquals("Ctrl+End", formatShortcutComboForHostOs(MacModifiers.COMMAND, 125, "windows")) // ⌘↓
        assertEquals("Ctrl+Shift+End", formatShortcutComboForHostOs(MacModifiers.COMMAND or MacModifiers.SHIFT, 125, "windows")) // ⌘⇧↓

        // 2. Standard COMMAND+<key> -> Ctrl+<key> (never dishonest "Win+C"!)
        assertEquals("Ctrl+C", formatShortcutComboForHostOs(MacModifiers.COMMAND, 8, "windows")) // ⌘C
        assertEquals("Ctrl+V", formatShortcutComboForHostOs(MacModifiers.COMMAND, 9, "windows")) // ⌘V
        assertEquals("Ctrl+S", formatShortcutComboForHostOs(MacModifiers.COMMAND, 1, "windows")) // ⌘S
        assertEquals("Ctrl+Z", formatShortcutComboForHostOs(MacModifiers.COMMAND, 6, "windows")) // ⌘Z
        assertEquals("Ctrl+Shift+P", formatShortcutComboForHostOs(MacModifiers.COMMAND or MacModifiers.SHIFT, 35, "windows")) // ⌘⇧P
        assertEquals("Ctrl+Alt+I", formatShortcutComboForHostOs(MacModifiers.COMMAND or MacModifiers.OPTION, 34, "windows")) // ⌘⌥I

        // 3. Explicit CONTROL / OPTION / SHIFT and CONTROL+COMMAND -> Ctrl+Win
        assertEquals("Ctrl+C", formatShortcutComboForHostOs(MacModifiers.CONTROL, 8, "windows")) // ⌃C
        assertEquals("Alt+←", formatShortcutComboForHostOs(MacModifiers.OPTION, 123, "windows")) // ⌥←
        assertEquals("Ctrl+Shift+P", formatShortcutComboForHostOs(MacModifiers.CONTROL or MacModifiers.SHIFT, 35, "windows"))
        assertEquals("Ctrl+Win+←", formatShortcutComboForHostOs(MacModifiers.CONTROL or MacModifiers.COMMAND, 123, "windows")) // ⌃⌘←

        // 4. macOS formatting unchanged
        assertEquals("⌘Space", formatShortcutComboForHostOs(MacModifiers.COMMAND, 49, "macos"))
        assertEquals("⌃C", formatShortcutComboForHostOs(MacModifiers.CONTROL, 8, "macos"))
        assertEquals("⌥←", formatShortcutComboForHostOs(MacModifiers.OPTION, 123, "macos"))

        // Key spec localization: Return -> Enter, Delete -> Backspace on Windows
        val returnSpec = MacKeyCatalog.findByLabel("Return")!!
        val deleteSpec = MacKeyCatalog.findByLabel("Delete")!!
        assertEquals("Return", formatKeySpecLabelForHostOs(returnSpec, "macos"))
        assertEquals("Enter", formatKeySpecLabelForHostOs(returnSpec, "windows"))
        assertEquals("Delete", formatKeySpecLabelForHostOs(deleteSpec, "macos"))
        assertEquals("Backspace", formatKeySpecLabelForHostOs(deleteSpec, "windows"))

        // Display label localizes auto-generated default labels accurately on Windows while preserving custom names
        val defaultCmdSpace = VelaShortcut("cmd_space", "⌘Space", 49, MacModifiers.COMMAND)
        val defaultCmdC = VelaShortcut("cmd_c", "⌘C", 8, MacModifiers.COMMAND)
        val defaultCtrlC = VelaShortcut("ctrl_c", "⌃C", 8, MacModifiers.CONTROL)
        val customShortcut = VelaShortcut("custom_lumen", "Lumen", 49, MacModifiers.COMMAND)
        assertEquals("Win+S", formatShortcutDisplayLabel(defaultCmdSpace, "windows"))
        assertEquals("Ctrl+C", formatShortcutDisplayLabel(defaultCmdC, "windows"))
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
