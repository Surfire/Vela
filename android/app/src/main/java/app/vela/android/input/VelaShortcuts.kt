package app.vela.android.input

import android.content.Context

/**
 * macOS CGEventFlags bitmask matching Vela protocol (`InputEvent::Key.modifiers`).
 */
object MacModifiers {
    const val SHIFT: Int = 0x01
    const val CONTROL: Int = 0x02
    const val OPTION: Int = 0x04
    const val COMMAND: Int = 0x08

    fun formatPrefix(modifiers: Int): String = buildString {
        if ((modifiers and COMMAND) != 0) append("⌘")
        if ((modifiers and CONTROL) != 0) append("⌃")
        if ((modifiers and OPTION) != 0) append("⌥")
        if ((modifiers and SHIFT) != 0) append("⇧")
    }
}

data class VelaShortcut(
    val id: String,
    val label: String,
    val macKeycode: Int,
    val modifiers: Int
)

data class MacKeySpec(
    val label: String,
    val macKeycode: Int
)

/**
 * Standard US ANSI macOS virtual keycodes (`Carbon/HIToolbox/Events.h`).
 */
object MacKeyCatalog {
    val specialKeys: List<MacKeySpec> = listOf(
        MacKeySpec("Space", 49),
        MacKeySpec("Return", 36),
        MacKeySpec("Tab", 48),
        MacKeySpec("Esc", 53),
        MacKeySpec("Delete", 51),
        MacKeySpec("←", 123),
        MacKeySpec("→", 124),
        MacKeySpec("↓", 125),
        MacKeySpec("↑", 126)
    )

    val letterKeys: List<MacKeySpec> = listOf(
        MacKeySpec("A", 0),
        MacKeySpec("B", 11),
        MacKeySpec("C", 8),
        MacKeySpec("D", 2),
        MacKeySpec("E", 14),
        MacKeySpec("F", 3),
        MacKeySpec("G", 5),
        MacKeySpec("H", 4),
        MacKeySpec("I", 34),
        MacKeySpec("J", 38),
        MacKeySpec("K", 40),
        MacKeySpec("L", 37),
        MacKeySpec("M", 46),
        MacKeySpec("N", 45),
        MacKeySpec("O", 31),
        MacKeySpec("P", 35),
        MacKeySpec("Q", 12),
        MacKeySpec("R", 15),
        MacKeySpec("S", 1),
        MacKeySpec("T", 17),
        MacKeySpec("U", 32),
        MacKeySpec("V", 9),
        MacKeySpec("W", 13),
        MacKeySpec("X", 7),
        MacKeySpec("Y", 16),
        MacKeySpec("Z", 6)
    )

    val numberKeys: List<MacKeySpec> = listOf(
        MacKeySpec("0", 29),
        MacKeySpec("1", 18),
        MacKeySpec("2", 19),
        MacKeySpec("3", 20),
        MacKeySpec("4", 21),
        MacKeySpec("5", 23),
        MacKeySpec("6", 22),
        MacKeySpec("7", 26),
        MacKeySpec("8", 28),
        MacKeySpec("9", 25)
    )

    val functionKeys: List<MacKeySpec> = listOf(
        MacKeySpec("F1", 122),
        MacKeySpec("F2", 120),
        MacKeySpec("F3", 99),
        MacKeySpec("F4", 118),
        MacKeySpec("F5", 96),
        MacKeySpec("F6", 97),
        MacKeySpec("F7", 98),
        MacKeySpec("F8", 100),
        MacKeySpec("F9", 101),
        MacKeySpec("F10", 109),
        MacKeySpec("F11", 103),
        MacKeySpec("F12", 111)
    )

    val punctuationKeys: List<MacKeySpec> = listOf(
        MacKeySpec("/", 44),
        MacKeySpec(".", 47),
        MacKeySpec(",", 43),
        MacKeySpec("[", 33),
        MacKeySpec("]", 30),
        MacKeySpec("-", 27),
        MacKeySpec("=", 24),
        MacKeySpec("`", 50)
    )

    val all: List<MacKeySpec> =
        specialKeys + letterKeys + numberKeys + functionKeys + punctuationKeys

