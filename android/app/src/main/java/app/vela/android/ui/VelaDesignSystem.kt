package app.vela.android.ui

import android.app.Activity
import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.View
import android.view.WindowManager
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathFillType
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.res.stringResource
import app.vela.android.R
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import app.vela.android.input.TouchpadHapticKind

object VelaColors {
    // Synced 1:1 with docs/brand/design-tokens.json v2.0.0 (`themes.sessionOled`)
    val OledBlack = Color(0xFF000000)
    val AbyssalTint = Color(0xFF052028)
    val CardSurface = Color(0xFF121417)
    val ElevatedSurface = Color(0xFF1B1E23)
    val SheetSurface = Color(0xFF121417)
    val GlassPill = Color(0xD9121417)
    val GlassPillHigh = Color(0xEB1B1E23)
    val PrimaryPillButton = Color(0xFF1B1E23)
    val CircleButton = Color(0xFF1B1E23)
    val AccentSoft = Color(0x292AD1E3)
    val ActiveChip = Color(0x292AD1E3)
    val Hairline = Color(0x1AFFFFFF)
    val HairlineStrong = Color(0x33FFFFFF)
    val Divider = Color(0x1AFFFFFF)
    val AccentCyan = Color(0xFF2AD1E3)
    val AccentTeal = Color(0xFF149EB8)
    val AccentHover = Color(0xFF46DFF0)
    val AccentBlue = AccentCyan
    val OnAccent = Color(0xFF04161B)
    val OnConnectedGreen = Color(0xFF04140A)
    val ComposingAccent = Color(0xFF7AF0FA)
    val ConnectedGreen = Color(0xFF4AD67D)
    val WarningAmber = Color(0xFFF5BD4F)
    val DestructiveRed = Color(0xFFFF7575)
    val TextPrimary = Color(0xFFF4F6F8)
    val TextSecondary = Color(0xFFA2A8B0)
    val TextTertiary = Color(0xFF8F96A0)
}

/**
 * Editorial Light & Dark Home palette synced 1:1 with `docs/brand/design-tokens.json` v2.0.0
 * (`themes.lightEditorial` and `themes.darkEditorial`).
 *
 * Used strictly on Home / Settings / Pairing flows (`MainActivity`), while full-screen remote
 * sessions (`SessionActivity`) remain on pure OLED [VelaColors] (`themes.sessionOled`).
 */
data class VelaEditorialPalette(
    val isDark: Boolean,
    val canvas: Color,
    val canvasAlt: Color,
    val sidebar: Color,
    val card: Color,
    val well: Color,
    val inkPrimary: Color,
    val inkSecondary: Color,
    val inkMuted: Color,
    val onAccent: Color,
    val ctaBg: Color,
    val ctaHover: Color,
    val ctaInk: Color,
    val accentPrimary: Color,
    val accentBright: Color,
    val accentSoft: Color,
    val success: Color,
    val successSoft: Color,
    val onSuccess: Color,
    val warning: Color,
    val warningSoft: Color,
    val danger: Color,
    val dangerSoft: Color,
    val onDanger: Color,
    val borderSubtle: Color,
    val borderStrong: Color,
    val glassPillHigh: Color
)

object VelaEditorialPalettes {
    val Light = VelaEditorialPalette(
        isDark = false,
        canvas = Color(0xFFFAF8F5),
        canvasAlt = Color(0xFFF3EFE8),
        sidebar = Color(0xFFF5F2ED),
        card = Color(0xFFFFFFFF),
        well = Color(0xFFF1EEE8),
        inkPrimary = Color(0xFF1C1917),
        inkSecondary = Color(0xFF57534E),
        inkMuted = Color(0xFF6B655F),
        onAccent = Color(0xFFFFFFFF),
        ctaBg = Color(0xFF0C7C94),
        ctaHover = Color(0xFF08667B),
        ctaInk = Color(0xFFFFFFFF),
        accentPrimary = Color(0xFF08667B),
        accentBright = Color(0xFF0C7C94),
        accentSoft = Color(0x1F08667B),
        success = Color(0xFF1B733A),
        successSoft = Color(0x1F1B733A),
        onSuccess = Color(0xFFFFFFFF),
        warning = Color(0xFF945600),
        warningSoft = Color(0x1F945600),
        danger = Color(0xFFC42B2B),
        dangerSoft = Color(0x1FC42B2B),
        onDanger = Color(0xFFFFFFFF),
        borderSubtle = Color(0x1A1C1917),
        borderStrong = Color(0x2B1C1917),
        glassPillHigh = Color(0xEBFFFFFF)
    )

