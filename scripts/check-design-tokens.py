#!/usr/bin/env python3
"""Validate docs/brand/design-tokens.json WCAG AA (>= 4.5:1) contrast (including CTAs & RGBA soft pills)
AND cross-platform exact hex color + UI contrast guard parity.

Checks:
1. Canonical schema & WCAG AA (>= 4.5:1) contrast pairs in docs/brand/design-tokens.json:
   - Primary/secondary/muted inks across canvas, card, well, and sidebar surfaces.
   - Primary CTA (bg/hover vs ink) and inks.onAccent vs cta.bg.
   - Accent primary & semantic colors across all text surfaces AND alpha-composited RGBA soft pills over card.
   - Standard integer typography font weights (multiples of 100).
2. Exact hex color & UI regression parity across all 4 platforms:
   - site/styles.css (:root lightEditorial + @media dark + html[data-theme="dark"] darkEditorial)
   - windows/ui/styles.css (:root lightEditorial + @media dark darkEditorial + .btn.primary var(--cta-ink))
   - macos/Sources/VelaHostApp/VelaDesignSystem.swift (VelaPalette + VelaTheme + *Soft base hex)
     plus macOS SwiftUI view guards against `.foregroundStyle(.white)` over `palette.primaryCtaFill`
   - android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt (VelaColors sessionOled + onSecondary)
     plus MainActivity.kt guard against `Color.White` over `VelaColors.ConnectedGreen`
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
RGBA_COLOR_RE = re.compile(
    r"^rgba\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*([0-9]*\.?[0-9]+)\s*\)$"
)
MIN_CONTRAST_AA = 4.5


def normalize_hex(value: str) -> str:
    m = HEX_COLOR_RE.fullmatch(value.strip())
    if not m:
        raise ValueError(f"Expected 6-digit hex color, got '{value}'")
    return f"#{m.group(1).upper()}"


def hex_to_swift(hex_str: str) -> str:
    return f"0x{normalize_hex(hex_str)[1:]}"


def parse_hex_rgb(color: str) -> tuple[float, float, float]:
    norm = normalize_hex(color)
    raw = norm[1:]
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


def _parse_swift_color_expr(expr: str) -> str | None:
    expr = expr.strip()
    if expr == "Color.white":
        return "#FFFFFF"
    if expr == "Color.black":
        return "#000000"
    m = re.fullmatch(
        r"Color\(\s*hex:\s*0x([0-9A-Fa-f]{6})(?:\s*,\s*opacity:\s*[^)]+)?\s*\)",
        expr,
    )
    if m:
        return f"#{m.group(1).upper()}"
    return None


def _check_site_styles(root: Path, site_themes: dict, failures: list[str]) -> int:
    path = root / "site/styles.css"
    if not path.is_file():
        failures.append(f"Missing platform CSS file: {path}")
        return 0
    text = _strip_c_comments(path.read_text(encoding="utf-8"))

    light = site_themes["webLight"]
    dark = site_themes["webDark"]

    def expected_map(theme: dict) -> dict[str, str]:
        return {
            "--bg": theme["surfaces"]["canvas"],
            "--bg-alt": theme["surfaces"]["canvasAlt"],
            "--surface": theme["surfaces"]["card"],
            "--well": theme["surfaces"]["well"],
            "--ink": theme["inks"]["primary"],
            "--ink-2": theme["inks"]["secondary"],
            "--ink-3": theme["inks"]["muted"],
            "--accent": theme["accent"]["primary"],
            "--cta-bg": theme["cta"]["bg"],
            "--cta-hover": theme["cta"]["hover"],
            "--cta-ink": theme["cta"]["ink"],
            "--win": theme["semantic"]["win"],
            "--win-text": theme["semantic"]["winText"],
            "--warn": theme["semantic"]["warn"],
            "--border": theme["borders"]["subtle"],
            "--border-strong": theme["borders"]["strong"],
        }

    light_expected = expected_map(light)
    dark_expected = expected_map(dark)

    checked = 0
    try:
        root_block = _extract_named_block(text, r"(?:^|\n)\s*:root\s*\{")
        checked += _check_expected(
            failures, "site/styles.css (:root webLight)", _parse_css_vars(root_block), light_expected
        )
    except ValueError as exc:
        failures.append(f"site/styles.css: {exc}")

    try:
        media_block = _extract_named_block(text, r"@media\s*\(\s*prefers-color-scheme\s*:\s*dark\s*\)\s*\{")
        media_inner = _extract_named_block(media_block, r'html:not\(\[data-theme="light"\]\)\s*\{')
        checked += _check_expected(
            failures,
            "site/styles.css (@media dark webDark)",
            _parse_css_vars(media_inner),
            dark_expected,
        )
    except ValueError as exc:
        failures.append(f"site/styles.css (@media dark): {exc}")

    try:
        explicit_dark = _extract_named_block(text, r'(?:^|\n)\s*html\[data-theme="dark"\]\s*\{')
        checked += _check_expected(
            failures,
            "site/styles.css (html[data-theme=dark] webDark)",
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
        "--sidebar-bg": light["surfaces"]["sidebar"],
        "--canvas-bg": light["surfaces"]["canvas"],
        "--card-bg": light["surfaces"]["card"],
        "--well-bg": light["surfaces"]["well"],
        "--text": light["inks"]["primary"],
        "--text-secondary": light["inks"]["secondary"],
        "--text-muted": light["inks"]["muted"],
        "--accent": light["accent"]["primary"],
        "--cta-bg": light["cta"]["bg"],
        "--cta-ink": light["cta"]["ink"],
        "--green": light["semantic"]["success"],
        "--amber": light["semantic"]["warning"],
        "--red": light["semantic"]["danger"],
    }
    dark_expected: dict[str, str | tuple[str, ...]] = {
        "--sidebar-bg": dark["surfaces"]["sidebar"],
        "--canvas-bg": dark["surfaces"]["canvas"],
        "--card-bg": dark["surfaces"]["card"],
        "--well-bg": dark["surfaces"]["well"],
        "--text": dark["inks"]["primary"],
        "--text-secondary": dark["inks"]["secondary"],
        "--text-muted": dark["inks"]["muted"],
        "--accent": dark["accent"]["primary"],
        "--cta-bg": dark["cta"]["bg"],
        "--cta-ink": dark["cta"]["ink"],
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

    # Guard that primary CTA buttons bind color to var(--cta-ink) instead of hardcoded #fff
    checked += 1
    if not re.search(
        r"\.btn\.primary\s*\{\s*background\s*:\s*var\(--cta-bg\)\s*;\s*color\s*:\s*var\(--cta-ink\)\s*;\s*\}",
        text,
        re.IGNORECASE,
    ):
        failures.append(
            "windows/ui/styles.css: expected '.btn.primary { background: var(--cta-bg); color: var(--cta-ink); }'"
        )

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
        "sidebarBg": light["surfaces"]["sidebar"],
        "canvasBg": light["surfaces"]["canvas"],
        "cardBg": light["surfaces"]["card"],
        "wellBg": light["surfaces"]["well"],
        "inkPrimary": light["inks"]["primary"],
        "inkSecondary": light["inks"]["secondary"],
        "inkTertiary": light["inks"]["muted"],
        "accent": light["accent"]["primary"],
        "primaryCtaFill": light["cta"]["bg"],
        "primaryCtaInk": light["cta"]["ink"],
        "green": light["semantic"]["success"],
        "amber": light["semantic"]["warning"],
        "red": light["semantic"]["danger"],
    }
    dark_expected: dict[str, str | tuple[str, ...]] = {
        "sidebarBg": dark["surfaces"]["sidebar"],
        "canvasBg": dark["surfaces"]["canvas"],
        "cardBg": dark["surfaces"]["card"],
        "wellBg": dark["surfaces"]["well"],
        "inkPrimary": dark["inks"]["primary"],
        "inkSecondary": dark["inks"]["secondary"],
        "inkTertiary": dark["inks"]["muted"],
        "accent": dark["accent"]["primary"],
        "primaryCtaFill": dark["cta"]["bg"],
        "primaryCtaInk": dark["cta"]["ink"],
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
            r"\bvar\s+(\w+)\s*:\s*Color\s*\{\s*isDark\s*\?\s*(Color\([^)]+\)|Color\.\w+)\s*:\s*(Color\([^)]+\)|Color\.\w+)\s*\}",
            palette_block,
        ):
            name = m.group(1)
            dark_hex = _parse_swift_color_expr(m.group(2))
            light_hex = _parse_swift_color_expr(m.group(3))
            if dark_hex and light_hex:
                palette_dark[name] = dark_hex
                palette_light[name] = light_hex
        checked += _check_expected(
            failures, "VelaDesignSystem.swift (VelaPalette light)", palette_light, light_expected
        )
        checked += _check_expected(
            failures, "VelaDesignSystem.swift (VelaPalette dark)", palette_dark, dark_expected
        )
        soft_pairs = (
            ("accentSoft", light["accent"]["primary"], dark["accent"]["primary"]),
            ("greenSoft", light["semantic"]["success"], dark["semantic"]["success"]),
            ("amberSoft", light["semantic"]["warning"], dark["semantic"]["warning"]),
            ("redSoft", light["semantic"]["danger"], dark["semantic"]["danger"]),
        )
        for soft_name, light_hex_exp, dark_hex_exp in soft_pairs:
            if soft_name in palette_light:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaPalette light soft)",
                    palette_light,
                    {soft_name: light_hex_exp},
                )
            if soft_name in palette_dark:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaPalette dark soft)",
                    palette_dark,
                    {soft_name: dark_hex_exp},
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
        soft_pairs = (
            ("accentSoft", light["accent"]["primary"], dark["accent"]["primary"]),
            ("greenSoft", light["semantic"]["success"], dark["semantic"]["success"]),
            ("amberSoft", light["semantic"]["warning"], dark["semantic"]["warning"]),
            ("redSoft", light["semantic"]["danger"], dark["semantic"]["danger"]),
        )
        for soft_name, light_hex_exp, dark_hex_exp in soft_pairs:
            if soft_name in theme_light:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaTheme light soft)",
                    theme_light,
                    {soft_name: light_hex_exp},
                )
            if soft_name in theme_dark:
                checked += _check_expected(
                    failures,
                    "VelaDesignSystem.swift (VelaTheme dark soft)",
                    theme_dark,
                    {soft_name: dark_hex_exp},
                )
    except ValueError as exc:
        failures.append(f"VelaDesignSystem.swift (VelaTheme): {exc}")

    # 3. Guard against white text hardcoded onto primaryCtaFill in macOS SwiftUI views
    white_on_cta_re = re.compile(
        r"\.foregroundStyle\(\s*\.white\s*\)(?:[^}]{0,220})\.background\(\s*palette\.primaryCtaFill"
    )
    for swift_rel in (
        "macos/Sources/VelaHostApp/VelaMenuBarApp.swift",
        "macos/Sources/VelaHostApp/VelaSettingsWindow.swift",
        "macos/Sources/VelaHostApp/VelaDesktopViewerWindow.swift",
    ):
        swift_file = root / swift_rel
        checked += 1
        if not swift_file.is_file():
            failures.append(f"parity[{swift_rel}]: missing file {swift_rel}")
            continue
        src = swift_file.read_text(encoding="utf-8")
        if white_on_cta_re.search(src):
            failures.append(
                f"parity[{swift_rel}]: found .foregroundStyle(.white) paired with palette.primaryCtaFill "
                "(use palette.primaryCtaInk)"
            )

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

    # Compose darkColorScheme onSecondary guard
    checked += 1
    if "onSecondary = VelaColors.OnAccent" not in text:
        failures.append("parity[android.darkColorScheme.onSecondary]: expected 'onSecondary = VelaColors.OnAccent'")

    # Guard against low-contrast Color.White over ConnectedGreen in MainActivity.kt
    main_rel = "android/app/src/main/java/app/vela/android/MainActivity.kt"
    main_path = root / main_rel
    checked += 1
    if not main_path.is_file():
        failures.append(f"parity[{main_rel}]: missing file {main_rel}")
    else:
        android_main = main_path.read_text(encoding="utf-8")
        if re.search(
            r"containerColor\s*=\s*VelaColors\.ConnectedGreen[\s\S]{0,240}color\s*=\s*Color\.White",
            android_main,
        ):
            failures.append(
                "parity[MainActivity.kt]: found Color.White text over ConnectedGreen button (2.02:1 < 4.5:1)"
            )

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

    def check_pair(label: str, fg: str, bg: str) -> None:
        nonlocal contrast_checked
        ratio = contrast_ratio(fg, bg)
        contrast_checked += 1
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

    # 5. Surfire Shared Spec v1 siteThemes contrast validation (webLight & webDark)
    site_themes = data.get("siteThemes")
    if not isinstance(site_themes, dict) or not {"webLight", "webDark"}.issubset(site_themes.keys()):
        failures.append("Missing required siteThemes keys: ['webLight', 'webDark']")
    else:
        wl = site_themes["webLight"]
        wl_surfs = wl["surfaces"]
        for ink_name in ("primary", "secondary"):
            for surf_name in ("canvas", "canvasAlt", "card", "well"):
                check_pair(
                    f"siteThemes.webLight: ink.{ink_name} on surfaces.{surf_name}",
                    wl["inks"][ink_name],
                    wl_surfs[surf_name],
                )
        for fg_label, fg_val in (
            ("ink.muted", wl["inks"]["muted"]),
            ("semantic.winText", wl["semantic"]["winText"]),
            ("semantic.warn", wl["semantic"]["warn"]),
        ):
            for surf_name in ("canvas", "canvasAlt", "card"):
                check_pair(f"siteThemes.webLight: {fg_label} on surfaces.{surf_name}", fg_val, wl_surfs[surf_name])
        for surf_name in ("canvas", "canvasAlt", "card", "well"):
            check_pair(
                f"siteThemes.webLight: accent.text on surfaces.{surf_name}",
                wl["accent"]["text"],
                wl_surfs[surf_name],
            )

        wd = site_themes["webDark"]
        wd_surfs = wd["surfaces"]
        for fg_label, fg_val in (
            ("ink.primary", wd["inks"]["primary"]),
            ("ink.secondary", wd["inks"]["secondary"]),
            ("ink.muted", wd["inks"]["muted"]),
            ("accent.primary", wd["accent"]["primary"]),
            ("semantic.win", wd["semantic"]["win"]),
            ("semantic.winText", wd["semantic"]["winText"]),
            ("semantic.warn", wd["semantic"]["warn"]),
        ):
            for surf_name in ("canvas", "canvasAlt", "card", "well"):
                check_pair(f"siteThemes.webDark: {fg_label} on surfaces.{surf_name}", fg_val, wd_surfs[surf_name])
        check_pair("siteThemes.webDark: cta.ink on cta.bg", wd["cta"]["ink"], wd["cta"]["bg"])
        check_pair("siteThemes.webDark: cta.ink on cta.hover", wd["cta"]["ink"], wd["cta"]["hover"])

    # 6. Standard integer font weights
    weights = data.get("typography", {}).get("weights", {})
    for w_name, w_val in weights.items():
        if not isinstance(w_val, int) or w_val % 100 != 0:
            failures.append(f"typography.weights.{w_name} ({w_val}) must be a standard multiple of 100")

    # 7. Cross-platform exact hex color & UI contrast guard parity checks
    parity_checked = 0
    if isinstance(site_themes, dict) and {"webLight", "webDark"}.issubset(site_themes.keys()):
        parity_checked += _check_site_styles(root, site_themes, failures)
    parity_checked += _check_windows_styles(root, themes, failures)
    parity_checked += _check_macos_swift(root, themes, failures)
    parity_checked += _check_android_kotlin(root, themes, failures)

    summary = (
        f"[vela] Design tokens valid (v{data['version']}, {len(required_themes)} native themes + 2 siteThemes, "
        f"{contrast_checked} WCAG AA >= {MIN_CONTRAST_AA:.1f}:1 pairs + "
        f"{parity_checked} cross-platform parity checks passed)."
    )
    return failures, summary


def _write_synthetic_token_repo(root: Path, spec_json_text: str) -> None:
    data = json.loads(spec_json_text)
    light = data["themes"]["lightEditorial"]
    dark = data["themes"]["darkEditorial"]
    oled = data["themes"]["sessionOled"]
    web_light = data["siteThemes"]["webLight"]
    web_dark = data["siteThemes"]["webDark"]

    files = {
        "docs/brand/design-tokens.json": spec_json_text,
        "site/styles.css": f"""
