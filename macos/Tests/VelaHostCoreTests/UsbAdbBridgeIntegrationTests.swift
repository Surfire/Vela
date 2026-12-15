import CryptoKit
import Foundation
import XCTest
@testable import VelaHostCore

final class UsbAdbBridgeIntegrationTests: XCTestCase {

    // MARK: - Fake-adb Subprocess Integration Tests

    func testFakeAdbSubprocessLifecycleTransitionsAndSelfHeal() throws {
        let fm = FileManager.default
        let tempDir = fm.temporaryDirectory
            .appendingPathComponent("vela-macos-fake-adb-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: tempDir) }

        let fakeAdbURL = tempDir.appendingPathComponent("fake-adb.sh")
        let modeURL = tempDir.appendingPathComponent("mode.txt")
        let revURL = tempDir.appendingPathComponent("reverse.txt")
        let logURL = tempDir.appendingPathComponent("calls.log")

        let escapedDir = tempDir.path.replacingOccurrences(of: "'", with: "'\\''")
        let script = """
        #!/bin/sh
        STATE_DIR='\(escapedDir)'
        MODE_FILE="$STATE_DIR/mode.txt"
        REV_FILE="$STATE_DIR/reverse.txt"
        LOG_FILE="$STATE_DIR/calls.log"
        printf '%s\\n' "$*" >> "$LOG_FILE"
        MODE=""
        if [ -f "$MODE_FILE" ]; then
            MODE=$(cat "$MODE_FILE")
        fi
        if [ "$1" = "devices" ]; then
            if [ "$MODE" = "devices_error" ]; then
                printf 'adb: error: daemon not running on tcp:5037\\n' >&2
                exit 1
            fi
            printf 'List of devices attached\\n'
            printf '192.168.1.99:5555\\tdevice\\n'
            printf 'adb-wireless._adb-tls-connect._tcp\\tdevice\\n'
            case "$MODE" in
                unauthorized)
                    printf 'MACFAKEUSB01\\tunauthorized\\n'
                    ;;
                device|reverse_list_error)
                    printf 'MACFAKEUSB01\\tdevice\\n'
                    ;;
                offline)
                    printf 'MACFAKEUSB01\\toffline\\n'
                    ;;
            esac
            exit 0
        fi
        if [ "$1" = "-s" ] && [ "$3" = "reverse" ] && [ "$4" = "--list" ]; then
            if [ "$MODE" = "reverse_list_error" ]; then
                printf "adb: error: device '%s' not found\\n" "$2" >&2
                exit 1
            fi
            if [ -f "$REV_FILE" ]; then
                cat "$REV_FILE"
            fi
            exit 0
        fi
        if [ "$1" = "-s" ] && [ "$3" = "reverse" ]; then
            printf 'UsbFfs %s %s\\n' "$4" "$5" > "$REV_FILE"
            exit 0
        fi
        printf 'adb: unsupported args: %s\\n' "$*" >&2
        exit 1
        """
        try script.write(to: fakeAdbURL, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: fakeAdbURL.path)

        func setMode(_ mode: String) throws {
            try "\(mode)\n".write(to: modeURL, atomically: true, encoding: .utf8)
        }

        func readCalls() -> [String] {
            guard let text = try? String(contentsOf: logURL, encoding: .utf8) else { return [] }
            return text
                .split(whereSeparator: \.isNewline)
                .map { String($0).trimmingCharacters(in: .whitespaces) }
                .filter { !$0.isEmpty }
        }

        func clearCalls() {
            try? fm.removeItem(at: logURL)
        }

        let port: UInt16 = UsbAdbBridgeWatcher.defaultUsbBridgePort
        let watcher = UsbAdbBridgeWatcher(bridgePort: port)
        let fakeAdbPath = fakeAdbURL.path

        func pollTick() -> [String] {
            var logs: [String] = []
            watcher.reconcileOnce(
                runAdb: { args in watcher.runProcess(executable: fakeAdbPath, arguments: args) },
                log: { logs.append($0) }
            )
            return logs
        }

        // 1. unauthorized -> logged once, no reverse called; repeat poll produces zero duplicate logs.
        try setMode("unauthorized")
        clearCalls()
        let unauthLogs = pollTick()
        XCTAssertEqual(readCalls(), ["devices"])
        XCTAssertTrue(unauthLogs.contains { $0.contains("unauthorized") && $0.contains("MACFAKEUSB01") })
        XCTAssertFalse(fm.fileExists(atPath: revURL.path))

        clearCalls()
        let repeatUnauthLogs = pollTick()
        XCTAssertEqual(readCalls(), ["devices"])
        XCTAssertTrue(repeatUnauthLogs.isEmpty)

        // 2. device ready with empty reverse list -> activates reverse tcp:<port> tcp:<port>.
        try setMode("device")
        clearCalls()
        let activateLogs = pollTick()
        XCTAssertEqual(
            readCalls(),
            [
                "devices",
                "-s MACFAKEUSB01 reverse --list",
                "-s MACFAKEUSB01 reverse tcp:\(port) tcp:\(port)",
            ]
        )
        XCTAssertTrue(activateLogs.contains { $0.contains("Activated USB-C ADB reverse bridge") })
        let revState = try String(contentsOf: revURL, encoding: .utf8)
        XCTAssertTrue(UsbAdbBridgeWatcher.reverseListContainsPort(revState, bridgePort: port))

        // 3. idempotent skip when rule is already present in reverse --list.
        clearCalls()
        let idempotentLogs = pollTick()
        XCTAssertEqual(
            readCalls(),
            [
                "devices",
                "-s MACFAKEUSB01 reverse --list",
            ]
        )
        XCTAssertTrue(idempotentLogs.isEmpty)

        // 4. external fault drops reverse rule (adbd restart simulation) -> auto-heals on next poll.
        try fm.removeItem(at: revURL)
        clearCalls()
        let healLogs = pollTick()
        XCTAssertEqual(
            readCalls(),
            [
                "devices",
                "-s MACFAKEUSB01 reverse --list",
                "-s MACFAKEUSB01 reverse tcp:\(port) tcp:\(port)",
            ]
        )
        XCTAssertTrue(healLogs.contains { $0.contains("Re-activated dropped USB-C ADB reverse bridge") })
        XCTAssertTrue(
            UsbAdbBridgeWatcher.reverseListContainsPort(
                try String(contentsOf: revURL, encoding: .utf8),
                bridgePort: port
            )
        )

        // 5. offline transition -> logged cleanly, no reverse called.
        try setMode("offline")
        clearCalls()
        let offlineLogs = pollTick()
        XCTAssertEqual(readCalls(), ["devices"])
        XCTAssertTrue(offlineLogs.contains { $0.contains("offline") && $0.contains("MACFAKEUSB01") })

        // 6. non-zero exit with stderr on `reverse --list` and `devices` -> handled cleanly without crash.
        try setMode("reverse_list_error")
        clearCalls()
        let revErrLogs = pollTick()
        XCTAssertEqual(
            readCalls(),
            [
                "devices",
                "-s MACFAKEUSB01 reverse --list",
            ]
        )
        XCTAssertTrue(revErrLogs.contains { $0.contains("device 'MACFAKEUSB01' not found") })

        try setMode("devices_error")
        clearCalls()
        let devErrLogs = pollTick()
        XCTAssertEqual(readCalls(), ["devices"])
        XCTAssertTrue(devErrLogs.contains { $0.contains("daemon not running on tcp:5037") })

        let directFailure = watcher.runProcess(executable: fakeAdbPath, arguments: ["devices"])
        switch directFailure {
        case .success(let out):
            XCTFail("Expected non-zero adb exit failure, got success: \(out)")
        case .failure(let err):
            XCTAssertTrue(err.contains("daemon not running on tcp:5037"), "Unexpected stderr: \(err)")
        }
    }

    func testRunProcessDrainsOver128KiBSimultaneousStdoutAndStderrWithoutDeadlock() throws {
        let fm = FileManager.default
        let tempDir = fm.temporaryDirectory
            .appendingPathComponent("vela-macos-pipedrain-\(UUID().uuidString)", isDirectory: true)
        try fm.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? fm.removeItem(at: tempDir) }

        let floodScriptURL = tempDir.appendingPathComponent("fake-adb-flood.sh")
        // Write 256 KiB (262,144 bytes > 128 KiB, far exceeding macOS 64 KiB POSIX pipe buffers)
        // simultaneously to BOTH stdout and stderr in parallel subshells.
        let script = """
        #!/bin/sh
        ( dd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\\0' 'O' ) &
        PID_OUT=$!
        ( dd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\\0' 'E' >&2 ) &
        PID_ERR=$!
        wait $PID_OUT
        wait $PID_ERR
        exit "${1:-0}"
        """
        try script.write(to: floodScriptURL, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o755], ofItemAtPath: floodScriptURL.path)