    val Dark = VelaEditorialPalette(
        isDark = true,
        canvas = Color(0xFF1C1C1F),
        canvasAlt = Color(0xFF202024),
        sidebar = Color(0xFF161618),
        card = Color(0xFF232327),
        well = Color(0xFF2B2B31),
        inkPrimary = Color(0xFFF4F4F6),
        inkSecondary = Color(0xFFA9A9B4),
        inkMuted = Color(0xFF92929E),
        onAccent = Color(0xFF04161B),
        ctaBg = Color(0xFF149EB8),
        ctaHover = Color(0xFF17A4C0),
        ctaInk = Color(0xFF04161B),
        accentPrimary = Color(0xFF2AD1E3),
        accentBright = Color(0xFF149EB8),
        accentSoft = Color(0x292AD1E3),
        success = Color(0xFF52C47B),
        successSoft = Color(0x2952C47B),
        onSuccess = Color(0xFF04140A),
        warning = Color(0xFFF2B645),
        warningSoft = Color(0x2BF2B645),
        danger = Color(0xFFFF7A7A),
        dangerSoft = Color(0x29FF7A7A),
        onDanger = Color(0xFF04161B),
        borderSubtle = Color(0x1AFFFFFF),
        borderStrong = Color(0x2EFFFFFF),
        glassPillHigh = Color(0xEB2B2B31)
    )

    fun resolve(darkTheme: Boolean): VelaEditorialPalette = if (darkTheme) Dark else Light
}

val LocalVelaEditorialPalette = staticCompositionLocalOf { VelaEditorialPalettes.Dark }

/**
 * API 29-safe tactile haptic choreography across onboarding, dock, window overview, and QR scan.
 */
object VelaHaptics {
    fun tick(view: View?) {
        if (view == null) return
        try {
            view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
        } catch (_: Throwable) {
        }
    }

    fun confirm(view: View?) {
        if (view == null) return
        val constant = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            HapticFeedbackConstants.CONFIRM
        } else {
            HapticFeedbackConstants.VIRTUAL_KEY
        }
        try {
            view.performHapticFeedback(constant)
        } catch (_: Throwable) {
        }
    }

    fun gestureEnd(view: View?) {
        if (view == null) return
        val constant = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            HapticFeedbackConstants.GESTURE_END
        } else {
            HapticFeedbackConstants.VIRTUAL_KEY
        }
        try {
            view.performHapticFeedback(constant)
        } catch (_: Throwable) {
        }
    }

    fun longPress(view: View?) {
        if (view == null) return
        try {
            view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        } catch (_: Throwable) {
        }
    }

    fun lightTap(view: View?) {
        if (view == null) return
        val constant = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            HapticFeedbackConstants.SEGMENT_FREQUENT_TICK
        } else {
            HapticFeedbackConstants.CLOCK_TICK
        }
        try {
            view.performHapticFeedback(constant)
        } catch (_: Throwable) {
        }
    }

    fun rightClick(view: View?) {
        if (view == null) return
        try {
            view.performHapticFeedback(HapticFeedbackConstants.CONTEXT_CLICK)
        } catch (_: Throwable) {
        }
    }

    fun dragLockEngage(view: View?) {
        if (view == null) return
        val constant = when {
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE ->
                HapticFeedbackConstants.DRAG_START
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.R ->
                HapticFeedbackConstants.GESTURE_START
            else -> HapticFeedbackConstants.LONG_PRESS
        }
        try {
            view.performHapticFeedback(constant)
        } catch (_: Throwable) {
        }
    }

    fun modifierArmed(view: View?) {
        if (view == null) return
        val constant = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            HapticFeedbackConstants.CONFIRM
        } else {
            HapticFeedbackConstants.LONG_PRESS
        }
        try {
            view.performHapticFeedback(constant)
        } catch (_: Throwable) {
        }
    }

    fun gestureTrigger(view: View?) {
        gestureEnd(view)
    }

    fun backForwardDetent(view: View?) {
        if (view == null) return
        val constant = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            HapticFeedbackConstants.SEGMENT_TICK
        } else {
            HapticFeedbackConstants.CLOCK_TICK
        }
        try {
            view.performHapticFeedback(constant)
        } catch (_: Throwable) {
        }
    }

    fun touchpad(view: View?, kind: TouchpadHapticKind) {
        when (kind) {
            TouchpadHapticKind.LIGHT_TAP -> lightTap(view)
            TouchpadHapticKind.RIGHT_CLICK -> rightClick(view)
            TouchpadHapticKind.DRAG_LOCK_ENGAGE -> dragLockEngage(view)
            TouchpadHapticKind.MODIFIER_ARMED -> modifierArmed(view)
            TouchpadHapticKind.GESTURE_TRIGGER -> gestureTrigger(view)
            TouchpadHapticKind.BACK_FORWARD_DETENT -> backForwardDetent(view)
        }
    }
}

private val VelaDarkScheme = darkColorScheme(
    primary = VelaColors.AccentCyan,
    onPrimary = VelaColors.OnAccent,
    secondary = VelaColors.AccentTeal,
    onSecondary = VelaColors.OnAccent,
    background = VelaColors.OledBlack,
    onBackground = VelaColors.TextPrimary,
    surface = VelaColors.CardSurface,
    onSurface = VelaColors.TextPrimary,
    surfaceVariant = VelaColors.ElevatedSurface,
    onSurfaceVariant = VelaColors.TextSecondary,
    outline = VelaColors.HairlineStrong,
    error = VelaColors.DestructiveRed
)

