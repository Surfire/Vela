#!/usr/bin/env python3
"""Validate docs/brand/design-tokens.json schema and WCAG AA (>= 4.5:1) ink/surface contrast."""

from __future__ import annotations

import json
from pathlib import Path
import re
import sys

HEX_COLOR_RE = re.compile(r"^#([0-9A-Fa-f]{6})$")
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
                checked += 1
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
                checked += 1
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
                checked += 1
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

    if failures:
        print("ERROR: Design token validation failed:", file=sys.stderr)
        for item in failures:
            print(f"  - {item}", file=sys.stderr)
        return 1

    print(
        f"[vela] Design tokens valid (v{data['version']}, {len(required_themes)} themes, "
        f"{checked} WCAG AA >= {MIN_CONTRAST_AA:.1f}:1 pairs passed)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
