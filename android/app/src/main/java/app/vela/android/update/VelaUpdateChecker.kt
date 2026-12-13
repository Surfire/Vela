package app.vela.android.update

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import app.vela.android.transport.VelaNativeClient
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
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
    val minSdk: Int
)

enum class ManifestSignatureResult {
    VERIFIED,
    SKIPPED_NO_KEY_OR_SIGNATURE,
    SKIPPED_NATIVE_UNAVAILABLE,
    MISSING_SIGNATURE,
    INVALID
}

/**
 * Self-contained Android update checker & verified APK downloader/installer backed by GitHub Releases.
 * Enforces an explicit HTTPS host allowlist (`github.com`, `objects.githubusercontent.com`) across
 * manifests, APK downloads, and every HTTP redirect hop.
 */
object VelaUpdateChecker {
    const val STABLE_MANIFEST_URL =
        "https://github.com/Surfire/Vela/releases/latest/download/vela-update-android.json"
    const val PRERELEASE_FEED_RAW_URL =
        "https://raw.githubusercontent.com/Surfire/Vela/update-feed/android-prerelease.json"
    const val RELEASES_API_URL =
        "https://api.github.com/repos/Surfire/Vela/releases?per_page=10"
    const val ANDROID_MANIFEST_ASSET_NAME = "vela-update-android.json"
    const val OFFICIAL_RELEASES_URL_PREFIX = "https://github.com/Surfire/Vela/releases/"

    /** Embedded 32-byte Ed25519 release signing public key (lowercase hex). */
    const val EMBEDDED_MANIFEST_PUBLIC_KEY_HEX =
        "08c28947ff13c66ff4e6b6569df6786edb7ce1e1d435783c995aaf81607a8002"

