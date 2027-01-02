import AppKit
import SwiftUI

// MARK: - Color Hex Helper

extension Color {
    init(hex: UInt32, opacity: Double = 1.0) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: opacity)
    }
}

private extension NSAppearance {
    var velaIsDark: Bool {
        bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
    }
}

// MARK: - Vela Dynamic Palette & Theme Tokens

/// Warm-Paper Light & Warm-Dark editorial palette paired with Vela's Abyssal Teal/Cyan accent.
/// Reads `@Environment(\.colorScheme)` cleanly in SwiftUI and offscreen `ImageRenderer` snapshots.
struct VelaPalette {
    let scheme: ColorScheme

    private var isDark: Bool { scheme == .dark }

    // Surfaces (synced 1:1 with docs/brand/design-tokens.json v2.0.0)
    var sidebarBg: Color { isDark ? Color(hex: 0x161618) : Color(hex: 0xF5F2ED) }
    var canvasBg: Color { isDark ? Color(hex: 0x1C1C1F) : Color(hex: 0xFAF8F5) }
    var cardBg: Color { isDark ? Color(hex: 0x232327) : Color(hex: 0xFFFFFF) }
    var wellBg: Color { isDark ? Color(hex: 0x2B2B31) : Color(hex: 0xF1EEE8) }

    // Borders & Hairlines
    var cardBorder: Color { isDark ? Color.white.opacity(0.085) : Color(hex: 0x1C1917, opacity: 0.085) }
    var wellBorder: Color { isDark ? Color.white.opacity(0.07) : Color(hex: 0x1C1917, opacity: 0.065) }
    var hairline: Color { isDark ? Color.white.opacity(0.08) : Color(hex: 0x1C1917, opacity: 0.075) }

    // Typography (WCAG AA >= 4.6:1 contrast across Light Warm-Paper & Warm-Dark surfaces)
    var inkPrimary: Color { isDark ? Color(hex: 0xF4F4F6) : Color(hex: 0x1C1917) }
    var inkSecondary: Color { isDark ? Color(hex: 0xA9A9B4) : Color(hex: 0x57534E) }
    var inkTertiary: Color { isDark ? Color(hex: 0x92929E) : Color(hex: 0x6B655F) }

    // Sidebar Active State
    var navActiveBg: Color { isDark ? Color(hex: 0x2E3037) : Color(hex: 0x1C1917) }
    var navActiveIndicator: Color { isDark ? Color(hex: 0x2AD1E3) : Color.clear }
    var navActiveTitle: Color { Color.white }
    var navActiveSubtitle: Color { Color.white.opacity(0.72) }

    // Brand Accent (Abyssal Teal / Cyan) — synced with docs/brand/design-tokens.json (WCAG AA >= 4.5:1)
    var accent: Color { isDark ? Color(hex: 0x2AD1E3) : Color(hex: 0x08667B) }
    var accentSoft: Color { isDark ? Color(hex: 0x2AD1E3, opacity: 0.16) : Color(hex: 0x08667B, opacity: 0.12) }
    var primaryCtaFill: Color { isDark ? Color(hex: 0x149EB8) : Color(hex: 0x0C7C94) }
    var primaryCtaInk: Color { isDark ? Color(hex: 0x04161B) : Color.white }

    // Semantic Status — synced with docs/brand/design-tokens.json (WCAG AA >= 4.5:1 on card & soft pills)
    var green: Color { isDark ? Color(hex: 0x52C47B) : Color(hex: 0x1B733A) }
    var greenSoft: Color { isDark ? Color(hex: 0x52C47B, opacity: 0.16) : Color(hex: 0x1B733A, opacity: 0.12) }

    var amber: Color { isDark ? Color(hex: 0xF2B645) : Color(hex: 0x945600) }
    var amberSoft: Color { isDark ? Color(hex: 0xF2B645, opacity: 0.17) : Color(hex: 0x945600, opacity: 0.12) }

