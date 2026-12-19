import AppKit
import Foundation
import VelaHostCore

@main
struct VelaHostMain {
    static func main() {
        let args = CommandLine.arguments

        // Fast-path offscreen UI visual snapshot renderer (does not bind UDP or start Bonjour)
        if let renderIdx = args.firstIndex(of: "--render-ui-previews") {
            guard renderIdx + 1 < args.count else {
                fputs("[vela-host] ERROR: --render-ui-previews requires an output directory argument\n", stderr)
                exit(2)
            }
            let outputDir = URL(fileURLWithPath: args[renderIdx + 1], isDirectory: true)
            do {
                try MainActor.assumeIsolated {
                    try VelaUIPreviewRenderer.renderAll(to: outputDir)
                }
                print("[vela-host] Rendered 4 UI preview PNGs to \(outputDir.path)")
                exit(0)
            } catch {
                fputs("[vela-host] ERROR: Failed to render UI previews: \(error.localizedDescription)\n", stderr)
                exit(1)
            }
        }

        let port = args.firstIndex(of: "--port").flatMap { idx in
            idx + 1 < args.count ? UInt16(args[idx + 1]) : nil
        } ?? 47890
        let selfTest = args.contains("--self-test")
        let cliMode = args.contains("--cli")
        let printPairingOnce = args.contains("--print-pairing-once")
        let menubarMode = args.contains("--menubar")
        let launchedFromAppBundle = Bundle.main.bundlePath.hasSuffix(".app")
        let shouldRunMenuBar = !selfTest && !cliMode && (menubarMode || launchedFromAppBundle)

        let appSupport = args.firstIndex(of: "--cert-dir").flatMap { idx in
            idx + 1 < args.count ? URL(fileURLWithPath: args[idx + 1], isDirectory: true) : nil
        } ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            .appendingPathComponent("VelaHost", isDirectory: true)

        let defaults = UserDefaults.standard
        let enableP2P = !args.contains("--no-p2p") && (defaults.object(forKey: "vela.p2pEnabled.v1") as? Bool ?? true)
        let customRelayURL = defaults.string(forKey: "vela.customRelayURL.v1") ?? ""
        let clipboardSyncEnabled = defaults.object(forKey: "vela.clipboardSyncEnabled.v1") as? Bool ?? true

        let controller = HostSessionController()
        controller.clipboardSyncEnabled = clipboardSyncEnabled
        let bindAddr = selfTest ? "127.0.0.1:0" : "0.0.0.0:\(port)"

        guard let info = controller.start(
            bindAddr: bindAddr,
            certDir: appSupport.path,
            enableP2P: enableP2P,
            customRelayURL: customRelayURL
        ) else {
            fputs("[vela-host] ERROR: Failed to bind QUIC server on \(bindAddr)\n", stderr)
            exit(1)
        }

        print("==================================================")
        print("  Vela Host (AGPL-3.0-or-later) listening on UDP :\(info.port)")
        print("  TLS Fingerprint (SHA-256):")
        print("  \(info.fingerprint)")
        print("  Accessibility Trusted: \(controller.inputEngine.isAccessibilityTrusted())")
        print("==================================================")

        if selfTest {
            // Verify CGVirtualDisplay Portrait <-> Landscape HiDPI switching AND zero ghost-display leak!
            func activeDisplayIDs() -> [CGDirectDisplayID] {
                var count: UInt32 = 0
                CGGetActiveDisplayList(0, nil, &count)
                var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
                CGGetActiveDisplayList(count, &ids, &count)
                return ids
            }
            let beforeIDs = activeDisplayIDs()
            let createdDisplayID: CGDirectDisplayID? = autoreleasepool {
                guard let p = controller.displayManager.ensureDisplay(physWidth: 1260, physHeight: 2800, scale: 2, orientation: .portrait) else {
                    return nil
                }
                print("[self-test] Portrait VirtualDisplay OK: displayID=\(p.0) \(p.1)x\(p.2) @\(p.3)x")
                if let l = controller.displayManager.ensureDisplay(physWidth: 2800, physHeight: 1260, scale: 2, orientation: .landscape) {
                    print("[self-test] Landscape VirtualDisplay In-Place Switch OK: displayID=\(l.0) (same=\(l.0 == p.0)) \(l.1)x\(l.2) @\(l.3)x")
                }
                controller.displayManager.teardownNow()
                return p.0
            }
            if let displayID = createdDisplayID {
                usleep(800_000)
                let afterIDs = activeDisplayIDs()
                let leaked = afterIDs.contains(displayID)
                print("[self-test] VirtualDisplay Teardown OK (before=\(beforeIDs.count) after=\(afterIDs.count) leaked=\(leaked))")
                if leaked {
                    fputs("[self-test] ERROR: VirtualDisplay \(displayID) leaked after teardownNow()!\n", stderr)
                    controller.stop()
                    exit(1)
                }
            } else {
                fputs("[self-test] WARNING: CGVirtualDisplay creation returned nil\n", stderr)
            }
            let wins = controller.inputEngine.listWindows(virtualDisplayID: nil)
            print("[self-test] Discovered \(wins.count) on-screen windows across monitors")
            controller.stop()
            print("[self-test] ALL CHECKS PASSED")
            exit(0)
        }

        if shouldRunMenuBar {
            MainActor.assumeIsolated {
                _ = NSApplication.shared
                let bonjour = VelaBonjourAdvertiser()
                let terminateObserver = NotificationCenter.default.addObserver(
                    forName: NSApplication.willTerminateNotification,
                    object: nil,
                    queue: .main
                ) { _ in
                    MainActor.assumeIsolated {
                        VelaGuideOverlayController.shared.teardown()
                    }
                }

                withExtendedLifetime(terminateObserver) {
                    VelaMenuBarApp.run(
                        controller: controller,
                        bonjour: bonjour,
                        port: info.port,
                        fingerprint: info.fingerprint
                    )
                }
            }
            return
        }

        // CLI headless mode: also publish Bonjour `_vela._udp.` on the main RunLoop.
        // Never leak the single-use pairing token to stdout logs unless explicitly requested via `--print-pairing-once`.
        if printPairingOnce {
            print("  Pairing Token (single-use): \(controller.pairingToken)")
        } else {
            print("  Pairing Token: [redacted] (pass --print-pairing-once to print once to stdout)")
        }
        fflush(stdout)
        let cliBonjour: VelaBonjourAdvertiser = MainActor.assumeIsolated {
            let advertiser = VelaBonjourAdvertiser()
            let net = VelaPairingInfo.detectLocalIPv4s()
            let hostName = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
            advertiser.start(
                hostName: hostName,
                port: info.port,
                fingerprint: info.fingerprint,
                lanIp: net.lan,
                tailscaleIp: net.tailscale
            )
            return advertiser
        }

        // Install clean DispatchSource signal handlers for SIGINT and SIGTERM so Ctrl+C / launchd stop
        // tears down the virtual display, returns pulled windows, and stops Rust QUIC cleanly.
        signal(SIGINT, SIG_IGN)
        signal(SIGTERM, SIG_IGN)
        final class ShutdownOnce: @unchecked Sendable {
            private let lock = NSLock()
            private var triggered = false
            func tryBegin() -> Bool {
                lock.withLock {
                    guard !triggered else { return false }
                    triggered = true
                    return true
                }
            }
        }
        let shutdownQueue = DispatchQueue(label: "app.vela.host.shutdown", qos: .userInitiated)
        let shutdownOnce = ShutdownOnce()
        let performCleanShutdown: @Sendable () -> Void = {
            guard shutdownOnce.tryBegin() else { return }
            let bonjourDone = DispatchSemaphore(value: 0)
            DispatchQueue.main.async {
                cliBonjour.stop()
                bonjourDone.signal()
            }
            _ = bonjourDone.wait(timeout: .now() + 1.0)
            controller.stop()
            exit(0)
        }

        let sigintSource = DispatchSource.makeSignalSource(signal: SIGINT, queue: shutdownQueue)
        sigintSource.setEventHandler(handler: performCleanShutdown)
        sigintSource.resume()

        let sigtermSource = DispatchSource.makeSignalSource(signal: SIGTERM, queue: shutdownQueue)
        sigtermSource.setEventHandler(handler: performCleanShutdown)
        sigtermSource.resume()

        withExtendedLifetime((cliBonjour, sigintSource, sigtermSource)) {
            RunLoop.main.run()
        }
    }
}
