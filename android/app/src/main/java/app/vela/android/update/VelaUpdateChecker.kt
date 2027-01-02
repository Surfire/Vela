package app.vela.android.update

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import app.vela.android.diagnostics.VelaDiagnosticLog
import app.vela.android.transport.VelaNativeClient
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.net.URL
import java.security.MessageDigest
import java.util.Locale
import java.util.TimeZone
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * Strict SemVer 2.0 version model (`MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]`) with full
 * prerelease precedence (`0.1.0-rc.1 < 0.1.0-rc.2 < 0.1.0`) and rejection of malformed forms
 * such as `"0.3"` or leading-zero identifiers like `"01.0.0"`.
 */
data class VelaSemVer(
    val major: Long,
    val minor: Long,
    val patch: Long,
    val prerelease: List<String> = emptyList()
) : Comparable<VelaSemVer> {

    val isPrerelease: Boolean get() = prerelease.isNotEmpty()

    override fun compareTo(other: VelaSemVer): Int {
        if (major != other.major) return major.compareTo(other.major)
        if (minor != other.minor) return minor.compareTo(other.minor)
        if (patch != other.patch) return patch.compareTo(other.patch)

        val aEmpty = prerelease.isEmpty()
        val bEmpty = other.prerelease.isEmpty()
        if (aEmpty && bEmpty) return 0
        if (aEmpty) return 1
        if (bEmpty) return -1

        val count = minOf(prerelease.size, other.prerelease.size)
        for (i in 0 until count) {
            val a = prerelease[i]
            val b = other.prerelease[i]
            if (a == b) continue
            val aIsNum = isAsciiDigitsOnly(a)
            val bIsNum = isAsciiDigitsOnly(b)
            return when {
                aIsNum && bIsNum -> a.toLong().compareTo(b.toLong())
                aIsNum -> -1 // SemVer §11.4.3: numeric identifiers have lower precedence than non-numeric
                bIsNum -> 1
                else -> a.compareTo(b)
            }
        }
        return prerelease.size.compareTo(other.prerelease.size)
    }

    override fun toString(): String {
        val core = "$major.$minor.$patch"
        return if (prerelease.isEmpty()) core else "$core-${prerelease.joinToString(".")}"
    }

    companion object {
        private fun isAsciiDigitsOnly(token: String): Boolean =
            token.isNotEmpty() && token.all { it in '0'..'9' }

        private fun isValidIdentChars(token: String): Boolean =
            token.isNotEmpty() && token.all { it in '0'..'9' || it in 'A'..'Z' || it in 'a'..'z' || it == '-' }

        private fun parseStrictNonNegativeLong(token: String): Long? {
            if (!isAsciiDigitsOnly(token)) return null
            if (token.length > 1 && token[0] == '0') return null
            return token.toLongOrNull()?.takeIf { it >= 0L }
        }

        private fun isValidPrereleaseIdentifier(token: String): Boolean {
            if (!isValidIdentChars(token)) return false
            if (isAsciiDigitsOnly(token)) {
                return parseStrictNonNegativeLong(token) != null
            }
            return true
        }

        fun parse(raw: String): VelaSemVer? {
            var s = raw.trim()
            if (s.isEmpty()) return null
            if (s.startsWith("v", ignoreCase = true)) {
                s = s.substring(1)
            }
            val plusIdx = s.indexOf('+')
            if (plusIdx >= 0) {
                val buildMeta = s.substring(plusIdx + 1)
                if (buildMeta.isEmpty() || !buildMeta.split('.').all(::isValidIdentChars)) {
                    return null
                }
                s = s.substring(0, plusIdx)
            }
            if (s.isEmpty()) return null

            val dashIdx = s.indexOf('-')
            val corePart = if (dashIdx >= 0) s.substring(0, dashIdx) else s
            val prePart = if (dashIdx >= 0) s.substring(dashIdx + 1) else ""

            val nums = corePart.split('.')
            if (nums.size != 3) return null
            val major = parseStrictNonNegativeLong(nums[0]) ?: return null
            val minor = parseStrictNonNegativeLong(nums[1]) ?: return null
            val patch = parseStrictNonNegativeLong(nums[2]) ?: return null

            val prerelease = if (dashIdx >= 0) {
                if (prePart.isEmpty()) return null
                val parts = prePart.split('.')
                if (parts.any { !isValidPrereleaseIdentifier(it) }) return null
                parts
            } else {
                emptyList()
            }

            return VelaSemVer(major, minor, patch, prerelease)
        }
    }
}

enum class VelaUpdateChannel(val key: String, val label: String) {
    STABLE("stable", "正式版"),
    PRERELEASE("prerelease", "抢先版");

    companion object {
        fun fromKey(raw: String?): VelaUpdateChannel {
            return entries.firstOrNull { it.key.equals(raw?.trim(), ignoreCase = true) } ?: STABLE
        }
    }
}

data class VelaAndroidRelease(
    val version: String,
    val versionCode: Int,
    val url: String,
    val sha256: String,
    val notes: String,
    val minSdk: Int,
    val abi: String? = null
)

enum class ManifestSignatureResult {
    VERIFIED,
    SKIPPED_NO_KEY_OR_SIGNATURE,
    SKIPPED_NATIVE_UNAVAILABLE,
    MISSING_SIGNATURE,
    INVALID
}

/**
 * Real-time download telemetry reported to the UI during APK download.
 * `fraction` is in `0f..1f` when `totalBytes > 0`, or `-1f` while probing/indeterminate.
 */
data class VelaDownloadProgress(
    val fraction: Float,
    val downloadedBytes: Long,
    val totalBytes: Long,
    val bytesPerSecond: Long,
    val sourceId: String,
    val sourceLabel: String
) {
    fun formatStatusLine(): String {
        if (sourceLabel.isBlank()) {
            return "正在测速优选下载节点…"
        }
        val parts = mutableListOf(sourceLabel)
        if (bytesPerSecond > 0L) {
            parts.add(VelaUpdateChecker.formatTransferSpeed(bytesPerSecond))
        } else if (downloadedBytes == 0L) {
            parts.add("连接中…")
        }
        if (totalBytes > 0L) {
            parts.add("${VelaUpdateChecker.formatByteSize(downloadedBytes)} / ${VelaUpdateChecker.formatByteSize(totalBytes)}")
        } else if (downloadedBytes > 0L) {
            parts.add(VelaUpdateChecker.formatByteSize(downloadedBytes))
        }
        return parts.joinToString(" · ")
    }
}

/**
 * Non-security IOException thrown when a download source stalls or trickles below the
 * configured throughput floor while untried fallback sources remain available.
 */
class SlowDownloadException(message: String) : IOException(message)

/**
 * Pure, deterministic throughput & stall watchdog for streaming downloads.
 * Enforces `minThroughputBytesPerSec` ONLY when `enforceMinThroughput == true` (i.e. untried
 * fallback sources still exist) so users on genuinely slow networks still complete on the last source.
 */
internal class DownloadSpeedWatchdog(
    private val startedAtMs: Long,
    private val minThroughputBytesPerSec: Long = VelaUpdateChecker.MIN_DOWNLOAD_BYTES_PER_SEC,
    private val warmupMs: Long = VelaUpdateChecker.SPEED_WARMUP_MS,
    private val stallTimeoutMs: Long = VelaUpdateChecker.STALL_TIMEOUT_MS,
    private val windowResetMs: Long = VelaUpdateChecker.SPEED_WINDOW_MS,
    private val enforceMinThroughput: Boolean = true
) : AutoCloseable {
    private var nativeHandle: Long = VelaUpdateChecker.createNativeWatchdog(
        startedAtMs = startedAtMs,
        minBytesPerSec = if (enforceMinThroughput) minThroughputBytesPerSec else 0L,
        graceMs = warmupMs,
        stallWindowMs = stallTimeoutMs
    )
    private var lastByteAtMs: Long = startedAtMs
    private var windowStartMs: Long = startedAtMs
    private var windowBytes: Long = 0L
    private var totalBytes: Long = 0L

    fun onChunk(nowMs: Long, bytesJustRead: Int): String? {
        if (bytesJustRead > 0) {
            lastByteAtMs = nowMs
            totalBytes += bytesJustRead
            windowBytes += bytesJustRead
        }
        return evaluate(nowMs)
    }

    fun evaluate(nowMs: Long): String? {
        val handle = nativeHandle
        if (handle != 0L) {
            val action = VelaUpdateChecker.stepNativeWatchdog(handle, nowMs, totalBytes)
            if (action != null) {
                return if (action == VelaUpdateChecker.WATCHDOG_ACTION_STALL_ABORT) {
                    val stalledMs = (nowMs - lastByteAtMs).coerceAtLeast(0L)
                    if (stalledMs >= stallTimeoutMs) {
                        "下载停滞超过 ${stallTimeoutMs / 1000L}s"
                    } else {
                        "下载速度过慢 (${VelaUpdateChecker.formatTransferSpeed(currentBytesPerSecond(nowMs))})"
                    }
                } else {
                    slideDisplayWindowIfNeeded(nowMs)
                    null
                }
            }
        }
        val stalledMs = (nowMs - lastByteAtMs).coerceAtLeast(0L)
        if (stalledMs >= stallTimeoutMs) {
            return "下载停滞超过 ${stallTimeoutMs / 1000L}s"
        }
        if (!enforceMinThroughput) {
            return null
        }
        val elapsedTotalMs = (nowMs - startedAtMs).coerceAtLeast(0L)
        if (elapsedTotalMs < warmupMs) {
            return null
        }
        val windowElapsedMs = (nowMs - windowStartMs).coerceAtLeast(1L)
        if (windowElapsedMs >= warmupMs) {
            val windowRate = (windowBytes * 1000L) / windowElapsedMs
            if (windowRate < minThroughputBytesPerSec) {
                return "下载速度过慢 (${VelaUpdateChecker.formatTransferSpeed(windowRate)})"
            }
            if (windowElapsedMs >= windowResetMs) {
                // Slide window forward AFTER confirming healthy throughput (matching Rust watchdog).
                windowStartMs = nowMs - (warmupMs / 2L)
                windowBytes = (windowRate * (warmupMs / 2L)) / 1000L
            }
        }
        return null
    }

    private fun slideDisplayWindowIfNeeded(nowMs: Long) {
        val windowElapsedMs = (nowMs - windowStartMs).coerceAtLeast(1L)
        if (windowElapsedMs >= windowResetMs) {
            val windowRate = (windowBytes * 1000L) / windowElapsedMs
            windowStartMs = nowMs - (warmupMs / 2L)
            windowBytes = (windowRate * (warmupMs / 2L)) / 1000L
        }
    }

    fun currentBytesPerSecond(nowMs: Long): Long {
        val windowElapsedMs = (nowMs - windowStartMs).coerceAtLeast(1L)
        if (windowBytes > 0L && windowElapsedMs >= 300L) {
            return (windowBytes * 1000L) / windowElapsedMs
        }
        val totalElapsedMs = (nowMs - startedAtMs).coerceAtLeast(1L)
        return if (totalBytes > 0L && totalElapsedMs >= 300L) {
            (totalBytes * 1000L) / totalElapsedMs
        } else {
            0L
        }
    }

    override fun close() {
        val handle = nativeHandle
        if (handle != 0L) {
            nativeHandle = 0L
            VelaUpdateChecker.freeNativeWatchdog(handle)
        }
    }
}

internal data class DownloadCandidate(
    val id: String,
    val label: String,
    val url: String,
    val isDirect: Boolean,
    val mirrorPrefix: String?,
    val urlValidator: (String) -> Boolean
)

internal data class ProbeScore(
    val candidateId: String,
    val bytesPerSecond: Long,
    val elapsedMs: Long
)

/**
 * Self-contained Android update checker & verified APK downloader/installer backed by GitHub Releases.
 * Enforces an explicit HTTPS host allowlist (`github.com`, `objects.githubusercontent.com`) across
 * manifests, APK downloads, and every HTTP redirect hop.
 */
object VelaUpdateChecker {
    const val STABLE_MANIFEST_URL =
        "https://github.com/Surfire/Vela/releases/latest/download/vela-update-android.json"
    const val STABLE_FEED_RAW_URL =
        "https://raw.githubusercontent.com/Surfire/Vela/update-feed/android-stable.json"
    const val PRERELEASE_FEED_RAW_URL =
        "https://raw.githubusercontent.com/Surfire/Vela/update-feed/android-prerelease.json"
    const val RELEASES_API_URL =
        "https://api.github.com/repos/Surfire/Vela/releases?per_page=10"
    const val ANDROID_MANIFEST_ASSET_NAME = "vela-update-android.json"
    const val DEFAULT_ANDROID_ABI = "arm64-v8a"
    const val OFFICIAL_RELEASES_URL_PREFIX = "https://github.com/Surfire/Vela/releases/"
    internal const val WATCHDOG_ACTION_CONTINUE = 0
    internal const val WATCHDOG_ACTION_STALL_ABORT = 1

    /** Embedded 32-byte Ed25519 release signing public key (lowercase hex). */
    const val EMBEDDED_MANIFEST_PUBLIC_KEY_HEX =
        "08c28947ff13c66ff4e6b6569df6786edb7ce1e1d435783c995aaf81607a8002"

    internal val UPDATE_FEED_CDN_BASES: List<String> = listOf(
        "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/",
        "https://cdn.jsdelivr.net/gh/Surfire/Vela@update-feed/"
    )
    internal val ALLOWED_CDN_HOSTS: Set<String> = setOf(
        "fastly.jsdelivr.net",
        "gcore.jsdelivr.net",
        "cdn.jsdelivr.net"
    )
    internal val DEFAULT_GITHUB_MIRROR_PREFIXES: List<String> = listOf(
        "https://gh-proxy.org/",
        "https://ghfast.top/",
        "https://gh-proxy.com/",
        "https://hk.gh-proxy.com/"
    )

    internal val ALLOWED_DOWNLOAD_HOSTS: Set<String> = setOf(
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com"
    )
    internal val ALLOWED_METADATA_HOSTS: Set<String> = ALLOWED_DOWNLOAD_HOSTS + "api.github.com"

