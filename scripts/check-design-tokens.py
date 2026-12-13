#!/usr/bin/env python3
"""Validate docs/brand/design-tokens.json WCAG AA (>= 4.5:1) contrast AND cross-platform hex color parity.

Checks:
1. Canonical schema & WCAG AA (>= 4.5:1) contrast pairs in docs/brand/design-tokens.json.
2. Exact hex color parity across:
   - site/styles.css (lightEditorial + darkEditorial)
   - macos/Sources/VelaHostApp/VelaDesignSystem.swift (VelaPalette + VelaTheme)
   - windows/ui/styles.css (lightEditorial + darkEditorial)
   - android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt (sessionOled)
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import sys
import tempfile


HEX_COLOR_RE = re.compile(r"^#([0-9A-Fa-f]{6})$")
CSS_VAR_HEX_RE = re.compile(r"(--[a-z0-9-]+)\s*:\s*(#[0-9A-Fa-f]{6})\s*;")
MIN_CONTRAST_AA = 4.5


def normalize_hex(value: str) -> str:
    m = HEX_COLOR_RE.fullmatch(value.strip())
    if not m:
        raise ValueError(f"Expected 6-digit hex color, got '{value}'")
    return f"#{m.group(1).upper()}"


def parse_hex_rgb(color: str) -> tuple[float, float, float]:
    norm = normalize_hex(color)
    raw = norm[1:]
    return (
        int(raw[0:2], 16) / 255.0,
        int(raw[2:4], 16) / 255.0,
        int(raw[4:6], 16) / 255.0,
    )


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


def _strip_c_comments(text: str) -> str:
    return re.sub(r"/\*.*?\*/", "", text, flags=re.DOTALL)


def _extract_brace_block(text: str, start_brace_idx: int) -> str:
    assert text[start_brace_idx] == "{"
    depth = 0
    for idx in range(start_brace_idx, len(text)):
        ch = text[idx]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return text[start_brace_idx + 1 : idx]
    raise ValueError("Unclosed '{' block while parsing source file")


def _extract_named_block(text: str, header_pattern: str) -> str:
    m = re.search(header_pattern, text)
    if not m:
        raise ValueError(f"Could not find block matching pattern: {header_pattern}")
    brace_idx = text.find("{", m.end() - 1)
    if brace_idx == -1:
        raise ValueError(f"Missing '{{' after pattern: {header_pattern}")
    return _extract_brace_block(text, brace_idx)


def _parse_css_vars(block: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for name, hex_val in CSS_VAR_HEX_RE.findall(block):
        out[name] = hex_val.upper()
    return out


def _check_expected(
    failures: list[str],
    context: str,
    actual_map: dict[str, str],
    expected_map: dict[str, str | tuple[str, ...]],
) -> int:
    checked = 0
    for key, expected in expected_map.items():
        checked += 1
        actual = actual_map.get(key)
        if actual is None:
            failures.append(f"{context}: missing token '{key}'")
            continue
        allowed = (
            tuple(normalize_hex(v) for v in expected)
            if isinstance(expected, tuple)
            else (normalize_hex(expected),)
        )
        if actual.upper() not in allowed:
            exp_desc = " or ".join(allowed)
            failures.append(f"{context}: '{key}' is {actual.upper()}, expected {exp_desc}")
    return checked


def _check_site_styles(root: Path, themes: dict, failures: list[str]) -> int:
    path = root / "site/styles.css"
    if not path.is_file():
        failures.append(f"Missing platform CSS file: {path}")
        return 0
    text = _strip_c_comments(path.read_text(encoding="utf-8"))

    light = themes["lightEditorial"]
    dark = themes["darkEditorial"]

    light_expected = {
        "--bg": light["surfaces"]["canvas"],
        "--bg-alt": light["surfaces"]["canvasAlt"],
        "--surface": light["surfaces"]["card"],
        "--well": light["surfaces"]["well"],
        "--ink": light["inks"]["primary"],
        "--ink-2": light["inks"]["secondary"],
        "--ink-3": light["inks"]["muted"],
        "--accent": light["accent"]["primary"],
        "--accent-bright": light["accent"]["bright"],
        "--cta-bg": light["accent"]["primary"],
        "--cta-hover": light["accent"]["hover"],
        "--cta-ink": light["inks"]["onAccent"],
        "--green": light["semantic"]["success"],
        "--amber": light["semantic"]["warning"],
        "--red": light["semantic"]["danger"],
    }
    dark_expected = {
        "--bg": dark["surfaces"]["canvas"],
        "--bg-alt": dark["surfaces"]["canvasAlt"],
        "--surface": dark["surfaces"]["card"],
        "--well": dark["surfaces"]["well"],
        "--ink": dark["inks"]["primary"],
        "--ink-2": dark["inks"]["secondary"],
        "--ink-3": dark["inks"]["muted"],
        "--accent": dark["accent"]["primary"],
        "--accent-bright": dark["accent"]["deep"],
        "--cta-bg": dark["accent"]["deep"],
        "--cta-hover": dark["accent"]["hover"],
        "--cta-ink": dark["inks"]["onAccent"],
        "--green": dark["semantic"]["success"],
        "--amber": dark["semantic"]["warning"],
        "--red": dark["semantic"]["danger"],
    }

    checked = 0
    try:
        root_block = _extract_named_block(text, r"(?:^|\n)\s*:root\s*\{")
        checked += _check_expected(
            failures, "site/styles.css (:root lightEditorial)", _parse_css_vars(root_block), light_expected
        )
    except ValueError as exc:
        failures.append(f"site/styles.css: {exc}")

    try:
        media_block = _extract_named_block(text, r"@media\s*\(\s*prefers-color-scheme\s*:\s*dark\s*\)\s*\{")
        media_inner = _extract_named_block(media_block, r'html:not\(\[data-theme="light"\]\)\s*\{')
        checked += _check_expected(
            failures,
            "site/styles.css (@media dark darkEditorial)",
            _parse_css_vars(media_inner),
            dark_expected,
        )
    except ValueError as exc:
        failures.append(f"site/styles.css (@media dark): {exc}")

    try:
        explicit_dark = _extract_named_block(text, r'(?:^|\n)\s*html\[data-theme="dark"\]\s*\{')
        checked += _check_expected(
            failures,
            "site/styles.css (html[data-theme=dark] darkEditorial)",
            _parse_css_vars(explicit_dark),
            dark_expected,
        )
    except ValueError as exc:
        failures.append(f"site/styles.css (html[data-theme=dark]): {exc}")

    return checked


def _check_windows_styles(root: Path, themes: dict, failures: list[str]) -> int:
    path = root / "windows/ui/styles.css"
    if not path.is_file():
        failures.append(f"Missing platform CSS file: {path}")
        return 0
    text = _strip_c_comments(path.read_text(encoding="utf-8"))

    light = themes["lightEditorial"]
    dark = themes["darkEditorial"]

    light_expected: dict[str, str | tuple[str, ...]] = {
        "--canvas-bg": light["surfaces"]["canvas"],
        "--card-bg": light["surfaces"]["card"],
        "--well-bg": light["surfaces"]["well"],
        "--text": light["inks"]["primary"],
        "--text-secondary": light["inks"]["secondary"],
        "--text-muted": light["inks"]["muted"],
        "--accent": (light["accent"]["primary"], light["accent"]["bright"]),
        "--cta-bg": light["accent"]["primary"],
        "--green": light["semantic"]["success"],
        "--amber": light["semantic"]["warning"],
        "--red": light["semantic"]["danger"],
    }
    dark_expected: dict[str, str | tuple[str, ...]] = {
        "--canvas-bg": dark["surfaces"]["canvas"],
        "--card-bg": dark["surfaces"]["card"],
        "--well-bg": dark["surfaces"]["well"],
        "--text": dark["inks"]["primary"],
        "--text-secondary": dark["inks"]["secondary"],
        "--text-muted": dark["inks"]["muted"],
        "--accent": dark["accent"]["primary"],
        "--cta-bg": dark["accent"]["deep"],
        "--green": dark["semantic"]["success"],
        "--amber": dark["semantic"]["warning"],
        "--red": dark["semantic"]["danger"],
    }

    checked = 0
    try:
        root_block = _extract_named_block(text, r"(?:^|\n)\s*:root\s*\{")
        checked += _check_expected(
            failures, "windows/ui/styles.css (:root lightEditorial)", _parse_css_vars(root_block), light_expected
        )
    except ValueError as exc:
        failures.append(f"windows/ui/styles.css: {exc}")

    try:
        media_block = _extract_named_block(text, r"@media\s*\(\s*prefers-color-scheme\s*:\s*dark\s*\)\s*\{")
        dark_root = _extract_named_block(media_block, r":root\s*\{")
        checked += _check_expected(
            failures,
            "windows/ui/styles.css (@media dark darkEditorial)",
            _parse_css_vars(dark_root),
            dark_expected,
        )
    except ValueError as exc:
        failures.append(f"windows/ui/styles.css (@media dark): {exc}")

    return checked


def _check_macos_swift(root: Path, themes: dict, failures: list[str]) -> int:
    path = root / "macos/Sources/VelaHostApp/VelaDesignSystem.swift"
    if not path.is_file():
        failures.append(f"Missing platform Swift design system: {path}")
        return 0
    text = path.read_text(encoding="utf-8")

    light = themes["lightEditorial"]
    dark = themes["darkEditorial"]

    light_expected: dict[str, str | tuple[str, ...]] = {
        "canvasBg": light["surfaces"]["canvas"],
        "cardBg": light["surfaces"]["card"],
        "wellBg": light["surfaces"]["well"],
        "inkPrimary": light["inks"]["primary"],
        "inkSecondary": light["inks"]["secondary"],
        "inkTertiary": light["inks"]["muted"],
        "accent": (light["accent"]["primary"], light["accent"]["bright"]),
        "primaryCtaFill": light["accent"]["primary"],
        "green": light["semantic"]["success"],
        "amber": light["semantic"]["warning"],
        "red": light["semantic"]["danger"],
    }
    dark_expected: dict[str, str | tuple[str, ...]] = {
        "canvasBg": dark["surfaces"]["canvas"],
        "cardBg": dark["surfaces"]["card"],
        "wellBg": dark["surfaces"]["well"],
        "inkPrimary": dark["inks"]["primary"],
        "inkSecondary": dark["inks"]["secondary"],
        "inkTertiary": dark["inks"]["muted"],
        "accent": dark["accent"]["primary"],
        "primaryCtaFill": dark["accent"]["deep"],
        "green": dark["semantic"]["success"],
        "amber": dark["semantic"]["warning"],
        "red": dark["semantic"]["danger"],
    }

    checked = 0
    # 1. struct VelaPalette
    try:
        palette_block = _extract_named_block(text, r"\bstruct\s+VelaPalette\s*\{")
        palette_light: dict[str, str] = {}
        palette_dark: dict[str, str] = {}
        for m in re.finditer(
            r"\bvar\s+(\w+)\s*:\s*Color\s*\{\s*isDark\s*\?\s*Color\(\s*hex:\s*0x([0-9A-Fa-f]{6})(?:\s*,\s*opacity:\s*[^)]+)?\s*\)\s*:\s*Color\(\s*hex:\s*0x([0-9A-Fa-f]{6})(?:\s*,\s*opacity:\s*[^)]+)?\s*\)\s*\}",
            palette_block,
        ):
            name, dark_hex, light_hex = m.group(1), f"#{m.group(2).upper()}", f"#{m.group(3).upper()}"
            palette_dark[name] = dark_hex
            palette_light[name] = light_hex
        checked += _check_expected(
            failures, "VelaDesignSystem.swift (VelaPalette light)", palette_light, light_expected
        )
        checked += _check_expected(
            failures, "VelaDesignSystem.swift (VelaPalette dark)", palette_dark, dark_expected
        )
        # If *Soft tokens use literal Color(hex:), verify their base hex matches semantic tokens too.
        for soft_name, sem_key in (("greenSoft", "success"), ("amberSoft", "warning"), ("redSoft", "danger")):
            if soft_name in palette_light:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaPalette light soft)",
                    palette_light,
                    {soft_name: light["semantic"][sem_key]},
                )
            if soft_name in palette_dark:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaPalette dark soft)",
                    palette_dark,
                    {soft_name: dark["semantic"][sem_key]},
                )
    except ValueError as exc:
        failures.append(f"VelaDesignSystem.swift (VelaPalette): {exc}")

    # 2. enum VelaTheme
    try:
        theme_block = _extract_named_block(text, r"\benum\s+VelaTheme\s*\{")
        theme_light: dict[str, str] = {}
        theme_dark: dict[str, str] = {}
        for m in re.finditer(
            r"\bstatic\s+let\s+(\w+)\s*=\s*dynamic\(\s*light:\s*0x([0-9A-Fa-f]{6})(?:\s*,\s*lightAlpha:\s*[^,]+)?\s*,\s*dark:\s*0x([0-9A-Fa-f]{6})(?:\s*,\s*darkAlpha:\s*[^)]+)?\s*\)",
            theme_block,
        ):
            name, light_hex, dark_hex = m.group(1), f"#{m.group(2).upper()}", f"#{m.group(3).upper()}"
            theme_light[name] = light_hex
            theme_dark[name] = dark_hex
        checked += _check_expected(
            failures, "VelaDesignSystem.swift (VelaTheme light)", theme_light, light_expected
        )
        checked += _check_expected(
            failures, "VelaDesignSystem.swift (VelaTheme dark)", theme_dark, dark_expected
        )
        for soft_name, sem_key in (("greenSoft", "success"), ("amberSoft", "warning"), ("redSoft", "danger")):
            if soft_name in theme_light:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaTheme light soft)",
                    theme_light,
                    {soft_name: light["semantic"][sem_key]},
                )
            if soft_name in theme_dark:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaTheme dark soft)",
                    theme_dark,
                    {soft_name: dark["semantic"][sem_key]},
                )
    except ValueError as exc:
        failures.append(f"VelaDesignSystem.swift (VelaTheme): {exc}")

    return checked


def _check_android_kotlin(root: Path, themes: dict, failures: list[str]) -> int:
    path = root / "android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt"
    if not path.is_file():
        failures.append(f"Missing platform Kotlin design system: {path}")
        return 0
    text = path.read_text(encoding="utf-8")

    oled = themes["sessionOled"]
    oled_expected = {
        "OledBlack": oled["surfaces"]["canvas"],
        "CardSurface": oled["surfaces"]["card"],
        "ElevatedSurface": oled["surfaces"]["well"],
        "AccentCyan": oled["accent"]["primary"],
        "AccentTeal": oled["accent"]["deep"],
        "OnAccent": oled["inks"]["onAccent"],
        "ConnectedGreen": oled["semantic"]["success"],
        "WarningAmber": oled["semantic"]["warning"],
        "DestructiveRed": oled["semantic"]["danger"],
        "TextPrimary": oled["inks"]["primary"],
        "TextSecondary": oled["inks"]["secondary"],
        "TextTertiary": oled["inks"]["muted"],
    }

    checked = 0
    try:
        colors_block = _extract_named_block(text, r"\bobject\s+VelaColors\s*\{")
        actual: dict[str, str] = {}
        for m in re.finditer(r"\bval\s+(\w+)\s*=\s*Color\(\s*0x([0-9A-Fa-f]{8})\s*\)", colors_block):
            name, argb = m.group(1), m.group(2).upper()
            if argb.startswith("FF"):
                actual[name] = f"#{argb[2:]}"
        checked += _check_expected(
            failures, "VelaDesignSystem.kt (VelaColors sessionOled)", actual, oled_expected
        )
    except ValueError as exc:
        failures.append(f"VelaDesignSystem.kt (VelaColors): {exc}")

    return checked


def validate_design_tokens(root: Path) -> tuple[list[str], str]:
    spec_path = root / "docs/brand/design-tokens.json"
    if not spec_path.is_file():
        return [f"Missing design token spec: {spec_path}"], ""

    try:
        data = json.loads(spec_path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        return [f"Invalid JSON in {spec_path}: {exc}"], ""

    required_top = ("version", "themes", "radii", "spacing", "typography", "motion")
    missing_top = [k for k in required_top if k not in data]
    if missing_top:
        return [f"Missing top-level keys in design-tokens.json: {missing_top}"], ""

    themes = data["themes"]
    required_themes = ("lightEditorial", "darkEditorial", "sessionOled")
    missing_themes = [t for t in required_themes if t not in themes]
    if missing_themes:
        return [f"Missing required themes: {missing_themes}"], ""

    failures: list[str] = []
    contrast_checked = 0

    for theme_name in required_themes:
        theme = themes[theme_name]
        surfaces: dict[str, str] = theme.get("surfaces", {})
        inks: dict[str, str] = theme.get("inks", {})
        accent: dict[str, str] = theme.get("accent", {})
        semantic: dict[str, str] = theme.get("semantic", {})

        primary_surfaces = {k: v for k, v in surfaces.items() if k in ("canvas", "card")}
        if len(primary_surfaces) < 2:
            failures.append(f"{theme_name}: must define 'canvas' and 'card' surfaces")
            continue

        # Check primary, secondary, muted inks against canvas & card
        for ink_name in ("primary", "secondary", "muted"):
            fg = inks.get(ink_name)
            if not fg:
                failures.append(f"{theme_name}: missing ink '{ink_name}'")
                continue
            for surf_name, bg in primary_surfaces.items():
                ratio = contrast_ratio(fg, bg)
                contrast_checked += 1
                if ratio < MIN_CONTRAST_AA:
                    failures.append(
                        f"{theme_name}: ink.{ink_name} ({fg}) on surfaces.{surf_name} ({bg}) "
                        f"contrast {ratio:.2f}:1 < {MIN_CONTRAST_AA:.1f}:1"
                    )

        # Check primary accent text contrast against canvas & card
        accent_primary = accent.get("primary")
        if accent_primary:
            for surf_name, bg in primary_surfaces.items():
                ratio = contrast_ratio(accent_primary, bg)
                contrast_checked += 1
                if ratio < MIN_CONTRAST_AA:
                    failures.append(
                        f"{theme_name}: accent.primary ({accent_primary}) on surfaces.{surf_name} ({bg}) "
                        f"contrast {ratio:.2f}:1 < {MIN_CONTRAST_AA:.1f}:1"
                    )

        # Check semantic status colors against canvas & card
        for sem_name in ("success", "warning", "danger"):
            fg = semantic.get(sem_name)
            if not fg:
                failures.append(f"{theme_name}: missing semantic '{sem_name}'")
                continue
            for surf_name, bg in primary_surfaces.items():
                ratio = contrast_ratio(fg, bg)
                contrast_checked += 1
                if ratio < MIN_CONTRAST_AA:
                    failures.append(
                        f"{theme_name}: semantic.{sem_name} ({fg}) on surfaces.{surf_name} ({bg}) "
                        f"contrast {ratio:.2f}:1 < {MIN_CONTRAST_AA:.1f}:1"
                    )

    # Check standard integer font weights (no fractional 760/720/680)
    weights = data.get("typography", {}).get("weights", {})
    for w_name, w_val in weights.items():
        if not isinstance(w_val, int) or w_val % 100 != 0:
            failures.append(f"typography.weights.{w_name} ({w_val}) must be a standard multiple of 100")

    # Cross-platform hex color parity checks
    parity_checked = 0
    parity_checked += _check_site_styles(root, themes, failures)
    parity_checked += _check_windows_styles(root, themes, failures)
    parity_checked += _check_macos_swift(root, themes, failures)
    parity_checked += _check_android_kotlin(root, themes, failures)

    summary = (
        f"[vela] Design tokens valid (v{data['version']}, {len(required_themes)} themes, "
        f"{contrast_checked} WCAG AA >= {MIN_CONTRAST_AA:.1f}:1 pairs + "
        f"{parity_checked} cross-platform hex checks passed)."
    )
    return failures, summary


def _write_synthetic_token_repo(root: Path, spec_json_text: str) -> None:
    files = {
        "docs/brand/design-tokens.json": spec_json_text,
        "site/styles.css": """
