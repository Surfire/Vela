#!/usr/bin/env python3
"""Classify changed repository paths into Vela CI platform scopes and release-check triggers."""

from __future__ import annotations

import argparse
from collections.abc import Iterable
from dataclasses import dataclass
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sys
import unittest


SCOPE_KEYS: tuple[str, ...] = (
    "rust_core",
    "macos",
    "windows",
    "android",
    "full_release_check",
    "scripts_site",
)

_PR_EVENTS = frozenset({"pull_request", "pull_request_target"})
_ZERO_SHA = "0" * 40
_VERIFIED_CI_MODULE = None


def _load_verified_ci_module():
    global _VERIFIED_CI_MODULE
    if _VERIFIED_CI_MODULE is None:
        script_path = Path(__file__).resolve().with_name("check-verified-ci.py")
        spec = importlib.util.spec_from_file_location("vela_check_verified_ci", script_path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Unable to load {script_path}")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        _VERIFIED_CI_MODULE = module
    return _VERIFIED_CI_MODULE


def _parse_bool(value: object) -> bool:
    if isinstance(value, bool):
        return value
    return str(value).strip().lower() in {"1", "true", "yes"}


def apply_local_macos_attestation(
    scope: dict[str, bool],
    *,
    event_name: str,
    ref: str,
    repo: str,
    head_sha: str,
    token: str,
    repo_root: Path,
    force_cloud_macos: bool = False,
    api_fn=None,
    tree_fn=None,
) -> tuple[dict[str, bool], str | None]:
    """Skip cloud verify-macos on PRs when an owner local macOS attestation matches HEAD^{tree}."""
    updated = dict(scope)
    if not updated.get("macos"):
        return updated, None
    if event_name != "pull_request" or ref.startswith("refs/tags/"):
        return (
            updated,
            f"Keeping cloud verify-macos enabled for event={event_name!r} ref={ref or '<unset>'}.",
        )
    if updated.get("full_release_check"):
        return updated, "Keeping cloud verify-macos enabled because full_release_check=true."
    if force_cloud_macos:
        return updated, "Keeping cloud verify-macos enabled because force-cloud-macos is set."
    if not token or not repo or not head_sha:
        return (
            updated,
            "Skipping local macOS attestation check (missing GITHUB_TOKEN, repo, or PR head SHA).",
        )

    verified_ci = _load_verified_ci_module()
    resolve_tree = tree_fn or verified_ci.resolve_local_tree
    try:
        checkout_tree = resolve_tree(repo_root, "HEAD")
    except Exception as exc:
        return (
            updated,
            f"Could not resolve HEAD^{{tree}} ({exc}); keeping cloud verify-macos enabled.",
        )

    check_kwargs = {}
    if api_fn is not None:
        check_kwargs["api_fn"] = api_fn
    attested, reason = verified_ci.check_local_macos_attestation(
        repo,
        head_sha,
        checkout_tree,
        token,
        **check_kwargs,
    )
    if attested:
        updated["macos"] = False
        return updated, f"Skipping cloud verify-macos via local attestation: {reason}"
    return updated, f"Keeping cloud verify-macos enabled: {reason}"


@dataclass(frozen=True)
class CiScope:
    rust_core: bool
    macos: bool
    windows: bool
    android: bool
    full_release_check: bool
    scripts_site: bool

    @classmethod
    def all_true(cls) -> CiScope:
        return cls(
            rust_core=True,
            macos=True,
            windows=True,
            android=True,
            full_release_check=True,
            scripts_site=True,
        )

    def to_dict(self) -> dict[str, bool]:
        return {
            "rust_core": self.rust_core,
            "macos": self.macos,
            "windows": self.windows,
            "android": self.android,
            "full_release_check": self.full_release_check,
            "scripts_site": self.scripts_site,
        }


def normalize_path(raw: str) -> str:
    """Normalize a repo-relative path without corrupting leading-dot entries like `.github/`."""
    path = raw.strip().replace("\\", "/")
    while path.startswith("./"):
        path = path[2:]
    while path.startswith("/"):
        path = path[1:]
    return path


def _all_true_dict() -> dict[str, bool]:
    return CiScope.all_true().to_dict()


def _is_android_build_config(basename: str) -> bool:
    return (
        basename == "build.gradle"
        or basename.startswith("build.gradle.")
        or basename in {"proguard-rules.pro", "gradle.properties", "gradle-wrapper.properties"}
        or basename.startswith("settings.gradle")
    )


def classify_scope(
    changed_files: Iterable[str],
    *,
    event_name: str = "pull_request",
    ref: str = "",
) -> dict[str, bool]:
    """Return CI job enablement flags for a given GitHub Actions event and file list."""
    if event_name not in _PR_EVENTS or ref.startswith("refs/tags/"):
        return _all_true_dict()

    normalized = [p for p in (normalize_path(raw) for raw in changed_files) if p]
    if not normalized:
        return _all_true_dict()

    rust_core = False
    macos = False
    windows = False
    android = False
    full_release_check = False
    scripts_site = True

    for path in normalized:
        basename = PurePosixPath(path).name

        if (
            path == ".github/workflows/ci.yml"
            or path.startswith(".cargo/")
            or path in {"rust-toolchain", "rust-toolchain.toml"}
        ):
            return _all_true_dict()

        if path.startswith("core/"):
            rust_core = True
            macos = True
            windows = True
            android = True
            if basename in {"Cargo.toml", "Cargo.lock"}:
                full_release_check = True
        elif path.startswith("macos/"):
            macos = True
            if basename in {"Package.swift", "Package.resolved"}:
                full_release_check = True
        elif path.startswith("windows/"):
            windows = True
            if (
                basename in {"Cargo.toml", "Cargo.lock"}
                or path.startswith("windows/installer/")
                or path == "windows/build.rs"
            ):
                full_release_check = True
        elif path.startswith("android/"):
            android = True
            if _is_android_build_config(basename):
                full_release_check = True
        elif path.startswith("scripts/"):
            scripts_site = True
            if basename.startswith("build-") or basename.startswith("package-"):
                full_release_check = True
                if "macos" in basename:
                    macos = True
                elif "android" in basename:
                    android = True
                elif "windows" in basename:
                    windows = True
                else:
                    rust_core = True
                    macos = True
                    windows = True
                    android = True
        elif path.startswith(("docs/", "site/", "packaging/", "benchmarks/")):
            scripts_site = True
            if path == "docs/brand/Vela.icns":
                macos = True
                full_release_check = True
        elif path.startswith(".github/"):
            scripts_site = True
        elif "/" not in path and (
            path.endswith((".md", ".txt"))
            or path in {"LICENSE", ".gitignore", ".gitattributes", ".editorconfig"}
        ):
            scripts_site = True
        else:
            return _all_true_dict()

    return CiScope(
        rust_core=rust_core,
        macos=macos,
        windows=windows,
        android=android,
        full_release_check=full_release_check,
        scripts_site=scripts_site,
    ).to_dict()


def _commit_exists(repo_root: Path, sha: str) -> bool:
    if not sha or sha == _ZERO_SHA:
        return False
    proc = subprocess.run(
        ["git", "-C", str(repo_root), "cat-file", "-e", f"{sha}^{{commit}}"],
        capture_output=True,
        check=False,
    )
    return proc.returncode == 0


def _git_diff_names(repo_root: Path, diff_range: tuple[str, ...]) -> list[str] | None:
    cmd = [
        "git",
        "-C",
        str(repo_root),
        "-c",
        "core.quotepath=false",
        "diff",
        "-z",
        "--name-only",
        "--diff-filter=ACDMRTUXB",
        *diff_range,
    ]
    proc = subprocess.run(cmd, capture_output=True, check=False)
    if proc.returncode != 0:
        return None
    return [
        entry.decode("utf-8", errors="surrogateescape")
        for entry in proc.stdout.split(b"\x00")
        if entry
    ]


def detect_git_changed_files(
    repo_root: Path,
    base_sha: str,
    head_sha: str,
) -> list[str] | None:
    """Detect changed paths for a PR via merge-base diff, falling back to HEAD^1..HEAD."""
    if _commit_exists(repo_root, base_sha) and _commit_exists(repo_root, head_sha):
        files = _git_diff_names(repo_root, (f"{base_sha}...{head_sha}",))
        if files is not None:
            return files

    files = _git_diff_names(repo_root, ("HEAD^1", "HEAD"))
    if files is not None:
        return files

    print(
        "[vela] WARNING: Unable to determine PR changed files from git; defaulting all CI scopes to true.",
        file=sys.stderr,
    )
    return None


def write_github_output(output_path: Path, scope: dict[str, bool]) -> None:
    lines = [f"{key}={'true' if scope[key] else 'false'}\n" for key in SCOPE_KEYS]
    with output_path.open("a", encoding="utf-8") as fh:
        fh.writelines(lines)


def run_self_test() -> int:
    test_file = Path(__file__).resolve().with_name("test_check_ci_scope.py")
    if not test_file.is_file():
        print(f"ERROR: Missing unit test suite {test_file}", file=sys.stderr)
        return 1
    suite = unittest.defaultTestLoader.discover(
        start_dir=str(test_file.parent),
        pattern=test_file.name,
    )
    if suite.countTestCases() == 0:
        print(f"ERROR: Discovered 0 tests in {test_file}", file=sys.stderr)
        return 1
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Classify changed files into Vela CI platform scopes."
    )
    parser.add_argument("--event-name", default="pull_request")
    parser.add_argument("--ref", default="")
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    parser.add_argument("--base-sha", default="")
    parser.add_argument("--head-sha", default="")
    parser.add_argument(
        "--force-cloud-macos",
        default=os.environ.get("FORCE_CLOUD_MACOS", "false"),
        help="Disable local macOS attestation skip when truthy (e.g. PR label 'force-cloud-macos').",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
    )
    parser.add_argument(
        "--files",
        nargs="*",
        default=None,
        help="Explicit changed file paths (skips git diff detection).",
    )
    parser.add_argument("--github-output", default="")
    parser.add_argument("--json", action="store_true", help="Print JSON scope object to stdout.")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run the check-ci-scope unittest suite.",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    repo_root = args.repo_root.resolve()
    changed_files: list[str] | None
    if args.files is not None:
        changed_files = args.files
    elif args.event_name in _PR_EVENTS and not args.ref.startswith("refs/tags/"):
        changed_files = detect_git_changed_files(repo_root, args.base_sha, args.head_sha)
    else:
        changed_files = []

    if changed_files is None:
        scope = _all_true_dict()
        detected_count = 0
        displayed_files: list[str] = []
    else:
        scope = classify_scope(changed_files, event_name=args.event_name, ref=args.ref)
        normalized = [p for p in (normalize_path(p) for p in changed_files) if p]
        detected_count = len(normalized)
        displayed_files = normalized[:30]

    scope, attest_note = apply_local_macos_attestation(
        scope,
        event_name=args.event_name,
        ref=args.ref,
        repo=args.repo,
        head_sha=args.head_sha,
        token=os.environ.get("GITHUB_TOKEN", ""),
        repo_root=repo_root,
        force_cloud_macos=_parse_bool(args.force_cloud_macos),
    )

    if args.github_output:
        write_github_output(Path(args.github_output), scope)

    if args.json:
        print(json.dumps(scope, sort_keys=True))
    else:
        print(f"[vela] CI scope event={args.event_name} ref={args.ref or '<unset>'} files={detected_count}")
        for rel in displayed_files:
            print(f"  - {rel}")
        if detected_count > len(displayed_files):
            print(f"  ... ({detected_count - len(displayed_files)} more)")
        if attest_note:
            print(f"[vela] {attest_note}")
        flags_summary = " ".join(
            f"{key}={'true' if scope[key] else 'false'}" for key in SCOPE_KEYS
        )
        print(f"[vela] Scope flags: {flags_summary}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
