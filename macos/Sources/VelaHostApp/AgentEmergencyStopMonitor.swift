import AppKit
import Foundation
import VelaHostCore

/// Installs a lightweight Double-`Esc` emergency kill-switch monitor strictly while an AI agent
/// (`form_factor == "agent"`) is connected, and removes all monitors immediately upon disconnect.
@MainActor
final class AgentEmergencyStopMonitor {
    private var globalMonitor: Any?
    private var localMonitor: Any?
    private var detector = DoubleEscDetector()
    private var onTrigger: (() -> Void)?

    var isActive: Bool {
        globalMonitor != nil || localMonitor != nil
    }

    func start(onTrigger: @escaping () -> Void) {
        stop()
        self.onTrigger = onTrigger
        self.detector.reset()

        globalMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let code = event.keyCode
            let ts = ProcessInfo.processInfo.systemUptime
            Task { @MainActor [weak self] in
                self?.handleKeyDown(keyCode: code, timestamp: ts)
            }
        }

        localMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let code = event.keyCode
            let ts = ProcessInfo.processInfo.systemUptime
            Task { @MainActor [weak self] in
                self?.handleKeyDown(keyCode: code, timestamp: ts)
            }
            return event
        }
    }

    func stop() {
        if let gm = globalMonitor {
            NSEvent.removeMonitor(gm)
            globalMonitor = nil
        }
        if let lm = localMonitor {
            NSEvent.removeMonitor(lm)
            localMonitor = nil
        }
        detector.reset()
        onTrigger = nil
    }

    private func handleKeyDown(keyCode: UInt16, timestamp: TimeInterval) {
        if detector.recordKeyDown(keyCode: keyCode, at: timestamp) {
            let trigger = onTrigger
            stop()
            trigger?()
        }
    }
}
