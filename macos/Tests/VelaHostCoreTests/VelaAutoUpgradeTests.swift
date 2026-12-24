import CryptoKit
import Foundation
import Security
import XCTest
@testable import VelaHostCore

final class VelaAutoUpgradeTests: XCTestCase {
    private static func makeManifest(
        version: String = "9.9.9",
        build: String = "999",
        url: String = "https://github.com/Surfire/Vela/releases/download/v9.9.9/Vela-macos-arm64.zip"
    ) -> (manifest: VelaReleaseManifest, data: Data, pubHex: String, sigB64: String) {
        let priv = Curve25519.Signing.PrivateKey()
        let pubHex = priv.publicKey.rawRepresentation.map { String(format: "%02x", $0) }.joined()
        let sha = String(repeating: "a", count: 64)
        let json = """
        {"version":"\(version)","build":"\(build)","url":"\(url)","sha256":"\(sha)","notes":"auto-upgrade test"}
        """
        let data = Data(json.utf8)
        let sig = try! priv.signature(for: data)
        let sigB64 = sig.base64EncodedString()
        let manifest = try! VelaUpdater.parseAndCompareManifest(
            data,
            channel: .stable,
            currentVersion: "0.1.0",
            currentBuild: "1",
            pinnedPublicKey: pubHex,
            detachedSignature: sigB64
        )!
        return (manifest, data, pubHex, sigB64)
    }

    private static func makeDummyReleaseSignedMode() throws -> VelaUpdater.SigningMode {
        var req: SecRequirement?
        let status = SecRequirementCreateWithString("identifier \"app.vela.host\"" as CFString, [], &req)
        guard status == errSecSuccess, let req else {
            throw XCTSkip("Unable to create SecRequirement")
        }
        return .releaseSigned(requirement: req, bundleId: VelaUpdater.bundleIdentifier)
    }

