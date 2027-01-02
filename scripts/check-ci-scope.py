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
    "android_armv7",
    "full_release_check",
    "scripts_site",
)

_PR_EVENTS = frozenset({"pull_request", "pull_request_target"})
_PATH_SCOPED_EVENTS = _PR_EVENTS | {"push"}
_ZERO_SHA = "0" * 40
_VERIFIED_CI_MODULE = None
_ANDROID_ARMV7_TRIGGER_SCRIPTS = frozenset(
    {
        "scripts/build-rust-android.sh",
        "scripts/package-android-release.sh",
    }
)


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


def _required_step_sets_for_main_job(
    scope_key: str,
    *,
    full_release_check: bool,
    android_armv7: bool,
) -> tuple[str, list[list[str]], bool]:
    """Return `(job_name, required_step_sets, allow_local_macos_attestation)` for `push/main` dedup."""
    if scope_key == "rust_core":
        return ("verify-rust", [["Verify Rust formatting, lints, and tests"]], False)
    if scope_key == "macos":
        if full_release_check:
            return (
                "verify-macos",
                [
                    [
                        "Build Swift packages and tests (warnings as errors)",
                        "Test Swift packages",
                        "Verify macOS DMG/ZIP/SHA256 packaging pipeline",
                    ]
                ],
                False,
            )
        return (
            "verify-macos",
            [["Build Swift packages and tests (warnings as errors)", "Test Swift packages"]],
            True,
        )
    if scope_key == "android":
        if full_release_check:
            steps = [
                "Lint Rust vela-ffi for Android arm64-v8a",
                "Run Android unit tests, lint, and release assembly (full release check)",
                "Verify Android release APK metadata (arm64-v8a)",
            ]
            if android_armv7:
                steps.extend(
                    [
                        "Lint Rust vela-ffi for Android armeabi-v7a",
                        "Verify Android release APK metadata (armeabi-v7a)",
                    ]
                )
            return ("verify-android", [steps], False)
        base = ["Lint Rust vela-ffi for Android arm64-v8a"]
        if android_armv7:
            base.append("Lint Rust vela-ffi for Android armeabi-v7a")
        return (
            "verify-android",
            [
                [*base, "Run Android unit tests, lint, and debug assembly (PR fast path)"],
                [*base, "Run Android unit tests, lint, and release assembly (full release check)"],
            ],
            False,
        )
    if scope_key == "windows":
        if full_release_check:
            return (
                "verify-windows",
                [
                    [
                        "Verify Windows Host formatting, lints, tests, and build",
                        "Verify Windows Inno Setup installer compilation",
                    ]
                ],
                False,
            )
        return ("verify-windows", [["Verify Windows Host formatting, lints, tests, and build"]], False)
    raise ValueError(f"Unsupported scope_key for main push dedup: {scope_key!r}")


def apply_verified_main_push_reuse(
    scope: dict[str, bool],
    *,
    event_name: str,
    ref: str,
    repo: str,
    head_sha: str,
    token: str,
    repo_root: Path,
    api_fn=None,
    tree_fn=None,
) -> tuple[dict[str, bool], list[str]]:
    """Skip redundant push/main platform jobs when exact HEAD^{tree} already passed on a merged PR."""
    updated = dict(scope)
    if event_name != "push" or ref != "refs/heads/main":
        return updated, []

    active_jobs = [k for k in ("rust_core", "macos", "android", "windows") if updated.get(k)]
    if not active_jobs:
        return updated, []

    if not token or not repo or not head_sha or head_sha == _ZERO_SHA:
        return updated, ["Skipping same-tree push/main CI reuse (missing GITHUB_TOKEN, repo, or head SHA)."]

    verified_ci = _load_verified_ci_module()
    resolve_tree = tree_fn or verified_ci.resolve_local_tree
    try:
        checkout_tree = resolve_tree(repo_root, "HEAD")
    except Exception as exc:
        return updated, [f"Could not resolve HEAD^{{tree}} ({exc}); running push/main CI jobs."]

    api_kwargs = {"api_fn": api_fn} if api_fn is not None else {}
    candidate_shas = verified_ci.find_candidate_shas(
        repo,
        head_sha,
        checkout_tree,
        token,
        **api_kwargs,
    )
    notes: list[str] = []
    full_release = bool(updated.get("full_release_check"))
    android_armv7 = bool(updated.get("android_armv7"))

    for key in active_jobs:
        job_name, step_sets, allow_local_macos = _required_step_sets_for_main_job(
            key,
            full_release_check=full_release,
            android_armv7=android_armv7,
        )
        passed, detail = verified_ci.check_job_passed_step_sets(
            repo,
            candidate_shas,
            checkout_tree,
            job_name,
            step_sets,
            token,
            allow_local_macos_attestation=allow_local_macos,
            **api_kwargs,
        )
        if passed:
            updated[key] = False
            if key == "android":
                updated["android_armv7"] = False
            notes.append(f"Skipping push/main {job_name} via same-tree verified CI: {detail}")
        else:
            notes.append(f"Keeping push/main {job_name} enabled: {detail}")

    return updated, notes


