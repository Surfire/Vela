package app.vela.android.ui

import app.vela.android.R
import androidx.compose.ui.res.stringResource
import android.os.SystemClock
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.material3.Icon
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import java.util.Locale
import kotlin.math.hypot
import kotlin.math.roundToInt

internal const val TOP_STRIP_IDLE_DIM_MS = 2_500L
internal const val TOP_STRIP_AUTO_COLLAPSE_MS = 4_000L
internal const val TOP_STRIP_IDLE_ALPHA = 0.25f
internal const val TOP_STRIP_ACTIVE_ALPHA = 0.92f
internal const val TOP_STRIP_COLLAPSED_HEIGHT_DP = 21
internal const val TOP_STRIP_OPACITY_STEP = 0.10f

internal data class TopGamepadStripUiState(
    val expanded: Boolean,
    val dimmed: Boolean
)

internal fun resolveTopGamepadStripState(
    editMode: Boolean,
    requestedExpanded: Boolean,
    idleDimmed: Boolean
): TopGamepadStripUiState = TopGamepadStripUiState(
    expanded = editMode || requestedExpanded,
    dimmed = !editMode && !requestedExpanded && idleDimmed
)

internal fun topGamepadStripAlpha(state: TopGamepadStripUiState): Float =
    if (state.dimmed) TOP_STRIP_IDLE_ALPHA else TOP_STRIP_ACTIVE_ALPHA

internal fun nextTopStripStateOnIdleTimeout(
    editMode: Boolean,
    currentlyExpanded: Boolean
): TopGamepadStripUiState = if (editMode) {
    TopGamepadStripUiState(expanded = true, dimmed = false)
} else if (currentlyExpanded) {
    TopGamepadStripUiState(expanded = false, dimmed = false)
} else {
    TopGamepadStripUiState(expanded = false, dimmed = true)
}

/**
 * Resolves the opacity applied directly to virtual gamepad controls so edit-mode previews
 * accurately reflect [configuredOpacity] all the way down to 10% (selection outlines remain
 * rendered independently on [AnchoredControlContainer] at high alpha).
 */
internal fun resolveVirtualGamepadControlOpacity(
    configuredOpacity: Float,
    @Suppress("UNUSED_PARAMETER") editMode: Boolean
): Float = VirtualGamepadConfig.sanitizeOpacity(configuredOpacity)

internal fun stepVirtualGamepadOpacity(current: Float, delta: Float): Float {
    val cleanCurrent = VirtualGamepadConfig.sanitizeOpacity(current)
    val snapped = ((cleanCurrent + delta) * 20f).roundToInt() / 20f
    return VirtualGamepadConfig.sanitizeOpacity(snapped)
}

/**
 * Applies a monotonic external [resetToken] signal to [engine], synchronously updating
 * [onVisualStateUpdated] so `RT LOCK`, sticks, and active pointers always clear in the UI
 * even when already disconnected, and forwarding the reliable neutral frame via [onFrame]
 * whenever active inputs were cleared.
 */
internal fun applyVirtualGamepadResetToken(
    resetToken: Int,
    engine: VirtualGamepadStateEngine,
    onVisualStateUpdated: (VirtualGamepadVisualState) -> Unit,
    onFrame: (VirtualGamepadFrame) -> Unit
) {
    if (resetToken <= 0) return
    val neutral = engine.resetAll()
    onVisualStateUpdated(engine.visualState())
    if (neutral != null) {
        onFrame(neutral)
    }
}

/**
 * Mobile-first OLED Liquid Glass Virtual Gamepad Overlay.
 *
 * Uses raw `awaitPointerEventScope` multi-touch tracking (zero Compose `clickable` delay)
 * backed by [VirtualGamepadStateEngine], applies `Modifier.systemGestureExclusion()` on side
 * controls so edge thumbs never trigger Android system Back swipe, and supports direct
 * drag-to-reposition layout editing in [editMode].
 */