    /**
     * Immutable pinned 32-byte Ed25519 release manifest public key (lowercase hex).
     * Strictly enforced (fail-closed) for all Tier 1/2/3 detached `.sig` verifications.
     */
    const val pinnedManifestPublicKey: String = EMBEDDED_MANIFEST_PUBLIC_KEY_HEX

    // --- Shared Rust `vela-domain::updater` JNI Bridge (with pure-JVM fallback) ---

    private val nativeUpdaterLoaded: Boolean by lazy {
        try {
            System.loadLibrary("vela_ffi")
            true
        } catch (_: UnsatisfiedLinkError) {
            false
        } catch (_: Throwable) {
            false
        }
    }

    @JvmStatic
    private external fun nativePlanFeedUrls(
        channel: String,
        platform: String,
        mirrorPrefixesJson: String?
    ): String?

    @JvmStatic
    private external fun nativeValidateDownloadUrl(
        url: String,
        allowedMirrorsJson: String?
    ): Boolean

    @JvmStatic
    private external fun nativeVerifyManifest(
        manifestJson: String,
        signatureB64: String,
        expectedChannel: String,
        expectedPlatform: String
    ): String?

    @JvmStatic
    private external fun nativeWatchdogNew(
        minBytesPerSec: Long,
        graceMs: Long,
        stallWindowMs: Long
    ): Long

    @JvmStatic
    private external fun nativeWatchdogStep(
        handle: Long,
        nowMs: Long,
        totalBytes: Long
    ): Int

    @JvmStatic
    private external fun nativeWatchdogFree(handle: Long)

    private sealed interface NativeCallResult<out T> {
        data class Ready<T>(val value: T) : NativeCallResult<T>
        data object Unavailable : NativeCallResult<Nothing>
    }

    private sealed interface AbiResolution {
        data class Selected(val abi: String, val url: String, val sha256: String) : AbiResolution
        data object Unsupported : AbiResolution
        data object Invalid : AbiResolution
    }

    private sealed interface VerifiedManifestResult {
        data class Matched(val release: VelaAndroidRelease) : VerifiedManifestResult
        data object UnsupportedAbi : VerifiedManifestResult
        data object Invalid : VerifiedManifestResult
    }

    internal fun deviceSupportedAbis(): List<String> {
        val raw = runCatching { Build.SUPPORTED_ABIS }.getOrNull()
        val cleaned = raw
            ?.mapNotNull { it?.trim()?.lowercase(Locale.US)?.takeIf(String::isNotEmpty) }
            ?.distinct()
            .orEmpty()
        // Plain JVM unit tests (non-Robolectric) expose `Build.SUPPORTED_ABIS == null/empty`;
        // fall back to arm64-v8a only when Android Build ABI metadata is absent.
        return cleaned.ifEmpty { listOf(DEFAULT_ANDROID_ABI) }
    }

    private fun normalizeSupportedAbis(supportedAbis: List<String>): List<String> =
        supportedAbis
            .mapNotNull { it.trim().lowercase(Locale.US).takeIf(String::isNotEmpty) }
            .distinct()

    private fun resolveAbiAsset(
        obj: JSONObject,
        fallbackUrl: String,
        fallbackSha256: String,
        supportedAbis: List<String>
    ): AbiResolution {
        val normalizedAbis = normalizeSupportedAbis(supportedAbis)
        if (normalizedAbis.isEmpty()) return AbiResolution.Unsupported

        if (obj.has("abis") && !obj.isNull("abis")) {
            val abisObj = obj.optJSONObject("abis") ?: return AbiResolution.Invalid
            val entriesByAbi = LinkedHashMap<String, JSONObject>()
            val keys = abisObj.keys()
            while (keys.hasNext()) {
                val rawKey = keys.next()
                val entry = abisObj.optJSONObject(rawKey) ?: return AbiResolution.Invalid
                val keyNorm = rawKey.trim().lowercase(Locale.US)
                if (keyNorm.isEmpty()) return AbiResolution.Invalid
                entriesByAbi[keyNorm] = entry
            }
            for (abi in normalizedAbis) {
                val entry = entriesByAbi[abi] ?: continue
                val abiUrl = entry.optString("url", "").trim()
                val abiSha = entry.optString("sha256", "").trim().lowercase(Locale.US)
                if (!isAllowedDownloadUrl(abiUrl) || !isValidSha256Hex(abiSha)) {
                    return AbiResolution.Invalid
                }
                return AbiResolution.Selected(abi = abi, url = abiUrl, sha256 = abiSha)
            }
            return AbiResolution.Unsupported
        }

        // Legacy manifests without an `abis` map only ship `arm64-v8a`; 32-bit-only devices must
        // refuse gracefully instead of downloading an incompatible arm64 APK.
        return if (DEFAULT_ANDROID_ABI in normalizedAbis) {
            AbiResolution.Selected(abi = DEFAULT_ANDROID_ABI, url = fallbackUrl, sha256 = fallbackSha256)
        } else {
            AbiResolution.Unsupported
        }
    }

    private fun tryPlanFeedUrlsNative(
        channel: VelaUpdateChannel,
        mirrorPrefixesJson: String?
    ): NativeCallResult<List<String>?> {
        if (!nativeUpdaterLoaded) return NativeCallResult.Unavailable
        return try {
            val rawJson = nativePlanFeedUrls(channel.key, "android", mirrorPrefixesJson)
                ?: return NativeCallResult.Ready(null)
            val arr = JSONArray(rawJson)
            val out = ArrayList<String>(arr.length())
            for (i in 0 until arr.length()) {
                val item = arr.optString(i, "")
                if (item.isNotEmpty()) out.add(item)
            }
            NativeCallResult.Ready(out)
        } catch (_: UnsatisfiedLinkError) {
            NativeCallResult.Unavailable
        } catch (_: Throwable) {
            NativeCallResult.Ready(null)
        }
    }

    private fun tryValidateDownloadUrlNative(
        url: String,
        allowedMirrorsJson: String?
    ): Boolean? {
        if (!nativeUpdaterLoaded) return null
        return try {
            nativeValidateDownloadUrl(url, allowedMirrorsJson)
        } catch (_: UnsatisfiedLinkError) {
            null
        } catch (_: Throwable) {
            false
        }
    }

    private fun tryVerifyManifestNative(
        manifestJson: String,
        signatureB64: String,
        expectedChannel: String,
        supportedAbis: List<String>
    ): NativeCallResult<VerifiedManifestResult> {
        if (!nativeUpdaterLoaded) return NativeCallResult.Unavailable
        return try {
            val normalizedJson = nativeVerifyManifest(
                manifestJson,
                signatureB64,
                expectedChannel,
                "android"
            ) ?: return NativeCallResult.Ready(VerifiedManifestResult.Invalid)
            val obj = JSONObject(normalizedJson)
            val version = obj.optString("version", "").trim()
            val build = obj.optString("build", "0").trim().toIntOrNull() ?: 0
            val url = obj.optString("url", "").trim()
            val sha256 = obj.optString("sha256", "").trim().lowercase(Locale.US)
            val notes = obj.optString("notes", "").trim()
            val minSdk = if (obj.isNull("min_os")) {
                28
            } else {
                obj.optString("min_os", "28").trim().toIntOrNull()?.coerceAtLeast(1) ?: 28
            }
            if (version.isEmpty() || url.isEmpty() || !isValidSha256Hex(sha256)) {
                return NativeCallResult.Ready(VerifiedManifestResult.Invalid)
            }
            val rawManifestObj = JSONObject(manifestJson.trim())
            val abiResult = when (val resolved = resolveAbiAsset(rawManifestObj, url, sha256, supportedAbis)) {
                is AbiResolution.Selected -> VerifiedManifestResult.Matched(
                    VelaAndroidRelease(
                        version = version,
                        versionCode = build,
                        url = resolved.url,
                        sha256 = resolved.sha256,
                        notes = notes,
                        minSdk = minSdk,
                        abi = resolved.abi
                    )
                )
                AbiResolution.Unsupported -> VerifiedManifestResult.UnsupportedAbi
                AbiResolution.Invalid -> VerifiedManifestResult.Invalid
            }
            NativeCallResult.Ready(abiResult)
        } catch (_: UnsatisfiedLinkError) {
            NativeCallResult.Unavailable
        } catch (_: Throwable) {
            NativeCallResult.Ready(VerifiedManifestResult.Invalid)
        }
    }

    internal fun createNativeWatchdog(
        startedAtMs: Long,
        minBytesPerSec: Long,
        graceMs: Long,
        stallWindowMs: Long
    ): Long {
        if (!nativeUpdaterLoaded) return 0L
        return try {
            val h = nativeWatchdogNew(
                minBytesPerSec.coerceAtLeast(0L),
                graceMs.coerceAtLeast(0L),
                stallWindowMs.coerceAtLeast(0L)
            )
            if (h != 0L) {
                nativeWatchdogStep(h, startedAtMs.coerceAtLeast(0L), 0L)
            }
            h
        } catch (_: UnsatisfiedLinkError) {
            0L
        } catch (_: Throwable) {
            0L
        }
    }

    internal fun stepNativeWatchdog(handle: Long, nowMs: Long, totalBytes: Long): Int? {
        if (handle == 0L || !nativeUpdaterLoaded) return null
        return try {
            nativeWatchdogStep(handle, nowMs.coerceAtLeast(0L), totalBytes.coerceAtLeast(0L))
        } catch (_: UnsatisfiedLinkError) {
            null
        } catch (_: Throwable) {
            null
        }
    }

    internal fun freeNativeWatchdog(handle: Long) {
        if (handle == 0L || !nativeUpdaterLoaded) return
        try {
            nativeWatchdogFree(handle)
        } catch (_: UnsatisfiedLinkError) {
        } catch (_: Throwable) {
        }
    }

    /**
     * Plans ordered, origin-pinned HTTPS update-feed URLs via shared Rust `vela_updater_plan_urls`
     * with a deterministic local fallback when running pure-JVM tests without `libvela_ffi.so`.
     */
    fun planFeedUrls(
        channel: VelaUpdateChannel,
        mirrorPrefixesJson: String? = null
    ): List<String>? {
        when (val native = tryPlanFeedUrlsNative(channel, mirrorPrefixesJson)) {
            is NativeCallResult.Ready -> return native.value
            NativeCallResult.Unavailable -> {}
        }
        val fileName = "android-${channel.key}.json"
        val rawFeedUrl = "https://raw.githubusercontent.com/Surfire/Vela/update-feed/$fileName"
        val mirrors = if (mirrorPrefixesJson.isNullOrBlank()) {
            DEFAULT_GITHUB_MIRROR_PREFIXES
        } else {
            val arr = runCatching { JSONArray(mirrorPrefixesJson.trim()) }.getOrNull() ?: return null
            val parsed = ArrayList<String>(arr.length())
            for (i in 0 until arr.length()) {
                val valid = validateMirrorPrefixLocal(arr.optString(i, "")) ?: return null
                if (valid !in parsed) parsed.add(valid)
            }
            parsed
        }
        val out = ArrayList<String>(UPDATE_FEED_CDN_BASES.size + 1 + mirrors.size)
        for (base in UPDATE_FEED_CDN_BASES) out.add("$base$fileName")
        out.add(rawFeedUrl)
        for (prefix in mirrors) out.add("$prefix$rawFeedUrl")
        return out
    }

    internal fun resolveValidatedRedirectUrl(
        currentUrl: String,
        locationHeader: String,
        allowedHosts: Set<String>
    ): String? = resolveValidatedRedirectUrl(currentUrl, locationHeader) { url ->
        when (allowedHosts) {
            ALLOWED_DOWNLOAD_HOSTS -> isAllowedDownloadUrl(url)
            ALLOWED_METADATA_HOSTS -> isAllowedMetadataUrl(url)
            else -> isAllowedHostUrl(url, allowedHosts)
        }
    }

    internal fun resolveValidatedRedirectUrl(
        currentUrl: String,
        locationHeader: String,
        validator: (String) -> Boolean
    ): String? {
        val trimmed = locationHeader.trim()
        if (trimmed.isEmpty()) return null
        return try {
            val resolved = URI(currentUrl).resolve(trimmed).toString()
            if (validator(resolved)) resolved else null
        } catch (_: Throwable) {
            null
        }
    }

    private const val MAX_REDIRECT_HOPS = 5
    private const val DIRECT_CONNECT_TIMEOUT_MS = 4_500
    private const val DIRECT_READ_TIMEOUT_MS = 6_000
    private const val CDN_CONNECT_TIMEOUT_MS = 4_500
    private const val CDN_READ_TIMEOUT_MS = 8_000
    internal const val CDN_FRESHNESS_GRACE_MS = 1_500L
    internal const val STALE_CDN_DIRECT_WAIT_MS = 5_000L
    private const val PROBE_CONNECT_TIMEOUT_MS = 3_000
    private const val PROBE_READ_TIMEOUT_MS = 4_000
    private const val PROBE_COLLECT_GRACE_MS = 900L
    private const val PROBE_OVERALL_TIMEOUT_MS = 4_500L
    private const val PROBE_RANGE_BYTES = 65_536
    private const val DOWNLOAD_CONNECT_TIMEOUT_MS = 5_000
    private const val DOWNLOAD_READ_TIMEOUT_MS = 8_000
    internal const val MIN_DOWNLOAD_BYTES_PER_SEC = 100L * 1024L
    internal const val SPEED_WARMUP_MS = 4_500L
    internal const val STALL_TIMEOUT_MS = 6_500L
    internal const val SPEED_WINDOW_MS = 8_000L
    private const val MIRROR_CACHE_TTL_MS = 5L * 60L * 1000L
    private const val MAX_MANIFEST_BYTES = 256 * 1024
    private const val MAX_MIRRORS_BYTES = 64 * 1024
    private const val MAX_SIG_BYTES = 1024

