package app.vela.android.ui

import org.json.JSONObject

/**
 * Face & shoulder button glyph style for the virtual gamepad overlay.
 */
enum class VirtualGamepadGlyphStyle {
    XBOX,
    PLAYSTATION;

    val southLabel: String
        get() = when (this) {
            XBOX -> "A"
            PLAYSTATION -> "×"
        }

    val eastLabel: String
        get() = when (this) {
            XBOX -> "B"
            PLAYSTATION -> "○"
        }

    val westLabel: String
        get() = when (this) {
            XBOX -> "X"
            PLAYSTATION -> "□"
        }

    val northLabel: String
        get() = when (this) {
            XBOX -> "Y"
            PLAYSTATION -> "△"
        }

    val leftBumperLabel: String
        get() = when (this) {
            XBOX -> "LB"
            PLAYSTATION -> "L1"
        }

    val rightBumperLabel: String
        get() = when (this) {
            XBOX -> "RB"
            PLAYSTATION -> "R1"
        }

    val leftTriggerLabel: String
        get() = when (this) {
            XBOX -> "LT"
            PLAYSTATION -> "L2"
        }

    val rightTriggerLabel: String
        get() = when (this) {
            XBOX -> "RT"
            PLAYSTATION -> "R2"
        }

    val backLabel: String
        get() = when (this) {
            XBOX -> "View"
            PLAYSTATION -> "Create"
        }

    val startLabel: String
        get() = when (this) {
            XBOX -> "Menu"
            PLAYSTATION -> "Options"
        }

    val touchpadLabel: String?
        get() = when (this) {
            XBOX -> null
            PLAYSTATION -> "Touchpad"
        }

    companion object {
        fun fromNameOrDefault(
            name: String?,
            default: VirtualGamepadGlyphStyle = XBOX
        ): VirtualGamepadGlyphStyle =
            entries.firstOrNull { it.name.equals(name, ignoreCase = true) } ?: default
    }
}

/**
 * Right-half camera/aim interaction model.
 */
enum class VirtualRightZoneMode {
    /** Dragging unoccupied right-side space smoothly drives virtual right stick (ideal for GTA/TPS camera). */
    SWIPE_LOOK,

    /** Classic floating right thumbstick. */
    TWIN_STICK;

    companion object {
        fun fromNameOrDefault(
            name: String?,
            default: VirtualRightZoneMode = TWIN_STICK
        ): VirtualRightZoneMode =
            entries.firstOrNull { it.name.equals(name, ignoreCase = true) } ?: default
    }
}

/**
 * Draggable control clusters in the virtual gamepad overlay.
 */
enum class VirtualGamepadControlId {
    LEFT_STICK,
    DPAD,
    FACE_CLUSTER,
    RIGHT_STICK,
    LEFT_SHOULDERS,
    RIGHT_SHOULDERS,
    CENTER_BAR;

    companion object {
        fun fromNameOrNull(name: String?): VirtualGamepadControlId? =
            entries.firstOrNull { it.name.equals(name, ignoreCase = true) }
    }
}

/**
 * Screen-normalized anchor `(x, y)` clamped to Android safe margins `[0.04f, 0.96f]` x `[0.08f, 0.92f]`
 * to stay clear of Android edge-back gesture zones and the top status bar.
 */
data class NormalizedAnchor(
    val x: Float,
    val y: Float
) {
    fun clamped(): NormalizedAnchor = clamped(x, y)

    fun toJson(): JSONObject {
        val safe = clamped()
        return JSONObject().apply {
            put(KEY_X, safe.x.toDouble())
            put(KEY_Y, safe.y.toDouble())
        }
    }

    companion object {
        const val MIN_X = 0.04f
        const val MAX_X = 0.96f
        const val MIN_Y = 0.08f
        const val MAX_Y = 0.92f
        private const val KEY_X = "x"
        private const val KEY_Y = "y"

        fun clamped(x: Float, y: Float): NormalizedAnchor {
            val safeX = if (x.isFinite()) x.coerceIn(MIN_X, MAX_X) else 0.5f
            val safeY = if (y.isFinite()) y.coerceIn(MIN_Y, MAX_Y) else 0.5f
            return NormalizedAnchor(safeX, safeY)
        }

        fun fromJson(json: JSONObject?, fallback: NormalizedAnchor): NormalizedAnchor {
            if (json == null) return fallback.clamped()
            val rawX = json.optDouble(KEY_X, Double.NaN).toFloat()
            val rawY = json.optDouble(KEY_Y, Double.NaN).toFloat()
            if (!rawX.isFinite() || !rawY.isFinite()) return fallback.clamped()
            return clamped(rawX, rawY)
        }
    }
}