@Composable
fun VirtualGamepadOverlay(
    config: VirtualGamepadConfig,
    isLandscape: Boolean,
    editMode: Boolean,
    onFrame: (VirtualGamepadFrame) -> Unit,
    onConfigChange: (VirtualGamepadConfig) -> Unit,
    onToggleEditMode: (Boolean) -> Unit,
    onOpenSettings: () -> Unit,
    onCloseOverlay: () -> Unit,
    modifier: Modifier = Modifier,
    stickDeadzone: Float = VirtualGamepadStateEngine.DEFAULT_DEADZONE,
    resetToken: Int = 0
) {
    val density = LocalDensity.current
    val composeView = LocalView.current

    val cleanConfig = remember(config) { config.sanitized() }
    val latestConfig by rememberUpdatedState(cleanConfig)
    val latestIsLandscape by rememberUpdatedState(isLandscape)
    val latestEditMode by rememberUpdatedState(editMode)
    val latestOnFrame by rememberUpdatedState(onFrame)
    val latestOnConfigChange by rememberUpdatedState(onConfigChange)

    val swipeRefSpeedPx = remember(density.density) {
        (VirtualGamepadStateEngine.DEFAULT_SWIPE_REFERENCE_SPEED_PX_PER_SEC * (density.density / 2.75f))
            .coerceIn(480f, 1500f)
    }
    val engine = remember(swipeRefSpeedPx) {
        VirtualGamepadStateEngine(
            deadzone = stickDeadzone,
            swipeReferenceSpeedPxPerSec = swipeRefSpeedPx
        )
    }
    val visualStateHolder = remember(engine) { mutableStateOf(engine.visualState()) }
    val swipeLookActive by remember(visualStateHolder) {
        derivedStateOf { visualStateHolder.value.swipeLookActive }
    }
    val pressedButtonsState = remember(visualStateHolder) {
        derivedStateOf { visualStateHolder.value.pressedButtons }
    }
    val ltActiveState = remember(visualStateHolder) {
        derivedStateOf { visualStateHolder.value.lt > 0 }
    }
    val rtActiveState = remember(visualStateHolder) {
        derivedStateOf { visualStateHolder.value.rt > 0 }
    }
    val throttleLockedState = remember(visualStateHolder) {
        derivedStateOf { visualStateHolder.value.throttleLocked }
    }

    LaunchedEffect(stickDeadzone) {
        engine.setStickDeadzone(stickDeadzone)
    }

    LaunchedEffect(cleanConfig.lookSensitivity) {
        engine.setRightStickLookSensitivity(cleanConfig.lookSensitivity)
    }

    val dispatchFrame: (VirtualGamepadFrame?) -> Unit = remember(engine) {
        { frame ->
            // Network/JNI dispatch MUST run before Compose snapshot writes and haptic IPC
            // so frame emission never stalls behind UI state invalidation or vibrator Binder calls.
            if (frame != null) {
                latestOnFrame(frame)
            }
            visualStateHolder.value = engine.visualState()
        }
    }

    LaunchedEffect(cleanConfig.rightZoneMode) {
        dispatchFrame(engine.setRightZoneMode(cleanConfig.rightZoneMode))
    }

    LaunchedEffect(editMode) {
        if (editMode) {
            dispatchFrame(engine.resetAll())
        }
    }

    LaunchedEffect(resetToken) {
        applyVirtualGamepadResetToken(
            resetToken = resetToken,
            engine = engine,
            onVisualStateUpdated = { visualStateHolder.value = it },
            onFrame = { latestOnFrame(it) }
        )
    }

    LaunchedEffect(editMode, cleanConfig.rightZoneMode, swipeLookActive) {
        if (!editMode &&
            cleanConfig.rightZoneMode == VirtualRightZoneMode.SWIPE_LOOK &&
            swipeLookActive
        ) {
            while (engine.hasPendingSwipeDecay() || visualStateHolder.value.swipeLookActive) {
                delay(16L)
                val decayed = engine.onTick(SystemClock.uptimeMillis())
                if (decayed != null) {
                    dispatchFrame(decayed)
                }
                if (!engine.hasPendingSwipeDecay() && !engine.visualState().swipeLookActive) {
                    break
                }
            }
        }
    }

    DisposableEffect(engine) {
        onDispose {
            engine.resetAll()?.let { latestOnFrame(it) }
        }
    }

    val layout = remember(cleanConfig, isLandscape) { cleanConfig.activeLayout(isLandscape) }
    val controlScale = cleanConfig.scale
    val controlOpacity = resolveVirtualGamepadControlOpacity(
        configuredOpacity = cleanConfig.opacity,
        editMode = editMode
    )

    BoxWithConstraints(modifier = modifier.fillMaxSize()) {
        val containerW = with(density) { maxWidth.toPx() }.coerceAtLeast(1f)
        val containerH = with(density) { maxHeight.toPx() }.coerceAtLeast(1f)

        // 1. Background Right-Half SWIPE_LOOK Camera Zone (unoccupied empty space behind foreground controls)
        if (!editMode && cleanConfig.rightZoneMode == VirtualRightZoneMode.SWIPE_LOOK) {
            SwipeLookCameraZone(
                visualStateProvider = { visualStateHolder.value },
                opacity = controlOpacity,
                resetToken = resetToken,
                onSwipeDown = { id, x, y, nowMs ->
                    dispatchFrame(engine.onSwipeLookDown(id, x, y, nowMs))
                },
                onSwipeMove = { id, x, y, nowMs ->
                    dispatchFrame(
                        engine.onSwipeLookMove(
                            pointerId = id,
                            x = x,
                            y = y,
                            nowMs = nowMs,
                            lookSensitivity = latestConfig.lookSensitivity
                        )
                    )
                },
                onSwipeUp = { id, nowMs ->
                    dispatchFrame(engine.onSwipeLookUp(id, nowMs))
                },
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .fillMaxWidth(0.52f)
                    .fillMaxHeight()
            )
        }

        // 2. Left Floating Thumbstick
        val stickSizeDp = (132f * controlScale).dp
        AnchoredControlContainer(
            controlId = VirtualGamepadControlId.LEFT_STICK,
            anchor = layout.anchorFor(VirtualGamepadControlId.LEFT_STICK),
            width = stickSizeDp,
            height = stickSizeDp,
            containerW = containerW,
            containerH = containerH,
            editMode = editMode,
            editLabel = stringResource(R.string.gamepad_left_stick),
            excludeSystemGesture = true,
            onDragAnchor = { nextAnchor ->
                latestOnConfigChange(
                    latestConfig.withUpdatedAnchor(
                        isLandscape = latestIsLandscape,
                        controlId = VirtualGamepadControlId.LEFT_STICK,
                        anchor = nextAnchor
                    )
                )
            }
        ) {
            VirtualThumbstickControl(
                label = "L",
                isLeft = true,
                visualStateProvider = { visualStateHolder.value },
                size = stickSizeDp,
                opacity = controlOpacity,
                editMode = editMode,
                resetToken = resetToken,
                onDown = { id, x, y, cx, cy, radius, nowMs ->
                    val frame = engine.onLeftStickDown(id, x, y, cx, cy, radius, nowMs)
                    dispatchFrame(frame)
                    if (latestConfig.hapticOnPress &&
                        frame != null &&
                        (frame.buttons and VirtualGamepadButtons.LEFT_THUMB) != 0
                    ) {
                        VelaHaptics.tick(composeView)
                    }
                },
                onMove = { id, x, y, radius, nowMs ->
                    dispatchFrame(engine.onLeftStickMove(id, x, y, radius, nowMs))
                },
                onUp = { id, nowMs ->
                    dispatchFrame(engine.onLeftStickUp(id, nowMs))
                }
            )
        }

        // 3. 8-Way Slide D-Pad (optional via config.showDpad)
        if (cleanConfig.showDpad) {
            val dpadSizeDp = (112f * controlScale).dp
            AnchoredControlContainer(
                controlId = VirtualGamepadControlId.DPAD,
                anchor = layout.anchorFor(VirtualGamepadControlId.DPAD),
                width = dpadSizeDp,
                height = dpadSizeDp,
                containerW = containerW,
                containerH = containerH,
                editMode = editMode,
                editLabel = stringResource(R.string.gamepad_dpad),
                excludeSystemGesture = true,
                onDragAnchor = { nextAnchor ->
                    latestOnConfigChange(
                        latestConfig.withUpdatedAnchor(
                            isLandscape = latestIsLandscape,
                            controlId = VirtualGamepadControlId.DPAD,
                            anchor = nextAnchor
                        )
                    )
                }
            ) {
                VirtualDpadControl(
                    pressedMaskProvider = { pressedButtonsState.value and VirtualGamepadButtons.DPAD_MASK },
                    size = dpadSizeDp,
                    opacity = controlOpacity,
                    editMode = editMode,
                    resetToken = resetToken,
                    onDpadDown = { id, dx, dy, deadzonePx ->
                        val prevMask = engine.currentFrame.buttons and VirtualGamepadButtons.DPAD_MASK
                        val frame = engine.onDpadDown(id, dx, dy, deadzonePx)
                        val nextMask = engine.currentFrame.buttons and VirtualGamepadButtons.DPAD_MASK
                        dispatchFrame(frame)
                        if (latestConfig.hapticOnPress && nextMask != 0 && nextMask != prevMask) {
                            VelaHaptics.lightTap(composeView)
                        }
                    },
                    onDpadMove = { id, dx, dy, deadzonePx ->
                        val prevMask = engine.currentFrame.buttons and VirtualGamepadButtons.DPAD_MASK
                        val frame = engine.onDpadMove(id, dx, dy, deadzonePx)
                        val nextMask = engine.currentFrame.buttons and VirtualGamepadButtons.DPAD_MASK
                        dispatchFrame(frame)
                        if (latestConfig.hapticOnPress && nextMask != 0 && nextMask != prevMask) {
                            VelaHaptics.lightTap(composeView)
                        }
                    },
                    onDpadUp = { id ->
                        dispatchFrame(engine.onDpadUp(id))
                    }
                )
            }
        }

        // 4. Right Floating Thumbstick (visible in TWIN_STICK mode)
        if (cleanConfig.rightZoneMode == VirtualRightZoneMode.TWIN_STICK) {
            val rightStickSizeDp = stickSizeDp
            AnchoredControlContainer(
                controlId = VirtualGamepadControlId.RIGHT_STICK,
                anchor = layout.anchorFor(VirtualGamepadControlId.RIGHT_STICK),
                width = rightStickSizeDp,
                height = rightStickSizeDp,
                containerW = containerW,
                containerH = containerH,
                editMode = editMode,
                editLabel = stringResource(R.string.gamepad_right_stick),
                excludeSystemGesture = true,
                onDragAnchor = { nextAnchor ->
                    latestOnConfigChange(
                        latestConfig.withUpdatedAnchor(
                            isLandscape = latestIsLandscape,
                            controlId = VirtualGamepadControlId.RIGHT_STICK,
                            anchor = nextAnchor
                        )
                    )
                }
            ) {
                VirtualThumbstickControl(
                    label = "R",
                    isLeft = false,
                    visualStateProvider = { visualStateHolder.value },
                    size = rightStickSizeDp,
                    opacity = controlOpacity,
                    editMode = editMode,
                    resetToken = resetToken,
                    onDown = { id, x, y, cx, cy, radius, nowMs ->
                        val frame = engine.onRightStickDown(
                            pointerId = id,
                            x = x,
                            y = y,
                            zoneCenterX = cx,
                            zoneCenterY = cy,
                            travelRadiusPx = radius,
                            nowMs = nowMs,
                            lookSensitivity = latestConfig.lookSensitivity
                        )
                        dispatchFrame(frame)
                        if (latestConfig.hapticOnPress &&
                            frame != null &&
                            (frame.buttons and VirtualGamepadButtons.RIGHT_THUMB) != 0
                        ) {
                            VelaHaptics.tick(composeView)
                        }
                    },
                    onMove = { id, x, y, radius, nowMs ->
                        dispatchFrame(
                            engine.onRightStickMove(
                                pointerId = id,
                                x = x,
                                y = y,
                                travelRadiusPx = radius,
                                nowMs = nowMs,
                                lookSensitivity = latestConfig.lookSensitivity
                            )
                        )
                    },
                    onUp = { id, nowMs ->
                        dispatchFrame(engine.onRightStickUp(id, nowMs))
                    }
                )
            }
        }

        // 5. Face Button Diamond Cluster (A/B/X/Y or ×/○/□/△)
        val faceSizeDp = (138f * controlScale).dp
        AnchoredControlContainer(
            controlId = VirtualGamepadControlId.FACE_CLUSTER,
            anchor = layout.anchorFor(VirtualGamepadControlId.FACE_CLUSTER),
            width = faceSizeDp,
            height = faceSizeDp,
            containerW = containerW,
            containerH = containerH,
            editMode = editMode,
            editLabel = stringResource(R.string.gamepad_face_buttons),
            excludeSystemGesture = true,
            onDragAnchor = { nextAnchor ->
                latestOnConfigChange(
                    latestConfig.withUpdatedAnchor(
                        isLandscape = latestIsLandscape,
                        controlId = VirtualGamepadControlId.FACE_CLUSTER,
                        anchor = nextAnchor
                    )
                )
            }
        ) {
            VirtualFaceClusterControl(
                glyphStyle = cleanConfig.glyphStyle,
                pressedButtonsState = pressedButtonsState,
                size = faceSizeDp,
                opacity = controlOpacity,
                editMode = editMode,
                resetToken = resetToken,
                onButtonDown = { id, mask ->
                    dispatchFrame(engine.onButtonDown(id, mask))
                    if (latestConfig.hapticOnPress) {
                        VelaHaptics.lightTap(composeView)
                    }
                },
                onButtonUp = { id ->
                    dispatchFrame(engine.onButtonUp(id))
                }
            )
        }

        // 6. Left Shoulders (LT / LB / L3)
        val leftShoulderW = (118f * controlScale).dp
        val leftShoulderH = (60f * controlScale).dp
        AnchoredControlContainer(
            controlId = VirtualGamepadControlId.LEFT_SHOULDERS,
            anchor = layout.anchorFor(VirtualGamepadControlId.LEFT_SHOULDERS),
            width = leftShoulderW,
            height = leftShoulderH,
            containerW = containerW,
            containerH = containerH,
            editMode = editMode,
            editLabel = stringResource(R.string.gamepad_left_shoulders),
            excludeSystemGesture = true,
            onDragAnchor = { nextAnchor ->
                latestOnConfigChange(
                    latestConfig.withUpdatedAnchor(
                        isLandscape = latestIsLandscape,
                        controlId = VirtualGamepadControlId.LEFT_SHOULDERS,
                        anchor = nextAnchor
                    )
                )
            }
        ) {
            LeftShoulderCluster(
                glyphStyle = cleanConfig.glyphStyle,
                ltActiveState = ltActiveState,
                pressedButtonsState = pressedButtonsState,
                opacity = controlOpacity,
                editMode = editMode,
                resetToken = resetToken,
                onTriggerDown = { id ->
                    dispatchFrame(engine.onTriggerDown(id, isRight = false))
                    if (latestConfig.hapticOnPress) VelaHaptics.tick(composeView)
                },
                onTriggerUp = { id ->
                    dispatchFrame(engine.onTriggerUp(id, isRight = false))
                },
                onButtonDown = { id, mask ->
                    dispatchFrame(engine.onButtonDown(id, mask))
                    if (latestConfig.hapticOnPress) VelaHaptics.lightTap(composeView)
                },
                onButtonUp = { id ->
                    dispatchFrame(engine.onButtonUp(id))
                }
            )
        }

        // 7. Right Shoulders (RT + optional Throttle Lock / RB / R3)
        val rightShoulderW = (if (cleanConfig.enableThrottleLockToggle) 144f else 118f).times(controlScale).dp
        val rightShoulderH = (60f * controlScale).dp
        AnchoredControlContainer(
            controlId = VirtualGamepadControlId.RIGHT_SHOULDERS,
            anchor = layout.anchorFor(VirtualGamepadControlId.RIGHT_SHOULDERS),
            width = rightShoulderW,
            height = rightShoulderH,
            containerW = containerW,
            containerH = containerH,
            editMode = editMode,
            editLabel = stringResource(R.string.gamepad_right_shoulders),
            excludeSystemGesture = true,
            onDragAnchor = { nextAnchor ->
                latestOnConfigChange(
                    latestConfig.withUpdatedAnchor(
                        isLandscape = latestIsLandscape,
                        controlId = VirtualGamepadControlId.RIGHT_SHOULDERS,
                        anchor = nextAnchor
                    )
                )
            }
        ) {
            RightShoulderCluster(
                glyphStyle = cleanConfig.glyphStyle,
                rtActiveState = rtActiveState,
                throttleLockedState = throttleLockedState,
                showThrottleLockToggle = cleanConfig.enableThrottleLockToggle,
                pressedButtonsState = pressedButtonsState,
                opacity = controlOpacity,
                editMode = editMode,
                resetToken = resetToken,
                onTriggerDown = { id ->
                    dispatchFrame(engine.onTriggerDown(id, isRight = true))
                    if (latestConfig.hapticOnPress) VelaHaptics.tick(composeView)
                },
                onTriggerUp = { id ->
                    dispatchFrame(engine.onTriggerUp(id, isRight = true))
                },
                onToggleThrottleLock = {
                    dispatchFrame(engine.toggleThrottleLock())
                    if (latestConfig.hapticOnPress) VelaHaptics.confirm(composeView)
                },
                onButtonDown = { id, mask ->
                    dispatchFrame(engine.onButtonDown(id, mask))
                    if (latestConfig.hapticOnPress) VelaHaptics.lightTap(composeView)
                },
                onButtonUp = { id ->
                    dispatchFrame(engine.onButtonUp(id))
                }
            )
        }

        // 8. Center System Bar (View/Create, optional PS Touchpad, Menu/Options)
        val showTouchpad = cleanConfig.glyphStyle.touchpadLabel != null
        val centerBarW = ((if (showTouchpad) 222f else 148f) * controlScale).dp
        val centerBarH = (38f * controlScale).dp
        AnchoredControlContainer(
            controlId = VirtualGamepadControlId.CENTER_BAR,
            anchor = layout.anchorFor(VirtualGamepadControlId.CENTER_BAR),
            width = centerBarW,
            height = centerBarH,
            containerW = containerW,
            containerH = containerH,
            editMode = editMode,
            editLabel = stringResource(R.string.gamepad_system_buttons),
            excludeSystemGesture = false,
            onDragAnchor = { nextAnchor ->
                latestOnConfigChange(
                    latestConfig.withUpdatedAnchor(
                        isLandscape = latestIsLandscape,
                        controlId = VirtualGamepadControlId.CENTER_BAR,
                        anchor = nextAnchor
                    )
                )
            }
        ) {
            CenterSystemBarCluster(
                glyphStyle = cleanConfig.glyphStyle,
                pressedButtonsState = pressedButtonsState,
                opacity = controlOpacity,
                editMode = editMode,
                resetToken = resetToken,
                onButtonDown = { id, mask ->
                    dispatchFrame(engine.onButtonDown(id, mask))
                    if (latestConfig.hapticOnPress) VelaHaptics.lightTap(composeView)
                },
                onButtonUp = { id ->
                    dispatchFrame(engine.onButtonUp(id))
                }
            )
        }

        // 9. Minimalist Top-Center Collapsible Handle / Quick Strip
        TopGamepadStatusStrip(
            glyphStyle = cleanConfig.glyphStyle,
            opacity = cleanConfig.opacity,
            editMode = editMode,
            throttleLockedState = throttleLockedState,
            onStepOpacity = { delta ->
                VelaHaptics.tick(composeView)
                val nextOpacity = stepVirtualGamepadOpacity(latestConfig.opacity, delta)
                onConfigChange(latestConfig.copy(opacity = nextOpacity).sanitized())
            },
            onUnlockThrottle = {
                dispatchFrame(engine.setThrottleLocked(false))
                if (latestConfig.hapticOnPress) VelaHaptics.confirm(composeView)
            },
            onToggleEditMode = {
                VelaHaptics.tick(composeView)
                onToggleEditMode(!latestEditMode)
            },
            onOpenSettings = {
                VelaHaptics.tick(composeView)
                onOpenSettings()
            },
            onCloseOverlay = {
                VelaHaptics.tick(composeView)
                dispatchFrame(engine.resetAll())
                onCloseOverlay()
            },
            modifier = Modifier
                .align(Alignment.TopCenter)
                .padding(top = 6.dp)
        )

        // 10. Edit Mode Inline Compact Control Bar
        AnimatedVisibility(
            visible = editMode,
            enter = fadeIn(),
            exit = fadeOut(),
            modifier = Modifier
                .align(if (isLandscape) Alignment.BottomCenter else Alignment.TopCenter)
                .padding(
                    top = if (isLandscape) 0.dp else 48.dp,
                    bottom = if (isLandscape) 12.dp else 0.dp,
                    start = 12.dp,
                    end = 12.dp
                )
        ) {
            GamepadEditModeBar(
                config = cleanConfig,
                isLandscape = isLandscape,
                onConfigChange = { next ->
                    onConfigChange(next.sanitized())
                },
                onResetLayout = {
                    VelaHaptics.confirm(composeView)
                    onConfigChange(cleanConfig.withResetLayout(isLandscape))
                }
            )
        }
    }
}

