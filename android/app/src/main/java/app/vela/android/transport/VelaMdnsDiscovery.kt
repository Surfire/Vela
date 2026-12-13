package app.vela.android.transport

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.net.Inet4Address
import java.nio.charset.StandardCharsets

/**
 * Discovered Vela macOS host advertised on the local network via Bonjour/mDNS (`_vela._udp.`).
 */
data class DiscoveredVelaHost(
    val serviceName: String,
    val hostName: String,
    val lanIp: String,
    val tailscaleIp: String,
    val port: Int,
    val fingerprintPrefix: String,
    val fullFingerprint: String,
    val hostOs: String
) {
    /** Best available certificate fingerprint (full 64-hex when present, otherwise prefix). */
    val bestFingerprint: String
        get() = fullFingerprint.ifBlank { fingerprintPrefix }

    /**
     * Returns true when this discovered host matches a saved host's certificate fingerprint
     * (either exact 64-hex match or 16+ hex prefix match).
     */
    fun matchesSavedFingerprint(savedFingerprint: String): Boolean {
        val saved = savedFingerprint.trim().lowercase()
        if (saved.length < MIN_PREFIX_MATCH_LEN) return false
        if (fullFingerprint.isNotEmpty()) {
            if (saved == fullFingerprint) return true
            if (fullFingerprint.startsWith(saved)) return true
        }
        if (fingerprintPrefix.length >= MIN_PREFIX_MATCH_LEN) {
            if (saved.startsWith(fingerprintPrefix) || fingerprintPrefix.startsWith(saved)) {
                return true
            }
        }
        return false
    }

    companion object {
        const val SERVICE_TYPE = "_vela._udp."
        private const val MIN_PREFIX_MATCH_LEN = 16
    }
}

/**
 * Pure JVM-testable parser for Vela mDNS `_vela._udp.` TXT records.
 *
 * Expected TXT keys published by macOS `VelaBonjourAdvertiser`:
 * `v=1`, `fp=<first16hex>`, `fullfp=<64hex>`, `lan=<lanIp>`, `ts=<tailscaleIp>`, `os=macos`.
 */
fun parseTxtAttributes(
    attrs: Map<String, ByteArray?>,
    fallbackName: String,
    resolvedIp: String,
    resolvedPort: Int
): DiscoveredVelaHost? {
    fun txt(key: String): String {
        val raw = attrs[key] ?: return ""
        return String(raw, StandardCharsets.UTF_8).trim()
    }

    val version = txt("v")
    if (version.isNotEmpty() && version != "1") {
        return null
    }

    val port = when {
        resolvedPort in 1..65535 -> resolvedPort
        resolvedPort == 0 -> VelaPairingPayload.DEFAULT_PORT
        else -> return null
    }

    val cleanFallbackName = fallbackName.trim()
    val hostName = txt("name").ifBlank { cleanFallbackName }.ifBlank { "Mac" }

    val txtLan = txt("lan")
    val cleanResolvedIp = stripIpv6Zone(resolvedIp.trim())
    val lanIp = txtLan.ifBlank { cleanResolvedIp }
    val tailscaleIp = txt("ts")

    if (lanIp.isBlank() && tailscaleIp.isBlank()) return null
    if (lanIp.any { it.isWhitespace() } || tailscaleIp.any { it.isWhitespace() }) return null

    val rawFullFp = txt("fullfp").lowercase()
    val fullFingerprint = if (isHexString(rawFullFp, exactLen = 64)) rawFullFp else ""

    val rawFp = txt("fp").lowercase()
    val fingerprintPrefix = when {
        isHexString(rawFp, minLen = 8, maxLen = 64) -> rawFp
        fullFingerprint.isNotEmpty() -> fullFingerprint.take(16)
        else -> ""
    }

    val hostOs = txt("os").ifBlank { "macos" }

    return DiscoveredVelaHost(
        serviceName = cleanFallbackName.ifBlank { hostName },
        hostName = hostName,
        lanIp = lanIp,
        tailscaleIp = tailscaleIp,
        port = port,
        fingerprintPrefix = fingerprintPrefix,
        fullFingerprint = fullFingerprint,
        hostOs = hostOs
    )
}

/**
 * Pure JVM-testable helper: returns a matching discovered host ONLY when both the saved host
 * and the discovered advertisement carry an exact 64-hex `fullFingerprint` match AND the LAN IP
 * differs.
 *
 * Security note: LAN mDNS TXT records (including `fullfp`) are unauthenticated plaintext
 * broadcasts and MUST NEVER be used to overwrite persisted `SavedVelaHost.lanIp` or `hostOs`.
 * Callers should pass matching candidate IPs strictly as ephemeral Happy Eyeballs QUIC dial hints
 * via [resolveEphemeralMdnsLanHints] and persist the verified LAN IP only after QUIC mTLS
 * certificate pinning succeeds.
 */
