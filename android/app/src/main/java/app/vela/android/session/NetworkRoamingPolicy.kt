package app.vela.android.session

import app.vela.android.prefs.SavedVelaHost
import app.vela.android.transport.ConnectionPathClassifier
import app.vela.android.transport.ConnectionPathKind
import org.json.JSONObject

/**
 * Pure JVM-testable roaming action policy for active QUIC sessions across
 * Wi-Fi <-> Cellular <-> VPN (`FlClash`/Tailscale) transitions.
 *
 * Enforces Anti-Regression Law #1 ("Verify End-State, Never Intent"):
 * - Never calls `rebindNetwork()` and claims "smooth migration" when roaming from a private
 *   RFC-1918 LAN IP (`LAN_DIRECT`) onto Cellular (where the LAN IP is physically unreachable).
 * - Upgrades non-LAN (`TAILSCALE_DIRECT` / `P2P_*`) sessions back onto raw Wi-Fi LAN when
 *   returning to a Wi-Fi network with a saved LAN IP candidate.
 * - Upgrades high-latency `P2P_RELAY` sessions immediately onto direct IPv6 / Tailscale candidates
 *   when VPN/FlClash is toggled or the transport changes to Cellular/Wi-Fi.
 * - For all other routable transitions (`REBIND_AND_VERIFY_PONG`), requires a real post-roam
 *   `Ping -> Pong` confirmation within `ROAM_PROBE_TIMEOUT_MS` before claiming migration
 *   succeeded, falling back automatically to a fresh `connect_race` otherwise.
 */
internal enum class NetworkRoamingAction {
    KEEP_USB_NO_OP,
    RECONNECT_IMMEDIATELY,
    UPGRADE_TO_LAN_RECONNECT,
    UPGRADE_TO_DIRECT_RECONNECT,
    REBIND_AND_VERIFY_PONG
}

internal enum class NetworkLostAction {
    KEEP_USB_NO_OP,
    LAN_WIFI_LOST_IMMEDIATE_NOTICE,
    OFFLINE_AFTER_GRACE
}

internal enum class LivenessCheckResult {
    HEALTHY,
    WARN_PROBING,
    DEAD_RECONNECT
}

internal object NetworkRoamingPolicy {
    const val ROAM_PROBE_TIMEOUT_MS: Long = 2_000L
    const val OFFLINE_GRACE_MS: Long = 350L
    const val LAN_UPGRADE_SETTLE_MS: Long = 600L
    const val DIRECT_UPGRADE_SETTLE_MS: Long = 450L

    fun decideRoamingAction(
        currentPathKind: ConnectionPathKind,
        isNewWifi: Boolean,
        isNewCellular: Boolean,
        hasLanIpCandidate: Boolean,
        hasDirectWanCandidate: Boolean = false,
        vpnToggled: Boolean = false
    ): NetworkRoamingAction {
        if (currentPathKind == ConnectionPathKind.USB_WIRED) {
            return NetworkRoamingAction.KEEP_USB_NO_OP
        }
        if (currentPathKind == ConnectionPathKind.LAN_DIRECT && !isNewWifi && isNewCellular) {
            return NetworkRoamingAction.RECONNECT_IMMEDIATELY
        }
        if (isNewWifi && hasLanIpCandidate && currentPathKind != ConnectionPathKind.LAN_DIRECT) {
            return NetworkRoamingAction.UPGRADE_TO_LAN_RECONNECT
        }
        if (currentPathKind == ConnectionPathKind.P2P_RELAY &&
            hasDirectWanCandidate &&
            vpnToggled
        ) {
            return NetworkRoamingAction.UPGRADE_TO_DIRECT_RECONNECT
        }
        return NetworkRoamingAction.REBIND_AND_VERIFY_PONG
    }

    fun decideNetworkLostAction(
        currentPathKind: ConnectionPathKind,
        hasRemainingDefaultNetwork: Boolean
    ): NetworkLostAction {
        if (currentPathKind == ConnectionPathKind.USB_WIRED) {
            return NetworkLostAction.KEEP_USB_NO_OP
        }
        if (currentPathKind == ConnectionPathKind.LAN_DIRECT) {
            return NetworkLostAction.LAN_WIFI_LOST_IMMEDIATE_NOTICE
        }
        return if (hasRemainingDefaultNetwork) {
            NetworkLostAction.OFFLINE_AFTER_GRACE
        } else {
            NetworkLostAction.OFFLINE_AFTER_GRACE
        }
    }

