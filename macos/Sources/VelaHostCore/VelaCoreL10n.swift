import Foundation

/// Localization lookup helper for `VelaHostCore` resources backed by `Bundle.module`.
public enum VelaCoreL10n {
    public static var resourceBundle: Bundle {
        Bundle.module
    }

    public static func string(_ key: String) -> String {
        NSLocalizedString(key, tableName: nil, bundle: Bundle.module, value: key, comment: "")
    }

    public static func format(_ key: String, _ arguments: CVarArg...) -> String {
        let format = string(key)
        return String(format: format, locale: Locale.current, arguments: arguments)
    }

    /// Resolves a localization key against an explicit `.lproj` locale inside `Bundle.module`
    /// (e.g. `"en"` or `"zh-Hans"`), falling back to `Bundle.module` default localization.
    public static func string(_ key: String, locale: String) -> String {
        if let path = Bundle.module.path(forResource: locale, ofType: "lproj"),
           let localizedBundle = Bundle(path: path) {
            return localizedBundle.localizedString(forKey: key, value: key, table: nil)
        }
        return string(key)
    }

    public static func format(_ key: String, locale: String, _ arguments: CVarArg...) -> String {
        let format = string(key, locale: locale)
        return String(format: format, locale: Locale(identifier: locale), arguments: arguments)
    }
}