    private val CHINA_TIMEZONE_IDS = setOf(
        "Asia/Shanghai",
        "Asia/Chongqing",
        "Asia/Harbin",
        "Asia/Urumqi"
    )

    // Session route memory: avoids hitting a known-unreachable GitHub direct path again on download.
    @Volatile
    internal var lastDirectCheckSucceeded: Boolean? = null

    @Volatile
    internal var lastFastestMirrorPrefix: String? = null

    @Volatile
    private var cachedMirrors: List<String>? = null

    @Volatile
    private var cachedMirrorsAtMs: Long = 0L

    internal fun isChinaNetworkHint(
        countryCode: String = Locale.getDefault().country,
        timeZoneId: String = TimeZone.getDefault().id
    ): Boolean {
        return countryCode.equals("CN", ignoreCase = true) || timeZoneId in CHINA_TIMEZONE_IDS
    }

    internal fun formatTransferSpeed(bytesPerSecond: Long): String {
        if (bytesPerSecond <= 0L) return "0 KB/s"
        return if (bytesPerSecond >= 1024L * 1024L) {
            String.format(Locale.US, "%.1f MB/s", bytesPerSecond / (1024.0 * 1024.0))
        } else {
            "${(bytesPerSecond / 1024L).coerceAtLeast(1L)} KB/s"
        }
    }

    internal fun formatByteSize(bytes: Long): String {
        val safe = bytes.coerceAtLeast(0L)
        return if (safe >= 1024L * 1024L) {
            String.format(Locale.US, "%.1f MB", safe / (1024.0 * 1024.0))
        } else {
            "${(safe / 1024L).coerceAtLeast(1L)} KB"
        }
    }

    internal fun resetSessionRouteCacheForTest() {
        lastDirectCheckSucceeded = null
        lastFastestMirrorPrefix = null
        cachedMirrors = null
        cachedMirrorsAtMs = 0L
    }

    /**
     * Delegates to shared Rust `vela_updater_validate_url` when `libvela_ffi.so` is loaded,
     * falling back cleanly to the equivalent pure-JVM allowlist check in unit tests.
     */
    fun isAllowedDownloadUrl(rawUrl: String): Boolean {
        val trimmed = rawUrl.trim()
        tryValidateDownloadUrlNative(trimmed, null)?.let { return it }
        if (!isAllowedHostUrl(trimmed, ALLOWED_DOWNLOAD_HOSTS)) return false
        return try {
            val uri = URI(trimmed)
            val host = uri.host?.lowercase() ?: return false
            val rawPath = uri.rawPath ?: return false
            when (host) {
                "github.com" -> isOfficialGitHubReleaseUrl(trimmed)
                "objects.githubusercontent.com", "release-assets.githubusercontent.com" -> rawPath.length > 1
                else -> false
            }
        } catch (_: Throwable) {
            false
        }
    }

    /**
     * Validates that a metadata/API request or redirect hop uses HTTPS without credentials or
     * unsafe path syntax and stays strictly pinned to:
     * - `api.github.com/repos/Surfire/Vela/...`
     * - `github.com/Surfire/Vela/releases/...`
     * - `objects.githubusercontent.com/...` or `release-assets.githubusercontent.com/...`
     */
    fun isAllowedMetadataUrl(rawUrl: String): Boolean {
        val trimmed = rawUrl.trim()
        if (!isAllowedHostUrl(trimmed, ALLOWED_METADATA_HOSTS)) return false
        return try {
            val uri = URI(trimmed)
            val host = uri.host?.lowercase() ?: return false
            val rawPath = uri.rawPath ?: return false
            when (host) {
                "api.github.com" -> rawPath.lowercase().startsWith("/repos/surfire/vela/")
                "github.com" -> isOfficialGitHubReleaseUrl(trimmed)
                "objects.githubusercontent.com", "release-assets.githubusercontent.com" -> rawPath.length > 1
                else -> false
            }
        } catch (_: Throwable) {
            false
        }
    }

    /**
     * Returns `true` when `rawUrl` points strictly to Vela's official `Surfire/Vela/releases/` path,
     * rejecting `..` segments and any `%`-encoded traversal sequences.
     */
    fun isOfficialGitHubReleaseUrl(rawUrl: String): Boolean {
        val trimmed = rawUrl.trim()
        if (!isAllowedHostUrl(trimmed, ALLOWED_DOWNLOAD_HOSTS)) return false
        return try {
            val uri = URI(trimmed)
            val rawPath = uri.rawPath ?: return false
            val prefix = "/surfire/vela/releases/"
            "github.com".equals(uri.host, ignoreCase = true) &&
                !hasUnsafePathSyntax(rawPath) &&
                rawPath.lowercase().startsWith(prefix) &&
                rawPath.length > prefix.length
        } catch (_: Throwable) {
            false
        }
    }

    /**
     * Returns `true` when `rawUrl` points strictly to Vela's official `Surfire/Vela/update-feed/`
     * branch on `raw.githubusercontent.com` (used for Tier-3 mirror fallback on prerelease channel).
     */
    fun isOfficialGitHubRawFeedUrl(rawUrl: String): Boolean {
        val trimmed = rawUrl.trim()
        if (!isAllowedHostUrl(trimmed, setOf("raw.githubusercontent.com"))) return false
        return try {
            val path = URI(trimmed).rawPath ?: return false
            val prefix = "/surfire/vela/update-feed/"
            !hasUnsafePathSyntax(path) &&
                path.lowercase().startsWith(prefix) &&
                path.length > prefix.length
        } catch (_: Throwable) {
            false
        }
    }

    internal fun mirrorManifestUrlForChannel(channel: VelaUpdateChannel): String = when (channel) {
        VelaUpdateChannel.STABLE -> STABLE_FEED_RAW_URL
        VelaUpdateChannel.PRERELEASE -> PRERELEASE_FEED_RAW_URL
    }

    /**
     * Validates that `rawUrl` points strictly to Vela's Ed25519-signed `update-feed` branch
     * on an allowlisted jsDelivr CDN host.
     */
    fun isAllowedCdnFeedUrl(rawUrl: String): Boolean {
        val trimmed = rawUrl.trim()
        if (!isAllowedHostUrl(trimmed, ALLOWED_CDN_HOSTS)) return false
        return try {
            val path = URI(trimmed).rawPath ?: return false
            val prefix = "/gh/surfire/vela@update-feed/"
            if (hasUnsafePathSyntax(path)) return false
            path.lowercase().startsWith(prefix) && path.length > prefix.length
        } catch (_: Throwable) {
            false
        }
    }

    /**
     * Validates and normalizes an HTTPS GitHub mirror prefix (e.g. `https://gh-proxy.org/`),
     * delegating to shared Rust `vela_updater_plan_urls` when `libvela_ffi.so` is loaded and
     * falling back cleanly in pure-JVM tests.
     */
    fun validateMirrorPrefix(raw: String): String? {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return null
        val singleArrayJson = JSONArray().put(trimmed).toString()
        when (val native = tryPlanFeedUrlsNative(VelaUpdateChannel.STABLE, singleArrayJson)) {
            is NativeCallResult.Ready -> {
                val mirrored = native.value?.lastOrNull() ?: return null
                return if (mirrored.length > STABLE_FEED_RAW_URL.length && mirrored.endsWith(STABLE_FEED_RAW_URL)) {
                    mirrored.dropLast(STABLE_FEED_RAW_URL.length)
                } else {
                    null
                }
            }
            NativeCallResult.Unavailable -> return validateMirrorPrefixLocal(trimmed)
        }
    }

    private fun validateMirrorPrefixLocal(trimmed: String): String? {
        if (trimmed.isEmpty()) return null
        if (trimmed.any { it.code <= 0x20 || it.code == 0x7F || it == '\\' || it == '%' }) return null
        return try {
            val uri = URI(trimmed)
            if (!"https".equals(uri.scheme, ignoreCase = true)) return null
            if (!uri.rawUserInfo.isNullOrEmpty()) return null
            if (uri.port != -1 && uri.port != 443) return null
            if (!uri.rawQuery.isNullOrEmpty() || !uri.rawFragment.isNullOrEmpty()) return null
            val rawHost = uri.host?.lowercase() ?: return null
            if (!isValidPublicMirrorHost(rawHost)) {
                return null
            }
            val path = (uri.rawPath ?: "").ifEmpty { "/" }
            if (hasUnsafePathSyntax(path)) return null
            val normalized = "https://$rawHost$path"
            if (normalized.endsWith("/")) normalized else "$normalized/"
        } catch (_: Throwable) {
            null
        }
    }

    /**
     * Parses a signed `mirrors.json` document into a deduplicated list of validated HTTPS mirror prefixes.
     */
    fun parseMirrorsManifest(json: String): List<String>? {
        return try {
            val obj = JSONObject(json.trim())
            if (obj.optInt("version", 0) < 1) return null
            val arr = obj.optJSONArray("github_mirrors") ?: return null
            val out = ArrayList<String>()
            val cap = minOf(arr.length(), 16)
            for (i in 0 until cap) {
                val raw = arr.optString(i, "")
                val valid = validateMirrorPrefix(raw)
                if (valid != null && valid !in out) {
                    out.add(valid)
                }
            }
            out.takeIf { it.isNotEmpty() }
        } catch (_: Throwable) {
            null
        }
    }

    /**
     * Rewrites an official `https://github.com/Surfire/Vela/releases/...` (or signed `update-feed`
     * raw feed) URL through a validated HTTPS mirror prefix.
     */
    fun applyGitHubMirrorPrefix(mirrorPrefix: String, githubUrl: String): String? {
        val prefix = validateMirrorPrefix(mirrorPrefix) ?: return null
        if (!isOfficialGitHubReleaseUrl(githubUrl) && !isOfficialGitHubRawFeedUrl(githubUrl)) return null
        return "$prefix${githubUrl.trim()}"
    }

    /**
     * Validates a mirror download/redirect URL via shared Rust `vela_updater_validate_url` when
     * `libvela_ffi.so` is loaded, falling back cleanly in pure-JVM tests.
     */
    fun isAllowedMirrorUrl(rawUrl: String, mirrorHost: String): Boolean {
        val cleanMirror = mirrorHost.trim().lowercase()
        val mirrorPrefix = validateMirrorPrefix("https://$cleanMirror/") ?: return false
        val mirrorsJson = JSONArray().put(mirrorPrefix).toString()
        tryValidateDownloadUrlNative(rawUrl.trim(), mirrorsJson)?.let { return it }
        return isAllowedMirrorRequestUrl(rawUrl, cleanMirror, allowRawFeed = false)
    }

    /**
     * Validates a Tier-3 mirror feed request/redirect hop: allows ONLY the active public mirror
     * host (with any embedded upstream URL pinned to official GitHub releases or update-feed),
     * pinned official GitHub release paths, or pinned `raw.githubusercontent.com/Surfire/Vela/update-feed/`.
     */
    internal fun isAllowedMirrorFeedUrl(rawUrl: String, mirrorHost: String): Boolean =
        isAllowedMirrorRequestUrl(rawUrl, mirrorHost, allowRawFeed = true)

    private fun isAllowedMirrorRequestUrl(
        rawUrl: String,
        mirrorHost: String,
        allowRawFeed: Boolean
    ): Boolean {
        val cleanMirror = mirrorHost.trim().lowercase()
        if (!isValidPublicMirrorHost(cleanMirror)) return false
        val trimmed = rawUrl.trim()
        val allowedHosts = if (allowRawFeed) {
            ALLOWED_DOWNLOAD_HOSTS + "raw.githubusercontent.com" + cleanMirror
        } else {
            ALLOWED_DOWNLOAD_HOSTS + cleanMirror
        }
        if (!isAllowedHostUrl(trimmed, allowedHosts)) return false
        return try {
            val uri = URI(trimmed)
            val host = uri.host?.lowercase() ?: return false
            val rawPath = uri.rawPath ?: return false
            when (host) {
                cleanMirror -> {
                    if (rawPath.length <= 1) return false
                    val pathLower = rawPath.lowercase()
                    if (pathLower.contains("://")) {
                        val pos = pathLower.indexOf("https://")
                        if (pos < 0 || pathLower.substring(0, pos).contains("://")) return false
                        val embedded = buildString {
                            append(rawPath.substring(pos))
                            if (!uri.rawQuery.isNullOrEmpty()) {
                                append('?').append(uri.rawQuery)
                            }
                        }
                        isOfficialGitHubReleaseUrl(embedded) ||
                            (allowRawFeed && isOfficialGitHubRawFeedUrl(embedded))
                    } else {
                        true
                    }
                }
                "github.com" -> isOfficialGitHubReleaseUrl(trimmed)
                "raw.githubusercontent.com" -> allowRawFeed && isOfficialGitHubRawFeedUrl(trimmed)
                "objects.githubusercontent.com", "release-assets.githubusercontent.com" -> rawPath.length > 1
                else -> false
            }
        } catch (_: Throwable) {
            false
        }
    }

    private fun isValidPublicMirrorHost(host: String): Boolean {
        if (host.isEmpty() ||
            host.length > 253 ||
            host.startsWith('.') ||
            host.endsWith('.') ||
            host.contains("..") ||
            host.contains(':') ||
            host == "localhost" ||
            host.endsWith(".localhost") ||
            host.endsWith(".local") ||
            host.endsWith(".internal") ||
            !host.contains('.')
        ) {
            return false
        }
        if (isIpAddressLiteral(host)) return false
        val labels = host.split('.')
        if (labels.size < 2) return false
        for (label in labels) {
            if (label.isEmpty() ||
                label.length > 63 ||
                label.startsWith('-') ||
                label.endsWith('-') ||
                !label.all { it in 'a'..'z' || it in '0'..'9' || it == '-' }
            ) {
                return false
            }
        }
        if (labels.size <= 4 && labels.all { isNumericIpv4Label(it) }) {
            return false
        }
        if (isNumericIpv4Label(labels.last())) {
            return false
        }
        return true
    }

    private fun hasUnsafePathSyntax(rawPath: String): Boolean {
        if (rawPath.contains('%') || rawPath.contains('\\')) return true
        return rawPath.split('/').any { it == ".." || it == "." }
    }