private val VelaHomeLightScheme = lightColorScheme(
    primary = VelaEditorialPalettes.Light.ctaBg,
    onPrimary = VelaEditorialPalettes.Light.ctaInk,
    secondary = VelaEditorialPalettes.Light.accentPrimary,
    onSecondary = VelaEditorialPalettes.Light.onAccent,
    background = VelaEditorialPalettes.Light.canvas,
    onBackground = VelaEditorialPalettes.Light.inkPrimary,
    surface = VelaEditorialPalettes.Light.card,
    onSurface = VelaEditorialPalettes.Light.inkPrimary,
    surfaceVariant = VelaEditorialPalettes.Light.well,
    onSurfaceVariant = VelaEditorialPalettes.Light.inkSecondary,
    outline = VelaEditorialPalettes.Light.borderStrong,
    error = VelaEditorialPalettes.Light.danger
)

private val VelaHomeDarkScheme = darkColorScheme(
    primary = VelaEditorialPalettes.Dark.ctaBg,
    onPrimary = VelaEditorialPalettes.Dark.ctaInk,
    secondary = VelaEditorialPalettes.Dark.accentPrimary,
    onSecondary = VelaEditorialPalettes.Dark.onAccent,
    background = VelaEditorialPalettes.Dark.canvas,
    onBackground = VelaEditorialPalettes.Dark.inkPrimary,
    surface = VelaEditorialPalettes.Dark.card,
    onSurface = VelaEditorialPalettes.Dark.inkPrimary,
    surfaceVariant = VelaEditorialPalettes.Dark.well,
    onSurfaceVariant = VelaEditorialPalettes.Dark.inkSecondary,
    outline = VelaEditorialPalettes.Dark.borderStrong,
    error = VelaEditorialPalettes.Dark.danger
)

@Composable
fun VelaTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = VelaDarkScheme, content = content)
}

/**
 * Editorial Light/Dark theme for Home & onboarding surfaces following the system appearance
 * (`docs/brand/design-tokens.json` `lightEditorial` / `darkEditorial`).
 */
@Composable
fun VelaHomeTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit
) {
    val palette = VelaEditorialPalettes.resolve(darkTheme)
    val scheme = if (darkTheme) VelaHomeDarkScheme else VelaHomeLightScheme
    CompositionLocalProvider(LocalVelaEditorialPalette provides palette) {
        MaterialTheme(colorScheme = scheme, content = content)
    }
}

/** Edge-to-edge chrome for Home screen (adapts system bar icon contrast for Editorial Light/Dark). */
fun Activity.applyVelaEdgeToEdge(lightSystemBars: Boolean = false) {
    WindowCompat.setDecorFitsSystemWindows(window, false)
    @Suppress("DEPRECATION")
    window.statusBarColor = android.graphics.Color.TRANSPARENT
    @Suppress("DEPRECATION")
    window.navigationBarColor = android.graphics.Color.TRANSPARENT
    val controller = WindowInsetsControllerCompat(window, window.decorView)
    controller.isAppearanceLightStatusBars = lightSystemBars
    controller.isAppearanceLightNavigationBars = lightSystemBars
}

/** True immersive OLED mode for Session screen: hides both status bar and navigation bar. */
fun Activity.applyVelaImmersiveFullscreen() {
    WindowCompat.setDecorFitsSystemWindows(window, false)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
        val lp = window.attributes
        lp.layoutInDisplayCutoutMode =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
            } else {
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        window.attributes = lp
    }
    @Suppress("DEPRECATION")
    window.statusBarColor = android.graphics.Color.BLACK
    @Suppress("DEPRECATION")
    window.navigationBarColor = android.graphics.Color.BLACK
    val controller = WindowInsetsControllerCompat(window, window.decorView)
    controller.isAppearanceLightStatusBars = false
    controller.isAppearanceLightNavigationBars = false
    controller.systemBarsBehavior =
        WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    controller.hide(WindowInsetsCompat.Type.systemBars())
}

/**
 * Lightweight bespoke monochrome SF-inspired vector icons (zero material-icons-extended APK bloat).
 */
object VelaIcons {
    private val stroke = SolidColor(Color.White)

    private fun icon(name: String, builder: ImageVector.Builder.() -> Unit): ImageVector =
        ImageVector.Builder(
            name = name,
            defaultWidth = 24.dp,
            defaultHeight = 24.dp,
            viewportWidth = 24f,
            viewportHeight = 24f
        ).apply(builder).build()