fun detectLanIpRefresh(
    savedFingerprint: String,
    currentLanIp: String,
    discoveredHosts: List<DiscoveredVelaHost>
): DiscoveredVelaHost? {
    val cleanSaved = savedFingerprint.trim().lowercase()
    if (!isHexString(cleanSaved, exactLen = 64)) return null
    val cleanCurrentIp = currentLanIp.trim()
    return discoveredHosts.firstOrNull { candidate ->
        candidate.lanIp.isNotBlank() &&
            candidate.lanIp != cleanCurrentIp &&
            candidate.fullFingerprint.length == 64 &&
            candidate.fullFingerprint.equals(cleanSaved, ignoreCase = true)
    }
}

/**
 * Pure JVM-testable helper returning ephemeral Happy Eyeballs dial hints (`"ip:port"`) from
 * unauthenticated mDNS advertisements whose fingerprint matches [savedFingerprint].
 *
 * These hints are NEVER persisted to `VelaHostStore` and NEVER passed to unpinned RFB `:5900`;
 * they only participate in mTLS-pinned QUIC connection racing.
 */
fun resolveEphemeralMdnsLanHints(
    savedFingerprint: String,
    currentLanIp: String,
    port: Int,
    discoveredHosts: List<DiscoveredVelaHost>
): List<String> {
    val cleanSaved = savedFingerprint.trim().lowercase()
    if (cleanSaved.length < 16) return emptyList()
    val cleanCurrentIp = currentLanIp.trim()
    val seen = HashSet<String>()
    val hints = ArrayList<String>()
    for (candidate in discoveredHosts) {
        val candidateIp = candidate.lanIp.trim()
        if (candidateIp.isEmpty() || candidateIp == cleanCurrentIp) continue
        if (candidateIp.any { it.isWhitespace() }) continue
        if (!candidate.matchesSavedFingerprint(cleanSaved)) continue
        val effectivePort = if (candidate.port in 1..65535) candidate.port else port
        val endpoint = if (candidateIp.contains(':') && !candidateIp.startsWith("[")) {
            "[$candidateIp]:$effectivePort"
        } else {
            "$candidateIp:$effectivePort"
        }
        if (seen.add(endpoint)) {
            hints.add(endpoint)
        }
    }
    return hints
}

private fun stripIpv6Zone(ip: String): String {
    val idx = ip.indexOf('%')
    return if (idx >= 0) ip.substring(0, idx) else ip
}

private fun isHexString(value: String, exactLen: Int? = null, minLen: Int = 1, maxLen: Int = 64): Boolean {
    if (exactLen != null && value.length != exactLen) return false
    if (value.length !in minLen..maxLen) return false
    for (c in value) {
        val hex = (c in '0'..'9') || (c in 'a'..'f') || (c in 'A'..'F')
        if (!hex) return false
    }
    return true
}

/**
 * Lifecycle-aware Android `NsdManager` browser for `_vela._udp.` LAN discovery.
 *
 * Uses a strictly sequential resolve queue so `resolveService` is never invoked concurrently
 * (avoiding Android's `NsdManager.FAILURE_ALREADY_ACTIVE` error), and carries zero runtime cost
 * once [stop] is called when leaving the Home screen.
 */
class VelaMdnsBrowser(context: Context) {
    private val nsdManager: NsdManager? =
        context.applicationContext.getSystemService(Context.NSD_SERVICE) as? NsdManager
    private val mainHandler = Handler(Looper.getMainLooper())
    private val lock = Any()

    private val _hosts = MutableStateFlow<List<DiscoveredVelaHost>>(emptyList())
    val hosts: StateFlow<List<DiscoveredVelaHost>> = _hosts.asStateFlow()

    private val resolvedByService = LinkedHashMap<String, DiscoveredVelaHost>()
    private val resolveQueue = ArrayDeque<NsdServiceInfo>()
    private val queuedNames = HashSet<String>()
    private var isResolving = false
    private var isDiscovering = false
    private var activeDiscoveryListener: NsdManager.DiscoveryListener? = null
    private var resolveTimeoutRunnable: Runnable? = null
    private var resolveGeneration = 0

    fun start() {
        val manager = nsdManager ?: return
        val listener: NsdManager.DiscoveryListener
        synchronized(lock) {
            if (isDiscovering) return
            isDiscovering = true
            listener = createDiscoveryListener()
            activeDiscoveryListener = listener
        }
        try {
            manager.discoverServices(
                DiscoveredVelaHost.SERVICE_TYPE,
                NsdManager.PROTOCOL_DNS_SD,
                listener
            )
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to start mDNS discovery: ${t.message}")
            synchronized(lock) {
                if (activeDiscoveryListener === listener) {
                    activeDiscoveryListener = null
                    isDiscovering = false
                }
            }
        }
    }

    fun stop() {
        val manager = nsdManager
        val listenerToStop: NsdManager.DiscoveryListener?
        synchronized(lock) {
            listenerToStop = activeDiscoveryListener
            activeDiscoveryListener = null
            isDiscovering = false
            isResolving = false
            resolveGeneration++
            resolveQueue.clear()
            queuedNames.clear()
            resolveTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
            resolveTimeoutRunnable = null
        }
        if (manager != null && listenerToStop != null) {
            try {
                manager.stopServiceDiscovery(listenerToStop)
            } catch (_: IllegalArgumentException) {
                // Listener was already stopped or never finished registering.
            } catch (t: Throwable) {
                Log.w(TAG, "Failed to stop mDNS discovery: ${t.message}")
            }
        }
    }