    private fun isNumericIpv4Label(label: String): Boolean {
        if (label.isEmpty()) return false
        if (label.startsWith("0x", ignoreCase = true)) {
            val hex = label.substring(2)
            return hex.isNotEmpty() && hex.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
        }
        return label.all { it in '0'..'9' }
    }

    private fun isIpAddressLiteral(host: String): Boolean {
        val s = host.trimEnd('.').removePrefix("[").removeSuffix("]")
        if (s.isEmpty()) return true
        if (s.contains(':')) return true // IPv6 literal
        val parts = s.split('.')
        // Reject canonical dotted-quad AND shorthand/hex/octal IPv4 forms (`127.1`, `0x7f.0.0.1`,
        // `0177.0.0.1`, `2130706433`) which `inet_aton`/OS resolvers interpret as IPv4 literals.
        return parts.size in 1..4 && parts.all { isNumericIpv4Label(it) }
    }

    private fun isAllowedHostUrl(rawUrl: String, allowedHosts: Set<String>): Boolean {
        val trimmed = rawUrl.trim()
        if (trimmed.isEmpty()) return false
        if (trimmed.any { it.code <= 0x20 || it.code == 0x7F || it == '\\' }) return false
        return try {
            val uri = URI(trimmed)
            if (!"https".equals(uri.scheme, ignoreCase = true)) return false
            if (!uri.rawUserInfo.isNullOrEmpty()) return false
            if (uri.rawAuthority?.contains('%') == true) return false
            if (uri.port != -1 && uri.port != 443) return false
            val host = uri.host?.lowercase() ?: return false
            if (host !in allowedHosts) return false
            val rawPath = uri.rawPath.orEmpty()
            !hasUnsafePathSyntax(rawPath)
        } catch (_: Throwable) {
            false
        }
    }

    /**
     * Pure JVM-testable parser for `vela-update-android.json`, selecting the highest-priority
     * compatible APK entry for [supportedAbis] (falling back to top-level `arm64-v8a` only when
     * the device supports `arm64-v8a` and the manifest predates the `abis` map).
     */
    fun parseReleaseManifest(
        json: String,
        supportedAbis: List<String> = deviceSupportedAbis()
    ): VelaAndroidRelease? {
        return when (val parsed = parseReleaseManifestDetailed(json, supportedAbis)) {
            is VerifiedManifestResult.Matched -> parsed.release
            VerifiedManifestResult.UnsupportedAbi,
            VerifiedManifestResult.Invalid -> null
        }
    }

    private fun parseReleaseManifestDetailed(
        json: String,
        supportedAbis: List<String>
    ): VerifiedManifestResult {
        return try {
            val obj = JSONObject(json.trim())
            val version = obj.optString("version", "").trim()
            if (VelaSemVer.parse(version) == null) return VerifiedManifestResult.Invalid

            val versionCode = obj.optInt("version_code", 0)
            val url = obj.optString("url", "").trim()
            if (!isAllowedDownloadUrl(url)) return VerifiedManifestResult.Invalid

            val sha256 = obj.optString("sha256", "").trim().lowercase(Locale.US)
            if (!isValidSha256Hex(sha256)) return VerifiedManifestResult.Invalid

            val notes = obj.optString("notes", "").trim()
            val minSdk = obj.optInt("min_sdk", 28).coerceAtLeast(1)
            val normalizedVersion = if (version.startsWith("v", ignoreCase = true)) {
                version.substring(1)
            } else {
                version
            }

            when (val resolved = resolveAbiAsset(obj, url, sha256, supportedAbis)) {
                is AbiResolution.Selected -> VerifiedManifestResult.Matched(
                    VelaAndroidRelease(
                        version = normalizedVersion,
                        versionCode = versionCode,
                        url = resolved.url,
                        sha256 = resolved.sha256,
                        notes = notes,
                        minSdk = minSdk,
                        abi = resolved.abi
                    )
                )
                AbiResolution.Unsupported -> VerifiedManifestResult.UnsupportedAbi
                AbiResolution.Invalid -> VerifiedManifestResult.Invalid
            }
        } catch (_: Throwable) {
            VerifiedManifestResult.Invalid
        }
    }

    /**
     * Pure JVM-testable selector over GitHub Releases API JSON array: picks the highest SemVer
     * non-draft release containing a `vela-update-android.json` asset from an allowlisted host.
     */
    fun findLatestManifestUrlFromGitHubReleases(
        releasesJson: String,
        includePrerelease: Boolean
    ): String? {
        return try {
            val arr = JSONArray(releasesJson.trim())
            var bestVer: VelaSemVer? = null
            var bestUrl: String? = null
            for (i in 0 until arr.length()) {
                val rel = arr.optJSONObject(i) ?: continue
                if (rel.optBoolean("draft", false)) continue
                if (!includePrerelease && rel.optBoolean("prerelease", false)) continue

                val tag = rel.optString("tag_name", "").trim()
                val semVer = VelaSemVer.parse(tag) ?: continue

                val assets = rel.optJSONArray("assets") ?: continue
                var manifestUrl: String? = null
                for (j in 0 until assets.length()) {
                    val asset = assets.optJSONObject(j) ?: continue
                    val assetName = asset.optString("name", "").trim()
                    if (assetName == ANDROID_MANIFEST_ASSET_NAME) {
                        val dl = asset.optString("browser_download_url", "").trim()
                        if (isAllowedDownloadUrl(dl)) {
                            manifestUrl = dl
                            break
                        }
                    }
                }
                if (manifestUrl != null && (bestVer == null || semVer > bestVer)) {
                    bestVer = semVer
                    bestUrl = manifestUrl
                }
            }
            bestUrl
        } catch (_: Throwable) {
            null
        }
    }

    /**
     * Pure JVM-testable update eligibility comparison.
     */
    fun isUpdateAvailable(
        currentVersion: String,
        currentVersionCode: Int,
        release: VelaAndroidRelease,
        deviceSdk: Int = Build.VERSION.SDK_INT,
        supportedAbis: List<String> = deviceSupportedAbis()
    ): Boolean {
        if (deviceSdk < release.minSdk) return false
        val releaseAbi = release.abi?.trim()?.lowercase(Locale.US)?.takeIf(String::isNotEmpty)
        if (releaseAbi != null && releaseAbi !in normalizeSupportedAbis(supportedAbis)) {
            return false
        }
        val currentSemVer = VelaSemVer.parse(currentVersion) ?: return false
        val releaseSemVer = VelaSemVer.parse(release.version) ?: return false
        val cmp = releaseSemVer.compareTo(currentSemVer)
        return when {
            cmp > 0 -> true
            cmp == 0 -> release.versionCode > currentVersionCode
            else -> false
        }
    }

    /**
     * Pure JVM-testable release precedence comparator (`SemVer`, then `versionCode`).
     */
    internal fun isReleaseNewerThan(
        candidate: VelaAndroidRelease,
        incumbent: VelaAndroidRelease
    ): Boolean {
        val candVer = VelaSemVer.parse(candidate.version) ?: return false
        val incVer = VelaSemVer.parse(incumbent.version) ?: return true
        val cmp = candVer.compareTo(incVer)
        return when {
            cmp > 0 -> true
            cmp < 0 -> false
            else -> candidate.versionCode > incumbent.versionCode
        }
    }

    /**
     * Pure JVM-testable SHA-256 hex digest helper.
     */
    fun computeSha256Hex(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        FileInputStream(file).use { input ->
            val buf = ByteArray(16 * 1024)
            while (true) {
                val read = input.read(buf)
                if (read <= 0) break
                digest.update(buf, 0, read)
            }
        }
        return bytesToHex(digest.digest())
    }

    fun verifyFileSha256(file: File, expectedSha256: String): Boolean {
        val expected = expectedSha256.trim().lowercase()
        if (!isValidSha256Hex(expected) || !file.isFile) return false
        return computeSha256Hex(file) == expected
    }

    /**
     * Fail-closed policy gate: whenever a pinned Ed25519 public key is configured, ONLY
     * [ManifestSignatureResult.VERIFIED] is allowed (rejecting `INVALID`, `MISSING_SIGNATURE`,
     * and `SKIPPED_NATIVE_UNAVAILABLE`).
     */
    fun isManifestSignatureAccepted(
        result: ManifestSignatureResult,
        publicKeyUtf8: String = pinnedManifestPublicKey
    ): Boolean {
        if (publicKeyUtf8.trim().isEmpty()) {
            return result == ManifestSignatureResult.SKIPPED_NO_KEY_OR_SIGNATURE ||
                result == ManifestSignatureResult.VERIFIED
        }
        return result == ManifestSignatureResult.VERIFIED
    }

    /**
     * Verifies an optional Ed25519 detached signature over a release manifest using Rust
     * `vela-domain` (`VelaNativeClient.verifyManifestEd25519`).
     *
     * - If [publicKeyUtf8] is blank (no pinned key configured yet), returns [ManifestSignatureResult.SKIPPED_NO_KEY_OR_SIGNATURE].
     * - If [publicKeyUtf8] is present and [signatureUtf8] is blank, returns [ManifestSignatureResult.MISSING_SIGNATURE].
     * - Otherwise passes UTF-8 bytes of key/signature (accepted directly as raw/hex/base64 by
     *   `verify_ed25519_flexible` in `core/vela-ffi`) + [manifestBytes] to [nativeVerifier].
     */
    fun verifyReleaseManifestSignature(
        manifestBytes: ByteArray,
        signatureUtf8: String,
        publicKeyUtf8: String = pinnedManifestPublicKey,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = { pk, msg, sig ->
            VelaNativeClient.verifyManifestEd25519(pk, msg, sig)
        }
    ): ManifestSignatureResult {
        val cleanKey = publicKeyUtf8.trim()
        if (cleanKey.isEmpty()) {
            return ManifestSignatureResult.SKIPPED_NO_KEY_OR_SIGNATURE
        }
        val cleanSig = signatureUtf8.trim()
        if (cleanSig.isEmpty()) {
            return ManifestSignatureResult.MISSING_SIGNATURE
        }
        val verified = nativeVerifier(
            cleanKey.toByteArray(Charsets.UTF_8),
            manifestBytes,
            cleanSig.toByteArray(Charsets.UTF_8)
        )
        return when (verified) {
            true -> ManifestSignatureResult.VERIFIED
            false -> ManifestSignatureResult.INVALID
            null -> ManifestSignatureResult.SKIPPED_NATIVE_UNAVAILABLE
        }
    }

    internal fun interface UpdateHttpBytesFetcher {
        fun getBytes(
            url: String,
            userAgent: String,
            accept: String,
            allowNotFoundAsNull: Boolean,
            maxBytes: Int,
            urlValidator: (String) -> Boolean
        ): ByteArray?
    }

    private val defaultNativeEd25519Verifier: (ByteArray, ByteArray, ByteArray) -> Boolean? =
        { pk, msg, sig -> VelaNativeClient.verifyManifestEd25519(pk, msg, sig) }

    /**
     * Verifies and parses an Ed25519-signed release manifest payload: prefers the consolidated
     * shared Rust `vela_updater_verify_manifest` JNI entrypoint when the pinned production key
     * is active, falling back cleanly to `verifyReleaseManifestSignature` + `parseReleaseManifest`
     * under pure-JVM test stubs or custom test keys.
     */
    private fun verifyAndParseSignedManifest(
        manifestBytes: ByteArray,
        signatureUtf8: String,
        channel: VelaUpdateChannel,
        publicKeyUtf8: String,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean?,
        supportedAbis: List<String>
    ): VerifiedManifestResult {
        val cleanKey = publicKeyUtf8.trim()
        val manifestText = String(manifestBytes, Charsets.UTF_8)
        if (cleanKey.equals(pinnedManifestPublicKey, ignoreCase = true) &&
            nativeVerifier === defaultNativeEd25519Verifier
        ) {
            when (val native = tryVerifyManifestNative(manifestText, signatureUtf8.trim(), channel.key, supportedAbis)) {
                is NativeCallResult.Ready -> return native.value
                NativeCallResult.Unavailable -> {}
            }
        }
        val sigResult = verifyReleaseManifestSignature(
            manifestBytes = manifestBytes,
            signatureUtf8 = signatureUtf8,
            publicKeyUtf8 = cleanKey,
            nativeVerifier = nativeVerifier
        )
        if (!isManifestSignatureAccepted(sigResult, cleanKey)) return VerifiedManifestResult.Invalid
        return parseReleaseManifestDetailed(manifestText, supportedAbis)
    }

    private val defaultHttpBytesFetcher = UpdateHttpBytesFetcher { url, userAgent, accept, allowNotFoundAsNull, maxBytes, urlValidator ->
        httpGetBytes(
            url = url,
            userAgent = userAgent,
            accept = accept,
            allowNotFoundAsNull = allowNotFoundAsNull,
            maxBytes = maxBytes,
            urlValidator = urlValidator
        )
    }

    private fun fetchBytes(
        fetcher: UpdateHttpBytesFetcher,
        url: String,
        userAgent: String,
        accept: String,
        allowNotFoundAsNull: Boolean,
        maxBytes: Int,
        connectTimeoutMs: Int,
        readTimeoutMs: Int,
        onConnectionOpened: ((HttpURLConnection) -> Unit)?,
        urlValidator: (String) -> Boolean
    ): ByteArray? {
        return if (fetcher === defaultHttpBytesFetcher) {
            httpGetBytes(
                url = url,
                userAgent = userAgent,
                accept = accept,
                allowNotFoundAsNull = allowNotFoundAsNull,
                maxBytes = maxBytes,
                connectTimeoutMs = connectTimeoutMs,
                readTimeoutMs = readTimeoutMs,
                onConnectionOpened = onConnectionOpened,
                urlValidator = urlValidator
            )
        } else {
            fetcher.getBytes(
                url = url,
                userAgent = userAgent,
                accept = accept,
                allowNotFoundAsNull = allowNotFoundAsNull,
                maxBytes = maxBytes,
                urlValidator = urlValidator
            )
        }
    }

