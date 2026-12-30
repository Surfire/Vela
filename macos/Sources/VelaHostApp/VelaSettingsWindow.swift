import AppKit
import SwiftUI
import VelaHostCore

// MARK: - Settings Tab Definition

enum VelaSettingsTab: String, CaseIterable, Identifiable {
    case general
    case network
    case about

    var id: String { rawValue }

    var title: String {
        switch self {
        case .general: return "通用"
        case .network: return "网络与配对"
        case .about: return "关于 Vela"
        }
    }

    var subtitle: String {
        switch self {
        case .general: return "启动、窗口与更新"
        case .network: return "mDNS、异地与配对"
        case .about: return "版本与开源许可"
        }
    }

    var icon: String {
        switch self {
        case .general: return "slider.horizontal.3"
        case .network: return "antenna.radiowaves.left.and.right"
        case .about: return "sparkles"
        }
    }
}

// MARK: - Singleton Window Controller

@MainActor
final class VelaSettingsWindowController: NSObject, NSWindowDelegate {
    static let shared = VelaSettingsWindowController()

    private var window: NSWindow?
    private var selectedTabBinding: VelaSettingsNavigationState?

    private override init() {
        super.init()
    }

    func show(tab: VelaSettingsTab, model: VelaMenuBarViewModel) {
        if let window, let nav = selectedTabBinding {
            nav.selectedTab = tab
            window.makeKeyAndOrderFront(nil)
            NSApplication.shared.activate()
            return
        }

        let nav = VelaSettingsNavigationState(selectedTab: tab)
        self.selectedTabBinding = nav

        let rootView = VelaSettingsRootView(model: model, navigation: nav)
        let hosting = NSHostingController(rootView: rootView)

        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 660, height: 516),
            styleMask: [.titled, .closable, .miniaturizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        win.title = "Vela 设置"
        win.titleVisibility = .hidden
        win.titlebarAppearsTransparent = true
        win.isMovableByWindowBackground = true
        win.backgroundColor = VelaTheme.canvasNSColor
        win.contentViewController = hosting
        win.setContentSize(NSSize(width: 660, height: 516))
        win.minSize = NSSize(width: 660, height: 516)
        win.maxSize = NSSize(width: 660, height: 516)
        win.isReleasedWhenClosed = false
        win.delegate = self
        win.center()
        win.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate()

        self.window = win
    }

    func windowWillClose(_ notification: Notification) {
        // Keep controller lightweight; recreate cleanly if reopened.
        window = nil
        selectedTabBinding = nil
    }
}

@MainActor
final class VelaSettingsNavigationState: ObservableObject {
    @Published var selectedTab: VelaSettingsTab

    init(selectedTab: VelaSettingsTab = .general) {
        self.selectedTab = selectedTab
    }
}

// MARK: - Settings Root View (660x516 Warm Sidebar + Warm Canvas)

