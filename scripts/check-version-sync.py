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


def read_rust_workspace_license(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(text)
        lic = data.get("workspace", {}).get("package", {}).get("license")
        if isinstance(lic, str) and lic.strip():
            return lic.strip()
    except ModuleNotFoundError:
        pass

    in_ws_pkg = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_ws_pkg = stripped == "[workspace.package]"
            continue
        if in_ws_pkg:
            m = re.match(r'^license\s*=\s*"([^"]+)"', stripped)
            if m:
                return m.group(1).strip()
    raise RuntimeError(f"Could not find [workspace.package] license in {cargo_toml}")


def read_rust_package_license(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    try:
        import tomllib  # type: ignore[import-not-found]

        data = tomllib.loads(text)
        lic = data.get("package", {}).get("license")
        if isinstance(lic, str) and lic.strip():
            return lic.strip()
    except ModuleNotFoundError:
        pass

    in_pkg = False
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_pkg = stripped == "[package]"
            continue
        if in_pkg:
            m = re.match(r'^license\s*=\s*"([^"]+)"', stripped)
            if m:
                return m.group(1).strip()
    raise RuntimeError(f"Could not find [package] license in {cargo_toml}")


def check_license_consistency(root: Path, manifest_semver: SemVer | None) -> list[str]:
    """Enforce v0.8+ AGPL-3.0-or-later + MIT protocol/doc license consistency across manifests & UI."""
    if manifest_semver is None or (manifest_semver.major, manifest_semver.minor) < (0, 8):
        return []

    errors: list[str] = []

    try:
        core_lic = read_rust_workspace_license(root / "core/Cargo.toml")
        if core_lic != "AGPL-3.0-or-later":
            errors.append(f"core/Cargo.toml [workspace.package] license={core_lic!r}, expected 'AGPL-3.0-or-later'")
    except RuntimeError as exc:
        errors.append(str(exc))

    try:
        win_lic = read_rust_package_license(root / "windows/Cargo.toml")
        if win_lic != "AGPL-3.0-or-later":
            errors.append(f"windows/Cargo.toml [package] license={win_lic!r}, expected 'AGPL-3.0-or-later'")
    except RuntimeError as exc:
        errors.append(str(exc))

    proto_cargo = root / "core/vela-protocol/Cargo.toml"
    if not proto_cargo.is_file():
        errors.append("Missing core/vela-protocol/Cargo.toml")
    else:
        try:
            proto_lic = read_rust_package_license(proto_cargo)
            if proto_lic != "MIT":
                errors.append(f"core/vela-protocol/Cargo.toml [package] license={proto_lic!r}, expected 'MIT'")
        except RuntimeError as exc:
            errors.append(str(exc))

    root_agpl = root / "LICENSE"
    if not root_agpl.is_file() or "GNU AFFERO GENERAL PUBLIC LICENSE" not in root_agpl.read_text(encoding="utf-8", errors="replace"):
        errors.append("LICENSE must exist and contain GNU AFFERO GENERAL PUBLIC LICENSE text")

    root_mit = root / "LICENSE-MIT"
    proto_mit = root / "core/vela-protocol/LICENSE"
    if not root_mit.is_file():
        errors.append("Missing root LICENSE-MIT")
    else:
        mit_text = root_mit.read_text(encoding="utf-8", errors="replace")
        if "MIT License" not in mit_text or "Copyright (c) 2026 Surfire" not in mit_text:
            errors.append("LICENSE-MIT must contain standard MIT License text with 'Copyright (c) 2026 Surfire'")
        if not proto_mit.is_file():
            errors.append("Missing core/vela-protocol/LICENSE")
        elif root_mit.read_bytes() != proto_mit.read_bytes():
            errors.append("core/vela-protocol/LICENSE must match root LICENSE-MIT byte-for-byte")

    source_md = root / "SOURCE.md"
    if not source_md.is_file() or "AGPL-3.0-or-later" not in source_md.read_text(encoding="utf-8", errors="replace"):
        errors.append("SOURCE.md must exist and document AGPL-3.0-or-later corresponding source instructions")

    third_party = root / "THIRD_PARTY.md"
    if not third_party.is_file():
        errors.append("Missing THIRD_PARTY.md")
    else:
        tp_text = third_party.read_text(encoding="utf-8", errors="replace")
        if "released under the [MIT License](LICENSE)" in tp_text:
            errors.append("THIRD_PARTY.md still states Vela is released under [MIT License](LICENSE)")
        if "AGPL-3.0-or-later" not in tp_text or "LICENSE-MIT" not in tp_text:
            errors.append("THIRD_PARTY.md must document both AGPL-3.0-or-later and LICENSE-MIT exceptions")

    win_build_rs = root / "windows/build.rs"
    if not win_build_rs.is_file():
        errors.append("Missing windows/build.rs")
    else:
        br_text = win_build_rs.read_text(encoding="utf-8", errors="replace")
        if 'res.set("LegalCopyright", "MIT License")' in br_text:
            errors.append('windows/build.rs still sets LegalCopyright to "MIT License"')
        if 'res.set("LegalCopyright", "Copyright (c) 2026 Surfire")' not in br_text:
            errors.append('windows/build.rs must set LegalCopyright to "Copyright (c) 2026 Surfire"')

    win_html = root / "windows/ui/index.html"
    if win_html.is_file():
        html_text = win_html.read_text(encoding="utf-8", errors="replace")
        meta_m = re.search(r'id="version-meta"[^>]*>([^<]+)<', html_text)
        if not meta_m or "· AGPL-3.0-or-later" not in meta_m.group(1):
            errors.append("windows/ui/index.html #version-meta must display '· AGPL-3.0-or-later'")

    win_app_js = root / "windows/ui/app.js"
    if not win_app_js.is_file():
        errors.append("Missing windows/ui/app.js")
    else:
        js_text = win_app_js.read_text(encoding="utf-8", errors="replace")
        if "${verLabel} · MIT" in js_text:
            errors.append("windows/ui/app.js still renders '${verLabel} · MIT' in #version-meta")
        if "${verLabel} · AGPL-3.0-or-later" not in js_text:
            errors.append("windows/ui/app.js must render '${verLabel} · AGPL-3.0-or-later' in #version-meta")

    macos_main = root / "macos/Sources/VelaHostApp/VelaHostMain.swift"
    if not macos_main.is_file():
        errors.append("Missing macos/Sources/VelaHostApp/VelaHostMain.swift")
    else:
        mm_text = macos_main.read_text(encoding="utf-8", errors="replace")
        if "Vela Host (MIT)" in mm_text:
            errors.append("macos/Sources/VelaHostApp/VelaHostMain.swift still prints 'Vela Host (MIT)'")
        if "Vela Host (AGPL-3.0-or-later)" not in mm_text:
            errors.append("macos/Sources/VelaHostApp/VelaHostMain.swift must print 'Vela Host (AGPL-3.0-or-later)'")

    macos_settings = root / "macos/Sources/VelaHostApp/VelaSettingsWindow.swift"
    if not macos_settings.is_file():
        errors.append("Missing macos/Sources/VelaHostApp/VelaSettingsWindow.swift")
    else:
        ms_text = macos_settings.read_text(encoding="utf-8", errors="replace")
        if 'title: "MIT License"' in ms_text:
            errors.append('macos/Sources/VelaHostApp/VelaSettingsWindow.swift still displays title: "MIT License"')
        if 'title: "AGPL-3.0-or-later"' not in ms_text:
            errors.append('macos/Sources/VelaHostApp/VelaSettingsWindow.swift must display title: "AGPL-3.0-or-later"')

    pr_tpl = root / ".github/PULL_REQUEST_TEMPLATE.md"
    if not pr_tpl.is_file():
        errors.append("Missing .github/PULL_REQUEST_TEMPLATE.md")
    else:
        pr_text = pr_tpl.read_text(encoding="utf-8", errors="replace")
        if "licensed under the [MIT License](../LICENSE)" in pr_text:
            errors.append(".github/PULL_REQUEST_TEMPLATE.md still links [MIT License](../LICENSE)")
        if "AGPL-3.0-or-later" not in pr_text or "LICENSE-MIT" not in pr_text:
            errors.append(".github/PULL_REQUEST_TEMPLATE.md must reference AGPL-3.0-or-later and LICENSE-MIT")

    return errors


def check_windows_pe_version_contract(
    versions: dict[str, str],
    parsed_versions: dict[str, SemVer],
) -> list[str]:
    """Ensure Windows PE FileVersion sources use strictly numeric X.Y.Z without prerelease/build suffixes.

    `windows/build.rs` embeds `windows/Cargo.toml`'s version into the PE `VS_VERSION_INFO`
    `FileVersion`, and `scripts/verify-artifact-metadata.py` requires `FileVersion` to start
    with the numeric `X.Y.Z` prefix. Prerelease identifiers (e.g. `-rc.1`) belong on the git
    release tag rather than Windows manifests.
    """
    errors: list[str] = []
    for source in ("windows/Cargo.toml", "windows/installer/vela.iss"):
        ver = versions.get(source)
        sv = parsed_versions.get(source)
        if ver is None or sv is None:
            continue
        if sv.is_prerelease or sv.build_meta is not None or ver != sv.base:
            errors.append(
                f"{source}: version '{ver}' must be strictly numeric X.Y.Z (expected '{sv.base}') "
                f"for Windows PE FileVersion parity with verify-artifact-metadata.py "
                f"(prerelease suffixes like '-rc.N' belong on the git tag, not in Windows manifests)"
            )
    return errors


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

    # Enforce numeric X.Y.Z contract on Windows PE FileVersion sources before release builds run.
    errors.extend(check_windows_pe_version_contract(versions, parsed_versions))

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

    errors.extend(check_license_consistency(root, manifest_semver))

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
    sv = parse_semver(version, allow_v_prefix=False)
    is_agpl_era = (sv.major, sv.minor) >= (0, 8)
    mit_text = (
        "MIT License\n\n"
        "Copyright (c) 2026 Surfire\n\n"
        "Permission is hereby granted, free of charge, to any person obtaining a copy\n"
    )
    win_meta_license = "AGPL-3.0-or-later" if is_agpl_era else "MIT"
    files = {
        "core/Cargo.toml": (
            f'[workspace.package]\nversion = "{version}"\n'
            + ('license = "AGPL-3.0-or-later"\n' if is_agpl_era else 'license = "MIT"\n')
        ),
        "core/vela-protocol/Cargo.toml": '[package]\nname = "vela-protocol"\nlicense = "MIT"\n',
        "windows/Cargo.toml": (
            f'[package]\nname = "vela-win"\nversion = "{version}"\n'
            + ('license = "AGPL-3.0-or-later"\n' if is_agpl_era else 'license = "MIT"\n')
        ),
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
            f'<span data-i18n="heroBadge">v{version} · {win_meta_license}</span>\n'
            f'<a id="cta-win-download" href="{cta_href}">Win</a>\n'
            f'<span data-i18n="winCardFiles">Vela-{version}-win64-setup.exe</span>\n'
            f'<span data-i18n="footerBrand">Vela v{version} · {win_meta_license}</span>\n'
        ),
        "site/app.js": (
            f'var COPY = {{ zh: {{ heroBadge: "v{version} · zh", winCardFiles: "Vela-{version}-win64-setup.exe", '
            f'noteWin: "安装版 Vela-{version}-win64-setup.exe", footerBrand: "Vela v{version} · zh" }}, '
            f'en: {{ heroBadge: "v{version} · en", winCardFiles: "Vela-{version}-win64-setup.exe", '
            f'noteWin: "Installer Vela-{version}-win64-setup.exe", footerBrand: "Vela v{version} · en" }} }};\n'
        ),
        "windows/ui/index.html": (
            f'<div id="version-meta">v{version} · {win_meta_license}</div>\n'
            f'<span id="about-version-pill">v{version}</span>\n'
        ),
        "windows/ui/app.js": f'if (verMeta) verMeta.textContent = `${{verLabel}} · {win_meta_license}`;\n',
        "windows/build.rs": 'res.set("LegalCopyright", "Copyright (c) 2026 Surfire");\n',
        "macos/Sources/VelaHostApp/VelaHostMain.swift": (
            'print("  Vela Host (AGPL-3.0-or-later) listening on UDP :\\(info.port)")\n'
        ),
        "macos/Sources/VelaHostApp/VelaSettingsWindow.swift": (
            'secondaryLinkButton(title: "AGPL-3.0-or-later", icon: "doc.text", url: VelaUpdater.licenseURL)\n'
        ),
        "LICENSE": "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3, 19 November 2007\n",
        "LICENSE-MIT": mit_text,
        "core/vela-protocol/LICENSE": mit_text,
        "SOURCE.md": "# Corresponding Source\nAGPL-3.0-or-later\n",
        "THIRD_PARTY.md": "AGPL-3.0-or-later + [MIT License](LICENSE-MIT)\n",
        ".github/PULL_REQUEST_TEMPLATE.md": "- [ ] Licensed under AGPL-3.0-or-later / [LICENSE-MIT](../LICENSE-MIT)\n",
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

        # v0.8+ license consistency passing baselines (GA + RC)
        _write_synthetic_repo(root, version="0.8.0", build=40, direct_win_cta=False)
        assert check_repo_version_sync(root, strict=True, tag="v0.8.0") == []
        assert check_repo_version_sync(root, strict=True, tag="v0.8.0-rc.2") == []

        # Negative license consistency mutations must all be caught
        license_mutations = [
            ("core/vela-protocol/LICENSE", "Copyright (c) 2026 Surfire", "Copyright (c) 2025 Other"),
            ("windows/build.rs", 'res.set("LegalCopyright", "Copyright (c) 2026 Surfire")', 'res.set("LegalCopyright", "MIT License")'),
            ("windows/ui/index.html", "· AGPL-3.0-or-later", "· AGPL-3.0"),
            ("windows/ui/app.js", "${verLabel} · AGPL-3.0-or-later", "${verLabel} · MIT"),
            ("macos/Sources/VelaHostApp/VelaHostMain.swift", "Vela Host (AGPL-3.0-or-later)", "Vela Host (MIT)"),
            ("macos/Sources/VelaHostApp/VelaSettingsWindow.swift", 'title: "AGPL-3.0-or-later"', 'title: "MIT License"'),
            ("THIRD_PARTY.md", "AGPL-3.0-or-later + [MIT License](LICENSE-MIT)", "released under the [MIT License](LICENSE)"),
            (".github/PULL_REQUEST_TEMPLATE.md", "AGPL-3.0-or-later / [LICENSE-MIT](../LICENSE-MIT)", "licensed under the [MIT License](../LICENSE)"),
            ("core/Cargo.toml", 'license = "AGPL-3.0-or-later"', 'license = "MIT"'),
        ]
        for rel, old, new in license_mutations:
            _write_synthetic_repo(root, version="0.8.0", build=40, direct_win_cta=False)
            p = root / rel
            text = p.read_text(encoding="utf-8")
            assert old in text
            p.write_text(text.replace(old, new, 1), encoding="utf-8")
            errs = check_repo_version_sync(root, strict=True)
            assert errs, f"Expected license drift detection for mutation in {rel}"

        # Missing SOURCE.md must also fail
        _write_synthetic_repo(root, version="0.8.0", build=40, direct_win_cta=False)
        (root / "SOURCE.md").unlink()
        assert check_repo_version_sync(root, strict=True), "Expected error when SOURCE.md is missing"

        # Windows PE FileVersion guard: prerelease/build suffixes in Windows manifests must fail statically
        _write_synthetic_repo(root, version="0.9.1-rc.1", build=71, direct_win_cta=False)
        pe_errs = check_repo_version_sync(root, strict=True, tag="v0.9.1-rc.1")
        assert any("windows/Cargo.toml" in e and "FileVersion" in e for e in pe_errs), pe_errs
        assert any("windows/installer/vela.iss" in e and "FileVersion" in e for e in pe_errs), pe_errs

        # Individual Windows manifest prerelease/build-meta mutations must also be caught
        for rel, old, new in (
            ("windows/Cargo.toml", 'version = "0.9.1"', 'version = "0.9.1-rc.1"'),
            ("windows/Cargo.toml", 'version = "0.9.1"', 'version = "0.9.1+build.71"'),
            ("windows/installer/vela.iss", '#define MyAppVersion "0.9.1"', '#define MyAppVersion "0.9.1-rc.1"'),
        ):
            _write_synthetic_repo(root, version="0.9.1", build=71, direct_win_cta=False)
            p = root / rel
            p.write_text(p.read_text(encoding="utf-8").replace(old, new, 1), encoding="utf-8")
            errs = check_repo_version_sync(root, strict=True, tag="v0.9.1-rc.1")
            assert any(rel in e and "FileVersion" in e for e in errs), f"Expected PE FileVersion guard for {rel}: {errs}"

        # Numeric base manifests with prerelease tag must pass cleanly
        _write_synthetic_repo(root, version="0.9.1", build=71, direct_win_cta=False)
        assert check_repo_version_sync(root, strict=True, tag="v0.9.1-rc.1") == []

    print("[vela] check-version-sync.py self-test passed (SemVer 2.0 + Windows PE FileVersion + version & v0.8+ license gates).")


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
