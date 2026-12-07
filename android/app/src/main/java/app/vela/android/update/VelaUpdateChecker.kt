package app.vela.android.update

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

/**
 * SemVer 2.0 version model with full prerelease precedence (`0.1.0-rc.1 < 0.1.0-rc.2 < 0.1.0`).
 */
data class VelaSemVer(
    val major: Int,
    val minor: Int,
    val patch: Int,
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
            val aNum = a.toLongOrNull()
            val bNum = b.toLongOrNull()
            return when {
                aNum != null && bNum != null -> aNum.compareTo(bNum)
                aNum != null -> -1 // Numeric identifiers have lower precedence than non-numeric
                bNum != null -> 1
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
        fun parse(raw: String): VelaSemVer? {
            var s = raw.trim()
            if (s.startsWith("v", ignoreCase = true)) {
                s = s.substring(1)
            }
            val plusIdx = s.indexOf('+')
            if (plusIdx >= 0) {
                s = s.substring(0, plusIdx)
            }
            if (s.isEmpty()) return null

            val dashIdx = s.indexOf('-')
            val corePart = if (dashIdx >= 0) s.substring(0, dashIdx) else s
            val prePart = if (dashIdx >= 0) s.substring(dashIdx + 1) else ""

            val nums = corePart.split('.')
            if (nums.size !in 2..3) return null
            val major = nums[0].toIntOrNull()?.takeIf { it >= 0 } ?: return null
            val minor = nums[1].toIntOrNull()?.takeIf { it >= 0 } ?: return null
            val patch = if (nums.size == 3) {
                nums[2].toIntOrNull()?.takeIf { it >= 0 } ?: return null
            } else {
                0
            }

            val prerelease = if (dashIdx >= 0) {
                if (prePart.isEmpty()) return null
                val parts = prePart.split('.')
                if (parts.any { it.isEmpty() }) return null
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

/**
 * Self-contained Android update checker & verified APK downloader/installer backed by GitHub Releases.
 */
object VelaUpdateChecker {
    const val STABLE_MANIFEST_URL =
        "https://github.com/Surfire/Vela/releases/latest/download/vela-update-android.json"
    const val RELEASES_API_URL =
        "https://api.github.com/repos/Surfire/Vela/releases?per_page=10"
    const val ANDROID_MANIFEST_ASSET_NAME = "vela-update-android.json"

    private const val CONNECT_TIMEOUT_MS = 10_000
    private const val READ_TIMEOUT_MS = 20_000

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
            if (!url.startsWith("https://")) return null

            val sha256 = obj.optString("sha256", "").trim().lowercase()
            if (!isValidSha256Hex(sha256)) return null

            val notes = obj.optString("notes", "").trim()
            val minSdk = obj.optInt("min_sdk", 30).coerceAtLeast(1)

            VelaAndroidRelease(
                version = version.removePrefix("v").removePrefix("V"),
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
     * non-draft release containing a `vela-update-android.json` asset.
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
                        if (dl.startsWith("https://")) {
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
     * Queries GitHub Releases for a newer Android release on the requested [channel].
     * Returns `Result.success(null)` when already up to date (or no release published yet).
     */
    suspend fun checkForUpdate(
        channel: VelaUpdateChannel,
        currentVersion: String,
        currentVersionCode: Int,
        deviceSdk: Int = Build.VERSION.SDK_INT
    ): Result<VelaAndroidRelease?> = withContext(Dispatchers.IO) {
        try {
            val manifestUrl = when (channel) {
                VelaUpdateChannel.STABLE -> STABLE_MANIFEST_URL
                VelaUpdateChannel.PRERELEASE -> {
                    val releasesBody = httpGetText(
                        url = RELEASES_API_URL,
                        userAgent = "Vela-Android/$currentVersion",
                        accept = "application/vnd.github+json",
                        allowNotFoundAsNull = true
                    ) ?: return@withContext Result.success(null)
                    findLatestManifestUrlFromGitHubReleases(
                        releasesJson = releasesBody,
                        includePrerelease = true
                    ) ?: return@withContext Result.success(null)
                }
            }

            val manifestBody = httpGetText(
                url = manifestUrl,
                userAgent = "Vela-Android/$currentVersion",
                accept = "application/json",
                allowNotFoundAsNull = true
            ) ?: return@withContext Result.success(null)

            val release = parseReleaseManifest(manifestBody)
                ?: return@withContext Result.failure(IOException("更新清单格式无效"))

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

    /**
     * Streams the APK into `cacheDir/updates/vela-<version>.apk` while computing SHA-256.
     * Deletes the downloaded file and throws [SecurityException] on any digest mismatch.
     */
    suspend fun downloadAndVerifyApk(
        context: Context,
        release: VelaAndroidRelease,
        onProgress: (Float) -> Unit
    ): File = withContext(Dispatchers.IO) {
        if (!release.url.startsWith("https://")) {
            throw SecurityException("仅允许通过 HTTPS 下载更新包")
        }
        val expectedHash = release.sha256.trim().lowercase()
        if (!isValidSha256Hex(expectedHash)) {
            throw SecurityException("更新清单缺少有效的 SHA-256 校验值")
        }

        val updatesDir = File(context.cacheDir, "updates").apply { mkdirs() }
        // Clean up any stale APKs or partial downloads
        updatesDir.listFiles()?.forEach { old ->
            if (old.isFile && (old.name.endsWith(".apk") || old.name.endsWith(".part"))) {
                old.delete()
            }
        }

        val safeVersion = release.version.replace(Regex("[^A-Za-z0-9._-]"), "_")
        val targetFile = File(updatesDir, "vela-$safeVersion.apk")
        val partFile = File(updatesDir, "vela-$safeVersion.apk.part")

        val conn = (URL(release.url).openConnection() as HttpURLConnection).apply {
            instanceFollowRedirects = true
            connectTimeout = CONNECT_TIMEOUT_MS
            readTimeout = READ_TIMEOUT_MS
            setRequestProperty("User-Agent", "Vela-Android/${release.version}")
        }

        try {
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

    private fun httpGetText(
        url: String,
        userAgent: String,
        accept: String,
        allowNotFoundAsNull: Boolean
    ): String? {
        val conn = (URL(url).openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            instanceFollowRedirects = true
            connectTimeout = CONNECT_TIMEOUT_MS
            readTimeout = READ_TIMEOUT_MS
            setRequestProperty("User-Agent", userAgent)
            setRequestProperty("Accept", accept)
        }
        return try {
            val code = conn.responseCode
            if (code == HttpURLConnection.HTTP_NOT_FOUND && allowNotFoundAsNull) {
                return null
            }
            if (code !in 200..299) {
                throw IOException("服务器返回 HTTP $code")
            }
            conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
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
