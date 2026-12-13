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

        // Canonical signing payload must exclude the embedded `signature` field itself
        val payloadA = VelaUpdateChecker.canonicalManifestSigningPayload(parsed)
        val payloadB = VelaUpdateChecker.canonicalManifestSigningPayload(parsed.copy(signature = "different-sig"))
        val payloadNoSig = VelaUpdateChecker.canonicalManifestSigningPayload(parsed.copy(signature = ""))
        assertEquals(String(payloadA, Charsets.UTF_8), String(payloadB, Charsets.UTF_8))
        assertEquals(String(payloadA, Charsets.UTF_8), String(payloadNoSig, Charsets.UTF_8))
        assertFalse(String(payloadA, Charsets.UTF_8).contains("sig-ed25519-hex"))

        val noKeyRes = VelaUpdateChecker.verifyReleaseManifestSignature(payloadA, parsed.signature, publicKeyUtf8 = "")
        assertEquals(ManifestSignatureResult.SKIPPED_NO_KEY_OR_SIGNATURE, noKeyRes)
        assertTrue(VelaUpdateChecker.isManifestSignatureAccepted(noKeyRes, publicKeyUtf8 = ""))

        val missingRes = VelaUpdateChecker.verifyReleaseManifestSignature(payloadA, "", publicKeyUtf8 = "pk-hex")
        assertEquals(ManifestSignatureResult.MISSING_SIGNATURE, missingRes)
        assertFalse(VelaUpdateChecker.isManifestSignatureAccepted(missingRes, publicKeyUtf8 = "pk-hex"))

        val verifiedRes = VelaUpdateChecker.verifyReleaseManifestSignature(payloadA, parsed.signature, publicKeyUtf8 = "pk-hex") { _, _, _ -> true }
        assertEquals(ManifestSignatureResult.VERIFIED, verifiedRes)
        assertTrue(VelaUpdateChecker.isManifestSignatureAccepted(verifiedRes, publicKeyUtf8 = "pk-hex"))

        val invalidRes = VelaUpdateChecker.verifyReleaseManifestSignature(payloadA, parsed.signature, publicKeyUtf8 = "pk-hex") { _, _, _ -> false }
        assertEquals(ManifestSignatureResult.INVALID, invalidRes)
        assertFalse(VelaUpdateChecker.isManifestSignatureAccepted(invalidRes, publicKeyUtf8 = "pk-hex"))

        // Fail-closed: when a pinned public key is configured, unavailable native verifier MUST NOT pass!
        val unavailRes = VelaUpdateChecker.verifyReleaseManifestSignature(payloadA, parsed.signature, publicKeyUtf8 = "pk-hex") { _, _, _ -> null }
        assertEquals(ManifestSignatureResult.SKIPPED_NATIVE_UNAVAILABLE, unavailRes)
        assertFalse(VelaUpdateChecker.isManifestSignatureAccepted(unavailRes, publicKeyUtf8 = "pk-hex"))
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
            VelaUpdateChecker.STABLE_MANIFEST_URL,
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
            "https://gh-proxy.org./"
        )
        for (mirror in badMirrors) {
            assertNull("validateMirrorPrefix must reject $mirror", VelaUpdateChecker.validateMirrorPrefix(mirror))
        }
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
}