@Composable
private fun AnchoredControlContainer(
    controlId: VirtualGamepadControlId,
    anchor: NormalizedAnchor,
    width: Dp,
    height: Dp,
    containerW: Float,
    containerH: Float,
    editMode: Boolean,
    editLabel: String,
    excludeSystemGesture: Boolean,
    onDragAnchor: (NormalizedAnchor) -> Unit,
    content: @Composable () -> Unit
) {
    val density = LocalDensity.current
    val composeView = LocalView.current
    val widthPx = with(density) { width.toPx() }
    val heightPx = with(density) { height.toPx() }

    val safeAnchor = anchor.clamped()
    val centerX = safeAnchor.x * containerW
    val centerY = safeAnchor.y * containerH
    val offsetX = (centerX - widthPx * 0.5f).coerceIn(0f, (containerW - widthPx).coerceAtLeast(0f))
    val offsetY = (centerY - heightPx * 0.5f).coerceIn(0f, (containerH - heightPx).coerceAtLeast(0f))

    var laidOutOriginX by remember(controlId) { mutableFloatStateOf(offsetX) }
    var laidOutOriginY by remember(controlId) { mutableFloatStateOf(offsetY) }
    val latestOnDragAnchor by rememberUpdatedState(onDragAnchor)

    val exclusionModifier = if (excludeSystemGesture) {
        Modifier.systemGestureExclusion()
    } else {
        Modifier
    }

    val editDragModifier = if (editMode) {
        Modifier
            .border(1.25.dp, VelaColors.AccentCyan.copy(alpha = 0.85f), RoundedCornerShape(16.dp))
            .background(VelaColors.AccentSoft.copy(alpha = 0.32f), RoundedCornerShape(16.dp))
            .pointerInput(controlId, containerW, containerH, widthPx, heightPx) {
                awaitPointerEventScope {
                    var draggingId: Long? = null
                    var grabOffsetX = 0f
                    var grabOffsetY = 0f
                    while (true) {
                        val event = awaitPointerEvent(PointerEventPass.Main)
                        for (change in event.changes) {
                            val id = change.id.value
                            if (change.pressed && draggingId == null) {
                                draggingId = id
                                val containerX = laidOutOriginX + change.position.x
                                val containerY = laidOutOriginY + change.position.y
                                grabOffsetX = containerX - (laidOutOriginX + widthPx * 0.5f)
                                grabOffsetY = containerY - (laidOutOriginY + heightPx * 0.5f)
                                VelaHaptics.lightTap(composeView)
                                change.consume()
                            } else if (change.pressed && draggingId == id) {
                                val nextCenterX = (laidOutOriginX + change.position.x) - grabOffsetX
                                val nextCenterY = (laidOutOriginY + change.position.y) - grabOffsetY
                                latestOnDragAnchor(
                                    NormalizedAnchor.clamped(
                                        x = nextCenterX / containerW,
                                        y = nextCenterY / containerH
                                    )
                                )
                                change.consume()
                            } else if (!change.pressed && draggingId == id) {
                                draggingId = null
                                change.consume()
                            }
                        }
                    }
                }
            }
    } else {
        Modifier
    }

    Box(
        modifier = Modifier
            .offset { IntOffset(offsetX.roundToInt(), offsetY.roundToInt()) }
            .onGloballyPositioned { coords ->
                val pos = coords.positionInParent()
                laidOutOriginX = pos.x
                laidOutOriginY = pos.y
            }
            .size(width = width, height = height)
            .then(exclusionModifier)
            .then(editDragModifier),
        contentAlignment = Alignment.Center
    ) {
        content()
        if (editMode) {
            Surface(
                color = VelaColors.GlassPillHigh,
                shape = RoundedCornerShape(6.dp),
                border = BorderStroke(0.75.dp, VelaColors.AccentCyan.copy(alpha = 0.8f)),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 2.dp)
            ) {
                Text(
                    text = editLabel,
                    fontSize = 9.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = VelaColors.AccentCyan,
                    modifier = Modifier.padding(horizontal = 5.dp, vertical = 1.dp)
                )
            }
        }
    }
}

