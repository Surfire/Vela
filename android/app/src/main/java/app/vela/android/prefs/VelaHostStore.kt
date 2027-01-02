package app.vela.android.prefs

import android.content.Context
import android.content.SharedPreferences
import app.vela.android.transport.ConnectionPathClassifier
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID

/**
 * Single-source-of-truth persisted model for one paired macOS or Windows Vela Host.
 */
data class SavedVelaHost(
    val id: String,
    val name: String,
    val lanIp: String,
    val remoteIp: String,
    val port: Int = 47890,
    val fingerprint: String = "",
    val p2pEndpointId: String = "",
    val hostOs: String = "",
    val rfbUsername: String = "",
    val lastConnectedMs: Long = 0L,
    val pairingToken: String = "",
    val preferredDisplayTarget: String? = null,
    val lastDisplayName: String = "",
    val lastSessionOutcome: String = "",
    val globalIpv6s: List<String> = emptyList()
) {
    val ipv6Ip: String
        get() = globalIpv6s.firstOrNull().orEmpty()

    val effectivePreferredDisplayTarget: String
        get() = preferredDisplayTarget?.trim()?.takeIf { it.isNotEmpty() }
            ?: DEFAULT_MOBILE_DISPLAY_TARGET

    val hasAnyEndpoint: Boolean
        get() = lanIp.isNotBlank() || remoteIp.isNotBlank() || globalIpv6s.isNotEmpty() || p2pEndpointId.isNotBlank()

    val normalizedOs: String
        get() = when {
            hostOs.equals("windows", ignoreCase = true) -> "windows"
            hostOs.equals("macos", ignoreCase = true) || hostOs.equals("mac", ignoreCase = true) -> "macos"
            name.contains("win", ignoreCase = true) -> "windows"
            name.contains("mac", ignoreCase = true) -> "macos"
            else -> ""
        }

    val osDisplayLabel: String
        get() = when (normalizedOs) {
            "windows" -> "Windows"
            "macos" -> "Mac"
            else -> "电脑"
        }

    val osShortTag: String
        get() = when (normalizedOs) {
            "windows" -> "Win"
            "macos" -> "Mac"
            else -> "PC"
        }

    fun toJson(): JSONObject = JSONObject().apply {
        put("id", id)
        put("name", name)
        put("lan_ip", lanIp)
        put("remote_ip", remoteIp)
        put("port", port)
        put("fingerprint", fingerprint)
        put("p2p_endpoint_id", p2pEndpointId)
        put("host_os", hostOs)
        put("rfb_username", rfbUsername)
        put("last_connected_ms", lastConnectedMs)
        if (pairingToken.isNotBlank()) {
            put("pairing_token", pairingToken)
        }
        val cleanDisplayTarget = preferredDisplayTarget?.trim()
        if (!cleanDisplayTarget.isNullOrEmpty()) {
            put("preferred_display_target", cleanDisplayTarget)
        }
        val cleanLastDisplayName = lastDisplayName.trim()
        if (cleanLastDisplayName.isNotEmpty()) {
            put("last_display_name", cleanLastDisplayName)
        }
        val cleanLastOutcome = lastSessionOutcome.trim()
        if (cleanLastOutcome.isNotEmpty()) {
            put("last_session_outcome", cleanLastOutcome)
        }
        val cleanIpv6s = sanitizeGlobalIpv6s(globalIpv6s)
        if (cleanIpv6s.isNotEmpty()) {
            put("ipv6_ip", cleanIpv6s.first())
            val v6Arr = JSONArray()
            cleanIpv6s.forEach { v6Arr.put(it) }
            put("global_ipv6s", v6Arr)
        }
    }

    companion object {
        const val DEFAULT_MOBILE_DISPLAY_TARGET = "virtual"
        const val MAX_PERSISTED_GLOBAL_IPV6S = 4

        fun sanitizeGlobalIpv6s(rawList: List<String>, singleIpv6: String? = null): List<String> {
            val out = ArrayList<String>(MAX_PERSISTED_GLOBAL_IPV6S)
            fun addIfValid(candidate: String?) {
                if (candidate.isNullOrBlank()) return
                val normalized = ConnectionPathClassifier.normalizeGlobalUnicastIpv6(candidate) ?: return
                if (normalized !in out && out.size < MAX_PERSISTED_GLOBAL_IPV6S) {
                    out.add(normalized)
                }
            }
            for (item in rawList) {
                addIfValid(item)
            }
            addIfValid(singleIpv6)
            return out
        }

        fun isValidTlsFingerprintHex(raw: String): Boolean {
            val clean = raw.trim().filter { !it.isWhitespace() && it != ':' }.lowercase()
            return clean.length == 64 && clean.all { it in '0'..'9' || it in 'a'..'f' }
        }

        fun extractP2pEndpointIdFromPeerId(raw: String): String? {
            val trimmed = raw.trim().lowercase()
            val remainder = when {
                trimmed.startsWith("p2p:") -> trimmed.removePrefix("p2p:")
                trimmed.startsWith("p2p") && trimmed.length == 67 -> trimmed.removePrefix("p2p")
                else -> return null
            }
            val clean = remainder.filter { !it.isWhitespace() && it != ':' }
            return clean.takeIf { it.length == 64 && it.all { ch -> ch in '0'..'9' || ch in 'a'..'f' } }
        }

        fun sanitizeFingerprintAndP2p(rawFp: String, rawP2p: String): Pair<String, String> {
            val trimmedFp = rawFp.trim().lowercase()
            var cleanP2p = rawP2p.trim()
            val extractedP2p = extractP2pEndpointIdFromPeerId(trimmedFp)
            if (extractedP2p != null) {
                if (cleanP2p.isBlank()) cleanP2p = extractedP2p
                return "" to cleanP2p
            }
            val normalizedFp = trimmedFp.filter { !it.isWhitespace() && it != ':' }
            return normalizedFp to cleanP2p
        }

        fun fromJson(obj: JSONObject): SavedVelaHost? {
            val id = obj.optString("id").trim()
            if (id.isEmpty()) return null
            val port = obj.optInt("port", 47890).takeIf { it in 1..65535 } ?: 47890
            val preferredTarget = if (obj.has("preferred_display_target") && !obj.isNull("preferred_display_target")) {
                obj.optString("preferred_display_target").trim().takeIf { it.isNotEmpty() }
            } else {
                null
            }
            val (cleanFp, cleanP2p) = sanitizeFingerprintAndP2p(
                obj.optString("fingerprint"),
                obj.optString("p2p_endpoint_id")
            )
            val parsedIpv6List = buildList {
                val arr = obj.optJSONArray("global_ipv6s")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val entry = arr.optString(i).trim()
                        if (entry.isNotEmpty()) add(entry)
                    }
                }
            }
            val cleanGlobalIpv6s = sanitizeGlobalIpv6s(
                rawList = parsedIpv6List,
                singleIpv6 = obj.optString("ipv6_ip").trim()
            )
            return SavedVelaHost(
                id = id,
                name = obj.optString("name").trim().ifEmpty { "My Computer" },
                lanIp = obj.optString("lan_ip").trim(),
                remoteIp = obj.optString("remote_ip").trim(),
                port = port,
                fingerprint = cleanFp,
                p2pEndpointId = cleanP2p,
                hostOs = obj.optString("host_os").trim().lowercase(),
                rfbUsername = obj.optString("rfb_username").trim(),
                lastConnectedMs = obj.optLong("last_connected_ms", 0L),
                pairingToken = obj.optString("pairing_token").trim(),
                preferredDisplayTarget = preferredTarget,
                lastDisplayName = obj.optString("last_display_name").trim(),
                lastSessionOutcome = obj.optString("last_session_outcome").trim().lowercase(),
                globalIpv6s = cleanGlobalIpv6s
            )
        }
    }
}