    var red: Color { isDark ? Color(hex: 0xFF7A7A) : Color(hex: 0xC42B2B) }
    var redSoft: Color { isDark ? Color(hex: 0xFF7A7A, opacity: 0.16) : Color(hex: 0xC42B2B, opacity: 0.12) }
}

/// Static dynamic Light/Dark `VelaTheme` tokens backed by `NSColor(dynamicProvider:)` for AppKit & SwiftUI.
enum VelaTheme {
    private static func dynamic(light: UInt32, lightAlpha: CGFloat = 1.0, dark: UInt32, darkAlpha: CGFloat = 1.0) -> Color {
        Color(nsColor: dynamicNSColor(light: light, lightAlpha: lightAlpha, dark: dark, darkAlpha: darkAlpha))
    }

    static func dynamicNSColor(light: UInt32, lightAlpha: CGFloat = 1.0, dark: UInt32, darkAlpha: CGFloat = 1.0) -> NSColor {
        NSColor(name: nil) { appearance in
            let hex = appearance.velaIsDark ? dark : light
            let alpha = appearance.velaIsDark ? darkAlpha : lightAlpha
            return NSColor(
                srgbRed: CGFloat((hex >> 16) & 0xFF) / 255.0,
                green: CGFloat((hex >> 8) & 0xFF) / 255.0,
                blue: CGFloat(hex & 0xFF) / 255.0,
                alpha: alpha
            )
        }
    }

    // Surfaces (synced 1:1 with docs/brand/design-tokens.json v2.0.0)
    static let sidebarBg = dynamic(light: 0xF5F2ED, dark: 0x161618)
    static let canvasBg = dynamic(light: 0xFAF8F5, dark: 0x1C1C1F)
    static let cardBg = dynamic(light: 0xFFFFFF, dark: 0x232327)
    static let wellBg = dynamic(light: 0xF1EEE8, dark: 0x2B2B31)
    static let cardBorder = dynamic(light: 0x1C1917, lightAlpha: 0.085, dark: 0xFFFFFF, darkAlpha: 0.085)
    static let wellBorder = dynamic(light: 0x1C1917, lightAlpha: 0.065, dark: 0xFFFFFF, darkAlpha: 0.07)
    static let hairline = dynamic(light: 0x1C1917, lightAlpha: 0.075, dark: 0xFFFFFF, darkAlpha: 0.08)

    // Typography (WCAG AA >= 4.6:1)
    static let inkPrimary = dynamic(light: 0x1C1917, dark: 0xF4F4F6)
    static let inkSecondary = dynamic(light: 0x57534E, dark: 0xA9A9B4)
    static let inkTertiary = dynamic(light: 0x6B655F, dark: 0x92929E)

    // Accents & Semantic — synced with docs/brand/design-tokens.json
    static let accent = dynamic(light: 0x08667B, dark: 0x2AD1E3)
    static let accentSoft = dynamic(light: 0x08667B, lightAlpha: 0.12, dark: 0x2AD1E3, darkAlpha: 0.16)
    static let primaryCtaFill = dynamic(light: 0x0C7C94, dark: 0x149EB8)
    static let primaryCtaInk = dynamic(light: 0xFFFFFF, dark: 0x04161B)
    static let green = dynamic(light: 0x1B733A, dark: 0x52C47B)
    static let greenSoft = dynamic(light: 0x1B733A, lightAlpha: 0.12, dark: 0x52C47B, darkAlpha: 0.16)
    static let amber = dynamic(light: 0x945600, dark: 0xF2B645)
    static let amberSoft = dynamic(light: 0x945600, lightAlpha: 0.12, dark: 0xF2B645, darkAlpha: 0.17)
    static let red = dynamic(light: 0xC42B2B, dark: 0xFF7A7A)
    static let redSoft = dynamic(light: 0xC42B2B, lightAlpha: 0.12, dark: 0xFF7A7A, darkAlpha: 0.16)

    // Window NSColors
    static var sidebarNSColor: NSColor { dynamicNSColor(light: 0xF5F2ED, dark: 0x161618) }
    static var canvasNSColor: NSColor { dynamicNSColor(light: 0xFAF8F5, dark: 0x1C1C1F) }

