#!/usr/bin/env bash
# Scan git-tracked files for leaked local home paths, private keys, or secret tokens.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

python3 - <<'PY'
from pathlib import Path
import re
import subprocess
import sys

SELF_PATH = "scripts/privacy-scan.sh"

FORBIDDEN_EXT_RE = re.compile(
    r"\.(jks|keystore|p12|pfx|pem|key|p8|mobileprovision)$",
    re.IGNORECASE,
)

PLACEHOLDER_USERS = {
    "user",
    "username",
    "yourname",
    "your-user",
    "example",
    "runner",
    "admin",
    "alice",
    "bob",
}

CONTENT_PATTERNS = [
    (
        "macOS absolute user home path",
        re.compile(r"/Users/([A-Za-z0-9._-]+)/"),
    ),
    (
        "Windows absolute user home path",
        re.compile(r"[A-Za-z]:\\Users\\([A-Za-z0-9._-]+)\\"),
    ),
    (
        "Private key material",
        re.compile(r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED )?PRIVATE KEY-----"),
    ),
    (
        "GitHub personal access token",
        re.compile(r"\b(?:ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b"),
    ),
    (
        "Cloud access key",
        re.compile(r"\bAKIA[0-9A-Z]{16}\b"),
    ),
]


def is_binary(data: bytes) -> bool:
    return b"\x00" in data[:8192]


raw = subprocess.check_output(["git", "ls-files", "-z"])
tracked_files = [p.decode("utf-8", errors="surrogateescape") for p in raw.split(b"\x00") if p]

violations: list[str] = []

for rel_path in tracked_files:
    if rel_path == SELF_PATH:
        continue

    if FORBIDDEN_EXT_RE.search(rel_path):
        violations.append(f"{rel_path}: tracked private key / keystore file")
        continue

    file_path = Path(rel_path)
    if not file_path.is_file():
        continue

    data = file_path.read_bytes()
    if is_binary(data):
        continue

    text = data.decode("utf-8", errors="replace")
    for lineno, line in enumerate(text.splitlines(), start=1):
        for label, pattern in CONTENT_PATTERNS:
            for match in pattern.finditer(line):
                if match.lastindex and match.group(1).lower() in PLACEHOLDER_USERS:
                    continue
                violations.append(f"{rel_path}:{lineno}: {label}")
                break

if violations:
    print("ERROR: Privacy / secret scan failed:", file=sys.stderr)
    for item in violations:
        print(f"  - {item}", file=sys.stderr)
    sys.exit(1)

print(f"[vela] Privacy scan passed ({len(tracked_files)} tracked files checked).")
PY