:root {{
  --bg: {web_light["surfaces"]["canvas"]};
  --bg-alt: {web_light["surfaces"]["canvasAlt"]};
  --surface: {web_light["surfaces"]["card"]};
  --well: {web_light["surfaces"]["well"]};
  --ink: {web_light["inks"]["primary"]};
  --ink-2: {web_light["inks"]["secondary"]};
  --ink-3: {web_light["inks"]["muted"]};
  --accent: {web_light["accent"]["primary"]};
  --cta-bg: {web_light["cta"]["bg"]};
  --cta-hover: {web_light["cta"]["hover"]};
  --cta-ink: {web_light["cta"]["ink"]};
  --win: {web_light["semantic"]["win"]};
  --win-text: {web_light["semantic"]["winText"]};
  --warn: {web_light["semantic"]["warn"]};
  --border: {web_light["borders"]["subtle"]};
  --border-strong: {web_light["borders"]["strong"]};
}}
@media (prefers-color-scheme: dark) {{
  html:not([data-theme="light"]) {{
    --bg: {web_dark["surfaces"]["canvas"]};
    --bg-alt: {web_dark["surfaces"]["canvasAlt"]};
    --surface: {web_dark["surfaces"]["card"]};
    --well: {web_dark["surfaces"]["well"]};
    --ink: {web_dark["inks"]["primary"]};
    --ink-2: {web_dark["inks"]["secondary"]};
    --ink-3: {web_dark["inks"]["muted"]};
    --accent: {web_dark["accent"]["primary"]};
    --cta-bg: {web_dark["cta"]["bg"]};
    --cta-hover: {web_dark["cta"]["hover"]};
    --cta-ink: {web_dark["cta"]["ink"]};
    --win: {web_dark["semantic"]["win"]};
    --win-text: {web_dark["semantic"]["winText"]};
    --warn: {web_dark["semantic"]["warn"]};
    --border: {web_dark["borders"]["subtle"]};
    --border-strong: {web_dark["borders"]["strong"]};
  }}
}}
html[data-theme="dark"] {{
  --bg: {web_dark["surfaces"]["canvas"]};
  --bg-alt: {web_dark["surfaces"]["canvasAlt"]};
  --surface: {web_dark["surfaces"]["card"]};
  --well: {web_dark["surfaces"]["well"]};
  --ink: {web_dark["inks"]["primary"]};
  --ink-2: {web_dark["inks"]["secondary"]};
  --ink-3: {web_dark["inks"]["muted"]};
  --accent: {web_dark["accent"]["primary"]};
  --cta-bg: {web_dark["cta"]["bg"]};
  --cta-hover: {web_dark["cta"]["hover"]};
  --cta-ink: {web_dark["cta"]["ink"]};
  --win: {web_dark["semantic"]["win"]};
  --win-text: {web_dark["semantic"]["winText"]};
  --warn: {web_dark["semantic"]["warn"]};
  --border: {web_dark["borders"]["subtle"]};
  --border-strong: {web_dark["borders"]["strong"]};
}}
""",
        "windows/ui/styles.css": f"""
