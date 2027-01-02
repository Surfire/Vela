package app.vela.android.prefs

import android.content.Context
import androidx.annotation.StringRes
import app.vela.android.R
import app.vela.android.transport.DiscoveredVelaHost

/**
 * Honest Home-screen reachability & action status for a saved host.
 *
 * Invariant: a cached preview thumbnail NEVER implies [ONLINE_LAN] or live reachability.
 */
enum class HomeHostStatus {
    ONLINE_LAN,
    HOST_LOCKED,
    NEEDS_REPAIR,
    OFFLINE,
    STANDBY_PAIRED
}

/**
 * Distinct Home primary CTA action intent for a saved host.
 */
enum class HomeHostPrimaryAction {
    RESUME_SESSION,
    UNLOCK_AND_RESUME,
    RETRY_CONNECT,
    REPAIR_QR_SCAN
}

/**
 * Display label for the last-used screen on a host: either a host-reported literal name
 * (e.g. `"Studio Display"`) or a localized `@StringRes` fallback (e.g. virtual/primary display).
 */
sealed class HomeDisplayLabel {
    data class Literal(val text: String) : HomeDisplayLabel()
    data class Resource(@StringRes val resId: Int) : HomeDisplayLabel()

    fun resolve(context: Context): String = when (this) {
        is Literal -> text
        is Resource -> context.getString(resId)
    }
}

/**
 * Pure JVM-testable view model for one saved host card on the Home screen.
 * Carries `@StringRes` identifiers so UI layers resolve localized text through Android resources.
 */
data class HomeHostCardModel(
    val host: SavedVelaHost,
    val status: HomeHostStatus,
    val primaryAction: HomeHostPrimaryAction,
    val resumeHostName: String,
    val lastDisplayLabel: HomeDisplayLabel?,
    @StringRes val primaryButtonLabelRes: Int?,
    @StringRes val secondaryButtonLabelRes: Int,
    @StringRes val statusBadgeLabelRes: Int,
    @StringRes val previewBadgeLabelRes: Int?,
    val isLiveLanOnline: Boolean
) {
    fun resolveResumeHeadline(context: Context): String {
        val lastScreen = lastDisplayLabel?.resolve(context)?.takeIf { it.isNotBlank() }
        return if (lastScreen != null) {
            context.getString(R.string.home_resume_headline_with_screen, resumeHostName, lastScreen)
        } else {
            context.getString(R.string.home_resume_headline_host_only, resumeHostName)
        }
    }

    fun resolvePrimaryButtonLabel(context: Context): String =
        primaryButtonLabelRes?.let { context.getString(it) } ?: resolveResumeHeadline(context)

    fun resolveSecondaryButtonLabel(context: Context): String =
        context.getString(secondaryButtonLabelRes)

    fun resolveStatusBadgeLabel(context: Context): String =
        context.getString(statusBadgeLabelRes)

    fun resolvePreviewBadgeLabel(context: Context): String =
        previewBadgeLabelRes?.let { context.getString(it) } ?: ""
}

/**
 * Ordered Home host hierarchy: prominent 1-tap resume hero host + remaining saved hosts sorted by
 * most recently used (`lastConnectedMs` descending).
 */
data class HomeHostOrdering(
    val heroHost: SavedVelaHost?,
    val remainingHosts: List<SavedVelaHost>,
    val allOrderedHosts: List<SavedVelaHost>
)

/**
 * Pure JVM-testable Home hierarchy and host status classification rules.
 */
object HomeHostHierarchy {
    const val OUTCOME_OK = "ok"
    const val OUTCOME_OFFLINE = "offline"
    const val OUTCOME_LOCKED = "locked"
    const val OUTCOME_AUTH_REJECTED = "auth_rejected"

    @StringRes
    val DISCOVERED_REQUIRES_QR_LABEL_RES: Int = R.string.home_discovered_requires_qr

    /**
     * Orders saved hosts by most recently used (`lastConnectedMs` descending, breaking ties by
     * host name and id).
     *
     * When [explicitSelectedHostId] matches a saved host AND differs from the MRU host ONLY because
     * the user explicitly tapped another host during the current Home session (`preferExplicitSelection = true`),
     * promotes that tapped host to [HomeHostOrdering.heroHost] while keeping [HomeHostOrdering.remainingHosts]
     * strictly sorted by MRU descending. On fresh launch / return from session (`preferExplicitSelection = false`),
     * the most recently used host is always the prominent 1-tap resume hero!
     */
    fun orderHostsForResume(
        hosts: List<SavedVelaHost>,
        explicitSelectedHostId: String? = null,
        preferExplicitSelection: Boolean = false
    ): HomeHostOrdering {
        if (hosts.isEmpty()) {
            return HomeHostOrdering(
                heroHost = null,
                remainingHosts = emptyList(),
                allOrderedHosts = emptyList()
            )
        }
        val mruSorted = hosts.sortedWith(
            compareByDescending<SavedVelaHost> { it.lastConnectedMs }
                .thenByDescending { it.id == explicitSelectedHostId }
                .thenBy(String.CASE_INSENSITIVE_ORDER) { it.name }
                .thenBy { it.id }
        )
        val hero = if (preferExplicitSelection && !explicitSelectedHostId.isNullOrBlank()) {
            mruSorted.firstOrNull { it.id == explicitSelectedHostId } ?: mruSorted.first()
        } else {
            mruSorted.first()
        }
        val remaining = mruSorted.filter { it.id != hero.id }
        return HomeHostOrdering(
            heroHost = hero,
            remainingHosts = remaining,
            allOrderedHosts = listOf(hero) + remaining
        )
    }

