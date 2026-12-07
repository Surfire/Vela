package app.vela.android.input

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VelaShortcutsTest {

    @Test
    fun defaultShortcutsStartWithCmdSpaceForLumen() {
        val defaults = VelaShortcutCodec.defaultShortcuts()
        assertTrue(defaults.isNotEmpty())

        val first = defaults.first()
        assertEquals("⌘Space", first.label)
        assertEquals(49, first.macKeycode)
        assertEquals(0x08, first.modifiers)

        val expectedLabels = listOf("⌘Space", "Esc", "Tab", "⌃C", "⌘S", "⌘Z", "⌘C", "⌘V", "←", "↑", "↓", "→")
        assertEquals(expectedLabels, defaults.map { it.label })
    }

    @Test
    fun codecJsonRoundtripCustomLumenReorderAndDelete() {
        val lumen = VelaShortcut(
            id = "custom_lumen",
            label = "Lumen",
            macKeycode = 49,
            modifiers = MacModifiers.COMMAND
        )
        val escaped = VelaShortcut(
            id = "custom_quote",
            label = "Cmd \"/\" \\Test",
            macKeycode = 44,
            modifiers = MacModifiers.COMMAND or MacModifiers.SHIFT
        )

        // Add custom Lumen & special-character label
        val original = VelaShortcutCodec.defaultShortcuts() + lumen + escaped
        val encoded = VelaShortcutCodec.encode(original)
        val decoded = VelaShortcutCodec.decode(encoded)
        assertEquals(original, decoded)

        // Reorder: move Lumen to index 0
        val reordered = buildList {
            add(lumen)
            addAll(decoded.filterNot { it.id == lumen.id })
        }
        assertEquals(reordered, VelaShortcutCodec.decode(VelaShortcutCodec.encode(reordered)))

        // Delete: remove Esc and Tab
        val afterDelete = reordered.filterNot { it.id == "esc" || it.id == "tab" }
        val decodedAfterDelete = VelaShortcutCodec.decode(VelaShortcutCodec.encode(afterDelete))
        assertEquals(afterDelete, decodedAfterDelete)
        assertFalse(decodedAfterDelete.any { it.id == "esc" || it.id == "tab" })
    }

    @Test
    fun codecFallsBackToDefaultsOnEmptyOrCorruptInput() {
        val defaults = VelaShortcutCodec.defaultShortcuts()
        assertEquals(defaults, VelaShortcutCodec.decode(null))
        assertEquals(defaults, VelaShortcutCodec.decode(""))
        assertEquals(defaults, VelaShortcutCodec.decode("   \n\t "))
        assertEquals(defaults, VelaShortcutCodec.decode("[]"))
        assertEquals(defaults, VelaShortcutCodec.decode("{not-an-array}"))
        assertEquals(defaults, VelaShortcutCodec.decode("[{\"id\":\"broken\"}]"))
        assertEquals(defaults, VelaShortcutCodec.decode("[{\"id\":\"\",\"label\":\"A\",\"macKeycode\":0,\"modifiers\":0}]"))
        assertEquals(defaults, VelaShortcutCodec.decode("[{\"id\":\"bad\",\"label\":\"A\",\"macKeycode\":999,\"modifiers\":0}]"))
        assertEquals(defaults, VelaShortcutCodec.decode("not json at all"))
        assertEquals(defaults, VelaShortcutCodec.decode("[{\"id\":\"x\",\"label\":\"X\",\"macKeycode\":7,\"modifiers\":0}] trailing"))
    }

    @Test
    fun appAwarePresetsForTerminalIdeBrowserAndDeduplication() {
        val defaults = VelaShortcutCodec.defaultShortcuts()

        // Terminal: ⌃C is already in defaults, so deduplication returns ⌃D, ⌃L, ⌃R
        val terminalFromFlag = AppAwareShortcutPresets.forApp("com.custom.shell", isTerminal = true, existing = defaults)
        assertEquals(listOf("⌃D", "⌃L", "⌃R"), terminalFromFlag.map { it.label })
        assertEquals(listOf(2, 37, 15), terminalFromFlag.map { it.macKeycode })
        assertTrue(terminalFromFlag.all { it.modifiers == MacModifiers.CONTROL })

        // Terminal with empty existing list starts with ⌃C, ⌃D, ⌃L
        val terminalFresh = AppAwareShortcutPresets.forApp("com.apple.Terminal", isTerminal = false, existing = emptyList())
        assertEquals(listOf("⌃C", "⌃D", "⌃L"), terminalFresh.map { it.label })

        // IDEs: Antigravity, VSCode, Cursor/ToDesktop, JetBrains, Xcode -> ⌘P, ⌘⇧P, ⌘/
        val ideBundles = listOf(
            "com.google.antigravity",
            "com.microsoft.VSCode",
            "com.todesktop.230313mzl4w4u92",
            "com.jetbrains.intellij",
            "com.apple.dt.Xcode"
        )
        for (bundle in ideBundles) {
            val keys = AppAwareShortcutPresets.forApp(bundle, isTerminal = false, existing = defaults)
            assertEquals("IDE bundle $bundle", listOf("⌘P", "⌘⇧P", "⌘/"), keys.map { it.label })
            assertEquals(listOf(35, 35, 44), keys.map { it.macKeycode })
            assertEquals(
                listOf(MacModifiers.COMMAND, MacModifiers.COMMAND or MacModifiers.SHIFT, MacModifiers.COMMAND),
                keys.map { it.modifiers }
            )
        }

        // Browsers: Edge, Chrome, Safari, Arc, Firefox -> ⌘L, ⌘T, ⌘W
        val browserBundles = listOf(
            "com.microsoft.edgemac",
            "com.google.Chrome",
            "com.apple.Safari",
            "company.thebrowser.Browser",
            "org.mozilla.firefox"
        )
        for (bundle in browserBundles) {
            val keys = AppAwareShortcutPresets.forApp(bundle, isTerminal = false, existing = defaults)
            assertEquals("Browser bundle $bundle", listOf("⌘L", "⌘T", "⌘W"), keys.map { it.label })
            assertEquals(listOf(37, 17, 13), keys.map { it.macKeycode })
            assertTrue(keys.all { it.modifiers == MacModifiers.COMMAND })
        }

        // Deduplication matches by (macKeycode, modifiers) even when user gave a custom label
        val userWithCustomQuickOpen = defaults + VelaShortcut(
            id = "user_quick_open",
            label = "Quick Open",
            macKeycode = 35,
            modifiers = MacModifiers.COMMAND
        )
        val ideDeduped = AppAwareShortcutPresets.forApp(
            "com.google.antigravity",
            isTerminal = false,
            existing = userWithCustomQuickOpen
        )
        assertEquals(listOf("⌘⇧P", "⌘/"), ideDeduped.map { it.label })

        // Unknown non-terminal app returns empty
        assertTrue(AppAwareShortcutPresets.forApp("com.apple.Notes", isTerminal = false, existing = defaults).isEmpty())
    }

    @Test
    fun macKeyCatalogInvariants() {
        assertEquals(49, MacKeyCatalog.findByLabel("Space")?.macKeycode)
        assertEquals(0, MacKeyCatalog.findByLabel("A")?.macKeycode)
        assertEquals(8, MacKeyCatalog.findByLabel("C")?.macKeycode)
        assertEquals(9, MacKeyCatalog.findByLabel("V")?.macKeycode)
        assertEquals(36, MacKeyCatalog.findByLabel("Return")?.macKeycode)
        assertEquals(53, MacKeyCatalog.findByLabel("Esc")?.macKeycode)
        assertEquals(48, MacKeyCatalog.findByLabel("Tab")?.macKeycode)
        assertEquals(51, MacKeyCatalog.findByLabel("Delete")?.macKeycode)
        assertEquals(123, MacKeyCatalog.findByLabel("←")?.macKeycode)
        assertEquals(124, MacKeyCatalog.findByLabel("→")?.macKeycode)
        assertEquals(125, MacKeyCatalog.findByLabel("↓")?.macKeycode)
        assertEquals(126, MacKeyCatalog.findByLabel("↑")?.macKeycode)

        // Punctuation invariants
        assertEquals(44, MacKeyCatalog.findByLabel("/")?.macKeycode)
        assertEquals(47, MacKeyCatalog.findByLabel(".")?.macKeycode)
        assertEquals(43, MacKeyCatalog.findByLabel(",")?.macKeycode)
        assertEquals(33, MacKeyCatalog.findByLabel("[")?.macKeycode)
        assertEquals(30, MacKeyCatalog.findByLabel("]")?.macKeycode)
        assertEquals(27, MacKeyCatalog.findByLabel("-")?.macKeycode)
        assertEquals(24, MacKeyCatalog.findByLabel("=")?.macKeycode)
        assertEquals(50, MacKeyCatalog.findByLabel("`")?.macKeycode)

        // Completeness: 9 special + 26 letters + 10 numbers + 12 function + 8 punctuation = 65 unique specs
        assertEquals(26, MacKeyCatalog.letterKeys.size)
        assertEquals(10, MacKeyCatalog.numberKeys.size)
        assertEquals(12, MacKeyCatalog.functionKeys.size)
        assertEquals(8, MacKeyCatalog.punctuationKeys.size)
        assertEquals(MacKeyCatalog.all.size, MacKeyCatalog.all.map { it.label }.toSet().size)
        assertEquals(MacKeyCatalog.all.size, MacKeyCatalog.all.map { it.macKeycode }.toSet().size)

        for (c in 'A'..'Z') {
            assertNotNull("Missing letter $c", MacKeyCatalog.findByLabel(c.toString()))
        }
        for (d in '0'..'9') {
            assertNotNull("Missing digit $d", MacKeyCatalog.findByLabel(d.toString()))
        }
        for (f in 1..12) {
            assertNotNull("Missing F$f", MacKeyCatalog.findByLabel("F$f"))
        }

        // Auto-label formatting
        assertEquals("⌘Space", MacKeyCatalog.defaultLabel(MacModifiers.COMMAND, 49))
        assertEquals("⌘⇧P", MacKeyCatalog.defaultLabel(MacModifiers.COMMAND or MacModifiers.SHIFT, 35))
        assertEquals("⌃C", MacKeyCatalog.defaultLabel(MacModifiers.CONTROL, 8))
    }
}
