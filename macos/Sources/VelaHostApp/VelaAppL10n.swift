import Foundation

/// Localization lookup helper for `VelaHostApp` resources backed by `Bundle.module`.
enum VelaAppL10n {
    static var resourceBundle: Bundle {
        Bundle.module
    }

    static func string(_ key: String) -> String {
        NSLocalizedString(key, tableName: nil, bundle: Bundle.module, value: key, comment: "")
    }

    static func format(_ key: String, _ arguments: CVarArg...) -> String {
        let format = string(key)
        return String(format: format, locale: Locale.current, arguments: arguments)
    }
}
