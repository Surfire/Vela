import AppKit
import Foundation
import VelaHostCore

/// Installs a lightweight Double-`Esc` emergency kill-switch monitor strictly while at least one
/// protected scope is active (remote AI agent session `.remoteAgent` and/or local interactive/live
/// host session `.localInteractive`), and removes all monitors immediately when idle (0% overhead).
@MainActor
final class AgentEmergencyStopMonitor {
    private var globalMonitor: Any?
    private var localMonitor: Any?
    private var detector = DoubleEscDetector()
    private var activeScopes: Set<EmergencyStopScope> = []
    private var onTrigger: ((Set<EmergencyStopScope>) -> Void)?

    var isActive: Bool {
        globalMonitor != nil || localMonitor != nil
    }

    var currentScopes: Set<EmergencyStopScope> {
        activeScopes
    }

    /// Updates a specific emergency-stop scope (`.remoteAgent` or `.localInteractive`),
    /// mounting NSEvent monitors strictly on `empty -> non-empty` and unmounting on `non-empty -> empty`.
    func setScopeActive(
        _ scope: EmergencyStopScope,
        active: Bool,
        onTrigger: @escaping (Set<EmergencyStopScope>) -> Void
    ) {
        self.onTrigger = onTrigger
        if active {
            activeScopes.insert(scope)
            if !isActive {
                installMonitors()
            }
        } else {
            activeScopes.remove(scope)
            if activeScopes.isEmpty {
                removeMonitors()
                self.onTrigger = nil
            }
        }
    }

    /// Legacy convenience helper activating `.remoteAgent` scope directly.
    func start(onTrigger: @escaping () -> Void) {
        stop()
        setScopeActive(.remoteAgent, active: true) { _ in
            onTrigger()
        }
    }

    func stop() {
        activeScopes.removeAll()
        removeMonitors()
        onTrigger = nil
    }

    private func installMonitors() {
        detector.reset()

        globalMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let code = event.keyCode
            let ts = ProcessInfo.processInfo.systemUptime
            if Thread.isMainThread {
                MainActor.assumeIsolated {
                    self?.handleKeyDown(keyCode: code, timestamp: ts)
                }
            } else {
                Task { @MainActor [weak self] in
                    self?.handleKeyDown(keyCode: code, timestamp: ts)
                }
            }
        }

        localMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            let code = event.keyCode
            let ts = ProcessInfo.processInfo.systemUptime
            if Thread.isMainThread {
                MainActor.assumeIsolated {
                    self?.handleKeyDown(keyCode: code, timestamp: ts)
                }
            } else {
                Task { @MainActor [weak self] in
                    self?.handleKeyDown(keyCode: code, timestamp: ts)
                }
            }
            return event
        }
    }

    private func removeMonitors() {
        if let gm = globalMonitor {
            NSEvent.removeMonitor(gm)
            globalMonitor = nil
        }
        if let lm = localMonitor {
            NSEvent.removeMonitor(lm)
            localMonitor = nil
        }
        detector.reset()
    }

    private func handleKeyDown(keyCode: UInt16, timestamp: TimeInterval) {
        guard !activeScopes.isEmpty else { return }
        if detector.recordKeyDown(keyCode: keyCode, at: timestamp) {
            let triggeredScopes = activeScopes
            let trigger = onTrigger
            stop()
            trigger?(triggeredScopes)
        }
    }
}
