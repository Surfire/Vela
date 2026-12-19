package app.vela.android.session

/**
 * Display auto-follow state for Mobile Vela Live within a single connected host.
 */
enum class AgentDisplayFollowMode {
    INACTIVE,
    FOLLOWING,
    LOCKED_BY_USER
}

/**
 * 2.5s auto-expiring action banner shown when AI switches the active display while following.
 */
data class AutoFollowBanner(
    val targetDisplayId: String,
    val targetLabel: String,
    val previousDisplayId: String?,
    val message: String,
    val createdAtMs: Long,
    val expiresAtMs: Long
)

/**
 * Deterministic side-effect actions emitted by [AgentDisplayFollowPolicy].
 */
sealed interface AgentDisplayFollowAction {
    data class SwitchTo(val displayId: String) : AgentDisplayFollowAction
    data class NotifyHostFollow(val followAgentDisplay: Boolean) : AgentDisplayFollowAction
}

/**
 * Immutable snapshot of [AgentDisplayFollowPolicy] state.
 */
data class AgentDisplayFollowState(
    val mode: AgentDisplayFollowMode = AgentDisplayFollowMode.INACTIVE,
    val boundHostId: String? = null,
    val previousUserDisplayId: String? = null,
    val lastAgentDisplayId: String? = null,
    val lastAgentDisplayLabel: String = "",
    val activeBanner: AutoFollowBanner? = null
)

/**
 * Pure JVM-testable deterministic state machine governing Mobile Vela Live auto-follow display
 * switching for ONE connected host (`INACTIVE` / `FOLLOWING` / `LOCKED_BY_USER`).
 *
 * Guarantees:
 * - Strictly scoped to a single connected `hostId` — never triggers cross-host switches.
 * - Human-first anti-tug-of-war: any manual display switch by the user while `FOLLOWING`
 *   immediately transitions to `LOCKED_BY_USER` and notifies the host (`follow_agent_display=false`).
 * - While `LOCKED_BY_USER`, agent display updates record `lastAgentDisplayId` for badges/resume
 *   ONLY and never hijack the user's viewed display.
 */