    // Geometry & Motion (synced with docs/brand/design-tokens.json radii sm/md/lg)
    static let cornerSM: CGFloat = 8
    static let cornerMD: CGFloat = 12
    static let cornerLG: CGFloat = 16
    static let springSnappy: Animation = .spring(response: 0.24, dampingFraction: 0.84)
    static let springSmooth: Animation = .spring(response: 0.30, dampingFraction: 0.86)
}

// MARK: - Vela Origami Wing-Sail Emblem (13 Facets from docs/brand/vela-logo.svg)

/// Crisp SwiftUI `Canvas` rendering of Vela's 13-facet origami wing-sail on `#052028` squircle.
struct VelaEmblemView: View {
    var size: CGFloat = 24

    private struct PolygonFacet {
        let points: [(CGFloat, CGFloat)]
        let hex: UInt32
    }

    // Exact coordinates from `docs/brand/vela-logo.svg` (1024x1024 master; squircle box 100..924)
    private static let polygons: [PolygonFacet] = [
        // Backing silhouettes eliminate subpixel hairline seams between adjacent triangles
        PolygonFacet(
            points: [(420, 178), (624, 354), (754, 536), (650, 672), (488, 636), (334, 622), (404, 376)],
            hex: 0x17C2D6
        ),
        PolygonFacet(
            points: [(224, 718), (534, 728), (804, 686), (706, 784), (580, 814), (348, 822)],
            hex: 0x0E88A1
        ),
        // 9 sail origami facets
        PolygonFacet(points: [(420, 178), (518, 412), (404, 376)], hex: 0xB4FAFF),
        PolygonFacet(points: [(420, 178), (624, 354), (518, 412)], hex: 0x50E5F2),
        PolygonFacet(points: [(404, 376), (518, 412), (334, 622)], hex: 0x7AF0FA),
        PolygonFacet(points: [(518, 412), (560, 548), (334, 622)], hex: 0x2AD1E3),
        PolygonFacet(points: [(518, 412), (624, 354), (560, 548)], hex: 0x17B5CA),
        PolygonFacet(points: [(624, 354), (754, 536), (560, 548)], hex: 0x0F91AB),
        PolygonFacet(points: [(334, 622), (560, 548), (488, 636)], hex: 0x159FB8),
        PolygonFacet(points: [(488, 636), (560, 548), (650, 672)], hex: 0x0D7991),
        PolygonFacet(points: [(560, 548), (754, 536), (650, 672)], hex: 0x085970),
        // 4 hull/foil facets
        PolygonFacet(points: [(224, 718), (534, 728), (348, 822)], hex: 0x6CEBF7),
        PolygonFacet(points: [(534, 728), (580, 814), (348, 822)], hex: 0x1CB8CE),
        PolygonFacet(points: [(534, 728), (804, 686), (580, 814)], hex: 0x118CA6),
        PolygonFacet(points: [(804, 686), (706, 784), (580, 814)], hex: 0x08576E),
    ]

    var body: some View {
        Canvas { context, canvasSize in
            let side = min(canvasSize.width, canvasSize.height)
            let rect = CGRect(x: 0, y: 0, width: side, height: side)
            let squircle = Path(roundedRect: rect, cornerRadius: side * 0.225, style: .continuous)
            context.fill(squircle, with: .color(Color(hex: 0x052028)))

            let origin: CGFloat = 100
            let span: CGFloat = 824
            let scale = side / span

            for poly in Self.polygons {
                var path = Path()
                for (index, pt) in poly.points.enumerated() {
                    let mapped = CGPoint(x: (pt.0 - origin) * scale, y: (pt.1 - origin) * scale)
                    if index == 0 {
                        path.move(to: mapped)
                    } else {
                        path.addLine(to: mapped)
                    }
                }
                path.closeSubpath()
                context.fill(path, with: .color(Color(hex: poly.hex)))
            }
        }
        .frame(width: size, height: size)
        .accessibilityLabel("Vela")
    }
}

