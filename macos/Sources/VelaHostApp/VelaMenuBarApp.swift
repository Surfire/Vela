import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import SwiftUI
import VelaHostCore

@MainActor
final class VelaMenuBarViewModel: ObservableObject {
    @Published var connectedClient: String?
    @Published var lanIp: String = ""
    @Published var tailscaleIp: String = ""
    @Published var hasScreenRecording: Bool = false
    @Published var hasAccessibility: Bool = false
    @Published var hasScreenSharing: Bool = false
    @Published var qrImage: NSImage?
    @Published var feedbackText: String?

    let hostName: String
    let port: UInt16
    let fingerprint: String

    private let controller: HostSessionController
    private var lastQRPayload: String = ""
    private var feedbackTask: Task<Void, Never>?

    init(controller: HostSessionController, port: UInt16, fingerprint: String) {
        self.controller = controller
        self.hostName = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        self.port = port
        self.fingerprint = fingerprint
        refreshStatus()

        controller.onStatusChange = { [weak self] client in
            Task { @MainActor [weak self] in
                self?.connectedClient = client
            }
        }
    }

    var pairingInfo: VelaPairingInfo {
        VelaPairingInfo(
            hostName: hostName,
            lanIp: lanIp,
            tailscaleIp: tailscaleIp,
            port: port,
            fingerprint: fingerprint
        )
    }

    var statusLabel: String {
        if let client = connectedClient, !client.isEmpty {
            return "已连接 · \(client)"
        }
        return "监听 UDP :\(port)"
    }

    func refreshStatus() {
        let detected = VelaPairingInfo.detectLocalIPv4s()
        lanIp = detected.lan
        tailscaleIp = detected.tailscale
        hasScreenRecording = CGPreflightScreenCaptureAccess()
        hasAccessibility = AXIsProcessTrusted()
        Task.detached(priority: .utility) { [weak self] in
            let available = HostSessionController.isScreenSharingAvailable()
            await MainActor.run { [weak self] in
                self?.hasScreenSharing = available
            }
        }

        let payload = pairingInfo.toQRJSONString()
        if payload != lastQRPayload || qrImage == nil {
            lastQRPayload = payload
            qrImage = VelaPairingInfo.makeQRImage(from: payload, scale: 8)
        }
    }

    func copyPairingJSON() {
        copyToPasteboard(pairingInfo.toQRJSONString(), feedback: "已复制配对码")
    }

    func copyFingerprint() {
        copyToPasteboard(fingerprint, feedback: "已复制指纹")
    }

    func openScreenRecordingSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture") {
            NSWorkspace.shared.open(url)
        }
    }

    func openAccessibilitySettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
            NSWorkspace.shared.open(url)
        }
    }

    func openScreenSharingSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Sharing-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }

    func returnAllWindows() {
        controller.inputEngine.returnAllPulledWindows()
        showFeedback("已归位所有拉入窗口")
    }

    func teardownVirtualDisplay() {
        controller.teardownVirtualDisplayNow()
        showFeedback("已回收虚拟副屏")
    }

    func quitApp() {
        controller.stop()
        NSApplication.shared.terminate(nil)
    }

    private func copyToPasteboard(_ text: String, feedback: String) {
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
        showFeedback(feedback)
    }

    private func showFeedback(_ message: String) {
        feedbackTask?.cancel()
        feedbackText = message
        feedbackTask = Task { [weak self] in
            try? await Task.sleep(for: .seconds(2))
            guard !Task.isCancelled else { return }
            self?.feedbackText = nil
        }
    }
}