    private val byLabel: Map<String, MacKeySpec> = all.associateBy { it.label }
    private val byKeycode: Map<Int, MacKeySpec> = all.associateBy { it.macKeycode }

    fun findByLabel(label: String): MacKeySpec? = byLabel[label]

    fun findByKeycode(macKeycode: Int): MacKeySpec? = byKeycode[macKeycode]

    fun defaultLabel(modifiers: Int, macKeycode: Int): String {
        val keyName = findByKeycode(macKeycode)?.label ?: "#$macKeycode"
        return MacModifiers.formatPrefix(modifiers) + keyName
    }
}

/**
 * Pure Kotlin JSON serializer/deserializer for user shortcuts (zero Android dependency
 * so JVM unit tests run directly without Robolectric or android.jar stubs).
 */
object VelaShortcutCodec {
    fun defaultShortcuts(): List<VelaShortcut> = listOf(
        VelaShortcut("cmd_space", "⌘Space", 49, MacModifiers.COMMAND),
        VelaShortcut("esc", "Esc", 53, 0),
        VelaShortcut("tab", "Tab", 48, 0),
        VelaShortcut("ctrl_c", "⌃C", 8, MacModifiers.CONTROL),
        VelaShortcut("cmd_s", "⌘S", 1, MacModifiers.COMMAND),
        VelaShortcut("cmd_z", "⌘Z", 6, MacModifiers.COMMAND),
        VelaShortcut("cmd_c", "⌘C", 8, MacModifiers.COMMAND),
        VelaShortcut("cmd_v", "⌘V", 9, MacModifiers.COMMAND),
        VelaShortcut("left", "←", 123, 0),
        VelaShortcut("up", "↑", 126, 0),
        VelaShortcut("down", "↓", 125, 0),
        VelaShortcut("right", "→", 124, 0)
    )

    fun encode(shortcuts: List<VelaShortcut>): String = buildString {
        append('[')
        shortcuts.forEachIndexed { idx, s ->
            if (idx > 0) append(',')
            append("{\"id\":\"")
            appendEscaped(s.id)
            append("\",\"label\":\"")
            appendEscaped(s.label)
            append("\",\"macKeycode\":")
            append(s.macKeycode)
            append(",\"modifiers\":")
            append(s.modifiers)
            append('}')
        }
        append(']')
    }

    fun decode(json: String?): List<VelaShortcut> {
        if (json.isNullOrBlank()) return defaultShortcuts()
        return try {
            val parsed = JsonArrayParser(json).parseShortcutList()
            if (parsed.isEmpty()) defaultShortcuts() else parsed
        } catch (_: Throwable) {
            defaultShortcuts()
        }
    }

    private fun StringBuilder.appendEscaped(value: String) {
        for (ch in value) {
            when (ch) {
                '\\' -> append("\\\\")
                '"' -> append("\\\"")
                '\n' -> append("\\n")
                '\r' -> append("\\r")
                '\t' -> append("\\t")
                '\b' -> append("\\b")
                '\u000C' -> append("\\f")
                else -> {
                    if (ch.code < 0x20) {
                        append("\\u")
                        append(ch.code.toString(16).padStart(4, '0'))
                    } else {
                        append(ch)
                    }
                }
            }
        }
    }

    private class JsonArrayParser(private val src: String) {
        private var pos = 0

        fun parseShortcutList(): List<VelaShortcut> {
            skipWhitespace()
            expect('[')
            skipWhitespace()
            val out = mutableListOf<VelaShortcut>()
            if (peek() == ']') {
                pos++
                skipWhitespace()
                ensureEnd()
                return out
            }
            while (true) {
                skipWhitespace()
                out.add(parseShortcutObject())
                skipWhitespace()
                when (peek()) {
                    ',' -> pos++
                    ']' -> {
                        pos++
                        break
                    }
                    else -> error("Expected ',' or ']' at $pos")
                }
            }
            skipWhitespace()
            ensureEnd()
            return out
        }