    private fun createDiscoveryListener(): NsdManager.DiscoveryListener {
        return object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(serviceType: String) {
                Log.d(TAG, "mDNS discovery started for $serviceType")
            }

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                val type = serviceInfo.serviceType ?: return
                if (!type.contains("_vela._udp")) return
                enqueueResolve(serviceInfo)
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                val serviceName = serviceInfo.serviceName ?: return
                synchronized(lock) {
                    resolvedByService.remove(serviceName)
                    emitSnapshotLocked()
                }
            }

            override fun onDiscoveryStopped(serviceType: String) {
                Log.d(TAG, "mDNS discovery stopped for $serviceType")
            }

            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.w(TAG, "mDNS startDiscovery failed code=$errorCode")
                synchronized(lock) {
                    isDiscovering = false
                    activeDiscoveryListener = null
                }
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {
                Log.w(TAG, "mDNS stopDiscovery failed code=$errorCode")
            }
        }
    }

    private fun enqueueResolve(serviceInfo: NsdServiceInfo) {
        val name = serviceInfo.serviceName ?: return
        synchronized(lock) {
            if (!isDiscovering) return
            if (queuedNames.add(name)) {
                resolveQueue.addLast(serviceInfo)
            }
            if (!isResolving) {
                pumpResolveQueueLocked()
            }
        }
    }

    private fun pumpResolveQueueLocked() {
        if (!isDiscovering) {
            isResolving = false
            return
        }
        val next = resolveQueue.removeFirstOrNull()
        if (next == null) {
            isResolving = false
            return
        }
        val nextName = next.serviceName
        if (nextName != null) {
            queuedNames.remove(nextName)
        }

        val manager = nsdManager
        if (manager == null) {
            isResolving = false
            return
        }

        isResolving = true
        val gen = ++resolveGeneration
        resolveTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
        val timeout = Runnable {
            synchronized(lock) {
                if (gen == resolveGeneration && isResolving) {
                    Log.w(TAG, "mDNS resolve timed out for ${next.serviceName}")
                    isResolving = false
                    pumpResolveQueueLocked()
                }
            }
        }
        resolveTimeoutRunnable = timeout
        mainHandler.postDelayed(timeout, RESOLVE_TIMEOUT_MS)

        @Suppress("DEPRECATION")
        val resolveListener = object : NsdManager.ResolveListener {
            override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                Log.w(TAG, "mDNS resolve failed for ${serviceInfo.serviceName} code=$errorCode")
                onResolveComplete(gen)
            }

            override fun onServiceResolved(serviceInfo: NsdServiceInfo) {
                val resolvedIp = extractPreferredIp(serviceInfo)
                val parsed = parseTxtAttributes(
                    attrs = serviceInfo.attributes ?: emptyMap(),
                    fallbackName = serviceInfo.serviceName.orEmpty(),
                    resolvedIp = resolvedIp,
                    resolvedPort = serviceInfo.port
                )
                synchronized(lock) {
                    if (isDiscovering && parsed != null) {
                        resolvedByService[parsed.serviceName] = parsed
                        emitSnapshotLocked()
                    }
                }
                onResolveComplete(gen)
            }
        }

        try {
            @Suppress("DEPRECATION")
            manager.resolveService(next, resolveListener)
        } catch (t: Throwable) {
            Log.w(TAG, "mDNS resolveService threw: ${t.message}")
            onResolveComplete(gen)
        }
    }

    private fun onResolveComplete(gen: Int) {
        synchronized(lock) {
            if (gen != resolveGeneration) return
            resolveTimeoutRunnable?.let { mainHandler.removeCallbacks(it) }
            resolveTimeoutRunnable = null
            isResolving = false
            pumpResolveQueueLocked()
        }
    }

    private fun extractPreferredIp(info: NsdServiceInfo): String {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            val addrs = info.hostAddresses
            val ipv4 = addrs.firstOrNull { it is Inet4Address && !it.isLoopbackAddress }
            if (ipv4 != null) {
                return ipv4.hostAddress.orEmpty()
            }
            val anyAddr = addrs.firstOrNull { !it.isLoopbackAddress }
            if (anyAddr != null) {
                return stripIpv6Zone(anyAddr.hostAddress.orEmpty())
            }
        }
        @Suppress("DEPRECATION")
        return stripIpv6Zone(info.host?.hostAddress.orEmpty())
    }

    private fun emitSnapshotLocked() {
        _hosts.value = resolvedByService.values
            .sortedWith(compareBy(String.CASE_INSENSITIVE_ORDER) { it.hostName })
    }

    companion object {
        private const val TAG = "VelaMdns"
        private const val RESOLVE_TIMEOUT_MS = 4_000L
    }
}
