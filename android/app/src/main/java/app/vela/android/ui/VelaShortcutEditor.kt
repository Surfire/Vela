package app.vela.android.ui

import app.vela.android.R
import androidx.compose.ui.res.stringResource
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.input.MacKeyCatalog
import app.vela.android.input.MacKeySpec
import app.vela.android.input.MacModifiers
import app.vela.android.input.VelaShortcut
import app.vela.android.session.WindowsLockUnlockPolicy

/**
 * Host-OS-aware modifier keycap options (`label -> MacModifiers wire bit`).
 *
 * Windows hosts apply `KeyTranslationMode::MacAdaptive` (`windows/src/keymap.rs`) for Android
 * clients: `CONTROL -> Ctrl`, `OPTION -> Alt`, `SHIFT -> Shift`, while bare `COMMAND` remaps to
 * `Ctrl` (and only sends `Win` in special chords like `⌘Space -> Win+S` or `Ctrl+Cmd`).
 * Therefore Windows sessions expose only the 3 honest standalone modifiers (`Ctrl`, `Alt`, `Shift`)
 * rather than a misleading standalone `Win` pill.
 */
fun shortcutModifierOptionsForHostOs(hostOs: String = "macos"): List<Pair<String, Int>> =
    if (WindowsLockUnlockPolicy.isWindowsHost(hostOs)) {
        listOf(
            "Ctrl" to MacModifiers.CONTROL,
            "Alt" to MacModifiers.OPTION,
            "Shift" to MacModifiers.SHIFT
        )
    } else {
        listOf(
            "⌘" to MacModifiers.COMMAND,
            "⌃" to MacModifiers.CONTROL,
            "⌥" to MacModifiers.OPTION,
            "⇧" to MacModifiers.SHIFT
        )
    }

/**
 * Formats a keycap name from [MacKeySpec] for [hostOs] (e.g. `Return` -> `Enter`,
 * `Delete` -> `Backspace` on Windows).
 */
fun formatKeySpecLabelForHostOs(spec: MacKeySpec, hostOs: String = "macos"): String {
    if (!WindowsLockUnlockPolicy.isWindowsHost(hostOs)) return spec.label
    return when (spec.label) {
        "Return" -> "Enter"
        "Delete" -> "Backspace"
        else -> spec.label
    }
}

/**
 * Formats a shortcut combination (`modifiers` + `macKeycode`) as the EXACT chord injected on
 * [hostOs].
 *
 * - macOS: native glyphs (`⌘⇧P`, `⌃C`, `⌥Tab`, `⌘Space`)
 * - Windows (`KeyTranslationMode::MacAdaptive`, pinned to `windows/src/keymap.rs` L280-353):
 *   - `⌘Q` -> `Alt+F4`
 *   - `⌘Tab` / `⌘⇧Tab` -> `Alt+Tab` / `Alt+Shift+Tab`
 *   - `⌘Space` -> `Win+S`
 *   - `⌘←` / `⌘→` -> `Home` / `End` (preserves `Shift`)
 *   - `⌘↑` / `⌘↓` -> `Ctrl+Home` / `Ctrl+End` (preserves `Shift`)
 *   - Other `⌘+<key>` (without `⌃`) -> `Ctrl+[Alt+][Shift+]<key>` (e.g. `⌘C` -> `Ctrl+C`)
 *   - Explicit `⌃` -> `Ctrl`, `⌥` -> `Alt`, `⇧` -> `Shift`, `⌃⌘+<key>` -> `Ctrl+Win+<key>`
 */
fun formatShortcutComboForHostOs(
    modifiers: Int,
    macKeycode: Int,
    hostOs: String = "macos"
): String {
    val isWindows = WindowsLockUnlockPolicy.isWindowsHost(hostOs)
    val spec = MacKeyCatalog.findByKeycode(macKeycode)
    if (!isWindows) {
        return MacModifiers.formatPrefix(modifiers) + (spec?.label ?: "#$macKeycode")
    }
    val keyLabel = if (spec != null) {
        formatKeySpecLabelForHostOs(spec, hostOs)
    } else {
        "#$macKeycode"
    }

    val hasShift = (modifiers and MacModifiers.SHIFT) != 0
    val hasCtrl = (modifiers and MacModifiers.CONTROL) != 0
    val hasOpt = (modifiers and MacModifiers.OPTION) != 0
    val hasCmd = (modifiers and MacModifiers.COMMAND) != 0

    // Mirror windows/src/keymap.rs `translate_key_chord_with_mode(..., MacAdaptive)` exactly
    if (hasCmd && !hasCtrl) {
        return when {
            macKeycode == 12 && !hasShift && !hasOpt -> "Alt+F4"
            macKeycode == 48 && !hasOpt -> if (hasShift) "Alt+Shift+Tab" else "Alt+Tab"
            macKeycode == 49 && !hasShift && !hasOpt -> "Win+S"
            macKeycode == 123 && !hasOpt -> if (hasShift) "Shift+Home" else "Home"
            macKeycode == 124 && !hasOpt -> if (hasShift) "Shift+End" else "End"
            macKeycode == 126 && !hasOpt -> if (hasShift) "Ctrl+Shift+Home" else "Ctrl+Home"
            macKeycode == 125 && !hasOpt -> if (hasShift) "Ctrl+Shift+End" else "Ctrl+End"
            else -> buildList {
                add("Ctrl")
                if (hasOpt) add("Alt")
                if (hasShift) add("Shift")
                add(keyLabel)
            }.joinToString("+")
        }
    }

    val parts = buildList {
        if (hasCtrl) add("Ctrl")
        if (hasCmd) add("Win")
        if (hasOpt) add("Alt")
        if (hasShift) add("Shift")
        add(keyLabel)
    }
    return parts.joinToString("+")
}

