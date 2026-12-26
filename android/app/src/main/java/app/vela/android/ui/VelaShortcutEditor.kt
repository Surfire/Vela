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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.vela.android.input.MacKeyCatalog
import app.vela.android.input.MacKeySpec
import app.vela.android.input.MacModifiers
import app.vela.android.input.VelaShortcut

private val ModifierOptions: List<Pair<String, Int>> = listOf(
    "⌘" to MacModifiers.COMMAND,
    "⌃" to MacModifiers.CONTROL,
    "⌥" to MacModifiers.OPTION,
    "⇧" to MacModifiers.SHIFT
)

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
    onResetDefaults: () -> Unit
) {
    var customLabel by remember { mutableStateOf("") }
    var selectedModifiers by remember { mutableStateOf(MacModifiers.COMMAND) }
    var selectedKey by remember { mutableStateOf<MacKeySpec>(MacKeyCatalog.all.first()) }

    val autoLabel = MacKeyCatalog.defaultLabel(selectedModifiers, selectedKey.macKeycode)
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
            Text(
                text = stringResource(R.string.shortcut_editor_title),
                fontSize = 19.sp,
                fontWeight = FontWeight.SemiBold,
                color = VelaColors.TextPrimary
            )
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
                            text = stringResource(R.string.shortcut_editor_name_placeholder_format, autoLabel),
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

                // 4 toggleable modifier pills + Add button
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    ModifierOptions.forEach { (symbol, bit) ->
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
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = if (active) VelaColors.AccentBlue else VelaColors.TextPrimary,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp)
                            )
                        }
                    }

                    Spacer(Modifier.weight(1f))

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

                // Scrollable Mac Key Picker
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    MacKeyCatalog.all.forEach { spec ->
                        val selected = spec.macKeycode == selectedKey.macKeycode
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
                                text = spec.label,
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
                val comboDesc = MacKeyCatalog.defaultLabel(shortcut.modifiers, shortcut.macKeycode)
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
                                text = shortcut.label,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.Medium,
                                color = VelaColors.TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                            if (shortcut.label != comboDesc) {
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