@Composable
private fun SwipeLookCameraZone(
    visualStateProvider: () -> VirtualGamepadVisualState,
    opacity: Float,
    resetToken: Int,
    onSwipeDown: (Long, Float, Float, Long) -> Unit,
    onSwipeMove: (Long, Float, Float, Long) -> Unit,
    onSwipeUp: (Long, Long) -> Unit,
    modifier: Modifier = Modifier
) {
    val latestOnDown by rememberUpdatedState(onSwipeDown)
    val latestOnMove by rememberUpdatedState(onSwipeMove)
    val latestOnUp by rememberUpdatedState(onSwipeUp)
    val isActive by remember(visualStateProvider) {
        derivedStateOf { visualStateProvider().swipeLookActive }
    }

    Box(
        modifier = modifier
            .pointerInput(resetToken) {
                val tracker = VirtualSinglePointerTracker()
                try {
                    awaitPointerEventScope {
                        while (true) {
                            val event = awaitPointerEvent(PointerEventPass.Main)
                            val nowMs = SystemClock.uptimeMillis()
                            val samples = event.changes.map { ch ->
                                PointerSample(
                                    id = ch.id.value,
                                    x = ch.position.x,
                                    y = ch.position.y,
                                    pressed = ch.pressed,
                                    consumed = ch.isConsumed
                                )
                            }
                            tracker.processChanges(
                                changes = samples,
                                onDown = { id, x, y -> latestOnDown(id, x, y, nowMs) },
                                onMove = { id, x, y -> latestOnMove(id, x, y, nowMs) },
                                onUp = { id -> latestOnUp(id, nowMs) },
                                onConsume = { id ->
                                    event.changes.firstOrNull { it.id.value == id }?.consume()
                                }
                            )
                        }
                    }
                } finally {
                    tracker.cancelActive { id -> latestOnUp(id, SystemClock.uptimeMillis()) }
                }
            }
    ) {
        if (isActive) {
            Canvas(
                modifier = Modifier
                    .align(Alignment.Center)
                    .size(56.dp)
                    .alpha((opacity * 0.7f).coerceIn(0.2f, 0.7f))
            ) {
                val vs = visualStateProvider()
                val center = Offset(size.width * 0.5f, size.height * 0.5f)
                val radius = size.minDimension * 0.38f
                drawCircle(
                    color = VelaColors.AccentCyan.copy(alpha = 0.22f),
                    radius = radius,
                    center = center,
                    style = Stroke(width = 1.5.dp.toPx())
                )
                val indicator = Offset(
                    x = center.x + vs.swipeLookX * radius,
                    y = center.y - vs.swipeLookY * radius
                )
                drawCircle(
                    color = VelaColors.AccentCyan,
                    radius = 5.dp.toPx(),
                    center = indicator
                )
            }
        }
    }
}

@Composable
private fun VirtualThumbstickControl(
    label: String,
    isLeft: Boolean,
    visualStateProvider: () -> VirtualGamepadVisualState,
    size: Dp,
    opacity: Float,
    editMode: Boolean,
    resetToken: Int,
    onDown: (Long, Float, Float, Float, Float, Float, Long) -> Unit,
    onMove: (Long, Float, Float, Float, Long) -> Unit,
    onUp: (Long, Long) -> Unit
) {
    val density = LocalDensity.current
    val sizePx = with(density) { size.toPx() }
    val travelRadiusPx = (sizePx * 0.34f).coerceAtLeast(18f)
    val latestOnDown by rememberUpdatedState(onDown)
    val latestOnMove by rememberUpdatedState(onMove)
    val latestOnUp by rememberUpdatedState(onUp)
    val thumbMask = if (isLeft) VirtualGamepadButtons.LEFT_THUMB else VirtualGamepadButtons.RIGHT_THUMB
    val isActiveForLabel by remember(visualStateProvider, isLeft) {
        derivedStateOf {
            val vs = visualStateProvider()
            if (isLeft) vs.leftStickActive else vs.rightStickActive
        }
    }
    val isThumbPressedForLabel by remember(visualStateProvider, thumbMask) {
        derivedStateOf { (visualStateProvider().pressedButtons and thumbMask) != 0 }
    }

    val pointerModifier = if (!editMode) {
        Modifier.pointerInput(sizePx, travelRadiusPx, resetToken) {
            val tracker = VirtualSinglePointerTracker()
            val cx = sizePx * 0.5f
            val cy = sizePx * 0.5f
            try {
                awaitPointerEventScope {
                    while (true) {
                        val event = awaitPointerEvent(PointerEventPass.Main)
                        val nowMs = SystemClock.uptimeMillis()
                        val samples = event.changes.map { ch ->
                            PointerSample(
                                id = ch.id.value,
                                x = ch.position.x,
                                y = ch.position.y,
                                pressed = ch.pressed,
                                consumed = ch.isConsumed
                            )
                        }
                        tracker.processChanges(
                            changes = samples,
                            onDown = { id, x, y ->
                                latestOnDown(id, x, y, cx, cy, travelRadiusPx, nowMs)
                            },
                            onMove = { id, x, y ->
                                latestOnMove(id, x, y, travelRadiusPx, nowMs)
                            },
                            onUp = { id ->
                                latestOnUp(id, nowMs)
                            },
                            onConsume = { id ->
                                event.changes.firstOrNull { it.id.value == id }?.consume()
                            }
                        )
                    }
                }
            } finally {
                tracker.cancelActive { id -> latestOnUp(id, SystemClock.uptimeMillis()) }
            }
        }
    } else {
        Modifier
    }

    val stickCd = if (label == "L") {
        stringResource(R.string.gamepad_left_stick)
    } else {
        stringResource(R.string.gamepad_right_stick)
    }
    Box(
        modifier = Modifier
            .fillMaxSize()
            .alpha(opacity)
            .then(pointerModifier)
            .semantics { contentDescription = stickCd },
        contentAlignment = Alignment.Center
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            // Read visual state strictly in the Draw phase so 120-240Hz stick drags never trigger
            // Compose recomposition anywhere in the overlay tree.
            val vs = visualStateProvider()
            val isActive = if (isLeft) vs.leftStickActive else vs.rightStickActive
            val isThumbPressed = (vs.pressedButtons and thumbMask) != 0
            val puckX = if (isLeft) vs.leftPuckX else vs.rightPuckX
            val puckY = if (isLeft) vs.leftPuckY else vs.rightPuckY
            val anchorShiftX = if (isLeft) vs.leftAnchorShiftX else vs.rightAnchorShiftX
            val anchorShiftY = if (isLeft) vs.leftAnchorShiftY else vs.rightAnchorShiftY
            val (baseCenterX, baseCenterY) = computeThumbstickVisualBaseCenter(
                centerX = this.size.width * 0.5f,
                centerY = this.size.height * 0.5f,
                isActive = isActive,
                anchorShiftX = anchorShiftX,
                anchorShiftY = anchorShiftY
            )
            val baseCenter = Offset(x = baseCenterX, y = baseCenterY)
            val outerRadius = this.size.minDimension * 0.44f
            val puckRadius = this.size.minDimension * 0.19f
            val maxPuckTravel = outerRadius - puckRadius * 0.85f

            val ringStrokeColor = when {
                isThumbPressed -> VelaColors.AccentHover
                isActive -> VelaColors.AccentCyan
                else -> VelaColors.HairlineStrong
            }
            val fillColor = if (isActive) {
                VelaColors.AccentSoft
            } else {
                VelaColors.GlassPill
            }

            drawCircle(
                color = fillColor,
                radius = outerRadius,
                center = baseCenter
            )
            drawCircle(
                color = ringStrokeColor,
                radius = outerRadius,
                center = baseCenter,
                style = Stroke(width = if (isActive) 2.dp.toPx() else 1.25.dp.toPx())
            )

            // Subtle inner deadzone crosshair ring
            drawCircle(
                color = VelaColors.Hairline,
                radius = outerRadius * 0.28f,
                center = baseCenter,
                style = Stroke(width = 1.dp.toPx())
            )

            val puckCenter = Offset(
                x = baseCenter.x + puckX * maxPuckTravel,
                y = baseCenter.y + puckY * maxPuckTravel
            )
            drawCircle(
                color = if (isActive || isThumbPressed) {
                    VelaColors.AccentCyan.copy(alpha = 0.32f)
                } else {
                    VelaColors.ElevatedSurface
                },
                radius = puckRadius,
                center = puckCenter
            )
            drawCircle(
                color = if (isActive || isThumbPressed) VelaColors.AccentCyan else VelaColors.TextSecondary,
                radius = puckRadius,
                center = puckCenter,
                style = Stroke(width = if (isThumbPressed) 2.5.dp.toPx() else 1.5.dp.toPx())
            )
        }

        if (!isActiveForLabel) {
            Text(
                text = label,
                fontSize = 11.sp,
                fontWeight = FontWeight.SemiBold,
                color = if (isThumbPressedForLabel) VelaColors.AccentCyan else VelaColors.TextSecondary
            )
        }
    }
}