/**
 * Formats a [VelaShortcut]'s display label for [hostOs]: preserves explicit custom user labels,
 * while localizing auto-generated default macOS labels (such as `⌘Space`, `⌃C`) into native
 * Windows keycaps when connected to Windows.
 */
fun formatShortcutDisplayLabel(
    shortcut: VelaShortcut,
    hostOs: String = "macos"
): String {
    if (!WindowsLockUnlockPolicy.isWindowsHost(hostOs)) return shortcut.label
    val macDefault = MacKeyCatalog.defaultLabel(shortcut.modifiers, shortcut.macKeycode)
    return if (shortcut.label == macDefault) {
        formatShortcutComboForHostOs(shortcut.modifiers, shortcut.macKeycode, hostOs)
    } else {
        shortcut.label
    }
}

/**
 * In-window Custom Shortcut Editor (rendered inside `ImmersiveOledSheet` — zero system bar flash).
 */
@Composable
fun VelaShortcutEditorSheetContent(
    shortcuts: List<VelaShortcut>,
    onAddShortcut: (VelaShortcut) -> Unit,
    onMoveUp: (Int) -> Unit,
    onMoveDown: (Int) -> Unit,
    onDelete: (Int) -> Unit,
    onResetDefaults: () -> Unit,
    hostOs: String = "macos"
) {
    val isWindows = remember(hostOs) { WindowsLockUnlockPolicy.isWindowsHost(hostOs) }
    val modifierOptions = remember(hostOs) { shortcutModifierOptionsForHostOs(hostOs) }

    var customLabel by remember { mutableStateOf("") }
    var selectedModifiers by remember(isWindows) {
        mutableStateOf(if (isWindows) MacModifiers.CONTROL else MacModifiers.COMMAND)
    }
    var selectedKey by remember { mutableStateOf<MacKeySpec>(MacKeyCatalog.all.first()) }

    val autoLabel = formatShortcutComboForHostOs(selectedModifiers, selectedKey.macKeycode, hostOs)
    val effectiveLabel = customLabel.trim().ifEmpty { autoLabel }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .imePadding()
            .padding(horizontal = 20.dp)
            .padding(bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        // Header
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = stringResource(R.string.shortcut_editor_title),
                    fontSize = 19.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.TextPrimary
                )
                Text(
                    text = stringResource(
                        if (isWindows) R.string.shortcut_editor_keycaps_windows
                        else R.string.shortcut_editor_keycaps_macos
                    ),
                    fontSize = 11.5.sp,
                    color = VelaColors.TextSecondary
                )
            }
            TextButton(onClick = onResetDefaults) {
                Text(stringResource(R.string.shortcut_editor_reset), color = VelaColors.AccentBlue, fontSize = 13.sp)
            }
        }

        // New Shortcut Composer Card
        Surface(
            color = VelaColors.CardSurface,
            shape = RoundedCornerShape(16.dp),
            border = BorderStroke(1.dp, VelaColors.Hairline),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(
                modifier = Modifier.padding(12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                OutlinedTextField(
                    value = customLabel,
                    onValueChange = { customLabel = it },
                    singleLine = true,
                    placeholder = {
                        Text(
                            text = stringResource(
                                if (isWindows) R.string.shortcut_editor_name_placeholder_windows_format
                                else R.string.shortcut_editor_name_placeholder_format,
                                autoLabel
                            ),
                            fontSize = 12.sp,
                            color = VelaColors.TextTertiary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    },
                    shape = RoundedCornerShape(12.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = VelaColors.AccentBlue,
                        unfocusedBorderColor = VelaColors.Hairline,
                        focusedContainerColor = VelaColors.ElevatedSurface,
                        unfocusedContainerColor = VelaColors.ElevatedSurface,
                        focusedTextColor = VelaColors.TextPrimary,
                        unfocusedTextColor = VelaColors.TextPrimary
                    ),
                    modifier = Modifier.fillMaxWidth()
                )

                // 4 toggleable host-OS modifier pills + Add button
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    Row(
                        modifier = Modifier
                            .weight(1f)
                            .horizontalScroll(rememberScrollState()),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        modifierOptions.forEach { (symbol, bit) ->
                            val active = (selectedModifiers and bit) != 0
                            Surface(
                                color = if (active) VelaColors.AccentBlue.copy(alpha = 0.28f) else VelaColors.ElevatedSurface,
                                shape = RoundedCornerShape(10.dp),
                                border = BorderStroke(
                                    1.dp,
                                    if (active) VelaColors.AccentBlue else VelaColors.Hairline
                                ),
                                modifier = Modifier
                                    .clip(RoundedCornerShape(10.dp))
                                    .clickable {
                                        selectedModifiers = selectedModifiers xor bit
                                    }
                            ) {
                                Text(
                                    text = symbol,
                                    fontSize = if (isWindows) 12.5.sp else 15.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = if (active) VelaColors.AccentBlue else VelaColors.TextPrimary,
                                    modifier = Modifier.padding(
                                        horizontal = if (isWindows) 10.dp else 12.dp,
                                        vertical = 8.dp
                                    )
                                )
                            }
                        }
                    }

                    Button(
                        onClick = {
                            val newShortcut = VelaShortcut(
                                id = "custom_${System.currentTimeMillis()}_${selectedKey.macKeycode}_$selectedModifiers",
                                label = effectiveLabel,
                                macKeycode = selectedKey.macKeycode,
                                modifiers = selectedModifiers
                            )
                            onAddShortcut(newShortcut)
                            customLabel = ""
                        },
                        colors = ButtonDefaults.buttonColors(containerColor = VelaColors.AccentCyan),
                        shape = RoundedCornerShape(12.dp),
                        contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp)
                    ) {
                        Text(stringResource(R.string.common_add), color = VelaColors.OnAccent, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                    }
                }

                // Scrollable Key Picker (OS-aware Return/Enter & Delete/Backspace labels)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    MacKeyCatalog.all.forEach { spec ->
                        val selected = spec.macKeycode == selectedKey.macKeycode
                        val keyLabel = formatKeySpecLabelForHostOs(spec, hostOs)
                        Surface(
                            color = if (selected) VelaColors.AccentBlue else VelaColors.ElevatedSurface,
                            shape = RoundedCornerShape(9.dp),
                            border = BorderStroke(
                                1.dp,
                                if (selected) VelaColors.AccentBlue else VelaColors.Hairline
                            ),
                            modifier = Modifier
                                .clip(RoundedCornerShape(9.dp))
                                .clickable { selectedKey = spec }
                        ) {
                            Text(
                                text = keyLabel,
                                fontSize = 12.sp,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                color = if (selected) VelaColors.OnAccent else VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                            )
                        }
                    }
                }
            }
        }

        // Current Shortcuts List (reorder up/down + delete)
        Text(
            text = stringResource(R.string.shortcut_editor_current_count_format, shortcuts.size),
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            color = VelaColors.TextSecondary
        )

        LazyColumn(
            modifier = Modifier.heightIn(max = 210.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            itemsIndexed(shortcuts, key = { idx, s -> "${s.id}_$idx" }) { index, shortcut ->
                val displayLabel = formatShortcutDisplayLabel(shortcut, hostOs)
                val comboDesc = formatShortcutComboForHostOs(shortcut.modifiers, shortcut.macKeycode, hostOs)
                Surface(
                    color = VelaColors.CardSurface,
                    shape = RoundedCornerShape(12.dp),
                    border = BorderStroke(1.dp, VelaColors.Hairline),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Column(Modifier.weight(1f)) {
                            Text(
                                text = displayLabel,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                            if (displayLabel != comboDesc) {
                                Text(
                                    text = comboDesc,
                                    fontSize = 11.sp,
                                    color = VelaColors.TextSecondary,
                                    maxLines = 1
                                )
                            }
                        }

                        EditorActionPill(
                            text = "↑",
                            enabled = index > 0,
                            onClick = { onMoveUp(index) }
                        )
                        EditorActionPill(
                            text = "↓",
                            enabled = index < shortcuts.lastIndex,
                            onClick = { onMoveDown(index) }
                        )
                        Surface(
                            color = VelaColors.DestructiveRed.copy(alpha = 0.16f),
                            shape = RoundedCornerShape(8.dp),
                            modifier = Modifier
                                .clip(RoundedCornerShape(8.dp))
                                .clickable { onDelete(index) }
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 5.dp),
                                contentAlignment = Alignment.Center
                            ) {
                                Icon(
                                    imageVector = VelaIcons.CloseX,
                                    contentDescription = stringResource(R.string.common_delete),
                                    tint = VelaColors.DestructiveRed,
                                    modifier = Modifier.size(13.dp)
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun EditorActionPill(
    text: String,
    enabled: Boolean,
    onClick: () -> Unit
) {
    Surface(
        color = VelaColors.ElevatedSurface,
        shape = RoundedCornerShape(8.dp),
        border = BorderStroke(1.dp, VelaColors.Hairline),
        modifier = Modifier
            .clip(RoundedCornerShape(8.dp))
            .clickable(enabled = enabled, onClick = onClick)
    ) {
        Text(
            text = text,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            color = if (enabled) VelaColors.TextPrimary else VelaColors.TextTertiary,
            modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp)
        )
    }
}