    private func makeIsolatedDefaults() -> (UserDefaults, String) {
        let suiteName = "app.vela.tests.autoupgrade.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        addTeardownBlock {
            UserDefaults(suiteName: suiteName)?.removePersistentDomain(forName: suiteName)
        }
        return (defaults, suiteName)
    }

    @MainActor
    private func waitUntil(
        timeout: TimeInterval = 2.0,
        pollNanoseconds: UInt64 = 10_000_000,
        _ condition: @MainActor () -> Bool
    ) async -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() {
                return true
            }
            try? await Task.sleep(nanoseconds: pollNanoseconds)
        }
        return condition()
    }

    func testDecideAutoUpdateActionAllOutcomes() {
        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: true,
                hasAvailableRelease: false,
                installableInPlace: true,
                isParentDirectoryWritable: true,
                hasActiveSession: false,
                userIdleSeconds: 120,
                alreadyAttemptedThisRelease: false
            ),
            .skipUpToDate
        )

        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: false,
                hasAvailableRelease: true,
                installableInPlace: true,
                isParentDirectoryWritable: true,
                hasActiveSession: false,
                userIdleSeconds: 120,
                alreadyAttemptedThisRelease: false
            ),
            .skipDisabled
        )

        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: true,
                hasAvailableRelease: true,
                installableInPlace: true,
                isParentDirectoryWritable: true,
                hasActiveSession: false,
                userIdleSeconds: 120,
                alreadyAttemptedThisRelease: true
            ),
            .skipDisabled
        )

        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: true,
                hasAvailableRelease: true,
                installableInPlace: false,
                isParentDirectoryWritable: true,
                hasActiveSession: false,
                userIdleSeconds: 120,
                alreadyAttemptedThisRelease: false
            ),
            .skipNotInstallable
        )

        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: true,
                hasAvailableRelease: true,
                installableInPlace: true,
                isParentDirectoryWritable: false,
                hasActiveSession: false,
                userIdleSeconds: 120,
                alreadyAttemptedThisRelease: false
            ),
            .skipParentNotWritable
        )

        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: true,
                hasAvailableRelease: true,
                installableInPlace: true,
                isParentDirectoryWritable: true,
                hasActiveSession: true,
                userIdleSeconds: 120,
                alreadyAttemptedThisRelease: false
            ),
            .waitForIdle
        )

        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: true,
                hasAvailableRelease: true,
                installableInPlace: true,
                isParentDirectoryWritable: true,
                hasActiveSession: false,
                userIdleSeconds: VelaUpdater.autoUpdateMinIdleSeconds - 0.5,
                alreadyAttemptedThisRelease: false
            ),
            .waitForIdle
        )

        XCTAssertEqual(
            VelaUpdater.decideAutoUpdateAction(
                autoInstallEnabled: true,
                hasAvailableRelease: true,
                installableInPlace: true,
                isParentDirectoryWritable: true,
                hasActiveSession: false,
                userIdleSeconds: VelaUpdater.autoUpdateMinIdleSeconds,
                alreadyAttemptedThisRelease: false
            ),
            .installNow
        )
    }

    func testParentDirectoryWritableAndSystemIdleHelpers() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("vela-writable-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let fakeApp = tmpDir.appendingPathComponent("VelaHost.app", isDirectory: true)
        XCTAssertTrue(VelaUpdater.isParentDirectoryWritable(for: fakeApp))

        let roDir = tmpDir.appendingPathComponent("readonly", isDirectory: true)
        try FileManager.default.createDirectory(at: roDir, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o555], ofItemAtPath: roDir.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: roDir.path) }
        // Root can still write 0555 dirs in some CI containers, so only assert when not root.
        if geteuid() != 0 {
            XCTAssertFalse(VelaUpdater.isParentDirectoryWritable(for: roDir.appendingPathComponent("VelaHost.app", isDirectory: true)))
        }
        XCTAssertGreaterThanOrEqual(VelaUpdater.systemUserIdleSeconds(), 0)
    }

    @MainActor
    func testUpdateStoreWaitsForSessionEndAndIdleThenAutoInstallsOnce() async throws {
        let fixture = Self.makeManifest()
        let signingMode = try Self.makeDummyReleaseSignedMode()
        let fakeBundleURL = URL(fileURLWithPath: "/tmp/VelaAutoUpgradeTest.app")
        let updater = VelaUpdater(
            bundleURL: fakeBundleURL,
            pinnedPublicKeyHex: fixture.pubHex,
            signingModeOverride: signingMode,
            byteFetcher: { url, _, _, _ in
                if url.path.hasSuffix(".sig") {
                    return Data(fixture.sigB64.utf8)
                }
                return fixture.data
            },
            preferCDNRaceOverride: false,
            currentVersionOverride: "0.1.0",
            currentBuildOverride: "1"
        )

        let (defaults, _) = makeIsolatedDefaults()
        let store = VelaUpdateStore(
            defaults: defaults,
            updater: updater,
            currentVersion: "0.1.0",
            currentBuild: "1"
        )
        XCTAssertTrue(store.autoInstallEnabled)

        let sessionBox = BoolBox(true)
        let idleBox = IdleBox(5)
        let installBox = CounterBox()
        var relaunchedURLs: [URL] = []

        store.idleRecheckInterval = .milliseconds(40)
        store.hasActiveSessionProvider = { sessionBox.value }
        store.userIdleSecondsProvider = { idleBox.value }
        store.parentDirectoryWritableProvider = { _ in true }
        store.relaunchHandler = { relaunchedURLs.append($0) }
        store.autoInstallActionForTest = { rel in
            installBox.increment(rel.version)
        }

        store.checkForUpdates(userInitiated: false)
        let pendingReady = await waitUntil {
            store.availableRelease != nil && store.isPendingIdleInstall
        }
        XCTAssertTrue(pendingReady)
        XCTAssertEqual(installBox.count, 0)
        XCTAssertEqual(relaunchedURLs.count, 0)
        XCTAssertEqual(store.statusMessage, VelaCoreL10n.format("updater.status.found_wait_idle_format", "9.9.9"))

        // Session ends, but user is still active (<60s idle).
        sessionBox.value = false
        store.notifySessionEnded()
        try? await Task.sleep(nanoseconds: 80_000_000)
        XCTAssertTrue(store.isPendingIdleInstall)
        XCTAssertEqual(installBox.count, 0)

        // User becomes idle >= 60s; recheck loop autonomously triggers install + relaunch once.
        idleBox.value = 90
        let installed = await waitUntil {
            installBox.count == 1 && relaunchedURLs.count == 1 && !store.isInstalling
        }
        XCTAssertTrue(installed)
        XCTAssertFalse(store.isPendingIdleInstall)
        XCTAssertEqual(relaunchedURLs, [fakeBundleURL])

        // Anti-loop guard prevents duplicate auto-install on subsequent session end.
        store.notifySessionEnded()
        try? await Task.sleep(nanoseconds: 80_000_000)
        XCTAssertEqual(installBox.count, 1)
    }

    @MainActor
    func testCommunityUpdateShowsManualDownloadWithoutChangingIdlePreference() async throws {
        let fixture = Self.makeManifest()
        let updater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/tmp/VelaCommunityUpdateTest.app"),
            pinnedPublicKeyHex: fixture.pubHex,
            signingModeOverride: .adHoc,
            byteFetcher: { url, _, _, _ in
                url.path.hasSuffix(".sig") ? Data(fixture.sigB64.utf8) : fixture.data
            },
            preferCDNRaceOverride: false,
            currentVersionOverride: "0.1.0",
            currentBuildOverride: "1"
        )
        let (defaults, _) = makeIsolatedDefaults()
        let store = VelaUpdateStore(defaults: defaults, updater: updater)
        store.hasActiveSessionProvider = { false }
        store.userIdleSecondsProvider = { 120 }
        store.parentDirectoryWritableProvider = { _ in true }
        store.autoInstallActionForTest = { _ in XCTFail("Ad-hoc updates require a manual download") }
        store.checkForUpdates(userInitiated: true)
        let settled = await waitUntil { !store.isChecking }
        XCTAssertTrue(settled)
        XCTAssertNil(store.errorMessage)
        XCTAssertEqual(store.availableRelease?.version, fixture.manifest.version)
        XCTAssertFalse(store.installableInPlace)
        XCTAssertFalse(store.isPendingIdleInstall)
        XCTAssertTrue(store.autoInstallEnabled)
        let expectedBuildSuffix = fixture.manifest.build.isEmpty ? "" : " (build \(fixture.manifest.build))"
        XCTAssertEqual(
            store.statusMessage,
            VelaCoreL10n.format("updater.status.manual_download_format", fixture.manifest.version, expectedBuildSuffix)
        )
    }

    @MainActor
    func testUpdateStoreFailedAutoInstallLatchesAntiLoopGuard() async throws {
        let fixture = Self.makeManifest(version: "8.8.8", build: "888")
        let signingMode = try Self.makeDummyReleaseSignedMode()
        let updater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/tmp/VelaAutoUpgradeFailTest.app"),
            pinnedPublicKeyHex: fixture.pubHex,
            signingModeOverride: signingMode,
            byteFetcher: { url, _, _, _ in
                if url.path.hasSuffix(".sig") {
                    return Data(fixture.sigB64.utf8)
                }
                return fixture.data
            },
            preferCDNRaceOverride: false,
            currentVersionOverride: "0.1.0",
            currentBuildOverride: "1"
        )

        let (defaults, _) = makeIsolatedDefaults()
        let store = VelaUpdateStore(
            defaults: defaults,
            updater: updater,
            currentVersion: "0.1.0",
            currentBuild: "1"
        )
        let installBox = CounterBox()
        var relaunchCount = 0

        store.idleRecheckInterval = .milliseconds(30)
        store.hasActiveSessionProvider = { false }
        store.userIdleSecondsProvider = { 120 }
        store.parentDirectoryWritableProvider = { _ in true }
        store.relaunchHandler = { _ in relaunchCount += 1 }
        store.autoInstallActionForTest = { rel in
            installBox.increment(rel.version)
            throw VelaUpdateError("simulated download failure")
        }

        store.checkForUpdates(userInitiated: false)
        let failed = await waitUntil {
            installBox.count == 1 && !store.isInstalling && store.errorMessage != nil
        }
        XCTAssertTrue(failed)
        XCTAssertEqual(relaunchCount, 0)
        XCTAssertFalse(store.isPendingIdleInstall)

        // Subsequent idle evaluations MUST NOT retry the failed build automatically.
        store.notifySessionEnded()
        store.evaluatePendingAutoInstall()
        try? await Task.sleep(nanoseconds: 80_000_000)
        XCTAssertEqual(installBox.count, 1)
    }

    @MainActor
    func testUpdateStoreParentNotWritableSkipsAutoInstallAndDisablingClearsPending() async throws {
        let fixture = Self.makeManifest(version: "7.7.7", build: "777")
        let signingMode = try Self.makeDummyReleaseSignedMode()
        let updater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/tmp/VelaReadOnlyTest.app"),
            pinnedPublicKeyHex: fixture.pubHex,
            signingModeOverride: signingMode,
            byteFetcher: { url, _, _, _ in
                if url.path.hasSuffix(".sig") {
                    return Data(fixture.sigB64.utf8)
                }
                return fixture.data
            },
            preferCDNRaceOverride: false,
            currentVersionOverride: "0.1.0",
            currentBuildOverride: "1"
        )

        let (defaults, _) = makeIsolatedDefaults()
        let store = VelaUpdateStore(
            defaults: defaults,
            updater: updater,
            currentVersion: "0.1.0",
            currentBuild: "1"
        )
        let installBox = CounterBox()
        store.hasActiveSessionProvider = { false }
        store.userIdleSecondsProvider = { 300 }
        store.parentDirectoryWritableProvider = { _ in false }
        store.relaunchHandler = { _ in XCTFail("Must not relaunch when parent is not writable") }
        store.autoInstallActionForTest = { rel in installBox.increment(rel.version) }

        store.checkForUpdates(userInitiated: false)
        let settled = await waitUntil {
            store.availableRelease != nil && !store.isChecking
        }
        XCTAssertTrue(settled)
        XCTAssertFalse(store.isPendingIdleInstall)
        XCTAssertEqual(installBox.count, 0)
        XCTAssertEqual(store.statusMessage, VelaCoreL10n.format("updater.status.found_not_writable_format", "7.7.7"))

        // When parent becomes writable while session is active, enabling/waiting sets pending,
        // and toggling autoInstallEnabled OFF cancels pending immediately.
        store.parentDirectoryWritableProvider = { _ in true }
        store.hasActiveSessionProvider = { true }
        store.evaluatePendingAutoInstall()
        XCTAssertTrue(store.isPendingIdleInstall)
        store.autoInstallEnabled = false
        XCTAssertFalse(store.isPendingIdleInstall)
        XCTAssertFalse(defaults.bool(forKey: "vela.updates.autoInstall.v1"))
    }
}

private final class BoolBox: @unchecked Sendable {
    private let lock = NSLock()
    private var _value: Bool

    init(_ value: Bool) {
        self._value = value
    }

    var value: Bool {
        get { lock.withLock { _value } }
        set { lock.withLock { _value = newValue } }
    }
}

private final class IdleBox: @unchecked Sendable {
    private let lock = NSLock()
    private var _value: TimeInterval

    init(_ value: TimeInterval) {
        self._value = value
    }

    var value: TimeInterval {
        get { lock.withLock { _value } }
        set { lock.withLock { _value = newValue } }
    }
}

private final class CounterBox: @unchecked Sendable {
    private let lock = NSLock()
    private var _count = 0
    private var _versions: [String] = []

    var count: Int {
        lock.withLock { _count }
    }

    func increment(_ version: String) {
        lock.withLock {
            _count += 1
            _versions.append(version)
        }
    }
}
