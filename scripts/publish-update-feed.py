#!/usr/bin/env python3
"""Sign Vela update manifests (Ed25519) and build/publish the signed update-feed branch.

Pure Python 3 standard library + OpenSSL 3 CLI (supports Ubuntu Linux OpenSSL 3.x
and macOS Homebrew `openssl@3`). Zero third-party Python dependencies.

Detached `.sig` contract (shared byte-for-byte with macOS, Windows, and Android clients):
  Single-line UTF-8 ASCII Base64 (with trailing '\\n') of the raw 64-byte Ed25519
  signature computed over the exact raw bytes of the corresponding JSON file.
  Verified client-side via `core/vela-domain` (`ring::signature::ED25519`).
"""

from __future__ import annotations

import argparse
import base64
from dataclasses import dataclass
from datetime import datetime, timezone
import hmac
import ipaddress
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request


# Hardcoded Vela update signing Ed25519 public key (32 bytes, hex).
# Matches GitHub Actions secret `VELA_UPDATE_SIGNING_KEY_PEM` (offline private key).
DEFAULT_EXPECTED_PUBKEY_HEX = (
    "08c28947ff13c66ff4e6b6569df6786edb7ce1e1d435783c995aaf81607a8002"
)

# RFC 8410 ASN.1 DER SubjectPublicKeyInfo prefix for Ed25519 (12 bytes + 32-byte key = 44 bytes).
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")

DEFAULT_GITHUB_MIRRORS = [
    "https://gh-proxy.org/",
    "https://ghfast.top/",
    "https://gh-proxy.com/",
    "https://hk.gh-proxy.com/",
]

DEFAULT_REPO = "Surfire/Vela"
DEFAULT_BRANCH = "update-feed"

PLATFORM_ASSET_MANIFESTS: tuple[tuple[str, str], ...] = (
    ("macos", "vela-update-macos.json"),
    ("windows", "vela-update-windows.json"),
    ("android", "vela-update-android.json"),
)
ALL_PLATFORMS: tuple[str, ...] = tuple(platform for platform, _ in PLATFORM_ASSET_MANIFESTS)
PLATFORM_ASSET_MAP: dict[str, str] = dict(PLATFORM_ASSET_MANIFESTS)
ASSET_MANIFESTS: tuple[str, ...] = tuple(asset for _, asset in PLATFORM_ASSET_MANIFESTS)
MANAGED_FEED_JSONS: tuple[str, ...] = (
    "macos-stable.json",
    "macos-prerelease.json",
    "windows-stable.json",
    "windows-prerelease.json",
    "android-stable.json",
    "android-prerelease.json",
    "mirrors.json",
)

_SEMVER_RE = re.compile(
    r"^[vV]?(?P<major>0|[1-9][0-9]*)\.(?P<minor>0|[1-9][0-9]*)\.(?P<patch>0|[1-9][0-9]*)"
    r"(?:-(?P<pre>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+(?P<build>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$",
    re.ASCII,
)
_RFC1123_LABEL_RE = re.compile(r"^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$", re.ASCII)
_U64_MAX = (1 << 64) - 1


def parse_platforms(raw: str | list[str] | tuple[str, ...] | None) -> tuple[str, ...]:
    if raw is None:
        return ALL_PLATFORMS
    if isinstance(raw, str):
        tokens = [item.strip().lower() for item in raw.split(",") if item.strip()]
    else:
        tokens = [str(item).strip().lower() for item in raw if str(item).strip()]
    if not tokens:
        raise ValueError("At least one platform must be specified (macos, windows, android)")
    unknown = [p for p in tokens if p not in PLATFORM_ASSET_MAP]
    if unknown:
        raise ValueError(
            f"Unknown platform(s): {', '.join(unknown)}. "
            f"Supported platforms: {', '.join(ALL_PLATFORMS)}"
        )
    selected = set(tokens)
    return tuple(p for p in ALL_PLATFORMS if p in selected)


def _is_ascii_digits(text: str) -> bool:
    return bool(text) and text.isascii() and text.isdigit()

_OPENSSL_BIN_CACHE: str | None = None


def _openssl_supports_ed25519(binary: str) -> bool:
    try:
        proc = subprocess.run(
            [binary, "version"],
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    if proc.returncode != 0:
        return False
    out = (proc.stdout + proc.stderr).strip()
    # LibreSSL 3.3.x on stock macOS lacks `pkeyutl -rawin` / `genpkey -algorithm ED25519`.
    if "LibreSSL" in out:
        return False
    return "OpenSSL 3." in out or "OpenSSL 1.1.1" in out


def _find_openssl() -> str:
    global _OPENSSL_BIN_CACHE
    if _OPENSSL_BIN_CACHE is not None:
        return _OPENSSL_BIN_CACHE

    candidates: list[str] = []
    env_bin = shutil.which("openssl")
    for path in (
        "/opt/homebrew/opt/openssl@3/bin/openssl",
        "/usr/local/opt/openssl@3/bin/openssl",
        "/usr/bin/openssl",
        env_bin,
    ):
        if path and path not in candidates and Path(path).is_file():
            candidates.append(path)

    for cand in candidates:
        if _openssl_supports_ed25519(cand):
            _OPENSSL_BIN_CACHE = cand
            return cand

    raise RuntimeError(
        "No OpenSSL binary with Ed25519 support found. "
        "On macOS install Homebrew openssl@3 (`brew install openssl@3`); "
        "on Linux ensure OpenSSL 3.x is installed."
    )


def _run_openssl(args: list[str], *, check: bool = True) -> subprocess.CompletedProcess[bytes]:
    cmd = [_find_openssl(), *args]
    proc = subprocess.run(cmd, capture_output=True)
    if check and proc.returncode != 0:
        stderr = proc.stderr.decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"openssl {' '.join(args)} failed (exit {proc.returncode}): {stderr}")
    return proc