        private fun parseShortcutObject(): VelaShortcut {
            expect('{')
            skipWhitespace()
            var id: String? = null
            var label: String? = null
            var macKeycode: Int? = null
            var modifiers: Int? = null

            if (peek() == '}') error("Empty shortcut object at $pos")
            while (true) {
                skipWhitespace()
                val key = parseString()
                skipWhitespace()
                expect(':')
                skipWhitespace()
                when (key) {
                    "id" -> id = parseString()
                    "label" -> label = parseString()
                    "macKeycode" -> macKeycode = parseInt()
                    "modifiers" -> modifiers = parseInt()
                    else -> skipValue()
                }
                skipWhitespace()
                when (peek()) {
                    ',' -> pos++
                    '}' -> {
                        pos++
                        break
                    }
                    else -> error("Expected ',' or '}' at $pos")
                }
            }

            val resolvedId = id?.takeIf { it.isNotBlank() } ?: error("Missing id")
            val resolvedLabel = label?.takeIf { it.isNotBlank() } ?: error("Missing label")
            val resolvedKeycode = macKeycode?.takeIf { it in 0..255 } ?: error("Invalid macKeycode")
            val resolvedModifiers = modifiers?.takeIf { it >= 0 } ?: error("Invalid modifiers")
            return VelaShortcut(
                id = resolvedId,
                label = resolvedLabel,
                macKeycode = resolvedKeycode,
                modifiers = resolvedModifiers
            )
        }

        private fun parseString(): String {
            expect('"')
            val sb = StringBuilder()
            while (pos < src.length) {
                val ch = src[pos++]
                when (ch) {
                    '"' -> return sb.toString()
                    '\\' -> {
                        if (pos >= src.length) error("Unterminated escape")
                        when (val esc = src[pos++]) {
                            '"' -> sb.append('"')
                            '\\' -> sb.append('\\')
                            '/' -> sb.append('/')
                            'b' -> sb.append('\b')
                            'f' -> sb.append('\u000C')
                            'n' -> sb.append('\n')
                            'r' -> sb.append('\r')
                            't' -> sb.append('\t')
                            'u' -> {
                                if (pos + 4 > src.length) error("Invalid unicode escape")
                                val hex = src.substring(pos, pos + 4)
                                sb.append(hex.toInt(16).toChar())
                                pos += 4
                            }
                            else -> error("Unknown escape \\$esc")
                        }
                    }
                    else -> sb.append(ch)
                }
            }
            error("Unterminated string")
        }

        private fun parseInt(): Int {
            val start = pos
            if (pos < src.length && src[pos] == '-') pos++
            if (pos >= src.length || !src[pos].isDigit()) error("Expected integer at $pos")
            while (pos < src.length && src[pos].isDigit()) pos++
            return src.substring(start, pos).toInt()
        }

        private fun skipValue() {
            skipWhitespace()
            when (peek()) {
                '"' -> parseString()
                '{' -> {
                    pos++
                    skipWhitespace()
                    if (peek() == '}') {
                        pos++
                        return
                    }
                    while (true) {
                        skipWhitespace()
                        parseString()
                        skipWhitespace()
                        expect(':')
                        skipValue()
                        skipWhitespace()
                        when (peek()) {
                            ',' -> pos++
                            '}' -> {
                                pos++
                                return
                            }
                            else -> error("Invalid object at $pos")
                        }
                    }
                }
                '[' -> {
                    pos++
                    skipWhitespace()
                    if (peek() == ']') {
                        pos++
                        return
                    }
                    while (true) {
                        skipValue()
                        skipWhitespace()
                        when (peek()) {
                            ',' -> pos++
                            ']' -> {
                                pos++
                                return
                            }
                            else -> error("Invalid array at $pos")
                        }
                    }
                }
                't' -> expectLiteral("true")
                'f' -> expectLiteral("false")
                'n' -> expectLiteral("null")
                else -> {
                    if (pos < src.length && (src[pos] == '-' || src[pos].isDigit())) {
                        while (pos < src.length && src[pos] in "0123456789.-+eE") pos++
                    } else {
                        error("Unexpected token at $pos")
                    }
                }
            }
        }

