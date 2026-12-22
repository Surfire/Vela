import Foundation

/// Native Foundation localization helper for `VelaHostApp`.
///
/// Resolves strings from the SwiftPM resource bundle (`VelaHost_VelaHostApp.bundle`),
/// checking `VelaHost.app/Contents/Resources/` first when running from a packaged `.app`
/// bundle and falling back to SwiftPM's generated `Bundle.module` for `swift run` / tests.
enum L10n {
    private static let resourceBundle: Bundle = {
        let bundleName = "VelaHost_VelaHostApp.bundle"
        if let resourcesURL = Bundle.main.resourceURL {
            let candidate = resourcesURL.appendingPathComponent(bundleName)
            if let bundle = Bundle(url: candidate) {
                return bundle
            }
        }
        return Bundle.module
    }()

    static func tr(_ key: String) -> String {
        NSLocalizedString(key, tableName: "Localizable", bundle: resourceBundle, value: key, comment: "")
    }

    static func tr(_ key: String, _ args: CVarArg...) -> String {
        let format = tr(key)
        return String(format: format, locale: Locale.current, arguments: args)
    }
}