@Composable
private fun VirtualDpadControl(
    pressedMaskProvider: () -> Int,
    size: Dp,
    opacity: Float,
    editMode: Boolean,
    resetToken: Int,
    onDpadDown: (Long, Float, Float, Float) -> Unit,
    onDpadMove: (Long, Float, Float, Float) -> Unit,
    onDpadUp: (Long) -> Unit
) {
    val density = LocalDensity.current
    val sizePx = with(density) { size.toPx() }
    val deadzonePx = (sizePx * 0.12f).coerceAtLeast(8f)
    val latestOnDown by rememberUpdatedState(onDpadDown)
    val latestOnMove by rememberUpdatedState(onDpadMove)
    val latestOnUp by rememberUpdatedState(onDpadUp)

    val pointerModifier = if (!editMode) {
        Modifier.pointerInput(sizePx, deadzonePx, resetToken) {
            val tracker = VirtualMultiPointerTracker()
            val cx = sizePx * 0.5f
            val cy = sizePx * 0.5f
            try {
                awaitPointerEventScope {
                    while (true) {
                        val event = awaitPointerEvent(PointerEventPass.Main)
                        val samples = event.changes.map { ch ->
                            PointerSample(
                                id = ch.id.value,
                                x = ch.position.x,
                                y = ch.position.y,
                                pressed = ch.pressed,
                                consumed = ch.isConsumed
                            )
                        }
                        tracker.processChanges(
                            changes = samples,
                            onDown = { id, x, y ->
                                latestOnDown(id, x - cx, y - cy, deadzonePx)
                                true
                            },
                            onMove = { id, x, y ->
                                latestOnMove(id, x - cx, y - cy, deadzonePx)
                            },
                            onUp = { id -> latestOnUp(id) },
                            onConsume = { id ->
                                event.changes.firstOrNull { it.id.value == id }?.consume()
                            }
                        )
                    }
                }
            } finally {
                tracker.cancelAll { id -> latestOnUp(id) }
            }
        }
    } else {
        Modifier
    }

    val dpadCd = stringResource(R.string.gamepad_cd_dpad)
    Box(
        modifier = Modifier
            .fillMaxSize()
            .alpha(opacity)
            .then(pointerModifier)
            .semantics { contentDescription = dpadCd },
        contentAlignment = Alignment.Center
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val pressedMask = pressedMaskProvider()
            val w = this.size.width
            val h = this.size.height
            val armThick = w * 0.31f
            val armLen = h * 0.34f
            val cx = w * 0.5f
            val cy = h * 0.5f
            val corner = CornerRadius(8.dp.toPx(), 8.dp.toPx())

            fun drawArm(topLeft: Offset, armSize: Size, active: Boolean) {
                drawRoundRect(
                    color = if (active) VelaColors.AccentCyan.copy(alpha = 0.36f) else VelaColors.GlassPill,
                    topLeft = topLeft,
                    size = armSize,
                    cornerRadius = corner
                )
                drawRoundRect(
                    color = if (active) VelaColors.AccentCyan else VelaColors.HairlineStrong,
                    topLeft = topLeft,
                    size = armSize,
                    cornerRadius = corner,
                    style = Stroke(width = if (active) 1.75.dp.toPx() else 1.dp.toPx())
                )
            }

            // Up
            drawArm(
                topLeft = Offset(cx - armThick * 0.5f, cy - armThick * 0.5f - armLen * 0.85f),
                armSize = Size(armThick, armLen),
                active = (pressedMask and VirtualGamepadButtons.DPAD_UP) != 0
            )
            // Down
            drawArm(
                topLeft = Offset(cx - armThick * 0.5f, cy + armThick * 0.5f - armLen * 0.15f),
                armSize = Size(armThick, armLen),
                active = (pressedMask and VirtualGamepadButtons.DPAD_DOWN) != 0
            )
            // Left
            drawArm(
                topLeft = Offset(cx - armThick * 0.5f - armLen * 0.85f, cy - armThick * 0.5f),
                armSize = Size(armLen, armThick),
                active = (pressedMask and VirtualGamepadButtons.DPAD_LEFT) != 0
            )
            // Right
            drawArm(
                topLeft = Offset(cx + armThick * 0.5f - armLen * 0.15f, cy - armThick * 0.5f),
                armSize = Size(armLen, armThick),
                active = (pressedMask and VirtualGamepadButtons.DPAD_RIGHT) != 0
            )
            // Center hub
            drawCircle(
                color = VelaColors.CardSurface,
                radius = armThick * 0.38f,
                center = Offset(cx, cy)
            )
            drawCircle(
                color = if (pressedMask != 0) VelaColors.AccentCyan.copy(alpha = 0.7f) else VelaColors.Hairline,
                radius = armThick * 0.38f,
                center = Offset(cx, cy),
                style = Stroke(width = 1.dp.toPx())
            )
        }
    }
}

private data class FaceButtonSpec(
    val mask: Int,
    val label: String,
    val normOffsetX: Float,
    val normOffsetY: Float
)

