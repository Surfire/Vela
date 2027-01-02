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
        assertNull(VelaSemVer.parse("0.6.1+.."))
        assertNull(VelaSemVer.parse("0.6.1+$"))
        assertNull(VelaSemVer.parse("0.6.1+a+b"))
        assertNull(VelaSemVer.parse("vv0.6.1"))
    }

    @Test
    fun semVerSupports64BitComponentsStrictBuildMetaAndAlphanumericDashOrdering() {
        // SemVer 2.0 §11.4.3: "-1" contains a hyphen so it is alphanumeric (NOT negative numeric),
        // and non-numeric identifiers MUST sort strictly GREATER than numeric identifiers.
        val preZero = VelaSemVer.parse("0.6.1-0")!!
        val preDashOne = VelaSemVer.parse("0.6.1--1")!!
        assertTrue("Alphanumeric '-1' must sort > numeric '0'", preDashOne > preZero)

        // Strict +build metadata validation & whitespace + single v/V stripping
        val withBuild = VelaSemVer.parse("  v0.6.1+build.42-sha-abc  ")
        assertNotNull(withBuild)
        assertEquals(0, withBuild!!.compareTo(VelaSemVer.parse("0.6.1")!!))
        assertNull(VelaSemVer.parse("0.6.1+.."))
        assertNull(VelaSemVer.parse("0.6.1+build..1"))
        assertNull(VelaSemVer.parse("0.6.1+build_1"))

        // 64-bit Long components (exceeding 31-bit signed Int.MAX_VALUE)
        val bigA = VelaSemVer.parse("2147483647.99.99")!!
        val bigB = VelaSemVer.parse("2147483648.0.0")!!
        assertTrue(bigB > bigA)
        val bigPreA = VelaSemVer.parse("0.6.1-2147483648")!!
        val bigPreB = VelaSemVer.parse("0.6.1-9223372036854775807")!!
        assertTrue(bigPreB > bigPreA)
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

        // Redirect validation pins api.github.com to /repos/surfire/vela/ and github.com to /surfire/vela/releases/
        assertEquals(
            "https://api.github.com/repos/Surfire/Vela/releases?per_page=10&page=2",
            VelaUpdateChecker.resolveValidatedRedirectUrl(
                currentUrl = VelaUpdateChecker.RELEASES_API_URL,
                locationHeader = "https://api.github.com/repos/Surfire/Vela/releases?per_page=10&page=2",
                allowedHosts = VelaUpdateChecker.ALLOWED_METADATA_HOSTS
            )
        )
        assertNull(
            "api.github.com redirect outside /repos/surfire/vela/ must be rejected",
            VelaUpdateChecker.resolveValidatedRedirectUrl(
                currentUrl = VelaUpdateChecker.RELEASES_API_URL,
                locationHeader = "https://api.github.com/repositories/12345/releases?per_page=10",
                allowedHosts = VelaUpdateChecker.ALLOWED_METADATA_HOSTS
            )
        )
        assertNull(
            "api.github.com redirect to another repo must be rejected",
            VelaUpdateChecker.resolveValidatedRedirectUrl(
                currentUrl = VelaUpdateChecker.RELEASES_API_URL,
                locationHeader = "https://api.github.com/repos/EvilOrg/Vela/releases",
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
    fun verifiesDetachedEd25519ManifestSignatureAndIgnoresLegacyEmbeddedSignatureField() {
        val manifestBytes = """
            {
              "version": "0.6.1",
              "version_code": 8,
              "url": "https://release-assets.githubusercontent.com/github-production-release-asset/1234/Vela-android-arm64.apk",
              "sha256": "${"d".repeat(64)}",
              "notes": "Detached sig only",
              "min_sdk": 29,
              "signature": "unused-legacy-embedded-field"
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)
        val parsed = VelaUpdateChecker.parseReleaseManifest(String(manifestBytes, Charsets.UTF_8))
        assertNotNull(parsed)
        assertEquals("0.6.1", parsed!!.version)
        assertTrue(VelaUpdateChecker.isAllowedDownloadUrl(parsed.url))

        val detachedSig = "detached-ed25519-sig-b64"
        val noKeyRes = VelaUpdateChecker.verifyReleaseManifestSignature(manifestBytes, detachedSig, publicKeyUtf8 = "")
        assertEquals(ManifestSignatureResult.SKIPPED_NO_KEY_OR_SIGNATURE, noKeyRes)
        assertTrue(VelaUpdateChecker.isManifestSignatureAccepted(noKeyRes, publicKeyUtf8 = ""))

        val missingRes = VelaUpdateChecker.verifyReleaseManifestSignature(manifestBytes, "", publicKeyUtf8 = "pk-hex")
        assertEquals(ManifestSignatureResult.MISSING_SIGNATURE, missingRes)
        assertFalse(VelaUpdateChecker.isManifestSignatureAccepted(missingRes, publicKeyUtf8 = "pk-hex"))

        val verifiedRes = VelaUpdateChecker.verifyReleaseManifestSignature(manifestBytes, detachedSig, publicKeyUtf8 = "pk-hex") { _, msg, sig ->
            msg.contentEquals(manifestBytes) && String(sig, Charsets.UTF_8) == detachedSig
        }
        assertEquals(ManifestSignatureResult.VERIFIED, verifiedRes)
        assertTrue(VelaUpdateChecker.isManifestSignatureAccepted(verifiedRes, publicKeyUtf8 = "pk-hex"))

        val invalidRes = VelaUpdateChecker.verifyReleaseManifestSignature(manifestBytes, detachedSig, publicKeyUtf8 = "pk-hex") { _, _, _ -> false }
        assertEquals(ManifestSignatureResult.INVALID, invalidRes)
        assertFalse(VelaUpdateChecker.isManifestSignatureAccepted(invalidRes, publicKeyUtf8 = "pk-hex"))

        // Fail-closed: when a pinned public key is configured, unavailable native verifier MUST NOT pass!
        val unavailRes = VelaUpdateChecker.verifyReleaseManifestSignature(manifestBytes, detachedSig, publicKeyUtf8 = "pk-hex") { _, _, _ -> null }
        assertEquals(ManifestSignatureResult.SKIPPED_NATIVE_UNAVAILABLE, unavailRes)
        assertFalse(VelaUpdateChecker.isManifestSignatureAccepted(unavailRes, publicKeyUtf8 = "pk-hex"))

        // Embedded `"signature"` inside manifest JSON MUST NOT bypass a missing detached `.sig` file!
        val embeddedOnlyManifest = """
            {
              "version": "0.9.0",
              "version_code": 99,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.9.0/Vela-android-arm64.apk",
              "sha256": "${"e".repeat(64)}",
              "notes": "Has embedded sig only",
              "min_sdk": 29,
              "signature": "forged-embedded-sig"
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)
        val embeddedOnlyRes = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
                    if (url == VelaUpdateChecker.STABLE_MANIFEST_URL) embeddedOnlyManifest else null
                },
                nativeVerifier = { _, _, _ -> true }
            )
        }
        assertTrue("Manifest without detached .sig must fail closed even if embedded signature field exists", embeddedOnlyRes.isFailure)
    }

    @Test
    fun validatesDomesticCdnFeedUrlsMirrorsAndIncomingFileSha256() {
        assertEquals(64, VelaUpdateChecker.EMBEDDED_MANIFEST_PUBLIC_KEY_HEX.length)
        assertEquals(
            VelaUpdateChecker.EMBEDDED_MANIFEST_PUBLIC_KEY_HEX,
            VelaUpdateChecker.pinnedManifestPublicKey
        )

        for (base in VelaUpdateChecker.UPDATE_FEED_CDN_BASES) {
            assertTrue(VelaUpdateChecker.isAllowedCdnFeedUrl("${base}android-stable.json"))
            assertTrue(VelaUpdateChecker.isAllowedCdnFeedUrl("${base}mirrors.json.sig"))
        }
        assertFalse(VelaUpdateChecker.isAllowedCdnFeedUrl("https://fastly.jsdelivr.net/gh/Other/Vela@update-feed/android-stable.json"))
        assertFalse(VelaUpdateChecker.isAllowedCdnFeedUrl("https://evil.jsdelivr.net/gh/Surfire/Vela@update-feed/android-stable.json"))
        assertFalse(VelaUpdateChecker.isAllowedCdnFeedUrl("https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/../secret"))

        assertEquals("https://gh-proxy.org/", VelaUpdateChecker.validateMirrorPrefix("https://gh-proxy.org"))
        assertNull(VelaUpdateChecker.validateMirrorPrefix("http://gh-proxy.org/"))
        assertNull(VelaUpdateChecker.validateMirrorPrefix("https://user:pass@gh-proxy.org/"))
        assertNull(VelaUpdateChecker.validateMirrorPrefix("https://127.0.0.1/"))
        assertNull(VelaUpdateChecker.validateMirrorPrefix("https://localhost/"))
        assertNull(VelaUpdateChecker.validateMirrorPrefix("https://gh-proxy.org:8443/"))

        val officialApk = "https://github.com/Surfire/Vela/releases/download/v0.5.0/Vela-android-arm64.apk"
        assertEquals(
            "https://ghfast.top/$officialApk",
            VelaUpdateChecker.applyGitHubMirrorPrefix("https://ghfast.top/", officialApk)
        )
        assertEquals(
            VelaUpdateChecker.STABLE_FEED_RAW_URL,
            VelaUpdateChecker.mirrorManifestUrlForChannel(VelaUpdateChannel.STABLE)
        )
        assertEquals(
            VelaUpdateChecker.PRERELEASE_FEED_RAW_URL,
            VelaUpdateChecker.mirrorManifestUrlForChannel(VelaUpdateChannel.PRERELEASE)
        )
        assertEquals(
            "https://ghfast.top/${VelaUpdateChecker.PRERELEASE_FEED_RAW_URL}",
            VelaUpdateChecker.applyGitHubMirrorPrefix("https://ghfast.top/", VelaUpdateChecker.PRERELEASE_FEED_RAW_URL)
        )
        assertNull(
            VelaUpdateChecker.applyGitHubMirrorPrefix(
                "https://ghfast.top/",
                "https://raw.githubusercontent.com/Evil/Repo/update-feed/android-prerelease.json"
            )
        )
        assertNull(
            VelaUpdateChecker.applyGitHubMirrorPrefix(
                "https://ghfast.top/",
                "https://github.com/Evil/Repo/releases/download/v1.0.0/bad.apk"
            )
        )
        assertTrue(VelaUpdateChecker.isAllowedMirrorUrl("https://ghfast.top/$officialApk", "ghfast.top"))
        assertTrue(VelaUpdateChecker.isAllowedMirrorUrl("https://objects.githubusercontent.com/asset/1", "ghfast.top"))
        assertFalse(VelaUpdateChecker.isAllowedMirrorUrl("https://evil.example.com/a.apk", "ghfast.top"))

        val mirrorsJson = """
            {
              "version": 1,
              "github_mirrors": [
                "https://gh-proxy.org",
                "http://insecure.invalid/",
                "https://ghfast.top/",
                "https://gh-proxy.org/"
              ]
            }
        """.trimIndent()
        assertEquals(
            listOf("https://gh-proxy.org/", "https://ghfast.top/"),
            VelaUpdateChecker.parseMirrorsManifest(mirrorsJson)
        )

        // Incoming file SHA-256 verification fails closed when offer carries expected digest
        val goodSha = "a".repeat(64)
        assertTrue(app.vela.android.transport.VelaFileTransferUtils.verifyIncomingFileSha256("", ""))
        assertTrue(app.vela.android.transport.VelaFileTransferUtils.verifyIncomingFileSha256(goodSha, goodSha.uppercase()))
        assertFalse(app.vela.android.transport.VelaFileTransferUtils.verifyIncomingFileSha256(goodSha, ""))
        assertFalse(app.vela.android.transport.VelaFileTransferUtils.verifyIncomingFileSha256(goodSha, "b".repeat(64)))
    }

    @Test
    fun rejectsPercentEncodedTraversalAndNonCanonicalLoopbackMirrors() {
        // Percent-encoded path traversal must be rejected across ALL validators
        val traversalReleaseUrls = listOf(
            "https://github.com/Surfire/Vela/releases/%2e%2e/%2e%2e/EvilOrg/Repo/releases/download/v1/x.apk",
            "https://github.com/Surfire/Vela/releases/%2E%2E/%2E%2E/EvilOrg/Repo/releases/download/v1/x.apk",
            "https://github.com/Surfire/Vela/releases/download/v1%2f..%2f..%2fevil.apk",
            "https://github.com/Surfire/Vela/releases/../../EvilOrg/Repo/releases/download/v1/x.apk",
            "https://github.com/EvilOrg/Repo/releases/download/v1/x.apk"
        )
        for (url in traversalReleaseUrls) {
            assertFalse("isOfficialGitHubReleaseUrl must reject $url", VelaUpdateChecker.isOfficialGitHubReleaseUrl(url))
            assertFalse("isAllowedDownloadUrl must reject $url", VelaUpdateChecker.isAllowedDownloadUrl(url))
        }

        assertFalse(
            VelaUpdateChecker.isAllowedCdnFeedUrl(
                "https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/%2e%2e/%2e%2e/Evil/Repo/android-stable.json"
            )
        )
        assertFalse(
            VelaUpdateChecker.isOfficialGitHubRawFeedUrl(
                "https://raw.githubusercontent.com/Surfire/Vela/update-feed/%2e%2e/evil.json"
            )
        )

        val badMirrors = listOf(
            "https://127.0.0.1./",
            "https://localhost./",
            "https://sub.localhost/",
            "https://sub.localhost./",
            "https://127.1/",
            "https://0x7f.0.0.1/",
            "https://0177.0.0.1/",
            "https://2130706433/",
            "https://gh-proxy.org/%2e%2e/",
            "https://gh-proxy.org./",
            "https://evil.123/",
            "https://foo.0x7f/",
            "https://-bad.example.com/",
            "https://bad-.example.com/",
            "https://bad_host.example.com/",
            "https://${"a".repeat(64)}.example.com/",
            "https://host.local/",
            "https://host.internal/"
        )
        for (mirror in badMirrors) {
            assertNull("validateMirrorPrefix must reject $mirror", VelaUpdateChecker.validateMirrorPrefix(mirror))
        }

        // api.github.com & mirror hop path pinning
        assertTrue(VelaUpdateChecker.isAllowedMetadataUrl(VelaUpdateChecker.RELEASES_API_URL))
        assertFalse(VelaUpdateChecker.isAllowedMetadataUrl("https://api.github.com/repos/EvilOrg/Vela/releases"))
        assertFalse(VelaUpdateChecker.isAllowedMetadataUrl("https://api.github.com/repositories/12345/releases"))
        assertFalse(VelaUpdateChecker.isAllowedMetadataUrl("https://github.com/EvilOrg/Vela/releases/download/v1/x.apk"))

        assertTrue(
            VelaUpdateChecker.isAllowedMirrorUrl(
                "https://github.com/Surfire/Vela/releases/download/v0.6.1/Vela-android-arm64.apk",
                "ghfast.top"
            )
        )
        assertFalse(
            "Mirror download hop must reject spoofed GitHub repo path",
            VelaUpdateChecker.isAllowedMirrorUrl(
                "https://github.com/EvilOrg/Repo/releases/download/v1.0.0/bad.apk",
                "ghfast.top"
            )
        )
        assertFalse(
            "Mirror download hop must reject raw.githubusercontent.com",
            VelaUpdateChecker.isAllowedMirrorUrl(VelaUpdateChecker.PRERELEASE_FEED_RAW_URL, "ghfast.top")
        )
        assertFalse(
            "Mirror download hop must reject embedded raw feed URL",
            VelaUpdateChecker.isAllowedMirrorUrl("https://ghfast.top/${VelaUpdateChecker.PRERELEASE_FEED_RAW_URL}", "ghfast.top")
        )
        assertFalse(
            "Mirror download hop must reject embedded spoofed GitHub repo URL",
            VelaUpdateChecker.isAllowedMirrorUrl("https://ghfast.top/https://github.com/EvilOrg/Vela/releases/download/v1.0.0/x.apk", "ghfast.top")
        )
        assertFalse(
            "Mirror feed hop must reject embedded spoofed GitHub repo or non-HTTPS loopback URL",
            VelaUpdateChecker.isAllowedMirrorFeedUrl("https://ghfast.top/https://github.com/EvilOrg/Vela/releases/download/v1.0.0/x.apk", "ghfast.top")
        )
        assertFalse(
            VelaUpdateChecker.isAllowedMirrorFeedUrl("https://ghfast.top/http://127.0.0.1/secret", "ghfast.top")
        )
        assertFalse(
            "Bare CDN or raw feed prefix without filename must be rejected",
            VelaUpdateChecker.isAllowedCdnFeedUrl("https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/")
        )
        assertFalse(
            VelaUpdateChecker.isOfficialGitHubRawFeedUrl("https://raw.githubusercontent.com/Surfire/Vela/update-feed/")
        )
        assertFalse(
            "Mirror hop must reject invalid mirror host (numeric TLD)",
            VelaUpdateChecker.isAllowedMirrorUrl("https://evil.123/a.apk", "evil.123")
        )

        assertTrue(
            VelaUpdateChecker.isAllowedMirrorFeedUrl(VelaUpdateChecker.PRERELEASE_FEED_RAW_URL, "ghfast.top")
        )
        assertFalse(
            "Mirror feed hop must reject non-update-feed raw.githubusercontent.com path",
            VelaUpdateChecker.isAllowedMirrorFeedUrl(
                "https://raw.githubusercontent.com/EvilOrg/Vela/update-feed/android-prerelease.json",
                "ghfast.top"
            )
        )
        assertFalse(
            VelaUpdateChecker.isAllowedMirrorFeedUrl(
                "https://raw.githubusercontent.com/Surfire/Vela/main/README.md",
                "ghfast.top"
            )
        )
        assertFalse(
            VelaUpdateChecker.isAllowedMirrorFeedUrl(
                "https://github.com/EvilOrg/Vela/releases/download/v1.0.0/bad.json",
                "ghfast.top"
            )
        )
    }

    @Test
    fun tier1EnforcesFailClosedEd25519OfficialUrlAndFailsOverOnlyOnTransportOrMissingSig() {
        val sha = "a".repeat(64)
        val validManifestJson = """
            {
              "version": "0.9.0",
              "version_code": 99,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.9.0/Vela-android-arm64.apk",
              "sha256": "$sha",
              "notes": "Signed release",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)

        val nonOfficialUrlManifestJson = """
            {
              "version": "0.9.0",
              "version_code": 99,
              "url": "https://objects.githubusercontent.com/arbitrary-repo/evil.apk",
              "sha256": "$sha",
              "notes": "Non-official release URL",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)

        // 1. Tier-1 rejects non-official release.url with SecurityException (never bypassed via mirrors)
        val nonOfficialFetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
            when (url) {
                VelaUpdateChecker.STABLE_MANIFEST_URL -> nonOfficialUrlManifestJson
                else -> null
            }
        }
        val nonOfficialResult = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = nonOfficialFetcher,
                nativeVerifier = { _, _, _ -> true }
            )
        }
        assertTrue(nonOfficialResult.isFailure)
        assertTrue(nonOfficialResult.exceptionOrNull() is SecurityException)

        // 2. Tier-1 rejects missing .sig (404) when pinnedManifestPublicKey is set -> fails over to signed Tier-2 CDN
        val cdnBase = VelaUpdateChecker.UPDATE_FEED_CDN_BASES.first()
        var cdnAttempted = false
        val missingSigFailoverFetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
            when (url) {
                VelaUpdateChecker.STABLE_MANIFEST_URL -> validManifestJson
                "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> null // 404
                "${cdnBase}android-stable.json" -> {
                    cdnAttempted = true
                    validManifestJson
                }
                "${cdnBase}android-stable.json.sig" -> "valid-cdn-sig".toByteArray(Charsets.UTF_8)
                else -> null
            }
        }
        val failoverResult = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = missingSigFailoverFetcher,
                nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "valid-cdn-sig" }
            )
        }
        assertTrue("Missing Tier-1 .sig must fail over to signed Tier-2 CDN", cdnAttempted)
        assertTrue(failoverResult.isSuccess)
        assertEquals("0.9.0", failoverResult.getOrNull()?.version)

        // 3. Tier-1 .sig timeout without Tier-2/3 availability MUST fail (never accept unsigned!)
        val timeoutOnlyFetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
            when (url) {
                VelaUpdateChecker.STABLE_MANIFEST_URL -> validManifestJson
                "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> throw java.io.IOException("timeout")
                else -> null
            }
        }
        val timeoutResult = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = timeoutOnlyFetcher,
                nativeVerifier = { _, _, _ -> true }
            )
        }
        assertTrue("Unsigned Tier-1 manifest must NEVER be accepted when .sig times out", timeoutResult.isFailure)

        // 4. Tier-1 .sig redirect SecurityException MUST NOT fall back to CDN/mirrors
        var cdnCalledAfterSecErr = false
        val redirectViolationFetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
            when (url) {
                VelaUpdateChecker.STABLE_MANIFEST_URL -> validManifestJson
                "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> throw SecurityException("disallowed redirect")
                "${cdnBase}android-stable.json" -> {
                    cdnCalledAfterSecErr = true
                    validManifestJson
                }
                "${cdnBase}android-stable.json.sig" -> "valid-cdn-sig".toByteArray(Charsets.UTF_8)
                else -> null
            }
        }
        val secErrResult = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = redirectViolationFetcher,
                nativeVerifier = { _, _, _ -> true }
            )
        }
        assertTrue(secErrResult.isFailure)
        assertTrue(secErrResult.exceptionOrNull() is SecurityException)
        assertFalse("SecurityException on .sig redirect must fail closed without CDN fallback", cdnCalledAfterSecErr)

        // 5. Tier-1 invalid Ed25519 signature MUST fail closed with SecurityException (never fall back)
        val invalidSigFetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
            when (url) {
                VelaUpdateChecker.STABLE_MANIFEST_URL -> validManifestJson
                "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> "bad-sig".toByteArray(Charsets.UTF_8)
                "${cdnBase}android-stable.json" -> {
                    cdnCalledAfterSecErr = true
                    validManifestJson
                }
                else -> null
            }
        }
        val invalidSigResult = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = invalidSigFetcher,
                nativeVerifier = { _, _, _ -> false }
            )
        }
        assertTrue(invalidSigResult.isFailure)
        assertTrue(invalidSigResult.exceptionOrNull() is SecurityException)
        assertFalse(cdnCalledAfterSecErr)
    }

    @Test
    fun tier1Http404AndMissingPrereleaseAssetFailOverToSignedCdnAndMirrors() {
        val sha = "f".repeat(64)
        val stableManifestBytes = """
            {
              "version": "0.7.0",
              "version_code": 10,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.7.0/Vela-android-arm64.apk",
              "sha256": "$sha",
              "notes": "Stable CDN failover",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)

        val prereleaseManifestBytes = """
            {
              "version": "0.7.0-rc.1",
              "version_code": 11,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.7.0-rc.1/Vela-android-arm64.apk",
              "sha256": "$sha",
              "notes": "Prerelease failover",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)

        val cdnBase = VelaUpdateChecker.UPDATE_FEED_CDN_BASES.first()

        // 1. Stable Tier-1 HTTP 404 (fetcher returns null) MUST fail over to signed Tier-2 CDN
        var stableCdnHit = false
        val stable404Result = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                    assertTrue("Validator must accept requested URL $url", validator(url))
                    when (url) {
                        VelaUpdateChecker.STABLE_MANIFEST_URL -> null // HTTP 404
                        "${cdnBase}android-stable.json" -> {
                            stableCdnHit = true
                            stableManifestBytes
                        }
                        "${cdnBase}android-stable.json.sig" -> "cdn-stable-sig".toByteArray(Charsets.UTF_8)
                        else -> null
                    }
                },
                nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "cdn-stable-sig" }
            )
        }
        assertTrue("Tier-1 404 must fail over to signed Tier-2 CDN", stableCdnHit)
        assertTrue(stable404Result.isSuccess)
        assertEquals("0.7.0", stable404Result.getOrNull()?.version)

        // 2. Prerelease Tier-1 Releases API returns valid JSON WITHOUT an Android asset -> MUST fail over to signed Tier-2 CDN
        val releasesWithoutAndroidAsset = """
            [
              {
                "tag_name": "v0.7.0-rc.1",
                "draft": false,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-macos.json", "browser_download_url": "https://github.com/Surfire/Vela/releases/download/v0.7.0-rc.1/vela-update-macos.json"}
                ]
              }
            ]
        """.trimIndent().toByteArray(Charsets.UTF_8)
        var prereleaseCdnHit = false
        val missingAssetResult = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.PRERELEASE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                    assertTrue("Validator must accept requested URL $url", validator(url))
                    when (url) {
                        VelaUpdateChecker.RELEASES_API_URL -> releasesWithoutAndroidAsset
                        "${cdnBase}android-prerelease.json" -> {
                            prereleaseCdnHit = true
                            prereleaseManifestBytes
                        }
                        "${cdnBase}android-prerelease.json.sig" -> "cdn-pre-sig".toByteArray(Charsets.UTF_8)
                        else -> null
                    }
                },
                nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "cdn-pre-sig" }
            )
        }
        assertTrue("Missing prerelease Android asset on Tier-1 must fail over to signed Tier-2 CDN", prereleaseCdnHit)
        assertTrue(missingAssetResult.isSuccess)
        assertEquals("0.7.0-rc.1", missingAssetResult.getOrNull()?.version)

        // 3. Prerelease Tier-1 API 404 + Tier-2 CDN unavailable -> MUST fail over to signed Tier-3 mirror raw feed
        val firstMirror = VelaUpdateChecker.DEFAULT_GITHUB_MIRROR_PREFIXES.first()
        val mirroredPreUrl = "${firstMirror}${VelaUpdateChecker.PRERELEASE_FEED_RAW_URL}"
        var mirrorPreHit = false
        val mirrorFailoverResult = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.PRERELEASE,
                currentVersion = "0.6.1",
                currentVersionCode = 8,
                deviceSdk = 34,
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                    assertTrue("Validator must accept requested URL $url", validator(url))
                    when (url) {
                        mirroredPreUrl -> {
                            mirrorPreHit = true
                            prereleaseManifestBytes
                        }
                        "$mirroredPreUrl.sig" -> "mirror-pre-sig".toByteArray(Charsets.UTF_8)
                        else -> null
                    }
                },
                nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "mirror-pre-sig" },
                publicKeyUtf8 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            )
        }
        assertTrue("Prerelease Tier-1 404 + CDN miss must fail over to signed Tier-3 mirror", mirrorPreHit)
        assertTrue(mirrorFailoverResult.isSuccess)
        assertEquals("0.7.0-rc.1", mirrorFailoverResult.getOrNull()?.version)
    }

    @Test
    fun fileTransferSanitizerMatchesVelaDomainParityAndNativeFallback() {
        val utils = app.vela.android.transport.VelaFileTransferUtils
        // RTLO & bidi overrides stripped
        assertEquals("reportgpj.exe", utils.sanitizeFilename("report\u202Egpj.exe"))
        assertEquals("abc.txt", utils.sanitizeFilename("\u2066abc\u2069.txt"))

        // Windows reserved device stems neutralized
        assertEquals("_CON", utils.sanitizeFilename("CON"))
        assertEquals("_CON.txt", utils.sanitizeFilename("CON.txt"))
        assertEquals("_nul.txt", utils.sanitizeFilename("nul.txt"))
        assertEquals("_COM1.log", utils.sanitizeFilename("COM1.log"))
        assertEquals("_lpt9", utils.sanitizeFilename("lpt9"))

        // OS-illegal chars, control chars, traversal, and normal Unicode
        assertEquals("hello.pdf", utils.sanitizeFilename("hello<>.pdf"))
        assertEquals("helloworld.pdf", utils.sanitizeFilename("hello\u0000world\n.pdf"))
        assertEquals("passwd", utils.sanitizeFilename("../../etc/passwd"))
        assertEquals("secret.txt", utils.sanitizeFilename("C:\\Users\\bob\\..\\..\\secret.txt"))
        assertEquals("设计稿 2026.png", utils.sanitizeFilename("设计稿 2026.png"))
        assertEquals("vela_file", utils.sanitizeFilename("  ...  ", fallback = "vela_file"))

        // 120-char CJK + ".webp" truncated strictly <= 200 UTF-8 bytes preserving extension
        val hugeCjk = "${"中".repeat(120)}.webp"
        val clippedCjk = utils.sanitizeFilename(hugeCjk)
        val clippedBytes = clippedCjk.toByteArray(Charsets.UTF_8)
        assertTrue("Expected <=200 UTF-8 bytes, got ${clippedBytes.size}", clippedBytes.size <= 200)
        assertTrue(clippedCjk.endsWith(".webp"))
        assertEquals("${"中".repeat(65)}.webp", clippedCjk)

        // Astral-plane 4-byte emoji truncation never splits UTF-16 surrogate pairs
        val hugeEmoji = "${"🚀".repeat(60)}.png"
        val clippedEmoji = utils.sanitizeFilename(hugeEmoji)
        assertTrue(clippedEmoji.toByteArray(Charsets.UTF_8).size <= 200)
        assertTrue(clippedEmoji.endsWith(".png"))
        assertFalse(clippedEmoji.any { Character.isHighSurrogate(it) && clippedEmoji.indexOf(it) == clippedEmoji.lastIndex })

        // Native-first delegation & graceful UnsatisfiedLinkError fallback
        assertEquals(
            "from_native.txt",
            utils.sanitizeFilenameWithNative("CON.txt") { "from_native.txt" }
        )
        assertEquals(
            "_CON.txt",
            utils.sanitizeFilenameWithNative("CON.txt") { throw UnsatisfiedLinkError("jvm unit test") }
        )
    }

    @Test
    fun matchesSharedGoldenDomainVectorsWhenPresent() {
        val candidates = listOf(
            File("../../core/vela-domain/tests/golden_domain_vectors.json"),
            File("../core/vela-domain/tests/golden_domain_vectors.json"),
            File("core/vela-domain/tests/golden_domain_vectors.json")
        )
        val file = candidates.firstOrNull { it.isFile } ?: return
        val doc = org.json.JSONObject(file.readText(Charsets.UTF_8))

        val semverParse = doc.getJSONArray("semver_parse")
        for (i in 0 until semverParse.length()) {
            val row = semverParse.getJSONObject(i)
            val parsed = VelaSemVer.parse(row.getString("input"))
            assertEquals("semver_parse '${row.getString("input")}'", row.getBoolean("valid"), parsed != null)
        }

        val semverCmp = doc.getJSONArray("semver_compare")
        for (i in 0 until semverCmp.length()) {
            val row = semverCmp.getJSONObject(i)
            val cur = VelaSemVer.parse(row.getString("current"))!!
            val cand = VelaSemVer.parse(row.getString("candidate"))!!
            val cmp = cand.compareTo(cur)
            when (row.getString("expected_cmp")) {
                "greater" -> assertTrue("expected ${row.getString("candidate")} > ${row.getString("current")}", cmp > 0)
                "less" -> assertTrue("expected ${row.getString("candidate")} < ${row.getString("current")}", cmp < 0)
                "equal" -> assertEquals(0, cmp)
            }
        }

        val releaseUrls = doc.getJSONArray("release_urls")
        for (i in 0 until releaseUrls.length()) {
            val row = releaseUrls.getJSONObject(i)
            val url = row.getString("url")
            val ok = when (row.getString("kind")) {
                "api" -> VelaUpdateChecker.isAllowedMetadataUrl(url)
                "download" -> VelaUpdateChecker.isAllowedDownloadUrl(url)
                else -> error("Unknown release_urls kind")
            }
            assertEquals("release_urls $url", row.getBoolean("valid"), ok)
        }

        val cdnUrls = doc.getJSONArray("cdn_feed_urls")
        for (i in 0 until cdnUrls.length()) {
            val row = cdnUrls.getJSONObject(i)
            assertEquals("cdn_feed_urls ${row.getString("url")}", row.getBoolean("valid"), VelaUpdateChecker.isAllowedCdnFeedUrl(row.getString("url")))
        }

        val rawUrls = doc.getJSONArray("raw_feed_urls")
        for (i in 0 until rawUrls.length()) {
            val row = rawUrls.getJSONObject(i)
            assertEquals("raw_feed_urls ${row.getString("url")}", row.getBoolean("valid"), VelaUpdateChecker.isOfficialGitHubRawFeedUrl(row.getString("url")))
        }

        val mirrorPrefixes = doc.getJSONArray("mirror_prefixes")
        for (i in 0 until mirrorPrefixes.length()) {
            val row = mirrorPrefixes.getJSONObject(i)
            val normalized = VelaUpdateChecker.validateMirrorPrefix(row.getString("input"))
            assertEquals("mirror_prefixes ${row.getString("input")}", row.getBoolean("valid"), normalized != null)
            if (row.getBoolean("valid")) {
                assertEquals(row.getString("normalized"), normalized)
            }
        }

        val applyMirror = doc.getJSONArray("apply_mirror_prefix")
        for (i in 0 until applyMirror.length()) {
            val row = applyMirror.getJSONObject(i)
            val res = VelaUpdateChecker.applyGitHubMirrorPrefix(row.getString("mirror_prefix"), row.getString("target_url"))
            assertEquals("apply_mirror_prefix ${row.getString("target_url")}", row.getBoolean("valid"), res != null)
            if (row.getBoolean("valid")) {
                assertEquals(row.getString("expected"), res)
            }
        }

        val mirrorReqs = doc.getJSONArray("mirror_request_urls")
        for (i in 0 until mirrorReqs.length()) {
            val row = mirrorReqs.getJSONObject(i)
            val url = row.getString("url")
            val host = row.getString("mirror_host")
            val ok = if (row.getBoolean("allow_raw_feed")) {
                VelaUpdateChecker.isAllowedMirrorFeedUrl(url, host)
            } else {
                VelaUpdateChecker.isAllowedMirrorUrl(url, host)
            }
            assertEquals("mirror_request_urls $url (allow_raw_feed=${row.getBoolean("allow_raw_feed")})", row.getBoolean("valid"), ok)
        }

        val sanitizeRows = doc.getJSONArray("filename_sanitization")
        for (i in 0 until sanitizeRows.length()) {
            val row = sanitizeRows.getJSONObject(i)
            val clean = app.vela.android.transport.VelaFileTransferUtils.sanitizeFilename(row.getString("input"), fallback = "vela_file")
            assertEquals("filename_sanitization ${row.getString("input")}", row.getString("expected"), clean)
        }

        val pairingRows = doc.getJSONArray("pairing_payloads")
        for (i in 0 until pairingRows.length()) {
            val row = pairingRows.getJSONObject(i)
            val parsed = app.vela.android.transport.VelaPairingPayload.parse(row.getString("json"))
            assertEquals("pairing_payloads ${row.getString("name")}", row.getBoolean("valid"), parsed != null)
            if (row.getBoolean("valid")) {
                assertEquals(row.getString("expected_host"), parsed!!.name)
                assertEquals(row.getInt("expected_port"), parsed.port)
                assertEquals(row.getString("expected_fp"), parsed.fingerprint)
            }
        }
    }

    @Test
    fun cnConcurrentCdnRacePicksVerifiedCdnAndStillFailsClosedOnSecurityException() {
        val sha = "a".repeat(64)
        val validManifest = """
            {
              "version": "0.8.0",
              "version_code": 12,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.8.0/Vela-android-arm64.apk",
              "sha256": "$sha",
              "notes": "CN race winner",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)
        val cdnBase = VelaUpdateChecker.UPDATE_FEED_CDN_BASES.first()

        // CN concurrent race: Direct returns 404, CDN returns signed manifest -> succeeds immediately
        val okRes = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.2",
                currentVersionCode = 11,
                deviceSdk = 34,
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                    assertTrue(validator(url))
                    when (url) {
                        VelaUpdateChecker.STABLE_MANIFEST_URL -> null
                        "${cdnBase}android-stable.json" -> validManifest
                        "${cdnBase}android-stable.json.sig" -> "cdn-sig".toByteArray(Charsets.UTF_8)
                        else -> null
                    }
                },
                nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "cdn-sig" },
                preferCdnRace = true
            )
        }
        assertTrue(okRes.isSuccess)
        assertEquals("0.8.0", okRes.getOrNull()?.version)

        // CN concurrent race: Direct throws SecurityException -> MUST fail closed even if CDN is slow
        val secRes = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.6.2",
                currentVersionCode = 11,
                deviceSdk = 34,
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
                    when (url) {
                        VelaUpdateChecker.STABLE_MANIFEST_URL -> validManifest
                        "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> "bad-sig".toByteArray(Charsets.UTF_8)
                        else -> {
                            Thread.sleep(150)
                            null
                        }
                    }
                },
                nativeVerifier = { _, _, _ -> false },
                preferCdnRace = true
            )
        }
        assertTrue(secRes.isFailure)
        assertTrue(secRes.exceptionOrNull() is SecurityException)
    }

    @Test
    fun watchdogDetectsSlowTrickleAndStallYetAllowsFinalCandidateToFinish() {
        val start = 1_000L
        val wd = app.vela.android.update.DownloadSpeedWatchdog(
            startedAtMs = start,
            minThroughputBytesPerSec = 100L * 1024L,
            warmupMs = 4_000L,
            stallTimeoutMs = 6_000L,
            enforceMinThroughput = true
        )
        // Within warmup grace period: 30 KB/s must NOT trigger abort yet.
        assertNull(wd.onChunk(start + 2_000L, 60 * 1024))
        // After warmup (4.5s total, 90 KB total = 20 KB/s < 100 KB/s): MUST trigger abort!
        val slowReason = wd.onChunk(start + 4_500L, 30 * 1024)
        assertNotNull(slowReason)
        assertTrue(slowReason!!.contains("速度过慢"))

        // Final candidate (`enforceMinThroughput = false`): low speed is tolerated, only full stall aborts.
        val lastWd = app.vela.android.update.DownloadSpeedWatchdog(
            startedAtMs = start,
            minThroughputBytesPerSec = 100L * 1024L,
            warmupMs = 4_000L,
            stallTimeoutMs = 6_000L,
            enforceMinThroughput = false
        )
        assertNull(lastWd.onChunk(start + 5_000L, 20 * 1024))
        assertNull(lastWd.evaluate(start + 10_500L))
        val stallReason = lastWd.evaluate(start + 11_100L)
        assertNotNull(stallReason)
        assertTrue(stallReason!!.contains("停滞"))
    }

    @Test
    fun detectsChinaNetworkHintAndRanksDownloadCandidatesWithSkipsAndProbeScores() {
        assertTrue(VelaUpdateChecker.isChinaNetworkHint("CN", "UTC"))
        assertTrue(VelaUpdateChecker.isChinaNetworkHint("US", "Asia/Shanghai"))
        assertFalse(VelaUpdateChecker.isChinaNetworkHint("US", "America/Los_Angeles"))

        val releaseUrl = "https://github.com/Surfire/Vela/releases/download/v0.6.2-rc.1/Vela-android-arm64.apk"
        val mirrors = listOf("https://gh-proxy.org/", "https://ghfast.top/", "https://hk.gh-proxy.com/")

        // CN preference puts last fastest mirror first, then remaining mirrors, then direct at tail.
        val cnOrder = VelaUpdateChecker.buildDownloadCandidates(
            releaseUrl = releaseUrl,
            mirrors = mirrors,
            preferMirrors = true,
            lastFastestMirror = "https://ghfast.top/",
            excludeSourceIds = emptySet()
        )
        assertEquals(
            listOf("https://ghfast.top/", "https://gh-proxy.org/", "https://hk.gh-proxy.com/", "direct"),
            cnOrder.map { it.id }
        )

        // Manual "换源" excludes the slow source without losing remaining sources.
        val afterSwitch = VelaUpdateChecker.buildDownloadCandidates(
            releaseUrl = releaseUrl,
            mirrors = mirrors,
            preferMirrors = true,
            lastFastestMirror = "https://ghfast.top/",
            excludeSourceIds = setOf("https://ghfast.top/")
        )
        assertEquals(
            listOf("https://gh-proxy.org/", "https://hk.gh-proxy.com/", "direct"),
            afterSwitch.map { it.id }
        )

        // Probe ranking orders passing mirrors by measured throughput descending and pushes failed ones to the tail.
        val ranked = VelaUpdateChecker.rankCandidatesWithProbeScores(
            candidates = cnOrder,
            scores = mapOf(
                "https://gh-proxy.org/" to app.vela.android.update.ProbeScore("https://gh-proxy.org/", 160_000L, 400L),
                "https://hk.gh-proxy.com/" to app.vela.android.update.ProbeScore("https://hk.gh-proxy.com/", 320_000L, 200L)
            ),
            failedProbeIds = setOf("direct")
        )
        assertEquals(
            listOf("https://hk.gh-proxy.com/", "https://gh-proxy.org/", "https://ghfast.top/", "direct"),
            ranked.map { it.id }
        )

        assertEquals("260 KB/s", VelaUpdateChecker.formatTransferSpeed(260L * 1024L))
        assertEquals("1.5 MB/s", VelaUpdateChecker.formatTransferSpeed(1536L * 1024L))
    }

    @Test
    fun raceFirstVerifiedPicksFastestWinnerAndPropagatesSecurityException() = kotlinx.coroutines.runBlocking {
        val winner = VelaUpdateChecker.raceFirstVerified(
            listOf(
                { _ ->
                    kotlinx.coroutines.delay(500)
                    "slow"
                },
                { _ ->
                    kotlinx.coroutines.delay(30)
                    "fast-cdn"
                }
            )
        )
        assertEquals("fast-cdn", winner)

        var caughtSecurity = false
        try {
            VelaUpdateChecker.raceFirstVerified(
                listOf(
                    { _ -> throw SecurityException("bad ed25519") },
                    { _ ->
                        kotlinx.coroutines.delay(250)
                        "fallback"
                    }
                )
            )
        } catch (e: SecurityException) {
            caughtSecurity = e.message?.contains("bad ed25519") == true
        }
        assertTrue(caughtSecurity)
    }

    @Test
    fun streamingWatchdogAbortsRealSlowLoopbackServerAndVerifiesFastServer() = kotlinx.coroutines.runBlocking {
        val payload = ByteArray(128 * 1024) { (it % 251).toByte() }
        val expectedSha = VelaUpdateChecker.computeSha256Hex(
            File.createTempFile("vela-sha-", ".bin").apply {
                writeBytes(payload)
                deleteOnExit()
            }
        )
        val server = java.net.ServerSocket(0, 16, java.net.InetAddress.getByName("127.0.0.1"))
        val pool = java.util.concurrent.Executors.newCachedThreadPool()
        val acceptThread = Thread {
            while (!server.isClosed) {
                val sock = try {
                    server.accept()
                } catch (_: Throwable) {
                    break
                }
                pool.execute {
                    sock.use { s ->
                        val reader = s.getInputStream().bufferedReader()
                        val reqLine = reader.readLine() ?: return@execute
                        while (true) {
                            val line = reader.readLine() ?: break
                            if (line.isEmpty()) break
                        }
                        val out = s.getOutputStream()
                        val headers = "HTTP/1.1 200 OK\r\nContent-Length: ${payload.size}\r\nConnection: close\r\n\r\n"
                        out.write(headers.toByteArray(Charsets.US_ASCII))
                        out.flush()
                        if (reqLine.startsWith("GET /slow ")) {
                            // Drip 2 KB every 120ms (~16 KB/s) so socket never times out, testing watchdog abort.
                            var off = 0
                            while (off < payload.size) {
                                val len = minOf(2048, payload.size - off)
                                try {
                                    out.write(payload, off, len)
                                    out.flush()
                                } catch (_: Throwable) {
                                    break
                                }
                                off += len
                                Thread.sleep(120)
                            }
                        } else {
                            out.write(payload)
                            out.flush()
                        }
                    }
                }
            }
        }.apply { isDaemon = true; start() }
        try {
            val port = server.localPort
            val tmpDir = kotlin.io.path.createTempDirectory("vela-dl-test").toFile().apply { deleteOnExit() }
            val part = File(tmpDir, "a.apk.part")
            val target = File(tmpDir, "a.apk")

            // 1. Slow trickle MUST trip SlowDownloadException when fallback exists.
            var trippedSlow = false
            try {
                VelaUpdateChecker.streamAndVerifyApkAttempt(
                    downloadUrl = "http://127.0.0.1:$port/slow",
                    userAgent = "VelaTest",
                    urlValidator = { it.startsWith("http://127.0.0.1:$port/") },
                    expectedHash = expectedSha,
                    partFile = part,
                    targetFile = target,
                    sourceId = "slow",
                    sourceLabel = "slow.test",
                    enforceMinThroughput = true,
                    minThroughputBytesPerSec = 100L * 1024L,
                    warmupMs = 350L,
                    stallTimeoutMs = 3_000L,
                    onProgress = {}
                )
            } catch (_: app.vela.android.update.SlowDownloadException) {
                trippedSlow = true
            }
            assertTrue("Expected slow trickle to trigger SlowDownloadException", trippedSlow)
            assertFalse(part.exists())

            // 2. Fast fallback completes and passes SHA-256 verification.
            val progressReports = mutableListOf<app.vela.android.update.VelaDownloadProgress>()
            val out = VelaUpdateChecker.streamAndVerifyApkAttempt(
                downloadUrl = "http://127.0.0.1:$port/fast",
                userAgent = "VelaTest",
                urlValidator = { it.startsWith("http://127.0.0.1:$port/") },
                expectedHash = expectedSha,
                partFile = part,
                targetFile = target,
                sourceId = "fast",
                sourceLabel = "fast.test",
                enforceMinThroughput = true,
                onProgressDetail = { progressReports.add(it) },
                onProgress = {}
            )
            assertTrue(out.isFile)
            assertEquals(payload.size.toLong(), out.length())
            assertTrue(VelaUpdateChecker.verifyFileSha256(out, expectedSha))
            assertTrue(progressReports.any { it.sourceLabel == "fast.test" && it.fraction == 1f })
        } finally {
            server.close()
            pool.shutdownNow()
            acceptThread.interrupt()
        }
    }

    @Test
    fun staleCdnCacheNeverShadowsFresherDirectCdnOrMirrorRelease() = kotlinx.coroutines.runBlocking {
        // Active CDN polling list must exclude unpurgeable gcore.jsdelivr.net.
        assertFalse(
            "gcore.jsdelivr.net must not be actively polled",
            VelaUpdateChecker.UPDATE_FEED_CDN_BASES.any { it.contains("gcore.jsdelivr.net") }
        )

        val sha = "b".repeat(64)
        fun manifestBytes(ver: String, code: Int): ByteArray = """
            {
              "version": "$ver",
              "version_code": $code,
              "url": "https://github.com/Surfire/Vela/releases/download/v$ver/Vela-android-arm64.apk",
              "sha256": "$sha",
              "notes": "Release $ver",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)

        val rc2Manifest = manifestBytes("0.7.0-rc.2", 23)
        val rc4Manifest = manifestBytes("0.7.0-rc.4", 25)
        val rc5Manifest = manifestBytes("0.7.0-rc.5", 26)
        val fastlyBase = VelaUpdateChecker.UPDATE_FEED_CDN_BASES[0]
        val cdnBase = VelaUpdateChecker.UPDATE_FEED_CDN_BASES[1]
        val directRc5Url = "https://github.com/Surfire/Vela/releases/download/v0.7.0-rc.5/vela-update-android.json"
        val releasesApiRc5 = """
            [
              {
                "tag_name": "v0.7.0-rc.5",
                "draft": false,
                "prerelease": true,
                "assets": [
                  {"name": "vela-update-android.json", "browser_download_url": "$directRc5Url"}
                ]
              }
            ]
        """.trimIndent().toByteArray(Charsets.UTF_8)

        // 1. Fast stale CDN (rc.2 <= installed rc.4) MUST NOT cancel slower Direct GitHub (rc.5).
        val directWinsOverStaleCdn = VelaUpdateChecker.checkForUpdateInternal(
            channel = VelaUpdateChannel.PRERELEASE,
            currentVersion = "0.7.0-rc.4",
            currentVersionCode = 25,
            deviceSdk = 34,
            fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                assertTrue(validator(url))
                when (url) {
                    "${fastlyBase}android-prerelease.json" -> rc2Manifest
                    "${fastlyBase}android-prerelease.json.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    "${cdnBase}android-prerelease.json" -> rc2Manifest
                    "${cdnBase}android-prerelease.json.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    VelaUpdateChecker.RELEASES_API_URL -> {
                        Thread.sleep(90)
                        releasesApiRc5
                    }
                    directRc5Url -> rc5Manifest
                    "$directRc5Url.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    else -> null
                }
            },
            nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "valid-sig" },
            preferCdnRace = true,
            cdnFreshnessGraceMs = 250L,
            staleDirectWaitMs = 600L
        )
        assertTrue(directWinsOverStaleCdn.isSuccess)
        assertEquals("0.7.0-rc.5", directWinsOverStaleCdn.getOrNull()?.version)

        // 2. Direct blocked + CDN #1 fast returns rc.4 (newer than rc.2) + CDN #2 slower returns rc.5 -> MUST pick rc.5!
        val fresherSiblingCdnWins = VelaUpdateChecker.checkForUpdateInternal(
            channel = VelaUpdateChannel.PRERELEASE,
            currentVersion = "0.7.0-rc.2",
            currentVersionCode = 23,
            deviceSdk = 34,
            fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                assertTrue(validator(url))
                when (url) {
                    VelaUpdateChecker.RELEASES_API_URL -> throw java.io.IOException("blocked")
                    "${fastlyBase}android-prerelease.json" -> rc4Manifest
                    "${fastlyBase}android-prerelease.json.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    "${cdnBase}android-prerelease.json" -> {
                        Thread.sleep(70)
                        rc5Manifest
                    }
                    "${cdnBase}android-prerelease.json.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    else -> null
                }
            },
            nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "valid-sig" },
            preferCdnRace = true,
            cdnFreshnessGraceMs = 250L,
            staleDirectWaitMs = 600L
        )
        assertTrue(fresherSiblingCdnWins.isSuccess)
        assertEquals("0.7.0-rc.5", fresherSiblingCdnWins.getOrNull()?.version)

        // 3. Direct fails + ALL CDN nodes stale (rc.2 <= installed rc.4) -> MUST consult Tier-3 signed mirror and discover rc.5!
        val firstMirror = VelaUpdateChecker.DEFAULT_GITHUB_MIRROR_PREFIXES.first()
        val mirroredPreUrl = "$firstMirror${VelaUpdateChecker.PRERELEASE_FEED_RAW_URL}"
        val mirrorRescuesStaleCdn = VelaUpdateChecker.checkForUpdateInternal(
            channel = VelaUpdateChannel.PRERELEASE,
            currentVersion = "0.7.0-rc.4",
            currentVersionCode = 25,
            deviceSdk = 34,
            fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                assertTrue(validator(url))
                when (url) {
                    VelaUpdateChecker.RELEASES_API_URL -> throw java.io.IOException("direct unreachable")
                    "${fastlyBase}android-prerelease.json",
                    "${cdnBase}android-prerelease.json" -> rc2Manifest
                    "${fastlyBase}android-prerelease.json.sig",
                    "${cdnBase}android-prerelease.json.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    mirroredPreUrl -> rc5Manifest
                    "$mirroredPreUrl.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    else -> null
                }
            },
            nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "valid-sig" },
            preferCdnRace = true,
            cdnFreshnessGraceMs = 200L,
            staleDirectWaitMs = 500L
        )
        assertTrue(mirrorRescuesStaleCdn.isSuccess)
        assertEquals("0.7.0-rc.5", mirrorRescuesStaleCdn.getOrNull()?.version)

        // 4. Direct fails + ALL CDN nodes stale on STABLE -> MUST rescue via single-hop mirrored raw android-stable.json!
        val stableOldManifest = """
            {
              "version": "0.8.3",
              "version_code": 45,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-android-arm64.apk",
              "sha256": "${"a".repeat(64)}",
              "notes": "Stale CDN stable",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)
        val stableNewManifest = """
            {
              "version": "0.8.4",
              "version_code": 46,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-android-arm64.apk",
              "sha256": "${"b".repeat(64)}",
              "notes": "Fresh mirror stable",
              "min_sdk": 29
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)
        val mirroredStableUrl = "$firstMirror${VelaUpdateChecker.STABLE_FEED_RAW_URL}"
        val mirrorRescuesStaleStableCdn = VelaUpdateChecker.checkForUpdateInternal(
            channel = VelaUpdateChannel.STABLE,
            currentVersion = "0.8.3",
            currentVersionCode = 45,
            deviceSdk = 34,
            fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, validator ->
                assertTrue(validator(url))
                when (url) {
                    VelaUpdateChecker.STABLE_MANIFEST_URL -> throw java.io.IOException("direct unreachable")
                    "${fastlyBase}android-stable.json",
                    "${cdnBase}android-stable.json" -> stableOldManifest
                    "${fastlyBase}android-stable.json.sig",
                    "${cdnBase}android-stable.json.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    mirroredStableUrl -> stableNewManifest
                    "$mirroredStableUrl.sig" -> "valid-sig".toByteArray(Charsets.UTF_8)
                    else -> null
                }
            },
            nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "valid-sig" },
            preferCdnRace = true,
            cdnFreshnessGraceMs = 200L,
            staleDirectWaitMs = 500L
        )
        assertTrue(mirrorRescuesStaleStableCdn.isSuccess)
        assertEquals("0.8.4", mirrorRescuesStaleStableCdn.getOrNull()?.version)
    }

    @Test
    fun loopbackServerSocketStaleCdnRaceEnforcesNoCacheFresherVersionAndSecurityFailClosed() =
        kotlinx.coroutines.runBlocking {
            val sha = "d".repeat(64)
            fun manifestBytes(ver: String, code: Int): ByteArray = """
                {
                  "version": "$ver",
                  "version_code": $code,
                  "url": "https://github.com/Surfire/Vela/releases/download/v$ver/Vela-android-arm64.apk",
                  "sha256": "$sha",
                  "notes": "Loopback release $ver ($code)",
                  "min_sdk": 29
                }
            """.trimIndent().toByteArray(Charsets.UTF_8)

            val rc2Manifest = manifestBytes("0.7.0-rc.2", 23)
            val rc41Manifest = manifestBytes("0.7.4-rc.2", 41)
            val rc42Manifest = manifestBytes("0.7.4-rc.2", 42)
            val stable074Manifest = manifestBytes("0.7.4", 45)
            val validSig = "loopback-valid-sig".toByteArray(Charsets.UTF_8)
            val badSig = "loopback-tampered-sig".toByteArray(Charsets.UTF_8)

            val directFresherUrl =
                "https://github.com/Surfire/Vela/releases/download/v0.7.4-rc.2/vela-update-android.json"
            val releasesApiJson = """
                [
                  {
                    "tag_name": "v0.7.4-rc.2",
                    "draft": false,
                    "prerelease": true,
                    "assets": [
                      {"name": "vela-update-android.json", "browser_download_url": "$directFresherUrl"}
                    ]
                  }
                ]
            """.trimIndent().toByteArray(Charsets.UTF_8)

            data class LoopbackRoute(
                val status: Int,
                val body: ByteArray,
                val delayMs: Long = 0L
            )

            val activeRoutes = java.util.concurrent.ConcurrentHashMap<String, LoopbackRoute>()
            val observedCacheControls = java.util.concurrent.CopyOnWriteArrayList<Pair<String, String?>>()

            val server = java.net.ServerSocket(0, 16, java.net.InetAddress.getByName("127.0.0.1"))
            val pool = java.util.concurrent.Executors.newCachedThreadPool()
            val acceptThread = Thread {
                while (!server.isClosed) {
                    val sock = try {
                        server.accept()
                    } catch (_: Throwable) {
                        break
                    }
                    pool.execute {
                        sock.use { s ->
                            val reader = s.getInputStream().bufferedReader(Charsets.US_ASCII)
                            val reqLine = reader.readLine() ?: return@execute
                            val path = reqLine.split(" ").getOrNull(1) ?: "/"
                            var cacheControl: String? = null
                            while (true) {
                                val line = reader.readLine() ?: break
                                if (line.isEmpty()) break
                                val colon = line.indexOf(':')
                                if (colon > 0) {
                                    val name = line.substring(0, colon).trim().lowercase()
                                    if (name == "cache-control") {
                                        cacheControl = line.substring(colon + 1).trim()
                                    }
                                }
                            }
                            observedCacheControls.add(path to cacheControl)

                            val route = activeRoutes[path]
                            val out = s.getOutputStream()
                            if (route == null) {
                                val resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                out.write(resp.toByteArray(Charsets.US_ASCII))
                                out.flush()
                                return@execute
                            }
                            if (route.delayMs > 0L) {
                                try {
                                    Thread.sleep(route.delayMs)
                                } catch (_: InterruptedException) {
                                    return@execute
                                }
                            }
                            val statusText = when (route.status) {
                                200 -> "OK"
                                503 -> "Service Unavailable"
                                else -> "Error"
                            }
                            val header =
                                "HTTP/1.1 ${route.status} $statusText\r\nContent-Length: ${route.body.size}\r\nConnection: close\r\n\r\n"
                            try {
                                out.write(header.toByteArray(Charsets.US_ASCII))
                                out.write(route.body)
                                out.flush()
                            } catch (_: Throwable) {
                                // Client cancelled/disconnected after winner resolved.
                            }
                        }
                    }
                }
            }.apply { isDaemon = true; start() }

            val httpGetBytesMethod = VelaUpdateChecker::class.java.getDeclaredMethod(
                "httpGetBytes",
                String::class.java,
                String::class.java,
                String::class.java,
                Boolean::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                Int::class.javaPrimitiveType,
                kotlin.jvm.functions.Function1::class.java,
                kotlin.jvm.functions.Function1::class.java
            ).apply { isAccessible = true }

            val port = server.localPort
            val fastlyBase = VelaUpdateChecker.UPDATE_FEED_CDN_BASES[0]
            val cdnBase = VelaUpdateChecker.UPDATE_FEED_CDN_BASES[1]

            fun loopbackRouteFor(url: String): String? = when (url) {
                VelaUpdateChecker.RELEASES_API_URL -> "/direct/releases"
                directFresherUrl -> "/direct/manifest.json"
                "$directFresherUrl.sig" -> "/direct/manifest.json.sig"
                "${fastlyBase}android-prerelease.json" -> "/cdn-fastly/android-prerelease.json"
                "${fastlyBase}android-prerelease.json.sig" -> "/cdn-fastly/android-prerelease.json.sig"
                "${cdnBase}android-prerelease.json" -> "/cdn-jsdelivr/android-prerelease.json"
                "${cdnBase}android-prerelease.json.sig" -> "/cdn-jsdelivr/android-prerelease.json.sig"
                else -> null
            }

            val loopbackFetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, ua, accept, allow404, maxBytes, validator ->
                assertTrue("Production allowlist validator must accept $url", validator(url))
                val routePath = loopbackRouteFor(url) ?: return@UpdateHttpBytesFetcher null
                val localUrl = "http://127.0.0.1:$port$routePath"
                val loopbackValidator: (String) -> Boolean = { it.startsWith("http://127.0.0.1:$port/") }
                try {
                    httpGetBytesMethod.invoke(
                        VelaUpdateChecker,
                        localUrl,
                        ua,
                        accept,
                        allow404,
                        maxBytes,
                        3_000,
                        3_000,
                        null,
                        loopbackValidator
                    ) as ByteArray?
                } catch (ite: java.lang.reflect.InvocationTargetException) {
                    throw ite.targetException
                }
            }

            try {
                // 1. Fast (<5ms) stale CDN (0.7.0-rc.2 / vc 23 <= installed 0.7.4-rc.1 / vc 40) vs
                //    slower (120ms) authoritative Direct GitHub (0.7.4-rc.2 / vc 42): fresher Direct MUST win.
                activeRoutes.clear()
                observedCacheControls.clear()
                activeRoutes["/cdn-fastly/android-prerelease.json"] = LoopbackRoute(200, rc2Manifest, 0L)
                activeRoutes["/cdn-fastly/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json"] = LoopbackRoute(200, rc2Manifest, 0L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)
                activeRoutes["/direct/releases"] = LoopbackRoute(200, releasesApiJson, 120L)
                activeRoutes["/direct/manifest.json"] = LoopbackRoute(200, rc42Manifest, 0L)
                activeRoutes["/direct/manifest.json.sig"] = LoopbackRoute(200, validSig, 0L)

                val directRes = VelaUpdateChecker.checkForUpdateInternal(
                    channel = VelaUpdateChannel.PRERELEASE,
                    currentVersion = "0.7.4-rc.1",
                    currentVersionCode = 40,
                    deviceSdk = 34,
                    fetcher = loopbackFetcher,
                    nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "loopback-valid-sig" },
                    preferCdnRace = true,
                    cdnFreshnessGraceMs = 450L,
                    staleDirectWaitMs = 800L
                )
                assertTrue("Expected fresher Direct release to succeed: $directRes", directRes.isSuccess)
                assertEquals("0.7.4-rc.2", directRes.getOrNull()?.version)
                assertEquals(42, directRes.getOrNull()?.versionCode)
                assertTrue("Expected real loopback HTTP requests to be recorded", observedCacheControls.isNotEmpty())
                for ((reqPath, ccHeader) in observedCacheControls) {
                    assertEquals(
                        "HTTP fetch for $reqPath must send Cache-Control: no-cache",
                        "no-cache",
                        ccHeader?.lowercase()
                    )
                }

                // 2. Direct blocked (HTTP 503) + fast (<5ms) CDN #1 returning (0.7.4-rc.2, vc 41) vs
                //    slower (120ms) sibling CDN #2 returning same SemVer higher versionCode (0.7.4-rc.2, vc 42):
                //    higher (SemVer, versionCode) MUST win!
                activeRoutes.clear()
                activeRoutes["/direct/releases"] = LoopbackRoute(503, ByteArray(0), 0L)
                activeRoutes["/cdn-fastly/android-prerelease.json"] = LoopbackRoute(200, rc41Manifest, 0L)
                activeRoutes["/cdn-fastly/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json"] = LoopbackRoute(200, rc42Manifest, 120L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)

                val siblingBuildRes = VelaUpdateChecker.checkForUpdateInternal(
                    channel = VelaUpdateChannel.PRERELEASE,
                    currentVersion = "0.7.4-rc.1",
                    currentVersionCode = 40,
                    deviceSdk = 34,
                    fetcher = loopbackFetcher,
                    nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "loopback-valid-sig" },
                    preferCdnRace = true,
                    cdnFreshnessGraceMs = 500L,
                    staleDirectWaitMs = 800L
                )
                assertTrue(siblingBuildRes.isSuccess)
                assertEquals("0.7.4-rc.2", siblingBuildRes.getOrNull()?.version)
                assertEquals(42, siblingBuildRes.getOrNull()?.versionCode)

                // 3. Direct blocked + fast (<5ms) CDN #1 returning older SemVer (0.7.0-rc.2, vc 23) vs
                //    slower (120ms) sibling CDN #2 returning fresher SemVer (0.7.4, vc 45): higher SemVer MUST win!
                activeRoutes.clear()
                activeRoutes["/direct/releases"] = LoopbackRoute(503, ByteArray(0), 0L)
                activeRoutes["/cdn-fastly/android-prerelease.json"] = LoopbackRoute(200, rc2Manifest, 0L)
                activeRoutes["/cdn-fastly/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json"] = LoopbackRoute(200, stable074Manifest, 120L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)

                val siblingSemVerRes = VelaUpdateChecker.checkForUpdateInternal(
                    channel = VelaUpdateChannel.PRERELEASE,
                    currentVersion = "0.6.9",
                    currentVersionCode = 10,
                    deviceSdk = 34,
                    fetcher = loopbackFetcher,
                    nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "loopback-valid-sig" },
                    preferCdnRace = true,
                    cdnFreshnessGraceMs = 500L,
                    staleDirectWaitMs = 800L
                )
                assertTrue(siblingSemVerRes.isSuccess)
                assertEquals("0.7.4", siblingSemVerRes.getOrNull()?.version)
                assertEquals(45, siblingSemVerRes.getOrNull()?.versionCode)

                // 4. SecurityException fails closed: fast (<5ms) CDN returns valid signed update while
                //    Direct serves a tampered Ed25519 signature at 40ms (within grace window) -> MUST fail closed!
                activeRoutes.clear()
                activeRoutes["/cdn-fastly/android-prerelease.json"] = LoopbackRoute(200, rc41Manifest, 0L)
                activeRoutes["/cdn-fastly/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json"] = LoopbackRoute(200, rc41Manifest, 0L)
                activeRoutes["/cdn-jsdelivr/android-prerelease.json.sig"] = LoopbackRoute(200, validSig, 0L)
                activeRoutes["/direct/releases"] = LoopbackRoute(200, releasesApiJson, 40L)
                activeRoutes["/direct/manifest.json"] = LoopbackRoute(200, rc42Manifest, 0L)
                activeRoutes["/direct/manifest.json.sig"] = LoopbackRoute(200, badSig, 0L)

                val secFailRes = VelaUpdateChecker.checkForUpdateInternal(
                    channel = VelaUpdateChannel.PRERELEASE,
                    currentVersion = "0.7.4-rc.1",
                    currentVersionCode = 40,
                    deviceSdk = 34,
                    fetcher = loopbackFetcher,
                    nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "loopback-valid-sig" },
                    preferCdnRace = true,
                    cdnFreshnessGraceMs = 500L,
                    staleDirectWaitMs = 800L
                )
                assertTrue("Tampered Direct signature must fail closed", secFailRes.isFailure)
                assertTrue(
                    "Expected SecurityException, got: ${secFailRes.exceptionOrNull()}",
                    secFailRes.exceptionOrNull() is SecurityException
                )
            } finally {
                server.close()
                pool.shutdownNow()
                acceptThread.interrupt()
            }
        }

    @Test
    fun parseReleaseManifestDefaultsMinSdkToApi28AndGatesAvailabilityOnDeviceSdk() {
        val sha = "a".repeat(64)
        val json = """
            {
              "version": "0.9.1",
              "version_code": 66,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.9.1/Vela-android-arm64.apk",
              "sha256": "$sha",
              "notes": "Android 9+ API 28 support"
            }
        """.trimIndent()

        val release = VelaUpdateChecker.parseReleaseManifest(json)
        assertNotNull(release)
        assertEquals(28, release!!.minSdk)
        assertTrue(VelaUpdateChecker.isUpdateAvailable("0.9.0", 65, release, deviceSdk = 28))
        assertFalse(VelaUpdateChecker.isUpdateAvailable("0.9.0", 65, release, deviceSdk = 27))
    }

    @Test
    fun selectsAbiSpecificApkAndRefusesIncompatibleArm64On32BitDevices() {
        val arm64Sha = "1".repeat(64)
        val armv7Sha = "2".repeat(64)
        val arm64Url = "https://github.com/Surfire/Vela/releases/download/v0.9.0-rc.11/Vela-android-arm64.apk"
        val armv7Url = "https://github.com/Surfire/Vela/releases/download/v0.9.0-rc.11/Vela-android-armv7.apk"
        val dualAbiJson = """
            {
              "version": "0.9.0-rc.11",
              "version_code": 69,
              "url": "$arm64Url",
              "sha256": "$arm64Sha",
              "notes": "Dual-ABI release",
              "min_sdk": 28,
              "abis": {
                "arm64-v8a": {
                  "url": "$arm64Url",
                  "sha256": "$arm64Sha"
                },
                "armeabi-v7a": {
                  "url": "$armv7Url",
                  "sha256": "${armv7Sha.uppercase()}"
                }
              }
            }
        """.trimIndent()

        // 1. 64-bit device (supports both arm64-v8a and armeabi-v7a) prefers arm64-v8a.
        val arm64Release = VelaUpdateChecker.parseReleaseManifest(
            dualAbiJson,
            supportedAbis = listOf("arm64-v8a", "armeabi-v7a", "armeabi")
        )
        assertNotNull(arm64Release)
        assertEquals("arm64-v8a", arm64Release!!.abi)
        assertEquals(arm64Url, arm64Release.url)
        assertEquals(arm64Sha, arm64Release.sha256)

        // 2. 32-bit-only device (e.g. Amlogic S905X3 TV box) selects armeabi-v7a APK.
        val armv7Release = VelaUpdateChecker.parseReleaseManifest(
            dualAbiJson,
            supportedAbis = listOf("armeabi-v7a", "armeabi")
        )
        assertNotNull(armv7Release)
        assertEquals("armeabi-v7a", armv7Release!!.abi)
        assertEquals(armv7Url, armv7Release.url)
        assertEquals(armv7Sha, armv7Release.sha256)
        assertTrue(
            VelaUpdateChecker.isUpdateAvailable(
                "0.9.0-rc.10",
                68,
                armv7Release,
                deviceSdk = 28,
                supportedAbis = listOf("armeabi-v7a", "armeabi")
            )
        )
        // Defense in depth: arm64-v8a release is never eligible on a 32-bit-only device.
        assertFalse(
            VelaUpdateChecker.isUpdateAvailable(
                "0.9.0-rc.10",
                68,
                arm64Release,
                deviceSdk = 28,
                supportedAbis = listOf("armeabi-v7a")
            )
        )

        // 3. Unsupported ABI (e.g. x86-only or empty list) refuses cleanly.
        assertNull(VelaUpdateChecker.parseReleaseManifest(dualAbiJson, supportedAbis = listOf("x86")))
        assertNull(VelaUpdateChecker.parseReleaseManifest(dualAbiJson, supportedAbis = emptyList()))

        // 4. Legacy manifest without `abis` works for arm64-v8a but refuses 32-bit-only devices.
        val legacyArm64OnlyJson = """
            {
              "version": "0.9.0-rc.10",
              "version_code": 68,
              "url": "https://github.com/Surfire/Vela/releases/download/v0.9.0-rc.10/Vela-android-arm64.apk",
              "sha256": "$arm64Sha",
              "notes": "Legacy arm64-only release",
              "min_sdk": 28
            }
        """.trimIndent()
        val legacyArm64 = VelaUpdateChecker.parseReleaseManifest(
            legacyArm64OnlyJson,
            supportedAbis = listOf("arm64-v8a", "armeabi-v7a")
        )
        assertNotNull(legacyArm64)
        assertEquals("arm64-v8a", legacyArm64!!.abi)
        assertNull(
            "32-bit-only device must NEVER fall back to arm64-v8a on a legacy manifest",
            VelaUpdateChecker.parseReleaseManifest(
                legacyArm64OnlyJson,
                supportedAbis = listOf("armeabi-v7a", "armeabi")
            )
        )

        // 5. Untrusted URL or bad sha256 inside selected `abis` entry fails closed.
        val evilArmv7Json = dualAbiJson.replace(armv7Url, "https://evil.example.com/Vela-android-armv7.apk")
        assertNull(
            VelaUpdateChecker.parseReleaseManifest(
                evilArmv7Json,
                supportedAbis = listOf("armeabi-v7a")
            )
        )
    }

    @Test
    fun checkForUpdateSelectsArmv7AndGracefullySkipsArm64OnlyReleaseOn32BitDevice() {
        val arm64Sha = "a".repeat(64)
        val armv7Sha = "b".repeat(64)
        val arm64Url = "https://github.com/Surfire/Vela/releases/download/v0.9.0/Vela-android-arm64.apk"
        val armv7Url = "https://github.com/Surfire/Vela/releases/download/v0.9.0/Vela-android-armv7.apk"
        val dualManifestBytes = """
            {
              "version": "0.9.0",
              "version_code": 69,
              "url": "$arm64Url",
              "sha256": "$arm64Sha",
              "notes": "Dual-ABI GA",
              "min_sdk": 28,
              "abis": {
                "arm64-v8a": { "url": "$arm64Url", "sha256": "$arm64Sha" },
                "armeabi-v7a": { "url": "$armv7Url", "sha256": "$armv7Sha" }
              }
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)
        val arm64OnlyManifestBytes = """
            {
              "version": "0.9.0",
              "version_code": 69,
              "url": "$arm64Url",
              "sha256": "$arm64Sha",
              "notes": "arm64-only release",
              "min_sdk": 28,
              "abis": {
                "arm64-v8a": { "url": "$arm64Url", "sha256": "$arm64Sha" }
              }
            }
        """.trimIndent().toByteArray(Charsets.UTF_8)
        val sigBytes = "valid-abi-sig".toByteArray(Charsets.UTF_8)

        // 1. 32-bit device gets the signed armeabi-v7a APK from Tier-1 Direct.
        val armv7Result = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.9.0-rc.10",
                currentVersionCode = 68,
                deviceSdk = 28,
                supportedAbis = listOf("armeabi-v7a", "armeabi"),
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
                    when (url) {
                        VelaUpdateChecker.STABLE_MANIFEST_URL -> dualManifestBytes
                        "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> sigBytes
                        else -> null
                    }
                },
                nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "valid-abi-sig" }
            )
        }
        assertTrue(armv7Result.isSuccess)
        val release = armv7Result.getOrNull()
        assertNotNull(release)
        assertEquals("armeabi-v7a", release!!.abi)
        assertEquals(armv7Url, release.url)
        assertEquals(armv7Sha, release.sha256)

        // 2. 32-bit device on a validly signed arm64-only manifest returns Result.success(null) gracefully.
        val gracefulSkip = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.9.0-rc.10",
                currentVersionCode = 68,
                deviceSdk = 28,
                supportedAbis = listOf("armeabi-v7a"),
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
                    when (url) {
                        VelaUpdateChecker.STABLE_MANIFEST_URL -> arm64OnlyManifestBytes
                        "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> sigBytes
                        else -> null
                    }
                },
                nativeVerifier = { _, _, sig -> String(sig, Charsets.UTF_8) == "valid-abi-sig" }
            )
        }
        assertTrue("Validly signed arm64-only manifest should resolve gracefully without error", gracefulSkip.isSuccess)
        assertNull("32-bit device must receive null update when armeabi-v7a APK is unavailable", gracefulSkip.getOrNull())

        // 3. Invalid signature on arm64-only manifest STILL fails closed with SecurityException!
        val badSigOnUnsupported = kotlinx.coroutines.runBlocking {
            VelaUpdateChecker.checkForUpdateInternal(
                channel = VelaUpdateChannel.STABLE,
                currentVersion = "0.9.0-rc.10",
                currentVersionCode = 68,
                deviceSdk = 28,
                supportedAbis = listOf("armeabi-v7a"),
                fetcher = VelaUpdateChecker.UpdateHttpBytesFetcher { url, _, _, _, _, _ ->
                    when (url) {
                        VelaUpdateChecker.STABLE_MANIFEST_URL -> arm64OnlyManifestBytes
                        "${VelaUpdateChecker.STABLE_MANIFEST_URL}.sig" -> "forged-sig".toByteArray(Charsets.UTF_8)
                        else -> null
                    }
                },
                nativeVerifier = { _, _, _ -> false }
            )
        }
        assertTrue(badSigOnUnsupported.isFailure)
        assertTrue(badSigOnUnsupported.exceptionOrNull() is SecurityException)
    }
}