struct VelaSettingsRootView: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaMenuBarViewModel
    @ObservedObject var navigation: VelaSettingsNavigationState
    var embedInScrollView: Bool = true

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        HStack(spacing: 0) {
            sidebar
            Rectangle()
                .fill(palette.hairline)
                .frame(width: 1)
            detailCanvas
        }
        .frame(width: 660, height: 516)
        .background(palette.canvasBg)
        .animation(VelaTheme.springSmooth, value: navigation.selectedTab)
        .animation(VelaTheme.springSmooth, value: model.connectedClient)
    }

    // MARK: - Sidebar

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 14) {
            // Brand lockup (leaves clear top space for macOS traffic lights)
            HStack(spacing: 9) {
                VelaEmblemView(size: 28)
                    .shadow(color: Color.black.opacity(colorScheme == .dark ? 0.30 : 0.10), radius: 4, y: 2)
                VStack(alignment: .leading, spacing: 1) {
                    Text("Vela")
                        .font(.system(size: 14.5, weight: .bold))
                        .foregroundStyle(palette.inkPrimary)
                    Text("v\(model.appVersion) (\(model.appBuild))")
                        .font(.system(size: 10, weight: .medium, design: .monospaced))
                        .foregroundStyle(palette.inkTertiary)
                        .lineLimit(1)
                        .help("Vela v\(model.appVersion) (build \(model.appBuild))")
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 36)

            VStack(spacing: 4) {
                ForEach(VelaSettingsTab.allCases) { tab in
                    sidebarItem(tab)
                }
            }
            .padding(.horizontal, 10)

            Spacer(minLength: 0)

            // Subtle live host status pill at sidebar bottom
            HStack(spacing: 6) {
                Circle()
                    .fill(model.connectedClient != nil ? palette.green : palette.accent)
                    .frame(width: 6.5, height: 6.5)
                Text(model.connectedClient != nil ? "客户端已连接" : "UDP :\(String(model.port))")
                    .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(palette.inkSecondary)
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(palette.wellBorder, lineWidth: 1)
            )
            .padding(.horizontal, 12)
            .padding(.bottom, 14)
        }
        .frame(width: 194)
        .frame(maxHeight: .infinity)
        .background(palette.sidebarBg)
    }

    private func sidebarItem(_ tab: VelaSettingsTab) -> some View {
        let isSelected = navigation.selectedTab == tab
        let hasUpdateDot = (tab == .about || tab == .general) && model.updateStore.hasAvailableUpdate

        return Button {
            withAnimation(VelaTheme.springSmooth) {
                navigation.selectedTab = tab
            }
        } label: {
            HStack(spacing: 9) {
                RoundedRectangle(cornerRadius: 2, style: .continuous)
                    .fill(isSelected ? palette.navActiveIndicator : Color.clear)
                    .frame(width: 3, height: 18)

                Image(systemName: tab.icon)
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(isSelected ? palette.navActiveTitle : palette.inkSecondary)
                    .frame(width: 16)

                VStack(alignment: .leading, spacing: 1) {
                    Text(tab.title)
                        .font(.system(size: 12.5, weight: isSelected ? .semibold : .medium))
                        .foregroundStyle(isSelected ? palette.navActiveTitle : palette.inkPrimary)
                        .lineLimit(1)
                    Text(tab.subtitle)
                        .font(.system(size: 10))
                        .foregroundStyle(isSelected ? palette.navActiveSubtitle : palette.inkTertiary)
                        .lineLimit(1)
                }

                Spacer(minLength: 4)

                if hasUpdateDot {
                    Circle()
                        .fill(palette.amber)
                        .frame(width: 6, height: 6)
                }
            }
            .padding(.vertical, 7)
            .padding(.leading, 4)
            .padding(.trailing, 10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: VelaTheme.cornerMD, style: .continuous)
                    .fill(isSelected ? palette.navActiveBg : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    // MARK: - Detail Canvas

    @ViewBuilder
    private var detailCanvas: some View {
        switch navigation.selectedTab {
        case .general:
            scrollableCanvas {
                VelaGeneralSettingsTab(model: model, updateStore: model.updateStore)
            }

        case .network:
            scrollableCanvas {
                VelaNetworkSettingsTab(model: model)
            }

        case .about:
            VelaAboutSettingsTab(model: model, updateStore: model.updateStore)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(palette.canvasBg)
        }
    }

    @ViewBuilder
    private func scrollableCanvas<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        if embedInScrollView {
            ScrollView {
                content()
                    .padding(.horizontal, 24)
                    .padding(.top, 26)
                    .padding(.bottom, 22)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(palette.canvasBg)
        } else {
            VStack(alignment: .leading, spacing: 0) {
                content()
                    .padding(.horizontal, 24)
                    .padding(.top, 20)
                    .padding(.bottom, 18)
                Spacer(minLength: 0)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .background(palette.canvasBg)
        }
    }
}

// MARK: - Tab 1: 通用 (General)

private struct VelaGeneralSettingsTab: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaMenuBarViewModel
    @ObservedObject var updateStore: VelaUpdateStore
    @State private var showTechnicalDetails = false

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VelaSectionHeader(
                kicker: "General",
                title: "通用",
                description: "设置开机启动、窗口归位、剪贴板和更新。"
            )

            // Startup & Window Behavior Card
            VelaEditorialCard(title: "启动与窗口行为", icon: "macwindow", padding: 12) {
                VStack(spacing: 10) {
                    HStack(alignment: .center, spacing: 12) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("登录时自动启动 Vela")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text(
                                model.isRunningFromAppBundle
                                    ? "开机后静默常驻菜单栏，随时可连。"
                                    : "仅在 .app 安装包中支持开机自启。"
                            )
                            .font(.system(size: 11))
                            .foregroundStyle(palette.inkSecondary)
                            .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 8)
                        VelaSwitch(
                            isOn: Binding(
                                get: { model.launchAtLogin },
                                set: { model.setLaunchAtLogin($0) }
                            ),
                            disabled: !model.isRunningFromAppBundle
                        )
                    }

                    VelaHairline()

                    HStack(alignment: .center, spacing: 12) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("断开连接后自动归位窗口")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text("主动断开立即归位；意外断网后等 15 秒再归位。")
                                .font(.system(size: 11))
                                .foregroundStyle(palette.inkSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 8)
                        VelaSwitch(isOn: $model.autoReturnPulledWindows)
                    }

                    VelaHairline()

                    HStack(alignment: .center, spacing: 12) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("双向剪贴板同步")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text("仅在连接期间同步文本和图片，不写入剪贴板历史。")
                                .font(.system(size: 11))
                                .foregroundStyle(palette.inkSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 8)
                        VelaSwitch(isOn: $model.clipboardSyncEnabled)
                    }
                }
            }

            // Software Update Card
            VelaEditorialCard(
                title: "软件更新",
                icon: "arrow.triangle.2.circlepath",
                padding: 12,
                trailing: {
                    if updateStore.isPendingIdleInstall {
                        VelaStatusPill(text: "空闲后自动更新", tone: .amber, icon: "clock.arrow.circlepath")
                    } else if let release = updateStore.availableRelease {
                        VelaStatusPill(text: "新版本 v\(release.version)", tone: .amber, icon: "sparkles")
                    } else if updateStore.hasChecked && updateStore.errorMessage == nil {
                        VelaStatusPill(text: "已是最新", tone: .green, icon: "checkmark")
                    }
                }
            ) {
                VStack(alignment: .leading, spacing: 10) {
                    VStack(alignment: .leading, spacing: 7) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("更新渠道")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text("每 24 小时后台自动检查更新。")
                                .font(.system(size: 11))
                                .foregroundStyle(palette.inkSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        VelaSegmentedPicker(
                            options: VelaUpdateChannel.allCases,
                            selection: $updateStore.channel,
                            label: \.displayName
                        )
                    }

                    VelaHairline()

                    HStack(alignment: .center, spacing: 12) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(updateStore.isAdHocBuild ? "手动更新" : "空闲时自动更新")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text(updateStore.isAdHocBuild
                                ? "此版本需手动下载。更新后若无法看屏或控制，请从菜单栏打开 Vela，重新授权屏幕录制和辅助功能。"
                                : "无远程连接且本机空闲 1 分钟后，自动安装支持原位更新的版本。"
                            )
                                .font(.system(size: 11))
                                .foregroundStyle(palette.inkSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 8)
                        if !updateStore.isAdHocBuild {
                            VelaSwitch(isOn: $updateStore.autoInstallEnabled)
                        }
                    }

                    VelaHairline()

                    HStack(spacing: 10) {
                        Button {
                            updateStore.checkForUpdates(userInitiated: true)
                        } label: {
                            HStack(spacing: 5) {
                                if updateStore.isChecking {
                                    ProgressView().controlSize(.mini)
                                } else {
                                    Image(systemName: "arrow.clockwise")
                                        .font(.system(size: 10.5, weight: .semibold))
                                }
                                Text(updateStore.isChecking ? "检查中…" : "检查更新")
                                    .font(.system(size: 11.5, weight: .semibold))
                            }
                            .foregroundStyle(palette.primaryCtaInk)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        }
                        .buttonStyle(.plain)
                        .disabled(updateStore.isChecking || updateStore.isInstalling)

                        if let release = updateStore.availableRelease {
                            Button {
                                updateStore.installOrOpenDownload()
                            } label: {
                                HStack(spacing: 5) {
                                    Image(systemName: updateStore.installableInPlace ? "arrow.down.circle.fill" : "safari")
                                        .font(.system(size: 11))
                                    Text(
                                        updateStore.installableInPlace
                                            ? "安装 v\(release.version) 并重启"
                                            : "下载 v\(release.version)"
                                    )
                                    .font(.system(size: 11.5, weight: .semibold))
                                }
                                .foregroundStyle(palette.accent)
                                .padding(.horizontal, 11)
                                .padding(.vertical, 6)
                                .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            }
                            .buttonStyle(.plain)
                            .disabled(updateStore.isInstalling)
                        }

                        Spacer(minLength: 4)

                        if let error = updateStore.errorMessage {
                            Text(error)
                                .font(.system(size: 10.5))
                                .foregroundStyle(palette.red)
                                .lineLimit(2)
                        } else if let status = updateStore.statusMessage {
                            Text(status)
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(palette.inkSecondary)
                                .lineLimit(1)
                        }
                    }
                }
            }

            // Collapsible technical details (ServiceManagement / TransientType / local signing)
            VelaEditorialCard(padding: 11) {
                VStack(alignment: .leading, spacing: 8) {
                    Button {
                        withAnimation(VelaTheme.springSmooth) {
                            showTechnicalDetails.toggle()
                        }
                    } label: {
                        HStack(spacing: 7) {
                            Image(systemName: "wrench.and.screwdriver")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                            Text("技术细节")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Spacer(minLength: 4)
                            Text(showTechnicalDetails ? "收起" : "启动服务、剪贴板隔离与签名")
                                .font(.system(size: 10.5))
                                .foregroundStyle(palette.inkTertiary)
                            Image(systemName: showTechnicalDetails ? "chevron.up" : "chevron.down")
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    if showTechnicalDetails {
                        VelaHairline()
                        VStack(alignment: .leading, spacing: 6) {
                            technicalDetailRow(
                                label: "开机自启",
                                detail: "使用 macOS ServiceManagement (SMAppService) 注册登录项。"
                            )
                            technicalDetailRow(
                                label: "剪贴板隔离",
                                detail: "写入剪贴板时附带 org.nspasteboard.TransientType 标记，避免污染第三方剪贴板历史管理器。"
                            )
                            if updateStore.isAdHocBuild {
                                technicalDetailRow(
                                    label: "签名与更新",
                                    detail: "当前使用临时签名。可运行 scripts/setup-local-signing.sh 绑定本机证书，后续可原位更新。首次更换签名可能需要重新授权。"
                                )
                            } else if updateStore.isLocalSignerBuild {
                                technicalDetailRow(
                                    label: "签名与更新",
                                    detail: "已绑定本机签名证书（\(VelaUpdater.localSignerCommonName)），原位更新会用同一证书重新签名。"
                                )
                            } else {
                                technicalDetailRow(
                                    label: "签名与更新",
                                    detail: "当前使用发布签名。原位更新时会验证新版本的签名身份。"
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    private func technicalDetailRow(label: String, detail: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Text(label)
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(palette.inkSecondary)
                .frame(width: 64, alignment: .leading)
            Text(detail)
                .font(.system(size: 10.5))
                .foregroundStyle(palette.inkTertiary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

// MARK: - Tab 2: 网络与配对 (Network & Pairing)

private struct VelaNetworkSettingsTab: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaMenuBarViewModel
    @State private var showTailscaleGuide = false
    @State private var showP2PAdvanced = false
    @State private var showRevokeConfirm = false

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            VelaSectionHeader(
                kicker: "Network & Pairing",
                title: "网络与配对",
                description: "局域网通过 Bonjour mDNS 自动发现，异地网络优先 Tailscale 或公网 P2P 直连。"
            )

            // Discovery & Endpoints Card
            VelaEditorialCard(
                title: "主机与网络发现",
                icon: "network",
                trailing: {
                    VelaStatusPill(
                        text: model.isBonjourPublished ? "mDNS 已广播" : "mDNS 待就绪",
                        tone: model.isBonjourPublished ? .green : .neutral,
                        showDot: true
                    )
                }
            ) {
                VStack(spacing: 8) {
                    infoRow(label: "主机名称", value: model.hostName)
                    VelaHairline()
                    infoRow(label: "Bonjour 服务", value: "\(VelaBonjourAdvertiser.serviceType) · UDP :\(model.port)")
                    VelaHairline()
                    infoRow(
                        label: "局域网 IP",
                        value: model.lanIp.isEmpty ? "未检测到物理局域网" : model.lanIp,
                        badge: model.lanIp.isEmpty ? nil : ("局域网", .green)
                    )
                    VelaHairline()
                    infoRow(
                        label: "Tailscale IP",
                        value: model.tailscaleIp.isEmpty
                            ? "未检测到"
                            : (model.magicDNSSuffix.map { "\(model.tailscaleIp) · \($0)" } ?? model.tailscaleIp),
                        badge: model.tailscaleIp.isEmpty ? ("仅限局域网", .neutral) : ("异地就绪", .accent)
                    )
                    if !model.p2pEndpointId.isEmpty {
                        VelaHairline()
                        infoRow(
                            label: "P2P 节点",
                            value: model.p2pEndpointId,
                            badge: ("P2P 就绪", .accent)
                        )
                    }
                }
            }

            // Progressive-disclosure P2P & Custom Relay Advanced Card (collapsed by default)
            VelaEditorialCard(padding: 12) {
                VStack(alignment: .leading, spacing: 9) {
                    Button {
                        withAnimation(VelaTheme.springSmooth) {
                            showP2PAdvanced.toggle()
                        }
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: "point.3.connected.trianglepath.dotted")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(palette.accent)
                            Text("网络与 P2P 打洞（高级）")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Spacer(minLength: 4)
                            VelaStatusPill(
                                text: model.p2pEnabled ? "已开启" : "已关闭",
                                tone: model.p2pEnabled ? .green : .neutral,
                                showDot: model.p2pEnabled
                            )
                            Image(systemName: showP2PAdvanced ? "chevron.up" : "chevron.down")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(palette.inkTertiary)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    if showP2PAdvanced {
                        VelaHairline()

                        HStack(alignment: .center, spacing: 12) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("启用公网 P2P 打洞（默认开启，不与 Tailscale 冲突）")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(palette.inkPrimary)
                                Text("在局域网和 Tailscale 不可达时自动尝试端到端 NAT 穿透；修改后下次重启生效。")
                                    .font(.system(size: 10.5))
                                    .foregroundStyle(palette.inkSecondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            Spacer(minLength: 8)
                            VelaSwitch(isOn: $model.p2pEnabled)
                        }

                        VelaHairline()

                        VStack(alignment: .leading, spacing: 5) {
                            Text("自定义 Relay 中继地址")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            TextField("留空使用默认全球 Relay 中继节点", text: $model.customRelayURL)
                                .textFieldStyle(.plain)
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(palette.inkPrimary)
                                .padding(.horizontal, 9)
                                .padding(.vertical, 6.5)
                                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                                        .strokeBorder(palette.wellBorder, lineWidth: 1)
                                )
                                .disabled(!model.p2pEnabled)
                                .opacity(model.p2pEnabled ? 1.0 : 0.55)
                            Text("可选：填写自建中继 HTTPS URL（留空则使用默认全球 Relay）。")
                                .font(.system(size: 10))
                                .foregroundStyle(palette.inkTertiary)
                        }
                    }
                }
            }

            // Collapsible 3-step Tailscale guide ONLY when Tailscale is not detected (zero nag when detected)
            if model.tailscaleIp.isEmpty {
                VelaEditorialCard(padding: 12) {
                    VStack(alignment: .leading, spacing: 8) {
                        Button {
                            withAnimation(VelaTheme.springSmooth) {
                                showTailscaleGuide.toggle()
                            }
                        } label: {
                            HStack(spacing: 8) {
                                Image(systemName: "globe.asia.australia.fill")
                                    .font(.system(size: 12))
                                    .foregroundStyle(palette.accent)
                                Text("需要外出或跨网访问 Mac？查看 Tailscale 异地直连指南")
                                    .font(.system(size: 11.5, weight: .semibold))
                                    .foregroundStyle(palette.inkPrimary)
                                Spacer(minLength: 4)
                                Image(systemName: showTailscaleGuide ? "chevron.up" : "chevron.down")
                                    .font(.system(size: 10.5, weight: .semibold))
                                    .foregroundStyle(palette.inkTertiary)
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)

                        if showTailscaleGuide {
                            VelaHairline()
                            VStack(alignment: .leading, spacing: 6) {
                                guideStep("1", "在 Mac 与 Android 端安装 Tailscale 并登录同一账号。")
                                guideStep("2", "开启 Tailscale 后点击刷新，Vela 将自动识别 100.64.x.x 地址并写入配对码。")
                                guideStep("3", "外出时 Android 端将优先尝试直连，无感切换至加密 UDP 隧道。")
                            }
                            .padding(.top, 2)
                        }
                    }
                }
            }

            // QR & TLS Fingerprint Card
            pairingSecurityCard
                .alert("确认撤销全部已授权设备？", isPresented: $showRevokeConfirm) {
                    Button("取消", role: .cancel) {}
                    Button("立即撤销并刷新配对码", role: .destructive) {
                        model.revokeAllAuthorizedPeers()
                    }
                } message: {
                    Text("将立即断开当前连接、清空全部 \(model.authorizedPeerCount) 台已配对设备凭证，并生成新的配对二维码。之后您的设备需重新扫码配对。")
                }
        }
    }

    @ViewBuilder
    private var pairingSecurityCard: some View {
        let isShielded = model.authorizedPeerCount > 0 && !model.isSettingsQRRevealed
        VelaEditorialCard(
            title: "mTLS 1.3 一次性证书配对",
            icon: "qrcode",
            trailing: {
                VelaStatusPill(
                    text: "已授权 \(model.authorizedPeerCount) 台",
                    tone: model.authorizedPeerCount > 0 ? .green : .neutral
                )
            }
        ) {
            HStack(alignment: .top, spacing: 14) {
                if let qr = model.qrImage {
                    qrShieldPreview(qr: qr, isShielded: isShielded)
                }
                pairingSecurityDetails
            }
        }
    }

    private func qrShieldPreview(qr: NSImage, isShielded: Bool) -> some View {
        ZStack {
            Image(nsImage: qr)
                .interpolation(.none)
                .resizable()
                .scaledToFit()
                .frame(width: 112, height: 112)
                .padding(7)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .blur(radius: isShielded ? 9 : 0)
                .overlay(
                    RoundedRectangle(cornerRadius: 9, style: .continuous)
                        .strokeBorder(palette.wellBorder, lineWidth: 1)
                )

            if isShielded {
                VStack(spacing: 5) {
                    Image(systemName: "lock.shield.fill")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(.white)
                    Text("已防截屏保护")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.white)
                    Button("点击显示") {
                        model.revealSettingsQRTemporarily()
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(palette.primaryCtaInk)
                    .padding(.horizontal, 9)
                    .padding(.vertical, 3.5)
                    .background(palette.primaryCtaFill, in: Capsule())
                }
                .frame(width: 126, height: 126)
                .background(Color.black.opacity(0.62), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            }
        }
    }

    private var pairingSecurityDetails: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("SHA-256 证书指纹")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(palette.inkTertiary)

            Text(model.fingerprint)
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(palette.inkPrimary)
                .textSelection(.enabled)
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            Text("一次性配对码在配对成功后自动刷新；若误将二维码截屏发群，可立即刷新配对码或撤销全部已授权设备。")
                .font(.system(size: 10.5))
                .foregroundStyle(palette.amber)

            HStack(spacing: 8) {
                Button {
                    model.copyPairingJSON()
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "doc.on.doc")
                            .font(.system(size: 10.5))
                        Text("复制配对码")
                            .font(.system(size: 11.5, weight: .semibold))
                    }
                    .foregroundStyle(palette.primaryCtaInk)
                    .padding(.horizontal, 11)
                    .padding(.vertical, 6)
                    .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .buttonStyle(.plain)

                Button {
                    model.rotatePairingToken()
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: "arrow.triangle.2.circlepath")
                            .font(.system(size: 10))
                        Text("刷新配对码")
                            .font(.system(size: 11.5, weight: .medium))
                    }
                    .foregroundStyle(palette.inkPrimary)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 7, style: .continuous)
                            .strokeBorder(palette.wellBorder, lineWidth: 1)
                    )
                }
                .buttonStyle(.plain)

                if model.authorizedPeerCount > 0 {
                    Button {
                        showRevokeConfirm = true
                    } label: {
                        Text("撤销全部授权")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(palette.red)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(palette.redSoft, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }

            if let fb = model.feedbackText {
                Text(fb)
                    .font(.system(size: 10.5, weight: .medium))
                    .foregroundStyle(palette.green)
            }
        }
    }

    private func infoRow(label: String, value: String, badge: (String, VelaStatusTone)? = nil) -> some View {
        HStack(spacing: 8) {
            Text(label)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(palette.inkSecondary)
                .frame(width: 82, alignment: .leading)
            Text(value)
                .font(.system(size: 11.5, design: .monospaced))
                .foregroundStyle(palette.inkPrimary)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 4)
            if let badge {
                VelaStatusPill(text: badge.0, tone: badge.1)
            }
        }
    }

    private func guideStep(_ index: String, _ text: String) -> some View {
        HStack(alignment: .top, spacing: 7) {
            Text(index)
                .font(.system(size: 10, weight: .bold, design: .monospaced))
                .foregroundStyle(palette.accent)
                .frame(width: 16, height: 16)
                .background(palette.accentSoft, in: Circle())
            Text(text)
                .font(.system(size: 11.5))
                .foregroundStyle(palette.inkSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

// MARK: - Tab 3: 关于 Vela (About)

struct VelaAboutSettingsTab: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var model: VelaMenuBarViewModel
    @ObservedObject var updateStore: VelaUpdateStore
    @State private var diagnosticExportError: String?

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        VStack(spacing: 0) {
            Spacer(minLength: 16)

            VStack(spacing: 14) {
                VelaEmblemView(size: 72)
                    .shadow(
                        color: Color.black.opacity(colorScheme == .dark ? 0.38 : 0.14),
                        radius: 12,
                        y: 5
                    )

                VStack(spacing: 6) {
                    Text("Vela")
                        .font(.system(size: 24, weight: .bold))
                        .foregroundStyle(palette.inkPrimary)

                    Text("v\(model.appVersion) (build \(model.appBuild))")
                        .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                        .foregroundStyle(palette.accent)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 3.5)
                        .background(palette.accentSoft, in: Capsule(style: .continuous))
                }

                Text("轻量、无打扰的 macOS 虚拟副屏宿主")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(palette.inkSecondary)
                    .multilineTextAlignment(.center)

                // Inline update status badge
                updateStatusView

                // Action buttons: Check Update + GitHub + AGPL-3.0-or-later
                HStack(spacing: 8) {
                    Button {
                        updateStore.checkForUpdates(userInitiated: true)
                    } label: {
                        HStack(spacing: 5) {
                            if updateStore.isChecking {
                                ProgressView().controlSize(.mini)
                            } else {
                                Image(systemName: "arrow.triangle.2.circlepath")
                                    .font(.system(size: 11, weight: .semibold))
                            }
                            Text(updateStore.isChecking ? "检查中…" : "检查更新")
                                .font(.system(size: 11.5, weight: .semibold))
                        }
                        .foregroundStyle(palette.primaryCtaInk)
                        .padding(.horizontal, 13)
                        .padding(.vertical, 6.5)
                        .background(palette.primaryCtaFill, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .disabled(updateStore.isChecking || updateStore.isInstalling)

                    secondaryLinkButton(title: "GitHub", icon: "link", url: VelaUpdater.repositoryURL)
                    secondaryLinkButton(title: "AGPL-3.0-or-later", icon: "doc.text", url: VelaUpdater.licenseURL)
                }
                .padding(.top, 2)

                // Diagnostics export action
                VStack(spacing: 6) {
                    Button {
                        exportDiagnosticLog()
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: "doc.text.magnifyingglass")
                                .font(.system(size: 10.5))
                            Text("导出诊断日志")
                                .font(.system(size: 11.5, weight: .medium))
                        }
                        .foregroundStyle(palette.inkPrimary)
                        .padding(.horizontal, 11)
                        .padding(.vertical, 6.5)
                        .background(palette.cardBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 7, style: .continuous)
                                .strokeBorder(palette.cardBorder, lineWidth: 1)
                        )
                    }
                    .buttonStyle(.plain)

                    if let exportError = diagnosticExportError {
                        Text(exportError)
                            .font(.system(size: 11))
                            .foregroundStyle(palette.red)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 4.5)
                            .background(palette.redSoft, in: Capsule(style: .continuous))
                    }
                }
            }
            .padding(.horizontal, 28)

            Spacer(minLength: 16)

            VelaHairline()
                .padding(.horizontal, 28)
                .padding(.bottom, 14)

            VelaLoveGeminiColophon()
                .padding(.bottom, 22)
        }
    }

    @ViewBuilder
    private var updateStatusView: some View {
        if updateStore.isInstalling {
            HStack(spacing: 8) {
                ProgressView().controlSize(.mini)
                Text(updateStore.statusMessage ?? "正在下载更新…")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(palette.inkPrimary)
                    .lineLimit(1)
                Button("换源") {
                    updateStore.switchDownloadSource()
                }
                .buttonStyle(.plain)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(palette.accent)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 5.5)
            .background(palette.cardBg, in: Capsule(style: .continuous))
        } else if let release = updateStore.availableRelease {
            HStack(spacing: 7) {
                Image(systemName: "sparkles")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(palette.amber)
                Text(
                    release.build.isEmpty
                        ? "发现新版本 v\(release.version)"
                        : "发现新版本 v\(release.version) (build \(release.build))"
                )
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(palette.inkPrimary)
                Button(updateStore.installableInPlace ? "立即更新" : "下载") {
                    updateStore.installOrOpenDownload()
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(palette.accent)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 5.5)
            .background(palette.amberSoft, in: Capsule(style: .continuous))
        } else if let error = updateStore.errorMessage {
            Text(error)
                .font(.system(size: 11))
                .foregroundStyle(palette.red)
                .padding(.horizontal, 12)
                .padding(.vertical, 5)
                .background(palette.redSoft, in: Capsule(style: .continuous))
        } else if let status = updateStore.statusMessage {
            HStack(spacing: 5) {
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: 11))
                    .foregroundStyle(palette.green)
                Text(status)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(palette.inkSecondary)
            }
            .padding(.horizontal, 11)
            .padding(.vertical, 5)
            .background(palette.greenSoft, in: Capsule(style: .continuous))
        } else {
            Text("QUIC Stream-per-Frame · mTLS 1.3 · CGVirtualDisplay")
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(palette.inkTertiary)
        }
    }

    private func exportDiagnosticLog() {
        diagnosticExportError = nil
        do {
            let exportedURL = try VelaDiagnosticLog.shared.exportDiagnostics(
                to: VelaDiagnosticLog.defaultLogDirectory
            )
            NSWorkspace.shared.activateFileViewerSelecting([exportedURL])
        } catch {
            diagnosticExportError = "导出诊断日志失败：\(error.localizedDescription)"
        }
    }

    private func secondaryLinkButton(title: String, icon: String, url: URL) -> some View {
        Button {
            NSWorkspace.shared.open(url)
        } label: {
            HStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 10.5))
                Text(title)
                    .font(.system(size: 11.5, weight: .medium))
            }
            .foregroundStyle(palette.inkPrimary)
            .padding(.horizontal, 11)
            .padding(.vertical, 6.5)
            .background(palette.cardBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 7, style: .continuous)
                    .strokeBorder(palette.cardBorder, lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
    }
}
