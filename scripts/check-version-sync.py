#!/usr/bin/env python3
"""Verify strict SemVer 2.0 version and build-number synchronization across Vela manifests, UI, Cask, site, and optional tag."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from pathlib import Path
import re
import sys
import tempfile


_SEMVER_RE = re.compile(
    r"^(?P<vprefix>[vV]?)(?P<major>0|[1-9][0-9]*)\.(?P<minor>0|[1-9][0-9]*)\.(?P<patch>0|[1-9][0-9]*)"
    r"(?:-(?P<pre>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+(?P<build>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$",
    re.ASCII,
)
_U64_MAX = (1 << 64) - 1


def _is_ascii_digits(text: str) -> bool:
    return bool(text) and text.isascii() and text.isdigit()


@dataclass(frozen=True)
class SemVer:
    major: int
    minor: int
    patch: int
    prerelease: tuple[str, ...]
    build_meta: str | None
    raw: str

    @property
    def base(self) -> str:
        return f"{self.major}.{self.minor}.{self.patch}"

    @property
    def is_prerelease(self) -> bool:
        return bool(self.prerelease)

    @property
    def normalized(self) -> str:
        if self.prerelease:
            return f"{self.base}-{'.'.join(self.prerelease)}"
        return self.base

    def _cmp(self, other: SemVer) -> int:
        if not isinstance(other, SemVer):
            return NotImplemented
        a_core = (self.major, self.minor, self.patch)
        b_core = (other.major, other.minor, other.patch)
        if a_core != b_core:
            return -1 if a_core < b_core else 1
        if not self.prerelease and not other.prerelease:
            return 0
        if not self.prerelease:
            return 1
        if not other.prerelease:
            return -1
        for a_id, b_id in zip(self.prerelease, other.prerelease):
            if a_id == b_id:
                continue
            a_num = _is_ascii_digits(a_id)
            b_num = _is_ascii_digits(b_id)
            if a_num and b_num:
                ai, bi = int(a_id), int(b_id)
                if ai != bi:
                    return -1 if ai < bi else 1
            elif a_num != b_num:
                return -1 if a_num else 1
            else:
                return -1 if a_id < b_id else 1
        if len(self.prerelease) != len(other.prerelease):
            return -1 if len(self.prerelease) < len(other.prerelease) else 1
        return 0

    def __lt__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self._cmp(other) < 0

    def __le__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self._cmp(other) <= 0

    def __gt__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self._cmp(other) > 0

    def __ge__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self._cmp(other) >= 0

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self._cmp(other) == 0


def parse_semver(value: str, *, allow_v_prefix: bool = True) -> SemVer:
    """Strict SemVer 2.0 parser matching core/vela-domain/src/semver.rs."""
    text = value.strip()
    match = _SEMVER_RE.fullmatch(text)
    if not match:
        raise ValueError(f"Invalid semantic version: {value!r}")
    if match.group("vprefix") and not allow_v_prefix:
        raise ValueError(f"Unexpected leading 'v'/'V' in manifest version: {value!r}")
    major = int(match.group("major"))
    minor = int(match.group("minor"))
    patch = int(match.group("patch"))
    if major > _U64_MAX or minor > _U64_MAX or patch > _U64_MAX:
        raise ValueError(f"SemVer core component exceeds u64 range: {value!r}")

    pre_raw = match.group("pre")
    pre_parts: tuple[str, ...] = ()
    if pre_raw:
        parts = tuple(pre_raw.split("."))
        for ident in parts:
            if _is_ascii_digits(ident):
                if len(ident) > 1 and ident.startswith("0"):
                    raise ValueError(
                        f"Numeric SemVer prerelease identifier has leading zero: {value!r}"
                    )
                if int(ident) > _U64_MAX:
                    raise ValueError(
                        f"Numeric SemVer prerelease identifier exceeds u64 range: {value!r}"
                    )
        pre_parts = parts

    return SemVer(
        major=major,
        minor=minor,
        patch=patch,
        prerelease=pre_parts,
        build_meta=match.group("build"),
        raw=text,
    )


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


def read_macos_build_number(script_path: Path) -> int:
    text = script_path.read_text(encoding="utf-8")
    m = re.search(r'VELA_BUILD_NUMBER="\$\{VELA_BUILD_NUMBER:-([0-9]+)\}"', text)
    if m:
        val = int(m.group(1))
        if val > 0:
            return val
    raise RuntimeError(f"Could not find positive VELA_BUILD_NUMBER default in {script_path}")


def read_android_version(gradle_path: Path) -> str:
    text = gradle_path.read_text(encoding="utf-8")
    m = re.search(r'\bversionName\s*=\s*"([^"]+)"', text)
    if m:
        return m.group(1).strip()
    raise RuntimeError(f"Could not find versionName in {gradle_path}")


def read_android_version_code(gradle_path: Path) -> int:
    text = gradle_path.read_text(encoding="utf-8")
    m = re.search(r"\bversionCode\s*=\s*([0-9]+)", text)
    if m:
        val = int(m.group(1))
        if val > 0:
            return val
    raise RuntimeError(f"Could not find positive versionCode in {gradle_path}")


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


def read_macos_updater_version(swift_path: Path) -> str:
    text = swift_path.read_text(encoding="utf-8")
    m = re.search(r'\bstatic\s+let\s+defaultVersion\s*=\s*"([^"]+)"', text)
    if m:
        return m.group(1).strip()
    raise RuntimeError(f"Could not find VelaUpdater.defaultVersion in {swift_path}")


def read_macos_updater_build(swift_path: Path) -> int:
    text = swift_path.read_text(encoding="utf-8")
    m = re.search(r'\bstatic\s+let\s+defaultBuild\s*=\s*"([0-9]+)"', text)
    if m:
        val = int(m.group(1))
        if val > 0:
            return val
    raise RuntimeError(f"Could not find positive VelaUpdater.defaultBuild in {swift_path}")


def read_homebrew_cask_version(cask_path: Path) -> str:
    text = cask_path.read_text(encoding="utf-8")
    m = re.search(r'^\s*version\s+"([^"]+)"', text, re.MULTILINE)
    if m:
        return m.group(1).strip()
    raise RuntimeError(f"Could not find cask version in {cask_path}")


def read_site_html_versions(html_path: Path) -> dict[str, str]:
    text = html_path.read_text(encoding="utf-8")
    out: dict[str, str] = {}

    badge = re.search(r'data-i18n="heroBadge"[^>]*>v([^<\s·]+)', text)
    if not badge:
        raise RuntimeError(f"Could not find heroBadge version in {html_path}")
    out["site/index.html (heroBadge)"] = badge.group(1).strip()

    footer = re.search(r'data-i18n="footerBrand"[^>]*>Vela\s+v([^<\s·]+)', text)
    if not footer:
        raise RuntimeError(f"Could not find footerBrand version in {html_path}")
    out["site/index.html (footerBrand)"] = footer.group(1).strip()

    win_cta = re.search(
        r'id="cta-win-download"[^>]*href="https://github\.com/Surfire/Vela/releases/download/v([^/"]+)/Vela-([^/"]+)-win64-setup\.exe"',
        text,
    )
    if win_cta:
        out["site/index.html (cta-win-download tag)"] = win_cta.group(1).strip()
        out["site/index.html (cta-win-download asset)"] = win_cta.group(2).strip()
    else:
        win_latest = re.search(
            r'id="cta-win-download"[^>]*href="https://github\.com/Surfire/Vela/releases(?:/latest)?"',
            text,
        )
        if not win_latest:
            raise RuntimeError(f"Could not find valid cta-win-download release URL in {html_path}")

    win_card = re.search(
        r'data-i18n="winCardFiles"[^>]*>[^<]*Vela-([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)-win64-setup\.exe',
        text,
    )
    if win_card:
        out["site/index.html (winCardFiles)"] = win_card.group(1).strip()
    elif not win_cta:
        raise RuntimeError(f"Could not find Windows setup version in cta-win-download or winCardFiles in {html_path}")
    return out


def read_site_app_js_versions(js_path: Path) -> dict[str, str]:
    text = js_path.read_text(encoding="utf-8")
    hero_matches = re.findall(r'\bheroBadge\s*:\s*"v([^"\s·]+)', text)
    footer_matches = re.findall(r'\bfooterBrand\s*:\s*"Vela\s+v([^"\s·]+)', text)
    if len(hero_matches) < 2:
        raise RuntimeError(f"Expected >= 2 heroBadge entries (zh/en) in {js_path}, found {len(hero_matches)}")
    if len(footer_matches) < 2:
        raise RuntimeError(f"Expected >= 2 footerBrand entries (zh/en) in {js_path}, found {len(footer_matches)}")
    out: dict[str, str] = {}
    for idx, ver in enumerate(hero_matches):
        out[f"site/app.js (heroBadge[{idx}])"] = ver.strip()
    for idx, ver in enumerate(footer_matches):
        out[f"site/app.js (footerBrand[{idx}])"] = ver.strip()
    win_card_matches = re.findall(
        r'\bwinCardFiles\s*:\s*"[^"\n]*Vela-([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)-win64-setup\.exe',
        text,
    )
    for idx, ver in enumerate(win_card_matches):
        out[f"site/app.js (winCardFiles[{idx}])"] = ver.strip()
    note_win_matches = re.findall(
        r'\bnoteWin\s*:\s*"[^"\n]*Vela-([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)-win64-setup\.exe',
        text,
    )
    for idx, ver in enumerate(note_win_matches):
        out[f"site/app.js (noteWin[{idx}])"] = ver.strip()
    return out


def read_windows_ui_html_versions(html_path: Path) -> dict[str, str]:
    text = html_path.read_text(encoding="utf-8")
    meta = re.search(r'id="version-meta"[^>]*>v([^<\s·]+)', text)
    if not meta:
        raise RuntimeError(f"Could not find #version-meta version in {html_path}")
    pill = re.search(r'id="about-version-pill"[^>]*>v([^<\s·]+)', text)
    if not pill:
        raise RuntimeError(f"Could not find #about-version-pill version in {html_path}")
    return {
        "windows/ui/index.html (#version-meta)": meta.group(1).strip(),
        "windows/ui/index.html (#about-version-pill)": pill.group(1).strip(),
    }


def read_windows_updater_user_agent(rs_path: Path, windows_cargo_version: str) -> tuple[str, bool]:
    """Return (version_string, is_dynamic_cargo_env) from windows/src/updater.rs."""
    text = rs_path.read_text(encoding="utf-8")
    if re.search(
        r'VelaHost-Windows/[^"\n]*env!\(\s*"CARGO_PKG_VERSION"\s*\)|'
        r'concat!\(\s*"VelaHost-Windows/"\s*,\s*env!\(\s*"CARGO_PKG_VERSION"\s*\)\s*\)|'
        r'format!\(\s*"VelaHost-Windows/\{\}"\s*,\s*env!\(\s*"CARGO_PKG_VERSION"\s*\)\s*\)',
        text,
    ):
        return windows_cargo_version, True
    m = re.search(r"VelaHost-Windows/([0-9]+\.[0-9]+(?:\.[0-9]+(?:-[0-9A-Za-z.-]+)?)?)", text)
    if m:
        return m.group(1).strip(), False
    raise RuntimeError(f"Could not find VelaHost-Windows/<version> User-Agent in {rs_path}")


def check_repo_version_sync(root: Path, *, tag: str = "", strict: bool = False) -> list[str]:
    errors: list[str] = []

    win_cargo_ver = read_windows_version(root / "windows/Cargo.toml")
    versions: dict[str, str] = {
        "core/Cargo.toml": read_rust_version(root / "core/Cargo.toml"),
        "windows/Cargo.toml": win_cargo_ver,
        "windows/installer/vela.iss": read_inno_version(root / "windows/installer/vela.iss"),
        "scripts/build-macos-app.sh": read_macos_version(root / "scripts/build-macos-app.sh"),
        "android/app/build.gradle.kts": read_android_version(root / "android/app/build.gradle.kts"),
        "packaging/homebrew/Casks/vela.rb": read_homebrew_cask_version(
            root / "packaging/homebrew/Casks/vela.rb"
        ),
    }
    versions.update(read_site_html_versions(root / "site/index.html"))
    versions.update(read_site_app_js_versions(root / "site/app.js"))
    versions.update(read_windows_ui_html_versions(root / "windows/ui/index.html"))

    # Validate strict SemVer 2.0 on every manifest value.
    parsed_versions: dict[str, SemVer] = {}
    for source, ver in versions.items():
        try:
            parsed_versions[source] = parse_semver(ver, allow_v_prefix=False)
        except ValueError as exc:
            errors.append(f"{source}: invalid SemVer '{ver}' ({exc})")

    unique = set(versions.values())
    if len(unique) != 1:
        details = ", ".join(f"{src}={ver}" for src, ver in versions.items())
        errors.append(f"Version mismatch across manifests/UI/site/cask: {details}")

    manifest_version = versions["core/Cargo.toml"]
    manifest_semver = parsed_versions.get("core/Cargo.toml")

    # Validate macOS VelaUpdater.defaultVersion
    macos_updater_path = root / "macos/Sources/VelaHostCore/VelaUpdater.swift"
    macos_updater_ver = read_macos_updater_version(macos_updater_path)
    try:
        macos_updater_sv = parse_semver(macos_updater_ver, allow_v_prefix=False)
    except ValueError as exc:
        errors.append(f"macos/Sources/VelaHostCore/VelaUpdater.swift defaultVersion '{macos_updater_ver}': {exc}")
        macos_updater_sv = None

    if macos_updater_sv is not None:
        if strict:
            if macos_updater_ver != manifest_version:
                errors.append(
                    f"VelaUpdater.defaultVersion '{macos_updater_ver}' != manifest '{manifest_version}'"
                )
        elif manifest_semver is not None and macos_updater_sv.base != manifest_semver.base:
            errors.append(
                f"VelaUpdater.defaultVersion '{macos_updater_ver}' (base '{macos_updater_sv.base}') "
                f"!= manifest '{manifest_version}'"
            )

    # Validate Windows updater User-Agent version string
    win_updater_path = root / "windows/src/updater.rs"
    win_ua_ver, win_ua_dynamic = read_windows_updater_user_agent(win_updater_path, win_cargo_ver)
    if not win_ua_dynamic:
        try:
            win_ua_sv = parse_semver(win_ua_ver, allow_v_prefix=False)
        except ValueError:
            errors.append(
                f"windows/src/updater.rs User-Agent 'VelaHost-Windows/{win_ua_ver}' is not valid SemVer 2.0 "
                f"(expected concat!(\"VelaHost-Windows/\", env!(\"CARGO_PKG_VERSION\")) or '{manifest_version}')"
            )
        else:
            if strict and win_ua_ver != manifest_version:
                errors.append(
                    f"windows/src/updater.rs User-Agent 'VelaHost-Windows/{win_ua_ver}' != manifest '{manifest_version}'"
                )
            elif manifest_semver is not None and win_ua_sv.base != manifest_semver.base:
                errors.append(
                    f"windows/src/updater.rs User-Agent 'VelaHost-Windows/{win_ua_ver}' != manifest '{manifest_version}'"
                )

    # Validate build number / versionCode parity across Android, macOS build script, and VelaUpdater.swift
    android_vc = read_android_version_code(root / "android/app/build.gradle.kts")
    macos_build = read_macos_build_number(root / "scripts/build-macos-app.sh")
    updater_build = read_macos_updater_build(macos_updater_path)
    builds = {
        "android/app/build.gradle.kts (versionCode)": android_vc,
        "scripts/build-macos-app.sh (VELA_BUILD_NUMBER)": macos_build,
        "macos/Sources/VelaHostCore/VelaUpdater.swift (defaultBuild)": updater_build,
    }
    if len(set(builds.values())) != 1:
        details = ", ".join(f"{src}={val}" for src, val in builds.items())
        errors.append(f"Build number / versionCode mismatch: {details}")

    # Validate optional release tag
    if tag:
        try:
            tag_sv = parse_semver(tag, allow_v_prefix=True)
        except ValueError:
            errors.append(
                f"Release tag '{tag}' is not valid SemVer 2.0 (expected vX.Y.Z or vX.Y.Z-rc.N)"
            )
        else:
            tag_norm = tag_sv.normalized
            if manifest_semver is not None and not (
                tag_norm == manifest_semver.normalized
                or (tag_sv.is_prerelease and tag_sv.base == manifest_semver.base)
            ):
                errors.append(
                    f"Release tag '{tag}' (normalized '{tag_norm}', base '{tag_sv.base}') "
                    f"does not match manifest version '{manifest_version}'"
                )

    return errors


def _write_synthetic_repo(
    root: Path,
    *,
    version: str = "0.6.2",
    build: int = 11,
    direct_win_cta: bool = False,
) -> None:
    cta_href = (
        f"https://github.com/Surfire/Vela/releases/download/v{version}/Vela-{version}-win64-setup.exe"
        if direct_win_cta
        else "https://github.com/Surfire/Vela/releases/latest"
    )
    files = {
        "core/Cargo.toml": f'[workspace.package]\nversion = "{version}"\n',
        "windows/Cargo.toml": f'[package]\nname = "vela-win"\nversion = "{version}"\n',
        "windows/installer/vela.iss": f'#define MyAppVersion "{version}"\n',
        "scripts/build-macos-app.sh": (
            f'VELA_VERSION="${{VELA_VERSION:-{version}}}"\n'
            f'VELA_BUILD_NUMBER="${{VELA_BUILD_NUMBER:-{build}}}"\n'
        ),
        "android/app/build.gradle.kts": (
            f'android {{ defaultConfig {{ versionCode = {build}\nversionName = "{version}" }} }}\n'
        ),
        "macos/Sources/VelaHostCore/VelaUpdater.swift": (
            f'public final class VelaUpdater {{\n'
            f'    public static let defaultVersion = "{version}"\n'
            f'    public static let defaultBuild = "{build}"\n'
            f'}}\n'
        ),
        "windows/src/updater.rs": 'const UA: &str = concat!("VelaHost-Windows/", env!("CARGO_PKG_VERSION"));\n',
        "packaging/homebrew/Casks/vela.rb": (
            f'cask "vela" do\n  version "{version}"\n  sha256 "{"0" * 64}"\nend\n'
        ),
        "site/index.html": (
            f'<span data-i18n="heroBadge">v{version} · MIT</span>\n'
            f'<a id="cta-win-download" href="{cta_href}">Win</a>\n'
            f'<span data-i18n="winCardFiles">Vela-{version}-win64-setup.exe</span>\n'
            f'<span data-i18n="footerBrand">Vela v{version} · MIT</span>\n'
        ),
        "site/app.js": (
            f'var COPY = {{ zh: {{ heroBadge: "v{version} · zh", winCardFiles: "Vela-{version}-win64-setup.exe", '
            f'noteWin: "安装版 Vela-{version}-win64-setup.exe", footerBrand: "Vela v{version} · zh" }}, '
            f'en: {{ heroBadge: "v{version} · en", winCardFiles: "Vela-{version}-win64-setup.exe", '
            f'noteWin: "Installer Vela-{version}-win64-setup.exe", footerBrand: "Vela v{version} · en" }} }};\n'
        ),
        "windows/ui/index.html": (
            f'<div id="version-meta">v{version} · MIT</div>\n'
            f'<span id="about-version-pill">v{version}</span>\n'
        ),
    }
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")


def run_self_test() -> None:
    # 1. Strict SemVer 2.0 parity checks (aligned with core/vela-domain/src/semver.rs)
    assert parse_semver(" v0.6.2 ") == parse_semver("V0.6.2")
    assert parse_semver("0.6.2-0") < parse_semver("0.6.2--1")
    assert parse_semver("0.6.2-rc.2") < parse_semver("0.6.2-rc.10")
    assert parse_semver("0.6.2-rc.10") < parse_semver("0.6.2")
    assert parse_semver("0.6.2+build.1") == parse_semver("0.6.2+build.2")
    for bad in ("", "0.6", "01.0.0", "0.01.0", "0.6.00", "vv0.6.2", "0.6.2-", "0.6.2+", "0.6.2-01", "0.6.2+..", "0.6.2-rc..1"):
        try:
            parse_semver(bad)
        except ValueError:
            pass
        else:
            raise AssertionError(f"Expected ValueError for invalid SemVer {bad!r}")

    with tempfile.TemporaryDirectory(prefix="vela-versync-selftest-") as tmp:
        root = Path(tmp)
        _write_synthetic_repo(root, version="0.6.2", build=11, direct_win_cta=False)

        # Passing baseline + strict + valid tags (releases/latest CTA + winCardFiles)
        assert check_repo_version_sync(root, strict=False) == []
        assert check_repo_version_sync(root, strict=True, tag="v0.6.2") == []
        assert check_repo_version_sync(root, strict=True, tag="v0.6.2-rc.3") == []

        # Passing baseline with direct versioned Windows CTA URL
        _write_synthetic_repo(root, version="0.6.2", build=11, direct_win_cta=True)
        assert check_repo_version_sync(root, strict=True, tag="v0.6.2") == []

        # Invalid tags fail
        assert check_repo_version_sync(root, strict=True, tag="v0.6.3")
        assert check_repo_version_sync(root, strict=True, tag="vv0.6.2")
        assert check_repo_version_sync(root, strict=True, tag="v0.6.2-01")

        # Each drifted file must be detected cleanly
        mutations = [
            ("packaging/homebrew/Casks/vela.rb", 'version "0.6.2"', 'version "0.5.0"'),
            ("site/index.html", "Vela-0.6.2-win64-setup.exe", "Vela-0.6.1-win64-setup.exe"),
            ("site/app.js", 'footerBrand: "Vela v0.6.2 · en"', 'footerBrand: "Vela v0.6.1 · en"'),
            ("site/app.js", 'noteWin: "Installer Vela-0.6.2-win64-setup.exe"', 'noteWin: "Installer Vela-0.6.1-win64-setup.exe"'),
            ("windows/ui/index.html", 'id="about-version-pill">v0.6.2', 'id="about-version-pill">v0.6.1'),
            ("macos/Sources/VelaHostCore/VelaUpdater.swift", 'defaultBuild = "11"', 'defaultBuild = "5"'),
            ("scripts/build-macos-app.sh", "VELA_BUILD_NUMBER:-11", "VELA_BUILD_NUMBER:-9"),
        ]
        for rel, old, new in mutations:
            _write_synthetic_repo(root, version="0.6.2", build=11, direct_win_cta=False)
            p = root / rel
            text = p.read_text(encoding="utf-8")
            assert old in text
            p.write_text(text.replace(old, new, 1), encoding="utf-8")
            errs = check_repo_version_sync(root, strict=True)
            assert errs, f"Expected drift detection for mutation in {rel}"

    print("[vela] check-version-sync.py self-test passed (SemVer 2.0 + passing & 7 failing fixtures).")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Verify Vela cross-platform version & build sync.")
    parser.add_argument(
        "--tag",
        default="",
        help="Optional release tag (e.g. v0.6.1 or v0.6.1-rc.1) to validate against manifests.",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Require exact full-semver match in updater defaults and User-Agent strings.",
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
        help="Run built-in SemVer 2.0 and synthetic fixture self-tests.",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        run_self_test()
        return 0

    root = args.root.resolve() if args.root else Path(__file__).resolve().parent.parent
    errors = check_repo_version_sync(root, tag=args.tag, strict=args.strict)
    if errors:
        print("ERROR: Version/build synchronization check failed:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    manifest_version = read_rust_version(root / "core/Cargo.toml")
    build_num = read_android_version_code(root / "android/app/build.gradle.kts")
    print(
        f"[vela] All manifests, Cask, site, Windows UI, and build numbers synchronized "
        f"(version={manifest_version}, build={build_num})."
    )
    if args.tag:
        print(f"[vela] Release tag '{args.tag}' matches manifest version '{manifest_version}'.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