@Composable
private fun VirtualFaceClusterControl(
    glyphStyle: VirtualGamepadGlyphStyle,
    pressedButtonsState: State<Int>,
    size: Dp,
    opacity: Float,
    editMode: Boolean,
    resetToken: Int,
    onButtonDown: (Long, Int) -> Unit,
    onButtonUp: (Long) -> Unit
) {
    val density = LocalDensity.current
    val sizePx = with(density) { size.toPx() }
    val buttonDiameterDp = size * 0.34f
    val buttonRadiusPx = with(density) { (buttonDiameterDp * 0.5f).toPx() }
    val orbitRadiusPx = sizePx * 0.31f

    val buttons = remember(glyphStyle) {
        listOf(
            FaceButtonSpec(VirtualGamepadButtons.NORTH, glyphStyle.northLabel, 0f, -1f),
            FaceButtonSpec(VirtualGamepadButtons.WEST, glyphStyle.westLabel, -1f, 0f),
            FaceButtonSpec(VirtualGamepadButtons.EAST, glyphStyle.eastLabel, 1f, 0f),
            FaceButtonSpec(VirtualGamepadButtons.SOUTH, glyphStyle.southLabel, 0f, 1f)
        )
    }

    val latestOnDown by rememberUpdatedState(onButtonDown)
    val latestOnUp by rememberUpdatedState(onButtonUp)

    val pointerModifier = if (!editMode) {
        Modifier.pointerInput(sizePx, orbitRadiusPx, buttonRadiusPx, buttons, resetToken) {
            val tracker = VirtualMultiPointerTracker()
            val cx = sizePx * 0.5f
            val cy = sizePx * 0.5f
            val maxHitRadius = buttonRadiusPx * 1.45f

            fun hitTestFaceButton(x: Float, y: Float): Int {
                var bestMask = 0
                var bestDist = maxHitRadius
                for (spec in buttons) {
                    val bx = cx + spec.normOffsetX * orbitRadiusPx
                    val by = cy + spec.normOffsetY * orbitRadiusPx
                    val d = hypot(x - bx, y - by)
                    if (d <= bestDist) {
                        bestDist = d
                        bestMask = spec.mask
                    }
                }
                return bestMask
            }

            try {
                awaitPointerEventScope {
                    while (true) {
                        val event = awaitPointerEvent(PointerEventPass.Main)
                        val samples = event.changes.map { ch ->
                            PointerSample(
                                id = ch.id.value,
                                x = ch.position.x,
                                y = ch.position.y,
                                pressed = ch.pressed,
                                consumed = ch.isConsumed
                            )
                        }
                        tracker.processChanges(
                            changes = samples,
                            onDown = { id, x, y ->
                                val mask = hitTestFaceButton(x, y)
                                if (mask != 0) {
                                    latestOnDown(id, mask)
                                    true
                                } else {
                                    false
                                }
                            },
                            onMove = { _, _, _ -> },
                            onUp = { id -> latestOnUp(id) },
                            onConsume = { id ->
                                event.changes.firstOrNull { it.id.value == id }?.consume()
                            }
                        )
                    }
                }
            } finally {
                tracker.cancelAll { id -> latestOnUp(id) }
            }
        }
    } else {
        Modifier
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .alpha(opacity)
            .then(pointerModifier)
    ) {
        val centerOffsetPx = sizePx * 0.5f
        val pressedButtons = pressedButtonsState.value
        buttons.forEach { spec ->
            val pressed = (pressedButtons and spec.mask) != 0
            val bx = centerOffsetPx + spec.normOffsetX * orbitRadiusPx - buttonRadiusPx
            val by = centerOffsetPx + spec.normOffsetY * orbitRadiusPx - buttonRadiusPx
            Surface(
                color = if (pressed) VelaColors.AccentCyan.copy(alpha = 0.34f) else VelaColors.GlassPill,
                shape = CircleShape,
                border = BorderStroke(
                    width = if (pressed) 1.75.dp else 1.2.dp,
                    color = if (pressed) VelaColors.AccentCyan else VelaColors.HairlineStrong
                ),
                modifier = Modifier
                    .offset { IntOffset(bx.roundToInt(), by.roundToInt()) }
                    .size(buttonDiameterDp)
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Text(
                        text = spec.label,
                        fontSize = 15.sp,
                        fontWeight = FontWeight.Bold,
                        color = if (pressed) VelaColors.AccentHover else VelaColors.TextPrimary
                    )
                }
            }
        }
    }
}

@Composable
private fun LeftShoulderCluster(
    glyphStyle: VirtualGamepadGlyphStyle,
    ltActiveState: State<Boolean>,
    pressedButtonsState: State<Int>,
    opacity: Float,
    editMode: Boolean,
    resetToken: Int,
    onTriggerDown: (Long) -> Unit,
    onTriggerUp: (Long) -> Unit,
    onButtonDown: (Long, Int) -> Unit,
    onButtonUp: (Long) -> Unit
) {
    val ltActive = ltActiveState.value
    val pressedButtons = pressedButtonsState.value
    val lbActive = (pressedButtons and VirtualGamepadButtons.LEFT_SHOULDER) != 0
    val l3Active = (pressedButtons and VirtualGamepadButtons.LEFT_THUMB) != 0
    Column(
        modifier = Modifier
            .fillMaxSize()
            .alpha(opacity),
        verticalArrangement = Arrangement.spacedBy(4.dp)
    ) {
        GamepadRawPill(
            label = glyphStyle.leftTriggerLabel,
            active = ltActive,
            editMode = editMode,
            resetToken = resetToken,
            onDown = onTriggerDown,
            onUp = onTriggerUp,
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
        )
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            GamepadRawPill(
                label = glyphStyle.leftBumperLabel,
                active = lbActive,
                editMode = editMode,
                resetToken = resetToken,
                onDown = { id -> onButtonDown(id, VirtualGamepadButtons.LEFT_SHOULDER) },
                onUp = onButtonUp,
                modifier = Modifier
                    .weight(1.35f)
                    .fillMaxHeight()
            )
            GamepadRawPill(
                label = "L3",
                active = l3Active,
                editMode = editMode,
                resetToken = resetToken,
                onDown = { id -> onButtonDown(id, VirtualGamepadButtons.LEFT_THUMB) },
                onUp = onButtonUp,
                modifier = Modifier
                    .weight(0.95f)
                    .fillMaxHeight()
            )
        }
    }
}

@Composable
private fun RightShoulderCluster(
    glyphStyle: VirtualGamepadGlyphStyle,
    rtActiveState: State<Boolean>,
    throttleLockedState: State<Boolean>,
    showThrottleLockToggle: Boolean,
    pressedButtonsState: State<Int>,
    opacity: Float,
    editMode: Boolean,
    resetToken: Int,
    onTriggerDown: (Long) -> Unit,
    onTriggerUp: (Long) -> Unit,
    onToggleThrottleLock: () -> Unit,
    onButtonDown: (Long, Int) -> Unit,
    onButtonUp: (Long) -> Unit
) {
    val rtActive = rtActiveState.value
    val throttleLocked = throttleLockedState.value
    val pressedButtons = pressedButtonsState.value
    val rbActive = (pressedButtons and VirtualGamepadButtons.RIGHT_SHOULDER) != 0
    val r3Active = (pressedButtons and VirtualGamepadButtons.RIGHT_THUMB) != 0
    Column(
        modifier = Modifier
            .fillMaxSize()
            .alpha(opacity),
        verticalArrangement = Arrangement.spacedBy(4.dp)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            if (showThrottleLockToggle) {
                ThrottleLockPill(
                    label = if (throttleLocked) "LOCK" else stringResource(R.string.gamepad_throttle_cruise),
                    locked = throttleLocked,
                    editMode = editMode,
                    onToggle = onToggleThrottleLock,
                    modifier = Modifier
                        .weight(0.85f)
                        .fillMaxHeight()
                )
            }
            GamepadRawPill(
                label = glyphStyle.rightTriggerLabel,
                active = rtActive,
                accentWarning = throttleLocked,
                editMode = editMode,
                resetToken = resetToken,
                onDown = onTriggerDown,
                onUp = onTriggerUp,
                modifier = Modifier
                    .weight(1.35f)
                    .fillMaxHeight()
            )
        }
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            GamepadRawPill(
                label = "R3",
                active = r3Active,
                editMode = editMode,
                resetToken = resetToken,
                onDown = { id -> onButtonDown(id, VirtualGamepadButtons.RIGHT_THUMB) },
                onUp = onButtonUp,
                modifier = Modifier
                    .weight(0.95f)
                    .fillMaxHeight()
            )
            GamepadRawPill(
                label = glyphStyle.rightBumperLabel,
                active = rbActive,
                editMode = editMode,
                resetToken = resetToken,
                onDown = { id -> onButtonDown(id, VirtualGamepadButtons.RIGHT_SHOULDER) },
                onUp = onButtonUp,
                modifier = Modifier
                    .weight(1.35f)
                    .fillMaxHeight()
            )
        }
    }
}