@dataclass(frozen=True)
class SemVer:
    major: int
    minor: int
    patch: int
    prerelease: tuple[str, ...]
    raw: str

    @property
    def is_prerelease(self) -> bool:
        return bool(self.prerelease)

    @property
    def normalized(self) -> str:
        base = f"{self.major}.{self.minor}.{self.patch}"
        if self.prerelease:
            return f"{base}-{'.'.join(self.prerelease)}"
        return base

    def _cmp(self, other: SemVer) -> int:
        if not isinstance(other, SemVer):
            return NotImplemented
        a_core = (self.major, self.minor, self.patch)
        b_core = (other.major, other.minor, other.patch)
        if a_core != b_core:
            return -1 if a_core < b_core else 1
        if not self.prerelease and not other.prerelease:
            return 0
        # SemVer 2.0.0: normal release has higher precedence than pre-release.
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


def parse_semver(value: str) -> SemVer:
    text = value.strip()
    match = _SEMVER_RE.fullmatch(text)
    if not match:
        raise ValueError(f"Invalid semantic version: {value!r}")
    major = int(match.group("major"))
    minor = int(match.group("minor"))
    patch = int(match.group("patch"))
    if major > _U64_MAX or minor > _U64_MAX or patch > _U64_MAX:
        raise ValueError(f"SemVer numeric component exceeds u64 range: {value!r}")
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
        raw=text,
    )


def raw_ed25519_to_spki_pem(raw_pub32: bytes) -> str:
    if len(raw_pub32) != 32:
        raise ValueError(f"Expected 32-byte raw Ed25519 public key, got {len(raw_pub32)} bytes")
    spki_der = ED25519_SPKI_PREFIX + raw_pub32
    b64 = base64.b64encode(spki_der).decode("ascii")
    return f"-----BEGIN PUBLIC KEY-----\n{b64}\n-----END PUBLIC KEY-----\n"


def decode_expected_pubkey_hex(pubkey_hex: str) -> bytes:
    cleaned = "".join(pubkey_hex.split()).lower()
    if len(cleaned) != 64 or not all(ch in "0123456789abcdef" for ch in cleaned):
        raise ValueError(f"Expected 64-character hex Ed25519 public key, got {pubkey_hex!r}")
    return bytes.fromhex(cleaned)


def derive_ed25519_pubkey(
    key_file: Path, expected_pubkey_hex: str | None = None
) -> tuple[bytes, str]:
    if not key_file.is_file():
        raise FileNotFoundError(f"Private key file not found: {key_file}")
    proc = _run_openssl(["pkey", "-in", str(key_file), "-pubout", "-outform", "DER"])
    spki_der = proc.stdout
    if (
        len(spki_der) != len(ED25519_SPKI_PREFIX) + 32
        or not spki_der.startswith(ED25519_SPKI_PREFIX)
    ):
        raise ValueError(
            "Private key is not an Ed25519 key "
            f"(derived SPKI DER length={len(spki_der)})."
        )
    raw32 = spki_der[len(ED25519_SPKI_PREFIX) :]
    derived_hex = raw32.hex()
    if expected_pubkey_hex:
        expected_raw = decode_expected_pubkey_hex(expected_pubkey_hex)
        if not hmac.compare_digest(raw32, expected_raw):
            raise ValueError(
                "Signing key public-key mismatch! "
                f"Expected {expected_raw.hex()}, but key file derived {derived_hex}."
            )
    return raw32, raw_ed25519_to_spki_pem(raw32)


def decode_sig_text(sig_text: str) -> bytes:
    if not sig_text.endswith("\n"):
        raise ValueError("Signature file must end with a trailing newline")
    stripped = sig_text.strip()
    if not stripped or any(ch.isspace() for ch in stripped):
        raise ValueError("Signature file must contain a single-line ASCII Base64 string")
    try:
        raw = base64.b64decode(stripped.encode("ascii"), validate=True)
    except Exception as exc:
        raise ValueError(f"Invalid Base64 signature: {exc}") from exc
    if len(raw) != 64:
        raise ValueError(f"Decoded Ed25519 signature must be 64 bytes, got {len(raw)} bytes")
    return raw


def verify_bytes(data: bytes, sig_text: str, pubkey_pem: str) -> None:
    raw64 = decode_sig_text(sig_text)
    with tempfile.TemporaryDirectory(prefix="vela-verify-") as tmp:
        tdp = Path(tmp)
        payload_path = tdp / "payload.bin"
        sig_path = tdp / "sig.bin"
        pub_path = tdp / "pub.pem"
        payload_path.write_bytes(data)
        sig_path.write_bytes(raw64)
        pub_path.write_text(pubkey_pem, encoding="utf-8")
        proc = _run_openssl(
            [
                "pkeyutl",
                "-verify",
                "-pubin",
                "-inkey",
                str(pub_path),
                "-rawin",
                "-in",
                str(payload_path),
                "-sigfile",
                str(sig_path),
            ],
            check=False,
        )
        stdout = proc.stdout.decode("utf-8", errors="replace").strip()
        stderr = proc.stderr.decode("utf-8", errors="replace").strip()
        if proc.returncode != 0 or "Signature Verified Successfully" not in stdout:
            raise ValueError(
                f"Ed25519 verification failed (exit {proc.returncode}): {stdout or stderr}"
            )


def sign_bytes(data: bytes, key_file: Path, pubkey_pem: str) -> str:
    with tempfile.TemporaryDirectory(prefix="vela-sign-") as tmp:
        tdp = Path(tmp)
        payload_path = tdp / "payload.bin"
        sig_path = tdp / "sig.bin"
        payload_path.write_bytes(data)
        _run_openssl(
            [
                "pkeyutl",
                "-sign",
                "-inkey",
                str(key_file),
                "-rawin",
                "-in",
                str(payload_path),
                "-out",
                str(sig_path),
            ]
        )
        raw64 = sig_path.read_bytes()
    if len(raw64) != 64:
        raise RuntimeError(f"Unexpected Ed25519 raw signature length: {len(raw64)}")
    sig_text = base64.b64encode(raw64).decode("ascii") + "\n"
    verify_bytes(data, sig_text, pubkey_pem)
    return sig_text