:root {{
  --sidebar-bg: {light["surfaces"]["sidebar"].lower()};
  --canvas-bg: {light["surfaces"]["canvas"].lower()};
  --card-bg: {light["surfaces"]["card"].lower()};
  --well-bg: {light["surfaces"]["well"].lower()};
  --text: {light["inks"]["primary"].lower()};
  --text-secondary: {light["inks"]["secondary"].lower()};
  --text-muted: {light["inks"]["muted"].lower()};
  --accent: {light["accent"]["primary"].lower()};
  --cta-bg: {light["cta"]["bg"].lower()};
  --cta-ink: {light["cta"]["ink"].lower()};
  --green: {light["semantic"]["success"].lower()};
  --amber: {light["semantic"]["warning"].lower()};
  --red: {light["semantic"]["danger"].lower()};
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    --sidebar-bg: {dark["surfaces"]["sidebar"].lower()};
    --canvas-bg: {dark["surfaces"]["canvas"].lower()};
    --card-bg: {dark["surfaces"]["card"].lower()};
    --well-bg: {dark["surfaces"]["well"].lower()};
    --text: {dark["inks"]["primary"].lower()};
    --text-secondary: {dark["inks"]["secondary"].lower()};
    --text-muted: {dark["inks"]["muted"].lower()};
    --accent: {dark["accent"]["primary"].lower()};
    --cta-bg: {dark["cta"]["bg"].lower()};
    --cta-ink: {dark["cta"]["ink"].lower()};
    --green: {dark["semantic"]["success"].lower()};
    --amber: {dark["semantic"]["warning"].lower()};
    --red: {dark["semantic"]["danger"].lower()};
  }}
}}
.btn.primary {{ background: var(--cta-bg); color: var(--cta-ink); }}
""",
        "macos/Sources/VelaHostApp/VelaDesignSystem.swift": f"""