    val Settings: ImageVector by lazy {
        icon("Settings") {
            path(stroke = stroke, strokeLineWidth = 1.7f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                // Center ring
                moveTo(15f, 12f)
                arcTo(3f, 3f, 0f, true, true, 9f, 12f)
                arcTo(3f, 3f, 0f, true, true, 15f, 12f)
            }
            path(stroke = stroke, strokeLineWidth = 1.7f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(19.4f, 15f)
                arcTo(1.65f, 1.65f, 0f, false, false, 19.73f, 16.82f)
                lineTo(19.79f, 16.88f)
                arcTo(2f, 2f, 0f, true, true, 16.96f, 19.71f)
                lineTo(16.9f, 19.65f)
                arcTo(1.65f, 1.65f, 0f, false, false, 15.08f, 19.32f)
                arcTo(1.65f, 1.65f, 0f, false, false, 14.08f, 20.83f)
                lineTo(14.08f, 21f)
                arcTo(2f, 2f, 0f, true, true, 10.08f, 21f)
                lineTo(10.08f, 20.91f)
                arcTo(1.65f, 1.65f, 0f, false, false, 9f, 19.4f)
                arcTo(1.65f, 1.65f, 0f, false, false, 7.18f, 19.73f)
                lineTo(7.12f, 19.79f)
                arcTo(2f, 2f, 0f, true, true, 4.29f, 16.96f)
                lineTo(4.35f, 16.9f)
                arcTo(1.65f, 1.65f, 0f, false, false, 4.68f, 15.08f)
                arcTo(1.65f, 1.65f, 0f, false, false, 3.17f, 14.08f)
                lineTo(3f, 14.08f)
                arcTo(2f, 2f, 0f, true, true, 3f, 10.08f)
                lineTo(3.09f, 10.08f)
                arcTo(1.65f, 1.65f, 0f, false, false, 4.6f, 9f)
                arcTo(1.65f, 1.65f, 0f, false, false, 4.27f, 7.18f)
                lineTo(4.21f, 7.12f)
                arcTo(2f, 2f, 0f, true, true, 7.04f, 4.29f)
                lineTo(7.1f, 4.35f)
                arcTo(1.65f, 1.65f, 0f, false, false, 8.92f, 4.68f)
                horizontalLineTo(9f)
                arcTo(1.65f, 1.65f, 0f, false, false, 10f, 3.17f)
                verticalLineTo(3f)
                arcTo(2f, 2f, 0f, true, true, 14f, 3f)
                verticalLineTo(3.09f)
                arcTo(1.65f, 1.65f, 0f, false, false, 15f, 4.6f)
                arcTo(1.65f, 1.65f, 0f, false, false, 16.82f, 4.27f)
                lineTo(16.88f, 4.21f)
                arcTo(2f, 2f, 0f, true, true, 19.71f, 7.04f)
                lineTo(19.65f, 7.1f)
                arcTo(1.65f, 1.65f, 0f, false, false, 19.32f, 8.92f)
                verticalLineTo(9f)
                arcTo(1.65f, 1.65f, 0f, false, false, 20.83f, 10f)
                horizontalLineTo(21f)
                arcTo(2f, 2f, 0f, true, true, 21f, 14f)
                horizontalLineTo(20.91f)
                arcTo(1.65f, 1.65f, 0f, false, false, 19.4f, 15f)
                close()
            }
        }
    }

    val Plus: ImageVector by lazy {
        icon("Plus") {
            path(stroke = stroke, strokeLineWidth = 1.9f, strokeLineCap = StrokeCap.Round) {
                moveTo(12f, 5f); lineTo(12f, 19f)
                moveTo(5f, 12f); lineTo(19f, 12f)
            }
        }
    }

    val MoreHorizontal: ImageVector by lazy {
        icon("MoreHorizontal") {
            for (cx in listOf(6f, 12f, 18f)) {
                path(fill = stroke) {
                    moveTo(cx + 1.55f, 12f)
                    arcTo(1.55f, 1.55f, 0f, true, true, cx - 1.55f, 12f)
                    arcTo(1.55f, 1.55f, 0f, true, true, cx + 1.55f, 12f)
                    close()
                }
            }
        }
    }

    val MacMonitor: ImageVector by lazy {
        icon("MacMonitor") {
            path(stroke = stroke, strokeLineWidth = 1.7f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(4f, 5f); lineTo(20f, 5f)
                quadTo(21.5f, 5f, 21.5f, 6.5f)
                lineTo(21.5f, 15.5f)
                quadTo(21.5f, 17f, 20f, 17f)
                lineTo(4f, 17f)
                quadTo(2.5f, 17f, 2.5f, 15.5f)
                lineTo(2.5f, 6.5f)
                quadTo(2.5f, 5f, 4f, 5f)
                close()
                moveTo(12f, 17f); lineTo(12f, 20.5f)
                moveTo(8.5f, 20.5f); lineTo(15.5f, 20.5f)
            }
        }
    }

    val WifiSignal: ImageVector by lazy {
        icon("WifiSignal") {
            path(stroke = stroke, strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round) {
                moveTo(3.5f, 9.5f); quadTo(12f, 2.5f, 20.5f, 9.5f)
                moveTo(6.8f, 13f); quadTo(12f, 8.2f, 17.2f, 13f)
                moveTo(10f, 16.5f); quadTo(12f, 14.5f, 14f, 16.5f)
            }
            path(fill = stroke) {
                moveTo(13.2f, 19.3f)
                arcTo(1.2f, 1.2f, 0f, true, true, 10.8f, 19.3f)
                arcTo(1.2f, 1.2f, 0f, true, true, 13.2f, 19.3f)
                close()
            }
        }
    }

    val PointerArrow: ImageVector by lazy {
        icon("PointerArrow") {
            path(fill = stroke, pathFillType = PathFillType.NonZero) {
                moveTo(6.2f, 3.6f)
                lineTo(6.2f, 19.4f)
                lineTo(10.3f, 15.5f)
                lineTo(13.1f, 20.8f)
                lineTo(15.3f, 19.6f)
                lineTo(12.5f, 14.4f)
                lineTo(18.2f, 14.1f)
                close()
            }
        }
    }