:root {
  --bg: #FAF8F5;
  --bg-alt: #F3EFE8;
  --surface: #FFFFFF;
  --well: #F1EEE8;
  --ink: #1C1917;
  --ink-2: #57534E;
  --ink-3: #6B655F;
  --accent: #0C7C94;
  --accent-bright: #0F91AB;
  --cta-bg: #0C7C94;
  --cta-hover: #08667B;
  --cta-ink: #FFFFFF;
  --green: #1F7A3F;
  --amber: #9A5B00;
  --red: #C42B2B;
}
@media (prefers-color-scheme: dark) {
  html:not([data-theme="light"]) {
    --bg: #1C1C1F;
    --bg-alt: #202024;
    --surface: #232327;
    --well: #2B2B31;
    --ink: #F4F4F6;
    --ink-2: #A9A9B4;
    --ink-3: #92929E;
    --accent: #2AD1E3;
    --accent-bright: #149EB8;
    --cta-bg: #149EB8;
    --cta-hover: #17A4C0;
    --cta-ink: #FFFFFF;
    --green: #52C47B;
    --amber: #F2B645;
    --red: #FF7A7A;
  }
}
html[data-theme="dark"] {
  --bg: #1C1C1F;
  --bg-alt: #202024;
  --surface: #232327;
  --well: #2B2B31;
  --ink: #F4F4F6;
  --ink-2: #A9A9B4;
  --ink-3: #92929E;
  --accent: #2AD1E3;
  --accent-bright: #149EB8;
  --cta-bg: #149EB8;
  --cta-hover: #17A4C0;
  --cta-ink: #FFFFFF;
  --green: #52C47B;
  --amber: #F2B645;
  --red: #FF7A7A;
}
""",
        "windows/ui/styles.css": """