// MARK: - Editorial Components

struct VelaSectionHeader: View {
    @Environment(\.colorScheme) private var colorScheme
    let kicker: String
    let title: String
    let description: String

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(kicker.uppercased())
                .font(.system(size: 10, weight: .semibold))
                .tracking(1.3)
                .foregroundStyle(palette.inkTertiary)
            Text(title)
                .font(.system(size: 20, weight: .bold))
                .foregroundStyle(palette.inkPrimary)
                .accessibilityAddTraits(.isHeader)
            Text(description)
                .font(.system(size: 12))
                .foregroundStyle(palette.inkSecondary)
                .fixedSize(horizontal: false, vertical: true)
                .lineSpacing(2)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.bottom, 2)
    }
}

struct VelaEditorialCard<Trailing: View, Content: View>: View {
    @Environment(\.colorScheme) private var colorScheme
    let title: String?
    let icon: String?
    let padding: CGFloat
    let trailing: Trailing
    let content: Content

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    init(
        title: String? = nil,
        icon: String? = nil,
        padding: CGFloat = 14,
        @ViewBuilder trailing: () -> Trailing,
        @ViewBuilder content: () -> Content
    ) {
        self.title = title
        self.icon = icon
        self.padding = padding
        self.trailing = trailing()
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let title {
                HStack(spacing: 6) {
                    if let icon {
                        Image(systemName: icon)
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(palette.accent)
                            .accessibilityHidden(true)
                    }
                    Text(title)
                        .font(.system(size: 11, weight: .semibold))
                        .tracking(0.5)
                        .foregroundStyle(palette.inkTertiary)
                        .accessibilityAddTraits(.isHeader)
                    Spacer(minLength: 6)
                    trailing
                }
            }
            content
        }
        .padding(padding)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: VelaTheme.cornerLG, style: .continuous)
                .fill(palette.cardBg)
        )
        .overlay(
            RoundedRectangle(cornerRadius: VelaTheme.cornerLG, style: .continuous)
                .strokeBorder(palette.cardBorder, lineWidth: 1)
                .allowsHitTesting(false)
        )
    }
}

extension VelaEditorialCard where Trailing == EmptyView {
    init(
        title: String? = nil,
        icon: String? = nil,
        padding: CGFloat = 14,
        @ViewBuilder content: () -> Content
    ) {
        self.init(title: title, icon: icon, padding: padding, trailing: { EmptyView() }, content: content)
    }
}

enum VelaStatusTone {
    case accent
    case green
    case amber
    case red
    case neutral
}

struct VelaStatusPill: View {
    @Environment(\.colorScheme) private var colorScheme
    let text: String
    let tone: VelaStatusTone
    var icon: String? = nil
    var showDot: Bool = false

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    private var foreground: Color {
        switch tone {
        case .accent: return palette.accent
        case .green: return palette.green
        case .amber: return palette.amber
        case .red: return palette.red
        case .neutral: return palette.inkSecondary
        }
    }

    private var background: Color {
        switch tone {
        case .accent: return palette.accentSoft
        case .green: return palette.greenSoft
        case .amber: return palette.amberSoft
        case .red: return palette.redSoft
        case .neutral: return palette.wellBg
        }
    }

    var body: some View {
        HStack(spacing: 4.5) {
            if showDot {
                Circle()
                    .fill(foreground)
                    .frame(width: 5.5, height: 5.5)
            } else if let icon {
                Image(systemName: icon)
                    .font(.system(size: 9.5, weight: .semibold))
                    .foregroundStyle(foreground)
            }
            Text(text)
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(foreground)
                .lineLimit(1)
        }
        .padding(.horizontal, 7.5)
        .padding(.vertical, 3)
        .background(background, in: Capsule(style: .continuous))
    }
}

struct VelaHairline: View {
    @Environment(\.colorScheme) private var colorScheme
    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        Rectangle()
            .fill(palette.hairline)
            .frame(height: 1)
    }
}