    val DirectTouch: ImageVector by lazy {
        icon("DirectTouch") {
            path(stroke = stroke, strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round) {
                moveTo(12f, 4f); arcTo(8f, 8f, 0f, true, true, 11.99f, 4f)
            }
            path(fill = stroke) {
                moveTo(15f, 12f)
                arcTo(3f, 3f, 0f, true, true, 9f, 12f)
                arcTo(3f, 3f, 0f, true, true, 15f, 12f)
                close()
            }
        }
    }

    val Keyboard: ImageVector by lazy {
        icon("Keyboard") {
            path(stroke = stroke, strokeLineWidth = 1.7f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(4f, 6f); lineTo(20f, 6f)
                quadTo(21.5f, 6f, 21.5f, 7.5f)
                lineTo(21.5f, 16.5f)
                quadTo(21.5f, 18f, 20f, 18f)
                lineTo(4f, 18f)
                quadTo(2.5f, 18f, 2.5f, 16.5f)
                lineTo(2.5f, 7.5f)
                quadTo(2.5f, 6f, 4f, 6f)
                close()
                // Keycaps row 1
                moveTo(6.5f, 10f); lineTo(7.5f, 10f)
                moveTo(10.2f, 10f); lineTo(11.2f, 10f)
                moveTo(13.8f, 10f); lineTo(14.8f, 10f)
                moveTo(17.2f, 10f); lineTo(17.8f, 10f)
                // Spacebar
                moveTo(8f, 14.3f); lineTo(16f, 14.3f)
            }
        }
    }

    val Waveform: ImageVector by lazy {
        icon("Waveform") {
            path(stroke = stroke, strokeLineWidth = 1.95f, strokeLineCap = StrokeCap.Round) {
                moveTo(4.5f, 10f); lineTo(4.5f, 14f)
                moveTo(8.25f, 7f); lineTo(8.25f, 17f)
                moveTo(12f, 4.5f); lineTo(12f, 19.5f)
                moveTo(15.75f, 7.5f); lineTo(15.75f, 16.5f)
                moveTo(19.5f, 10.2f); lineTo(19.5f, 13.8f)
            }
        }
    }

    val WindowStack: ImageVector by lazy {
        icon("WindowStack") {
            path(stroke = stroke, strokeLineWidth = 1.7f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                // Front window card
                moveTo(5f, 7.5f); lineTo(15.5f, 7.5f)
                quadTo(17f, 7.5f, 17f, 9f)
                lineTo(17f, 18.5f)
                quadTo(17f, 20f, 15.5f, 20f)
                lineTo(5f, 20f)
                quadTo(3.5f, 20f, 3.5f, 18.5f)
                lineTo(3.5f, 9f)
                quadTo(3.5f, 7.5f, 5f, 7.5f)
                close()
                // Back stacked card peeking top-right
                moveTo(7.5f, 7.5f); lineTo(7.5f, 5.5f)
                quadTo(7.5f, 4f, 9f, 4f)
                lineTo(19f, 4f)
                quadTo(20.5f, 4f, 20.5f, 5.5f)
                lineTo(20.5f, 15f)
                quadTo(20.5f, 16.5f, 19f, 16.5f)
                lineTo(17f, 16.5f)
            }
        }
    }

    val CommandKey: ImageVector by lazy {
        icon("CommandKey") {
            path(stroke = stroke, strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                // Classic macOS ⌘ cloverleaf
                moveTo(9f, 9f); lineTo(15f, 9f); lineTo(15f, 15f); lineTo(9f, 15f); close()
                moveTo(9f, 9f); lineTo(6.8f, 9f); arcTo(2.3f, 2.3f, 0f, true, true, 9f, 6.8f); lineTo(9f, 9f)
                moveTo(15f, 9f); lineTo(15f, 6.8f); arcTo(2.3f, 2.3f, 0f, true, true, 17.2f, 9f); lineTo(15f, 9f)
                moveTo(15f, 15f); lineTo(17.2f, 15f); arcTo(2.3f, 2.3f, 0f, true, true, 15f, 17.2f); lineTo(15f, 15f)
                moveTo(9f, 15f); lineTo(9f, 17.2f); arcTo(2.3f, 2.3f, 0f, true, true, 6.8f, 15f); lineTo(9f, 15f)
            }
        }
    }

    val ChevronRight: ImageVector by lazy {
        icon("ChevronRight") {
            path(stroke = stroke, strokeLineWidth = 2.0f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(9.5f, 6f); lineTo(15.5f, 12f); lineTo(9.5f, 18f)
            }
        }
    }

    val ChevronLeft: ImageVector by lazy {
        icon("ChevronLeft") {
            path(stroke = stroke, strokeLineWidth = 2.0f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(14.5f, 6f); lineTo(8.5f, 12f); lineTo(14.5f, 18f)
            }
        }
    }

    val ChevronDown: ImageVector by lazy {
        icon("ChevronDown") {
            path(stroke = stroke, strokeLineWidth = 2.0f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(6f, 9.5f); lineTo(12f, 15.5f); lineTo(18f, 9.5f)
            }
        }
    }

    val VolumeOn: ImageVector by lazy {
        icon("VolumeOn") {
            path(stroke = stroke, strokeLineWidth = 1.75f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(4f, 9.5f); lineTo(8f, 9.5f); lineTo(13f, 5.5f); lineTo(13f, 18.5f); lineTo(8f, 14.5f); lineTo(4f, 14.5f); close()
                moveTo(16.2f, 8.8f); quadTo(18.6f, 12f, 16.2f, 15.2f)
                moveTo(18.7f, 6.4f); quadTo(22.2f, 12f, 18.7f, 17.6f)
            }
        }
    }