:root {
  --canvas-bg: #faf8f5;
  --card-bg: #ffffff;
  --well-bg: #f1eee8;
  --text: #1c1917;
  --text-secondary: #57534e;
  --text-muted: #6b655f;
  --accent: #0c7c94;
  --cta-bg: #0c7c94;
  --green: #1f7a3f;
  --amber: #9a5b00;
  --red: #c42b2b;
}
@media (prefers-color-scheme: dark) {
  :root {
    --canvas-bg: #1c1c1f;
    --card-bg: #232327;
    --well-bg: #2b2b31;
    --text: #f4f4f6;
    --text-secondary: #a9a9b4;
    --text-muted: #92929e;
    --accent: #2ad1e3;
    --cta-bg: #149eb8;
    --green: #52c47b;
    --amber: #f2b645;
    --red: #ff7a7a;
  }
}
""",
        "macos/Sources/VelaHostApp/VelaDesignSystem.swift": """
struct VelaPalette {
    var canvasBg: Color { isDark ? Color(hex: 0x1C1C1F) : Color(hex: 0xFAF8F5) }
    var cardBg: Color { isDark ? Color(hex: 0x232327) : Color(hex: 0xFFFFFF) }
    var wellBg: Color { isDark ? Color(hex: 0x2B2B31) : Color(hex: 0xF1EEE8) }
    var inkPrimary: Color { isDark ? Color(hex: 0xF4F4F6) : Color(hex: 0x1C1917) }
    var inkSecondary: Color { isDark ? Color(hex: 0xA9A9B4) : Color(hex: 0x57534E) }
    var inkTertiary: Color { isDark ? Color(hex: 0x92929E) : Color(hex: 0x6B655F) }
    var accent: Color { isDark ? Color(hex: 0x2AD1E3) : Color(hex: 0x0F91AB) }
    var primaryCtaFill: Color { isDark ? Color(hex: 0x149EB8) : Color(hex: 0x0C7C94) }
    var green: Color { isDark ? Color(hex: 0x52C47B) : Color(hex: 0x1F7A3F) }
    var greenSoft: Color { isDark ? Color(hex: 0x52C47B, opacity: 0.16) : Color(hex: 0x1F7A3F, opacity: 0.12) }
    var amber: Color { isDark ? Color(hex: 0xF2B645) : Color(hex: 0x9A5B00) }
    var amberSoft: Color { isDark ? Color(hex: 0xF2B645, opacity: 0.17) : Color(hex: 0x9A5B00, opacity: 0.13) }
    var red: Color { isDark ? Color(hex: 0xFF7A7A) : Color(hex: 0xC42B2B) }
    var redSoft: Color { isDark ? Color(hex: 0xFF7A7A, opacity: 0.16) : Color(hex: 0xC42B2B, opacity: 0.12) }
}
enum VelaTheme {
    static let canvasBg = dynamic(light: 0xFAF8F5, dark: 0x1C1C1F)
    static let cardBg = dynamic(light: 0xFFFFFF, dark: 0x232327)
    static let wellBg = dynamic(light: 0xF1EEE8, dark: 0x2B2B31)
    static let inkPrimary = dynamic(light: 0x1C1917, dark: 0xF4F4F6)
    static let inkSecondary = dynamic(light: 0x57534E, dark: 0xA9A9B4)
    static let inkTertiary = dynamic(light: 0x6B655F, dark: 0x92929E)
    static let accent = dynamic(light: 0x0F91AB, dark: 0x2AD1E3)
    static let primaryCtaFill = dynamic(light: 0x0C7C94, dark: 0x149EB8)
    static let green = dynamic(light: 0x1F7A3F, dark: 0x52C47B)
    static let greenSoft = dynamic(light: 0x1F7A3F, lightAlpha: 0.12, dark: 0x52C47B, darkAlpha: 0.16)
    static let amber = dynamic(light: 0x9A5B00, dark: 0xF2B645)
    static let amberSoft = dynamic(light: 0x9A5B00, lightAlpha: 0.13, dark: 0xF2B645, darkAlpha: 0.17)
    static let red = dynamic(light: 0xC42B2B, dark: 0xFF7A7A)
    static let redSoft = dynamic(light: 0xC42B2B, lightAlpha: 0.12, dark: 0xFF7A7A, darkAlpha: 0.16)
}
""",
        "android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt": """