private struct VelaMenuBarPopoverView: View {
    @ObservedObject var model: VelaMenuBarViewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            // Header
            HStack(spacing: 7) {
                Image(nsImage: VelaMenuBarIcon.templateImage())
                    .renderingMode(.template)
                    .resizable()
                    .frame(width: 16, height: 16)
                    .foregroundStyle(.primary)
                Text("Vela Host")
                    .font(.system(size: 15, weight: .semibold))
                Spacer(minLength: 4)
                HStack(spacing: 5) {
                    Circle()
                        .fill(model.connectedClient != nil ? Color.green : Color.blue)
                        .frame(width: 7, height: 7)
                    Text(model.statusLabel)
                        .font(.system(size: 11, weight: .medium, design: .monospaced))
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(Color.primary.opacity(0.08))
                .clipShape(Capsule())
            }

            // QR Pairing Card
            VStack(spacing: 8) {
                if let qr = model.qrImage {
                    Image(nsImage: qr)
                        .interpolation(.none)
                        .resizable()
                        .scaledToFit()
                        .frame(width: 132, height: 132)
                        .padding(8)
                        .background(Color.white)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                } else {
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(Color.secondary.opacity(0.15))
                        .frame(width: 148, height: 148)
                        .overlay(Text("二维码不可用").font(.caption).foregroundStyle(.secondary))
                }

                VStack(alignment: .leading, spacing: 2) {
                    HStack {
                        Text("LAN")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.secondary)
                            .frame(width: 28, alignment: .leading)
                        Text(model.lanIp.isEmpty ? "未检测到" : model.lanIp)
                            .font(.system(size: 11, design: .monospaced))
                            .lineLimit(1)
                        Spacer()
                    }
                    HStack {
                        Text("TS")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.secondary)
                            .frame(width: 28, alignment: .leading)
                        Text(model.tailscaleIp.isEmpty ? "未检测到" : model.tailscaleIp)
                            .font(.system(size: 11, design: .monospaced))
                            .lineLimit(1)
                        Spacer()
                    }
                }

                HStack(spacing: 8) {
                    Button("复制配对码") {
                        model.copyPairingJSON()
                    }
                    .controlSize(.small)
                    .frame(maxWidth: .infinity)

                    Button("复制指纹") {
                        model.copyFingerprint()
                    }
                    .controlSize(.small)
                    .frame(maxWidth: .infinity)
                }

                if let feedback = model.feedbackText {
                    Text(feedback)
                        .font(.system(size: 10, weight: .medium))
                        .foregroundStyle(.secondary)
                        .transition(.opacity)
                }
            }
            .padding(10)
            .background(Color.primary.opacity(0.05))
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))

            // TCC Permission Card
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text("系统权限")
                        .font(.system(size: 12, weight: .semibold))
                    Spacer()
                    Button("刷新状态") {
                        model.refreshStatus()
                    }
                    .buttonStyle(.link)
                    .font(.system(size: 11))
                }

                permissionRow(
                    title: "屏幕录制",
                    granted: model.hasScreenRecording,
                    action: model.openScreenRecordingSettings
                )
                permissionRow(
                    title: "辅助功能",
                    granted: model.hasAccessibility,
                    action: model.openAccessibilitySettings
                )
                permissionRow(
                    title: "屏幕共享（远程解锁）",
                    granted: model.hasScreenSharing,
                    action: model.openScreenSharingSettings
                )
            }
            .padding(10)
            .background(Color.primary.opacity(0.05))
            .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))

            // Quick Controls
            VStack(spacing: 6) {
                Button {
                    model.returnAllWindows()
                } label: {
                    Text("归位所有已拉入窗口")
                        .frame(maxWidth: .infinity)
                }
                .controlSize(.small)

                Button {
                    model.teardownVirtualDisplay()
                } label: {
                    Text("立即回收虚拟副屏")
                        .frame(maxWidth: .infinity)
                }
                .controlSize(.small)

                Divider()
                    .padding(.vertical, 2)

                Button(role: .destructive) {
                    model.quitApp()
                } label: {
                    Text("退出 Vela Host")
                        .frame(maxWidth: .infinity)
                }
                .controlSize(.small)

                Text("用爱和 Gemini 打造")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(.tertiary)
                    .frame(maxWidth: .infinity, alignment: .center)
                    .padding(.top, 2)
            }
        }
        .padding(12)
        .frame(width: 320, height: 520, alignment: .top)
    }

    @ViewBuilder
    private func permissionRow(title: String, granted: Bool, action: @escaping () -> Void) -> some View {
        HStack(spacing: 6) {
            Text(title)
                .font(.system(size: 12))
            Spacer()
            Text(granted ? "已授权" : "未授权")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(granted ? Color.green : Color.orange)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background((granted ? Color.green : Color.orange).opacity(0.14))
                .clipShape(Capsule())
            Button("前往设置", action: action)
                .controlSize(.mini)
        }
    }
}