def read_manifest_version(data: bytes, label: str) -> SemVer:
    try:
        obj = json.loads(data.decode("utf-8"))
    except Exception as exc:
        raise ValueError(f"{label} is not valid UTF-8 JSON: {exc}") from exc
    if not isinstance(obj, dict):
        raise ValueError(f"{label} must be a JSON object")
    ver_val = obj.get("version")
    if not isinstance(ver_val, str) or not ver_val.strip():
        raise ValueError(f"{label} is missing a non-empty string 'version' field")
    return parse_semver(ver_val)


def _is_ipv4_numeric_label(label: str) -> bool:
    if not label:
        return False
    if label.startswith(("0x", "0X")):
        hex_part = label[2:]
        return bool(hex_part) and all(ch in "0123456789abcdefABCDEF" for ch in hex_part)
    return _is_ascii_digits(label)


def validate_mirror_prefix(raw: str, label: str) -> str:
    if not isinstance(raw, str) or not raw:
        raise ValueError(f"{label} must be a non-empty https:// URL string, got {raw!r}")
    if any(ord(c) <= 0x20 or ord(c) == 0x7F or c == "\\" for c in raw):
        raise ValueError(f"{label} contains illegal whitespace/control characters: {raw!r}")
    if not raw.startswith("https://"):
        raise ValueError(f"{label} must start with https://, got {raw!r}")
    rest = raw[len("https://") :]
    if "?" in rest or "#" in rest:
        raise ValueError(f"{label} must not include query or fragment: {raw!r}")
    if "/" in rest:
        authority, path_rest = rest.split("/", 1)
        path = "/" + path_rest
    else:
        authority, path = rest, "/"
    if not authority or "@" in authority or "%" in authority:
        raise ValueError(f"{label} authority must not contain userinfo or '%': {raw!r}")
    if "%" in path:
        raise ValueError(f"{label} path must not contain percent-encoded characters: {raw!r}")
    if "[" in authority or "]" in authority:
        raise ValueError(f"{label} must not use a raw IP literal: {raw!r}")
    if ":" in authority:
        host_raw, port_raw = authority.split(":", 1)
        if port_raw != "443":
            raise ValueError(f"{label} must not specify a custom port: {raw!r}")
    else:
        host_raw = authority

    host = host_raw.lower()
    if (
        not host
        or len(host) > 253
        or host.startswith(".")
        or host.endswith(".")
        or ".." in host
        or host == "localhost"
        or host.endswith(".localhost")
        or host.endswith(".local")
        or host.endswith(".internal")
        or "." not in host
    ):
        raise ValueError(f"{label} host must be a public domain without trailing dot: {raw!r}")

    try:
        ipaddress.ip_address(host)
    except ValueError:
        pass
    else:
        raise ValueError(f"{label} must not use a raw IP literal: {raw!r}")

    labels = host.split(".")
    if len(labels) < 2:
        raise ValueError(f"{label} host must contain at least two DNS labels: {raw!r}")
    for part in labels:
        if not _RFC1123_LABEL_RE.fullmatch(part):
            raise ValueError(f"{label} contains invalid RFC 1123 hostname label {part!r}: {raw!r}")
    if len(labels) <= 4 and all(_is_ipv4_numeric_label(part) for part in labels):
        raise ValueError(f"{label} must not use a numeric/shorthand IPv4 literal: {raw!r}")
    if _is_ipv4_numeric_label(labels[-1]):
        raise ValueError(f"{label} host must not use a numeric TLD: {raw!r}")

    if any(seg in (".", "..") for seg in path.split("/")):
        raise ValueError(f"{label} must not contain '.' or '..' path segments: {raw!r}")

    normalized = f"https://{host}{path}"
    return normalized if normalized.endswith("/") else f"{normalized}/"


def validate_mirrors_bytes(data: bytes, label: str) -> None:
    try:
        obj = json.loads(data.decode("utf-8"))
    except Exception as exc:
        raise ValueError(f"{label} is not valid UTF-8 JSON: {exc}") from exc
    if not isinstance(obj, dict):
        raise ValueError(f"{label} must be a JSON object")
    if not isinstance(obj.get("version"), int) or isinstance(obj.get("version"), bool):
        raise ValueError(f"{label} must have an integer 'version' field")
    mirrors = obj.get("github_mirrors")
    if not isinstance(mirrors, list) or not mirrors or len(mirrors) > 16:
        raise ValueError(f"{label} must have 1..16 entries in 'github_mirrors'")
    for idx, entry in enumerate(mirrors):
        validate_mirror_prefix(entry, f"{label} github_mirrors[{idx}]")