        private fun expectLiteral(lit: String) {
            if (!src.startsWith(lit, pos)) error("Expected $lit at $pos")
            pos += lit.length
        }

        private fun expect(ch: Char) {
            if (pos >= src.length || src[pos] != ch) error("Expected '$ch' at $pos")
            pos++
        }

        private fun peek(): Char = if (pos < src.length) src[pos] else '\u0000'

        private fun skipWhitespace() {
            while (pos < src.length && src[pos] <= ' ') pos++
        }

        private fun ensureEnd() {
            if (pos != src.length) error("Trailing characters at $pos")
        }
    }
}

/**
 * SharedPreferences persistence for user-customized macOS shortcuts.
 */
object VelaShortcutPrefs {
    private const val PREFS_NAME = "vela_shortcuts"
    private const val KEY_SHORTCUTS_JSON = "shortcuts_json"

    fun load(context: Context): List<VelaShortcut> {
        val raw = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getString(KEY_SHORTCUTS_JSON, null)
        return VelaShortcutCodec.decode(raw)
    }

    fun save(context: Context, shortcuts: List<VelaShortcut>) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_SHORTCUTS_JSON, VelaShortcutCodec.encode(shortcuts))
            .apply()
    }

    fun reset(context: Context): List<VelaShortcut> {
        val defaults = VelaShortcutCodec.defaultShortcuts()
        save(context, defaults)
        return defaults
    }
}

/**
 * App-Aware context-smart shortcuts pushed to the front of the ⌘ strip
 * whenever the host reports `ActiveAppChanged`.
 */
object AppAwareShortcutPresets {
    private val terminalCandidates = listOf(
        VelaShortcut("smart_ctrl_c", "⌃C", 8, MacModifiers.CONTROL),
        VelaShortcut("smart_ctrl_d", "⌃D", 2, MacModifiers.CONTROL),
        VelaShortcut("smart_ctrl_l", "⌃L", 37, MacModifiers.CONTROL),
        VelaShortcut("smart_ctrl_r", "⌃R", 15, MacModifiers.CONTROL)
    )

    private val ideCandidates = listOf(
        VelaShortcut("smart_cmd_p", "⌘P", 35, MacModifiers.COMMAND),
        VelaShortcut("smart_cmd_shift_p", "⌘⇧P", 35, MacModifiers.COMMAND or MacModifiers.SHIFT),
        VelaShortcut("smart_cmd_slash", "⌘/", 44, MacModifiers.COMMAND)
    )

    private val browserCandidates = listOf(
        VelaShortcut("smart_cmd_l", "⌘L", 37, MacModifiers.COMMAND),
        VelaShortcut("smart_cmd_t", "⌘T", 17, MacModifiers.COMMAND),
        VelaShortcut("smart_cmd_w", "⌘W", 13, MacModifiers.COMMAND)
    )

    private val terminalTokens = listOf(
        "terminal", "iterm", "warp", "ghostty", "kitty", "alacritty", "wezterm", "hyper", "tabby"
    )

    private val ideTokens = listOf(
        "antigravity", "vscode", "todesktop", "jetbrains", "xcode", "cursor", "windsurf", "zed", "sublimetext"
    )

    private val browserTokens = listOf(
        "chrome", "edgemac", "safari", "arc", "thebrowser", "firefox", "brave", "vivaldi", "opera", "orion"
    )

    fun forApp(
        bundleId: String,
        isTerminal: Boolean,
        existing: List<VelaShortcut>
    ): List<VelaShortcut> {
        val normalized = bundleId.lowercase()
        val candidates = when {
            isTerminal || terminalTokens.any { normalized.contains(it) } -> terminalCandidates
            ideTokens.any { normalized.contains(it) } -> ideCandidates
            browserTokens.any { normalized.contains(it) } -> browserCandidates
            else -> emptyList()
        }
        if (candidates.isEmpty()) return emptyList()

        val existingCombos = existing.map { it.macKeycode to it.modifiers }.toSet()
        return candidates
            .filter { (it.macKeycode to it.modifiers) !in existingCombos }
            .distinctBy { it.macKeycode to it.modifiers }
            .take(3)
    }
}