struct VelaSwitch: View {
    @Environment(\.colorScheme) private var colorScheme
    @Binding var isOn: Bool
    var disabled: Bool = false

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        Button {
            guard !disabled else { return }
            withAnimation(VelaTheme.springSnappy) {
                isOn.toggle()
            }
        } label: {
            ZStack(alignment: isOn ? .trailing : .leading) {
                Capsule(style: .continuous)
                    .fill(isOn ? palette.primaryCtaFill : palette.wellBg)
                    .overlay(
                        Capsule(style: .continuous)
                            .strokeBorder(isOn ? Color.clear : palette.wellBorder, lineWidth: 1)
                    )
                    .frame(width: 34, height: 19)

                Circle()
                    .fill(Color.white)
                    .shadow(color: Color.black.opacity(0.18), radius: 1.5, y: 1)
                    .frame(width: 15, height: 15)
                    .padding(2)
            }
            .opacity(disabled ? 0.45 : 1.0)
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .accessibilityAddTraits(.isButton)
        .accessibilityValue(isOn ? VelaAppL10n.string("common.on") : VelaAppL10n.string("common.off"))
    }
}

struct VelaSegmentedPicker<Option: Hashable & Identifiable>: View {
    @Environment(\.colorScheme) private var colorScheme
    let options: [Option]
    @Binding var selection: Option
    let label: (Option) -> String

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options) { option in
                let isSelected = option == selection
                Button {
                    withAnimation(VelaTheme.springSnappy) {
                        selection = option
                    }
                } label: {
                    Text(label(option))
                        .font(.system(size: 11, weight: isSelected ? .semibold : .medium))
                        .foregroundStyle(isSelected ? palette.inkPrimary : palette.inkSecondary)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 4.5)
                        .background(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .fill(isSelected ? palette.cardBg : Color.clear)
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .strokeBorder(isSelected ? palette.cardBorder : Color.clear, lineWidth: 1)
                        )
                }
                .buttonStyle(.plain)
            }
        }
        .padding(2.5)
        .background(palette.wellBg, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(palette.wellBorder, lineWidth: 1)
        )
    }
}

// MARK: - Editorial "用爱和 Gemini 打造" Colophon

struct VelaLoveGeminiColophon: View {
    @Environment(\.colorScheme) private var colorScheme

    static var colophonText: String { VelaAppL10n.string("design.colophon.full") }
    private static let heartRose = Color(red: 0.86, green: 0.33, blue: 0.40)

    private var palette: VelaPalette { VelaPalette(scheme: colorScheme) }

    var body: some View {
        let parts = Self.colophonText.components(separatedBy: "Gemini")
        let prefix = parts.first?.trimmingCharacters(in: .whitespaces) ?? ""
        let suffix = parts.count > 1 ? parts[1].trimmingCharacters(in: .whitespaces) : ""
        return HStack {
            Spacer(minLength: 0)
            HStack(spacing: 6) {
                Image(systemName: "heart.fill")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(Self.heartRose)
                HStack(spacing: 3.5) {
                    if !prefix.isEmpty {
                        Text(prefix)
                            .foregroundStyle(palette.inkSecondary)
                    }
                    Text("Gemini")
                        .fontWeight(.semibold)
                        .foregroundStyle(palette.amber)
                    if !suffix.isEmpty {
                        Text(suffix)
                            .foregroundStyle(palette.inkSecondary)
                    }
                }
                Image(systemName: "sparkles")
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(palette.amber.opacity(0.85))
            }
            .font(.system(size: 11.5, weight: .medium))
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .background(
                Capsule(style: .continuous)
                    .fill(
                        LinearGradient(
                            colors: [
                                Self.heartRose.opacity(0.08),
                                palette.amber.opacity(0.09),
                            ],
                            startPoint: .leading,
                            endPoint: .trailing
                        )
                    )
            )
            .overlay(
                Capsule(style: .continuous)
                    .strokeBorder(palette.wellBorder, lineWidth: 1)
            )
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(Self.colophonText)
            .accessibilityIdentifier("vela.about.colophon")
            Spacer(minLength: 0)
        }
    }
}
