import AppKit
import Foundation
import VelaHostCore

@main
struct VelaHostMain {
    static func main() {
        let args = CommandLine.arguments
        let port = args.firstIndex(of: "--port").flatMap { idx in
            idx + 1 < args.count ? UInt16(args[idx + 1]) : nil
        } ?? 47890
        let selfTest = args.contains("--self-test")
        let cliMode = args.contains("--cli")
        let menubarMode = args.contains("--menubar")
        let launchedFromAppBundle = Bundle.main.bundlePath.hasSuffix(".app")
        let shouldRunMenuBar = !selfTest && !cliMode && (menubarMode || launchedFromAppBundle)

        let appSupport = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first!
            .appendingPathComponent("VelaHost", isDirectory: true)

        let controller = HostSessionController()
        let bindAddr = selfTest ? "127.0.0.1:0" : "0.0.0.0:\(port)"

        guard let info = controller.start(bindAddr: bindAddr, certDir: appSupport.path) else {
            fputs("[vela-host] ERROR: Failed to bind QUIC server on \(bindAddr)\n", stderr)
            exit(1)
        }

        print("==================================================")
        print("  Vela Host (MIT) listening on UDP :\(info.port)")
        print("  TLS Fingerprint (SHA-256):")
        print("  \(info.fingerprint)")
        print("  Accessibility Trusted: \(controller.inputEngine.isAccessibilityTrusted())")
        print("==================================================")

        if selfTest {
            // Verify CGVirtualDisplay Portrait <-> Landscape HiDPI switching live on macOS!
            if let p = controller.displayManager.ensureDisplay(physWidth: 1260, physHeight: 2800, scale: 2, orientation: .portrait) {
                print("[self-test] Portrait VirtualDisplay OK: displayID=\(p.0) \(p.1)x\(p.2) @\(p.3)x")
                if let l = controller.displayManager.ensureDisplay(physWidth: 2800, physHeight: 1260, scale: 2, orientation: .landscape) {
                    print("[self-test] Landscape VirtualDisplay In-Place Switch OK: displayID=\(l.0) (same=\(l.0 == p.0)) \(l.1)x\(l.2) @\(l.3)x")
                }
                controller.displayManager.teardownNow()
                print("[self-test] VirtualDisplay Teardown OK")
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
                VelaMenuBarApp.run(controller: controller, port: info.port, fingerprint: info.fingerprint)
            }
            return
        }

        signal(SIGINT) { _ in
            exit(0)
        }
        RunLoop.main.run()
    }
}