object VelaColors {
    val OledBlack = Color(0xFF000000)
    val CardSurface = Color(0xFF121417)
    val ElevatedSurface = Color(0xFF1B1E23)
    val AccentCyan = Color(0xFF2AD1E3)
    val AccentTeal = Color(0xFF149EB8)
    val OnAccent = Color(0xFF04161B)
    val ConnectedGreen = Color(0xFF4AD67D)
    val WarningAmber = Color(0xFFF5BD4F)
    val DestructiveRed = Color(0xFFFF7575)
    val TextPrimary = Color(0xFFF4F6F8)
    val TextSecondary = Color(0xFFA2A8B0)
    val TextTertiary = Color(0xFF8F96A0)
}
""",
    }
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")


def run_self_test() -> None:
    repo_root = Path(__file__).resolve().parent.parent
    canonical_spec = (repo_root / "docs/brand/design-tokens.json").read_text(encoding="utf-8")

    with tempfile.TemporaryDirectory(prefix="vela-tokens-selftest-") as tmp:
        root = Path(tmp)
        _write_synthetic_token_repo(root, canonical_spec)
        failures, _ = validate_design_tokens(root)
        assert not failures, f"Expected passing synthetic token repo, got: {failures}"

        mutations = [
            ("docs/brand/design-tokens.json", '"warning": "#9A5B00"', '"warning": "#C47B29"'),
            ("site/styles.css", "--amber: #9A5B00;", "--amber: #C47B29;"),
            ("windows/ui/styles.css", "--well-bg: #2b2b31;", "--well-bg: #2a2a2f;"),
            ("macos/Sources/VelaHostApp/VelaDesignSystem.swift", "0xF2B645", "0xE09843"),
            ("android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt", "0xFF121417", "0xFF101418"),
        ]
        for rel, old, new in mutations:
            _write_synthetic_token_repo(root, canonical_spec)
            p = root / rel
            text = p.read_text(encoding="utf-8")
            assert old in text
            p.write_text(text.replace(old, new, 1), encoding="utf-8")
            errs, _ = validate_design_tokens(root)
            assert errs, f"Expected failure when mutating {rel}"

    print("[vela] check-design-tokens.py self-test passed (WCAG AA + 4-platform passing & failing fixtures).")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Validate Vela design tokens WCAG AA contrast and cross-platform hex parity."
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=None,
        help="Optional repository root directory (defaults to parent of scripts/).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in passing and failing synthetic fixture self-tests.",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        run_self_test()
        return 0

    root = args.root.resolve() if args.root else Path(__file__).resolve().parent.parent
    failures, summary = validate_design_tokens(root)
    if failures:
        print("ERROR: Design token validation failed:", file=sys.stderr)
        for item in failures:
            print(f"  - {item}", file=sys.stderr)
        return 1

    print(summary)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