struct VelaPalette {{
    var sidebarBg: Color {{ isDark ? Color(hex: {hex_to_swift(dark["surfaces"]["sidebar"])}) : Color(hex: {hex_to_swift(light["surfaces"]["sidebar"])}) }}
    var canvasBg: Color {{ isDark ? Color(hex: {hex_to_swift(dark["surfaces"]["canvas"])}) : Color(hex: {hex_to_swift(light["surfaces"]["canvas"])}) }}
    var cardBg: Color {{ isDark ? Color(hex: {hex_to_swift(dark["surfaces"]["card"])}) : Color(hex: {hex_to_swift(light["surfaces"]["card"])}) }}
    var wellBg: Color {{ isDark ? Color(hex: {hex_to_swift(dark["surfaces"]["well"])}) : Color(hex: {hex_to_swift(light["surfaces"]["well"])}) }}
    var inkPrimary: Color {{ isDark ? Color(hex: {hex_to_swift(dark["inks"]["primary"])}) : Color(hex: {hex_to_swift(light["inks"]["primary"])}) }}
    var inkSecondary: Color {{ isDark ? Color(hex: {hex_to_swift(dark["inks"]["secondary"])}) : Color(hex: {hex_to_swift(light["inks"]["secondary"])}) }}
    var inkTertiary: Color {{ isDark ? Color(hex: {hex_to_swift(dark["inks"]["muted"])}) : Color(hex: {hex_to_swift(light["inks"]["muted"])}) }}
    var accent: Color {{ isDark ? Color(hex: {hex_to_swift(dark["accent"]["primary"])}) : Color(hex: {hex_to_swift(light["accent"]["primary"])}) }}
    var accentSoft: Color {{ isDark ? Color(hex: {hex_to_swift(dark["accent"]["primary"])}, opacity: 0.16) : Color(hex: {hex_to_swift(light["accent"]["primary"])}, opacity: 0.12) }}
    var primaryCtaFill: Color {{ isDark ? Color(hex: {hex_to_swift(dark["cta"]["bg"])}) : Color(hex: {hex_to_swift(light["cta"]["bg"])}) }}
    var primaryCtaInk: Color {{ isDark ? Color(hex: {hex_to_swift(dark["cta"]["ink"])}) : Color.white }}
    var green: Color {{ isDark ? Color(hex: {hex_to_swift(dark["semantic"]["success"])}) : Color(hex: {hex_to_swift(light["semantic"]["success"])}) }}
    var greenSoft: Color {{ isDark ? Color(hex: {hex_to_swift(dark["semantic"]["success"])}, opacity: 0.16) : Color(hex: {hex_to_swift(light["semantic"]["success"])}, opacity: 0.12) }}
    var amber: Color {{ isDark ? Color(hex: {hex_to_swift(dark["semantic"]["warning"])}) : Color(hex: {hex_to_swift(light["semantic"]["warning"])}) }}
    var amberSoft: Color {{ isDark ? Color(hex: {hex_to_swift(dark["semantic"]["warning"])}, opacity: 0.17) : Color(hex: {hex_to_swift(light["semantic"]["warning"])}, opacity: 0.12) }}
    var red: Color {{ isDark ? Color(hex: {hex_to_swift(dark["semantic"]["danger"])}) : Color(hex: {hex_to_swift(light["semantic"]["danger"])}) }}
    var redSoft: Color {{ isDark ? Color(hex: {hex_to_swift(dark["semantic"]["danger"])}, opacity: 0.16) : Color(hex: {hex_to_swift(light["semantic"]["danger"])}, opacity: 0.12) }}
}}
enum VelaTheme {{
    static let sidebarBg = dynamic(light: {hex_to_swift(light["surfaces"]["sidebar"])}, dark: {hex_to_swift(dark["surfaces"]["sidebar"])})
    static let canvasBg = dynamic(light: {hex_to_swift(light["surfaces"]["canvas"])}, dark: {hex_to_swift(dark["surfaces"]["canvas"])})
    static let cardBg = dynamic(light: {hex_to_swift(light["surfaces"]["card"])}, dark: {hex_to_swift(dark["surfaces"]["card"])})
    static let wellBg = dynamic(light: {hex_to_swift(light["surfaces"]["well"])}, dark: {hex_to_swift(dark["surfaces"]["well"])})
    static let inkPrimary = dynamic(light: {hex_to_swift(light["inks"]["primary"])}, dark: {hex_to_swift(dark["inks"]["primary"])})
    static let inkSecondary = dynamic(light: {hex_to_swift(light["inks"]["secondary"])}, dark: {hex_to_swift(dark["inks"]["secondary"])})
    static let inkTertiary = dynamic(light: {hex_to_swift(light["inks"]["muted"])}, dark: {hex_to_swift(dark["inks"]["muted"])})
    static let accent = dynamic(light: {hex_to_swift(light["accent"]["primary"])}, dark: {hex_to_swift(dark["accent"]["primary"])})
    static let accentSoft = dynamic(light: {hex_to_swift(light["accent"]["primary"])}, lightAlpha: 0.12, dark: {hex_to_swift(dark["accent"]["primary"])}, darkAlpha: 0.16)
    static let primaryCtaFill = dynamic(light: {hex_to_swift(light["cta"]["bg"])}, dark: {hex_to_swift(dark["cta"]["bg"])})
    static let primaryCtaInk = dynamic(light: {hex_to_swift(light["cta"]["ink"])}, dark: {hex_to_swift(dark["cta"]["ink"])})
    static let green = dynamic(light: {hex_to_swift(light["semantic"]["success"])}, dark: {hex_to_swift(dark["semantic"]["success"])})
    static let greenSoft = dynamic(light: {hex_to_swift(light["semantic"]["success"])}, lightAlpha: 0.12, dark: {hex_to_swift(dark["semantic"]["success"])}, darkAlpha: 0.16)
    static let amber = dynamic(light: {hex_to_swift(light["semantic"]["warning"])}, dark: {hex_to_swift(dark["semantic"]["warning"])})
    static let amberSoft = dynamic(light: {hex_to_swift(light["semantic"]["warning"])}, lightAlpha: 0.12, dark: {hex_to_swift(dark["semantic"]["warning"])}, darkAlpha: 0.17)
    static let red = dynamic(light: {hex_to_swift(light["semantic"]["danger"])}, dark: {hex_to_swift(dark["semantic"]["danger"])})
    static let redSoft = dynamic(light: {hex_to_swift(light["semantic"]["danger"])}, lightAlpha: 0.12, dark: {hex_to_swift(dark["semantic"]["danger"])}, darkAlpha: 0.16)
}}
""",
        "macos/Sources/VelaHostApp/VelaMenuBarApp.swift": (
            "Text(\"OK\").foregroundStyle(palette.primaryCtaInk).background(palette.primaryCtaFill)\n"
        ),
        "macos/Sources/VelaHostApp/VelaSettingsWindow.swift": (
            "Text(\"OK\").foregroundStyle(palette.primaryCtaInk).background(palette.primaryCtaFill)\n"
        ),
        "macos/Sources/VelaHostApp/VelaDesktopViewerWindow.swift": (
            "Text(\"OK\").foregroundStyle(palette.primaryCtaInk).background(palette.primaryCtaFill)\n"
        ),
        "android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt": f"""