class AgentDisplayFollowPolicy(
    private val undoBannerDurationMs: Long = DEFAULT_UNDO_BANNER_DURATION_MS
) {
    private var state = AgentDisplayFollowState()

    val current: AgentDisplayFollowState
        @Synchronized get() = state

    val mode: AgentDisplayFollowMode
        @Synchronized get() = state.mode

    @Synchronized
    fun onLiveStarted(
        currentDisplayId: String,
        hostId: String = DEFAULT_HOST_ID
    ): AgentDisplayFollowState {
        val cleanHost = hostId.trim().ifEmpty { DEFAULT_HOST_ID }
        val cleanDisplay = currentDisplayId.trim().takeIf { it.isNotEmpty() }
        state = AgentDisplayFollowState(
            mode = AgentDisplayFollowMode.FOLLOWING,
            boundHostId = cleanHost,
            previousUserDisplayId = null,
            lastAgentDisplayId = cleanDisplay,
            lastAgentDisplayLabel = "",
            activeBanner = null
        )
        return state
    }

    @Synchronized
    fun onAgentDisplayChanged(
        displayId: String,
        label: String,
        currentDisplayId: String,
        nowMs: Long = 0L,
        hostId: String = state.boundHostId ?: DEFAULT_HOST_ID
    ): List<AgentDisplayFollowAction> {
        if (state.mode == AgentDisplayFollowMode.INACTIVE) return emptyList()
        val cleanHost = hostId.trim().ifEmpty { DEFAULT_HOST_ID }
        if (state.boundHostId != null && state.boundHostId != cleanHost) {
            return emptyList()
        }
        val cleanDisplay = displayId.trim()
        if (cleanDisplay.isEmpty()) return emptyList()
        val cleanLabel = label.trim().ifEmpty { cleanDisplay }
        val cleanCurrent = currentDisplayId.trim()

        if (state.mode == AgentDisplayFollowMode.LOCKED_BY_USER) {
            state = state.copy(
                lastAgentDisplayId = cleanDisplay,
                lastAgentDisplayLabel = cleanLabel
            )
            return emptyList()
        }

        // FOLLOWING mode
        if (cleanDisplay != cleanCurrent) {
            val prevId = cleanCurrent.takeIf { it.isNotEmpty() }
            val banner = AutoFollowBanner(
                targetDisplayId = cleanDisplay,
                targetLabel = cleanLabel,
                previousDisplayId = prevId,
                message = "已跟随 AI 切至 $cleanLabel",
                createdAtMs = nowMs,
                expiresAtMs = nowMs + undoBannerDurationMs.coerceAtLeast(1L)
            )
            state = state.copy(
                previousUserDisplayId = prevId,
                lastAgentDisplayId = cleanDisplay,
                lastAgentDisplayLabel = cleanLabel,
                activeBanner = banner
            )
            return listOf(AgentDisplayFollowAction.SwitchTo(cleanDisplay))
        }

        state = state.copy(
            lastAgentDisplayId = cleanDisplay,
            lastAgentDisplayLabel = cleanLabel
        )
        return emptyList()
    }

    @Synchronized
    fun onUserManualDisplaySwitch(
        newDisplayId: String,
        hostId: String = state.boundHostId ?: DEFAULT_HOST_ID
    ): List<AgentDisplayFollowAction> {
        if (state.mode == AgentDisplayFollowMode.INACTIVE) return emptyList()
        val cleanHost = hostId.trim().ifEmpty { DEFAULT_HOST_ID }
        if (state.boundHostId != null && state.boundHostId != cleanHost) {
            return emptyList()
        }
        val wasFollowing = state.mode == AgentDisplayFollowMode.FOLLOWING
        state = state.copy(
            mode = AgentDisplayFollowMode.LOCKED_BY_USER,
            previousUserDisplayId = null,
            activeBanner = null
        )
        return if (wasFollowing) {
            listOf(AgentDisplayFollowAction.NotifyHostFollow(false))
        } else {
            emptyList()
        }
    }

    @Synchronized
    fun onUndoAutoFollow(
        hostId: String = state.boundHostId ?: DEFAULT_HOST_ID
    ): List<AgentDisplayFollowAction> {
        if (state.mode == AgentDisplayFollowMode.INACTIVE) return emptyList()
        val cleanHost = hostId.trim().ifEmpty { DEFAULT_HOST_ID }
        if (state.boundHostId != null && state.boundHostId != cleanHost) {
            return emptyList()
        }
        val revertTo = state.previousUserDisplayId?.trim()?.takeIf { it.isNotEmpty() }
        state = state.copy(
            mode = AgentDisplayFollowMode.LOCKED_BY_USER,
            previousUserDisplayId = null,
            activeBanner = null
        )
        return buildList {
            if (revertTo != null) {
                add(AgentDisplayFollowAction.SwitchTo(revertTo))
            }
            add(AgentDisplayFollowAction.NotifyHostFollow(false))
        }
    }

    @Synchronized
    fun onResumeFollowing(
        currentDisplayId: String = "",
        hostId: String = state.boundHostId ?: DEFAULT_HOST_ID
    ): List<AgentDisplayFollowAction> {
        if (state.mode == AgentDisplayFollowMode.INACTIVE) return emptyList()
        val cleanHost = hostId.trim().ifEmpty { DEFAULT_HOST_ID }
        if (state.boundHostId != null && state.boundHostId != cleanHost) {
            return emptyList()
        }
        val cleanCurrent = currentDisplayId.trim()
        val target = state.lastAgentDisplayId?.trim()?.takeIf { it.isNotEmpty() }
        state = state.copy(
            mode = AgentDisplayFollowMode.FOLLOWING,
            previousUserDisplayId = null,
            activeBanner = null
        )
        return buildList {
            add(AgentDisplayFollowAction.NotifyHostFollow(true))
            if (target != null && target != cleanCurrent) {
                add(AgentDisplayFollowAction.SwitchTo(target))
            }
        }
    }

    /**
     * Records an auto-follow undo banner when the host pushed `HostDisplaysUpdate` ahead of
     * `LiveSessionEvent("active_display")` while in `FOLLOWING` mode.
     */
    @Synchronized
    fun recordHostPushedSwitch(
        targetDisplayId: String,
        targetLabel: String,
        previousDisplayId: String,
        nowMs: Long,
        hostId: String = state.boundHostId ?: DEFAULT_HOST_ID
    ): Boolean {
        if (state.mode != AgentDisplayFollowMode.FOLLOWING) return false
        val cleanHost = hostId.trim().ifEmpty { DEFAULT_HOST_ID }
        if (state.boundHostId != null && state.boundHostId != cleanHost) return false
        val cleanTarget = targetDisplayId.trim()
        val cleanPrev = previousDisplayId.trim()
        if (cleanTarget.isEmpty() || cleanPrev.isEmpty() || cleanTarget == cleanPrev) return false
        val cleanLabel = targetLabel.trim().ifEmpty { cleanTarget }
        state = state.copy(
            previousUserDisplayId = cleanPrev,
            lastAgentDisplayId = cleanTarget,
            lastAgentDisplayLabel = cleanLabel,
            activeBanner = AutoFollowBanner(
                targetDisplayId = cleanTarget,
                targetLabel = cleanLabel,
                previousDisplayId = cleanPrev,
                message = "已跟随 AI 切至 $cleanLabel",
                createdAtMs = nowMs,
                expiresAtMs = nowMs + undoBannerDurationMs.coerceAtLeast(1L)
            )
        )
        return true
    }

    @Synchronized
    fun expireBannerIfNeeded(nowMs: Long): Boolean {
        val banner = state.activeBanner ?: return false
        if (nowMs < banner.expiresAtMs) return false
        state = state.copy(activeBanner = null)
        return true
    }

    @Synchronized
    fun onLiveStoppedOrDisconnected(): AgentDisplayFollowState {
        state = AgentDisplayFollowState()
        return state
    }

    companion object {
        const val DEFAULT_UNDO_BANNER_DURATION_MS: Long = 2_500L
        const val DEFAULT_HOST_ID: String = "__default_host__"
    }
}
