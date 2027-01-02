#!/usr/bin/env python3
"""Verify release and CI artifact metadata across macOS, Windows, and Android.

Zero external dependencies (Python 3 stdlib only).

Subcommands:
  macos    Verify VelaHost.app, Vela-macos-arm64.zip, or Vela-macos-arm64.dmg.
  windows  Verify vela-win.exe Win32 VS_VERSION_INFO and optional Inno Setup installer.
  android  Verify Android APK native JNI lib and manifest package/versionName/versionCode.

Flags:
  --self-test  Run synthetic positive and negative verification tests in a temp directory.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import zipfile

EXPECTED_MACOS_BUNDLE_ID = "app.vela.host"
EXPECTED_MACOS_EXECUTABLE = "VelaHost"
EXPECTED_WINDOWS_PRODUCT_NAME = "Vela Host"
EXPECTED_WINDOWS_COPYRIGHT = "Copyright (c) 2026 Surfire"
EXPECTED_ANDROID_PACKAGE = "app.vela.android"
EXPECTED_ANDROID_JNI_LIB = "lib/arm64-v8a/libvela_ffi.so"
SUPPORTED_ANDROID_ABIS: tuple[str, ...] = ("arm64-v8a", "armeabi-v7a")
ANDROID_ABI_APK_NAME: dict[str, str] = {
    "arm64-v8a": "Vela-android-arm64.apk",
    "armeabi-v7a": "Vela-android-armv7.apk",
}
ANDROID_ABI_ELF_SPEC: dict[str, tuple[int, int]] = {
    "arm64-v8a": (2, 183),  # ELFCLASS64, EM_AARCH64
    "armeabi-v7a": (1, 40),  # ELFCLASS32, EM_ARM
}
REQUIRED_LICENSE_FILES: tuple[str, ...] = (
    "LICENSE",
    "LICENSE-MIT",
    "THIRD_PARTY.md",
    "SOURCE.md",
)

SEMVER_PREFIX_RE = re.compile(r"^(\d+\.\d+\.\d+)(?:[-+].*)?$")
SHA256_LOWER_HEX_RE = re.compile(r"^[0-9a-f]{64}$")
MAX_WINDOWS_ASSET_BYTES = 256 * 1024 * 1024
AAPT2_PACKAGE_RE = re.compile(
    r"package:\s+name='([^']+)'\s+versionCode='(\d+)'\s+versionName='([^']*)'"
)


class MetadataVerificationError(RuntimeError):
    """Raised when an artifact fails metadata verification."""


def _parse_positive_int(raw: str, label: str) -> int:
    text = str(raw).strip()
    if not text.isdigit() or int(text) <= 0:
        raise MetadataVerificationError(f"{label} must be a positive integer, got {raw!r}")
    return int(text)


def _extract_numeric_semver_prefix(version: str) -> str:
    match = SEMVER_PREFIX_RE.match(version.strip())
    if not match:
        raise MetadataVerificationError(
            f"Expected version {version!r} does not start with major.minor.patch"
        )
    return match.group(1)


# ---------------------------------------------------------------------------
# macOS verification
# ---------------------------------------------------------------------------


def _verify_macos_plist_bytes(
    plist_bytes: bytes,
    expected_version: str,
    expected_build: int,
    source_label: str,
) -> dict[str, str]:
    try:
        info = plistlib.loads(plist_bytes)
    except Exception as exc:  # noqa: BLE001
        raise MetadataVerificationError(
            f"{source_label}: failed to parse Info.plist: {exc}"
        ) from exc

    if not isinstance(info, dict):
        raise MetadataVerificationError(f"{source_label}: Info.plist root is not a dict")

    bundle_id = info.get("CFBundleIdentifier")
    short_version = info.get("CFBundleShortVersionString")
    bundle_version = info.get("CFBundleVersion")

    errors: list[str] = []
    if bundle_id != EXPECTED_MACOS_BUNDLE_ID:
        errors.append(
            f"CFBundleIdentifier={bundle_id!r}, expected {EXPECTED_MACOS_BUNDLE_ID!r}"
        )
    if short_version != expected_version:
        errors.append(
            f"CFBundleShortVersionString={short_version!r}, expected {expected_version!r}"
        )

    try:
        actual_build = _parse_positive_int(str(bundle_version), "CFBundleVersion")
    except MetadataVerificationError:
        errors.append(
            f"CFBundleVersion={bundle_version!r} is not a positive integer (expected {expected_build})"
        )
    else:
        if actual_build != expected_build:
            errors.append(f"CFBundleVersion={actual_build}, expected {expected_build}")

    if errors:
        raise MetadataVerificationError(f"{source_label}: " + "; ".join(errors))

    return {
        "bundle_id": str(bundle_id),
        "version": str(short_version),
        "build": str(bundle_version),
    }


def _verify_required_files_in_dir(
    directory: Path,
    required_files: tuple[str, ...],
    source_label: str,
) -> None:
    if not directory.is_dir():
        raise MetadataVerificationError(f"{source_label}: missing required license directory {directory}")
    missing: list[str] = []
    for name in required_files:
        candidate = directory / name
        if not candidate.is_file() or candidate.stat().st_size == 0:
            missing.append(name)
    if missing:
        raise MetadataVerificationError(
            f"{source_label}: missing or empty license/source file(s): {', '.join(missing)}"
        )


def _verify_required_files_in_zip(
    infos: dict[str, zipfile.ZipInfo],
    prefix: str,
    required_files: tuple[str, ...],
    source_label: str,
) -> None:
    norm_infos = {k.replace("\\", "/"): v for k, v in infos.items()}
    missing: list[str] = []
    for name in required_files:
        member = f"{prefix}{name}"
        info = norm_infos.get(member)
        if info is None or info.file_size == 0:
            missing.append(member)
    if missing:
        raise MetadataVerificationError(
            f"{source_label}: missing or empty archive license/source entry(s): {', '.join(missing)}"
        )


def verify_macos_app(app_path: Path, expected_version: str, expected_build: int) -> dict[str, str]:
    if not app_path.is_dir():
        raise MetadataVerificationError(f"macOS app bundle not found: {app_path}")

    plist_path = app_path / "Contents" / "Info.plist"
    if not plist_path.is_file():
        raise MetadataVerificationError(f"Missing Contents/Info.plist in {app_path}")

    binary_path = app_path / "Contents" / "MacOS" / EXPECTED_MACOS_EXECUTABLE
    if not binary_path.is_file() or binary_path.stat().st_size == 0:
        raise MetadataVerificationError(
            f"Missing or empty Contents/MacOS/{EXPECTED_MACOS_EXECUTABLE} in {app_path}"
        )

    _verify_required_files_in_dir(
        app_path / "Contents" / "Resources" / "Licenses",
        REQUIRED_LICENSE_FILES,
        source_label=str(app_path),
    )

    return _verify_macos_plist_bytes(
        plist_path.read_bytes(),
        expected_version=expected_version,
        expected_build=expected_build,
        source_label=str(app_path),
    )


def verify_macos_zip(zip_path: Path, expected_version: str, expected_build: int) -> dict[str, str]:
    if not zip_path.is_file():
        raise MetadataVerificationError(f"macOS ZIP archive not found: {zip_path}")

    try:
        zf = zipfile.ZipFile(zip_path, "r")
    except zipfile.BadZipFile as exc:
        raise MetadataVerificationError(f"Invalid ZIP archive {zip_path}: {exc}") from exc

    with zf:
        infos = {info.filename: info for info in zf.infolist()}
        plist_candidates = [
            name for name in infos if name.endswith(".app/Contents/Info.plist")
        ]
        if not plist_candidates:
            raise MetadataVerificationError(
                f"{zip_path}: no *.app/Contents/Info.plist found in archive"
            )
        plist_member = sorted(plist_candidates)[0]
        app_prefix = plist_member[: -len("Contents/Info.plist")]
        binary_member = f"{app_prefix}Contents/MacOS/{EXPECTED_MACOS_EXECUTABLE}"
        binary_info = infos.get(binary_member)
        if binary_info is None or binary_info.file_size == 0:
            raise MetadataVerificationError(
                f"{zip_path}: missing or empty {binary_member}"
            )
        _verify_required_files_in_zip(
            infos,
            f"{app_prefix}Contents/Resources/Licenses/",
            REQUIRED_LICENSE_FILES,
            source_label=str(zip_path),
        )
        plist_bytes = zf.read(plist_member)

    return _verify_macos_plist_bytes(
        plist_bytes,
        expected_version=expected_version,
        expected_build=expected_build,
        source_label=f"{zip_path}:{plist_member}",
    )


def verify_macos_dmg(dmg_path: Path, expected_version: str, expected_build: int) -> dict[str, str]:
    if not dmg_path.is_file():
        raise MetadataVerificationError(f"macOS DMG not found: {dmg_path}")
    hdiutil = shutil.which("hdiutil")
    if not hdiutil:
        raise MetadataVerificationError(
            f"Cannot inspect DMG {dmg_path}: hdiutil is only available on macOS"
        )

    with tempfile.TemporaryDirectory(prefix="vela-dmg-verify-") as mount_dir:
        attach = subprocess.run(
            [
                hdiutil,
                "attach",
                "-nobrowse",
                "-readonly",
                "-mountpoint",
                mount_dir,
                str(dmg_path),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        if attach.returncode != 0:
            raise MetadataVerificationError(
                f"Failed to mount DMG {dmg_path}: {attach.stderr.strip() or attach.stdout.strip()}"
            )
        try:
            app_path = Path(mount_dir) / "VelaHost.app"
            return verify_macos_app(app_path, expected_version, expected_build)
        finally:
            subprocess.run(
                [hdiutil, "detach", mount_dir, "-force"],
                capture_output=True,
                text=True,
                check=False,
            )


# ---------------------------------------------------------------------------
# Windows PE / VS_VERSION_INFO pure-Python verification
# ---------------------------------------------------------------------------


def _align4(offset: int) -> int:
    return (offset + 3) & ~3


def _read_utf16le_z(data: bytes, offset: int, limit: int) -> tuple[str, int]:
    pos = offset
    while pos + 1 < limit:
        if data[pos] == 0 and data[pos + 1] == 0:
            return data[offset:pos].decode("utf-16-le", errors="replace"), pos + 2
        pos += 2
    raise MetadataVerificationError("Unterminated UTF-16LE string in VS_VERSION_INFO")


def parse_vs_version_info_strings(data: bytes) -> dict[str, str]:
    """Parse Win32 VS_VERSION_INFO StringFileInfo key/value pairs from PE or raw blob."""
    marker = "VS_VERSION_INFO\x00".encode("utf-16-le")
    search_pos = 0
    last_error: str | None = None

    while True:
        idx = data.find(marker, search_pos)
        if idx < 0:
            break
        search_pos = idx + 2
        if idx < 6:
            continue

        root_start = idx - 6
        w_length, w_val_len, w_type = struct.unpack_from("<HHH", data, root_start)
        if w_length < 6 + len(marker) or root_start + w_length > len(data):
            last_error = f"invalid VS_VERSION_INFO block length {w_length} at offset {root_start}"
            continue
        if w_type not in (0, 1):
            continue

        root_end = root_start + w_length
        pos = root_start + _align4(6 + len(marker))

        # Skip optional VS_FIXEDFILEINFO (52 bytes, signature 0xFEEF04BD)
        if w_val_len > 0:
            if pos + w_val_len > root_end:
                last_error = "VS_FIXEDFILEINFO exceeds VS_VERSION_INFO bounds"
                continue
            if w_val_len >= 4:
                sig = struct.unpack_from("<I", data, pos)[0]
                if sig != 0xFEEF04BD:
                    last_error = f"unexpected VS_FIXEDFILEINFO signature 0x{sig:08x}"
                    continue
            pos = root_start + _align4((pos - root_start) + w_val_len)

        strings: dict[str, str] = {}
        while pos + 6 <= root_end:
            c_len, _c_val_len, _c_type = struct.unpack_from("<HHH", data, pos)
            if c_len < 6 or pos + c_len > root_end:
                break
            c_end = pos + c_len
            c_key, c_key_end = _read_utf16le_z(data, pos + 6, c_end)

            if c_key == "StringFileInfo":
                t_pos = root_start + _align4(c_key_end - root_start)
                while t_pos + 6 <= c_end:
                    t_len, _t_val_len, _t_type = struct.unpack_from("<HHH", data, t_pos)
                    if t_len < 6 or t_pos + t_len > c_end:
                        break
                    t_end = t_pos + t_len
                    _lang_cp, t_key_end = _read_utf16le_z(data, t_pos + 6, t_end)
                    s_pos = root_start + _align4(t_key_end - root_start)
                    while s_pos + 6 <= t_end:
                        s_len, s_val_len, s_type = struct.unpack_from("<HHH", data, s_pos)
                        if s_len < 6 or s_pos + s_len > t_end:
                            break
                        s_end = s_pos + s_len
                        s_key, s_key_end = _read_utf16le_z(data, s_pos + 6, s_end)
                        v_pos = root_start + _align4(s_key_end - root_start)
                        if s_val_len > 0 and v_pos < s_end:
                            byte_len = s_val_len * 2 if s_type == 1 else s_val_len
                            v_slice = data[v_pos : min(v_pos + byte_len, s_end)]
                            if len(v_slice) % 2 == 1:
                                v_slice = v_slice[:-1]
                            s_val = v_slice.decode("utf-16-le", errors="replace").rstrip("\x00")
                        else:
                            s_val = ""
                        if s_key:
                            strings[s_key] = s_val
                        s_pos = root_start + _align4(s_end - root_start)
                    t_pos = root_start + _align4(t_end - root_start)

            pos = root_start + _align4(c_end - root_start)

        if strings:
            return strings

    detail = f" ({last_error})" if last_error else ""
    raise MetadataVerificationError(
        f"Could not find valid Win32 VS_VERSION_INFO StringFileInfo resource{detail}"
    )


def _sha256_file_hex(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(64 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def _validate_github_release_asset_url(raw: object, field_name: str, expected_suffix: str | None = None) -> str:
    if not isinstance(raw, str) or not raw.strip() or any(ch.isspace() for ch in raw):
        raise MetadataVerificationError(f"{field_name} must be a non-empty HTTPS URL without whitespace")
    if not raw.startswith("https://github.com/"):
        raise MetadataVerificationError(f"{field_name} must start with https://github.com/, got {raw!r}")
    if ".." in raw or "@" in raw or "\\" in raw:
        raise MetadataVerificationError(f"{field_name} contains disallowed characters: {raw!r}")
    if "/releases/download/" not in raw:
        raise MetadataVerificationError(f"{field_name} must point to a GitHub Releases download path: {raw!r}")
    if expected_suffix and not raw.endswith(expected_suffix):
        raise MetadataVerificationError(
            f"{field_name} {raw!r} must end with {expected_suffix!r}"
        )
    return raw


def verify_windows_update_manifest(
    manifest_path: Path,
    expected_version: str,
    expected_build: int | None = None,
    exe_path: Path | None = None,
    installer_path: Path | None = None,
    portable_zip_path: Path | None = None,
) -> None:
    if not manifest_path.is_file() or manifest_path.stat().st_size == 0:
        raise MetadataVerificationError(f"Windows update manifest missing or empty: {manifest_path}")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        raise MetadataVerificationError(f"{manifest_path}: invalid JSON: {exc}") from exc
    if not isinstance(manifest, dict):
        raise MetadataVerificationError(f"{manifest_path}: manifest root must be a JSON object")

    ver = manifest.get("version")
    if ver != expected_version:
        raise MetadataVerificationError(
            f"{manifest_path}: version={ver!r}, expected {expected_version!r}"
        )
    if expected_build is not None:
        build_val = str(manifest.get("build", "")).strip()
        if build_val != str(expected_build):
            raise MetadataVerificationError(
                f"{manifest_path}: build={build_val!r}, expected {str(expected_build)!r}"
            )

    _validate_github_release_asset_url(manifest.get("url"), f"{manifest_path}: url", "-win64-setup.exe")
    sha = manifest.get("sha256")
    if not isinstance(sha, str) or not SHA256_LOWER_HEX_RE.fullmatch(sha):
        raise MetadataVerificationError(f"{manifest_path}: sha256 must be 64 lowercase hex characters")
    size = manifest.get("size")
    if not isinstance(size, int) or isinstance(size, bool) or not (0 < size <= MAX_WINDOWS_ASSET_BYTES):
        raise MetadataVerificationError(f"{manifest_path}: size must be an integer within 1..={MAX_WINDOWS_ASSET_BYTES}")
    if installer_path is not None and installer_path.is_file():
        actual_inst_size = installer_path.stat().st_size
        actual_inst_sha = _sha256_file_hex(installer_path)
        if size != actual_inst_size:
            raise MetadataVerificationError(
                f"{manifest_path}: size={size} does not match installer byte size {actual_inst_size}"
            )
        if sha != actual_inst_sha:
            raise MetadataVerificationError(
                f"{manifest_path}: sha256={sha} does not match installer sha256 {actual_inst_sha}"
            )

    portable_keys = ("portable_url", "portable_sha256", "portable_size", "exe_sha256")
    present_portable_keys = [k for k in portable_keys if manifest.get(k) is not None]
    if present_portable_keys:
        missing_portable_keys = [k for k in portable_keys if manifest.get(k) is None]
        if missing_portable_keys:
            raise MetadataVerificationError(
                f"{manifest_path}: partial portable fields; missing {', '.join(missing_portable_keys)}"
            )
        _validate_github_release_asset_url(
            manifest.get("portable_url"),
            f"{manifest_path}: portable_url",
            "/Vela-windows-x64-portable.zip",
        )
        p_sha = manifest.get("portable_sha256")
        if not isinstance(p_sha, str) or not SHA256_LOWER_HEX_RE.fullmatch(p_sha):
            raise MetadataVerificationError(
                f"{manifest_path}: portable_sha256 must be 64 lowercase hex characters"
            )
        p_size = manifest.get("portable_size")
        if not isinstance(p_size, int) or isinstance(p_size, bool) or not (0 < p_size <= MAX_WINDOWS_ASSET_BYTES):
            raise MetadataVerificationError(
                f"{manifest_path}: portable_size must be an integer within 1..={MAX_WINDOWS_ASSET_BYTES}"
            )
        e_sha = manifest.get("exe_sha256")
        if not isinstance(e_sha, str) or not SHA256_LOWER_HEX_RE.fullmatch(e_sha):
            raise MetadataVerificationError(
                f"{manifest_path}: exe_sha256 must be 64 lowercase hex characters"
            )

        if exe_path is not None and exe_path.is_file():
            actual_exe_sha = _sha256_file_hex(exe_path)
            if e_sha != actual_exe_sha:
                raise MetadataVerificationError(
                    f"{manifest_path}: exe_sha256={e_sha} does not match vela-win.exe sha256 {actual_exe_sha}"
                )

        if portable_zip_path is not None and portable_zip_path.is_file():
            actual_zip_size = portable_zip_path.stat().st_size
            actual_zip_sha = _sha256_file_hex(portable_zip_path)
            if p_size != actual_zip_size:
                raise MetadataVerificationError(
                    f"{manifest_path}: portable_size={p_size} does not match portable ZIP size {actual_zip_size}"
                )
            if p_sha != actual_zip_sha:
                raise MetadataVerificationError(
                    f"{manifest_path}: portable_sha256={p_sha} does not match portable ZIP sha256 {actual_zip_sha}"
                )
            with zipfile.ZipFile(portable_zip_path, "r") as zf:
                zipped_exe_sha = hashlib.sha256(zf.read("vela-win.exe")).hexdigest()
            if e_sha != zipped_exe_sha:
                raise MetadataVerificationError(
                    f"{manifest_path}: exe_sha256={e_sha} does not match zipped vela-win.exe sha256 {zipped_exe_sha}"
                )


def verify_windows_portable_zip(zip_path: Path) -> None:
    if not zip_path.is_file() or zip_path.stat().st_size == 0:
        raise MetadataVerificationError(f"Windows portable ZIP missing or empty: {zip_path}")
    try:
        zf = zipfile.ZipFile(zip_path, "r")
    except zipfile.BadZipFile as exc:
        raise MetadataVerificationError(f"Invalid Windows portable ZIP {zip_path}: {exc}") from exc

    with zf:
        infos = {info.filename.replace("\\", "/"): info for info in zf.infolist()}
        exe_info = infos.get("vela-win.exe")
        if exe_info is None or exe_info.file_size == 0:
            raise MetadataVerificationError(f"{zip_path}: missing or empty vela-win.exe")
        _verify_required_files_in_zip(
            infos,
            "Licenses/",
            REQUIRED_LICENSE_FILES,
            source_label=str(zip_path),
        )


def verify_windows(
    exe_path: Path,
    expected_version: str,
    expected_build: int | None = None,
    installer_path: Path | None = None,
    portable_zip_path: Path | None = None,
    license_dir: Path | None = None,
    manifest_path: Path | None = None,
) -> dict[str, str]:
    if not exe_path.is_file() or exe_path.stat().st_size == 0:
        raise MetadataVerificationError(f"Windows executable missing or empty: {exe_path}")

    numeric_prefix = _extract_numeric_semver_prefix(expected_version)
    if expected_build is not None:
        _parse_positive_int(str(expected_build), "expected-build")

    strings = parse_vs_version_info_strings(exe_path.read_bytes())
    product_version = strings.get("ProductVersion")
    file_version = strings.get("FileVersion")
    product_name = strings.get("ProductName")
    legal_copyright = strings.get("LegalCopyright")

    errors: list[str] = []
    if product_version != expected_version:
        errors.append(
            f"ProductVersion={product_version!r}, expected {expected_version!r}"
        )

    if not file_version or not (
        file_version == numeric_prefix or file_version.startswith(f"{numeric_prefix}.")
    ):
        errors.append(
            f"FileVersion={file_version!r}, expected numeric prefix {numeric_prefix!r}"
        )

    if product_name is not None and product_name != EXPECTED_WINDOWS_PRODUCT_NAME:
        errors.append(
            f"ProductName={product_name!r}, expected {EXPECTED_WINDOWS_PRODUCT_NAME!r}"
        )

    if legal_copyright is not None and legal_copyright != EXPECTED_WINDOWS_COPYRIGHT:
        errors.append(
            f"LegalCopyright={legal_copyright!r}, expected {EXPECTED_WINDOWS_COPYRIGHT!r}"
        )

    if installer_path is not None:
        if not installer_path.is_file() or installer_path.stat().st_size == 0:
            errors.append(f"Installer missing or empty: {installer_path}")
        elif expected_version not in installer_path.name:
            errors.append(
                f"Installer filename {installer_path.name!r} does not contain expected version {expected_version!r}"
            )

    if portable_zip_path is not None:
        try:
            verify_windows_portable_zip(portable_zip_path)
        except MetadataVerificationError as exc:
            errors.append(str(exc))

    if license_dir is not None:
        try:
            _verify_required_files_in_dir(
                license_dir,
                REQUIRED_LICENSE_FILES,
                source_label=str(license_dir),
            )
        except MetadataVerificationError as exc:
            errors.append(str(exc))

    if manifest_path is not None:
        try:
            verify_windows_update_manifest(
                manifest_path,
                expected_version=expected_version,
                expected_build=expected_build,
                exe_path=exe_path,
                installer_path=installer_path,
                portable_zip_path=portable_zip_path,
            )
        except MetadataVerificationError as exc:
            errors.append(str(exc))

    if errors:
        raise MetadataVerificationError(f"{exe_path}: " + "; ".join(errors))

    return {
        "product_version": str(product_version),
        "file_version": str(file_version),
        "product_name": str(product_name or ""),
        "expected_build": str(expected_build) if expected_build is not None else "",
    }


# ---------------------------------------------------------------------------
# Android APK verification (aapt2 + pure-Python AXML fallback)
# ---------------------------------------------------------------------------


def _version_sort_key(path: Path) -> tuple[int, ...]:
    parts = re.findall(r"\d+", path.parent.name)
    return tuple(int(p) for p in parts) if parts else (0,)


def find_aapt2() -> str | None:
    direct = shutil.which("aapt2")
    if direct:
        return direct

    sdk_roots: list[Path] = []
    for env_key in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        val = os.environ.get(env_key, "").strip()
        if val:
            sdk_roots.append(Path(val))
    sdk_roots.extend(
        [
            Path.home() / "Library" / "Android" / "sdk",
            Path("/usr/local/lib/android/sdk"),
        ]
    )

    candidates: list[Path] = []
    exe_name = "aapt2.exe" if os.name == "nt" else "aapt2"
    for root in sdk_roots:
        bt_dir = root / "build-tools"
        if not bt_dir.is_dir():
            continue
        for child in bt_dir.iterdir():
            tool = child / exe_name
            if tool.is_file() and os.access(tool, os.X_OK):
                candidates.append(tool)

    if not candidates:
        return None
    candidates.sort(key=_version_sort_key)
    return str(candidates[-1])


def _read_axml_string_pool(data: bytes, chunk_start: int, chunk_size: int) -> list[str]:
    string_count, _style_count, flags, strings_start, _styles_start = struct.unpack_from(
        "<IIIII", data, chunk_start + 8
    )
    is_utf8 = bool(flags & (1 << 8))
    offsets_base = chunk_start + 28
    pool_base = chunk_start + strings_start
    chunk_end = chunk_start + chunk_size

    strings: list[str] = []
    for i in range(string_count):
        rel_off = struct.unpack_from("<I", data, offsets_base + i * 4)[0]
        pos = pool_base + rel_off
        if pos >= chunk_end:
            strings.append("")
            continue
        if is_utf8:
            # 1- or 2-byte UTF-16 char length, then 1- or 2-byte UTF-8 byte length
            first = data[pos]
            pos += 2 if (first & 0x80) else 1
            b_len = data[pos]
            if b_len & 0x80:
                b_len = ((b_len & 0x7F) << 8) | data[pos + 1]
                pos += 2
            else:
                pos += 1
            raw = data[pos : min(pos + b_len, chunk_end)]
            strings.append(raw.decode("utf-8", errors="replace"))
        else:
            u16_len = struct.unpack_from("<H", data, pos)[0]
            pos += 2
            if u16_len & 0x8000:
                low = struct.unpack_from("<H", data, pos)[0]
                u16_len = ((u16_len & 0x7FFF) << 16) | low
                pos += 2
            raw = data[pos : min(pos + u16_len * 2, chunk_end)]
            strings.append(raw.decode("utf-16-le", errors="replace"))
    return strings


def parse_android_manifest_axml(data: bytes) -> dict[str, str]:
    """Minimal pure-Python binary AndroidManifest.xml (AXML) parser for <manifest>."""
    if len(data) < 8:
        raise MetadataVerificationError("AndroidManifest.xml is truncated")
    doc_type, header_size, doc_size = struct.unpack_from("<HHI", data, 0)
    if doc_type != 0x0003:
        raise MetadataVerificationError(
            f"AndroidManifest.xml is not binary AXML (type=0x{doc_type:04x})"
        )

    limit = min(doc_size, len(data))
    pos = header_size
    string_pool: list[str] = []
    manifest_attrs: dict[str, str] = {}

    while pos + 8 <= limit:
        chunk_type, chunk_hdr_size, chunk_size = struct.unpack_from("<HHI", data, pos)
        if chunk_size < 8 or pos + chunk_size > limit:
            break

        if chunk_type == 0x0001:  # RES_STRING_POOL_TYPE
            string_pool = _read_axml_string_pool(data, pos, chunk_size)
        elif chunk_type == 0x0102:  # RES_XML_START_ELEMENT_TYPE
            body_pos = pos + chunk_hdr_size
            if body_pos + 20 <= pos + chunk_size:
                _ns, name_idx, attr_start, attr_size, attr_count = struct.unpack_from(
                    "<iiHHH", data, body_pos
                )
                elem_name = (
                    string_pool[name_idx]
                    if 0 <= name_idx < len(string_pool)
                    else ""
                )
                if elem_name == "manifest":
                    attrs_pos = body_pos + attr_start
                    for i in range(attr_count):
                        a_pos = attrs_pos + i * attr_size
                        if a_pos + 20 > pos + chunk_size:
                            break
                        _a_ns, a_name_idx, a_raw_idx, _tv_size, _res0, data_type, attr_data = (
                            struct.unpack_from("<iiiHBBI", data, a_pos)
                        )
                        if not (0 <= a_name_idx < len(string_pool)):
                            continue
                        attr_name = string_pool[a_name_idx]
                        if attr_name in ("package", "versionName"):
                            if 0 <= a_raw_idx < len(string_pool):
                                manifest_attrs[attr_name] = string_pool[a_raw_idx]
                            elif data_type == 0x03 and 0 <= attr_data < len(string_pool):
                                manifest_attrs[attr_name] = string_pool[attr_data]
                        elif attr_name == "versionCode":
                            if data_type in (0x10, 0x11):  # TYPE_INT_DEC / TYPE_INT_HEX
                                manifest_attrs[attr_name] = str(attr_data)
                            elif 0 <= a_raw_idx < len(string_pool):
                                manifest_attrs[attr_name] = string_pool[a_raw_idx]
                    break
        pos += chunk_size

    if not manifest_attrs:
        raise MetadataVerificationError(
            "Failed to locate <manifest> attributes in binary AndroidManifest.xml"
        )
    return manifest_attrs


def _verify_android_apk_abis(
    infos: dict[str, zipfile.ZipInfo],
    expected_abi: str,
    source_label: str,
    zf: zipfile.ZipFile | None = None,
) -> None:
    if expected_abi not in SUPPORTED_ANDROID_ABIS:
        raise MetadataVerificationError(
            f"{source_label}: unsupported expected Android ABI {expected_abi!r} "
            f"(expected one of {', '.join(SUPPORTED_ANDROID_ABIS)})"
        )
    expected_jni_lib = f"lib/{expected_abi}/libvela_ffi.so"
    jni_info = infos.get(expected_jni_lib)
    if jni_info is None or jni_info.file_size == 0:
        raise MetadataVerificationError(
            f"{source_label}: missing or empty native library {expected_jni_lib}"
        )

    found_abis: set[str] = set()
    for name, info in infos.items():
        if info.is_dir():
            continue
        norm = name.replace("\\", "/")
        parts = norm.split("/")
        if len(parts) >= 3 and parts[0] == "lib" and parts[1]:
            found_abis.add(parts[1])
    unexpected_abis = sorted(abi for abi in found_abis if abi != expected_abi)
    if unexpected_abis:
        raise MetadataVerificationError(
            f"{source_label}: unexpected native ABI(s) {', '.join(unexpected_abis)} "
            f"in {expected_abi} APK (must contain only {expected_abi})"
        )

    if zf is not None:
        header = zf.read(expected_jni_lib)[:20]
        if len(header) == 20 and header[:4] == b"\x7fELF":
            expected_class, expected_machine = ANDROID_ABI_ELF_SPEC[expected_abi]
            actual_class = header[4]
            actual_machine = struct.unpack_from("<H", header, 18)[0]
            if actual_class != expected_class or actual_machine != expected_machine:
                raise MetadataVerificationError(
                    f"{source_label}: {expected_jni_lib} ELF header mismatch "
                    f"(class={actual_class}, machine={actual_machine}; "
                    f"expected class={expected_class}, machine={expected_machine} for {expected_abi})"
                )


def verify_android_update_manifest(
    manifest_path: Path,
    expected_version: str,
    expected_build: int | None = None,
    apk_paths_by_abi: dict[str, Path] | None = None,
) -> None:
    if not manifest_path.is_file() or manifest_path.stat().st_size == 0:
        raise MetadataVerificationError(f"Android update manifest missing or empty: {manifest_path}")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        raise MetadataVerificationError(f"{manifest_path}: invalid JSON: {exc}") from exc
    if not isinstance(manifest, dict):
        raise MetadataVerificationError(f"{manifest_path}: manifest root must be a JSON object")

    ver = manifest.get("version")
    if ver != expected_version:
        raise MetadataVerificationError(
            f"{manifest_path}: version={ver!r}, expected {expected_version!r}"
        )
    if expected_build is not None:
        actual_code = manifest.get("version_code")
        if actual_code != expected_build:
            raise MetadataVerificationError(
                f"{manifest_path}: version_code={actual_code!r}, expected {expected_build!r}"
            )

    top_url = _validate_github_release_asset_url(
        manifest.get("url"),
        f"{manifest_path}: url",
        f"/{ANDROID_ABI_APK_NAME['arm64-v8a']}",
    )
    top_sha = manifest.get("sha256")
    if not isinstance(top_sha, str) or not SHA256_LOWER_HEX_RE.fullmatch(top_sha):
        raise MetadataVerificationError(f"{manifest_path}: sha256 must be 64 lowercase hex characters")

    apks = apk_paths_by_abi or {}
    if "arm64-v8a" in apks and apks["arm64-v8a"].is_file():
        actual_arm64_sha = _sha256_file_hex(apks["arm64-v8a"])
        if top_sha != actual_arm64_sha:
            raise MetadataVerificationError(
                f"{manifest_path}: sha256={top_sha} does not match arm64 APK sha256 {actual_arm64_sha}"
            )

    abis = manifest.get("abis")
    if abis is None:
        if any(abi != "arm64-v8a" for abi in apks):
            raise MetadataVerificationError(
                f"{manifest_path}: missing 'abis' map required for non-arm64 APK(s)"
            )
        return

    if not isinstance(abis, dict) or not abis:
        raise MetadataVerificationError(f"{manifest_path}: 'abis' must be a non-empty JSON object")

    if "arm64-v8a" not in abis:
        raise MetadataVerificationError(f"{manifest_path}: 'abis' must include 'arm64-v8a'")

    for abi, entry in abis.items():
        if abi not in SUPPORTED_ANDROID_ABIS:
            raise MetadataVerificationError(f"{manifest_path}: unsupported ABI key {abi!r} in 'abis'")
        if not isinstance(entry, dict):
            raise MetadataVerificationError(f"{manifest_path}: abis[{abi!r}] must be a JSON object")
        abi_url = _validate_github_release_asset_url(
            entry.get("url"),
            f"{manifest_path}: abis.{abi}.url",
            f"/{ANDROID_ABI_APK_NAME[abi]}",
        )
        abi_sha = entry.get("sha256")
        if not isinstance(abi_sha, str) or not SHA256_LOWER_HEX_RE.fullmatch(abi_sha):
            raise MetadataVerificationError(
                f"{manifest_path}: abis.{abi}.sha256 must be 64 lowercase hex characters"
            )
        if abi == "arm64-v8a":
            if abi_url != top_url or abi_sha != top_sha:
                raise MetadataVerificationError(
                    f"{manifest_path}: abis.arm64-v8a url/sha256 must match top-level url/sha256"
                )
        if abi in apks and apks[abi].is_file():
            actual_sha = _sha256_file_hex(apks[abi])
            if abi_sha != actual_sha:
                raise MetadataVerificationError(
                    f"{manifest_path}: abis.{abi}.sha256={abi_sha} does not match {apks[abi].name} sha256 {actual_sha}"
                )

    for abi in apks:
        if abi not in abis:
            raise MetadataVerificationError(
                f"{manifest_path}: 'abis' is missing entry for packaged ABI {abi!r}"
            )


def verify_android_apk(
    apk_path: Path,
    expected_version: str,
    expected_build: int,
    require_aapt2: bool = False,
    expected_abi: str = "arm64-v8a",
    manifest_path: Path | None = None,
) -> dict[str, str]:
    if not apk_path.is_file() or apk_path.stat().st_size == 0:
        raise MetadataVerificationError(f"Android APK missing or empty: {apk_path}")

    try:
        zf = zipfile.ZipFile(apk_path, "r")
    except zipfile.BadZipFile as exc:
        raise MetadataVerificationError(f"Invalid APK/ZIP archive {apk_path}: {exc}") from exc

    with zf:
        infos = {info.filename: info for info in zf.infolist()}
        _verify_android_apk_abis(infos, expected_abi, source_label=str(apk_path), zf=zf)
        manifest_info = infos.get("AndroidManifest.xml")
        if manifest_info is None or manifest_info.file_size == 0:
            raise MetadataVerificationError(
                f"{apk_path}: missing or empty AndroidManifest.xml"
            )
        _verify_required_files_in_zip(
            infos,
            "assets/licenses/",
            REQUIRED_LICENSE_FILES,
            source_label=str(apk_path),
        )
        manifest_bytes = zf.read("AndroidManifest.xml")

    aapt2 = find_aapt2()
    parser_used = "axml-fallback"
    pkg_name: str | None = None
    ver_code_raw: str | None = None
    ver_name: str | None = None

    if aapt2:
        proc = subprocess.run(
            [aapt2, "dump", "badging", str(apk_path)],
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise MetadataVerificationError(
                f"aapt2 dump badging failed for {apk_path}: {proc.stderr.strip() or proc.stdout.strip()}"
            )
        match = AAPT2_PACKAGE_RE.search(proc.stdout)
        if not match:
            raise MetadataVerificationError(
                f"aapt2 dump badging did not contain package header for {apk_path}"
            )
        pkg_name, ver_code_raw, ver_name = match.group(1), match.group(2), match.group(3)
        parser_used = f"aapt2 ({aapt2})"
    else:
        if require_aapt2:
            raise MetadataVerificationError(
                "aapt2 not found in PATH or Android SDK build-tools (--require-aapt2 set)"
            )
        attrs = parse_android_manifest_axml(manifest_bytes)
        pkg_name = attrs.get("package")
        ver_code_raw = attrs.get("versionCode")
        ver_name = attrs.get("versionName")

    errors: list[str] = []
    if pkg_name != EXPECTED_ANDROID_PACKAGE:
        errors.append(f"package={pkg_name!r}, expected {EXPECTED_ANDROID_PACKAGE!r}")
    if ver_name != expected_version:
        errors.append(f"versionName={ver_name!r}, expected {expected_version!r}")
    try:
        actual_code = _parse_positive_int(str(ver_code_raw), "versionCode")
    except MetadataVerificationError:
        errors.append(
            f"versionCode={ver_code_raw!r} is not a positive integer (expected {expected_build})"
        )
    else:
        if actual_code != expected_build:
            errors.append(f"versionCode={actual_code}, expected {expected_build}")

    if manifest_path is not None:
        try:
            verify_android_update_manifest(
                manifest_path,
                expected_version=expected_version,
                expected_build=expected_build,
                apk_paths_by_abi={expected_abi: apk_path},
            )
        except MetadataVerificationError as exc:
            errors.append(str(exc))

    if errors:
        raise MetadataVerificationError(f"{apk_path}: " + "; ".join(errors))

    return {
        "package": str(pkg_name),
        "version": str(ver_name),
        "build": str(ver_code_raw),
        "abi": expected_abi,
        "parser": parser_used,
    }


def verify_source_tarball(tar_path: Path, tag: str) -> None:
    if not tar_path.is_file() or tar_path.stat().st_size == 0:
        raise MetadataVerificationError(f"Corresponding source archive missing or empty: {tar_path}")
    prefix = f"Vela-{tag}/"
    required_members = [*(f"{prefix}{name}" for name in REQUIRED_LICENSE_FILES), f"{prefix}core/vela-protocol/LICENSE"]
    try:
        with tarfile.open(tar_path, "r:gz") as tf:
            members = {m.name: m for m in tf.getmembers() if m.isfile()}
    except (tarfile.TarError, OSError) as exc:
        raise MetadataVerificationError(f"Invalid source tarball {tar_path}: {exc}") from exc

    missing = [name for name in required_members if name not in members or members[name].size == 0]
    if missing:
        raise MetadataVerificationError(
            f"{tar_path}: missing or empty source entry(s): {', '.join(missing)}"
        )


def verify_release_dir(release_dir: Path, tag: str) -> dict[str, str]:
    """Verify combined release directory includes license attachments, exact corresponding source tarball, and archive license contents."""
    if not release_dir.is_dir():
        raise MetadataVerificationError(f"Release asset directory not found: {release_dir}")

    _verify_required_files_in_dir(release_dir, REQUIRED_LICENSE_FILES, source_label=str(release_dir))

    src_tar = release_dir / f"Vela-{tag}-src.tar.gz"
    verify_source_tarball(src_tar, tag)

    checked: list[str] = ["licenses", src_tar.name]

    macos_zip = release_dir / "Vela-macos-arm64.zip"
    if macos_zip.is_file():
        with zipfile.ZipFile(macos_zip, "r") as zf:
            infos = {info.filename: info for info in zf.infolist()}
            plist_candidates = [name for name in infos if name.endswith(".app/Contents/Info.plist")]
            if not plist_candidates:
                raise MetadataVerificationError(f"{macos_zip}: no *.app/Contents/Info.plist found")
            app_prefix = sorted(plist_candidates)[0][: -len("Contents/Info.plist")]
            _verify_required_files_in_zip(
                infos,
                f"{app_prefix}Contents/Resources/Licenses/",
                REQUIRED_LICENSE_FILES,
                source_label=str(macos_zip),
            )
        checked.append(macos_zip.name)

    win_zip = release_dir / "Vela-windows-x64-portable.zip"
    if win_zip.is_file():
        verify_windows_portable_zip(win_zip)
        checked.append(win_zip.name)

    win_manifest = release_dir / "vela-update-windows.json"
    if win_manifest.is_file():
        expected_ver = tag[1:] if tag.startswith("v") else tag
        installer_cand = release_dir / f"Vela-{expected_ver}-win64-setup.exe"
        verify_windows_update_manifest(
            win_manifest,
            expected_version=expected_ver,
            installer_path=installer_cand if installer_cand.is_file() else None,
            portable_zip_path=win_zip if win_zip.is_file() else None,
        )
        checked.append(win_manifest.name)

    android_apks_by_abi: dict[str, Path] = {}
    for abi, apk_name in ANDROID_ABI_APK_NAME.items():
        android_apk = release_dir / apk_name
        if android_apk.is_file():
            with zipfile.ZipFile(android_apk, "r") as zf:
                infos = {info.filename: info for info in zf.infolist()}
                _verify_android_apk_abis(infos, abi, source_label=str(android_apk), zf=zf)
                _verify_required_files_in_zip(
                    infos,
                    "assets/licenses/",
                    REQUIRED_LICENSE_FILES,
                    source_label=str(android_apk),
                )
            android_apks_by_abi[abi] = android_apk
            checked.append(android_apk.name)

    android_manifest = release_dir / "vela-update-android.json"
    if android_manifest.is_file():
        expected_ver = tag[1:] if tag.startswith("v") else tag
        verify_android_update_manifest(
            android_manifest,
            expected_version=expected_ver,
            apk_paths_by_abi=android_apks_by_abi or None,
        )
        checked.append(android_manifest.name)

    return {"tag": tag, "checked": ", ".join(checked)}


# ---------------------------------------------------------------------------
# Synthetic builders for --self-test
# ---------------------------------------------------------------------------


def _pad4(buf: bytes) -> bytes:
    rem = len(buf) % 4
    return buf if rem == 0 else buf + b"\x00" * (4 - rem)


def _build_vs_string_block(key: str, value: str) -> bytes:
    key_bytes = (key + "\x00").encode("utf-16-le")
    val_bytes = (value + "\x00").encode("utf-16-le")
    header_and_key = _pad4(struct.pack("<HHH", 0, len(value) + 1, 1) + key_bytes)
    block = header_and_key + val_bytes
    return struct.pack("<H", len(block)) + block[2:]


def _build_vs_version_info_blob(entries: dict[str, str]) -> bytes:
    string_blocks = b"".join(_pad4(_build_vs_string_block(k, v)) for k, v in entries.items())
    table_key = ("040904b0\x00").encode("utf-16-le")
    table_head = _pad4(struct.pack("<HHH", 0, 0, 1) + table_key)
    table = table_head + string_blocks
    table = struct.pack("<H", len(table)) + table[2:]

    sfi_key = ("StringFileInfo\x00").encode("utf-16-le")
    sfi_head = _pad4(struct.pack("<HHH", 0, 0, 1) + sfi_key)
    sfi = sfi_head + table
    sfi = struct.pack("<H", len(sfi)) + sfi[2:]

    fixed = struct.pack("<13I", 0xFEEF04BD, 0x00010000, 0x00000007, 0x00040000, 0x00000007, 0x00040000, 0x3F, 0, 0x40004, 1, 0, 0, 0)
    root_key = ("VS_VERSION_INFO\x00").encode("utf-16-le")
    root_head = _pad4(struct.pack("<HHH", 0, len(fixed), 0) + root_key)
    root = _pad4(root_head + fixed) + sfi
    root = struct.pack("<H", len(root)) + root[2:]
    return b"MZ" + b"\x00" * 62 + root


def _build_synthetic_axml(package: str, version_name: str, version_code: int) -> bytes:
    strings = ["manifest", "package", "versionName", "versionCode", package, version_name]
    offsets: list[int] = []
    blob = bytearray()
    for s in strings:
        offsets.append(len(blob))
        raw = s.encode("utf-8")
        blob.append(len(s))
        blob.append(len(raw))
        blob.extend(raw)
        blob.append(0)
    pool_bytes = _pad4(bytes(blob))
    strings_start = 28 + 4 * len(strings)
    sp_size = strings_start + len(pool_bytes)
    sp_chunk = (
        struct.pack("<HHI", 0x0001, 28, sp_size)
        + struct.pack("<IIIII", len(strings), 0, 1 << 8, strings_start, 0)
        + b"".join(struct.pack("<I", off) for off in offsets)
        + pool_bytes
    )

    attrs = [
        (-1, 1, 4, 8, 0, 0x03, 4),  # package
        (-1, 2, 5, 8, 0, 0x03, 5),  # versionName
        (-1, 3, -1, 8, 0, 0x10, version_code),  # versionCode
    ]
    attrs_bytes = b"".join(struct.pack("<iiiHBBI", *a) for a in attrs)
    elem_body = struct.pack("<iiHHHHHH", -1, 0, 20, 20, len(attrs), 0, 0, 0) + attrs_bytes
    elem_chunk = struct.pack("<HHIII", 0x0102, 16, 16 + len(elem_body), 1, 0xFFFFFFFF) + elem_body

    total = 8 + len(sp_chunk) + len(elem_chunk)
    return struct.pack("<HHI", 0x0003, 8, total) + sp_chunk + elem_chunk


def _expect_fail(label: str, fn) -> None:
    try:
        fn()
    except MetadataVerificationError:
        return
    raise AssertionError(f"Self-test case {label!r} unexpectedly passed")


def run_self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="vela-meta-selftest-") as tmp:
        root = Path(tmp)

        # 1. macOS .app & .zip positive + negative cases
        def make_app(
            name: str,
            bundle_id: str,
            ver: str,
            build: str,
            with_bin: bool = True,
            omit_license: str | None = None,
        ) -> Path:
            app = root / name
            (app / "Contents" / "MacOS").mkdir(parents=True, exist_ok=True)
            lic_dir = app / "Contents" / "Resources" / "Licenses"
            lic_dir.mkdir(parents=True, exist_ok=True)
            for lic in REQUIRED_LICENSE_FILES:
                if lic != omit_license:
                    (lic_dir / lic).write_text(f"synthetic {lic}\n", encoding="utf-8")
            plist_data = {
                "CFBundleIdentifier": bundle_id,
                "CFBundleShortVersionString": ver,
                "CFBundleVersion": build,
                "CFBundleExecutable": EXPECTED_MACOS_EXECUTABLE,
            }
            (app / "Contents" / "Info.plist").write_bytes(plistlib.dumps(plist_data))
            if with_bin:
                (app / "Contents" / "MacOS" / EXPECTED_MACOS_EXECUTABLE).write_bytes(b"#!/bin/sh\n")
            return app

        good_app = make_app("VelaHost.app", EXPECTED_MACOS_BUNDLE_ID, "0.8.0-rc.2", "40")
        res = verify_macos_app(good_app, "0.8.0-rc.2", 40)
        assert res["version"] == "0.8.0-rc.2" and res["build"] == "40"

        good_zip = root / "Vela-macos-arm64.zip"
        with zipfile.ZipFile(good_zip, "w") as zf:
            for p in sorted(good_app.rglob("*")):
                if p.is_file():
                    zf.write(p, p.relative_to(root).as_posix())
        res_zip = verify_macos_zip(good_zip, "0.8.0-rc.2", 40)
        assert res_zip["bundle_id"] == EXPECTED_MACOS_BUNDLE_ID

        no_lic_app = make_app("NoLic.app", EXPECTED_MACOS_BUNDLE_ID, "0.8.0-rc.2", "40", omit_license="SOURCE.md")
        _expect_fail("macos-missing-license-app", lambda: verify_macos_app(no_lic_app, "0.8.0-rc.2", 40))

        no_lic_zip = root / "NoLic-macos.zip"
        with zipfile.ZipFile(no_lic_zip, "w") as zf:
            for p in sorted(no_lic_app.rglob("*")):
                if p.is_file():
                    zf.write(p, p.relative_to(root).as_posix())
        _expect_fail("macos-missing-license-zip", lambda: verify_macos_zip(no_lic_zip, "0.8.0-rc.2", 40))

        bad_ver_app = make_app("BadVer.app", EXPECTED_MACOS_BUNDLE_ID, "0.8.0", "40")
        _expect_fail("macos-version-mismatch", lambda: verify_macos_app(bad_ver_app, "0.8.0-rc.2", 40))

        bad_id_app = make_app("BadId.app", "com.example.wrong", "0.8.0-rc.2", "40")
        _expect_fail("macos-wrong-bundle-id", lambda: verify_macos_app(bad_id_app, "0.8.0-rc.2", 40))

        no_bin_app = make_app("NoBin.app", EXPECTED_MACOS_BUNDLE_ID, "0.8.0-rc.2", "40", with_bin=False)
        _expect_fail("macos-missing-binary", lambda: verify_macos_app(no_bin_app, "0.8.0-rc.2", 40))

        # 2. Windows PE VS_VERSION_INFO + portable ZIP + license dir positive + negative cases
        good_exe = root / "vela-win.exe"
        good_exe.write_bytes(
            _build_vs_version_info_blob(
                {
                    "ProductName": EXPECTED_WINDOWS_PRODUCT_NAME,
                    "ProductVersion": "0.8.0-rc.2",
                    "FileVersion": "0.8.0.0",
                    "LegalCopyright": EXPECTED_WINDOWS_COPYRIGHT,
                }
            )
        )
        good_installer = root / "Vela-0.8.0-rc.2-win64-setup.exe"
        good_installer.write_bytes(b"setup-payload")

        good_portable_zip = root / "Vela-windows-x64-portable.zip"
        with zipfile.ZipFile(good_portable_zip, "w") as zf:
            zf.writestr("vela-win.exe", good_exe.read_bytes())
            for lic in REQUIRED_LICENSE_FILES:
                zf.writestr(f"Licenses/{lic}", f"synthetic {lic}\n")

        good_win_manifest = root / "vela-update-windows.json"
        good_win_manifest.write_text(
            json.dumps(
                {
                    "version": "0.8.0-rc.2",
                    "build": "40",
                    "url": "https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.2/Vela-0.8.0-rc.2-win64-setup.exe",
                    "sha256": _sha256_file_hex(good_installer),
                    "size": good_installer.stat().st_size,
                    "portable_url": "https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.2/Vela-windows-x64-portable.zip",
                    "portable_sha256": _sha256_file_hex(good_portable_zip),
                    "portable_size": good_portable_zip.stat().st_size,
                    "exe_sha256": _sha256_file_hex(good_exe),
                    "notes": "Windows release",
                    "min_windows": "10.0.19041",
                }
            ),
            encoding="utf-8",
        )

        good_lic_dir = root / "win-licenses"
        good_lic_dir.mkdir()
        for lic in REQUIRED_LICENSE_FILES:
            (good_lic_dir / lic).write_text(f"synthetic {lic}\n", encoding="utf-8")

        win_res = verify_windows(
            good_exe,
            "0.8.0-rc.2",
            expected_build=40,
            installer_path=good_installer,
            portable_zip_path=good_portable_zip,
            license_dir=good_lic_dir,
            manifest_path=good_win_manifest,
        )
        assert win_res["product_version"] == "0.8.0-rc.2"

        # Legacy manifest without portable fields remains valid for backwards compatibility.
        legacy_win_manifest = root / "vela-update-windows-legacy.json"
        legacy_win_manifest.write_text(
            json.dumps(
                {
                    "version": "0.8.0-rc.2",
                    "build": "40",
                    "url": "https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.2/Vela-0.8.0-rc.2-win64-setup.exe",
                    "sha256": _sha256_file_hex(good_installer),
                    "size": good_installer.stat().st_size,
                }
            ),
            encoding="utf-8",
        )
        verify_windows_update_manifest(
            legacy_win_manifest,
            expected_version="0.8.0-rc.2",
            expected_build=40,
            installer_path=good_installer,
        )

        # Negative manifest checks: tampered exe_sha256 and untrusted portable_url must fail.
        bad_exe_sha_manifest = root / "vela-update-windows-bad-exe-sha.json"
        bad_exe_sha_manifest.write_text(
            good_win_manifest.read_text(encoding="utf-8").replace(
                _sha256_file_hex(good_exe), "0" * 64
            ),
            encoding="utf-8",
        )
        _expect_fail(
            "windows-manifest-bad-exe-sha256",
            lambda: verify_windows(
                good_exe,
                "0.8.0-rc.2",
                expected_build=40,
                installer_path=good_installer,
                portable_zip_path=good_portable_zip,
                manifest_path=bad_exe_sha_manifest,
            ),
        )

        bad_url_manifest = root / "vela-update-windows-bad-url.json"
        bad_url_manifest.write_text(
            good_win_manifest.read_text(encoding="utf-8").replace(
                "https://github.com/Surfire/Vela", "https://evil.example.com/Surfire/Vela"
            ),
            encoding="utf-8",
        )
        _expect_fail(
            "windows-manifest-untrusted-portable-url",
            lambda: verify_windows_update_manifest(bad_url_manifest, "0.8.0-rc.2"),
        )

        bad_copyright_exe = root / "vela-win-bad-copy.exe"
        bad_copyright_exe.write_bytes(
            _build_vs_version_info_blob(
                {
                    "ProductName": EXPECTED_WINDOWS_PRODUCT_NAME,
                    "ProductVersion": "0.8.0-rc.2",
                    "FileVersion": "0.8.0.0",
                    "LegalCopyright": "MIT License",
                }
            )
        )
        _expect_fail("windows-bad-copyright", lambda: verify_windows(bad_copyright_exe, "0.8.0-rc.2"))

        bad_portable_zip = root / "Vela-windows-no-lic.zip"
        with zipfile.ZipFile(bad_portable_zip, "w") as zf:
            zf.writestr("vela-win.exe", b"MZ-portable")
            zf.writestr("Licenses/LICENSE", "agpl\n")
        _expect_fail(
            "windows-portable-missing-licenses",
            lambda: verify_windows(good_exe, "0.8.0-rc.2", portable_zip_path=bad_portable_zip),
        )

        bad_exe = root / "vela-win-no-rc.exe"
        bad_exe.write_bytes(
            _build_vs_version_info_blob(
                {
                    "ProductName": EXPECTED_WINDOWS_PRODUCT_NAME,
                    "ProductVersion": "0.8.0",
                    "FileVersion": "0.8.0.0",
                    "LegalCopyright": EXPECTED_WINDOWS_COPYRIGHT,
                }
            )
        )
        _expect_fail("windows-missing-rc-suffix", lambda: verify_windows(bad_exe, "0.8.0-rc.2"))

        bad_installer = root / "Vela-0.8.0-win64-setup.exe"
        bad_installer.write_bytes(b"setup-payload")
        _expect_fail(
            "windows-installer-name-mismatch",
            lambda: verify_windows(good_exe, "0.8.0-rc.2", installer_path=bad_installer),
        )

        # 3. Android APK zip positive + negative cases (forcing pure-Python AXML fallback)
        def make_apk(
            name: str,
            pkg: str,
            ver: str,
            code: int,
            with_so: bool = True,
            omit_license: str | None = None,
            abis: tuple[str, ...] = ("arm64-v8a",),
        ) -> Path:
            apk = root / name
            with zipfile.ZipFile(apk, "w") as zf:
                zf.writestr("AndroidManifest.xml", _build_synthetic_axml(pkg, ver, code))
                if with_so:
                    for abi in abis:
                        zf.writestr(f"lib/{abi}/libvela_ffi.so", b"\x7fELFsynthetic")
                for lic in REQUIRED_LICENSE_FILES:
                    if lic != omit_license:
                        zf.writestr(f"assets/licenses/{lic}", f"synthetic {lic}\n")
            return apk

        good_apk = make_apk("Vela-android-arm64.apk", EXPECTED_ANDROID_PACKAGE, "0.8.0-rc.2", 40)
        good_armv7_apk = make_apk(
            "Vela-android-armv7.apk",
            EXPECTED_ANDROID_PACKAGE,
            "0.8.0-rc.2",
            40,
            abis=("armeabi-v7a",),
        )
        good_android_manifest = root / "vela-update-android.json"
        good_android_manifest.write_text(
            json.dumps(
                {
                    "version": "0.8.0-rc.2",
                    "version_code": 40,
                    "url": "https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.2/Vela-android-arm64.apk",
                    "sha256": _sha256_file_hex(good_apk),
                    "notes": "Android dual-ABI release",
                    "min_sdk": 28,
                    "abis": {
                        "arm64-v8a": {
                            "url": "https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.2/Vela-android-arm64.apk",
                            "sha256": _sha256_file_hex(good_apk),
                        },
                        "armeabi-v7a": {
                            "url": "https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.2/Vela-android-armv7.apk",
                            "sha256": _sha256_file_hex(good_armv7_apk),
                        },
                    },
                }
            ),
            encoding="utf-8",
        )
        with zipfile.ZipFile(good_apk, "r") as zf:
            attrs = parse_android_manifest_axml(zf.read("AndroidManifest.xml"))
        assert attrs == {
            "package": EXPECTED_ANDROID_PACKAGE,
            "versionName": "0.8.0-rc.2",
            "versionCode": "40",
        }

        # Run verify_android_apk with find_aapt2 temporarily patched to None to verify full fallback flow
        orig_find = globals()["find_aapt2"]
        try:
            globals()["find_aapt2"] = lambda: None
            apk_res = verify_android_apk(
                good_apk,
                "0.8.0-rc.2",
                40,
                require_aapt2=False,
                expected_abi="arm64-v8a",
                manifest_path=good_android_manifest,
            )
            assert apk_res["package"] == EXPECTED_ANDROID_PACKAGE
            assert apk_res["version"] == "0.8.0-rc.2"
            assert apk_res["build"] == "40"
            assert apk_res["abi"] == "arm64-v8a"

            armv7_res = verify_android_apk(
                good_armv7_apk,
                "0.8.0-rc.2",
                40,
                require_aapt2=False,
                expected_abi="armeabi-v7a",
                manifest_path=good_android_manifest,
            )
            assert armv7_res["abi"] == "armeabi-v7a"

            # Cross-ABI contamination must fail for both arm64 and armv7 APKs.
            fat_apk = make_apk(
                "fat-dual.apk",
                EXPECTED_ANDROID_PACKAGE,
                "0.8.0-rc.2",
                40,
                abis=("arm64-v8a", "armeabi-v7a"),
            )
            _expect_fail(
                "android-arm64-contains-armv7",
                lambda: verify_android_apk(fat_apk, "0.8.0-rc.2", 40, expected_abi="arm64-v8a"),
            )
            _expect_fail(
                "android-armv7-contains-arm64",
                lambda: verify_android_apk(fat_apk, "0.8.0-rc.2", 40, expected_abi="armeabi-v7a"),
            )
            _expect_fail(
                "android-armv7-wrong-abi-apk",
                lambda: verify_android_apk(good_apk, "0.8.0-rc.2", 40, expected_abi="armeabi-v7a"),
            )

            bad_armv7_manifest = root / "vela-update-android-bad-armv7.json"
            bad_armv7_manifest.write_text(
                good_android_manifest.read_text(encoding="utf-8").replace(
                    _sha256_file_hex(good_armv7_apk), "0" * 64
                ),
                encoding="utf-8",
            )
            _expect_fail(
                "android-manifest-bad-armv7-sha256",
                lambda: verify_android_apk(
                    good_armv7_apk,
                    "0.8.0-rc.2",
                    40,
                    expected_abi="armeabi-v7a",
                    manifest_path=bad_armv7_manifest,
                ),
            )

            no_so_apk = make_apk("no-so.apk", EXPECTED_ANDROID_PACKAGE, "0.8.0-rc.2", 40, with_so=False)
            _expect_fail("android-missing-jni-lib", lambda: verify_android_apk(no_so_apk, "0.8.0-rc.2", 40))

            no_lic_apk = make_apk("no-lic.apk", EXPECTED_ANDROID_PACKAGE, "0.8.0-rc.2", 40, omit_license="LICENSE-MIT")
            _expect_fail("android-missing-license", lambda: verify_android_apk(no_lic_apk, "0.8.0-rc.2", 40))

            bad_ver_apk = make_apk("bad-ver.apk", EXPECTED_ANDROID_PACKAGE, "0.8.0", 40)
            _expect_fail("android-version-mismatch", lambda: verify_android_apk(bad_ver_apk, "0.8.0-rc.2", 40))

            bad_pkg_apk = make_apk("bad-pkg.apk", "com.example.other", "0.8.0-rc.2", 40)
            _expect_fail("android-wrong-package", lambda: verify_android_apk(bad_pkg_apk, "0.8.0-rc.2", 40))

            _expect_fail(
                "android-require-aapt2-missing",
                lambda: verify_android_apk(good_apk, "0.8.0-rc.2", 40, require_aapt2=True),
            )
        finally:
            globals()["find_aapt2"] = orig_find

        # 4. Combined release-dir verification (license files + corresponding source tarball + archives)
        rel_dir = root / "release-assets"
        rel_dir.mkdir()
        for lic in REQUIRED_LICENSE_FILES:
            (rel_dir / lic).write_text(f"synthetic {lic}\n", encoding="utf-8")
        shutil.copy(good_zip, rel_dir / "Vela-macos-arm64.zip")
        shutil.copy(good_portable_zip, rel_dir / "Vela-windows-x64-portable.zip")
        shutil.copy(good_installer, rel_dir / "Vela-0.8.0-rc.2-win64-setup.exe")
        shutil.copy(good_win_manifest, rel_dir / "vela-update-windows.json")
        shutil.copy(good_apk, rel_dir / "Vela-android-arm64.apk")
        shutil.copy(good_armv7_apk, rel_dir / "Vela-android-armv7.apk")
        shutil.copy(good_android_manifest, rel_dir / "vela-update-android.json")

        src_stage = root / "src-stage" / "Vela-v0.8.0-rc.2"
        (src_stage / "core" / "vela-protocol").mkdir(parents=True)
        for lic in REQUIRED_LICENSE_FILES:
            (src_stage / lic).write_text(f"synthetic {lic}\n", encoding="utf-8")
        (src_stage / "core" / "vela-protocol" / "LICENSE").write_text("synthetic LICENSE-MIT\n", encoding="utf-8")
        src_tar = rel_dir / "Vela-v0.8.0-rc.2-src.tar.gz"
        with tarfile.open(src_tar, "w:gz") as tf:
            tf.add(src_stage, arcname="Vela-v0.8.0-rc.2")

        rel_res = verify_release_dir(rel_dir, "v0.8.0-rc.2")
        assert "Vela-v0.8.0-rc.2-src.tar.gz" in rel_res["checked"]
        assert "Vela-android-arm64.apk" in rel_res["checked"]
        assert "Vela-android-armv7.apk" in rel_res["checked"]
        assert "vela-update-android.json" in rel_res["checked"]

        # Negative release-dir case: missing corresponding source tarball
        src_tar.unlink()
        _expect_fail("release-dir-missing-source-tarball", lambda: verify_release_dir(rel_dir, "v0.8.0-rc.2"))

    print("[vela] verify-artifact-metadata.py self-test passed (macOS, Windows, Android, license & source gates).")
    return 0


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Verify release and CI artifact metadata for macOS, Windows, and Android."
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in synthetic verification tests and exit.",
    )
    sub = parser.add_subparsers(dest="platform")

    mac = sub.add_parser("macos", help="Verify macOS .app, .zip, or .dmg artifact.")
    mac_src = mac.add_mutually_exclusive_group(required=True)
    mac_src.add_argument("--app", type=Path, help="Path to VelaHost.app bundle.")
    mac_src.add_argument("--zip", type=Path, help="Path to Vela-macos-arm64.zip archive.")
    mac_src.add_argument("--dmg", type=Path, help="Path to Vela-macos-arm64.dmg disk image.")
    mac.add_argument("--expected-version", required=True, help="Expected CFBundleShortVersionString.")
    mac.add_argument("--expected-build", required=True, type=int, help="Expected integer CFBundleVersion.")

    win = sub.add_parser("windows", help="Verify Windows PE executable, optional installer, portable ZIP, and licenses.")
    win.add_argument("--exe", required=True, type=Path, help="Path to vela-win.exe.")
    win.add_argument("--expected-version", required=True, help="Expected ProductVersion (with -rc.x if any).")
    win.add_argument("--expected-build", type=int, default=None, help="Optional expected build number.")
    win.add_argument("--installer", type=Path, default=None, help="Optional path to Inno Setup installer .exe.")
    win.add_argument("--portable-zip", type=Path, default=None, help="Optional path to Windows portable ZIP archive.")
    win.add_argument("--license-dir", type=Path, default=None, help="Optional path to directory containing bundled license files.")
    win.add_argument("--manifest", type=Path, default=None, help="Optional path to vela-update-windows.json manifest.")

    and_p = sub.add_parser("android", help="Verify Android release APK metadata, JNI lib, and license assets.")
    and_p.add_argument("--apk", required=True, type=Path, help="Path to Android APK.")
    and_p.add_argument("--expected-version", required=True, help="Expected android:versionName.")
    and_p.add_argument("--expected-build", required=True, type=int, help="Expected integer android:versionCode.")
    and_p.add_argument(
        "--expected-abi",
        default="arm64-v8a",
        choices=SUPPORTED_ANDROID_ABIS,
        help="Expected single native ABI packaged in the APK (default: arm64-v8a).",
    )
    and_p.add_argument(
        "--manifest",
        type=Path,
        default=None,
        help="Optional path to vela-update-android.json manifest to cross-check SHA-256 and ABI URLs.",
    )
    and_p.add_argument(
        "--require-aapt2",
        action="store_true",
        help="Fail instead of falling back to pure-Python AXML parser if aapt2 is unavailable.",
    )

    rel_p = sub.add_parser("release-dir", help="Verify assembled release directory license attachments, source tarball, and archive contents.")
    rel_p.add_argument("--dir", required=True, type=Path, help="Path to assembled release-assets directory.")
    rel_p.add_argument("--tag", required=True, help="Release tag (e.g. v0.8.0 or v0.8.0-rc.2).")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    if not args.platform:
        parser.print_help(sys.stderr)
        return 2

    try:
        if args.platform == "macos":
            if args.app is not None:
                res = verify_macos_app(args.app, args.expected_version, args.expected_build)
            elif args.zip is not None:
                res = verify_macos_zip(args.zip, args.expected_version, args.expected_build)
            else:
                res = verify_macos_dmg(args.dmg, args.expected_version, args.expected_build)
            print(
                f"[vela] macOS artifact metadata OK: bundle_id={res['bundle_id']} "
                f"version={res['version']} build={res['build']}"
            )
            return 0

        if args.platform == "windows":
            res = verify_windows(
                args.exe,
                expected_version=args.expected_version,
                expected_build=args.expected_build,
                installer_path=args.installer,
                portable_zip_path=args.portable_zip,
                license_dir=args.license_dir,
                manifest_path=args.manifest,
            )
            print(
                f"[vela] Windows artifact metadata OK: ProductVersion={res['product_version']} "
                f"FileVersion={res['file_version']}"
            )
            return 0

        if args.platform == "android":
            res = verify_android_apk(
                args.apk,
                expected_version=args.expected_version,
                expected_build=args.expected_build,
                require_aapt2=args.require_aapt2,
                expected_abi=args.expected_abi,
                manifest_path=args.manifest,
            )
            print(
                f"[vela] Android APK metadata OK ({res['parser']}): package={res['package']} "
                f"abi={res['abi']} versionName={res['version']} versionCode={res['build']}"
            )
            return 0

        if args.platform == "release-dir":
            res = verify_release_dir(args.dir, tag=args.tag)
            print(f"[vela] Release directory license & source check OK ({res['tag']}): {res['checked']}")
            return 0

        parser.error(f"Unsupported platform: {args.platform}")
    except MetadataVerificationError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
