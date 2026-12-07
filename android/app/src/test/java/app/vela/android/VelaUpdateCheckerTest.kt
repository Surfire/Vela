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
    fun semVerRejectsMalformedInputs() {
        assertNull(VelaSemVer.parse(""))
        assertNull(VelaSemVer.parse("abc"))
        assertNull(VelaSemVer.parse("0.1.0-"))
        assertNull(VelaSemVer.parse("0.1.0-rc..1"))
        assertNull(VelaSemVer.parse("-1.0.0"))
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
              "min_sdk": 30
            }
        """.trimIndent()

        val release = VelaUpdateChecker.parseReleaseManifest(json)
        assertNotNull(release)
        assertEquals("0.1.0-rc.2", release!!.version)
        assertEquals(2, release.versionCode)
        assertEquals(sha, release.sha256)
        assertEquals(30, release.minSdk)
        assertEquals("Biometric vault and mDNS discovery", release.notes)
    }

    @Test
    fun rejectsInsecureUrlOrInvalidSha256InManifest() {
        val httpJson = """
            {
              "version": "0.2.0",
              "version_code": 2,
              "url": "http://example.com/vela.apk",
              "sha256": "${"b".repeat(64)}",
              "min_sdk": 30
            }
        """.trimIndent()
        assertNull(VelaUpdateChecker.parseReleaseManifest(httpJson))

        val badShaJson = """
            {
              "version": "0.2.0",
              "version_code": 2,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.2.0/Vela-android-arm64.apk",
              "sha256": "deadbeef",
              "min_sdk": 30
            }
        """.trimIndent()
        assertNull(VelaUpdateChecker.parseReleaseManifest(badShaJson))
    }

    @Test
    fun selectsHighestMatchingManifestFromGitHubReleasesArray() {
        val releasesJson = """
            [
              {
                "tag_name": "v0.2.0-rc.1",
                "draft": true,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://example.com/draft.json"}
                ]
              },
              {
                "tag_name": "v0.1.0-rc.2",
                "draft": false,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://example.com/rc2.json"}
                ]
              },
              {
                "tag_name": "v0.1.0-rc.1",
                "draft": false,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://example.com/rc1.json"}
                ]
              },
              {
                "tag_name": "v0.0.9",
                "draft": false,
                "prerelease": false,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "https://example.com/stable.json"}
                ]
              }
            ]
        """.trimIndent()

        assertEquals(
            "https://example.com/rc2.json",
            VelaUpdateChecker.findLatestManifestUrlFromGitHubReleases(releasesJson, includePrerelease = true)
        )
        assertEquals(
            "https://example.com/stable.json",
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
            minSdk = 31
        )

        assertTrue(VelaUpdateChecker.isUpdateAvailable("0.1.0-rc.1", 1, release, deviceSdk = 34))
        assertTrue(VelaUpdateChecker.isUpdateAvailable("0.1.0", 1, release, deviceSdk = 34))
        assertFalse(VelaUpdateChecker.isUpdateAvailable("0.1.0", 2, release, deviceSdk = 34))
        assertFalse(VelaUpdateChecker.isUpdateAvailable("0.1.0-rc.1", 1, release, deviceSdk = 30))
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
}