    internal data class ManifestFetchOutcome(
        val release: VelaAndroidRelease,
        val viaDirect: Boolean
    )

    private sealed interface ManifestRaceEvent {
        data class DirectSuccess(val release: VelaAndroidRelease?) : ManifestRaceEvent
        data class CdnSuccess(val release: VelaAndroidRelease) : ManifestRaceEvent
        data class DirectSecurityFailure(val error: SecurityException) : ManifestRaceEvent
        data class CdnSecurityFailure(val error: SecurityException) : ManifestRaceEvent
        data class DirectFailure(val error: Throwable) : ManifestRaceEvent
        data class CdnFailure(val error: Throwable?) : ManifestRaceEvent
    }

    private fun pickNewerOutcome(
        incumbent: ManifestFetchOutcome?,
        incoming: ManifestFetchOutcome
    ): ManifestFetchOutcome {
        if (incumbent == null) return incoming
        if (isReleaseNewerThan(incoming.release, incumbent.release)) return incoming
        if (isReleaseNewerThan(incumbent.release, incoming.release)) return incumbent
        // Equal SemVer + versionCode: preserve authoritative `viaDirect = true` signal.
        return if (incoming.viaDirect && !incumbent.viaDirect) incoming else incumbent
    }

    /**
     * Races optional Direct GitHub against CDN/mirror manifest tasks while preventing stale CDN
     * cache hits from cancelling fresher peers:
     * - Any `SecurityException` fails closed immediately.
     * - Direct GitHub success is authoritative (merged with any already-seen higher version) and
     *   finishes the race immediately.
     * - A CDN success starts a bounded [cdnFreshnessGraceMs] window ONLY when it already offers an
     *   update newer than the installed build; if the CDN returns a stale (`<= current`) manifest,
     *   the race keeps waiting for Direct GitHub and sibling nodes (capped by [staleDirectWaitMs]).
     */
    internal suspend fun raceFreshestManifest(
        directTask: (suspend (onConn: (HttpURLConnection) -> Unit) -> VelaAndroidRelease?)?,
        cdnTasks: List<suspend (onConn: (HttpURLConnection) -> Unit) -> VelaAndroidRelease?>,
        currentVersion: String,
        currentVersionCode: Int,
        deviceSdk: Int,
        supportedAbis: List<String> = deviceSupportedAbis(),
        cdnFreshnessGraceMs: Long = CDN_FRESHNESS_GRACE_MS,
        staleDirectWaitMs: Long = STALE_CDN_DIRECT_WAIT_MS
    ): ManifestFetchOutcome? {
        val totalTasks = (if (directTask != null) 1 else 0) + cdnTasks.size
        if (totalTasks == 0) return null

        return kotlinx.coroutines.coroutineScope {
            val events = Channel<ManifestRaceEvent>(Channel.UNLIMITED)
            val activeConns = CopyOnWriteArrayList<HttpURLConnection>()
            val jobs = ArrayList<Job>(totalTasks)

            if (directTask != null) {
                jobs.add(
                    launch(Dispatchers.IO) {
                        val localConns = CopyOnWriteArrayList<HttpURLConnection>()
                        try {
                            val rel = directTask { conn ->
                                localConns.add(conn)
                                activeConns.add(conn)
                            }
                            events.trySend(ManifestRaceEvent.DirectSuccess(rel))
                        } catch (ce: CancellationException) {
                            localConns.forEach { runCatching { it.disconnect() } }
                            throw ce
                        } catch (sec: SecurityException) {
                            events.trySend(ManifestRaceEvent.DirectSecurityFailure(sec))
                        } catch (t: Throwable) {
                            events.trySend(ManifestRaceEvent.DirectFailure(t))
                        } finally {
                            localConns.forEach { activeConns.remove(it) }
                        }
                    }
                )
            }

            for (task in cdnTasks) {
                jobs.add(
                    launch(Dispatchers.IO) {
                        val localConns = CopyOnWriteArrayList<HttpURLConnection>()
                        try {
                            val rel = task { conn ->
                                localConns.add(conn)
                                activeConns.add(conn)
                            }
                            if (rel != null) {
                                events.trySend(ManifestRaceEvent.CdnSuccess(rel))
                            } else {
                                events.trySend(ManifestRaceEvent.CdnFailure(null))
                            }
                        } catch (ce: CancellationException) {
                            localConns.forEach { runCatching { it.disconnect() } }
                            throw ce
                        } catch (sec: SecurityException) {
                            events.trySend(ManifestRaceEvent.CdnSecurityFailure(sec))
                        } catch (t: Throwable) {
                            events.trySend(ManifestRaceEvent.CdnFailure(t))
                        } finally {
                            localConns.forEach { activeConns.remove(it) }
                        }
                    }
                )
            }

            var best: ManifestFetchOutcome? = null
            var firstError: Throwable? = null
            var remainingDirect = if (directTask != null) 1 else 0
            var remainingCdn = cdnTasks.size
            var deadlineNs: Long? = null

            try {
                while (remainingDirect + remainingCdn > 0) {
                    val event = if (deadlineNs != null) {
                        val remMs = ((deadlineNs - System.nanoTime()) / 1_000_000L).coerceAtLeast(0L)
                        if (remMs == 0L) break
                        withTimeoutOrNull(remMs) { events.receive() } ?: break
                    } else {
                        events.receive()
                    }
                    when (event) {
                        is ManifestRaceEvent.DirectSecurityFailure -> throw event.error
                        is ManifestRaceEvent.CdnSecurityFailure -> throw event.error
                        is ManifestRaceEvent.DirectSuccess -> {
                            remainingDirect = 0
                            if (event.release == null) {
                                // Authoritative Direct manifest verified cleanly, but has no compatible ABI.
                                best = null
                            } else {
                                best = pickNewerOutcome(best, ManifestFetchOutcome(event.release, viaDirect = true))
                            }
                            // Direct GitHub is authoritative and uncached; finish immediately.
                            break
                        }
                        is ManifestRaceEvent.DirectFailure -> {
                            remainingDirect = 0
                            if (firstError == null) firstError = event.error
                        }
                        is ManifestRaceEvent.CdnSuccess -> {
                            remainingCdn = (remainingCdn - 1).coerceAtLeast(0)
                            best = pickNewerOutcome(best, ManifestFetchOutcome(event.release, viaDirect = false))
                            val currentBest = best!!
                            val hasUpdate = isUpdateAvailable(
                                currentVersion = currentVersion,
                                currentVersionCode = currentVersionCode,
                                release = currentBest.release,
                                deviceSdk = deviceSdk,
                                supportedAbis = supportedAbis
                            )
                            if (hasUpdate && (remainingDirect + remainingCdn) > 0) {
                                val graceTarget = System.nanoTime() + cdnFreshnessGraceMs.coerceAtLeast(0L) * 1_000_000L
                                deadlineNs = if (deadlineNs == null) graceTarget else minOf(deadlineNs, graceTarget)
                            } else if (!hasUpdate && remainingCdn == 0 && remainingDirect > 0) {
                                val staleWaitTarget = System.nanoTime() + staleDirectWaitMs.coerceAtLeast(0L) * 1_000_000L
                                deadlineNs = if (deadlineNs == null) staleWaitTarget else minOf(deadlineNs, staleWaitTarget)
                            }
                        }
                        is ManifestRaceEvent.CdnFailure -> {
                            remainingCdn = (remainingCdn - 1).coerceAtLeast(0)
                            if (firstError == null && event.error != null) firstError = event.error
                            if (best != null && remainingCdn == 0 && remainingDirect > 0 && deadlineNs == null) {
                                deadlineNs = System.nanoTime() + staleDirectWaitMs.coerceAtLeast(0L) * 1_000_000L
                            }
                        }
                    }
                }
            } finally {
                jobs.forEach { it.cancel() }
                activeConns.forEach { runCatching { it.disconnect() } }
                events.close()
            }

            best ?: if (firstError != null) throw firstError else null
        }
    }

    /**
     * Runs concurrent manifest fetch tasks and returns the first non-null verified outcome,
     * cancelling losers immediately (and disconnecting any open sockets). A `SecurityException`
     * from any task is propagated immediately so cryptographic failures are never bypassed.
     */
    internal suspend fun <T> raceFirstVerified(
        tasks: List<suspend (onConn: (HttpURLConnection) -> Unit) -> T?>
    ): T? {
        if (tasks.isEmpty()) return null
        if (tasks.size == 1) {
            val conns = CopyOnWriteArrayList<HttpURLConnection>()
            return try {
                tasks[0] { conns.add(it) }
            } finally {
                conns.forEach { runCatching { it.disconnect() } }
            }
        }
        return kotlinx.coroutines.coroutineScope {
            val winner = CompletableDeferred<T?>()
            val remaining = AtomicInteger(tasks.size)
            val firstError = AtomicReference<Throwable?>(null)
            val activeConns = CopyOnWriteArrayList<HttpURLConnection>()
            val jobs = ArrayList<Job>(tasks.size)

            for (task in tasks) {
                val job = launch(Dispatchers.IO) {
                    val localConns = CopyOnWriteArrayList<HttpURLConnection>()
                    try {
                        val value = task { conn ->
                            localConns.add(conn)
                            activeConns.add(conn)
                        }
                        if (value != null && winner.complete(value)) {
                            // Winner picked; disconnect slower siblings immediately.
                            activeConns.forEach { c ->
                                if (c !in localConns) runCatching { c.disconnect() }
                            }
                        } else if (remaining.decrementAndGet() == 0 && !winner.isCompleted) {
                            val err = firstError.get()
                            if (err != null) winner.completeExceptionally(err) else winner.complete(null)
                        }
                    } catch (ce: CancellationException) {
                        localConns.forEach { runCatching { it.disconnect() } }
                        throw ce
                    } catch (sec: SecurityException) {
                        winner.completeExceptionally(sec)
                    } catch (t: Throwable) {
                        firstError.compareAndSet(null, t)
                        if (remaining.decrementAndGet() == 0 && !winner.isCompleted) {
                            val err = firstError.get()
                            if (err != null) winner.completeExceptionally(err) else winner.complete(null)
                        }
                    } finally {
                        localConns.forEach { activeConns.remove(it) }
                    }
                }
                jobs.add(job)
            }

            try {
                winner.await()
            } finally {
                jobs.forEach { it.cancel() }
                activeConns.forEach { runCatching { it.disconnect() } }
            }
        }
    }

    /**
     * Queries GitHub Releases with CN-aware concurrent Happy-Eyeballs racing:
     * - Mainland China / previously failed direct route: races Direct GitHub against Ed25519-signed
     *   jsDelivr CDN nodes concurrently (typically finishes in ~1.5s without waiting for GitHub timeouts).
     * - Healthy direct environments: probes Direct GitHub first with tight 4.5s/6s timeouts, then
     *   concurrently races jsDelivr CDN nodes -> Ed25519-signed mirrors.
     */
    suspend fun checkForUpdate(
        channel: VelaUpdateChannel,
        currentVersion: String,
        currentVersionCode: Int,
        deviceSdk: Int = Build.VERSION.SDK_INT,
        supportedAbis: List<String> = deviceSupportedAbis()
    ): Result<VelaAndroidRelease?> = checkForUpdateInternal(
        channel = channel,
        currentVersion = currentVersion,
        currentVersionCode = currentVersionCode,
        deviceSdk = deviceSdk,
        supportedAbis = supportedAbis,
        fetcher = defaultHttpBytesFetcher,
        nativeVerifier = defaultNativeEd25519Verifier,
        preferCdnRace = isChinaNetworkHint() || lastDirectCheckSucceeded == false
    )