    val VolumeOff: ImageVector by lazy {
        icon("VolumeOff") {
            path(stroke = stroke, strokeLineWidth = 1.75f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(4f, 9.5f); lineTo(8f, 9.5f); lineTo(13f, 5.5f); lineTo(13f, 18.5f); lineTo(8f, 14.5f); lineTo(4f, 14.5f); close()
                moveTo(16.2f, 9.2f); lineTo(21f, 14.8f)
                moveTo(21f, 9.2f); lineTo(16.2f, 14.8f)
            }
        }
    }

    val UploadFile: ImageVector by lazy {
        icon("UploadFile") {
            path(stroke = stroke, strokeLineWidth = 1.75f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(12f, 15.5f); lineTo(12f, 4.5f)
                moveTo(8f, 8.5f); lineTo(12f, 4.5f); lineTo(16f, 8.5f)
                moveTo(4.5f, 14.5f); lineTo(4.5f, 18f)
                quadTo(4.5f, 19.5f, 6f, 19.5f)
                lineTo(18f, 19.5f)
                quadTo(19.5f, 19.5f, 19.5f, 18f)
                lineTo(19.5f, 14.5f)
            }
        }
    }

    val Lock: ImageVector by lazy {
        icon("Lock") {
            path(stroke = stroke, strokeLineWidth = 1.75f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(7f, 11f); lineTo(17f, 11f)
                quadTo(18.5f, 11f, 18.5f, 12.5f)
                lineTo(18.5f, 19f)
                quadTo(18.5f, 20.5f, 17f, 20.5f)
                lineTo(7f, 20.5f)
                quadTo(5.5f, 20.5f, 5.5f, 19f)
                lineTo(5.5f, 12.5f)
                quadTo(5.5f, 11f, 7f, 11f)
                close()
                moveTo(8.5f, 11f); lineTo(8.5f, 8f)
                arcTo(3.5f, 3.5f, 0f, false, true, 15.5f, 8f)
                lineTo(15.5f, 11f)
            }
        }
    }

    val RotateScreen: ImageVector by lazy {
        icon("RotateScreen") {
            path(stroke = stroke, strokeLineWidth = 1.75f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                // Tilted device frame
                moveTo(10.5f, 4.5f)
                lineTo(19.5f, 13.5f)
                lineTo(13.5f, 19.5f)
                lineTo(4.5f, 10.5f)
                close()
                // Upper-right rotation arc + arrowhead
                moveTo(15.5f, 3.8f)
                arcTo(8.5f, 8.5f, 0f, false, true, 20.2f, 8.5f)
                moveTo(18.2f, 8.5f); lineTo(20.6f, 8.5f); lineTo(20.6f, 6.1f)
                // Lower-left rotation arc + arrowhead
                moveTo(8.5f, 20.2f)
                arcTo(8.5f, 8.5f, 0f, false, true, 3.8f, 15.5f)
                moveTo(5.8f, 15.5f); lineTo(3.4f, 15.5f); lineTo(3.4f, 17.9f)
            }
        }
    }

    val Refresh: ImageVector by lazy {
        icon("Refresh") {
            path(stroke = stroke, strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(19.5f, 12f)
                arcTo(7.5f, 7.5f, 0f, true, true, 17.3f, 6.7f)
                moveTo(19.5f, 4.5f); lineTo(19.5f, 8.5f); lineTo(15.5f, 8.5f)
            }
        }
    }

    val CloseX: ImageVector by lazy {
        icon("CloseX") {
            path(stroke = stroke, strokeLineWidth = 1.95f, strokeLineCap = StrokeCap.Round) {
                moveTo(6.5f, 6.5f); lineTo(17.5f, 17.5f)
                moveTo(17.5f, 6.5f); lineTo(6.5f, 17.5f)
            }
        }
    }

    val QrCode: ImageVector by lazy {
        icon("QrCode") {
            path(stroke = stroke, strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                // Outer viewfinder corners
                moveTo(3.5f, 8f); lineTo(3.5f, 5f); quadTo(3.5f, 3.5f, 5f, 3.5f); lineTo(8f, 3.5f)
                moveTo(16f, 3.5f); lineTo(19f, 3.5f); quadTo(20.5f, 3.5f, 20.5f, 5f); lineTo(20.5f, 8f)
                moveTo(20.5f, 16f); lineTo(20.5f, 19f); quadTo(20.5f, 20.5f, 19f, 20.5f); lineTo(16f, 20.5f)
                moveTo(8f, 20.5f); lineTo(5f, 20.5f); quadTo(3.5f, 20.5f, 3.5f, 19f); lineTo(3.5f, 16f)
                // Inner scan line & finder squares
                moveTo(7.5f, 7.5f); lineTo(10.5f, 7.5f); lineTo(10.5f, 10.5f); lineTo(7.5f, 10.5f); close()
                moveTo(13.5f, 7.5f); lineTo(16.5f, 7.5f); lineTo(16.5f, 10.5f); lineTo(13.5f, 10.5f); close()
                moveTo(7.5f, 13.5f); lineTo(10.5f, 13.5f); lineTo(10.5f, 16.5f); lineTo(7.5f, 16.5f); close()
                moveTo(14f, 14f); lineTo(16.5f, 14f)
                moveTo(16.5f, 16.5f); lineTo(16.5f, 16.6f)
            }
        }
    }

