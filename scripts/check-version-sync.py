#!/usr/bin/env python3
"""Verify version synchronization across Rust, macOS, Android manifests, and optional release tag."""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import sys


SEMVER_RE = re.compile(r"^(\d+\.\d+\.\d+)(?:-[0-9A-Za-z.-]+)?$")


def read_rust_version(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(text)
        version = data.get("workspace", {}).get("package", {}).get("version")
        if isinstance(version, str) and version.strip():
            return version.strip()
    except ModuleNotFoundError:
        pass

    in_ws_pkg = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_ws_pkg = stripped == "[workspace.package]"
            continue
        if in_ws_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"', stripped)
            if m:
                return m.group(1).strip()
    raise RuntimeError(f"Could not find [workspace.package] version in {cargo_toml}")


def read_macos_version(script_path: Path) -> str:
    text = script_path.read_text(encoding="utf-8")
    m = re.search(r'VELA_VERSION="\$\{VELA_VERSION:-([^}]+)\}"', text)
    if m:
        return m.group(1).strip()
    m = re.search(
        r"<key>CFBundleShortVersionString</key>\s*<string>([^<$]+)</string>",
        text,
    )
    if m:
        return m.group(1).strip()
    raise RuntimeError(f"Could not find default VELA_VERSION in {script_path}")


def read_android_version(gradle_path: Path) -> str:
    text = gradle_path.read_text(encoding="utf-8")
    m = re.search(r'\bversionName\s*=\s*"([^"]+)"', text)
    if m:
        return m.group(1).strip()
    raise RuntimeError(f"Could not find versionName in {gradle_path}")


def read_windows_version(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(text)
        version = data.get("package", {}).get("version")
        if isinstance(version, str) and version.strip():
            return version.strip()
    except ModuleNotFoundError:
        pass

    in_pkg = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_pkg = stripped == "[package]"
            continue
        if in_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"', stripped)
            if m:
                return m.group(1).strip()
    raise RuntimeError(f"Could not find [package] version in {cargo_toml}")


def read_inno_version(iss_path: Path) -> str:
    text = iss_path.read_text(encoding="utf-8")
    m = re.search(r'#define\s+MyAppVersion\s+"([^"]+)"', text)
    if m:
        return m.group(1).strip()
    raise RuntimeError(f"Could not find MyAppVersion in {iss_path}")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Verify Vela cross-platform version sync.")
    parser.add_argument(
        "--tag",
        default="",
        help="Optional release tag (e.g. v0.3.0 or v0.3.0-rc.1) to validate against manifests.",
    )
    args = parser.parse_args(argv)

    root = Path(__file__).resolve().parent.parent
    versions = {
        "core/Cargo.toml": read_rust_version(root / "core/Cargo.toml"),
        "windows/Cargo.toml": read_windows_version(root / "windows/Cargo.toml"),
        "windows/installer/vela.iss": read_inno_version(root / "windows/installer/vela.iss"),
        "scripts/build-macos-app.sh": read_macos_version(root / "scripts/build-macos-app.sh"),
        "android/app/build.gradle.kts": read_android_version(root / "android/app/build.gradle.kts"),
    }

    unique = set(versions.values())
    if len(unique) != 1:
        print("ERROR: Version mismatch across manifests:", file=sys.stderr)
        for source, ver in versions.items():
            print(f"  - {source}: {ver}", file=sys.stderr)
        return 1

    manifest_version = next(iter(unique))
    print(f"[vela] Manifests synchronized at version {manifest_version}")

    if args.tag:
        tag_version = args.tag[1:] if args.tag.startswith("v") else args.tag
        match = SEMVER_RE.fullmatch(tag_version)
        if not match:
            print(
                f"ERROR: Release tag '{args.tag}' is not valid semver (expected vX.Y.Z or vX.Y.Z-rc.N).",
                file=sys.stderr,
            )
            return 1
        base_version = match.group(1)
        is_prerelease = "-" in tag_version
        if tag_version == manifest_version or (is_prerelease and base_version == manifest_version):
            print(f"[vela] Release tag '{args.tag}' matches manifest version '{manifest_version}'")
        else:
            print(
                f"ERROR: Release tag '{args.tag}' (version '{tag_version}', base '{base_version}') "
                f"does not match manifest version '{manifest_version}'.",
                file=sys.stderr,
            )
            return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