    internal suspend fun checkForUpdateInternal(
        channel: VelaUpdateChannel,
        currentVersion: String,
        currentVersionCode: Int,
        deviceSdk: Int = Build.VERSION.SDK_INT,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = defaultNativeEd25519Verifier,
        publicKeyUtf8: String = pinnedManifestPublicKey,
        preferCdnRace: Boolean = false,
        cdnFreshnessGraceMs: Long = CDN_FRESHNESS_GRACE_MS,
        staleDirectWaitMs: Long = STALE_CDN_DIRECT_WAIT_MS,
        supportedAbis: List<String> = deviceSupportedAbis()
    ): Result<VelaAndroidRelease?> = withContext(Dispatchers.IO) {
        val ua = "Vela-Android/$currentVersion"
        val sawVerifiedUnsupportedAbi = java.util.concurrent.atomic.AtomicBoolean(false)
        try {
            val plannedCdnUrls = planFeedUrls(channel, "[]")
                ?.filter(::isAllowedCdnFeedUrl)
                ?.takeIf { it.isNotEmpty() }
                ?: UPDATE_FEED_CDN_BASES.map { "${it}android-${channel.key}.json" }
            val cdnTasks = buildList<suspend ((HttpURLConnection) -> Unit) -> VelaAndroidRelease?> {
                for (manifestUrl in plannedCdnUrls) {
                    add { onConn ->
                        fetchSignedCdnReleaseFromUrl(
                            manifestUrl = manifestUrl,
                            channel = channel,
                            userAgent = ua,
                            fetcher = fetcher,
                            nativeVerifier = nativeVerifier,
                            publicKeyUtf8 = publicKeyUtf8,
                            supportedAbis = supportedAbis,
                            onUnsupportedAbi = { sawVerifiedUnsupportedAbi.set(true) },
                            onConnectionOpened = onConn
                        )
                    }
                }
            }

            var outcome: ManifestFetchOutcome? = if (preferCdnRace) {
                // Race Direct GitHub AND allowlisted jsDelivr CDN nodes concurrently.
                // Direct GitHub is authoritative; stale CDN cache hits never short-circuit fresher peers.
                try {
                    raceFreshestManifest(
                        directTask = { onConn ->
                            fetchDirectGitHubRelease(
                                channel = channel,
                                userAgent = ua,
                                fetcher = fetcher,
                                nativeVerifier = nativeVerifier,
                                publicKeyUtf8 = publicKeyUtf8,
                                supportedAbis = supportedAbis,
                                onUnsupportedAbi = { sawVerifiedUnsupportedAbi.set(true) },
                                onConnectionOpened = onConn
                            )
                        },
                        cdnTasks = cdnTasks,
                        currentVersion = currentVersion,
                        currentVersionCode = currentVersionCode,
                        deviceSdk = deviceSdk,
                        supportedAbis = supportedAbis,
                        cdnFreshnessGraceMs = cdnFreshnessGraceMs,
                        staleDirectWaitMs = staleDirectWaitMs
                    )
                } catch (sec: SecurityException) {
                    throw sec
                } catch (ce: CancellationException) {
                    throw ce
                } catch (raceErr: Throwable) {
                    val mirrorRes = fetchSignedMirrorRelease(
                        channel = channel,
                        userAgent = ua,
                        fetcher = fetcher,
                        nativeVerifier = nativeVerifier,
                        publicKeyUtf8 = publicKeyUtf8,
                        currentVersion = currentVersion,
                        currentVersionCode = currentVersionCode,
                        deviceSdk = deviceSdk,
                        supportedAbis = supportedAbis,
                        onUnsupportedAbi = { sawVerifiedUnsupportedAbi.set(true) },
                        freshnessGraceMs = minOf(cdnFreshnessGraceMs, 600L)
                    )
                    when {
                        mirrorRes != null -> ManifestFetchOutcome(mirrorRes, viaDirect = false)
                        sawVerifiedUnsupportedAbi.get() -> null
                        else -> throw raceErr
                    }
                }
            } else {
                // Non-CN / healthy direct route: try Direct GitHub first with tight timeouts,
                // never bypassing a SecurityException via CDN/mirrors.
                try {
                    val directRelease = fetchDirectGitHubRelease(
                        channel = channel,
                        userAgent = ua,
                        fetcher = fetcher,
                        nativeVerifier = nativeVerifier,
                        publicKeyUtf8 = publicKeyUtf8,
                        supportedAbis = supportedAbis,
                        onUnsupportedAbi = { sawVerifiedUnsupportedAbi.set(true) },
                        onConnectionOpened = null
                    )
                    directRelease?.let { ManifestFetchOutcome(release = it, viaDirect = true) }
                } catch (directErr: Throwable) {
                    if (directErr is SecurityException) throw directErr
                    if (directErr is CancellationException) throw directErr
                    val cdnOutcome = try {
                        raceFreshestManifest(
                            directTask = null,
                            cdnTasks = cdnTasks,
                            currentVersion = currentVersion,
                            currentVersionCode = currentVersionCode,
                            deviceSdk = deviceSdk,
                            supportedAbis = supportedAbis,
                            cdnFreshnessGraceMs = cdnFreshnessGraceMs,
                            staleDirectWaitMs = staleDirectWaitMs
                        )
                    } catch (sec: SecurityException) {
                        throw sec
                    } catch (ce: CancellationException) {
                        throw ce
                    } catch (_: Throwable) {
                        null
                    }
                    val mirrorRes = if (cdnOutcome == null) {
                        fetchSignedMirrorRelease(
                            channel = channel,
                            userAgent = ua,
                            fetcher = fetcher,
                            nativeVerifier = nativeVerifier,
                            publicKeyUtf8 = publicKeyUtf8,
                            currentVersion = currentVersion,
                            currentVersionCode = currentVersionCode,
                            deviceSdk = deviceSdk,
                            supportedAbis = supportedAbis,
                            onUnsupportedAbi = { sawVerifiedUnsupportedAbi.set(true) },
                            freshnessGraceMs = minOf(cdnFreshnessGraceMs, 600L)
                        )
                    } else {
                        null
                    }
                    when {
                        cdnOutcome != null -> cdnOutcome
                        mirrorRes != null -> ManifestFetchOutcome(mirrorRes, viaDirect = false)
                        sawVerifiedUnsupportedAbi.get() -> null
                        else -> throw directErr
                    }
                }
            }

            // Anti-staleness safeguard: if Direct GitHub did not succeed and CDN either returned
            // nothing or only a stale (<= current) manifest, also consult Tier-3 signed mirrors
            // (backing onto `raw.githubusercontent.com/Surfire/Vela/update-feed/`) and take the
            // highest verified SemVer.
            val needsMirrorFreshnessCheck = !sawVerifiedUnsupportedAbi.get() && (
                outcome == null ||
                    (!outcome.viaDirect && !isUpdateAvailable(currentVersion, currentVersionCode, outcome.release, deviceSdk, supportedAbis))
                )
            if (needsMirrorFreshnessCheck) {
                val mirrorRelease = fetchSignedMirrorRelease(
                    channel = channel,
                    userAgent = ua,
                    fetcher = fetcher,
                    nativeVerifier = nativeVerifier,
                    publicKeyUtf8 = publicKeyUtf8,
                    currentVersion = currentVersion,
                    currentVersionCode = currentVersionCode,
                    deviceSdk = deviceSdk,
                    supportedAbis = supportedAbis,
                    onUnsupportedAbi = { sawVerifiedUnsupportedAbi.set(true) },
                    freshnessGraceMs = minOf(cdnFreshnessGraceMs, 600L)
                )
                if (mirrorRelease != null) {
                    outcome = pickNewerOutcome(outcome, ManifestFetchOutcome(mirrorRelease, viaDirect = false))
                }
            }

            if (outcome != null && fetcher === defaultHttpBytesFetcher) {
                lastDirectCheckSucceeded = outcome.viaDirect
            }
            val release = outcome?.release
            val update = if (release != null &&
                isUpdateAvailable(currentVersion, currentVersionCode, release, deviceSdk, supportedAbis)
            ) {
                release
            } else {
                null
            }
            VelaDiagnosticLog.i(
                "Update",
                "checkForUpdate ok channel=${channel.key} viaDirect=${outcome?.viaDirect} latest=${release?.version ?: "none"} abi=${release?.abi ?: "none"} updateAvailable=${update != null}"
            )
            Result.success(update)
        } catch (ce: CancellationException) {
            throw ce
        } catch (t: Throwable) {
            VelaDiagnosticLog.w(
                "Update",
                "checkForUpdate failed channel=${channel.key} err=${t.javaClass.simpleName}: ${t.message}"
            )
            Result.failure(t)
        }
    }

