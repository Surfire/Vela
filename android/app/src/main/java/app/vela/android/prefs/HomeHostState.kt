package app.vela.android.prefs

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
 * Pure JVM-testable view model for one saved host card on the Home screen.
 */
data class HomeHostCardModel(
    val host: SavedVelaHost,
    val status: HomeHostStatus,
    val primaryAction: HomeHostPrimaryAction,
    val resumeHeadline: String,
    val primaryButtonLabel: String,
    val secondaryButtonLabel: String,
    val statusBadgeLabel: String,
    val previewBadgeLabel: String,
    val isLiveLanOnline: Boolean
)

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

    const val DISCOVERED_REQUIRES_QR_LABEL = "需要扫码配对"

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
     * Resolves a human-readable last screen name for [host], returning `null` when unknown so the
     * hero falls back cleanly to `"继续到 <Host>"`.
     */
    fun resolveLastDisplayLabel(host: SavedVelaHost): String? {
        val explicit = host.lastDisplayName.trim()
        if (explicit.isNotEmpty()) return explicit
        return when (host.preferredDisplayTarget?.trim()?.lowercase()) {
            "virtual" -> "虚拟副屏"
            "primary" -> "主屏"
            null, "" -> null
            else -> host.preferredDisplayTarget.trim()
        }
    }

    /**
     * Formats the 1-tap resume hero headline:
     * `"继续到 <Host> · <上次屏幕>"` when last display name is known,
     * falling back gracefully to `"继续到 <Host>"` when unknown.
     */
    fun formatResumeHeadline(host: SavedVelaHost): String {
        val cleanName = host.name.trim().ifEmpty { "My Computer" }
        val lastScreen = resolveLastDisplayLabel(host)
        return if (!lastScreen.isNullOrBlank()) {
            "继续到 $cleanName · $lastScreen"
        } else {
            "继续到 $cleanName"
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
     * labeling for [host]. Never treats [hasCachedPreview] as proof that [host] is online.
     */
    fun resolveHostCard(
        host: SavedVelaHost,
        discoveredHosts: List<DiscoveredVelaHost>,
        hasCachedPreview: Boolean = false
    ): HomeHostCardModel {
        val liveOnLan = isDiscoveredLiveOnLan(host, discoveredHosts)
        val outcome = host.lastSessionOutcome.trim().lowercase()
        val resumeHeadline = formatResumeHeadline(host)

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

        val primaryButtonLabel = when (status) {
            HomeHostStatus.NEEDS_REPAIR -> "重新扫码配对"
            HomeHostStatus.HOST_LOCKED -> "连接并解锁"
            HomeHostStatus.OFFLINE -> "重试连接"
            HomeHostStatus.ONLINE_LAN,
            HomeHostStatus.STANDBY_PAIRED -> resumeHeadline
        }

        val secondaryButtonLabel = when (status) {
            HomeHostStatus.NEEDS_REPAIR -> "编辑配置"
            HomeHostStatus.HOST_LOCKED -> "配置"
            HomeHostStatus.OFFLINE -> "检查配置"
            HomeHostStatus.ONLINE_LAN,
            HomeHostStatus.STANDBY_PAIRED -> "配置"
        }

        val statusBadgeLabel = when (status) {
            HomeHostStatus.ONLINE_LAN -> "局域网在线"
            HomeHostStatus.HOST_LOCKED -> "主机已锁屏"
            HomeHostStatus.NEEDS_REPAIR -> "需重新配对"
            HomeHostStatus.OFFLINE -> "上次离线"
            HomeHostStatus.STANDBY_PAIRED -> "已配对 · 未确认在线"
        }

        val previewBadgeLabel = when {
            !hasCachedPreview -> ""
            status == HomeHostStatus.OFFLINE -> "历史快照 · 非实时在线"
            status == HomeHostStatus.NEEDS_REPAIR -> "历史快照 · 需重新配对"
            status == HomeHostStatus.HOST_LOCKED -> "历史快照 · 主机已锁屏"
            else -> "历史快照 · 上次画面"
        }

        return HomeHostCardModel(
            host = host,
            status = status,
            primaryAction = primaryAction,
            resumeHeadline = resumeHeadline,
            primaryButtonLabel = primaryButtonLabel,
            secondaryButtonLabel = secondaryButtonLabel,
            statusBadgeLabel = statusBadgeLabel,
            previewBadgeLabel = previewBadgeLabel,
            isLiveLanOnline = liveOnLan
        )
    }
}