    val Clipboard: ImageVector by lazy {
        icon("Clipboard") {
            path(stroke = stroke, strokeLineWidth = 1.75f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(9f, 4.5f); lineTo(15f, 4.5f)
                quadTo(16f, 4.5f, 16f, 5.5f); lineTo(16f, 6.5f)
                quadTo(16f, 7.5f, 15f, 7.5f); lineTo(9f, 7.5f)
                quadTo(8f, 7.5f, 8f, 6.5f); lineTo(8f, 5.5f)
                quadTo(8f, 4.5f, 9f, 4.5f); close()
                moveTo(16f, 6f); lineTo(18f, 6f)
                quadTo(19.5f, 6f, 19.5f, 7.5f); lineTo(19.5f, 19f)
                quadTo(19.5f, 20.5f, 18f, 20.5f); lineTo(6f, 20.5f)
                quadTo(4.5f, 20.5f, 4.5f, 19f); lineTo(4.5f, 7.5f)
                quadTo(4.5f, 6f, 6f, 6f); lineTo(8f, 6f)
            }
        }
    }

    val ReturnWindows: ImageVector by lazy {
        icon("ReturnWindows") {
            path(stroke = stroke, strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round) {
                moveTo(9f, 7f); lineTo(4.5f, 11.5f); lineTo(9f, 16f)
                moveTo(5.5f, 11.5f); lineTo(15f, 11.5f)
                quadTo(19.5f, 11.5f, 19.5f, 15.5f)
                quadTo(19.5f, 19f, 15.5f, 19f)
                lineTo(11f, 19f)
            }
        }
    }

    val HeartFilled: ImageVector by lazy {
        icon("HeartFilled") {
            path(fill = stroke, pathFillType = PathFillType.NonZero) {
                moveTo(12f, 20.6f)
                curveTo(11.7f, 20.6f, 11.4f, 20.5f, 11.15f, 20.3f)
                curveTo(6.1f, 16.2f, 3f, 13.05f, 3f, 9.1f)
                curveTo(3f, 6.1f, 5.3f, 3.8f, 8.2f, 3.8f)
                curveTo(9.85f, 3.8f, 11.3f, 4.6f, 12f, 5.85f)
                curveTo(12.7f, 4.6f, 14.15f, 3.8f, 15.8f, 3.8f)
                curveTo(18.7f, 3.8f, 21f, 6.1f, 21f, 9.1f)
                curveTo(21f, 13.05f, 17.9f, 16.2f, 12.85f, 20.3f)
                curveTo(12.6f, 20.5f, 12.3f, 20.6f, 12f, 20.6f)
                close()
            }
        }
    }

    val Sparkles: ImageVector by lazy {
        icon("Sparkles") {
            // Primary 4-point star
            path(fill = stroke, pathFillType = PathFillType.NonZero) {
                moveTo(10.5f, 2.5f)
                lineTo(12.35f, 8.65f)
                lineTo(18.5f, 10.5f)
                lineTo(12.35f, 12.35f)
                lineTo(10.5f, 18.5f)
                lineTo(8.65f, 12.35f)
                lineTo(2.5f, 10.5f)
                lineTo(8.65f, 8.65f)
                close()
            }
            // Secondary upper-right sparkle
            path(fill = stroke, pathFillType = PathFillType.NonZero) {
                moveTo(18.2f, 3.2f)
                lineTo(18.95f, 5.45f)
                lineTo(21.2f, 6.2f)
                lineTo(18.95f, 6.95f)
                lineTo(18.2f, 9.2f)
                lineTo(17.45f, 6.95f)
                lineTo(15.2f, 6.2f)
                lineTo(17.45f, 5.45f)
                close()
            }
            // Subtle lower-right twinkle
            path(fill = stroke, pathFillType = PathFillType.NonZero) {
                moveTo(17.6f, 15.2f)
                lineTo(18.25f, 17.15f)
                lineTo(20.2f, 17.8f)
                lineTo(18.25f, 18.45f)
                lineTo(17.6f, 20.4f)
                lineTo(16.95f, 18.45f)
                lineTo(15f, 17.8f)
                lineTo(16.95f, 17.15f)
                close()
            }
        }
    }
}

private val ColophonRose = Color(0xFFDB5466)
private val ColophonAmber = Color(0xFFE09843)
private val ColophonPillBrush = Brush.horizontalGradient(
    colors = listOf(Color(0x18DB5466), Color(0x1AE09843))
)

/**
 * Editorial heart + sparkles colophon pill matching Vela macOS About badge.
 */