    internal fun fetchDirectGitHubRelease(
        channel: VelaUpdateChannel,
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = defaultNativeEd25519Verifier,
        publicKeyUtf8: String = pinnedManifestPublicKey,
        supportedAbis: List<String> = deviceSupportedAbis(),
        onUnsupportedAbi: (() -> Unit)? = null,
        onConnectionOpened: ((HttpURLConnection) -> Unit)? = null
    ): VelaAndroidRelease? {
        val manifestUrl = when (channel) {
            VelaUpdateChannel.STABLE -> STABLE_MANIFEST_URL
            VelaUpdateChannel.PRERELEASE -> {
                val releasesBytes = fetchBytes(
                    fetcher = fetcher,
                    url = RELEASES_API_URL,
                    userAgent = userAgent,
                    accept = "application/vnd.github+json",
                    allowNotFoundAsNull = true,
                    maxBytes = 1024 * 1024,
                    connectTimeoutMs = DIRECT_CONNECT_TIMEOUT_MS,
                    readTimeoutMs = DIRECT_READ_TIMEOUT_MS,
                    onConnectionOpened = onConnectionOpened,
                    urlValidator = ::isAllowedMetadataUrl
                ) ?: throw IOException("直连 GitHub Releases API 返回 404")
                val releasesBody = String(releasesBytes, Charsets.UTF_8)
                findLatestManifestUrlFromGitHubReleases(
                    releasesJson = releasesBody,
                    includePrerelease = true
                ) ?: throw IOException("直连 GitHub Releases 未找到可用的 Android 抢先版更新清单")
            }
        }

        val manifestBytes = fetchBytes(
            fetcher = fetcher,
            url = manifestUrl,
            userAgent = userAgent,
            accept = "application/json",
            allowNotFoundAsNull = true,
            maxBytes = MAX_MANIFEST_BYTES,
            connectTimeoutMs = DIRECT_CONNECT_TIMEOUT_MS,
            readTimeoutMs = DIRECT_READ_TIMEOUT_MS,
            onConnectionOpened = onConnectionOpened,
            urlValidator = ::isAllowedDownloadUrl
        ) ?: throw IOException("直连 GitHub 更新清单返回 404")

        val manifestText = String(manifestBytes, Charsets.UTF_8)
        val parsed = parseReleaseManifestDetailed(manifestText, supportedAbis)
        when (parsed) {
            is VerifiedManifestResult.Matched -> {
                if (!isOfficialGitHubReleaseUrl(parsed.release.url)) {
                    throw SecurityException("更新包下载地址非官方 GitHub Releases 路径")
                }
            }
            VerifiedManifestResult.UnsupportedAbi -> {}
            VerifiedManifestResult.Invalid -> throw IOException("更新清单格式无效")
        }

        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isNotEmpty()) {
            var detachedSigBytes: ByteArray? = null
            var sigFetchError: Throwable? = null
            try {
                detachedSigBytes = fetchBytes(
                    fetcher = fetcher,
                    url = "$manifestUrl.sig",
                    userAgent = userAgent,
                    accept = "text/plain",
                    allowNotFoundAsNull = true,
                    maxBytes = MAX_SIG_BYTES,
                    connectTimeoutMs = DIRECT_CONNECT_TIMEOUT_MS,
                    readTimeoutMs = DIRECT_READ_TIMEOUT_MS,
                    onConnectionOpened = onConnectionOpened,
                    urlValidator = ::isAllowedDownloadUrl
                )
            } catch (se: SecurityException) {
                throw se
            } catch (t: Throwable) {
                sigFetchError = t
            }

            if (detachedSigBytes != null) {
                val sigUtf8 = String(detachedSigBytes, Charsets.UTF_8)
                val verifiedNative = if (pinnedKey.equals(pinnedManifestPublicKey, ignoreCase = true) &&
                    nativeVerifier === defaultNativeEd25519Verifier
                ) {
                    when (val native = tryVerifyManifestNative(manifestText, sigUtf8.trim(), channel.key, supportedAbis)) {
                        is NativeCallResult.Ready -> native.value
                        NativeCallResult.Unavailable -> null
                    }
                } else {
                    null
                }
                if (verifiedNative != null) {
                    return when (verifiedNative) {
                        is VerifiedManifestResult.Matched -> {
                            if (!isOfficialGitHubReleaseUrl(verifiedNative.release.url)) {
                                throw SecurityException("更新包下载地址非官方 GitHub Releases 路径")
                            }
                            verifiedNative.release
                        }
                        VerifiedManifestResult.UnsupportedAbi -> {
                            onUnsupportedAbi?.invoke()
                            null
                        }
                        VerifiedManifestResult.Invalid ->
                            throw SecurityException("更新清单 Ed25519 签名或策略验证失败")
                    }
                }
                val sigResult = verifyReleaseManifestSignature(
                    manifestBytes = manifestBytes,
                    signatureUtf8 = sigUtf8,
                    publicKeyUtf8 = pinnedKey,
                    nativeVerifier = nativeVerifier
                )
                if (!isManifestSignatureAccepted(sigResult, pinnedKey)) {
                    throw SecurityException("更新清单 Ed25519 签名验证失败 ($sigResult)")
                }
            } else {
                // Fail-closed: never accept an unsigned manifest when a pinned Ed25519 key is active.
                // Propagate IOException so checkForUpdate fails over to signed Tier 2 CDN / Tier 3 mirrors.
                throw IOException("直连 GitHub 更新清单缺少可验证的 Ed25519 签名", sigFetchError)
            }
        }
        return when (parsed) {
            is VerifiedManifestResult.Matched -> parsed.release
            VerifiedManifestResult.UnsupportedAbi -> {
                onUnsupportedAbi?.invoke()
                null
            }
            VerifiedManifestResult.Invalid -> throw IOException("更新清单格式无效")
        }
    }

    private fun fetchSignedCdnReleaseFromUrl(
        manifestUrl: String,
        channel: VelaUpdateChannel,
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = defaultNativeEd25519Verifier,
        publicKeyUtf8: String = pinnedManifestPublicKey,
        supportedAbis: List<String> = deviceSupportedAbis(),
        onUnsupportedAbi: (() -> Unit)? = null,
        onConnectionOpened: ((HttpURLConnection) -> Unit)? = null
    ): VelaAndroidRelease? {
        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isEmpty()) return null
        val manifestBytes = runCatching {
            fetchBytes(
                fetcher = fetcher,
                url = manifestUrl,
                userAgent = userAgent,
                accept = "application/json",
                allowNotFoundAsNull = true,
                maxBytes = MAX_MANIFEST_BYTES,
                connectTimeoutMs = CDN_CONNECT_TIMEOUT_MS,
                readTimeoutMs = CDN_READ_TIMEOUT_MS,
                onConnectionOpened = onConnectionOpened,
                urlValidator = ::isAllowedCdnFeedUrl
            )
        }.getOrNull() ?: return null
        val sigBytes = runCatching {
            fetchBytes(
                fetcher = fetcher,
                url = "$manifestUrl.sig",
                userAgent = userAgent,
                accept = "text/plain",
                allowNotFoundAsNull = true,
                maxBytes = MAX_SIG_BYTES,
                connectTimeoutMs = CDN_CONNECT_TIMEOUT_MS,
                readTimeoutMs = CDN_READ_TIMEOUT_MS,
                onConnectionOpened = onConnectionOpened,
                urlValidator = ::isAllowedCdnFeedUrl
            )
        }.getOrNull() ?: return null

        val verified = verifyAndParseSignedManifest(
            manifestBytes = manifestBytes,
            signatureUtf8 = String(sigBytes, Charsets.UTF_8),
            channel = channel,
            publicKeyUtf8 = pinnedKey,
            nativeVerifier = nativeVerifier,
            supportedAbis = supportedAbis
        )
        return when (verified) {
            is VerifiedManifestResult.Matched -> {
                if (isOfficialGitHubReleaseUrl(verified.release.url)) verified.release else null
            }
            VerifiedManifestResult.UnsupportedAbi -> {
                onUnsupportedAbi?.invoke()
                null
            }
            VerifiedManifestResult.Invalid -> null
        }
    }

    private suspend fun resolveGitHubMirrors(
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = defaultNativeEd25519Verifier,
        publicKeyUtf8: String = pinnedManifestPublicKey
    ): List<String> {
        val useCache = fetcher === defaultHttpBytesFetcher
        val now = System.currentTimeMillis()
        if (useCache) {
            val cached = cachedMirrors
            if (cached != null && now - cachedMirrorsAtMs < MIRROR_CACHE_TTL_MS) {
                return cached
            }
        }
        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isNotEmpty()) {
            val fetched = runCatching {
                val mirrorTasks = buildList<suspend ((HttpURLConnection) -> Unit) -> List<String>?> {
                    for (base in UPDATE_FEED_CDN_BASES) {
                        add { onConn ->
                            val data = runCatching {
                                fetchBytes(
                                    fetcher = fetcher,
                                    url = "${base}mirrors.json",
                                    userAgent = userAgent,
                                    accept = "application/json",
                                    allowNotFoundAsNull = true,
                                    maxBytes = MAX_MIRRORS_BYTES,
                                    connectTimeoutMs = CDN_CONNECT_TIMEOUT_MS,
                                    readTimeoutMs = CDN_READ_TIMEOUT_MS,
                                    onConnectionOpened = onConn,
                                    urlValidator = ::isAllowedCdnFeedUrl
                                )
                            }.getOrNull()
                            val sig = if (data != null) {
                                runCatching {
                                    fetchBytes(
                                        fetcher = fetcher,
                                        url = "${base}mirrors.json.sig",
                                        userAgent = userAgent,
                                        accept = "text/plain",
                                        allowNotFoundAsNull = true,
                                        maxBytes = MAX_SIG_BYTES,
                                        connectTimeoutMs = CDN_CONNECT_TIMEOUT_MS,
                                        readTimeoutMs = CDN_READ_TIMEOUT_MS,
                                        onConnectionOpened = onConn,
                                        urlValidator = ::isAllowedCdnFeedUrl
                                    )
                                }.getOrNull()
                            } else {
                                null
                            }
                            if (data != null && sig != null) {
                                val sigResult = verifyReleaseManifestSignature(
                                    manifestBytes = data,
                                    signatureUtf8 = String(sig, Charsets.UTF_8),
                                    publicKeyUtf8 = pinnedKey,
                                    nativeVerifier = nativeVerifier
                                )
                                if (isManifestSignatureAccepted(sigResult, pinnedKey)) {
                                    parseMirrorsManifest(String(data, Charsets.UTF_8))
                                } else {
                                    null
                                }
                            } else {
                                null
                            }
                        }
                    }
                }
                raceFirstVerified(mirrorTasks)
            }.getOrNull()
            if (!fetched.isNullOrEmpty()) {
                if (useCache) {
                    cachedMirrors = fetched
                    cachedMirrorsAtMs = now
                }
                return fetched
            }
        }
        return DEFAULT_GITHUB_MIRROR_PREFIXES
    }

    private suspend fun fetchSignedMirrorRelease(
        channel: VelaUpdateChannel,
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = defaultNativeEd25519Verifier,
        publicKeyUtf8: String = pinnedManifestPublicKey,
        currentVersion: String = "0.0.0",
        currentVersionCode: Int = 0,
        deviceSdk: Int = Build.VERSION.SDK_INT,
        supportedAbis: List<String> = deviceSupportedAbis(),
        onUnsupportedAbi: (() -> Unit)? = null,
        freshnessGraceMs: Long = 600L
    ): VelaAndroidRelease? {
        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isEmpty()) return null
        val targetManifestUrl = mirrorManifestUrlForChannel(channel)
        val mirrors = resolveGitHubMirrors(userAgent, fetcher, nativeVerifier, pinnedKey)
        return runCatching {
            val tasks = buildList<suspend ((HttpURLConnection) -> Unit) -> VelaAndroidRelease?> {
                for (prefix in mirrors.take(4)) {
                    val mirroredManifest = applyGitHubMirrorPrefix(prefix, targetManifestUrl) ?: continue
                    val mirroredSig = applyGitHubMirrorPrefix(prefix, "$targetManifestUrl.sig") ?: continue
                    val mirrorHost = runCatching { URI(prefix).host?.lowercase() }.getOrNull() ?: continue
                    val validator: (String) -> Boolean = { isAllowedMirrorFeedUrl(it, mirrorHost) }
                    add { onConn ->
                        val manifestBytes = runCatching {
                            fetchBytes(
                                fetcher = fetcher,
                                url = mirroredManifest,
                                userAgent = userAgent,
                                accept = "application/json",
                                allowNotFoundAsNull = true,
                                maxBytes = MAX_MANIFEST_BYTES,
                                connectTimeoutMs = CDN_CONNECT_TIMEOUT_MS,
                                readTimeoutMs = CDN_READ_TIMEOUT_MS,
                                onConnectionOpened = onConn,
                                urlValidator = validator
                            )
                        }.getOrNull()
                        val sigBytes = if (manifestBytes != null) {
                            runCatching {
                                fetchBytes(
                                    fetcher = fetcher,
                                    url = mirroredSig,
                                    userAgent = userAgent,
                                    accept = "text/plain",
                                    allowNotFoundAsNull = true,
                                    maxBytes = MAX_SIG_BYTES,
                                    connectTimeoutMs = CDN_CONNECT_TIMEOUT_MS,
                                    readTimeoutMs = CDN_READ_TIMEOUT_MS,
                                    onConnectionOpened = onConn,
                                    urlValidator = validator
                                )
                            }.getOrNull()
                        } else {
                            null
                        }
                        if (manifestBytes != null && sigBytes != null) {
                            when (
                                val verified = verifyAndParseSignedManifest(
                                    manifestBytes = manifestBytes,
                                    signatureUtf8 = String(sigBytes, Charsets.UTF_8),
                                    channel = channel,
                                    publicKeyUtf8 = pinnedKey,
                                    nativeVerifier = nativeVerifier,
                                    supportedAbis = supportedAbis
                                )
                            ) {
                                is VerifiedManifestResult.Matched ->
                                    if (isOfficialGitHubReleaseUrl(verified.release.url)) verified.release else null
                                VerifiedManifestResult.UnsupportedAbi -> {
                                    onUnsupportedAbi?.invoke()
                                    null
                                }
                                VerifiedManifestResult.Invalid -> null
                            }
                        } else {
                            null
                        }
                    }
                }
            }
            raceFreshestManifest(
                directTask = null,
                cdnTasks = tasks,
                currentVersion = currentVersion,
                currentVersionCode = currentVersionCode,
                deviceSdk = deviceSdk,
                supportedAbis = supportedAbis,
                cdnFreshnessGraceMs = freshnessGraceMs,
                staleDirectWaitMs = freshnessGraceMs
            )?.release
        }.getOrNull()
    }

    internal fun buildDownloadCandidates(
        releaseUrl: String,
        mirrors: List<String>,
        preferMirrors: Boolean,
        lastFastestMirror: String? = lastFastestMirrorPrefix,
        excludeSourceIds: Set<String> = emptySet()
    ): List<DownloadCandidate> {
        val direct = DownloadCandidate(
            id = "direct",
            label = "GitHub 直连",
            url = releaseUrl,
            isDirect = true,
            mirrorPrefix = null,
            urlValidator = ::isAllowedDownloadUrl
        )
        val mirrorCandidates = if (isOfficialGitHubReleaseUrl(releaseUrl)) {
            mirrors.mapNotNull { prefix ->
                val mirrorUrl = applyGitHubMirrorPrefix(prefix, releaseUrl) ?: return@mapNotNull null
                val mirrorHost = runCatching { URI(prefix).host?.lowercase() }.getOrNull() ?: return@mapNotNull null
                DownloadCandidate(
                    id = prefix,
                    label = mirrorHost,
                    url = mirrorUrl,
                    isDirect = false,
                    mirrorPrefix = prefix,
                    urlValidator = { isAllowedMirrorUrl(it, mirrorHost) }
                )
            }
        } else {
            emptyList()
        }

        val orderedMirrors = if (lastFastestMirror != null) {
            val preferred = mirrorCandidates.filter { it.mirrorPrefix == lastFastestMirror }
            val rest = mirrorCandidates.filter { it.mirrorPrefix != lastFastestMirror }
            preferred + rest
        } else {
            mirrorCandidates
        }

        val combined = if (preferMirrors && orderedMirrors.isNotEmpty()) {
            orderedMirrors + direct
        } else {
            listOf(direct) + orderedMirrors
        }

        val filtered = combined.filterNot { it.id in excludeSourceIds }
        return filtered.ifEmpty { combined }
    }

    internal fun rankCandidatesWithProbeScores(
        candidates: List<DownloadCandidate>,
        scores: Map<String, ProbeScore>,
        failedProbeIds: Set<String>
    ): List<DownloadCandidate> {
        if (scores.isEmpty() && failedProbeIds.isEmpty()) return candidates
        val passed = candidates
            .filter { it.id in scores }
            .sortedByDescending { scores[it.id]!!.bytesPerSecond }
        val unprobed = candidates.filter { it.id !in scores && it.id !in failedProbeIds }
        val failed = candidates.filter { it.id in failedProbeIds && it.id !in scores }
        return passed + unprobed + failed
    }

    private fun probeSingleCandidate(
        candidate: DownloadCandidate,
        userAgent: String,
        onConnectionOpened: (HttpURLConnection) -> Unit
    ): ProbeScore? {
        val startedMs = System.nanoTime() / 1_000_000L
        val conn = openPinnedHttpsConnection(
            initialUrl = candidate.url,
            userAgent = userAgent,
            accept = null,
            connectTimeoutMs = PROBE_CONNECT_TIMEOUT_MS,
            readTimeoutMs = PROBE_READ_TIMEOUT_MS,
            extraHeaders = mapOf(
                "Range" to "bytes=0-${PROBE_RANGE_BYTES - 1}",
                "Accept-Encoding" to "identity"
            ),
            onConnectionOpened = onConnectionOpened,
            urlValidator = candidate.urlValidator
        )
        return try {
            val code = conn.responseCode
            if (code != HttpURLConnection.HTTP_PARTIAL && code != HttpURLConnection.HTTP_OK) {
                return null
            }
            var received = 0L
            conn.inputStream.use { input ->
                val buf = ByteArray(8 * 1024)
                while (received < PROBE_RANGE_BYTES) {
                    val toRead = minOf(buf.size.toLong(), PROBE_RANGE_BYTES - received).toInt()
                    val n = input.read(buf, 0, toRead)
                    if (n <= 0) break
                    received += n
                }
            }
            if (received <= 0L) return null
            val elapsedMs = ((System.nanoTime() / 1_000_000L) - startedMs).coerceAtLeast(1L)
            val rate = (received * 1000L) / elapsedMs
            ProbeScore(candidate.id, rate, elapsedMs)
        } finally {
            conn.disconnect()
        }
    }

    private suspend fun rankCandidatesByLiveProbe(
        candidates: List<DownloadCandidate>,
        userAgent: String
    ): List<DownloadCandidate> {
        if (candidates.size <= 1) return candidates
        val toProbe = candidates.take(4)
        val scores = java.util.concurrent.ConcurrentHashMap<String, ProbeScore>()
        val failedIds = java.util.concurrent.ConcurrentHashMap.newKeySet<String>()
        val firstWinnerReady = CompletableDeferred<Unit>()
        val activeConns = CopyOnWriteArrayList<HttpURLConnection>()

        kotlinx.coroutines.coroutineScope {
            val probeJobs = toProbe.map { candidate ->
                launch(Dispatchers.IO) {
                    val localConns = CopyOnWriteArrayList<HttpURLConnection>()
                    try {
                        val score = probeSingleCandidate(candidate, userAgent) { conn ->
                            localConns.add(conn)
                            activeConns.add(conn)
                        }
                        if (score != null) {
                            scores[candidate.id] = score
                            firstWinnerReady.complete(Unit)
                        } else {
                            failedIds.add(candidate.id)
                        }
                    } catch (ce: CancellationException) {
                        localConns.forEach { runCatching { it.disconnect() } }
                        throw ce
                    } catch (_: Throwable) {
                        failedIds.add(candidate.id)
                    } finally {
                        localConns.forEach { activeConns.remove(it) }
                    }
                }
            }

            try {
                // Wait up to PROBE_OVERALL_TIMEOUT_MS for the first mirror to deliver 64 KB;
                // once one succeeds, wait a short 900ms grace window to compare peer fast mirrors.
                val gotOne = withTimeoutOrNull(PROBE_OVERALL_TIMEOUT_MS) {
                    firstWinnerReady.await()
                    true
                } == true
                if (gotOne) {
                    withTimeoutOrNull(PROBE_COLLECT_GRACE_MS) {
                        probeJobs.forEach { it.join() }
                    }
                }
            } finally {
                probeJobs.forEach { it.cancel() }
                activeConns.forEach { runCatching { it.disconnect() } }
            }
        }
        val ranked = rankCandidatesWithProbeScores(candidates, scores, failedIds)
        val top = ranked.firstOrNull()
        val topScore = top?.let { scores[it.id] }
        VelaDiagnosticLog.i(
            "Update",
            "mirrorProbe probed=${toProbe.size} passed=${scores.size} failed=${failedIds.size} top=${top?.label ?: "none"} rate=${topScore?.let { formatTransferSpeed(it.bytesPerSecond) } ?: "n/a"}"
        )
        return ranked
    }

    /**
     * Streams the APK into `cacheDir/updates/vela-<version>.apk` with CN-aware live mirror probing,
     * throughput/stall watchdog failover, strict per-hop host pinning, and streaming SHA-256 verification.
     * Deletes any tampered/corrupt file immediately and automatically fails over across candidates.
     */
    suspend fun downloadAndVerifyApk(
        context: Context,
        release: VelaAndroidRelease,
        excludeSources: Set<String> = emptySet(),
        onProgressDetail: ((VelaDownloadProgress) -> Unit)? = null,
        onProgress: (Float) -> Unit
    ): File = withContext(Dispatchers.IO) {
        if (!isAllowedDownloadUrl(release.url)) {
            throw SecurityException("仅允许从 GitHub 官方发布源下载更新包")
        }
        val expectedHash = release.sha256.trim().lowercase()
        if (!isValidSha256Hex(expectedHash)) {
            throw SecurityException("更新清单缺少有效的 SHA-256 校验值")
        }

        val updatesDir = File(context.cacheDir, "updates").apply { mkdirs() }
        updatesDir.listFiles()?.forEach { old ->
            if (old.isFile && (old.name.endsWith(".apk") || old.name.endsWith(".part"))) {
                old.delete()
            }
        }

        val safeVersion = release.version.replace(Regex("[^A-Za-z0-9._-]"), "_")
        val targetFile = File(updatesDir, "vela-$safeVersion.apk")
        val partFile = File(updatesDir, "vela-$safeVersion.apk.part")
        val ua = "Vela-Android/${release.version}"

        val preferMirrors = isChinaNetworkHint() || lastDirectCheckSucceeded == false
        val mirrors = if (isOfficialGitHubReleaseUrl(release.url)) {
            resolveGitHubMirrors(ua)
        } else {
            emptyList()
        }
        val initialCandidates = buildDownloadCandidates(
            releaseUrl = release.url,
            mirrors = mirrors,
            preferMirrors = preferMirrors,
            excludeSourceIds = excludeSources
        )
        val orderedCandidates = if (preferMirrors && initialCandidates.size > 1) {
            onProgress(-1f)
            onProgressDetail?.invoke(
                VelaDownloadProgress(
                    fraction = -1f,
                    downloadedBytes = 0L,
                    totalBytes = -1L,
                    bytesPerSecond = 0L,
                    sourceId = "",
                    sourceLabel = ""
                )
            )
            rankCandidatesByLiveProbe(initialCandidates, ua)
        } else {
            initialCandidates
        }

        var lastErr: Throwable? = null
        for ((index, candidate) in orderedCandidates.withIndex()) {
            val hasMoreCandidates = index < orderedCandidates.lastIndex
            try {
                val downloadedFile = streamAndVerifyApkAttempt(
                    downloadUrl = candidate.url,
                    userAgent = ua,
                    urlValidator = candidate.urlValidator,
                    expectedHash = expectedHash,
                    partFile = partFile,
                    targetFile = targetFile,
                    sourceId = candidate.id,
                    sourceLabel = candidate.label,
                    enforceMinThroughput = hasMoreCandidates,
                    onProgressDetail = onProgressDetail,
                    onProgress = onProgress
                )
                lastDirectCheckSucceeded = candidate.isDirect
                if (candidate.mirrorPrefix != null) {
                    lastFastestMirrorPrefix = candidate.mirrorPrefix
                }
                VelaDiagnosticLog.i(
                    "Update",
                    "download complete version=${release.version} source=${candidate.label} bytes=${downloadedFile.length()}"
                )
                return@withContext downloadedFile
            } catch (ce: CancellationException) {
                throw ce
            } catch (sec: SecurityException) {
                VelaDiagnosticLog.w(
                    "Update",
                    "download security failover source=${candidate.label} isDirect=${candidate.isDirect} err=${sec.message}"
                )
                if (candidate.isDirect) throw sec
                // Tampered/corrupt mirror: delete partial file and fail over to next candidate.
                lastErr = sec
            } catch (t: Throwable) {
                VelaDiagnosticLog.w(
                    "Update",
                    "download failover source=${candidate.label} hasMore=$hasMoreCandidates err=${t.javaClass.simpleName}: ${t.message}"
                )
                lastErr = t
            }
        }
        throw lastErr ?: IOException("所有更新下载源均不可用，请稍后重试")
    }

    internal suspend fun streamAndVerifyApkAttempt(
        downloadUrl: String,
        userAgent: String,
        urlValidator: (String) -> Boolean,
        expectedHash: String,
        partFile: File,
        targetFile: File,
        sourceId: String = "direct",
        sourceLabel: String = "GitHub 直连",
        enforceMinThroughput: Boolean = false,
        minThroughputBytesPerSec: Long = MIN_DOWNLOAD_BYTES_PER_SEC,
        warmupMs: Long = SPEED_WARMUP_MS,
        stallTimeoutMs: Long = STALL_TIMEOUT_MS,
        connectTimeoutMs: Int = DOWNLOAD_CONNECT_TIMEOUT_MS,
        readTimeoutMs: Int = DOWNLOAD_READ_TIMEOUT_MS,
        onProgressDetail: ((VelaDownloadProgress) -> Unit)? = null,
        onProgress: (Float) -> Unit
    ): File {
        if (partFile.exists()) partFile.delete()
        onProgress(-1f)
        onProgressDetail?.invoke(
            VelaDownloadProgress(
                fraction = -1f,
                downloadedBytes = 0L,
                totalBytes = -1L,
                bytesPerSecond = 0L,
                sourceId = sourceId,
                sourceLabel = sourceLabel
            )
        )
        val activeConn = AtomicReference<HttpURLConnection?>(null)
        val job = currentCoroutineContext()[Job]
        val cancelHandle = job?.invokeOnCompletion { cause ->
            if (cause != null) {
                runCatching { activeConn.get()?.disconnect() }
            }
        }
        val conn = try {
            openPinnedHttpsConnection(
                initialUrl = downloadUrl,
                userAgent = userAgent,
                accept = null,
                connectTimeoutMs = connectTimeoutMs,
                readTimeoutMs = readTimeoutMs,
                onConnectionOpened = { activeConn.set(it) },
                urlValidator = urlValidator
            )
        } catch (t: Throwable) {
            cancelHandle?.dispose()
            throw t
        }
        return try {
            val code = conn.responseCode
            if (code !in 200..299) {
                throw IOException("下载失败 (HTTP $code)")
            }
            val totalBytes = conn.contentLengthLong
            val digest = MessageDigest.getInstance("SHA-256")
            var downloaded = 0L
            val startedMs = System.nanoTime() / 1_000_000L
            DownloadSpeedWatchdog(
                startedAtMs = startedMs,
                minThroughputBytesPerSec = minThroughputBytesPerSec,
                warmupMs = warmupMs,
                stallTimeoutMs = stallTimeoutMs,
                enforceMinThroughput = enforceMinThroughput
            ).use { watchdog ->
                var lastReportMs = 0L

                conn.inputStream.use { input ->
                    FileOutputStream(partFile).use { output ->
                        val buf = ByteArray(16 * 1024)
                        while (true) {
                            if (!currentCoroutineContext().isActive) {
                                throw CancellationException("Download cancelled")
                            }
                            val read = input.read(buf)
                            if (read <= 0) break
                            output.write(buf, 0, read)
                            digest.update(buf, 0, read)
                            downloaded += read
                            val nowMs = System.nanoTime() / 1_000_000L
                            val slowReason = watchdog.onChunk(nowMs, read)
                            if (slowReason != null) {
                                throw SlowDownloadException("$sourceLabel $slowReason，自动切换更快的源")
                            }
                            if (nowMs - lastReportMs >= 200L || (totalBytes > 0L && downloaded >= totalBytes)) {
                                lastReportMs = nowMs
                                val frac = if (totalBytes > 0L) {
                                    (downloaded.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f)
                                } else {
                                    -1f
                                }
                                onProgress(frac)
                                onProgressDetail?.invoke(
                                    VelaDownloadProgress(
                                        fraction = frac,
                                        downloadedBytes = downloaded,
                                        totalBytes = totalBytes,
                                        bytesPerSecond = watchdog.currentBytesPerSecond(nowMs),
                                        sourceId = sourceId,
                                        sourceLabel = sourceLabel
                                    )
                                )
                            }
                        }
                        output.flush()
                    }
                }

                val actualHash = bytesToHex(digest.digest())
                if (actualHash != expectedHash) {
                    partFile.delete()
                    throw SecurityException("APK SHA-256 校验不匹配，已拒绝安装")
                }

                if (targetFile.exists()) {
                    targetFile.delete()
                }
                if (!partFile.renameTo(targetFile)) {
                    partFile.copyTo(targetFile, overwrite = true)
                    partFile.delete()
                }
                onProgress(1f)
                onProgressDetail?.invoke(
                    VelaDownloadProgress(
                        fraction = 1f,
                        downloadedBytes = downloaded,
                        totalBytes = if (totalBytes > 0L) totalBytes else downloaded,
                        bytesPerSecond = watchdog.currentBytesPerSecond(System.nanoTime() / 1_000_000L),
                        sourceId = sourceId,
                        sourceLabel = sourceLabel
                    )
                )
            }
            targetFile
        } catch (t: Throwable) {
            partFile.delete()
            targetFile.delete()
            throw t
        } finally {
            cancelHandle?.dispose()
            conn.disconnect()
        }
    }

    fun canRequestPackageInstalls(context: Context): Boolean {
        return context.packageManager.canRequestPackageInstalls()
    }

    fun buildUnknownSourcesSettingsIntent(context: Context): Intent {
        return Intent(
            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
            Uri.parse("package:${context.packageName}")
        ).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
    }

    fun buildInstallIntent(context: Context, apkFile: File): Intent {
        val uri = FileProvider.getUriForFile(
            context,
            "${context.packageName}.fileprovider",
            apkFile
        )
        return Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
    }

    private fun openPinnedHttpsConnection(
        initialUrl: String,
        userAgent: String,
        accept: String?,
        connectTimeoutMs: Int = DOWNLOAD_CONNECT_TIMEOUT_MS,
        readTimeoutMs: Int = DOWNLOAD_READ_TIMEOUT_MS,
        extraHeaders: Map<String, String> = emptyMap(),
        onConnectionOpened: ((HttpURLConnection) -> Unit)? = null,
        urlValidator: (String) -> Boolean
    ): HttpURLConnection {
        var currentUrl = initialUrl
        for (hop in 0..MAX_REDIRECT_HOPS) {
            if (!urlValidator(currentUrl)) {
                throw SecurityException("已拦截不受信任的更新下载地址")
            }
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                instanceFollowRedirects = false
                useCaches = false
                connectTimeout = connectTimeoutMs
                readTimeout = readTimeoutMs
                setRequestProperty("User-Agent", userAgent)
                if (accept != null) {
                    setRequestProperty("Accept", accept)
                }
                for ((k, v) in extraHeaders) {
                    setRequestProperty(k, v)
                }
            }
            onConnectionOpened?.invoke(conn)
            val code = conn.responseCode
            if (code == HttpURLConnection.HTTP_MOVED_PERM ||
                code == HttpURLConnection.HTTP_MOVED_TEMP ||
                code == HttpURLConnection.HTTP_SEE_OTHER ||
                code == 307 ||
                code == 308
            ) {
                val location = conn.getHeaderField("Location")?.trim()
                conn.disconnect()
                if (location.isNullOrEmpty() || hop == MAX_REDIRECT_HOPS) {
                    throw IOException("更新地址重定向异常")
                }
                val resolved = resolveValidatedRedirectUrl(currentUrl, location, urlValidator)
                    ?: throw SecurityException("已拦截跳转到非允许域名的下载链接")
                currentUrl = resolved
                continue
            }
            return conn
        }
        throw IOException("更新地址重定向次数过多")
    }

    private fun httpGetBytes(
        url: String,
        userAgent: String,
        accept: String,
        allowNotFoundAsNull: Boolean,
        maxBytes: Int,
        connectTimeoutMs: Int = DIRECT_CONNECT_TIMEOUT_MS,
        readTimeoutMs: Int = DIRECT_READ_TIMEOUT_MS,
        onConnectionOpened: ((HttpURLConnection) -> Unit)? = null,
        urlValidator: (String) -> Boolean
    ): ByteArray? {
        val conn = openPinnedHttpsConnection(
            initialUrl = url,
            userAgent = userAgent,
            accept = accept,
            connectTimeoutMs = connectTimeoutMs,
            readTimeoutMs = readTimeoutMs,
            extraHeaders = mapOf("Cache-Control" to "no-cache"),
            onConnectionOpened = onConnectionOpened,
            urlValidator = urlValidator
        )
        return try {
            val code = conn.responseCode
            if (code == HttpURLConnection.HTTP_NOT_FOUND && allowNotFoundAsNull) {
                return null
            }
            if (code !in 200..299) {
                throw IOException("服务器返回 HTTP $code")
            }
            conn.inputStream.use { input ->
                val out = java.io.ByteArrayOutputStream()
                val buf = ByteArray(8192)
                while (true) {
                    val n = input.read(buf)
                    if (n <= 0) break
                    if (out.size() + n > maxBytes) {
                        throw IOException("响应体积超过安全限制 ($maxBytes bytes)")
                    }
                    out.write(buf, 0, n)
                }
                out.toByteArray()
            }
        } finally {
            conn.disconnect()
        }
    }

    private fun isValidSha256Hex(value: String): Boolean {
        if (value.length != 64) return false
        for (c in value) {
            val hex = (c in '0'..'9') || (c in 'a'..'f') || (c in 'A'..'F')
            if (!hex) return false
        }
        return true
    }

    private fun bytesToHex(bytes: ByteArray): String {
        val sb = StringBuilder(bytes.size * 2)
        for (b in bytes) {
            val v = b.toInt() and 0xFF
            sb.append(HEX_CHARS[v ushr 4])
            sb.append(HEX_CHARS[v and 0x0F])
        }
        return sb.toString()
    }

    private val HEX_CHARS = charArrayOf(
        '0', '1', '2', '3', '4', '5', '6', '7',
        '8', '9', 'a', 'b', 'c', 'd', 'e', 'f'
    )
}
