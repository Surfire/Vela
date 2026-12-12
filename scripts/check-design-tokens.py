#!/usr/bin/env python3
"""Validate docs/brand/design-tokens.json WCAG AA (>= 4.5:1) contrast (including CTAs & RGBA soft pills)
and cross-platform token parity across macOS SwiftUI, Windows CSS, Android Compose, and Web CSS."""

from __future__ import annotations

import json
from pathlib import Path
import re
import sys

HEX_COLOR_RE = re.compile(r"^#([0-9A-Fa-f]{6})$")
RGBA_COLOR_RE = re.compile(
    r"^rgba\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*([0-9]*\.?[0-9]+)\s*\)$"
)
MIN_CONTRAST_AA = 4.5


def parse_hex_rgb(color: str) -> tuple[float, float, float]:
    m = HEX_COLOR_RE.fullmatch(color.strip())
    if not m:
        raise ValueError(f"Expected 6-digit hex color, got '{color}'")
    raw = m.group(1)
    return (
        int(raw[0:2], 16) / 255.0,
        int(raw[2:4], 16) / 255.0,
        int(raw[4:6], 16) / 255.0,
    )


def composite_rgba_over_hex(rgba: str, base_hex: str) -> str:
    m = RGBA_COLOR_RE.fullmatch(rgba.strip())
    if not m:
        raise ValueError(f"Expected rgba(r,g,b,a), got '{rgba}'")
    fr, fg, fb = int(m.group(1)) / 255.0, int(m.group(2)) / 255.0, int(m.group(3)) / 255.0
    alpha = float(m.group(4))
    br, bg, bb = parse_hex_rgb(base_hex)
    r = round((fr * alpha + br * (1.0 - alpha)) * 255)
    g = round((fg * alpha + bg * (1.0 - alpha)) * 255)
    b = round((fb * alpha + bb * (1.0 - alpha)) * 255)
    return f"#{r:02X}{g:02X}{b:02X}"


def relative_luminance(color: str) -> float:
    def channel(c: float) -> float:
        return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4

    r, g, b = parse_hex_rgb(color)
    return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)


def contrast_ratio(fg: str, bg: str) -> float:
    l1 = relative_luminance(fg)
    l2 = relative_luminance(bg)
    lighter, darker = (l1, l2) if l1 >= l2 else (l2, l1)
    return (lighter + 0.05) / (darker + 0.05)


def hex_to_swift(hex_str: str) -> str:
    return f"0x{hex_str.lstrip('#').upper()}"