/**
 * Per-orientation layout map for all draggable virtual gamepad control clusters.
 */
data class VirtualGamepadLayout(
    val anchors: Map<VirtualGamepadControlId, NormalizedAnchor>
) {
    fun anchorFor(
        id: VirtualGamepadControlId,
        fallback: VirtualGamepadLayout = defaultLandscape()
    ): NormalizedAnchor {
        val raw = anchors[id] ?: fallback.anchors[id] ?: NormalizedAnchor(0.5f, 0.5f)
        return raw.clamped()
    }

    fun withAnchor(id: VirtualGamepadControlId, anchor: NormalizedAnchor): VirtualGamepadLayout =
        copy(anchors = anchors + (id to anchor.clamped()))

    fun sanitized(fallback: VirtualGamepadLayout = defaultLandscape()): VirtualGamepadLayout {
        val clean = LinkedHashMap<VirtualGamepadControlId, NormalizedAnchor>(VirtualGamepadControlId.entries.size)
        for (id in VirtualGamepadControlId.entries) {
            clean[id] = anchorFor(id, fallback)
        }
        return VirtualGamepadLayout(clean)
    }

    fun toJson(): JSONObject {
        val root = JSONObject()
        val safe = sanitized()
        for ((id, anchor) in safe.anchors) {
            root.put(id.name, anchor.toJson())
        }
        return root
    }

    fun toJsonString(): String = toJson().toString()

    companion object {
        fun defaultLandscape(): VirtualGamepadLayout = VirtualGamepadLayout(
            mapOf(
                VirtualGamepadControlId.LEFT_SHOULDERS to NormalizedAnchor.clamped(0.13f, 0.15f),
                VirtualGamepadControlId.RIGHT_SHOULDERS to NormalizedAnchor.clamped(0.87f, 0.15f),
                VirtualGamepadControlId.LEFT_STICK to NormalizedAnchor.clamped(0.14f, 0.68f),
                VirtualGamepadControlId.DPAD to NormalizedAnchor.clamped(0.29f, 0.79f),
                VirtualGamepadControlId.FACE_CLUSTER to NormalizedAnchor.clamped(0.88f, 0.55f),
                VirtualGamepadControlId.RIGHT_STICK to NormalizedAnchor.clamped(0.74f, 0.72f),
                VirtualGamepadControlId.CENTER_BAR to NormalizedAnchor.clamped(0.50f, 0.89f)
            )
        )

        fun defaultPortrait(): VirtualGamepadLayout = VirtualGamepadLayout(
            mapOf(
                VirtualGamepadControlId.LEFT_SHOULDERS to NormalizedAnchor.clamped(0.18f, 0.50f),
                VirtualGamepadControlId.RIGHT_SHOULDERS to NormalizedAnchor.clamped(0.82f, 0.50f),
                VirtualGamepadControlId.CENTER_BAR to NormalizedAnchor.clamped(0.50f, 0.57f),
                VirtualGamepadControlId.LEFT_STICK to NormalizedAnchor.clamped(0.22f, 0.70f),
                VirtualGamepadControlId.FACE_CLUSTER to NormalizedAnchor.clamped(0.78f, 0.70f),
                VirtualGamepadControlId.DPAD to NormalizedAnchor.clamped(0.24f, 0.86f),
                VirtualGamepadControlId.RIGHT_STICK to NormalizedAnchor.clamped(0.76f, 0.86f)
            )
        )

        fun fromJson(
            json: JSONObject?,
            fallback: VirtualGamepadLayout = defaultLandscape()
        ): VirtualGamepadLayout {
            val base = fallback.sanitized(fallback)
            if (json == null) return base
            val parsed = LinkedHashMap<VirtualGamepadControlId, NormalizedAnchor>(VirtualGamepadControlId.entries.size)
            for (id in VirtualGamepadControlId.entries) {
                val defaultAnchor = base.anchorFor(id, base)
                val obj = json.optJSONObject(id.name)
                parsed[id] = NormalizedAnchor.fromJson(obj, defaultAnchor)
            }
            return VirtualGamepadLayout(parsed)
        }

        fun fromJson(
            raw: String?,
            fallback: VirtualGamepadLayout = defaultLandscape()
        ): VirtualGamepadLayout {
            if (raw.isNullOrBlank()) return fallback.sanitized(fallback)
            return try {
                fromJson(JSONObject(raw), fallback)
            } catch (_: Throwable) {
                fallback.sanitized(fallback)
            }
        }
    }
}

