package app.vela.android.update

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class VelaUpdateCheckerTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun semVerOrdersPrereleaseAndStableCorrectly() {
        val rc1 = VelaSemVer.parse("0.1.0-rc.1")!!
        val rc2 = VelaSemVer.parse("0.1.0-rc.2")!!
        val rc10 = VelaSemVer.parse("v0.1.0-rc.10")!!
        val stable = VelaSemVer.parse("0.1.0")!!
        val patch = VelaSemVer.parse("0.1.1")!!
        val minor = VelaSemVer.parse("0.2.0-alpha.1")!!
        val major = VelaSemVer.parse("1.0.0")!!

        assertTrue(rc1 < rc2)
        assertTrue(rc2 < rc10)
        assertTrue(rc10 < stable)
        assertTrue(stable < patch)
        assertTrue(patch < minor)
        assertTrue(minor < major)
        assertEquals(0, VelaSemVer.parse("v0.1.0+build42")!!.compareTo(stable))
        assertTrue(rc1.isPrerelease)
        assertFalse(stable.isPrerelease)
    }

    @Test
    fun semVerRejectsMalformedShortAndLeadingZeroInputs() {
        assertNull(VelaSemVer.parse(""))
        assertNull(VelaSemVer.parse("abc"))
        assertNull(VelaSemVer.parse("0.3"))
        assertNull(VelaSemVer.parse("v0.3"))
        assertNull(VelaSemVer.parse("01.0.0"))
        assertNull(VelaSemVer.parse("1.02.0"))
        assertNull(VelaSemVer.parse("1.0.03"))
        assertNull(VelaSemVer.parse("1.0.0-rc.01"))
        assertNull(VelaSemVer.parse("0.1.0-"))
        assertNull(VelaSemVer.parse("0.1.0+"))
        assertNull(VelaSemVer.parse("0.1.0-rc..1"))
        assertNull(VelaSemVer.parse("-1.0.0"))
        assertNull(VelaSemVer.parse("1.0.0.1"))
    }

    @Test
    fun allowsOnlyPinnedGitHubHttpsHosts() {
        assertTrue(
            VelaUpdateChecker.isAllowedDownloadUrl(
                "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-android-arm64.apk"
            )
        )
        assertTrue(
            VelaUpdateChecker.isAllowedDownloadUrl(
                "https://objects.githubusercontent.com/github-production-release-asset-2e65be/12345"
            )
        )
        assertFalse(VelaUpdateChecker.isAllowedDownloadUrl("http://github.com/Surfire/Vela/a.apk"))
        assertFalse(VelaUpdateChecker.isAllowedDownloadUrl("https://example.com/vela.apk"))
        assertFalse(VelaUpdateChecker.isAllowedDownloadUrl("https://evil-github.com/vela.apk"))
        assertFalse(VelaUpdateChecker.isAllowedDownloadUrl("https://github.com.evil.com/vela.apk"))
        assertFalse(VelaUpdateChecker.isAllowedDownloadUrl("https://github.com@evil.com/vela.apk"))
        assertFalse(VelaUpdateChecker.isAllowedDownloadUrl("https://github.com:8443/vela.apk"))

        // Redirect validation respects the caller's allowedHosts (metadata allows api.github.com -> api.github.com; downloads allow only github.com / objects.githubusercontent.com)
        assertEquals(
            "https://api.github.com/repositories/12345/releases?per_page=10",
            VelaUpdateChecker.resolveValidatedRedirectUrl(
                currentUrl = VelaUpdateChecker.RELEASES_API_URL,
                locationHeader = "https://api.github.com/repositories/12345/releases?per_page=10",
                allowedHosts = VelaUpdateChecker.ALLOWED_METADATA_HOSTS
            )
        )
        assertEquals(
            "https://objects.githubusercontent.com/release-asset/123",
            VelaUpdateChecker.resolveValidatedRedirectUrl(
                currentUrl = "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.apk",
                locationHeader = "https://objects.githubusercontent.com/release-asset/123",
                allowedHosts = VelaUpdateChecker.ALLOWED_DOWNLOAD_HOSTS
            )
        )
        assertNull(
            VelaUpdateChecker.resolveValidatedRedirectUrl(
                currentUrl = "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.apk",
                locationHeader = "https://evil.example.com/Vela.apk",
                allowedHosts = VelaUpdateChecker.ALLOWED_DOWNLOAD_HOSTS
            )
        )
        assertNull(
            VelaUpdateChecker.resolveValidatedRedirectUrl(
                currentUrl = "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela.apk",
                locationHeader = "https://api.github.com/not-a-download",
                allowedHosts = VelaUpdateChecker.ALLOWED_DOWNLOAD_HOSTS
            )
        )
    }

    @Test
    fun parsesValidAndroidReleaseManifest() {
        val sha = "a".repeat(64)
        val json = """
            {
              "version": "0.1.0-rc.2",
              "version_code": 2,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.2/Vela-android-arm64.apk",
              "sha256": "${sha.uppercase()}",
              "notes": "Biometric vault and mDNS discovery",
              "min_sdk": 29
            }
        """.trimIndent()

        val release = VelaUpdateChecker.parseReleaseManifest(json)
        assertNotNull(release)
        assertEquals("0.1.0-rc.2", release!!.version)
        assertEquals(2, release.versionCode)
        assertEquals(sha, release.sha256)
        assertEquals(29, release.minSdk)
        assertEquals("Biometric vault and mDNS discovery", release.notes)
    }

    @Test
    fun rejectsUntrustedHostHttpOrInvalidSha256InManifest() {
        val httpJson = """
            {
              "version": "0.2.0",
              "version_code": 2,
              "url": "http://github.com/Surfire/Vela/releases/download/v0.2.0/vela.apk",
              "sha256": "${"b".repeat(64)}",
              "min_sdk": 29
            }
        """.trimIndent()
        assertNull(VelaUpdateChecker.parseReleaseManifest(httpJson))

        val untrustedHostJson = """
            {
              "version": "0.2.0",
              "version_code": 2,
              "url": "https://cdn.example.com/vela.apk",
              "sha256": "${"b".repeat(64)}",
              "min_sdk": 29
            }
        """.trimIndent()
        assertNull(VelaUpdateChecker.parseReleaseManifest(untrustedHostJson))

        val badShaJson = """
            {
              "version": "0.2.0",
              "version_code": 2,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.2.0/Vela-android-arm64.apk",
              "sha256": "deadbeef",
              "min_sdk": 29
            }
        """.trimIndent()
        assertNull(VelaUpdateChecker.parseReleaseManifest(badShaJson))
    }

    @Test
    fun selectsHighestMatchingAllowlistedManifestFromGitHubReleasesArray() {
        val releasesJson = """
            [
              {
                "tag_name": "v0.9.0",
                "draft": false,
                "prerelease": false,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://evil.example.com/hijack.json"}
                ]
              },
              {
                "tag_name": "v0.2.0-rc.1",
                "draft": true,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.2.0-rc.1/vela-update-android.json"}
                ]
              },
              {
                "tag_name": "v0.1.0-rc.2",
                "draft": false,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.2/vela-update-android.json"}
                ]
              },
              {
                "tag_name": "v0.1.0-rc.1",
                "draft": false,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.1/vela-update-android.json"}
                ]
              },
              {
                "tag_name": "v0.0.9",
                "draft": false,
                "prerelease": false,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://objects.githubusercontent.com/vela/stable.json"}
                ]
              }
            ]
        """.trimIndent()

        assertEquals(
            "https://github.com/Surfire/Vela/releases/download/v0.1.0-rc.2/vela-update-android.json",
            VelaUpdateChecker.findLatestManifestUrlFromGitHubReleases(releasesJson, includePrerelease = true)
        )
        assertEquals(
            "https://objects.githubusercontent.com/vela/stable.json",
            VelaUpdateChecker.findLatestManifestUrlFromGitHubReleases(releasesJson, includePrerelease = false)
        )
    }

    @Test
    fun checksUpdateEligibilityIncludingMinSdkAndVersionCode() {
        val release = VelaAndroidRelease(
            version = "0.1.0",
            versionCode = 2,
            url = "https://github.com/Surfire/Vela/releases/download/v0.1.0/Vela-android-arm64.apk",
            sha256 = "c".repeat(64),
            notes = "",
            minSdk = 29
        )

        assertTrue(VelaUpdateChecker.isUpdateAvailable("0.1.0-rc.1", 1, release, deviceSdk = 29))
        assertTrue(VelaUpdateChecker.isUpdateAvailable("0.1.0", 1, release, deviceSdk = 34))
        assertFalse(VelaUpdateChecker.isUpdateAvailable("0.1.0", 2, release, deviceSdk = 34))
        assertFalse(VelaUpdateChecker.isUpdateAvailable("0.1.0-rc.1", 1, release, deviceSdk = 28))
    }

    @Test
    fun verifiesFileSha256PassAndFail() {
        val file: File = tempFolder.newFile("sample.apk")
        file.writeBytes("vela-release-payload".toByteArray(Charsets.UTF_8))

        val expected = VelaUpdateChecker.computeSha256Hex(file)
        assertEquals(64, expected.length)
        assertTrue(VelaUpdateChecker.verifyFileSha256(file, expected))
        assertTrue(VelaUpdateChecker.verifyFileSha256(file, expected.uppercase()))
        assertFalse(VelaUpdateChecker.verifyFileSha256(file, "0".repeat(64)))
        assertFalse(VelaUpdateChecker.verifyFileSha256(file, "invalid"))
    }

    @Test
    fun parsesReleaseManifestEd25519SignatureAndEnforcesVerificationResult() {
        val manifest = """
            {
              "version": "0.5.0",
              "version_code": 6,
              "url": "https://release-assets.githubusercontent.com/github-production-release-asset/1234/Vela-android-arm64.apk",
              "sha256": "${"d".repeat(64)}",
              "notes": "Wave 3",
              "min_sdk": 29,
              "signature": "sig-ed25519-hex"
            }
        """.trimIndent()
        val parsed = VelaUpdateChecker.parseReleaseManifest(manifest)
        assertNotNull(parsed)
        assertEquals("sig-ed25519-hex", parsed!!.signature)
        assertTrue(VelaUpdateChecker.isAllowedDownloadUrl(parsed.url))

        val bytes = manifest.toByteArray(Charsets.UTF_8)
        assertEquals(
            ManifestSignatureResult.SKIPPED_NO_KEY_OR_SIGNATURE,
            VelaUpdateChecker.verifyReleaseManifestSignature(bytes, parsed.signature, publicKeyUtf8 = "")
        )
        assertEquals(
            ManifestSignatureResult.MISSING_SIGNATURE,
            VelaUpdateChecker.verifyReleaseManifestSignature(bytes, "", publicKeyUtf8 = "pk-hex")
        )
        assertEquals(
            ManifestSignatureResult.VERIFIED,
            VelaUpdateChecker.verifyReleaseManifestSignature(bytes, parsed.signature, publicKeyUtf8 = "pk-hex") { _, _, _ -> true }
        )
        assertEquals(
            ManifestSignatureResult.INVALID,
            VelaUpdateChecker.verifyReleaseManifestSignature(bytes, parsed.signature, publicKeyUtf8 = "pk-hex") { _, _, _ -> false }
        )
        assertEquals(
            ManifestSignatureResult.SKIPPED_NATIVE_UNAVAILABLE,
            VelaUpdateChecker.verifyReleaseManifestSignature(bytes, parsed.signature, publicKeyUtf8 = "pk-hex") { _, _, _ -> null }
        )
    }
}
