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
        case .general: return L10n.tr("settings.tab.general.title")
        case .network: return L10n.tr("settings.tab.network.title")
        case .about: return L10n.tr("settings.tab.about.title")
        }
    }

    var subtitle: String {
        switch self {
        case .general: return L10n.tr("settings.tab.general.subtitle")
        case .network: return L10n.tr("settings.tab.network.subtitle")
        case .about: return L10n.tr("settings.tab.about.subtitle")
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
        win.title = L10n.tr("settings.window.title")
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
                Text(model.connectedClient != nil ? L10n.tr("settings.sidebar.connected") : "UDP :\(String(model.port))")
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
                kicker: L10n.tr("settings.general.kicker"),
                title: L10n.tr("settings.general.title"),
                description: L10n.tr("settings.general.description")
            )

            // Startup & Window Behavior Card
            VelaEditorialCard(title: L10n.tr("settings.general.card.behavior"), icon: "macwindow", padding: 12) {
                VStack(spacing: 10) {
                    HStack(alignment: .center, spacing: 12) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(L10n.tr("settings.general.launch_at_login.title"))
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text(
                                model.isRunningFromAppBundle
                                    ? L10n.tr("settings.general.launch_at_login.desc_bundle")
                                    : L10n.tr("settings.general.launch_at_login.desc_non_bundle")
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
                            Text(L10n.tr("settings.general.auto_return.title"))
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text(L10n.tr("settings.general.auto_return.desc"))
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
                            Text(L10n.tr("settings.general.clipboard.title"))
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text(L10n.tr("settings.general.clipboard.desc"))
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
                title: L10n.tr("settings.updates.card.title"),
                icon: "arrow.triangle.2.circlepath",
                padding: 12,
                trailing: {
                    if updateStore.isPendingIdleInstall {
                        VelaStatusPill(text: L10n.tr("settings.updates.pill.pending_idle"), tone: .amber, icon: "clock.arrow.circlepath")
                    } else if let release = updateStore.availableRelease {
                        VelaStatusPill(text: L10n.tr("settings.updates.pill.new_version", release.version), tone: .amber, icon: "sparkles")
                    } else if updateStore.hasChecked && updateStore.errorMessage == nil {
                        VelaStatusPill(text: L10n.tr("settings.updates.pill.up_to_date"), tone: .green, icon: "checkmark")
                    }
                }
            ) {
                VStack(alignment: .leading, spacing: 10) {
                    VStack(alignment: .leading, spacing: 7) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(L10n.tr("settings.updates.channel.title"))
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text(L10n.tr("settings.updates.channel.desc"))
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
                            Text(updateStore.isAdHocBuild
                                ? L10n.tr("settings.updates.manual.title")
                                : L10n.tr("settings.updates.auto_install.title")
                            )
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Text(updateStore.isAdHocBuild
                                ? L10n.tr("settings.updates.manual.desc")
                                : L10n.tr("settings.updates.auto_install.desc")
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
                                Text(updateStore.isChecking ? L10n.tr("settings.updates.button.checking") : L10n.tr("settings.updates.button.check"))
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
                                            ? L10n.tr("settings.updates.button.install_restart", release.version)
                                            : L10n.tr("settings.updates.button.download_version", release.version)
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
                            Text(L10n.tr("settings.technical.title"))
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Spacer(minLength: 4)
                            Text(showTechnicalDetails ? L10n.tr("common.collapse") : L10n.tr("settings.technical.summary"))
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
                                label: L10n.tr("settings.technical.launch.label"),
                                detail: L10n.tr("settings.technical.launch.detail")
                            )
                            technicalDetailRow(
                                label: L10n.tr("settings.technical.clipboard.label"),
                                detail: L10n.tr("settings.technical.clipboard.detail")
                            )
                            if updateStore.isAdHocBuild {
                                technicalDetailRow(
                                    label: L10n.tr("settings.technical.signing.label"),
                                    detail: L10n.tr("settings.technical.signing.adhoc")
                                )
                            } else if updateStore.isLocalSignerBuild {
                                technicalDetailRow(
                                    label: L10n.tr("settings.technical.signing.label"),
                                    detail: L10n.tr("settings.technical.signing.local", VelaUpdater.localSignerCommonName)
                                )
                            } else {
                                technicalDetailRow(
                                    label: L10n.tr("settings.technical.signing.label"),
                                    detail: L10n.tr("settings.technical.signing.signed")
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
                kicker: L10n.tr("settings.network.kicker"),
                title: L10n.tr("settings.network.title"),
                description: L10n.tr("settings.network.description")
            )

            // Discovery & Endpoints Card
            VelaEditorialCard(
                title: L10n.tr("settings.network.card.discovery"),
                icon: "network",
                trailing: {
                    VelaStatusPill(
                        text: model.isBonjourPublished ? L10n.tr("settings.network.mdns.published") : L10n.tr("settings.network.mdns.pending"),
                        tone: model.isBonjourPublished ? .green : .neutral,
                        showDot: true
                    )
                }
            ) {
                VStack(spacing: 8) {
                    infoRow(label: L10n.tr("settings.network.row.hostname"), value: model.hostName)
                    VelaHairline()
                    infoRow(label: L10n.tr("settings.network.row.bonjour"), value: "\(VelaBonjourAdvertiser.serviceType) · UDP :\(model.port)")
                    VelaHairline()
                    infoRow(
                        label: L10n.tr("settings.network.row.lan_ip"),
                        value: model.lanIp.isEmpty ? L10n.tr("settings.network.lan.none") : model.lanIp,
                        badge: model.lanIp.isEmpty ? nil : (L10n.tr("settings.network.lan.badge"), .green)
                    )
                    VelaHairline()
                    infoRow(
                        label: L10n.tr("settings.network.row.tailscale"),
                        value: model.tailscaleIp.isEmpty
                            ? L10n.tr("common.not_detected")
                            : (model.magicDNSSuffix.map { "\(model.tailscaleIp) · \($0)" } ?? model.tailscaleIp),
                        badge: model.tailscaleIp.isEmpty ? (L10n.tr("settings.network.tailscale.lan_only"), .neutral) : (L10n.tr("settings.network.tailscale.ready"), .accent)
                    )
                    if !model.p2pEndpointId.isEmpty {
                        VelaHairline()
                        infoRow(
                            label: L10n.tr("settings.network.row.p2p_node"),
                            value: model.p2pEndpointId,
                            badge: (L10n.tr("settings.network.p2p.badge"), .accent)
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
                            Text(L10n.tr("settings.network.p2p.advanced_title"))
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            Spacer(minLength: 4)
                            VelaStatusPill(
                                text: model.p2pEnabled ? L10n.tr("common.on") : L10n.tr("common.off"),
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
                                Text(L10n.tr("settings.network.p2p.enable_title"))
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(palette.inkPrimary)
                                Text(L10n.tr("settings.network.p2p.enable_desc"))
                                    .font(.system(size: 10.5))
                                    .foregroundStyle(palette.inkSecondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            Spacer(minLength: 8)
                            VelaSwitch(isOn: $model.p2pEnabled)
                        }

                        VelaHairline()

                        VStack(alignment: .leading, spacing: 5) {
                            Text(L10n.tr("settings.network.p2p.relay_title"))
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(palette.inkPrimary)
                            TextField(L10n.tr("settings.network.p2p.relay_placeholder"), text: $model.customRelayURL)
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
                            Text(L10n.tr("settings.network.p2p.relay_desc"))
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
                                Text(L10n.tr("settings.network.tailscale_guide.title"))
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
                                guideStep("1", L10n.tr("settings.network.tailscale_guide.step1"))
                                guideStep("2", L10n.tr("settings.network.tailscale_guide.step2"))
                                guideStep("3", L10n.tr("settings.network.tailscale_guide.step3"))
                            }
                            .padding(.top, 2)
                        }
                    }
                }
            }

            // QR & TLS Fingerprint Card
            pairingSecurityCard
                .alert(L10n.tr("settings.pairing.revoke.alert_title"), isPresented: $showRevokeConfirm) {
                    Button(L10n.tr("common.cancel"), role: .cancel) {}
                    Button(L10n.tr("settings.pairing.revoke.alert_confirm"), role: .destructive) {
                        model.revokeAllAuthorizedPeers()
                    }
                } message: {
                    Text(L10n.tr("settings.pairing.revoke.alert_message", model.authorizedPeerCount))
                }
        }
    }

    @ViewBuilder
    private var pairingSecurityCard: some View {
        let isShielded = model.authorizedPeerCount > 0 && !model.isSettingsQRRevealed
        VelaEditorialCard(
            title: L10n.tr("settings.pairing.card.title"),
            icon: "qrcode",
            trailing: {
                VelaStatusPill(
                    text: L10n.tr("settings.pairing.authorized_count", model.authorizedPeerCount),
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
                    Text(L10n.tr("settings.pairing.qr.shielded"))
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.white)
                    Button(L10n.tr("settings.pairing.qr.reveal")) {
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
            Text(L10n.tr("settings.pairing.fingerprint.title"))
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(palette.inkTertiary)

            Text(model.fingerprint)
                .font(.system(size: 10.5, design: .monospaced))
                .foregroundStyle(palette.inkPrimary)
                .textSelection(.enabled)
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 7, style: .continuous))

            Text(L10n.tr("settings.pairing.security_hint"))
                .font(.system(size: 10.5))
                .foregroundStyle(palette.amber)

            HStack(spacing: 8) {
                Button {
                    model.copyPairingJSON()
                } label: {
                    HStack(spacing: 5) {
                        Image(systemName: "doc.on.doc")
                            .font(.system(size: 10.5))
                        Text(L10n.tr("settings.pairing.copy_code"))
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
                        Text(L10n.tr("settings.pairing.refresh_code"))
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
                        Text(L10n.tr("settings.pairing.revoke_all"))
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

                Text(L10n.tr("settings.about.tagline"))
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
                            Text(updateStore.isChecking ? L10n.tr("settings.updates.button.checking") : L10n.tr("settings.updates.button.check"))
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
                            Text(L10n.tr("settings.about.export_diagnostics"))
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
                Text(updateStore.statusMessage ?? L10n.tr("settings.about.downloading_update"))
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(palette.inkPrimary)
                    .lineLimit(1)
                Button(L10n.tr("settings.about.switch_mirror")) {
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
                        ? L10n.tr("settings.about.new_version", release.version)
                        : L10n.tr("settings.about.new_version_build", release.version, release.build)
                )
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(palette.inkPrimary)
                Button(updateStore.installableInPlace ? L10n.tr("settings.about.update_now") : L10n.tr("settings.about.download")) {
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
            diagnosticExportError = L10n.tr("settings.about.export_failed", error.localizedDescription)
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
