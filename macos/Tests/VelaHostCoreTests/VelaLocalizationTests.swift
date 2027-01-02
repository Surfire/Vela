import Foundation
import XCTest
@testable import VelaHostCore

final class VelaLocalizationTests: XCTestCase {
    private func loadStringsTable(atPath path: String) throws -> [String: String] {
        guard let raw = NSDictionary(contentsOfFile: path) as? [String: String] else {
            XCTFail("Failed to parse Localizable.strings at \(path)")
            return [:]
        }
        return raw
    }

    private func formatSpecifiers(in value: String) -> [String] {
        let pattern = #"%(?:\d+\$)?[@dDuUxXoOfeEgGcCsSpaAF]|%(?:\d+\$)?l[ldu]"#
        guard let regex = try? NSRegularExpression(pattern: pattern) else { return [] }
        let range = NSRange(value.startIndex..<value.endIndex, in: value)
        return regex.matches(in: value, range: range).compactMap { match in
            Range(match.range, in: value).map { String(value[$0]) }
        }.sorted()
    }

    private func assertParityAndNonEmpty(
        enTable: [String: String],
        zhTable: [String: String],
        bundleLabel: String
    ) {
        XCTAssertFalse(enTable.isEmpty, "\(bundleLabel) en.lproj must not be empty")
        XCTAssertFalse(zhTable.isEmpty, "\(bundleLabel) zh-Hans.lproj must not be empty")

        let enKeys = Set(enTable.keys)
        let zhKeys = Set(zhTable.keys)
        let missingInZh = enKeys.subtracting(zhKeys).sorted()
        let missingInEn = zhKeys.subtracting(enKeys).sorted()
        XCTAssertTrue(missingInZh.isEmpty, "\(bundleLabel) missing keys in zh-Hans.lproj: \(missingInZh)")
        XCTAssertTrue(missingInEn.isEmpty, "\(bundleLabel) missing keys in en.lproj: \(missingInEn)")

        for key in enKeys.sorted() {
            let enVal = enTable[key] ?? ""
            let zhVal = zhTable[key] ?? ""
            XCTAssertFalse(
                enVal.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                "\(bundleLabel) en.lproj has empty value for key '\(key)'"
            )
            XCTAssertFalse(
                zhVal.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                "\(bundleLabel) zh-Hans.lproj has empty value for key '\(key)'"
            )
            XCTAssertEqual(
                formatSpecifiers(in: enVal),
                formatSpecifiers(in: zhVal),
                "\(bundleLabel) format specifier mismatch for key '\(key)': en='\(enVal)' vs zh='\(zhVal)'"
            )
        }
    }

    func testVelaHostCoreLocalizationBundleParityAndResolution() throws {
        let enPath = try XCTUnwrap(
            VelaCoreL10n.resourceBundle.path(forResource: "Localizable", ofType: "strings", inDirectory: nil, forLocalization: "en"),
            "Expected en.lproj/Localizable.strings in VelaHostCore Bundle.module"
        )
        let zhPath = try XCTUnwrap(
            VelaCoreL10n.resourceBundle.path(forResource: "Localizable", ofType: "strings", inDirectory: nil, forLocalization: "zh-Hans"),
            "Expected zh-Hans.lproj/Localizable.strings in VelaHostCore Bundle.module"
        )

        let enTable = try loadStringsTable(atPath: enPath)
        let zhTable = try loadStringsTable(atPath: zhPath)
        assertParityAndNonEmpty(enTable: enTable, zhTable: zhTable, bundleLabel: "VelaHostCore")

        XCTAssertEqual(VelaCoreL10n.string("updater.channel.stable", locale: "en"), "Stable")
        XCTAssertEqual(VelaCoreL10n.string("updater.channel.stable", locale: "zh-Hans"), "正式版 Stable")
        XCTAssertEqual(
            VelaCoreL10n.format("updater.status.found_wait_idle_format", locale: "en", "1.2.3"),
            "Found v1.2.3, waiting for idle to auto-update"
        )
        XCTAssertEqual(
            VelaCoreL10n.format("updater.status.found_wait_idle_format", locale: "zh-Hans", "1.2.3"),
            "已发现 v1.2.3，等待空闲后自动更新"
        )
    }

    func testVelaHostAppLocalizationFilesParityAndSampleKeys() throws {
        let packageRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent() // VelaHostCoreTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // macos
        let resourcesDir = packageRoot
            .appendingPathComponent("Sources/VelaHostApp/Resources", isDirectory: true)
        let enPath = resourcesDir.appendingPathComponent("en.lproj/Localizable.strings").path
        let zhPath = resourcesDir.appendingPathComponent("zh-Hans.lproj/Localizable.strings").path

        let enTable = try loadStringsTable(atPath: enPath)
        let zhTable = try loadStringsTable(atPath: zhPath)
        assertParityAndNonEmpty(enTable: enTable, zhTable: zhTable, bundleLabel: "VelaHostApp")

        XCTAssertEqual(enTable["settings.window.title"], "Vela Settings")
        XCTAssertEqual(zhTable["settings.window.title"], "Vela 设置")
        XCTAssertEqual(enTable["menubar.perm.enable_accessibility"], "Enable Accessibility")
        XCTAssertEqual(zhTable["menubar.perm.enable_accessibility"], "开启辅助功能")
        XCTAssertEqual(
            enTable["viewer.status.onboarding"],
            "Select a saved computer, LAN device, or paste a pairing code to connect"
        )
        XCTAssertEqual(
            zhTable["viewer.status.onboarding"],
            "选择已保存电脑、局域网设备，或粘贴配对码一键连接"
        )
    }
}