def default_mirrors_bytes() -> bytes:
    payload = {
        "version": 1,
        "updated_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "github_mirrors": list(DEFAULT_GITHUB_MIRRORS),
    }
    return (json.dumps(payload, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


def _try_reuse_sig(
    existing_dir: Path, filename: str, data: bytes, pubkey_pem: str
) -> str | None:
    sig_path = existing_dir / f"{filename}.sig"
    if not sig_path.is_file():
        return None
    try:
        sig_text = sig_path.read_text(encoding="utf-8")
        verify_bytes(data, sig_text, pubkey_pem)
        return sig_text
    except Exception:
        return None


def sign_assets(
    assets_dir: Path,
    key_file: Path,
    expected_pubkey_hex: str | None = None,
    platforms: str | list[str] | tuple[str, ...] | None = None,
) -> list[Path]:
    _, pubkey_pem = derive_ed25519_pubkey(key_file, expected_pubkey_hex=expected_pubkey_hex)
    if not assets_dir.is_dir():
        raise FileNotFoundError(f"Assets directory not found: {assets_dir}")

    active_platforms = parse_platforms(platforms)
    signed_paths: list[Path] = []
    for platform in active_platforms:
        name = PLATFORM_ASSET_MAP[platform]
        manifest_path = assets_dir / name
        if not manifest_path.is_file():
            raise FileNotFoundError(f"Required release manifest missing: {manifest_path}")
        raw_bytes = manifest_path.read_bytes()
        ver = read_manifest_version(raw_bytes, str(manifest_path))
        sig_text = sign_bytes(raw_bytes, key_file, pubkey_pem)
        sig_path = assets_dir / f"{name}.sig"
        sig_path.write_text(sig_text, encoding="utf-8")
        verify_bytes(manifest_path.read_bytes(), sig_path.read_text(encoding="utf-8"), pubkey_pem)
        signed_paths.append(sig_path)
        print(f"Signed & verified {name} (v{ver.normalized}) -> {sig_path.name}")
    return signed_paths


def build_feed(
    assets_dir: Path,
    output_dir: Path,
    key_file: Path,
    version: str,
    existing_feed_dir: Path | None = None,
    mirrors_json: Path | None = None,
    expected_pubkey_hex: str | None = None,
    platforms: str | list[str] | tuple[str, ...] | None = None,
) -> list[str]:
    _, pubkey_pem = derive_ed25519_pubkey(key_file, expected_pubkey_hex=expected_pubkey_hex)
    new_ver = parse_semver(version)
    active_platforms = parse_platforms(platforms)

    platform_sources: dict[str, bytes] = {}
    for platform in active_platforms:
        asset_name = PLATFORM_ASSET_MAP[platform]
        asset_path = assets_dir / asset_name
        if not asset_path.is_file():
            raise FileNotFoundError(f"Required release manifest missing: {asset_path}")
        raw_bytes = asset_path.read_bytes()
        asset_ver = read_manifest_version(raw_bytes, str(asset_path))
        if asset_ver.normalized != new_ver.normalized:
            raise ValueError(
                f"{asset_name} version '{asset_ver.normalized}' does not match "
                f"--version '{new_ver.normalized}'"
            )
        platform_sources[platform] = raw_bytes

    planned: dict[str, tuple[bytes, str]] = {}

    for platform in ALL_PLATFORMS:
        if platform not in platform_sources:
            # Preserve omitted platform's existing signed feeds when available.
            if existing_feed_dir is not None:
                for channel in ("stable", "prerelease"):
                    feed_name = f"{platform}-{channel}.json"
                    existing_path = existing_feed_dir / feed_name
                    if existing_path.is_file():
                        prev_bytes = existing_path.read_bytes()
                        prev_ver = read_manifest_version(prev_bytes, str(existing_path))
                        sig_text = _try_reuse_sig(
                            existing_feed_dir, feed_name, prev_bytes, pubkey_pem
                        )
                        if sig_text is None:
                            sig_text = sign_bytes(prev_bytes, key_file, pubkey_pem)
                        planned[feed_name] = (prev_bytes, sig_text)
                        print(
                            f"Preserved {feed_name} (v{prev_ver.normalized}; "
                            f"platform '{platform}' omitted from --platforms)"
                        )
            continue

        new_bytes = platform_sources[platform]
        # 1. Stable channel
        stable_name = f"{platform}-stable.json"
        existing_stable_path = (
            existing_feed_dir / stable_name if existing_feed_dir is not None else None
        )
        has_existing_stable = bool(existing_stable_path and existing_stable_path.is_file())

        if new_ver.is_prerelease:
            if (
                has_existing_stable
                and existing_stable_path is not None
                and existing_feed_dir is not None
            ):
                prev_bytes = existing_stable_path.read_bytes()
                prev_ver = read_manifest_version(prev_bytes, str(existing_stable_path))
                sig_text = _try_reuse_sig(existing_feed_dir, stable_name, prev_bytes, pubkey_pem)
                if sig_text is None:
                    sig_text = sign_bytes(prev_bytes, key_file, pubkey_pem)
                planned[stable_name] = (prev_bytes, sig_text)
                print(
                    f"Preserved {stable_name} (v{prev_ver.normalized}; "
                    f"incoming v{new_ver.normalized} is prerelease)"
                )
            else:
                print(
                    f"Skipped {stable_name} (no existing stable feed; "
                    f"incoming v{new_ver.normalized} is prerelease)"
                )
        else:
            keep_existing = False
            if (
                has_existing_stable
                and existing_stable_path is not None
                and existing_feed_dir is not None
            ):
                prev_bytes = existing_stable_path.read_bytes()
                prev_ver = read_manifest_version(prev_bytes, str(existing_stable_path))
                if prev_ver > new_ver:
                    sig_text = _try_reuse_sig(
                        existing_feed_dir, stable_name, prev_bytes, pubkey_pem
                    )
                    if sig_text is None:
                        sig_text = sign_bytes(prev_bytes, key_file, pubkey_pem)
                    planned[stable_name] = (prev_bytes, sig_text)
                    keep_existing = True
                    print(
                        f"Preserved {stable_name} (existing v{prev_ver.normalized} > "
                        f"incoming v{new_ver.normalized})"
                    )
            if not keep_existing:
                sig_text = sign_bytes(new_bytes, key_file, pubkey_pem)
                planned[stable_name] = (new_bytes, sig_text)
                print(f"Updated {stable_name} -> v{new_ver.normalized}")

        # 2. Prerelease channel
        pre_name = f"{platform}-prerelease.json"
        existing_pre_path = (
            existing_feed_dir / pre_name if existing_feed_dir is not None else None
        )
        keep_existing_pre = False
        if existing_pre_path and existing_pre_path.is_file() and existing_feed_dir is not None:
            prev_bytes = existing_pre_path.read_bytes()
            prev_ver = read_manifest_version(prev_bytes, str(existing_pre_path))
            if prev_ver > new_ver:
                sig_text = _try_reuse_sig(existing_feed_dir, pre_name, prev_bytes, pubkey_pem)
                if sig_text is None:
                    sig_text = sign_bytes(prev_bytes, key_file, pubkey_pem)
                planned[pre_name] = (prev_bytes, sig_text)
                keep_existing_pre = True
                print(
                    f"Preserved {pre_name} (existing v{prev_ver.normalized} > "
                    f"incoming v{new_ver.normalized})"
                )
        if not keep_existing_pre:
            sig_text = sign_bytes(new_bytes, key_file, pubkey_pem)
            planned[pre_name] = (new_bytes, sig_text)
            print(f"Updated {pre_name} -> v{new_ver.normalized}")

    # 3. Mirrors config
    mirrors_name = "mirrors.json"
    if mirrors_json is not None:
        if not mirrors_json.is_file():
            raise FileNotFoundError(f"Mirrors file not found: {mirrors_json}")
        mirrors_bytes = mirrors_json.read_bytes()
        validate_mirrors_bytes(mirrors_bytes, str(mirrors_json))
        mirrors_sig = sign_bytes(mirrors_bytes, key_file, pubkey_pem)
        planned[mirrors_name] = (mirrors_bytes, mirrors_sig)
        print(f"Updated {mirrors_name} from {mirrors_json}")
    elif existing_feed_dir is not None and (existing_feed_dir / mirrors_name).is_file():
        prev_mirrors_path = existing_feed_dir / mirrors_name
        mirrors_bytes = prev_mirrors_path.read_bytes()
        validate_mirrors_bytes(mirrors_bytes, str(prev_mirrors_path))
        mirrors_sig = _try_reuse_sig(existing_feed_dir, mirrors_name, mirrors_bytes, pubkey_pem)
        if mirrors_sig is None:
            mirrors_sig = sign_bytes(mirrors_bytes, key_file, pubkey_pem)
            print(f"Preserved {mirrors_name} (re-signed)")
        else:
            print(f"Preserved {mirrors_name} (existing signature verified)")
        planned[mirrors_name] = (mirrors_bytes, mirrors_sig)
    else:
        mirrors_bytes = default_mirrors_bytes()
        validate_mirrors_bytes(mirrors_bytes, "default mirrors.json")
        mirrors_sig = sign_bytes(mirrors_bytes, key_file, pubkey_pem)
        planned[mirrors_name] = (mirrors_bytes, mirrors_sig)
        print(f"Generated default {mirrors_name}")

    # Persist output files and remove stale managed files not in planned set.
    output_dir.mkdir(parents=True, exist_ok=True)
    for managed in MANAGED_FEED_JSONS:
        if managed not in planned:
            for suffix in ("", ".sig"):
                stale = output_dir / f"{managed}{suffix}"
                if stale.exists():
                    stale.unlink()

    written_files: list[str] = []
    for filename in sorted(planned.keys()):
        data_bytes, sig_text = planned[filename]
        data_path = output_dir / filename
        sig_path = output_dir / f"{filename}.sig"
        data_path.write_bytes(data_bytes)
        sig_path.write_text(sig_text, encoding="utf-8")
        written_files.extend([filename, f"{filename}.sig"])

    # Mandatory final verification pass over persisted output files.
    for filename in sorted(planned.keys()):
        data_path = output_dir / filename
        sig_path = output_dir / f"{filename}.sig"
        verify_bytes(data_path.read_bytes(), sig_path.read_text(encoding="utf-8"), pubkey_pem)

    print(f"Verified {len(planned)} signed feed manifest(s) in {output_dir}")
    return written_files


def purge_cdn(
    files: list[str],
    *,
    repo: str = DEFAULT_REPO,
    branch: str = DEFAULT_BRANCH,
    timeout: float = 10.0,
) -> None:
    for rel in files:
        clean = rel.strip().lstrip("/")
        if not clean:
            continue
        encoded = urllib.parse.quote(clean, safe="/")
        url = f"https://purge.jsdelivr.net/gh/{repo}@{branch}/{encoded}"
        req = urllib.request.Request(
            url,
            headers={"User-Agent": "Vela-Update-Feed-Publisher/1.0"},
        )
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                status = getattr(resp, "status", resp.getcode())
                print(f"Purged CDN {clean}: HTTP {status}")
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            print(
                f"warning: best-effort CDN purge failed for {clean} ({url}): {exc}",
                file=sys.stderr,
            )


def _write_test_assets(
    assets_dir: Path,
    version: str,
    platforms: tuple[str, ...] = ALL_PLATFORMS,
) -> None:
    assets_dir.mkdir(parents=True, exist_ok=True)
    sha = "a" * 64
    if "macos" in platforms:
        (assets_dir / "vela-update-macos.json").write_text(
            json.dumps(
                {
                    "version": version,
                    "build": "8",
                    "url": f"https://github.com/Surfire/Vela/releases/download/v{version}/Vela-macos-arm64.zip",
                    "sha256": sha,
                    "notes": f"macOS {version}",
                    "min_macos": "15.0",
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    if "windows" in platforms:
        (assets_dir / "vela-update-windows.json").write_text(
            json.dumps(
                {
                    "version": version,
                    "build": "8",
                    "url": f"https://github.com/Surfire/Vela/releases/download/v{version}/Vela-{version}-win64-setup.exe",
                    "sha256": sha,
                    "size": 123456,
                    "notes": f"Windows {version}",
                    "min_windows": "10.0.19041",
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    if "android" in platforms:
        arm64_url = f"https://github.com/Surfire/Vela/releases/download/v{version}/Vela-android-arm64.apk"
        armv7_url = f"https://github.com/Surfire/Vela/releases/download/v{version}/Vela-android-armv7.apk"
        armv7_sha = "b" * 64
        (assets_dir / "vela-update-android.json").write_text(
            json.dumps(
                {
                    "version": version,
                    "version_code": 8,
                    "url": arm64_url,
                    "sha256": sha,
                    "notes": f"Android {version}",
                    "min_sdk": 28,
                    "abis": {
                        "arm64-v8a": {"url": arm64_url, "sha256": sha},
                        "armeabi-v7a": {"url": armv7_url, "sha256": armv7_sha},
                    },
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )


def _assert_feed_verified(feed_dir: Path, expected_jsons: list[str], pubkey_pem: str) -> None:
    actual = sorted(p.name for p in feed_dir.iterdir() if p.is_file())
    wanted = sorted([name for name in expected_jsons] + [f"{name}.sig" for name in expected_jsons])
    assert actual == wanted, f"Feed file mismatch: actual={actual} wanted={wanted}"
    for name in expected_jsons:
        verify_bytes(
            (feed_dir / name).read_bytes(),
            (feed_dir / f"{name}.sig").read_text(encoding="utf-8"),
            pubkey_pem,
        )


def run_self_test() -> None:
    # 1. Verify hardcoded contract public key format.
    contract_raw = decode_expected_pubkey_hex(DEFAULT_EXPECTED_PUBKEY_HEX)
    assert len(contract_raw) == 32
    assert raw_ed25519_to_spki_pem(contract_raw).startswith("-----BEGIN PUBLIC KEY-----\n")

    # 2. SemVer ordering & strict validation checks.
    assert parse_semver("0.5.0-rc.1") < parse_semver("0.5.0-rc.2")
    assert parse_semver("0.5.0-rc.2") < parse_semver("0.5.0")
    assert parse_semver("0.5.0") < parse_semver("0.5.1")
    assert parse_semver("0.5.1") < parse_semver("0.6.0-rc.1")
    assert parse_semver("V0.6.1") == parse_semver(" v0.6.1 ")
    assert parse_semver("0.6.1-0") < parse_semver("0.6.1--1")
    assert parse_semver("0.6.1+build.1") == parse_semver("0.6.1+build.2")
    for bad_ver in ("", "0.6", "01.0.0", "vv0.6.1", "0.6.1-01", "0.6.1+..", "0.6.1-"):
        try:
            parse_semver(bad_ver)
        except ValueError:
            pass
        else:
            raise AssertionError(f"Expected ValueError for invalid SemVer: {bad_ver!r}")

    # 2b. Mirror prefix validation parity checks.
    assert validate_mirror_prefix("https://gh-proxy.org", "m") == "https://gh-proxy.org/"
    assert validate_mirror_prefix("https://ghfast.top/", "m") == "https://ghfast.top/"
    assert validate_mirror_prefix("https://hk.gh-proxy.com:443/proxy", "m") == "https://hk.gh-proxy.com/proxy/"
    for bad_mirror in (
        "http://gh-proxy.org/",
        "https://user:pass@gh-proxy.org/",
        "https://gh-proxy.org:8443/",
        "https://gh-proxy.org/?q=1",
        "https://gh-proxy.org/#frag",
        "https://gh-proxy.org./",
        "https://gh-proxy.org../",
        "https://.gh-proxy.org/",
        "https://gh..proxy.org/",
        "https://-bad.example.com/",
        "https://bad-.example.com/",
        "https://bad_host.example.com/",
        "https://localhost/",
        "https://sub.localhost/",
        "https://mirror.local/",
        "https://mirror.internal/",
        "https://127.0.0.1/",
        "https://127.1/",
        "https://127.0.1/",
        "https://0177.0.0.1/",
        "https://0x7f.0.0.1/",
        "https://2130706433/",
        "https://[::1]/",
        "https://[fe80::1]/",
        "https://evil.123/",
        "https://evil.0x12/",
        "https://gh-proxy.org/%2e%2e/",
        "https://gh-proxy.org/proxy%2f/",
        "https://gh-proxy.org/./",
        "https://gh-proxy.org/../",
        "https://gh%2dproxy.org/",
    ):
        try:
            validate_mirror_prefix(bad_mirror, "mirror")
        except ValueError:
            pass
        else:
            raise AssertionError(f"Expected ValueError for unsafe mirror prefix: {bad_mirror!r}")

    # 2c. Platform filter parsing checks.
    assert parse_platforms("macos,android") == ("macos", "android")
    assert parse_platforms("android, macos, android") == ("macos", "android")
    for bad_plats in ("", "linux", "macos,bsd"):
        try:
            parse_platforms(bad_plats)
        except ValueError:
            pass
        else:
            raise AssertionError(f"Expected ValueError for invalid platforms: {bad_plats!r}")

    with tempfile.TemporaryDirectory(prefix="vela-feed-selftest-") as tmp:
        root = Path(tmp)
        key_file = root / "ephemeral-ed25519.pem"
        _run_openssl(["genpkey", "-algorithm", "ED25519", "-out", str(key_file)])
        raw_pub, pubkey_pem = derive_ed25519_pubkey(key_file)
        ephemeral_hex = raw_pub.hex()

        # Public key mismatch must fail closed.
        try:
            derive_ed25519_pubkey(key_file, expected_pubkey_hex="0" * 64)
        except ValueError:
            pass
        else:
            raise AssertionError("Expected ValueError on mismatched Ed25519 public key")

        # 3. Initial prerelease 0.5.0-rc.1 -> only prerelease feeds + mirrors.json.
        assets_rc = root / "assets-rc1"
        _write_test_assets(assets_rc, "0.5.0-rc.1")
        sign_assets(assets_rc, key_file, expected_pubkey_hex=ephemeral_hex)
        for name in ASSET_MANIFESTS:
            verify_bytes(
                (assets_rc / name).read_bytes(),
                (assets_rc / f"{name}.sig").read_text(encoding="utf-8"),
                pubkey_pem,
            )

        feed_rc = root / "feed-rc1"
        build_feed(
            assets_dir=assets_rc,
            output_dir=feed_rc,
            key_file=key_file,
            version="0.5.0-rc.1",
            expected_pubkey_hex=ephemeral_hex,
        )
        pre_only = [
            "macos-prerelease.json",
            "windows-prerelease.json",
            "android-prerelease.json",
            "mirrors.json",
        ]
        _assert_feed_verified(feed_rc, pre_only, pubkey_pem)

        # 4. Stable 0.5.0 updates BOTH stable and prerelease channels across all 3 platforms.
        assets_050 = root / "assets-050"
        _write_test_assets(assets_050, "0.5.0")
        feed_050 = root / "feed-050"
        build_feed(
            assets_dir=assets_050,
            output_dir=feed_050,
            key_file=key_file,
            version="0.5.0",
            existing_feed_dir=feed_rc,
            expected_pubkey_hex=ephemeral_hex,
        )
        all_seven = list(MANAGED_FEED_JSONS)
        _assert_feed_verified(feed_050, all_seven, pubkey_pem)
        for p in ("macos", "windows", "android"):
            assert read_manifest_version((feed_050 / f"{p}-stable.json").read_bytes(), p).normalized == "0.5.0"
            assert read_manifest_version((feed_050 / f"{p}-prerelease.json").read_bytes(), p).normalized == "0.5.0"
        android_feed_obj = json.loads((feed_050 / "android-stable.json").read_text(encoding="utf-8"))
        assert android_feed_obj["abis"]["arm64-v8a"]["url"].endswith("/Vela-android-arm64.apk")
        assert android_feed_obj["abis"]["armeabi-v7a"]["url"].endswith("/Vela-android-armv7.apk")

        # 5. Next prerelease 0.6.0-rc.1 preserves 0.5.0 stable and advances prerelease.
        assets_060rc = root / "assets-060rc1"
        _write_test_assets(assets_060rc, "0.6.0-rc.1")
        feed_060rc = root / "feed-060rc1"
        build_feed(
            assets_dir=assets_060rc,
            output_dir=feed_060rc,
            key_file=key_file,
            version="0.6.0-rc.1",
            existing_feed_dir=feed_050,
            expected_pubkey_hex=ephemeral_hex,
        )
        _assert_feed_verified(feed_060rc, all_seven, pubkey_pem)
        for p in ("macos", "windows", "android"):
            assert read_manifest_version((feed_060rc / f"{p}-stable.json").read_bytes(), p).normalized == "0.5.0"
            assert read_manifest_version((feed_060rc / f"{p}-prerelease.json").read_bytes(), p).normalized == "0.6.0-rc.1"

        # 6. Hotfix 0.5.1 advances stable to 0.5.1 while preserving newer 0.6.0-rc.1 prerelease.
        assets_051 = root / "assets-051"
        _write_test_assets(assets_051, "0.5.1")
        feed_051 = root / "feed-051"
        custom_mirrors = root / "custom-mirrors.json"
        custom_mirrors.write_text(
            json.dumps(
                {
                    "version": 1,
                    "updated_at": "2026-01-01T00:00:00Z",
                    "github_mirrors": ["https://gh-proxy.org/", "https://ghfast.top/"],
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
        build_feed(
            assets_dir=assets_051,
            output_dir=feed_051,
            key_file=key_file,
            version="0.5.1",
            existing_feed_dir=feed_060rc,
            mirrors_json=custom_mirrors,
            expected_pubkey_hex=ephemeral_hex,
        )
        _assert_feed_verified(feed_051, all_seven, pubkey_pem)
        for p in ("macos", "windows", "android"):
            assert read_manifest_version((feed_051 / f"{p}-stable.json").read_bytes(), p).normalized == "0.5.1"
            assert read_manifest_version((feed_051 / f"{p}-prerelease.json").read_bytes(), p).normalized == "0.6.0-rc.1"
        assert (feed_051 / "mirrors.json").read_bytes() == custom_mirrors.read_bytes()

        # 7. 1-bit payload tampering MUST fail verification.
        target_data = bytearray((feed_050 / "macos-stable.json").read_bytes())
        target_sig = (feed_050 / "macos-stable.json.sig").read_text(encoding="utf-8")
        target_data[0] ^= 0x01
        try:
            verify_bytes(bytes(target_data), target_sig, pubkey_pem)
        except ValueError:
            pass
        else:
            raise AssertionError("Expected verification failure after 1-bit payload tamper")

        # 8. 1-bit signature tampering MUST fail verification.
        sig_raw = bytearray(decode_sig_text(target_sig))
        sig_raw[0] ^= 0x01
        tampered_sig = base64.b64encode(bytes(sig_raw)).decode("ascii") + "\n"
        try:
            verify_bytes((feed_050 / "macos-stable.json").read_bytes(), tampered_sig, pubkey_pem)
        except ValueError:
            pass
        else:
            raise AssertionError("Expected verification failure after 1-bit signature tamper")

        # 9. Partial-platform release (--platforms macos,android without Windows):
        #    sign-assets signs only macOS+Android, and build-feed preserves existing Windows feeds.
        assets_partial = root / "assets-061-partial"
        _write_test_assets(assets_partial, "0.6.1", platforms=("macos", "android"))
        try:
            sign_assets(assets_partial, key_file, expected_pubkey_hex=ephemeral_hex)
        except FileNotFoundError:
            pass
        else:
            raise AssertionError("Expected FileNotFoundError when windows manifest missing under default platforms")

        partial_sigs = sign_assets(
            assets_partial,
            key_file,
            expected_pubkey_hex=ephemeral_hex,
            platforms="macos,android",
        )
        assert sorted(p.name for p in partial_sigs) == [
            "vela-update-android.json.sig",
            "vela-update-macos.json.sig",
        ]
        assert not (assets_partial / "vela-update-windows.json.sig").exists()

        feed_partial = root / "feed-061-partial"
        build_feed(
            assets_dir=assets_partial,
            output_dir=feed_partial,
            key_file=key_file,
            version="0.6.1",
            existing_feed_dir=feed_051,
            expected_pubkey_hex=ephemeral_hex,
            platforms="macos,android",
        )
        _assert_feed_verified(feed_partial, all_seven, pubkey_pem)
        for p in ("macos", "android"):
            assert read_manifest_version((feed_partial / f"{p}-stable.json").read_bytes(), p).normalized == "0.6.1"
            assert read_manifest_version((feed_partial / f"{p}-prerelease.json").read_bytes(), p).normalized == "0.6.1"
        assert read_manifest_version((feed_partial / "windows-stable.json").read_bytes(), "windows").normalized == "0.5.1"
        assert read_manifest_version((feed_partial / "windows-prerelease.json").read_bytes(), "windows").normalized == "0.6.0-rc.1"

        # 10. Partial-platform prerelease preserves all existing stable feeds & omitted Windows prerelease.
        assets_partial_rc = root / "assets-070rc1-partial"
        _write_test_assets(assets_partial_rc, "0.7.0-rc.1", platforms=("macos", "android"))
        feed_partial_rc = root / "feed-070rc1-partial"
        build_feed(
            assets_dir=assets_partial_rc,
            output_dir=feed_partial_rc,
            key_file=key_file,
            version="0.7.0-rc.1",
            existing_feed_dir=feed_partial,
            expected_pubkey_hex=ephemeral_hex,
            platforms="macos,android",
        )
        _assert_feed_verified(feed_partial_rc, all_seven, pubkey_pem)
        for p in ("macos", "android"):
            assert read_manifest_version((feed_partial_rc / f"{p}-stable.json").read_bytes(), p).normalized == "0.6.1"
            assert read_manifest_version((feed_partial_rc / f"{p}-prerelease.json").read_bytes(), p).normalized == "0.7.0-rc.1"
        assert read_manifest_version((feed_partial_rc / "windows-stable.json").read_bytes(), "windows").normalized == "0.5.1"
        assert read_manifest_version((feed_partial_rc / "windows-prerelease.json").read_bytes(), "windows").normalized == "0.6.0-rc.1"

    print(
        "self-test OK: all Ed25519 signing, verification, partial-platform & 3-platform SemVer transitions, mirror parity, and tamper checks passed."
    )


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Sign Vela update manifests (Ed25519) and build/publish the update-feed branch."
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Alias for the `self-test` subcommand.",
    )
    sub = parser.add_subparsers(dest="command")

    p_sign = sub.add_parser(
        "sign-assets",
        help="Sign active platform vela-update-*.json manifests inside --assets-dir.",
    )
    p_sign.add_argument("--assets-dir", type=Path, required=True)
    p_sign.add_argument("--key-file", type=Path, required=True)
    p_sign.add_argument("--expected-pubkey-hex", default=None)
    p_sign.add_argument(
        "--platforms",
        default=",".join(ALL_PLATFORMS),
        help="Comma-separated platforms to sign (default: macos,windows,android).",
    )

    p_feed = sub.add_parser(
        "build-feed",
        help="Build signed update-feed directory with SemVer channel & omitted-platform preservation.",
    )
    p_feed.add_argument("--assets-dir", type=Path, required=True)
    p_feed.add_argument("--output-dir", type=Path, required=True)
    p_feed.add_argument("--key-file", type=Path, required=True)
    p_feed.add_argument("--version", required=True)
    p_feed.add_argument("--existing-feed-dir", type=Path, default=None)
    p_feed.add_argument("--mirrors-json", type=Path, default=None)
    p_feed.add_argument("--expected-pubkey-hex", default=None)
    p_feed.add_argument(
        "--platforms",
        default=",".join(ALL_PLATFORMS),
        help="Comma-separated platforms updated in this release (default: macos,windows,android).",
    )

    p_purge = sub.add_parser(
        "purge-cdn",
        help="Best-effort purge jsDelivr cache for published update-feed files.",
    )
    p_purge.add_argument("--files", nargs="+", required=True)
    p_purge.add_argument("--repo", default=DEFAULT_REPO)
    p_purge.add_argument("--branch", default=DEFAULT_BRANCH)
    p_purge.add_argument("--timeout", type=float, default=10.0)

    sub.add_parser(
        "self-test",
        help="Run end-to-end Ed25519 cryptographic and SemVer channel transition self-tests.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)

    if args.self_test or args.command == "self-test":
        run_self_test()
        return 0
    if args.command == "sign-assets":
        sign_assets(
            args.assets_dir,
            args.key_file,
            expected_pubkey_hex=args.expected_pubkey_hex,
            platforms=args.platforms,
        )
        return 0
    if args.command == "build-feed":
        build_feed(
            assets_dir=args.assets_dir,
            output_dir=args.output_dir,
            key_file=args.key_file,
            version=args.version,
            existing_feed_dir=args.existing_feed_dir,
            mirrors_json=args.mirrors_json,
            expected_pubkey_hex=args.expected_pubkey_hex,
            platforms=args.platforms,
        )
        return 0
    if args.command == "purge-cdn":
        purge_cdn(
            args.files,
            repo=args.repo,
            branch=args.branch,
            timeout=args.timeout,
        )
        return 0

    parser.print_help(sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