@Composable
private fun CenterSystemBarCluster(
    glyphStyle: VirtualGamepadGlyphStyle,
    pressedButtonsState: State<Int>,
    opacity: Float,
    editMode: Boolean,
    resetToken: Int,
    onButtonDown: (Long, Int) -> Unit,
    onButtonUp: (Long) -> Unit
) {
    val pressedButtons = pressedButtonsState.value
    val backActive = (pressedButtons and VirtualGamepadButtons.BACK) != 0
    val touchpadActive = (pressedButtons and VirtualGamepadButtons.TOUCHPAD) != 0
    val startActive = (pressedButtons and VirtualGamepadButtons.START) != 0
    Row(
        modifier = Modifier
            .fillMaxSize()
            .alpha(opacity),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        GamepadRawPill(
            label = glyphStyle.backLabel,
            active = backActive,
            editMode = editMode,
            resetToken = resetToken,
            onDown = { id -> onButtonDown(id, VirtualGamepadButtons.BACK) },
            onUp = onButtonUp,
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight()
        )
        glyphStyle.touchpadLabel?.let { touchpadLabel ->
            GamepadRawPill(
                label = touchpadLabel,
                active = touchpadActive,
                editMode = editMode,
                resetToken = resetToken,
                onDown = { id -> onButtonDown(id, VirtualGamepadButtons.TOUCHPAD) },
                onUp = onButtonUp,
                modifier = Modifier
                    .weight(1.15f)
                    .fillMaxHeight()
            )
        }
        GamepadRawPill(
            label = glyphStyle.startLabel,
            active = startActive,
            editMode = editMode,
            resetToken = resetToken,
            onDown = { id -> onButtonDown(id, VirtualGamepadButtons.START) },
            onUp = onButtonUp,
            modifier = Modifier
                .weight(1f)
                .fillMaxHeight()
        )
    }
}

@Composable
private fun GamepadRawPill(
    label: String,
    active: Boolean,
    editMode: Boolean,
    resetToken: Int,
    onDown: (Long) -> Unit,
    onUp: (Long) -> Unit,
    modifier: Modifier = Modifier,
    accentWarning: Boolean = false
) {
    val latestOnDown by rememberUpdatedState(onDown)
    val latestOnUp by rememberUpdatedState(onUp)

    val pointerModifier = if (!editMode) {
        Modifier.pointerInput(label, resetToken) {
            val tracker = VirtualMultiPointerTracker()
            try {
                awaitPointerEventScope {
                    while (true) {
                        val event = awaitPointerEvent(PointerEventPass.Main)
                        val samples = event.changes.map { ch ->
                            PointerSample(
                                id = ch.id.value,
                                x = ch.position.x,
                                y = ch.position.y,
                                pressed = ch.pressed,
                                consumed = ch.isConsumed
                            )
                        }
                        tracker.processChanges(
                            changes = samples,
                            onDown = { id, _, _ ->
                                latestOnDown(id)
                                true
                            },
                            onMove = { _, _, _ -> },
                            onUp = { id -> latestOnUp(id) },
                            onConsume = { id ->
                                event.changes.firstOrNull { it.id.value == id }?.consume()
                            }
                        )
                    }
                }
            } finally {
                tracker.cancelAll { id -> latestOnUp(id) }
            }
        }
    } else {
        Modifier
    }

    val bgColor = when {
        accentWarning -> VelaColors.WarningAmber.copy(alpha = 0.24f)
        active -> VelaColors.AccentCyan.copy(alpha = 0.34f)
        else -> VelaColors.GlassPill
    }
    val borderColor = when {
        accentWarning -> VelaColors.WarningAmber
        active -> VelaColors.AccentCyan
        else -> VelaColors.HairlineStrong
    }
    val textColor = when {
        accentWarning -> VelaColors.WarningAmber
        active -> VelaColors.AccentHover
        else -> VelaColors.TextPrimary
    }

    Surface(
        color = bgColor,
        shape = RoundedCornerShape(12.dp),
        border = BorderStroke(if (active || accentWarning) 1.5.dp else 1.dp, borderColor),
        modifier = modifier.then(pointerModifier)
    ) {
        Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 4.dp)) {
            Text(
                text = label,
                fontSize = 11.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = textColor,
                maxLines = 1,
                textAlign = TextAlign.Center
            )
        }
    }
}

@Composable
private fun ThrottleLockPill(
    label: String,
    locked: Boolean,
    editMode: Boolean,
    onToggle: () -> Unit,
    modifier: Modifier = Modifier
) {
    val latestOnToggle by rememberUpdatedState(onToggle)
    val pointerModifier = if (!editMode) {
        Modifier.pointerInput(Unit) {
            awaitPointerEventScope {
                val activeIds = LinkedHashSet<Long>()
                while (true) {
                    val event = awaitPointerEvent(PointerEventPass.Main)
                    for (change in event.changes) {
                        val id = change.id.value
                        if (change.pressed && activeIds.add(id)) {
                            latestOnToggle()
                            change.consume()
                        } else if (!change.pressed && activeIds.remove(id)) {
                            change.consume()
                        }
                    }
                }
            }
        }
    } else {
        Modifier
    }

    Surface(
        color = if (locked) VelaColors.WarningAmber else VelaColors.GlassPill,
        shape = RoundedCornerShape(12.dp),
        border = BorderStroke(
            width = if (locked) 1.5.dp else 1.dp,
            color = if (locked) VelaColors.WarningAmber else VelaColors.HairlineStrong
        ),
        modifier = modifier.then(pointerModifier)
    ) {
        Box(contentAlignment = Alignment.Center, modifier = Modifier.padding(horizontal = 4.dp)) {
            Text(
                text = label,
                fontSize = 10.5.sp,
                fontWeight = FontWeight.Bold,
                color = if (locked) VelaColors.OnAccent else VelaColors.TextSecondary,
                maxLines = 1
            )
        }
    }
}

@Composable
private fun TopGamepadStatusStrip(
    glyphStyle: VirtualGamepadGlyphStyle,
    opacity: Float,
    editMode: Boolean,
    throttleLockedState: State<Boolean>,
    onStepOpacity: (Float) -> Unit,
    onUnlockThrottle: () -> Unit,
    onToggleEditMode: () -> Unit,
    onOpenSettings: () -> Unit,
    onCloseOverlay: () -> Unit,
    modifier: Modifier = Modifier
) {
    val throttleLocked = throttleLockedState.value
    var requestedExpanded by remember { mutableStateOf(false) }
    var idleDimmed by remember { mutableStateOf(false) }
    var interactionSeq by remember { mutableIntStateOf(0) }

    LaunchedEffect(editMode) {
        if (editMode) {
            requestedExpanded = false
            idleDimmed = false
        }
    }

    LaunchedEffect(editMode, requestedExpanded, interactionSeq) {
        if (editMode) {
            idleDimmed = false
            return@LaunchedEffect
        }
        idleDimmed = false
        if (requestedExpanded) {
            delay(TOP_STRIP_AUTO_COLLAPSE_MS)
            val next = nextTopStripStateOnIdleTimeout(editMode = false, currentlyExpanded = true)
            requestedExpanded = next.expanded
            idleDimmed = next.dimmed
        } else {
            delay(TOP_STRIP_IDLE_DIM_MS)
            val next = nextTopStripStateOnIdleTimeout(editMode = false, currentlyExpanded = false)
            requestedExpanded = next.expanded
            idleDimmed = next.dimmed
        }
    }

    val stripState = resolveTopGamepadStripState(
        editMode = editMode,
        requestedExpanded = requestedExpanded,
        idleDimmed = idleDimmed
    )
    val animatedAlpha by animateFloatAsState(
        targetValue = topGamepadStripAlpha(stripState),
        animationSpec = tween(durationMillis = 220),
        label = "TopGamepadStripAlpha"
    )

    val expandBarCd = stringResource(R.string.gamepad_cd_expand_bar)
    if (!stripState.expanded) {
        Surface(
            color = VelaColors.GlassPill,
            shape = CircleShape,
            border = BorderStroke(
                width = 0.75.dp,
                color = if (throttleLocked) VelaColors.WarningAmber.copy(alpha = 0.8f) else VelaColors.HairlineStrong
            ),
            modifier = modifier
                .alpha(animatedAlpha)
                .height(TOP_STRIP_COLLAPSED_HEIGHT_DP.dp)
                .clip(CircleShape)
                .clickable {
                    requestedExpanded = true
                    idleDimmed = false
                    interactionSeq++
                }
                .semantics { contentDescription = expandBarCd }
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp)
            ) {
                if (throttleLocked) {
                    Box(
                        modifier = Modifier
                            .size(5.dp)
                            .background(VelaColors.WarningAmber, CircleShape)
                    )
                    Text(
                        text = "${glyphStyle.rightTriggerLabel} LOCK",
                        fontSize = 9.sp,
                        fontWeight = FontWeight.Bold,
                        color = VelaColors.WarningAmber,
                        maxLines = 1
                    )
                } else {
                    Box(
                        modifier = Modifier
                            .width(26.dp)
                            .height(3.dp)
                            .background(VelaColors.TextSecondary, CircleShape)
                    )
                }
            }
        }
        return
    }

    val opacityPct = (VirtualGamepadConfig.sanitizeOpacity(opacity) * 100f).roundToInt()
    val decOpacityCd = stringResource(R.string.gamepad_cd_decrease_opacity)
    val incOpacityCd = stringResource(R.string.gamepad_cd_increase_opacity)

    Surface(
        color = VelaColors.GlassPill,
        shape = CircleShape,
        border = BorderStroke(
            width = 1.dp,
            color = if (editMode) VelaColors.AccentCyan.copy(alpha = 0.8f) else VelaColors.HairlineStrong
        ),
        modifier = modifier.alpha(animatedAlpha)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 6.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            if (throttleLocked) {
                Surface(
                    color = VelaColors.WarningAmber.copy(alpha = 0.2f),
                    shape = CircleShape,
                    border = BorderStroke(1.dp, VelaColors.WarningAmber),
                    modifier = Modifier
                        .clip(CircleShape)
                        .clickable {
                            interactionSeq++
                            onUnlockThrottle()
                        }
                ) {
                    Text(
                        text = "${glyphStyle.rightTriggerLabel} LOCK",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Bold,
                        color = VelaColors.WarningAmber,
                        modifier = Modifier.padding(horizontal = 7.dp, vertical = 2.dp)
                    )
                }
            }

            // Quick inline opacity stepper (- / pct% / +)
            Surface(
                color = VelaColors.ElevatedSurface,
                shape = CircleShape,
                border = BorderStroke(0.75.dp, VelaColors.Hairline)
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                    modifier = Modifier.padding(horizontal = 2.dp, vertical = 1.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(20.dp)
                            .clip(CircleShape)
                            .clickable {
                                interactionSeq++
                                onStepOpacity(-TOP_STRIP_OPACITY_STEP)
                            }
                            .semantics { contentDescription = decOpacityCd },
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = "−",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Bold,
                            color = VelaColors.TextPrimary
                        )
                    }
                    Text(
                        text = "$opacityPct%",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = VelaColors.AccentCyan,
                        modifier = Modifier.padding(horizontal = 2.dp)
                    )
                    Box(
                        modifier = Modifier
                            .size(20.dp)
                            .clip(CircleShape)
                            .clickable {
                                interactionSeq++
                                onStepOpacity(TOP_STRIP_OPACITY_STEP)
                            }
                            .semantics { contentDescription = incOpacityCd },
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = "+",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Bold,
                            color = VelaColors.TextPrimary
                        )
                    }
                }
            }

            Surface(
                color = if (editMode) VelaColors.AccentCyan else VelaColors.ElevatedSurface,
                shape = CircleShape,
                border = BorderStroke(
                    width = 0.75.dp,
                    color = if (editMode) VelaColors.AccentCyan else VelaColors.Hairline
                ),
                modifier = Modifier
                    .clip(CircleShape)
                    .clickable {
                        interactionSeq++
                        onToggleEditMode()
                    }
            ) {
                Text(
                    text = stringResource(if (editMode) R.string.gamepad_done_layout else R.string.gamepad_edit_layout),
                    fontSize = 10.5.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = if (editMode) VelaColors.OnAccent else VelaColors.TextPrimary,
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                )
            }

            Box(
                modifier = Modifier
                    .size(24.dp)
                    .clip(CircleShape)
                    .background(VelaColors.ElevatedSurface)
                    .clickable {
                        requestedExpanded = false
                        onOpenSettings()
                    },
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = VelaIcons.Settings,
                    contentDescription = stringResource(R.string.gamepad_cd_settings),
                    tint = VelaColors.TextPrimary,
                    modifier = Modifier.size(13.dp)
                )
            }

            Box(
                modifier = Modifier
                    .size(24.dp)
                    .clip(CircleShape)
                    .background(VelaColors.ElevatedSurface)
                    .clickable { onCloseOverlay() },
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = VelaIcons.CloseX,
                    contentDescription = stringResource(R.string.gamepad_cd_close),
                    tint = VelaColors.TextPrimary,
                    modifier = Modifier.size(13.dp)
                )
            }
        }
    }
}

