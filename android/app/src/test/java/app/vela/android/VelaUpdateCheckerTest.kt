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
}