        let watcher = UsbAdbBridgeWatcher()

        let startSuccess = Date()
        let okRes = watcher.runProcess(executable: floodScriptURL.path, arguments: ["0"])
        let elapsedSuccess = Date().timeIntervalSince(startSuccess)
        XCTAssertLessThan(elapsedSuccess, 5.0, "PipeDrain took too long on >128 KiB simultaneous output")
        switch okRes {
        case .success(let stdout):
            XCTAssertEqual(stdout.utf8.count, 256 * 1024)
            XCTAssertTrue(stdout.allSatisfy { $0 == "O" })
        case .failure(let err):
            XCTFail("Expected exit 0 success, got failure: \(err)")
        }

        let startFail = Date()
        let failRes = watcher.runProcess(executable: floodScriptURL.path, arguments: ["1"])
        let elapsedFail = Date().timeIntervalSince(startFail)
        XCTAssertLessThan(elapsedFail, 5.0, "PipeDrain took too long on non-zero >128 KiB output")
        switch failRes {
        case .success:
            XCTFail("Expected exit 1 failure")
        case .failure(let stderr):
            XCTAssertEqual(stderr.utf8.count, 256 * 1024)
            XCTAssertTrue(stderr.allSatisfy { $0 == "E" })
        }
    }

    // MARK: - Concurrent Stale-CDN Race Integration Tests

    func testStaleCdnRacePrefersFresherSemVerAndBuildAndFailsClosedOnSecurityError() async throws {
        let signingKey = Curve25519.Signing.PrivateKey()
        let pubHex = signingKey.publicKey.rawRepresentation
            .map { String(format: "%02x", $0) }
            .joined()
        let validSha = String(repeating: "c", count: 64)

        func signedManifest(version: String, build: String) throws -> (Data, Data) {
            let data = Data("""
            {
              "version": "\(version)",
              "build": "\(build)",
              "url": "https://github.com/Surfire/Vela/releases/download/v\(version)/Vela-macos-arm64.zip",
              "sha256": "\(validSha)",
              "notes": "Release \(version) (\(build))"
            }
            """.utf8)
            let sig = try Data((signingKey.signature(for: data).base64EncodedString() + "\n").utf8)
            return (data, sig)
        }

        let (staleRc2Data, staleRc2Sig) = try signedManifest(version: "0.7.0-rc.2", build: "23")
        let (olderBuildData, olderBuildSig) = try signedManifest(version: "0.7.4-rc.2", build: "41")
        let (fresherBuildData, fresherBuildSig) = try signedManifest(version: "0.7.4-rc.2", build: "42")
        let (stable074Data, stable074Sig) = try signedManifest(version: "0.7.4", build: "45")
        let badSig = Data("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==\n".utf8)

        let directFresherURL = "https://github.com/Surfire/Vela/releases/download/v0.7.4-rc.2/vela-update-macos.json"
        let releasesJSON = Data("""
        [
          {
            "draft": false,
            "prerelease": true,
            "tag_name": "v0.7.4-rc.2",
            "assets": [
              {"name": "vela-update-macos.json", "browser_download_url": "\(directFresherURL)"}
            ]
          }
        ]
        """.utf8)

        // 1. Fast (<10ms) stale CDN returning older (0.7.0-rc.2, build 23 <= installed 0.7.4-rc.1, build 40)
        //    vs slower (150ms) authoritative Direct GitHub returning (0.7.4-rc.2, build 42): fresher Direct MUST win.
        let directWinsUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "fastly.jsdelivr.net" || url.host == "cdn.jsdelivr.net" {
                    return url.path.hasSuffix(".sig") ? staleRc2Sig : staleRc2Data
                }
                if url.host == "api.github.com" {
                    try await Task.sleep(nanoseconds: 150_000_000)
                    return releasesJSON
                }
                if url.absoluteString == directFresherURL { return fresherBuildData }
                if url.absoluteString == "\(directFresherURL).sig" { return fresherBuildSig }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.7.4-rc.1",
            currentBuildOverride: "40",
            cdnFreshnessGraceSeconds: 0.45,
            staleDirectWaitSeconds: 0.8
        )
        let res1 = try await directWinsUpdater.checkForUpdates(channel: .prerelease)
        XCTAssertEqual(res1.release?.version, "0.7.4-rc.2")
        XCTAssertEqual(res1.release?.build, "42")

        // 2. Direct blocked + fast (<10ms) CDN #1 returning (0.7.4-rc.2, build 41) vs slower (150ms)
        //    sibling CDN #2 returning same SemVer higher build (0.7.4-rc.2, build 42): higher (SemVer, build) MUST win.
        let higherBuildSiblingUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "api.github.com" {
                    throw VelaUpdateError("direct unreachable")
                }
                if url.host == "fastly.jsdelivr.net" {
                    return url.path.hasSuffix(".sig") ? olderBuildSig : olderBuildData
                }
                if url.host == "cdn.jsdelivr.net" {
                    try await Task.sleep(nanoseconds: 150_000_000)
                    return url.path.hasSuffix(".sig") ? fresherBuildSig : fresherBuildData
                }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.7.4-rc.1",
            currentBuildOverride: "40",
            cdnFreshnessGraceSeconds: 0.5,
            staleDirectWaitSeconds: 0.8
        )
        let res2 = try await higherBuildSiblingUpdater.checkForUpdates(channel: .prerelease)
        XCTAssertEqual(res2.release?.version, "0.7.4-rc.2")
        XCTAssertEqual(res2.release?.build, "42")

        // 3. Direct blocked + fast (<10ms) CDN #1 returning older SemVer (0.7.0-rc.2, build 23) vs slower (150ms)
        //    sibling CDN #2 returning higher SemVer (0.7.4, build 45): higher SemVer MUST win.
        let higherSemVerSiblingUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "api.github.com" {
                    throw VelaUpdateError("direct unreachable")
                }
                if url.host == "fastly.jsdelivr.net" {
                    return url.path.hasSuffix(".sig") ? staleRc2Sig : staleRc2Data
                }
                if url.host == "cdn.jsdelivr.net" {
                    try await Task.sleep(nanoseconds: 150_000_000)
                    return url.path.hasSuffix(".sig") ? stable074Sig : stable074Data
                }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.6.9",
            currentBuildOverride: "10",
            cdnFreshnessGraceSeconds: 0.5,
            staleDirectWaitSeconds: 0.8
        )
        let res3 = try await higherSemVerSiblingUpdater.checkForUpdates(channel: .prerelease)
        XCTAssertEqual(res3.release?.version, "0.7.4")
        XCTAssertEqual(res3.release?.build, "45")

        // 4. Security error fails closed: fast (<10ms) CDN returns valid signed update while Direct
        //    returns a tampered Ed25519 signature within the freshness grace window -> MUST throw security failure!
        let failClosedUpdater = VelaUpdater(
            bundleURL: URL(fileURLWithPath: "/Applications/VelaHost.app"),
            pinnedPublicKeyHex: pubHex,
            byteFetcher: { url, _, _, _ in
                if url.host == "fastly.jsdelivr.net" || url.host == "cdn.jsdelivr.net" {
                    return url.path.hasSuffix(".sig") ? olderBuildSig : olderBuildData
                }
                if url.host == "api.github.com" {
                    try await Task.sleep(nanoseconds: 40_000_000)
                    return releasesJSON
                }
                if url.absoluteString == directFresherURL { return fresherBuildData }
                if url.absoluteString == "\(directFresherURL).sig" { return badSig }
                throw VelaUpdateError("unexpected \(url.absoluteString)")
            },
            preferCDNRaceOverride: true,
            currentVersionOverride: "0.7.4-rc.1",
            currentBuildOverride: "40",
            cdnFreshnessGraceSeconds: 0.5,
            staleDirectWaitSeconds: 0.8
        )
        do {
            _ = try await failClosedUpdater.checkForUpdates(channel: .prerelease)
            XCTFail("Expected tampered Direct Ed25519 signature to fail closed")
        } catch let err as VelaUpdateError {
            XCTAssertTrue(err.isSecurityFailure, "Expected isSecurityFailure=true, got: \(err.localizedDescription)")
        }
    }
}