@MainActor
final class VelaMenuBarAppDelegate: NSObject, NSApplicationDelegate {
    private let controller: HostSessionController
    private let model: VelaMenuBarViewModel
    private var statusItem: NSStatusItem?
    private let popover = NSPopover()

    init(controller: HostSessionController, port: UInt16, fingerprint: String) {
        self.controller = controller
        self.model = VelaMenuBarViewModel(controller: controller, port: port, fingerprint: fingerprint)
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let button = item.button {
            let icon = VelaMenuBarIcon.templateImage()
            button.image = icon
            button.imagePosition = .imageOnly
            button.toolTip = "Vela Host"
            button.target = self
            button.action = #selector(togglePopover(_:))
        }
        statusItem = item

        popover.contentSize = NSSize(width: 320, height: 520)
        popover.behavior = .transient
        popover.animates = true
        popover.contentViewController = NSHostingController(rootView: VelaMenuBarPopoverView(model: model))
    }

    func applicationWillTerminate(_ notification: Notification) {
        controller.stop()
    }

    @objc private func togglePopover(_ sender: Any?) {
        guard let button = statusItem?.button else { return }
        if popover.isShown {
            popover.performClose(sender)
        } else {
            model.refreshStatus()
            popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
            NSApplication.shared.activate()
        }
    }
}

@MainActor
enum VelaMenuBarIcon {
    /// Crisp 18pt macOS menu bar template icon matching `docs/brand/vela-menubar-template.svg`.
    static func templateImage() -> NSImage {
        let img = NSImage(size: NSSize(width: 18, height: 18), flipped: true) { _ in
            NSColor.black.setFill()

            let sail = NSBezierPath()
            sail.move(to: NSPoint(x: 6.81, y: 1.30))
            sail.line(to: NSPoint(x: 11.56, y: 5.40))
            sail.line(to: NSPoint(x: 14.59, y: 9.64))
            sail.line(to: NSPoint(x: 12.17, y: 12.81))
            sail.line(to: NSPoint(x: 8.39, y: 11.97))
            sail.line(to: NSPoint(x: 4.81, y: 11.64))
            sail.line(to: NSPoint(x: 6.44, y: 5.91))
            sail.close()
            sail.fill()

            let hull = NSBezierPath()
            hull.move(to: NSPoint(x: 2.25, y: 13.88))
            hull.line(to: NSPoint(x: 9.47, y: 14.11))
            hull.line(to: NSPoint(x: 15.75, y: 13.13))
            hull.line(to: NSPoint(x: 13.47, y: 15.41))
            hull.line(to: NSPoint(x: 10.54, y: 16.11))
            hull.line(to: NSPoint(x: 5.13, y: 16.30))
            hull.close()
            hull.fill()

            return true
        }
        img.isTemplate = true
        img.accessibilityDescription = "Vela Host"
        return img
    }
}

@MainActor
enum VelaMenuBarApp {
    static func run(controller: HostSessionController, port: UInt16, fingerprint: String) {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let delegate = VelaMenuBarAppDelegate(controller: controller, port: port, fingerprint: fingerprint)
        app.delegate = delegate
        withExtendedLifetime(delegate) {
            app.run()
        }
    }
}
