#!/usr/bin/env python3
"""SHA256 evidence manifest generator and verifier for shootout benchmark runs."""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
from pathlib import Path, PurePosixPath
from typing import Iterable


MANIFEST_FILENAME = "SHA256SUMS.txt"
_CHUNK_SIZE = 1024 * 1024


@dataclass(frozen=True)
class VerifyReport:
    ok: bool
    verified_count: int
    missing: tuple[str, ...]
    mismatched: tuple[str, ...]
    unexpected: tuple[str, ...]
    errors: tuple[str, ...]

    def to_dict(self) -> dict[str, object]:
        return {
            "ok": self.ok,
            "verified_count": self.verified_count,
            "missing": list(self.missing),
            "mismatched": list(self.mismatched),
            "unexpected": list(self.unexpected),
            "errors": list(self.errors),
        }


def compute_sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(_CHUNK_SIZE)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def _is_safe_relpath(rel_posix: str) -> bool:
    if not rel_posix or rel_posix.startswith("/") or "\\" in rel_posix:
        return False
    p = PurePosixPath(rel_posix)
    if p.is_absolute():
        return False
    return all(part not in ("", ".", "..") for part in p.parts)


def _iter_evidence_files(run_dir: Path, exclude_names: set[str]) -> list[tuple[str, Path]]:
    root = run_dir.resolve()
    items: list[tuple[str, Path]] = []
    for path in root.rglob("*"):
        if path.is_symlink() or not path.is_file():
            continue
        rel = path.relative_to(root).as_posix()
        if rel in exclude_names or path.name in exclude_names:
            continue
        items.append((rel, path))
    items.sort(key=lambda pair: pair[0])
    return items


def generate_sha256sums(
    run_dir: Path,
    *,
    manifest_name: str = MANIFEST_FILENAME,
    exclude: Iterable[str] = (),
) -> Path:
    """Write deterministic POSIX-relative `SHA256SUMS.txt` covering all evidence files in `run_dir`."""
    root = run_dir.resolve()
    if not root.is_dir():
        raise FileNotFoundError(f"Evidence directory does not exist: {root}")
    exclude_set = {manifest_name, *exclude}
    entries = _iter_evidence_files(root, exclude_set)
    lines = [f"{compute_sha256(path)}  {rel}\n" for rel, path in entries]
    out_path = root / manifest_name
    out_path.write_text("".join(lines), encoding="utf-8")
    return out_path


def verify_sha256sums(
    run_dir: Path,
    *,
    manifest_name: str = MANIFEST_FILENAME,
    allow_unexpected: bool = False,
) -> VerifyReport:
    """Verify every digest listed in `SHA256SUMS.txt`, rejecting traversal, drift, or missing files."""
    root = run_dir.resolve()
    manifest_path = root / manifest_name
    if not manifest_path.is_file():
        return VerifyReport(
            ok=False,
            verified_count=0,
            missing=(),
            mismatched=(),
            unexpected=(),
            errors=(f"manifest not found: {manifest_name}",),
        )

    expected: dict[str, str] = {}
    errors: list[str] = []
    for lineno, raw_line in enumerate(manifest_path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw_line.strip()
        if not line:
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            errors.append(f"malformed line {lineno}")
            continue
        digest, rel = parts[0].lower(), parts[1].strip()
        if rel.startswith("*"):
            rel = rel[1:]
        if len(digest) != 64 or any(ch not in "0123456789abcdef" for ch in digest):
            errors.append(f"invalid sha256 digest on line {lineno}")
            continue
        if not _is_safe_relpath(rel):
            errors.append(f"unsafe path on line {lineno}: {rel!r}")
            continue
        if rel in expected:
            errors.append(f"duplicate manifest entry on line {lineno}: {rel}")
            continue
        expected[rel] = digest

    missing: list[str] = []
    mismatched: list[str] = []
    verified = 0

    for rel, exp_digest in sorted(expected.items()):
        candidate = root / rel
        if candidate.is_symlink():
            errors.append(f"symlink rejected: {rel}")
            continue
        try:
            resolved = candidate.resolve(strict=False)
            resolved.relative_to(root)
        except ValueError:
            errors.append(f"path escapes run_dir: {rel}")
            continue
        if not candidate.is_file():
            missing.append(rel)
            continue
        actual = compute_sha256(candidate)
        if actual != exp_digest:
            mismatched.append(rel)
        else:
            verified += 1

    actual_files = {rel for rel, _ in _iter_evidence_files(root, {manifest_name})}
    unexpected = sorted(actual_files - set(expected.keys()))

    ok = not errors and not missing and not mismatched and (allow_unexpected or not unexpected)
    return VerifyReport(
        ok=ok,
        verified_count=verified,
        missing=tuple(missing),
        mismatched=tuple(mismatched),
        unexpected=tuple(unexpected),
        errors=tuple(errors),
    )