/**
 * Persistent configuration for Vela's mobile-first virtual gamepad overlay.
 */
data class VirtualGamepadConfig(
    val glyphStyle: VirtualGamepadGlyphStyle = VirtualGamepadGlyphStyle.XBOX,
    val rightZoneMode: VirtualRightZoneMode = VirtualRightZoneMode.TWIN_STICK,
    val opacity: Float = DEFAULT_OPACITY,
    val scale: Float = DEFAULT_SCALE,
    val lookSensitivity: Float = DEFAULT_LOOK_SENSITIVITY,
    val showDpad: Boolean = true,
    val hapticOnPress: Boolean = true,
    val enableThrottleLockToggle: Boolean = true,
    val landscapeLayout: VirtualGamepadLayout = VirtualGamepadLayout.defaultLandscape(),
    val portraitLayout: VirtualGamepadLayout = VirtualGamepadLayout.defaultPortrait()
) {
    fun sanitized(): VirtualGamepadConfig = copy(
        opacity = sanitizeOpacity(opacity),
        scale = sanitizeScale(scale),
        lookSensitivity = sanitizeLookSensitivity(lookSensitivity),
        landscapeLayout = landscapeLayout.sanitized(VirtualGamepadLayout.defaultLandscape()),
        portraitLayout = portraitLayout.sanitized(VirtualGamepadLayout.defaultPortrait())
    )

    fun activeLayout(isLandscape: Boolean): VirtualGamepadLayout =
        if (isLandscape) {
            landscapeLayout.sanitized(VirtualGamepadLayout.defaultLandscape())
        } else {
            portraitLayout.sanitized(VirtualGamepadLayout.defaultPortrait())
        }

    fun withUpdatedAnchor(
        isLandscape: Boolean,
        controlId: VirtualGamepadControlId,
        anchor: NormalizedAnchor
    ): VirtualGamepadConfig {
        val clean = sanitized()
        return if (isLandscape) {
            clean.copy(landscapeLayout = clean.landscapeLayout.withAnchor(controlId, anchor))
        } else {
            clean.copy(portraitLayout = clean.portraitLayout.withAnchor(controlId, anchor))
        }
    }

    fun withResetLayout(isLandscape: Boolean): VirtualGamepadConfig {
        val clean = sanitized()
        return if (isLandscape) {
            clean.copy(landscapeLayout = VirtualGamepadLayout.defaultLandscape())
        } else {
            clean.copy(portraitLayout = VirtualGamepadLayout.defaultPortrait())
        }
    }

    fun toJson(): JSONObject {
        val safe = sanitized()
        return JSONObject().apply {
            put(KEY_GLYPH_STYLE, safe.glyphStyle.name)
            put(KEY_RIGHT_ZONE_MODE, safe.rightZoneMode.name)
            put(KEY_OPACITY, safe.opacity.toDouble())
            put(KEY_SCALE, safe.scale.toDouble())
            put(KEY_LOOK_SENSITIVITY, safe.lookSensitivity.toDouble())
            put(KEY_SHOW_DPAD, safe.showDpad)
            put(KEY_HAPTIC_ON_PRESS, safe.hapticOnPress)
            put(KEY_ENABLE_THROTTLE_LOCK, safe.enableThrottleLockToggle)
            put(KEY_LANDSCAPE_LAYOUT, safe.landscapeLayout.toJson())
            put(KEY_PORTRAIT_LAYOUT, safe.portraitLayout.toJson())
        }
    }

    fun toJsonString(): String = toJson().toString()

    companion object {
        const val MIN_OPACITY = 0.10f
        const val MAX_OPACITY = 1.00f
        const val DEFAULT_OPACITY = 0.50f

        const val MIN_SCALE = 0.75f
        const val MAX_SCALE = 1.35f
        const val DEFAULT_SCALE = 1.0f

        const val MIN_LOOK_SENSITIVITY = 0.5f
        const val MAX_LOOK_SENSITIVITY = 2.0f
        const val DEFAULT_LOOK_SENSITIVITY = 1.0f

        val DEFAULT = VirtualGamepadConfig()

        private const val KEY_GLYPH_STYLE = "glyphStyle"
        private const val KEY_RIGHT_ZONE_MODE = "rightZoneMode"
        private const val KEY_OPACITY = "opacity"
        private const val KEY_SCALE = "scale"
        private const val KEY_LOOK_SENSITIVITY = "lookSensitivity"
        private const val KEY_SHOW_DPAD = "showDpad"
        private const val KEY_HAPTIC_ON_PRESS = "hapticOnPress"
        private const val KEY_ENABLE_THROTTLE_LOCK = "enableThrottleLockToggle"
        private const val KEY_LANDSCAPE_LAYOUT = "landscapeLayout"
        private const val KEY_PORTRAIT_LAYOUT = "portraitLayout"

        fun sanitizeOpacity(value: Float): Float =
            if (value.isFinite()) value.coerceIn(MIN_OPACITY, MAX_OPACITY) else DEFAULT_OPACITY

        fun sanitizeScale(value: Float): Float =
            if (value.isFinite()) value.coerceIn(MIN_SCALE, MAX_SCALE) else DEFAULT_SCALE

        fun sanitizeLookSensitivity(value: Float): Float =
            if (value.isFinite()) value.coerceIn(MIN_LOOK_SENSITIVITY, MAX_LOOK_SENSITIVITY) else DEFAULT_LOOK_SENSITIVITY

        fun fromJson(json: JSONObject?): VirtualGamepadConfig {
            if (json == null) return DEFAULT
            return VirtualGamepadConfig(
                glyphStyle = VirtualGamepadGlyphStyle.fromNameOrDefault(
                    json.opt(KEY_GLYPH_STYLE) as? String,
                    DEFAULT.glyphStyle
                ),
                rightZoneMode = VirtualRightZoneMode.fromNameOrDefault(
                    json.opt(KEY_RIGHT_ZONE_MODE) as? String,
                    DEFAULT.rightZoneMode
                ),
                opacity = sanitizeOpacity(optFiniteFloat(json, KEY_OPACITY, DEFAULT_OPACITY)),
                scale = sanitizeScale(optFiniteFloat(json, KEY_SCALE, DEFAULT_SCALE)),
                lookSensitivity = sanitizeLookSensitivity(
                    optFiniteFloat(json, KEY_LOOK_SENSITIVITY, DEFAULT_LOOK_SENSITIVITY)
                ),
                showDpad = optStrictBoolean(json, KEY_SHOW_DPAD, DEFAULT.showDpad),
                hapticOnPress = optStrictBoolean(json, KEY_HAPTIC_ON_PRESS, DEFAULT.hapticOnPress),
                enableThrottleLockToggle = optStrictBoolean(
                    json,
                    KEY_ENABLE_THROTTLE_LOCK,
                    DEFAULT.enableThrottleLockToggle
                ),
                landscapeLayout = VirtualGamepadLayout.fromJson(
                    json.optJSONObject(KEY_LANDSCAPE_LAYOUT),
                    VirtualGamepadLayout.defaultLandscape()
                ),
                portraitLayout = VirtualGamepadLayout.fromJson(
                    json.optJSONObject(KEY_PORTRAIT_LAYOUT),
                    VirtualGamepadLayout.defaultPortrait()
                )
            ).sanitized()
        }

        fun fromJson(raw: String?): VirtualGamepadConfig {
            if (raw.isNullOrBlank()) return DEFAULT
            return try {
                fromJson(JSONObject(raw))
            } catch (_: Throwable) {
                DEFAULT
            }
        }

        private fun optFiniteFloat(json: JSONObject, key: String, fallback: Float): Float {
            if (!json.has(key) || json.isNull(key)) return fallback
            val raw = json.opt(key)
            val parsed = when (raw) {
                is Number -> raw.toFloat()
                is String -> raw.toFloatOrNull() ?: fallback
                else -> fallback
            }
            return if (parsed.isFinite()) parsed else fallback
        }

        private fun optStrictBoolean(json: JSONObject, key: String, fallback: Boolean): Boolean {
            if (!json.has(key) || json.isNull(key)) return fallback
            return when (val raw = json.opt(key)) {
                is Boolean -> raw
                is String -> when (raw.lowercase()) {
                    "true" -> true
                    "false" -> false
                    else -> fallback
                }
                else -> fallback
            }
        }
    }
}