object VelaColors {{
    val OledBlack = Color(0xFF{normalize_hex(oled["surfaces"]["canvas"])[1:]})
    val CardSurface = Color(0xFF{normalize_hex(oled["surfaces"]["card"])[1:]})
    val ElevatedSurface = Color(0xFF{normalize_hex(oled["surfaces"]["well"])[1:]})
    val AccentCyan = Color(0xFF{normalize_hex(oled["accent"]["primary"])[1:]})
    val AccentTeal = Color(0xFF{normalize_hex(oled["accent"]["deep"])[1:]})
    val OnAccent = Color(0xFF{normalize_hex(oled["inks"]["onAccent"])[1:]})
    val ConnectedGreen = Color(0xFF{normalize_hex(oled["semantic"]["success"])[1:]})
    val WarningAmber = Color(0xFF{normalize_hex(oled["semantic"]["warning"])[1:]})
    val DestructiveRed = Color(0xFF{normalize_hex(oled["semantic"]["danger"])[1:]})
    val TextPrimary = Color(0xFF{normalize_hex(oled["inks"]["primary"])[1:]})
    val TextSecondary = Color(0xFF{normalize_hex(oled["inks"]["secondary"])[1:]})
    val TextTertiary = Color(0xFF{normalize_hex(oled["inks"]["muted"])[1:]})
}}
private val VelaDarkScheme = darkColorScheme(
    onSecondary = VelaColors.OnAccent
)
""",
        "android/app/src/main/java/app/vela/android/MainActivity.kt": (
            "Button(colors = ButtonDefaults.buttonColors(containerColor = VelaColors.ConnectedGreen)) "
            "{ Text(\"Install\", color = VelaColors.OnConnectedGreen) }\n"
        ),
    }
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")


def run_self_test() -> None:
    repo_root = Path(__file__).resolve().parent.parent
    canonical_spec = (repo_root / "docs/brand/design-tokens.json").read_text(encoding="utf-8")
    spec_data = json.loads(canonical_spec)
    light_warning = spec_data["themes"]["lightEditorial"]["semantic"]["warning"]
    web_light_warn = spec_data["siteThemes"]["webLight"]["semantic"]["warn"]
    dark_well = spec_data["themes"]["darkEditorial"]["surfaces"]["well"]

    with tempfile.TemporaryDirectory(prefix="vela-tokens-selftest-") as tmp:
        root = Path(tmp)
        _write_synthetic_token_repo(root, canonical_spec)
        failures, _ = validate_design_tokens(root)
        assert not failures, f"Expected passing synthetic token repo, got: {failures}"

        mutations = [
            ("docs/brand/design-tokens.json", f'"warning": "{light_warning}"', '"warning": "#C47B29"'),
            ("docs/brand/design-tokens.json", '"ink": "#04161B"', '"ink": "#FFFFFF"'),
            ("site/styles.css", f"--warn: {web_light_warn};", "--warn: #C47B29;"),
            ("windows/ui/styles.css", f"--well-bg: {dark_well.lower()};", "--well-bg: #111111;"),
            ("windows/ui/styles.css", "color: var(--cta-ink);", "color: #ffffff;"),
            ("macos/Sources/VelaHostApp/VelaDesignSystem.swift", "0xF2B645", "0xE09843"),
            ("macos/Sources/VelaHostApp/VelaMenuBarApp.swift", ".foregroundStyle(palette.primaryCtaInk)", ".foregroundStyle(.white)"),
            ("android/app/src/main/java/app/vela/android/ui/VelaDesignSystem.kt", "0xFF121417", "0xFF101418"),
            ("android/app/src/main/java/app/vela/android/MainActivity.kt", "color = VelaColors.OnConnectedGreen", "color = Color.White"),
        ]
        for rel, old, new in mutations:
            _write_synthetic_token_repo(root, canonical_spec)
            p = root / rel
            text = p.read_text(encoding="utf-8")
            assert old in text, f"Mutation needle {old!r} not found in {rel}"
            p.write_text(text.replace(old, new, 1), encoding="utf-8")
            errs, _ = validate_design_tokens(root)
            assert errs, f"Expected failure when mutating {rel}"

    print("[vela] check-design-tokens.py self-test passed (WCAG AA + CTA/RGBA + 4-platform passing & 9 failing fixtures).")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Validate Vela design tokens WCAG AA contrast and cross-platform hex & UI parity."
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
