import Foundation
import XCTest
@testable import VelaHostCore

final class MacOSUiUxRedesignTests: XCTestCase {
    private var macosRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
    }

    private func readHostAppFile(_ name: String) throws -> String {
        try String(
            contentsOf: macosRoot.appendingPathComponent("Sources/VelaHostApp/\(name)"),
            encoding: .utf8
        )
    }

    private func loadHostAppZhStrings() throws -> [String: String] {
        let path = macosRoot
            .appendingPathComponent("Sources/VelaHostApp/Resources/zh-Hans.lproj/Localizable.strings")
            .path
        guard let table = NSDictionary(contentsOfFile: path) as? [String: String] else {
            XCTFail("Failed to parse VelaHostApp zh-Hans.lproj/Localizable.strings")
            return [:]
        }
        return table
    }

    func testMenuBarPopoverLeanThreeLayerContextualRecoveryAndExtensionHook() throws {
        let src = try readHostAppFile("VelaMenuBarApp.swift")

        // 1. Contextual virtual-display & pulled-window recovery gated on live state (never permanently shown when idle).
        XCTAssertTrue(src.contains("var hasContextualDisplayRecovery: Bool"))
        XCTAssertTrue(src.contains("hasActiveVirtualDisplay || pulledWindowCount > 0"))
        XCTAssertTrue(src.contains("if model.hasContextualDisplayRecovery {"))
        XCTAssertTrue(src.contains("controller.displayManager.displayID != nil"))
        XCTAssertTrue(src.contains("controller.inputEngine.pulledWindowIds().count"))

        // 2. Single prioritized permission fix step instead of multi-card stack, reflected in header even when idle.
        XCTAssertTrue(src.contains("enum VelaMenuBarPermissionStep"))
        XCTAssertTrue(src.contains("var nextCriticalPermissionStep: VelaMenuBarPermissionStep?"))
        XCTAssertTrue(src.contains("singleCriticalPermissionBanner(step: step)"))
        XCTAssertTrue(src.contains("return step.shortHeaderStatus"))

        // 3. Generic extension hook with zero `isPro` / Live leakage in open-source Vela.
        XCTAssertTrue(src.contains("struct VelaMenuBarExtensionSlot"))
        XCTAssertTrue(src.contains("enum VelaMenuBarExtensionRegistry"))
        XCTAssertFalse(src.contains("isPro"))
        XCTAssertFalse(src.contains("VelaLive"))

        // 4. Lean footer ("设置…" / "退出") and standardized terminology (localized via VelaAppL10n).
        let zh = try loadHostAppZhStrings()
        XCTAssertTrue(src.contains("VelaAppL10n.string(\"menubar.actions.connect_other\")"))
        XCTAssertTrue(src.contains("VelaAppL10n.string(\"settings.pairing.copy_code\")"))
        XCTAssertTrue(src.contains("VelaAppL10n.string(\"settings.pairing.refresh_code\")"))
        XCTAssertTrue(src.contains("title: VelaAppL10n.string(\"menubar.pairing.card_title\")"))
        XCTAssertEqual(zh["menubar.actions.connect_other"], "其他电脑…")
        XCTAssertEqual(zh["settings.pairing.copy_code"], "复制配对信息")
        XCTAssertEqual(zh["settings.pairing.refresh_code"], "刷新一次性验证码")
        XCTAssertEqual(zh["menubar.pairing.card_title"], "此电脑 · 配对信息")
        XCTAssertFalse(src.contains("连接其他电脑…"))
        XCTAssertFalse(src.contains("复制配对码"))
        XCTAssertFalse(src.contains("刷新配对码"))
        XCTAssertFalse(src.contains("title: \"关于\""))
    }

    func testSettingsWindowSingleUpdateSourceResizableAndTerminology() throws {
        let src = try readHostAppFile("VelaSettingsWindow.swift")

        // 1. Extract General tab and About tab to prove single canonical Software Update panel.
        guard let generalStart = src.range(of: "private struct VelaGeneralSettingsTab: View {"),
              let networkStart = src.range(
                  of: "private struct VelaNetworkSettingsTab: View {",
                  range: generalStart.upperBound ..< src.endIndex
              ),
              let aboutStart = src.range(
                  of: "struct VelaAboutSettingsTab: View {",
                  range: networkStart.upperBound ..< src.endIndex
              ) else {
            XCTFail("Could not locate settings tab definitions in VelaSettingsWindow.swift")
            return
        }

        let generalBlock = String(src[generalStart.lowerBound ..< networkStart.lowerBound])
        let networkBlock = String(src[networkStart.lowerBound ..< aboutStart.lowerBound])
        let aboutBlock = String(src[aboutStart.lowerBound ..< src.endIndex])

        // General tab must NOT host a duplicate Software Update panel.
        XCTAssertFalse(generalBlock.contains("title: \"软件更新\""))
        XCTAssertFalse(generalBlock.contains("settings.updates.card_title"))
        XCTAssertFalse(generalBlock.contains("VelaUpdateStore"))
        XCTAssertFalse(generalBlock.contains("checkForUpdates("))

        // About & Updates tab is the sole owner of Software Updates + AGPL-3.0-or-later + Colophon.
        let zh = try loadHostAppZhStrings()
        XCTAssertTrue(src.contains("case .about: return VelaAppL10n.string(\"settings.tab.about.title\")"))
        XCTAssertEqual(zh["settings.tab.about.title"], "关于与更新")
        XCTAssertTrue(aboutBlock.contains("title: VelaAppL10n.string(\"settings.updates.card_title\")"))
        XCTAssertEqual(zh["settings.updates.card_title"], "软件更新")
        XCTAssertTrue(aboutBlock.contains("VelaSegmentedPicker"))
        XCTAssertTrue(aboutBlock.contains("checkForUpdates(userInitiated: true)"))
        XCTAssertTrue(aboutBlock.contains("updateStore.switchDownloadSource()"))
        XCTAssertTrue(aboutBlock.contains("title: \"AGPL-3.0-or-later\""))
        XCTAssertTrue(aboutBlock.contains("VelaLoveGeminiColophon()"))

        // 2. Single sidebar amber badge strictly on `.about`.
        XCTAssertTrue(src.contains("let hasUpdateDot = (tab == .about) && model.updateStore.hasAvailableUpdate"))
        XCTAssertFalse(src.contains("tab == .about || tab == .general"))

        // 3. Resizable window (no rigid minSize == maxSize == 660x516 lock).
        XCTAssertTrue(src.contains(".resizable"))
        XCTAssertTrue(src.contains("NSSize(width: 660, height: 540)"))
        XCTAssertTrue(src.contains("win.minSize = NSSize(width: 640, height: 480)"))
        XCTAssertTrue(src.contains("win.maxSize = NSSize(width: 820, height: 900)"))
        XCTAssertFalse(src.contains("width: 660, height: 516"))

        // 4. Unified terminology in Network & Pairing tab.
        XCTAssertTrue(networkBlock.contains("VelaAppL10n.string(\"settings.network.discovery_card_title\")"))
        XCTAssertTrue(networkBlock.contains("VelaAppL10n.string(\"settings.network.host_name\")"))
        XCTAssertTrue(networkBlock.contains("VelaAppL10n.string(\"settings.pairing.copy_code\")"))
        XCTAssertTrue(networkBlock.contains("VelaAppL10n.string(\"settings.pairing.refresh_code\")"))
        XCTAssertEqual(zh["settings.network.discovery_card_title"], "此电脑与网络发现")
        XCTAssertEqual(zh["settings.network.host_name"], "此电脑名称")
        XCTAssertEqual(zh["settings.pairing.copy_code"], "复制配对信息")
        XCTAssertEqual(zh["settings.pairing.refresh_code"], "刷新一次性验证码")
        XCTAssertFalse(src.contains("复制配对码"))
        XCTAssertFalse(src.contains("刷新配对码"))
        XCTAssertFalse(src.contains("宿主机"))
    }

    func testDesktopViewerUnifiedActionPolicyFullScreenParityAndSendToRemote() throws {
        let viewerSrc = try readHostAppFile("VelaDesktopViewerWindow.swift")
        let pipelineSrc = try readHostAppFile("VelaViewerMediaPipeline.swift")

        // 1. Unified responsive toolbar layout policy shared by windowed toolbar & fullscreen HUD.
        XCTAssertTrue(viewerSrc.contains("enum VelaViewerSecondaryAction"))
        XCTAssertTrue(viewerSrc.contains("enum VelaViewerToolbarLayoutPolicy"))
        XCTAssertTrue(viewerSrc.contains("let plan = toolbarLayoutPlan(compact: false)"))
        XCTAssertTrue(viewerSrc.contains("let plan = toolbarLayoutPlan(compact: true)"))
        XCTAssertTrue(viewerSrc.contains("viewerMoreMenu(compact: false, plan: plan)"))
        XCTAssertTrue(viewerSrc.contains("viewerMoreMenu(compact: true, plan: plan)"))

        // 2. Fullscreen HUD restores Clipboard & FPS Relative Mouse controls + More menu.
        guard let hudStart = viewerSrc.range(of: "private var fullScreenFloatingHud: some View {"),
              let hudEnd = viewerSrc.range(
                  of: "private func gamepadToolbarPill(compact: Bool) -> some View {",
                  range: hudStart.upperBound ..< viewerSrc.endIndex
              ) else {
            XCTFail("Could not locate fullScreenFloatingHud in VelaDesktopViewerWindow.swift")
            return
        }
        let hudBody = String(viewerSrc[hudStart.lowerBound ..< hudEnd.lowerBound])
        let zh = try loadHostAppZhStrings()
        XCTAssertTrue(hudBody.contains("plan.isInline(.clipboard)"))
        XCTAssertTrue(hudBody.contains("model.toggleClipboardSync()"))
        XCTAssertTrue(hudBody.contains("plan.isInline(.rawMouse)"))
        XCTAssertTrue(hudBody.contains("model.toggleRawMouseMode()"))
        XCTAssertTrue(hudBody.contains("VelaAppL10n.string(\"viewer.toolbar.raw_mouse_off\")"))
        XCTAssertTrue(hudBody.contains("VelaAppL10n.string(\"viewer.toolbar.raw_mouse_on\")"))
        XCTAssertTrue((zh["viewer.toolbar.raw_mouse_off"] ?? "").contains("⌃⌥G"))
        XCTAssertTrue((zh["viewer.toolbar.raw_mouse_off"] ?? "").contains("⌥Esc"))
        XCTAssertTrue((zh["viewer.toolbar.raw_mouse_on"] ?? "").contains("⌃⌥G"))
        XCTAssertTrue((zh["viewer.toolbar.raw_mouse_on"] ?? "").contains("⌥Esc"))
        XCTAssertTrue(hudBody.contains("viewerMoreMenu(compact: true, plan: plan)"))
        XCTAssertTrue(hudBody.contains(".environment(\\.colorScheme, .dark)"))

        // 3. "发送到远程" submenu adapts to remote host OS (macOS ⌘1..4/⌃Tab/⌃⌘F vs Windows Ctrl+1..4/Ctrl+Tab, omitting ⌃⌘F)
        // while preserving bare Esc passthrough.
        XCTAssertTrue(viewerSrc.contains("Menu(\"发送到远程\")"))
        XCTAssertTrue(viewerSrc.contains("struct VelaRemoteShortcutPreset"))
        XCTAssertTrue(viewerSrc.contains("VelaRemoteShortcutPreset.presets(forHostOs: model.activeHostOs)"))
        XCTAssertTrue(viewerSrc.contains("func sendRemoteShortcut(_ preset: VelaRemoteShortcutPreset)"))
        for expected in ["⌘1", "⌘2", "⌘3", "⌘4", "⌃Tab", "⌃⌘F", "发送 Ctrl+1", "发送 Ctrl+4", "发送 Ctrl+Tab", "发送 Ctrl+Shift+Tab"] {
            XCTAssertTrue(viewerSrc.contains(expected), "Missing remote shortcut preset \(expected)")
        }

        // Toolbar preview must render through SwiftUI `body` so `@Environment(\.colorScheme)` propagates in Dark Mode.
        XCTAssertTrue(viewerSrc.contains("previewRenderMode: .connectedToolbarOnly"))
        XCTAssertTrue(viewerSrc.contains("previewRenderMode: .fullScreenHudOnly"))
        XCTAssertFalse(viewerSrc.contains(".connectedToolbar\n"))

        // Display target keeps full "虚拟副屏" in wide fullscreen HUD and only shortens when layout overflows.
        XCTAssertTrue(viewerSrc.contains("let useShortLabel = compact && !toolbarLayoutPlan(compact: true).overflowSecondary.isEmpty"))

        // Bare Esc remains direct remote passthrough in shortcut classifier & media pipeline.
        XCTAssertEqual(
            VelaViewerKeyboardShortcut.classify(
                keyCode: 53,
                charactersIgnoringModifiers: "\u{1B}",
                hasControl: false,
                hasCommand: false,
                hasOption: false,
                hasShift: false
            ),
            .forwardToRemote
        )
        XCTAssertTrue(pipelineSrc.contains("isOptionEscapeReleaseChord"))
        XCTAssertTrue(pipelineSrc.contains("isRawMouseToggleChord"))

        // 4. Standardized terminology & zero Pro leakage.
        XCTAssertTrue(viewerSrc.contains("VelaAppL10n.string(\"viewer.home.paste_and_connect\")"))
        XCTAssertTrue(viewerSrc.contains("VelaAppL10n.string(\"viewer.form.pairing_label\")"))
        XCTAssertTrue(viewerSrc.contains("win.title = VelaAppL10n.string(\"viewer.window.title\")"))
        XCTAssertEqual(zh["viewer.home.paste_and_connect"], "粘贴配对信息并连接")
        XCTAssertEqual(zh["viewer.form.pairing_label"], "一次性验证码（首次配对必填，已配对可留空）")
        XCTAssertEqual(zh["viewer.window.title"], "Vela · 其他电脑")
        XCTAssertFalse(viewerSrc.contains("粘贴配对码"))
        XCTAssertFalse(viewerSrc.contains("复制配对码"))
        XCTAssertFalse(viewerSrc.contains("isPro"))
        XCTAssertFalse(viewerSrc.contains("VelaLive"))
    }
}