@dataclass(frozen=True)
class CiScope:
    rust_core: bool
    macos: bool
    windows: bool
    android: bool
    android_armv7: bool
    full_release_check: bool
    scripts_site: bool

    @classmethod
    def all_true(cls, *, android_armv7: bool = False) -> CiScope:
        return cls(
            rust_core=True,
            macos=True,
            windows=True,
            android=True,
            android_armv7=android_armv7,
            full_release_check=True,
            scripts_site=True,
        )

    def to_dict(self) -> dict[str, bool]:
        return {
            "rust_core": self.rust_core,
            "macos": self.macos,
            "windows": self.windows,
            "android": self.android,
            "android_armv7": self.android_armv7,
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


def _all_true_dict(*, android_armv7: bool = False) -> dict[str, bool]:
    return CiScope.all_true(android_armv7=android_armv7).to_dict()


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
    include_armv7: bool = False,
) -> dict[str, bool]:
    """Return CI job enablement flags for a given GitHub Actions event and file list."""
    if event_name not in _PATH_SCOPED_EVENTS or ref.startswith("refs/tags/"):
        return _all_true_dict(android_armv7=include_armv7 or ref.startswith("refs/tags/"))

    normalized = [p for p in (normalize_path(raw) for raw in changed_files) if p]
    if not normalized:
        return _all_true_dict(android_armv7=include_armv7)

    rust_core = False
    macos = False
    windows = False
    android = False
    android_armv7 = False
    full_release_check = False
    scripts_site = True

    for path in normalized:
        basename = PurePosixPath(path).name

        if (
            path == ".github/workflows/ci.yml"
            or path.startswith(".cargo/")
            or path in {"rust-toolchain", "rust-toolchain.toml"}
        ):
            return _all_true_dict(android_armv7=include_armv7)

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
            if path in _ANDROID_ARMV7_TRIGGER_SCRIPTS:
                android = True
                android_armv7 = True
                full_release_check = True
            elif basename.startswith("build-") or basename.startswith("package-"):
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
            or path in {"LICENSE", "LICENSE-MIT", ".gitignore", ".gitattributes", ".editorconfig"}
        ):
            scripts_site = True
        else:
            return _all_true_dict(android_armv7=include_armv7)

    if include_armv7 and android:
        android_armv7 = True

    return CiScope(
        rust_core=rust_core,
        macos=macos,
        windows=windows,
        android=android,
        android_armv7=android_armv7,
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
        "--no-renames",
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
    *,
    event_name: str = "pull_request",
) -> list[str] | None:
    """Detect changed paths for PR or push via git diff, failing closed to None on ambiguity."""
    if _commit_exists(repo_root, base_sha) and _commit_exists(repo_root, head_sha):
        operator = "..." if event_name in _PR_EVENTS else ".."
        files = _git_diff_names(repo_root, (f"{base_sha}{operator}{head_sha}",))
        if files is not None:
            return files

    if event_name in _PR_EVENTS:
        files = _git_diff_names(repo_root, ("HEAD^1", "HEAD"))
        if files is not None:
            return files

    print(
        "[vela] WARNING: Unable to determine changed files from git; defaulting all CI scopes to true.",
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
        "--include-armv7",
        default=os.environ.get("INCLUDE_ARMV7", "false"),
        help="Enable 32-bit Android armeabi-v7a lint/build checks (e.g. PR label 'include-armv7' or manual dispatch).",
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
    include_armv7 = _parse_bool(args.include_armv7)
    changed_files: list[str] | None
    if args.files is not None:
        changed_files = args.files
    elif args.event_name in _PATH_SCOPED_EVENTS and not args.ref.startswith("refs/tags/"):
        changed_files = detect_git_changed_files(
            repo_root,
            args.base_sha,
            args.head_sha,
            event_name=args.event_name,
        )
    else:
        changed_files = []

    if changed_files is None:
        scope = _all_true_dict(android_armv7=include_armv7)
        detected_count = 0
        displayed_files: list[str] = []
    else:
        scope = classify_scope(
            changed_files,
            event_name=args.event_name,
            ref=args.ref,
            include_armv7=include_armv7,
        )
        normalized = [p for p in (normalize_path(p) for p in changed_files) if p]
        detected_count = len(normalized)
        displayed_files = normalized[:30]

    token = os.environ.get("GITHUB_TOKEN", "")
    scope, attest_note = apply_local_macos_attestation(
        scope,
        event_name=args.event_name,
        ref=args.ref,
        repo=args.repo,
        head_sha=args.head_sha,
        token=token,
        repo_root=repo_root,
        force_cloud_macos=_parse_bool(args.force_cloud_macos),
    )
    scope, main_reuse_notes = apply_verified_main_push_reuse(
        scope,
        event_name=args.event_name,
        ref=args.ref,
        repo=args.repo,
        head_sha=args.head_sha,
        token=token,
        repo_root=repo_root,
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
        for note in main_reuse_notes:
            print(f"[vela] {note}")
        flags_summary = " ".join(
            f"{key}={'true' if scope[key] else 'false'}" for key in SCOPE_KEYS
        )
        print(f"[vela] Scope flags: {flags_summary}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