@Composable
fun VelaLoveGeminiColophon(
    modifier: Modifier = Modifier,
    textColor: Color = VelaColors.TextSecondary,
    borderColor: Color = VelaColors.Hairline,
    brandAccentColor: Color = ColophonAmber
) {
    val colophonFull = stringResource(R.string.common_colophon_full)
    val colophonParts = colophonFull.split("Gemini", limit = 2)
    val colophonPrefix = colophonParts.getOrElse(0) { "" }.trim()
    val colophonSuffix = colophonParts.getOrElse(1) { "" }.trim()
    Row(
        modifier = modifier
            .clip(CircleShape)
            .background(ColophonPillBrush, CircleShape)
            .border(1.dp, borderColor, CircleShape)
            .padding(horizontal = 12.dp, vertical = 6.dp)
            .clearAndSetSemantics {
                contentDescription = colophonFull
            },
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Icon(
            imageVector = VelaIcons.HeartFilled,
            contentDescription = null,
            tint = ColophonRose,
            modifier = Modifier.size(12.dp)
        )
        Row(
            horizontalArrangement = Arrangement.spacedBy(3.5.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            if (colophonPrefix.isNotEmpty()) {
                Text(
                    text = colophonPrefix,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.Medium,
                    color = textColor
                )
            }
            Text(
                text = "Gemini",
                fontSize = 11.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = brandAccentColor
            )
            if (colophonSuffix.isNotEmpty()) {
                Text(
                    text = colophonSuffix,
                    fontSize = 11.5.sp,
                    fontWeight = FontWeight.Medium,
                    color = textColor
                )
            }
        }
        Icon(
            imageVector = VelaIcons.Sparkles,
            contentDescription = null,
            tint = brandAccentColor.copy(alpha = 0.85f),
            modifier = Modifier.size(12.dp)
        )
    }
}

private data class OrigamiFacet(val color: Color, val points: FloatArray)

private val VelaOrigamiFacets: List<OrigamiFacet> = listOf(
    // Backing silhouettes (eliminate subpixel seams between adjacent origami triangles)
    OrigamiFacet(Color(0xFF17C2D6), floatArrayOf(420f, 178f, 624f, 354f, 754f, 536f, 650f, 672f, 488f, 636f, 334f, 622f, 404f, 376f)),
    OrigamiFacet(Color(0xFF0E88A1), floatArrayOf(224f, 718f, 534f, 728f, 804f, 686f, 706f, 784f, 580f, 814f, 348f, 822f)),
    // 13-facet swept Origami Wing-Sail & Foil (exact coordinates from docs/brand/vela-logo.svg)
    OrigamiFacet(Color(0xFFB4FAFF), floatArrayOf(420f, 178f, 518f, 412f, 404f, 376f)),
    OrigamiFacet(Color(0xFF50E5F2), floatArrayOf(420f, 178f, 624f, 354f, 518f, 412f)),
    OrigamiFacet(Color(0xFF7AF0FA), floatArrayOf(404f, 376f, 518f, 412f, 334f, 622f)),
    OrigamiFacet(Color(0xFF2AD1E3), floatArrayOf(518f, 412f, 560f, 548f, 334f, 622f)),
    OrigamiFacet(Color(0xFF17B5CA), floatArrayOf(518f, 412f, 624f, 354f, 560f, 548f)),
    OrigamiFacet(Color(0xFF0F91AB), floatArrayOf(624f, 354f, 754f, 536f, 560f, 548f)),
    OrigamiFacet(Color(0xFF159FB8), floatArrayOf(334f, 622f, 560f, 548f, 488f, 636f)),
    OrigamiFacet(Color(0xFF0D7991), floatArrayOf(488f, 636f, 560f, 548f, 650f, 672f)),
    OrigamiFacet(Color(0xFF085970), floatArrayOf(560f, 548f, 754f, 536f, 650f, 672f)),
    OrigamiFacet(Color(0xFF6CEBF7), floatArrayOf(224f, 718f, 534f, 728f, 348f, 822f)),
    OrigamiFacet(Color(0xFF1CB8CE), floatArrayOf(534f, 728f, 580f, 814f, 348f, 822f)),
    OrigamiFacet(Color(0xFF118CA6), floatArrayOf(534f, 728f, 804f, 686f, 580f, 814f)),
    OrigamiFacet(Color(0xFF08576E), floatArrayOf(804f, 686f, 706f, 784f, 580f, 814f))
)

/**
 * Official Vela Brand Mark: Deep Abyssal Teal (#052028) rounded tile + 13-facet Cyan Origami Wing-Sail.
 */
@Composable
fun VelaBrandMark(
    size: Dp,
    modifier: Modifier = Modifier,
    showTileBackground: Boolean = true
) {
    val shape = RoundedCornerShape(size * 0.24f)
    val tileModifier = if (showTileBackground) {
        modifier
            .size(size)
            .clip(shape)
            .background(Color(0xFF052028))
            .border(0.75.dp, Color(0x336CEBF7), shape)
    } else {
        modifier.size(size)
    }
    Box(modifier = tileModifier) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val scaleX = this.size.width / 824f
            val scaleY = this.size.height / 824f
            val path = Path()
            for (facet in VelaOrigamiFacets) {
                val pts = facet.points
                path.reset()
                path.moveTo((pts[0] - 100f) * scaleX, (pts[1] - 100f) * scaleY)
                var i = 2
                while (i < pts.size) {
                    path.lineTo((pts[i] - 100f) * scaleX, (pts[i + 1] - 100f) * scaleY)
                    i += 2
                }
                path.close()
                drawPath(path = path, color = facet.color)
            }
        }
    }
}