    internal val UPDATE_FEED_CDN_BASES: List<String> = listOf(
        "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/",
        "https://gcore.jsdelivr.net/gh/Surfire/Vela@update-feed/",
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
    private const val CONNECT_TIMEOUT_MS = 10_000
    private const val READ_TIMEOUT_MS = 20_000
    private const val MAX_MANIFEST_BYTES = 256 * 1024
    private const val MAX_MIRRORS_BYTES = 64 * 1024
    private const val MAX_SIG_BYTES = 1024

    /**
     * Pure JVM-testable allowlist check pinning release downloads strictly to HTTPS on
     * `github.com/Surfire/Vela/releases/...`, `objects.githubusercontent.com`, or
     * `release-assets.githubusercontent.com`, rejecting percent-encoded path traversal.
     */
    fun isAllowedDownloadUrl(rawUrl: String): Boolean {
        val trimmed = rawUrl.trim()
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
        VelaUpdateChannel.STABLE -> STABLE_MANIFEST_URL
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
     * Validates and normalizes an HTTPS GitHub mirror prefix (e.g. `https://gh-proxy.org/`).
     * Rejects HTTP, credentials, custom ports, raw/non-canonical IPs, localhost/.localhost,
     * trailing-dot hostnames, numeric TLDs, non-RFC 1123 labels, percent-encoding (`%`),
     * query/fragment, and `..`.
     */
    fun validateMirrorPrefix(raw: String): String? {
        val trimmed = raw.trim()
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
     * Validates a mirror download/redirect URL: allows ONLY the active public mirror host (with
     * any embedded upstream URL pinned to official GitHub releases) or pinned official GitHub
     * release download hosts/paths.
     */
    fun isAllowedMirrorUrl(rawUrl: String, mirrorHost: String): Boolean =
        isAllowedMirrorRequestUrl(rawUrl, mirrorHost, allowRawFeed = false)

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
     * Pure JVM-testable parser for `vela-update-android.json`.
     */
    fun parseReleaseManifest(json: String): VelaAndroidRelease? {
        return try {
            val obj = JSONObject(json.trim())
            val version = obj.optString("version", "").trim()
            if (VelaSemVer.parse(version) == null) return null

            val versionCode = obj.optInt("version_code", 0)
            val url = obj.optString("url", "").trim()
            if (!isAllowedDownloadUrl(url)) return null

            val sha256 = obj.optString("sha256", "").trim().lowercase()
            if (!isValidSha256Hex(sha256)) return null

            val notes = obj.optString("notes", "").trim()
            val minSdk = obj.optInt("min_sdk", 29).coerceAtLeast(1)
            val normalizedVersion = if (version.startsWith("v", ignoreCase = true)) {
                version.substring(1)
            } else {
                version
            }

            VelaAndroidRelease(
                version = normalizedVersion,
                versionCode = versionCode,
                url = url,
                sha256 = sha256,
                notes = notes,
                minSdk = minSdk
            )
        } catch (_: Throwable) {
            null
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
        deviceSdk: Int = Build.VERSION.SDK_INT
    ): Boolean {
        if (deviceSdk < release.minSdk) return false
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

    /**
     * Queries GitHub Releases with 3-tier domestic fallback (Direct GitHub -> Ed25519-signed
     * jsDelivr CDN `@update-feed` -> Ed25519-signed mirror fallback) for a newer Android release.
     */
    suspend fun checkForUpdate(
        channel: VelaUpdateChannel,
        currentVersion: String,
        currentVersionCode: Int,
        deviceSdk: Int = Build.VERSION.SDK_INT
    ): Result<VelaAndroidRelease?> = checkForUpdateInternal(
        channel = channel,
        currentVersion = currentVersion,
        currentVersionCode = currentVersionCode,
        deviceSdk = deviceSdk,
        fetcher = defaultHttpBytesFetcher,
        nativeVerifier = { pk, msg, sig -> VelaNativeClient.verifyManifestEd25519(pk, msg, sig) }
    )

    internal suspend fun checkForUpdateInternal(
        channel: VelaUpdateChannel,
        currentVersion: String,
        currentVersionCode: Int,
        deviceSdk: Int = Build.VERSION.SDK_INT,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = { pk, msg, sig ->
            VelaNativeClient.verifyManifestEd25519(pk, msg, sig)
        },
        publicKeyUtf8: String = pinnedManifestPublicKey
    ): Result<VelaAndroidRelease?> = withContext(Dispatchers.IO) {
        val ua = "Vela-Android/$currentVersion"
        try {
            // Tier 1: Direct GitHub Releases (zero CDN/mirror traffic when healthy; fail-closed Ed25519).
            val release = try {
                fetchDirectGitHubRelease(channel, ua, fetcher, nativeVerifier, publicKeyUtf8)
            } catch (directErr: Throwable) {
                // Never bypass a cryptographic signature or redirect security failure via CDN/mirrors.
                if (directErr is SecurityException) throw directErr
                // Tier 2: jsDelivr CDN signed `update-feed` branch (strictly fail-closed Ed25519).
                fetchSignedCdnRelease(channel, ua, fetcher, nativeVerifier, publicKeyUtf8)
                    // Tier 3: Signed `mirrors.json` + built-in HTTPS proxies (strictly fail-closed Ed25519).
                    ?: fetchSignedMirrorRelease(channel, ua, fetcher, nativeVerifier, publicKeyUtf8)
                    ?: throw directErr
            }
            val update = if (isUpdateAvailable(currentVersion, currentVersionCode, release, deviceSdk)) {
                release
            } else {
                null
            }
            Result.success(update)
        } catch (t: Throwable) {
            Result.failure(t)
        }
    }

    internal fun fetchDirectGitHubRelease(
        channel: VelaUpdateChannel,
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = { pk, msg, sig ->
            VelaNativeClient.verifyManifestEd25519(pk, msg, sig)
        },
        publicKeyUtf8: String = pinnedManifestPublicKey
    ): VelaAndroidRelease {
        val manifestUrl = when (channel) {
            VelaUpdateChannel.STABLE -> STABLE_MANIFEST_URL
            VelaUpdateChannel.PRERELEASE -> {
                val releasesBytes = fetcher.getBytes(
                    url = RELEASES_API_URL,
                    userAgent = userAgent,
                    accept = "application/vnd.github+json",
                    allowNotFoundAsNull = true,
                    maxBytes = 1024 * 1024,
                    urlValidator = ::isAllowedMetadataUrl
                ) ?: throw IOException("直连 GitHub Releases API 返回 404")
                val releasesBody = String(releasesBytes, Charsets.UTF_8)
                findLatestManifestUrlFromGitHubReleases(
                    releasesJson = releasesBody,
                    includePrerelease = true
                ) ?: throw IOException("直连 GitHub Releases 未找到可用的 Android 抢先版更新清单")
            }
        }

        val manifestBytes = fetcher.getBytes(
            url = manifestUrl,
            userAgent = userAgent,
            accept = "application/json",
            allowNotFoundAsNull = true,
            maxBytes = MAX_MANIFEST_BYTES,
            urlValidator = ::isAllowedDownloadUrl
        ) ?: throw IOException("直连 GitHub 更新清单返回 404")

        val release = parseReleaseManifest(String(manifestBytes, Charsets.UTF_8))
            ?: throw IOException("更新清单格式无效")

        if (!isOfficialGitHubReleaseUrl(release.url)) {
            throw SecurityException("更新包下载地址非官方 GitHub Releases 路径")
        }

        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isNotEmpty()) {
            var detachedSigBytes: ByteArray? = null
            var sigFetchError: Throwable? = null
            try {
                detachedSigBytes = fetcher.getBytes(
                    url = "$manifestUrl.sig",
                    userAgent = userAgent,
                    accept = "text/plain",
                    allowNotFoundAsNull = true,
                    maxBytes = MAX_SIG_BYTES,
                    urlValidator = ::isAllowedDownloadUrl
                )
            } catch (se: SecurityException) {
                throw se
            } catch (t: Throwable) {
                sigFetchError = t
            }

            if (detachedSigBytes != null) {
                val sigResult = verifyReleaseManifestSignature(
                    manifestBytes = manifestBytes,
                    signatureUtf8 = String(detachedSigBytes, Charsets.UTF_8),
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
        return release
    }

    private fun fetchSignedCdnRelease(
        channel: VelaUpdateChannel,
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = { pk, msg, sig ->
            VelaNativeClient.verifyManifestEd25519(pk, msg, sig)
        },
        publicKeyUtf8: String = pinnedManifestPublicKey
    ): VelaAndroidRelease? {
        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isEmpty()) return null
        val fileName = "android-${channel.key}.json"
        for (base in UPDATE_FEED_CDN_BASES) {
            val manifestBytes = runCatching {
                fetcher.getBytes(
                    url = "$base$fileName",
                    userAgent = userAgent,
                    accept = "application/json",
                    allowNotFoundAsNull = true,
                    maxBytes = MAX_MANIFEST_BYTES,
                    urlValidator = ::isAllowedCdnFeedUrl
                )
            }.getOrNull() ?: continue
            val sigBytes = runCatching {
                fetcher.getBytes(
                    url = "$base$fileName.sig",
                    userAgent = userAgent,
                    accept = "text/plain",
                    allowNotFoundAsNull = true,
                    maxBytes = MAX_SIG_BYTES,
                    urlValidator = ::isAllowedCdnFeedUrl
                )
            }.getOrNull() ?: continue

            val sigResult = verifyReleaseManifestSignature(
                manifestBytes = manifestBytes,
                signatureUtf8 = String(sigBytes, Charsets.UTF_8),
                publicKeyUtf8 = pinnedKey,
                nativeVerifier = nativeVerifier
            )
            if (!isManifestSignatureAccepted(sigResult, pinnedKey)) continue
            val release = parseReleaseManifest(String(manifestBytes, Charsets.UTF_8)) ?: continue
            if (!isOfficialGitHubReleaseUrl(release.url)) continue
            return release
        }
        return null
    }

    private fun resolveGitHubMirrors(
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = { pk, msg, sig ->
            VelaNativeClient.verifyManifestEd25519(pk, msg, sig)
        },
        publicKeyUtf8: String = pinnedManifestPublicKey
    ): List<String> {
        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isNotEmpty()) {
            for (base in UPDATE_FEED_CDN_BASES) {
                val data = runCatching {
                    fetcher.getBytes(
                        url = "${base}mirrors.json",
                        userAgent = userAgent,
                        accept = "application/json",
                        allowNotFoundAsNull = true,
                        maxBytes = MAX_MIRRORS_BYTES,
                        urlValidator = ::isAllowedCdnFeedUrl
                    )
                }.getOrNull() ?: continue
                val sig = runCatching {
                    fetcher.getBytes(
                        url = "${base}mirrors.json.sig",
                        userAgent = userAgent,
                        accept = "text/plain",
                        allowNotFoundAsNull = true,
                        maxBytes = MAX_SIG_BYTES,
                        urlValidator = ::isAllowedCdnFeedUrl
                    )
                }.getOrNull() ?: continue
                val sigResult = verifyReleaseManifestSignature(
                    manifestBytes = data,
                    signatureUtf8 = String(sig, Charsets.UTF_8),
                    publicKeyUtf8 = pinnedKey,
                    nativeVerifier = nativeVerifier
                )
                if (isManifestSignatureAccepted(sigResult, pinnedKey)) {
                    val parsed = parseMirrorsManifest(String(data, Charsets.UTF_8))
                    if (!parsed.isNullOrEmpty()) return parsed
                }
            }
        }
        return DEFAULT_GITHUB_MIRROR_PREFIXES
    }

    private fun fetchSignedMirrorRelease(
        channel: VelaUpdateChannel,
        userAgent: String,
        fetcher: UpdateHttpBytesFetcher = defaultHttpBytesFetcher,
        nativeVerifier: (ByteArray, ByteArray, ByteArray) -> Boolean? = { pk, msg, sig ->
            VelaNativeClient.verifyManifestEd25519(pk, msg, sig)
        },
        publicKeyUtf8: String = pinnedManifestPublicKey
    ): VelaAndroidRelease? {
        val pinnedKey = publicKeyUtf8.trim()
        if (pinnedKey.isEmpty()) return null
        val targetManifestUrl = mirrorManifestUrlForChannel(channel)
        val mirrors = resolveGitHubMirrors(userAgent, fetcher, nativeVerifier, pinnedKey)
        for (prefix in mirrors) {
            val mirroredManifest = applyGitHubMirrorPrefix(prefix, targetManifestUrl) ?: continue
            val mirroredSig = applyGitHubMirrorPrefix(prefix, "$targetManifestUrl.sig") ?: continue
            val mirrorHost = runCatching { URI(prefix).host?.lowercase() }.getOrNull() ?: continue
            val validator: (String) -> Boolean = { isAllowedMirrorFeedUrl(it, mirrorHost) }

            val manifestBytes = runCatching {
                fetcher.getBytes(
                    url = mirroredManifest,
                    userAgent = userAgent,
                    accept = "application/json",
                    allowNotFoundAsNull = true,
                    maxBytes = MAX_MANIFEST_BYTES,
                    urlValidator = validator
                )
            }.getOrNull() ?: continue
            val sigBytes = runCatching {
                fetcher.getBytes(
                    url = mirroredSig,
                    userAgent = userAgent,
                    accept = "text/plain",
                    allowNotFoundAsNull = true,
                    maxBytes = MAX_SIG_BYTES,
                    urlValidator = validator
                )
            }.getOrNull() ?: continue

            val sigResult = verifyReleaseManifestSignature(
                manifestBytes = manifestBytes,
                signatureUtf8 = String(sigBytes, Charsets.UTF_8),
                publicKeyUtf8 = pinnedKey,
                nativeVerifier = nativeVerifier
            )
            if (!isManifestSignatureAccepted(sigResult, pinnedKey)) continue
            val release = parseReleaseManifest(String(manifestBytes, Charsets.UTF_8)) ?: continue
            if (!isOfficialGitHubReleaseUrl(release.url)) continue
            return release
        }
        return null
    }

    /**
     * Streams the APK into `cacheDir/updates/vela-<version>.apk` with Direct -> Signed Mirror
     * fallback while verifying allowed hosts on every redirect hop and computing streaming SHA-256.
     * Deletes any tampered/corrupt file immediately and automatically fails over across mirrors.
     */
    suspend fun downloadAndVerifyApk(
        context: Context,
        release: VelaAndroidRelease,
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

        // Attempt 1: Direct GitHub Releases download.
        try {
            return@withContext streamAndVerifyApkAttempt(
                downloadUrl = release.url,
                userAgent = ua,
                urlValidator = ::isAllowedDownloadUrl,
                expectedHash = expectedHash,
                partFile = partFile,
                targetFile = targetFile,
                onProgress = onProgress
            )
        } catch (directErr: Throwable) {
            if (directErr is SecurityException) throw directErr
            if (!isOfficialGitHubReleaseUrl(release.url)) throw directErr

            // Attempt 2: Domestic mirror fallback (strict SHA-256 failover on tampered mirror).
            val mirrors = resolveGitHubMirrors(ua)
            var lastErr: Throwable = directErr
            for (prefix in mirrors) {
                val mirrorUrl = applyGitHubMirrorPrefix(prefix, release.url) ?: continue
                val mirrorHost = runCatching { URI(prefix).host?.lowercase() }.getOrNull() ?: continue
                try {
                    return@withContext streamAndVerifyApkAttempt(
                        downloadUrl = mirrorUrl,
                        userAgent = ua,
                        urlValidator = { isAllowedMirrorUrl(it, mirrorHost) },
                        expectedHash = expectedHash,
                        partFile = partFile,
                        targetFile = targetFile,
                        onProgress = onProgress
                    )
                } catch (mirrorErr: Throwable) {
                    lastErr = mirrorErr
                }
            }
            throw lastErr
        }
    }

    private fun streamAndVerifyApkAttempt(
        downloadUrl: String,
        userAgent: String,
        urlValidator: (String) -> Boolean,
        expectedHash: String,
        partFile: File,
        targetFile: File,
        onProgress: (Float) -> Unit
    ): File {
        if (partFile.exists()) partFile.delete()
        val conn = openPinnedHttpsConnection(
            initialUrl = downloadUrl,
            userAgent = userAgent,
            accept = null,
            urlValidator = urlValidator
        )
        return try {
            val code = conn.responseCode
            if (code !in 200..299) {
                throw IOException("下载失败 (HTTP $code)")
            }
            val totalBytes = conn.contentLengthLong
            val digest = MessageDigest.getInstance("SHA-256")
            var downloaded = 0L

            conn.inputStream.use { input ->
                FileOutputStream(partFile).use { output ->
                    val buf = ByteArray(16 * 1024)
                    while (true) {
                        val read = input.read(buf)
                        if (read <= 0) break
                        output.write(buf, 0, read)
                        digest.update(buf, 0, read)
                        downloaded += read
                        if (totalBytes > 0L) {
                            onProgress((downloaded.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f))
                        } else {
                            onProgress(-1f)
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
            targetFile
        } catch (t: Throwable) {
            partFile.delete()
            targetFile.delete()
            throw t
        } finally {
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
                connectTimeout = CONNECT_TIMEOUT_MS
                readTimeout = READ_TIMEOUT_MS
                setRequestProperty("User-Agent", userAgent)
                if (accept != null) {
                    setRequestProperty("Accept", accept)
                }
            }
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
        urlValidator: (String) -> Boolean
    ): ByteArray? {
        val conn = openPinnedHttpsConnection(
            initialUrl = url,
            userAgent = userAgent,
            accept = accept,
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