    /**
     * Returns `true` when a roaming callback fired on the SAME underlying OS network interface
     * (e.g. minor CGNAT port churn without Wi-Fi <-> Cellular or VPN toggle) so transport
     * `rebind_network_ex(same_interface = true)` preserves GCC/NACK/pacer state without a hard reset.
     */
    fun isSameInterfaceRebind(
        previousNetworkHandle: Long,
        newNetworkHandle: Long,
        transportChanged: Boolean,
        vpnToggled: Boolean
    ): Boolean {
        return previousNetworkHandle > 0L &&
            previousNetworkHandle == newNetworkHandle &&
            !transportChanged &&
            !vpnToggled
    }
}

/**
 * Pure JVM-testable guard for promoting high-RTT `P2P_RELAY` sessions (`rtt >= 150ms`) onto
 * verified locally-routable direct IPv6 / Tailscale candidates without causing connect storms:
 * - Strictly at most 1 promotion attempt per `networkEpoch`.
 * - Enforces a minimum 10s cooldown both after initial connect and between attempts.
 * - Requires `hasLocallyReachableDirectCandidate == true` (verified via OS routing / active
 *   interface check) so active video is never disrupted when FlClash or IPv4-only NAT still blocks direct paths.
 */
internal object RelayDirectUpgradePolicy {
    const val HIGH_RTT_RELAY_THRESHOLD_MS: Float = 150f
    const val UPGRADE_COOLDOWN_MS: Long = 10_000L
    const val USER_IDLE_GRACE_MS: Long = 1_500L

    /**
     * Determines whether a Tailscale direct endpoint (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`) is
     * locally routable on Android:
     * - Official Tailscale app exposes a `100.64.0.0/10` OS interface address (`localTailscaleIpv4Present`).
     * - Embedded mesh VPNs such as FlClash 0.9.6+ Concord (`mesh.tailscale`) or Clash/Mihomo route
     *   `100.64.0.0/10` inside `tun0` (`198.18.0.1` / `172.19.x.x`) without exposing a `100.x`
     *   interface address; when an active `TRANSPORT_VPN` is present and OS socket routing to the
     *   Tailscale IP succeeds, treat the candidate as reachable.
     */
    fun isTailscaleCandidateLocallyReachable(
        localTailscaleIpv4Present: Boolean,
        activeVpnPresent: Boolean,
        socketRoutableOverVpn: Boolean
    ): Boolean {
        return localTailscaleIpv4Present || (activeVpnPresent && socketRoutableOverVpn)
    }

    fun shouldAttemptUpgrade(
        currentPathKind: ConnectionPathKind,
        measuredRttMs: Float,
        hasLocallyReachableDirectCandidate: Boolean,
        isConnected: Boolean,
        isForeground: Boolean,
        isRemoteLocked: Boolean,
        nowMs: Long,
        connectedAtMs: Long,
        lastUpgradeAttemptAtMs: Long,
        currentNetworkEpoch: Long,
        lastAttemptedNetworkEpoch: Long,
        sinceLastLocalInputMs: Long = Long.MAX_VALUE
    ): Boolean {
        if (!isConnected || !isForeground || isRemoteLocked) return false
        if (currentPathKind != ConnectionPathKind.P2P_RELAY) return false
        if (!hasLocallyReachableDirectCandidate) return false
        if (!measuredRttMs.isFinite() || measuredRttMs < HIGH_RTT_RELAY_THRESHOLD_MS) return false
        if (lastAttemptedNetworkEpoch == currentNetworkEpoch) return false
        if (connectedAtMs <= 0L || (nowMs - connectedAtMs) < UPGRADE_COOLDOWN_MS) return false
        if (lastUpgradeAttemptAtMs > 0L && (nowMs - lastUpgradeAttemptAtMs) < UPGRADE_COOLDOWN_MS) return false
        if (sinceLastLocalInputMs < USER_IDLE_GRACE_MS) return false
        return true
    }
}