/**
 * Multi-host persistent store backed by `"vela_hosts"` SharedPreferences.
 *
 * - Migrates legacy single-host fields once on first load (never drops an existing paired Mac/Windows).
 * - Deduplicates upserts by cryptographic TLS fingerprint first, then P2P endpoint ID, then explicit `id`,
 *   so pairing a second computer (e.g. Windows alongside Mac) always adds a new entry instead of overwriting.
 */
object VelaHostStore {
    const val PREFS_NAME = "vela_hosts"
    private const val KEY_HOSTS_JSON = "hosts_json"
    private const val KEY_SELECTED_HOST_ID = "selected_host_id"

    data class Snapshot(
        val hosts: List<SavedVelaHost>,
        val selectedHostId: String?
    ) {
        val selectedHost: SavedVelaHost?
            get() = hosts.firstOrNull { it.id == selectedHostId } ?: hosts.firstOrNull()
    }

    fun load(context: Context): Snapshot =
        load(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE))

    internal fun load(prefs: SharedPreferences): Snapshot {
        val raw = prefs.getString(KEY_HOSTS_JSON, null)
        val hosts = if (raw != null) {
            parseHostsJson(raw)
        } else {
            val migrated = migrateLegacySingleHost(prefs)
            if (migrated != null) {
                persist(prefs, listOf(migrated), migrated.id)
                listOf(migrated)
            } else {
                emptyList()
            }
        }
        val storedSelected = prefs.getString(KEY_SELECTED_HOST_ID, null)?.trim()
        val effectiveSelected = hosts.firstOrNull { it.id == storedSelected }?.id
            ?: hosts.firstOrNull()?.id
        return Snapshot(hosts = hosts, selectedHostId = effectiveSelected)
    }

    fun selectHost(context: Context, hostId: String): Snapshot =
        selectHost(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), hostId)

    internal fun selectHost(prefs: SharedPreferences, hostId: String): Snapshot {
        val snap = load(prefs)
        val target = snap.hosts.firstOrNull { it.id == hostId } ?: return snap
        persist(prefs, snap.hosts, target.id)
        return Snapshot(snap.hosts, target.id)
    }

    /**
     * Inserts or updates a paired host without clobbering other computers.
     *
     * Matching order:
     * 1. Explicit [explicitHostId] when editing a specific saved host
     * 2. Matching 64-hex TLS [fingerprint]
     * 3. Matching non-blank [p2pEndpointId]
     * 4. Matching [lanIp] + [port] ONLY when neither side has a conflicting fingerprint
     *
     * Invariant: [markConnectedNow] MUST remain `false` for pre-connection saves, QR imports, or
     * clipboard pastes so failed connection attempts never pollute MRU ordering; only verified
     * session handshakes (`HelloAck`) should update `lastConnectedMs`.
     */
    fun upsertHost(
        context: Context,
        explicitHostId: String? = null,
        name: String,
        lanIp: String,
        remoteIp: String,
        port: Int,
        fingerprint: String,
        p2pEndpointId: String,
        hostOs: String = "",
        rfbUsername: String? = null,
        markConnectedNow: Boolean = false,
        pairingToken: String? = null,
        ipv6Ip: String? = null,
        globalIpv6s: List<String>? = null
    ): Pair<Snapshot, SavedVelaHost> = upsertHost(
        prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE),
        explicitHostId = explicitHostId,
        name = name,
        lanIp = lanIp,
        remoteIp = remoteIp,
        port = port,
        fingerprint = fingerprint,
        p2pEndpointId = p2pEndpointId,
        hostOs = hostOs,
        rfbUsername = rfbUsername,
        markConnectedNow = markConnectedNow,
        pairingToken = pairingToken,
        ipv6Ip = ipv6Ip,
        globalIpv6s = globalIpv6s
    )

    internal fun upsertHost(
        prefs: SharedPreferences,
        explicitHostId: String? = null,
        name: String,
        lanIp: String,
        remoteIp: String,
        port: Int,
        fingerprint: String,
        p2pEndpointId: String,
        hostOs: String = "",
        rfbUsername: String? = null,
        markConnectedNow: Boolean = false,
        pairingToken: String? = null,
        ipv6Ip: String? = null,
        globalIpv6s: List<String>? = null
    ): Pair<Snapshot, SavedVelaHost> {
        val current = load(prefs).hosts.toMutableList()
        val cleanName = name.trim().ifEmpty { "My Computer" }
        val cleanLan = lanIp.trim()
        val cleanRemote = remoteIp.trim()
        val cleanPort = port.takeIf { it in 1..65535 } ?: 47890
        val (cleanFp, cleanP2p) = SavedVelaHost.sanitizeFingerprintAndP2p(fingerprint, p2pEndpointId)
        val cleanOs = hostOs.trim().lowercase()
        val cleanToken = pairingToken?.trim()
        val incomingIpv6s = if (globalIpv6s != null || ipv6Ip != null) {
            SavedVelaHost.sanitizeGlobalIpv6s(globalIpv6s.orEmpty(), ipv6Ip)
        } else {
            null
        }

        val matchIdx = findMatchingIndex(
            hosts = current,
            explicitHostId = explicitHostId,
            fingerprint = cleanFp,
            p2pEndpointId = cleanP2p,
            lanIp = cleanLan,
            port = cleanPort
        )

        val now = if (markConnectedNow) System.currentTimeMillis() else 0L
        val saved = if (matchIdx >= 0) {
            val prev = current[matchIdx]
            val merged = prev.copy(
                name = cleanName,
                lanIp = cleanLan,
                remoteIp = cleanRemote,
                port = cleanPort,
                fingerprint = if (explicitHostId != null) cleanFp else cleanFp.ifBlank { prev.fingerprint },
                p2pEndpointId = if (explicitHostId != null) cleanP2p else cleanP2p.ifBlank { prev.p2pEndpointId },
                hostOs = cleanOs.ifBlank { prev.hostOs },
                rfbUsername = rfbUsername?.trim() ?: prev.rfbUsername,
                lastConnectedMs = if (now > 0L) now else prev.lastConnectedMs,
                pairingToken = cleanToken ?: prev.pairingToken,
                lastSessionOutcome = if (cleanToken != null && cleanToken.isNotEmpty()) "" else prev.lastSessionOutcome,
                globalIpv6s = incomingIpv6s?.takeIf { it.isNotEmpty() } ?: prev.globalIpv6s
            )
            current[matchIdx] = merged
            merged
        } else {
            val created = SavedVelaHost(
                id = explicitHostId?.takeIf { it.isNotBlank() } ?: UUID.randomUUID().toString(),
                name = cleanName,
                lanIp = cleanLan,
                remoteIp = cleanRemote,
                port = cleanPort,
                fingerprint = cleanFp,
                p2pEndpointId = cleanP2p,
                hostOs = cleanOs,
                rfbUsername = rfbUsername?.trim().orEmpty(),
                lastConnectedMs = now,
                pairingToken = cleanToken.orEmpty(),
                globalIpv6s = incomingIpv6s.orEmpty()
            )
            current.add(created)
            created
        }

        persist(prefs, current, saved.id)
        return Snapshot(current, saved.id) to saved
    }

    fun updateHostMetadata(
        context: Context,
        hostId: String?,
        fingerprint: String? = null,
        p2pEndpointId: String? = null,
        hostOs: String? = null,
        lanIp: String? = null,
        remoteIp: String? = null,
        globalIpv6s: List<String>? = null,
        port: Int? = null,
        rfbUsername: String? = null,
        pairingToken: String? = null,
        clearPairingToken: Boolean = false,
        preferredDisplayTarget: String? = null,
        clearPreferredDisplayTarget: Boolean = false,
        lastDisplayName: String? = null,
        lastSessionOutcome: String? = null,
        markConnectedNow: Boolean = false
    ): Snapshot = updateHostMetadata(
        prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE),
        hostId = hostId,
        fingerprint = fingerprint,
        p2pEndpointId = p2pEndpointId,
        hostOs = hostOs,
        lanIp = lanIp,
        remoteIp = remoteIp,
        globalIpv6s = globalIpv6s,
        port = port,
        rfbUsername = rfbUsername,
        pairingToken = pairingToken,
        clearPairingToken = clearPairingToken,
        preferredDisplayTarget = preferredDisplayTarget,
        clearPreferredDisplayTarget = clearPreferredDisplayTarget,
        lastDisplayName = lastDisplayName,
        lastSessionOutcome = lastSessionOutcome,
        markConnectedNow = markConnectedNow
    )

    internal fun updateHostMetadata(
        prefs: SharedPreferences,
        hostId: String?,
        fingerprint: String? = null,
        p2pEndpointId: String? = null,
        hostOs: String? = null,
        lanIp: String? = null,
        remoteIp: String? = null,
        globalIpv6s: List<String>? = null,
        port: Int? = null,
        rfbUsername: String? = null,
        pairingToken: String? = null,
        clearPairingToken: Boolean = false,
        preferredDisplayTarget: String? = null,
        clearPreferredDisplayTarget: Boolean = false,
        lastDisplayName: String? = null,
        lastSessionOutcome: String? = null,
        markConnectedNow: Boolean = false
    ): Snapshot {
        val snap = load(prefs)
        val targetId = hostId?.takeIf { it.isNotBlank() } ?: snap.selectedHostId ?: return snap
        val nowMs = if (markConnectedNow) System.currentTimeMillis() else 0L
        val sanitizedIpv6s = globalIpv6s?.let { SavedVelaHost.sanitizeGlobalIpv6s(it) }
        val updated = snap.hosts.map { host ->
            if (host.id != targetId) {
                host
            } else {
                val resolvedToken = when {
                    clearPairingToken -> ""
                    pairingToken != null -> pairingToken.trim()
                    else -> host.pairingToken
                }
                val resolvedDisplayTarget = when {
                    clearPreferredDisplayTarget -> null
                    preferredDisplayTarget != null -> preferredDisplayTarget.trim().takeIf { it.isNotEmpty() }
                    else -> host.preferredDisplayTarget
                }
                val resolvedLastDisplayName = lastDisplayName?.trim()?.takeIf { it.isNotEmpty() }
                    ?: host.lastDisplayName
                val resolvedOutcome = if (lastSessionOutcome != null) {
                    lastSessionOutcome.trim().lowercase()
                } else {
                    host.lastSessionOutcome
                }
                val extractedP2pFromFp = fingerprint?.let { SavedVelaHost.extractP2pEndpointIdFromPeerId(it) }
                val resolvedFingerprint = when {
                    extractedP2pFromFp != null -> host.fingerprint
                    fingerprint != null && SavedVelaHost.isValidTlsFingerprintHex(fingerprint) ->
                        fingerprint.trim().filter { !it.isWhitespace() && it != ':' }.lowercase()
                    else -> host.fingerprint
                }
                val resolvedP2p = p2pEndpointId?.trim()?.takeIf { it.isNotEmpty() }
                    ?: extractedP2pFromFp?.takeIf { host.p2pEndpointId.isBlank() }
                    ?: host.p2pEndpointId
                val resolvedPort = port?.takeIf { it in 1..65535 } ?: host.port
                host.copy(
                    fingerprint = resolvedFingerprint,
                    p2pEndpointId = resolvedP2p,
                    hostOs = hostOs?.trim()?.lowercase()?.takeIf { it.isNotEmpty() } ?: host.hostOs,
                    lanIp = lanIp?.trim()?.takeIf { it.isNotEmpty() } ?: host.lanIp,
                    remoteIp = remoteIp?.trim()?.takeIf { it.isNotEmpty() } ?: host.remoteIp,
                    port = resolvedPort,
                    globalIpv6s = sanitizedIpv6s ?: host.globalIpv6s,
                    rfbUsername = rfbUsername?.trim()?.takeIf { it.isNotEmpty() } ?: host.rfbUsername,
                    lastConnectedMs = if (nowMs > 0L) nowMs else host.lastConnectedMs,
                    pairingToken = resolvedToken,
                    preferredDisplayTarget = resolvedDisplayTarget,
                    lastDisplayName = resolvedLastDisplayName,
                    lastSessionOutcome = resolvedOutcome
                )
            }
        }
        val nextSelected = if (markConnectedNow) targetId else snap.selectedHostId
        persist(prefs, updated, nextSelected)
        return Snapshot(updated, nextSelected)
    }

    fun deleteHost(context: Context, hostId: String): Snapshot {
        val snap = deleteHost(context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE), hostId)
        runCatching { previewFileForHost(context.filesDir, hostId).delete() }
        return snap
    }

    internal fun deleteHost(prefs: SharedPreferences, hostId: String): Snapshot {
        val snap = load(prefs)
        val remaining = snap.hosts.filterNot { it.id == hostId }
        val nextSelected = if (snap.selectedHostId == hostId) {
            remaining.firstOrNull()?.id
        } else {
            snap.selectedHostId
        }
        persist(prefs, remaining, nextSelected)
        return Snapshot(remaining, nextSelected)
    }

    fun previewFileForHost(filesDir: File, hostId: String?): File {
        val clean = hostId.orEmpty().replace(Regex("[^A-Za-z0-9_-]"), "")
        return if (clean.isEmpty()) {
            File(filesDir, "last_preview.jpg")
        } else {
            File(filesDir, "preview_$clean.jpg")
        }
    }

    private fun findMatchingIndex(
        hosts: List<SavedVelaHost>,
        explicitHostId: String?,
        fingerprint: String,
        p2pEndpointId: String,
        lanIp: String,
        port: Int
    ): Int {
        if (!explicitHostId.isNullOrBlank()) {
            val byId = hosts.indexOfFirst { it.id == explicitHostId }
            if (byId >= 0) return byId
        }
        if (fingerprint.length == 64) {
            val byFp = hosts.indexOfFirst { it.fingerprint.equals(fingerprint, ignoreCase = true) }
            if (byFp >= 0) return byFp
        }
        if (p2pEndpointId.isNotBlank()) {
            val byP2p = hosts.indexOfFirst { it.p2pEndpointId.equals(p2pEndpointId, ignoreCase = true) }
            if (byP2p >= 0) return byP2p
        }
        if (lanIp.isNotBlank()) {
            val byLan = hosts.indexOfFirst { existing ->
                existing.lanIp == lanIp &&
                    existing.port == port &&
                    (fingerprint.isBlank() || existing.fingerprint.isBlank() || existing.fingerprint.equals(fingerprint, ignoreCase = true))
            }
            if (byLan >= 0) return byLan
        }
        return -1
    }

    private fun migrateLegacySingleHost(prefs: SharedPreferences): SavedVelaHost? {
        val lanIp = prefs.getString("lan_ip", "").orEmpty().trim()
        val remoteIp = prefs.getString("remote_ip", "").orEmpty().trim()
        val (fp, p2p) = SavedVelaHost.sanitizeFingerprintAndP2p(
            prefs.getString("fingerprint", "").orEmpty(),
            prefs.getString("p2p_endpoint_id", "").orEmpty()
        )
        if (lanIp.isEmpty() && remoteIp.isEmpty() && p2p.isEmpty() && fp.isEmpty()) {
            return null
        }
        val name = prefs.getString("name", "My Mac").orEmpty().trim().ifEmpty { "My Mac" }
        val port = prefs.getString("port", "47890").orEmpty().trim().toIntOrNull()
            ?.takeIf { it in 1..65535 } ?: 47890
        val rfbUser = prefs.getString("rfb_username", "").orEmpty().trim()
        return SavedVelaHost(
            id = "legacy-host-1",
            name = name,
            lanIp = lanIp,
            remoteIp = remoteIp,
            port = port,
            fingerprint = fp,
            p2pEndpointId = p2p,
            hostOs = "",
            rfbUsername = rfbUser
        )
    }

    private fun parseHostsJson(raw: String): List<SavedVelaHost> {
        return try {
            val arr = JSONArray(raw)
            buildList {
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    SavedVelaHost.fromJson(obj)?.let(::add)
                }
            }
        } catch (_: Throwable) {
            emptyList()
        }
    }

    private fun persist(prefs: SharedPreferences, hosts: List<SavedVelaHost>, selectedId: String?) {
        val arr = JSONArray()
        hosts.forEach { arr.put(it.toJson()) }
        val selected = hosts.firstOrNull { it.id == selectedId } ?: hosts.firstOrNull()
        prefs.edit().apply {
            putString(KEY_HOSTS_JSON, arr.toString())
            putString(KEY_SELECTED_HOST_ID, selected?.id ?: "")
            // Keep legacy keys mirrored for selected host so downgrade / older helpers stay consistent.
            if (selected != null) {
                putString("name", selected.name)
                putString("lan_ip", selected.lanIp)
                putString("remote_ip", selected.remoteIp)
                putString("port", selected.port.toString())
                putString("fingerprint", selected.fingerprint)
                putString("p2p_endpoint_id", selected.p2pEndpointId)
                putString("rfb_username", selected.rfbUsername)
            } else {
                remove("name")
                remove("lan_ip")
                remove("remote_ip")
                remove("port")
                remove("fingerprint")
                remove("p2p_endpoint_id")
                remove("rfb_username")
            }
            apply()
        }
    }
}