    /**
     * Resolves a last-display label for [host], returning `null` when unknown so the
     * hero falls back cleanly to host-only resume text.
     */
    fun resolveLastDisplayLabel(host: SavedVelaHost): HomeDisplayLabel? {
        val explicit = host.lastDisplayName.trim()
        if (explicit.isNotEmpty()) return HomeDisplayLabel.Literal(explicit)
        return when (host.preferredDisplayTarget?.trim()?.lowercase()) {
            "virtual" -> HomeDisplayLabel.Resource(R.string.common_virtual_display)
            "primary" -> HomeDisplayLabel.Resource(R.string.common_primary_display)
            null, "" -> null
            else -> HomeDisplayLabel.Literal(host.preferredDisplayTarget.trim())
        }
    }

    /**
     * Formats the 1-tap resume hero headline using Android string resources.
     */
    fun formatResumeHeadline(context: Context, host: SavedVelaHost): String {
        val cleanName = host.name.trim().ifEmpty { "My Computer" }
        val lastScreen = resolveLastDisplayLabel(host)?.resolve(context)?.takeIf { it.isNotBlank() }
        return if (lastScreen != null) {
            context.getString(R.string.home_resume_headline_with_screen, cleanName, lastScreen)
        } else {
            context.getString(R.string.home_resume_headline_host_only, cleanName)
        }
    }

    /**
     * Returns whether [host] is currently seen alive on the local network via mDNS discovery.
     */
    fun isDiscoveredLiveOnLan(
        host: SavedVelaHost,
        discoveredHosts: List<DiscoveredVelaHost>
    ): Boolean = discoveredHosts.any { disc ->
        disc.matchesSavedFingerprint(host.fingerprint) ||
            (disc.lanIp.isNotBlank() && host.lanIp.isNotBlank() && disc.lanIp == host.lanIp && disc.port == host.port)
    }

    /**
     * Resolves honest reachability status, primary/secondary actions, and historical preview
     * labeling resource IDs for [host]. Never treats [hasCachedPreview] as proof that [host] is online.
     */
    fun resolveHostCard(
        host: SavedVelaHost,
        discoveredHosts: List<DiscoveredVelaHost>,
        hasCachedPreview: Boolean = false
    ): HomeHostCardModel {
        val liveOnLan = isDiscoveredLiveOnLan(host, discoveredHosts)
        val outcome = host.lastSessionOutcome.trim().lowercase()
        val resumeHostName = host.name.trim().ifEmpty { "My Computer" }
        val lastDisplayLabel = resolveLastDisplayLabel(host)

        val status = when {
            outcome == OUTCOME_AUTH_REJECTED || !host.hasAnyEndpoint -> HomeHostStatus.NEEDS_REPAIR
            outcome == OUTCOME_LOCKED -> HomeHostStatus.HOST_LOCKED
            liveOnLan -> HomeHostStatus.ONLINE_LAN
            outcome == OUTCOME_OFFLINE -> HomeHostStatus.OFFLINE
            else -> HomeHostStatus.STANDBY_PAIRED
        }

        val primaryAction = when (status) {
            HomeHostStatus.NEEDS_REPAIR -> HomeHostPrimaryAction.REPAIR_QR_SCAN
            HomeHostStatus.HOST_LOCKED -> HomeHostPrimaryAction.UNLOCK_AND_RESUME
            HomeHostStatus.OFFLINE -> HomeHostPrimaryAction.RETRY_CONNECT
            HomeHostStatus.ONLINE_LAN,
            HomeHostStatus.STANDBY_PAIRED -> HomeHostPrimaryAction.RESUME_SESSION
        }

        val primaryButtonLabelRes = when (status) {
            HomeHostStatus.NEEDS_REPAIR -> R.string.home_action_repair_qr
            HomeHostStatus.HOST_LOCKED -> R.string.home_action_unlock_resume
            HomeHostStatus.OFFLINE -> R.string.home_action_retry_connect
            HomeHostStatus.ONLINE_LAN,
            HomeHostStatus.STANDBY_PAIRED -> null
        }

        val secondaryButtonLabelRes = when (status) {
            HomeHostStatus.NEEDS_REPAIR -> R.string.home_secondary_edit_config
            HomeHostStatus.HOST_LOCKED -> R.string.home_secondary_config
            HomeHostStatus.OFFLINE -> R.string.home_secondary_check_config
            HomeHostStatus.ONLINE_LAN,
            HomeHostStatus.STANDBY_PAIRED -> R.string.home_secondary_config
        }

        val statusBadgeLabelRes = when (status) {
            HomeHostStatus.ONLINE_LAN -> R.string.home_status_online_lan
            HomeHostStatus.HOST_LOCKED -> R.string.home_status_host_locked
            HomeHostStatus.NEEDS_REPAIR -> R.string.home_status_needs_repair
            HomeHostStatus.OFFLINE -> R.string.home_status_offline
            HomeHostStatus.STANDBY_PAIRED -> R.string.home_status_standby_paired
        }

        val previewBadgeLabelRes = when {
            !hasCachedPreview -> null
            status == HomeHostStatus.OFFLINE -> R.string.home_preview_offline
            status == HomeHostStatus.NEEDS_REPAIR -> R.string.home_preview_needs_repair
            status == HomeHostStatus.HOST_LOCKED -> R.string.home_preview_host_locked
            else -> R.string.home_preview_last_screen
        }

        return HomeHostCardModel(
            host = host,
            status = status,
            primaryAction = primaryAction,
            resumeHostName = resumeHostName,
            lastDisplayLabel = lastDisplayLabel,
            primaryButtonLabelRes = primaryButtonLabelRes,
            secondaryButtonLabelRes = secondaryButtonLabelRes,
            statusBadgeLabelRes = statusBadgeLabelRes,
            previewBadgeLabelRes = previewBadgeLabelRes,
            isLiveLanOnline = liveOnLan
        )
    }
}