/**
 * Parsed live `HostDirectEndpoints` Stream-0 control advertisement sent by the host whenever
 * its reachable LAN IPv4 / Tailscale IP / global IPv6 endpoints initialize or change.
 *
 * Accepts BOTH standard serde externally-tagged JSON:
 * `{"HostDirectEndpoints":{"lan_ipv4":"...","tailscale_ip":"...","global_ipv6s":["240e:..."],"port":47890}}`
 * AND flat type-tagged JSON:
 * `{"type":"host_direct_endpoints","lan_ipv4":"...","tailscale_ip":"...","global_ipv6s":["240e:..."],"port":47890}`
 */
internal data class HostDirectEndpointsPayload(
    val lanIpv4: String,
    val tailscaleIp: String,
    val globalIpv6s: List<String>,
    val port: Int
) {
    companion object {
        fun parse(root: JSONObject): HostDirectEndpointsPayload? {
            val body = root.optJSONObject("HostDirectEndpoints")
                ?: if (root.optString("type").equals("host_direct_endpoints", ignoreCase = true)) {
                    root
                } else {
                    null
                }
                ?: return null

            val lan = body.optString("lan_ipv4", "").trim().takeIf { s ->
                s.isNotEmpty() && !s.any { it.isWhitespace() }
            }.orEmpty()
            val ts = body.optString("tailscale_ip", "").trim().takeIf { s ->
                s.isNotEmpty() && !s.any { it.isWhitespace() }
            }.orEmpty()
            val rawV6s = buildList {
                val arr = body.optJSONArray("global_ipv6s")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val candidate = arr.optString(i, "").trim()
                        val normalized = ConnectionPathClassifier.normalizeGlobalUnicastIpv6(candidate)
                        if (normalized != null) add(normalized)
                    }
                }
            }
            val cleanV6s = SavedVelaHost.sanitizeGlobalIpv6s(rawV6s)
            val port = body.optInt("port", 0).takeIf { it in 1..65535 } ?: 0
            return HostDirectEndpointsPayload(
                lanIpv4 = lan,
                tailscaleIp = ts,
                globalIpv6s = cleanV6s,
                port = port
            )
        }
    }
}

/**
 * Pure JVM-testable foreground heartbeat liveness watchdog.
 *
 * Scales thresholds adaptively with measured transport RTT and accepts ANY live inbound traffic
 * (Pong, VideoFrame, AudioFrame, CursorUpdate, Control) as liveness proof so temporary DERP/5G
 * jitter while frames are flowing NEVER falsely kills an active session, while true network
 * blackholes still surface a warning and auto-reconnect cleanly.
 */
internal object ConnectionLivenessWatchdog {
    const val HEARTBEAT_INTERVAL_MS: Long = 2_000L
    const val WARN_SILENCE_MS: Long = 5_000L
    const val DEAD_SILENCE_MS: Long = 9_500L
    const val MAX_ADAPTIVE_WARN_MS: Long = 10_000L
    const val MAX_ADAPTIVE_DEAD_MS: Long = 18_000L

    fun effectiveWarnSilenceMs(rttMs: Float): Long {
        val safeRtt = if (rttMs.isFinite() && rttMs > 0f) rttMs else 0f
        return maxOf(WARN_SILENCE_MS, (safeRtt * 4f).toLong()).coerceAtMost(MAX_ADAPTIVE_WARN_MS)
    }

    fun effectiveDeadSilenceMs(rttMs: Float): Long {
        val safeRtt = if (rttMs.isFinite() && rttMs > 0f) rttMs else 0f
        return maxOf(DEAD_SILENCE_MS, (safeRtt * 8f).toLong()).coerceAtMost(MAX_ADAPTIVE_DEAD_MS)
    }

    fun evaluate(
        nowMs: Long,
        lastAliveAtMs: Long,
        isConnected: Boolean,
        isForeground: Boolean,
        rttMs: Float = 0f
    ): LivenessCheckResult {
        if (!isConnected || !isForeground || lastAliveAtMs <= 0L) {
            return LivenessCheckResult.HEALTHY
        }
        val silenceMs = (nowMs - lastAliveAtMs).coerceAtLeast(0L)
        val warnMs = effectiveWarnSilenceMs(rttMs)
        val deadMs = effectiveDeadSilenceMs(rttMs)
        return when {
            silenceMs >= deadMs -> LivenessCheckResult.DEAD_RECONNECT
            silenceMs >= warnMs -> LivenessCheckResult.WARN_PROBING
            else -> LivenessCheckResult.HEALTHY
        }
    }
}