@Composable
private fun GamepadEditModeBar(
    config: VirtualGamepadConfig,
    isLandscape: Boolean,
    onConfigChange: (VirtualGamepadConfig) -> Unit,
    onResetLayout: () -> Unit
) {
    Surface(
        color = VelaColors.GlassPillHigh,
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.dp, VelaColors.HairlineStrong),
        modifier = Modifier.widthIn(max = if (isLandscape) 460.dp else 360.dp)
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            // Row 1: Glyph style, Right zone mode, Reset default
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                EditModeOptionPill(
                    label = "Xbox",
                    selected = config.glyphStyle == VirtualGamepadGlyphStyle.XBOX,
                    onClick = { onConfigChange(config.copy(glyphStyle = VirtualGamepadGlyphStyle.XBOX)) }
                )
                EditModeOptionPill(
                    label = "PS",
                    selected = config.glyphStyle == VirtualGamepadGlyphStyle.PLAYSTATION,
                    onClick = { onConfigChange(config.copy(glyphStyle = VirtualGamepadGlyphStyle.PLAYSTATION)) }
                )

                Box(
                    modifier = Modifier
                        .width(1.dp)
                        .height(16.dp)
                        .background(VelaColors.Divider)
                )

                EditModeOptionPill(
                    label = stringResource(R.string.gamepad_mode_dual_stick),
                    selected = config.rightZoneMode == VirtualRightZoneMode.TWIN_STICK,
                    onClick = { onConfigChange(config.copy(rightZoneMode = VirtualRightZoneMode.TWIN_STICK)) }
                )
                EditModeOptionPill(
                    label = stringResource(R.string.gamepad_mode_touch_look),
                    selected = config.rightZoneMode == VirtualRightZoneMode.SWIPE_LOOK,
                    onClick = { onConfigChange(config.copy(rightZoneMode = VirtualRightZoneMode.SWIPE_LOOK)) }
                )

                Box(modifier = Modifier.weight(1f))

                Surface(
                    color = VelaColors.ElevatedSurface,
                    shape = RoundedCornerShape(8.dp),
                    border = BorderStroke(0.75.dp, VelaColors.HairlineStrong),
                    modifier = Modifier
                        .clip(RoundedCornerShape(8.dp))
                        .clickable { onResetLayout() }
                ) {
                    Text(
                        text = stringResource(R.string.gamepad_reset_defaults),
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = VelaColors.TextPrimary,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                    )
                }
            }

            // Row 2: Scale & Opacity compact sliders
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                EditModeSliderCell(
                    label = stringResource(R.string.gamepad_scale_label),
                    valueText = String.format(Locale.US, "%.2fx", config.scale),
                    value = config.scale,
                    valueRange = VirtualGamepadConfig.MIN_SCALE..VirtualGamepadConfig.MAX_SCALE,
                    onValueChange = { next ->
                        val snapped = (next * 20f).roundToInt() / 20f
                        onConfigChange(config.copy(scale = VirtualGamepadConfig.sanitizeScale(snapped)))
                    },
                    modifier = Modifier.weight(1f)
                )
                EditModeSliderCell(
                    label = stringResource(R.string.gamepad_opacity_label),
                    valueText = "${(config.opacity * 100f).roundToInt()}%",
                    value = config.opacity,
                    valueRange = VirtualGamepadConfig.MIN_OPACITY..VirtualGamepadConfig.MAX_OPACITY,
                    onValueChange = { next ->
                        val snapped = (next * 20f).roundToInt() / 20f
                        onConfigChange(config.copy(opacity = VirtualGamepadConfig.sanitizeOpacity(snapped)))
                    },
                    modifier = Modifier.weight(1f)
                )
            }
        }
    }
}

@Composable
private fun EditModeOptionPill(
    label: String,
    selected: Boolean,
    onClick: () -> Unit
) {
    Surface(
        color = if (selected) VelaColors.AccentCyan else VelaColors.ElevatedSurface,
        shape = RoundedCornerShape(8.dp),
        border = BorderStroke(
            width = 0.75.dp,
            color = if (selected) VelaColors.AccentCyan else VelaColors.Hairline
        ),
        modifier = Modifier
            .clip(RoundedCornerShape(8.dp))
            .clickable { onClick() }
    ) {
        Text(
            text = label,
            fontSize = 10.5.sp,
            fontWeight = FontWeight.SemiBold,
            color = if (selected) VelaColors.OnAccent else VelaColors.TextSecondary,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
        )
    }
}

@Composable
private fun EditModeSliderCell(
    label: String,
    valueText: String,
    value: Float,
    valueRange: ClosedFloatingPointRange<Float>,
    onValueChange: (Float) -> Unit,
    modifier: Modifier = Modifier
) {
    Column(modifier = modifier) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = label,
                fontSize = 10.5.sp,
                fontWeight = FontWeight.Medium,
                color = VelaColors.TextSecondary
            )
            Text(
                text = valueText,
                fontSize = 10.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = VelaColors.AccentCyan
            )
        }
        Slider(
            value = value.coerceIn(valueRange.start, valueRange.endInclusive),
            onValueChange = onValueChange,
            valueRange = valueRange,
            colors = SliderDefaults.colors(
                thumbColor = VelaColors.AccentCyan,
                activeTrackColor = VelaColors.AccentCyan,
                inactiveTrackColor = VelaColors.ElevatedSurface
            ),
            modifier = Modifier.height(26.dp)
        )
    }
}