def check_platform_parity(root: Path, themes: dict, failures: list[str]) -> int:
    checks = 0
    light = themes["lightEditorial"]
    dark = themes["darkEditorial"]
    oled = themes["sessionOled"]

    def require_substring(rel_path: str, needle: str, label: str, case_insensitive: bool = False) -> None:
        nonlocal checks
        checks += 1
        p = root / rel_path
        if not p.is_file():
            failures.append(f"parity[{label}]: missing file {rel_path}")
            return
        text = p.read_text(encoding="utf-8")
        hay = text.lower() if case_insensitive else text
        sub = needle.lower() if case_insensitive else needle
        if sub not in hay:
            failures.append(f"parity[{label}]: expected '{needle}' in {rel_path}")

    # 1. macOS SwiftUI VelaDesignSystem.swift parity
    swift_path = "macos/Sources/VelaHostApp/VelaDesignSystem.swift"
    require_substring(
        swift_path,
        f"var accent: Color {{ isDark ? Color(hex: {hex_to_swift(dark['accent']['primary'])}) : Color(hex: {hex_to_swift(light['accent']['primary'])}) }}",
        "macOS.palette.accent",
    )
    require_substring(
        swift_path,
        f"var primaryCtaFill: Color {{ isDark ? Color(hex: {hex_to_swift(dark['cta']['bg'])}) : Color(hex: {hex_to_swift(light['cta']['bg'])}) }}",
        "macOS.palette.primaryCtaFill",
    )
    require_substring(
        swift_path,
        f"var primaryCtaInk: Color {{ isDark ? Color(hex: {hex_to_swift(dark['cta']['ink'])}) : Color.white }}",
        "macOS.palette.primaryCtaInk",
    )
    require_substring(
        swift_path,
        f"var green: Color {{ isDark ? Color(hex: {hex_to_swift(dark['semantic']['success'])}) : Color(hex: {hex_to_swift(light['semantic']['success'])}) }}",
        "macOS.palette.green",
    )
    require_substring(
        swift_path,
        f"var amber: Color {{ isDark ? Color(hex: {hex_to_swift(dark['semantic']['warning'])}) : Color(hex: {hex_to_swift(light['semantic']['warning'])}) }}",
        "macOS.palette.amber",
    )
    require_substring(
        swift_path,
        f"var red: Color {{ isDark ? Color(hex: {hex_to_swift(dark['semantic']['danger'])}) : Color(hex: {hex_to_swift(light['semantic']['danger'])}) }}",
        "macOS.palette.red",
    )

    # Guard against white text hardcoded onto primaryCtaFill in macOS SwiftUI views
    white_on_cta_re = re.compile(r"\.foregroundStyle\(\s*\.white\s*\)(?:[^}]{0,220})\.background\(\s*palette\.primaryCtaFill")
    for swift_rel in (
        "macos/Sources/VelaHostApp/VelaMenuBarApp.swift",
        "macos/Sources/VelaHostApp/VelaSettingsWindow.swift",
        "macos/Sources/VelaHostApp/VelaDesktopViewerWindow.swift",
    ):
        checks += 1
        src = (root / swift_rel).read_text(encoding="utf-8")
        if white_on_cta_re.search(src):
            failures.append(f"parity[{swift_rel}]: found .foregroundStyle(.white) paired with palette.primaryCtaFill (use palette.primaryCtaInk)")

    # 2. Windows WebView2 UI CSS parity
    win_css = "windows/ui/styles.css"
    for label, prop in (
        ("win.light.accent", f"--accent: {light['accent']['primary']};"),
        ("win.light.cta-bg", f"--cta-bg: {light['cta']['bg']};"),
        ("win.light.cta-ink", f"--cta-ink: {light['cta']['ink']};"),
        ("win.light.green", f"--green: {light['semantic']['success']};"),
        ("win.light.amber", f"--amber: {light['semantic']['warning']};"),
        ("win.light.red", f"--red: {light['semantic']['danger']};"),
        ("win.dark.cta-bg", f"--cta-bg: {dark['cta']['bg']};"),
        ("win.dark.cta-ink", f"--cta-ink: {dark['cta']['ink']};"),
        ("win.dark.amber", f"--amber: {dark['semantic']['warning']};"),
        ("win.dark.red", f"--red: {dark['semantic']['danger']};"),
        ("win.btn.primary", ".btn.primary { background: var(--cta-bg); color: var(--cta-ink); }"),
    ):
        require_substring(win_css, prop, label, case_insensitive=True)

    # 3. Website CSS parity
    site_css = "site/styles.css"
    for label, prop in (
        ("site.light.accent", f"--accent: {light['accent']['primary']};"),
        ("site.light.cta-bg", f"--cta-bg: {light['cta']['bg']};"),
        ("site.light.cta-ink", f"--cta-ink: {light['cta']['ink']};"),
        ("site.light.green", f"--green: {light['semantic']['success']};"),
        ("site.light.amber", f"--amber: {light['semantic']['warning']};"),
        ("site.light.red", f"--red: {light['semantic']['danger']};"),
        ("site.dark.cta-bg", f"--cta-bg: {dark['cta']['bg']};"),
        ("site.dark.cta-ink", f"--cta-ink: {dark['cta']['ink']};"),
    ):
        require_substring(site_css, prop, label, case_insensitive=True)

    # 4. Android Compose parity
    android_ds = "android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt"
    require_substring(
        android_ds,
        f"val OnAccent = Color(0xFF{oled['inks']['onAccent'].lstrip('#').upper()})",
        "android.OnAccent",
    )
    require_substring(android_ds, "onSecondary = VelaColors.OnAccent", "android.darkColorScheme.onSecondary")
    checks += 1
    android_main = (root / "android/app/src/main/java/app/vela/android/MainActivity.kt").read_text(encoding="utf-8")
    if re.search(r"containerColor\s*=\s*VelaColors\.ConnectedGreen[\s\S]{0,240}color\s*=\s*Color\.White", android_main):
        failures.append("parity[MainActivity.kt]: found Color.White text over ConnectedGreen button (2.02:1 < 4.5:1)")

    return checks


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    spec_path = root / "docs/brand/design-tokens.json"
    if not spec_path.is_file():
        print(f"ERROR: Missing design token spec: {spec_path}", file=sys.stderr)
        return 1

    try:
        data = json.loads(spec_path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        print(f"ERROR: Invalid JSON in {spec_path}: {exc}", file=sys.stderr)
        return 1

    required_top = ("version", "themes", "radii", "spacing", "typography", "motion")
    missing_top = [k for k in required_top if k not in data]
    if missing_top:
        print(f"ERROR: Missing top-level keys in design-tokens.json: {missing_top}", file=sys.stderr)
        return 1

    themes = data["themes"]
    required_themes = ("lightEditorial", "darkEditorial", "sessionOled")
    missing_themes = [t for t in required_themes if t not in themes]
    if missing_themes:
        print(f"ERROR: Missing required themes: {missing_themes}", file=sys.stderr)
        return 1

    failures: list[str] = []
    checked = 0

    def check_pair(label: str, fg: str, bg: str) -> None:
        nonlocal checked
        ratio = contrast_ratio(fg, bg)
        checked += 1
        if ratio < MIN_CONTRAST_AA:
            failures.append(f"{label} ({fg} on {bg}) contrast {ratio:.2f}:1 < {MIN_CONTRAST_AA:.1f}:1")

    for theme_name in required_themes:
        theme = themes[theme_name]
        surfaces: dict[str, str] = theme.get("surfaces", {})
        inks: dict[str, str] = theme.get("inks", {})
        cta: dict[str, str] = theme.get("cta", {})
        accent: dict[str, str] = theme.get("accent", {})
        semantic: dict[str, str] = theme.get("semantic", {})

        primary_surfaces = {k: v for k, v in surfaces.items() if k in ("canvas", "card")}
        if len(primary_surfaces) < 2:
            failures.append(f"{theme_name}: must define 'canvas' and 'card' surfaces")
            continue

        all_text_surfaces = {k: v for k, v in surfaces.items() if k in ("canvas", "card", "well", "sidebar")}

        # 1. Primary, secondary, muted inks against canvas, card, well, sidebar
        for ink_name in ("primary", "secondary", "muted"):
            fg = inks.get(ink_name)
            if not fg:
                failures.append(f"{theme_name}: missing ink '{ink_name}'")
                continue
            for surf_name, bg in all_text_surfaces.items():
                check_pair(f"{theme_name}: ink.{ink_name} on surfaces.{surf_name}", fg, bg)

        # 2. Primary CTA button contrast (normal + hover) & inks.onAccent
        for field in ("bg", "hover", "ink"):
            if field not in cta:
                failures.append(f"{theme_name}: missing cta.{field}")
        if "bg" in cta and "ink" in cta:
            check_pair(f"{theme_name}: cta.ink on cta.bg", cta["ink"], cta["bg"])
        if "hover" in cta and "ink" in cta:
            check_pair(f"{theme_name}: cta.ink on cta.hover", cta["ink"], cta["hover"])
        if "onAccent" in inks and "bg" in cta:
            check_pair(f"{theme_name}: inks.onAccent on cta.bg", inks["onAccent"], cta["bg"])

        # 3. Primary accent text contrast against surfaces & soft pill over card
        accent_primary = accent.get("primary")
        if accent_primary:
            for surf_name, bg in all_text_surfaces.items():
                check_pair(f"{theme_name}: accent.primary on surfaces.{surf_name}", accent_primary, bg)
            if "soft" in accent:
                blended = composite_rgba_over_hex(accent["soft"], surfaces["card"])
                check_pair(f"{theme_name}: accent.primary on accent.soft/card", accent_primary, blended)

        # 4. Semantic status colors against surfaces & their alpha-composited soft pills over card
        for sem_name in ("success", "warning", "danger"):
            fg = semantic.get(sem_name)
            if not fg:
                failures.append(f"{theme_name}: missing semantic '{sem_name}'")
                continue
            for surf_name, bg in all_text_surfaces.items():
                check_pair(f"{theme_name}: semantic.{sem_name} on surfaces.{surf_name}", fg, bg)
            soft_key = f"{sem_name}Soft"
            if soft_key in semantic:
                blended = composite_rgba_over_hex(semantic[soft_key], surfaces["card"])
                check_pair(f"{theme_name}: semantic.{sem_name} on semantic.{soft_key}/card", fg, blended)

    # 5. Standard integer font weights
    weights = data.get("typography", {}).get("weights", {})
    for w_name, w_val in weights.items():
        if not isinstance(w_val, int) or w_val % 100 != 0:
            failures.append(f"typography.weights.{w_name} ({w_val}) must be a standard multiple of 100")

    # 6. Cross-platform source code token parity
    parity_checks = check_platform_parity(root, themes, failures)

    if failures:
        print("ERROR: Design token validation failed:", file=sys.stderr)
        for item in failures:
            print(f"  - {item}", file=sys.stderr)
        return 1

    print(
        f"[vela] Design tokens valid (v{data['version']}, {len(required_themes)} themes, "
        f"{checked} WCAG AA >= {MIN_CONTRAST_AA:.1f}:1 pairs + {parity_checks} cross-platform parity checks passed)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
