#!/usr/bin/env python3
"""Unit tests for scripts/check-ci-scope.py."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


_SCRIPT_PATH = Path(__file__).resolve().with_name("check-ci-scope.py")
_SPEC = importlib.util.spec_from_file_location("check_ci_scope", _SCRIPT_PATH)
assert _SPEC is not None and _SPEC.loader is not None
_MODULE = importlib.util.module_from_spec(_SPEC)
sys.modules[_SPEC.name] = _MODULE
_SPEC.loader.exec_module(_MODULE)

normalize_path = _MODULE.normalize_path
classify_scope = _MODULE.classify_scope
apply_local_macos_attestation = _MODULE.apply_local_macos_attestation


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
        text=True,
    )
    return proc.stdout.strip()


class CheckCiScopeTests(unittest.TestCase):
    def test_scope_checkout_includes_pr_merge_base(self) -> None:
        workflow = (_SCRIPT_PATH.parents[1] / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        scope = workflow.split("  scope:", 1)[1].split("  verify-scripts:", 1)[0]
        self.assertIn("fetch-depth: 0", scope)
        self.assertIn("statuses: read", scope)
        self.assertIn("GITHUB_TOKEN:", scope)
        self.assertIn("PR_HEAD_SHA:", scope)
        self.assertIn("FORCE_CLOUD_MACOS:", scope)
        self.assertIn("force-cloud-macos", scope)

    def _assert_scope(
        self,
        files: list[str],
        *,
        event_name: str = "pull_request",
        ref: str = "",
        rust_core: bool = False,
        macos: bool = False,
        windows: bool = False,
        android: bool = False,
        full_release_check: bool = False,
        scripts_site: bool = True,
    ) -> None:
        got = classify_scope(files, event_name=event_name, ref=ref)
        expected = {
            "rust_core": rust_core,
            "macos": macos,
            "windows": windows,
            "android": android,
            "full_release_check": full_release_check,
            "scripts_site": scripts_site,
        }
        self.assertEqual(got, expected, f"files={files!r}, event={event_name!r}, ref={ref!r}")

    def test_normalize_path_preserves_dot_directories(self) -> None:
        self.assertEqual(normalize_path("./.github/workflows/ci.yml"), ".github/workflows/ci.yml")
        self.assertEqual(normalize_path(".github/workflows/ci.yml"), ".github/workflows/ci.yml")
        self.assertEqual(normalize_path("././core/Cargo.toml"), "core/Cargo.toml")
        self.assertEqual(normalize_path("windows\\src\\main.rs"), "windows/src/main.rs")
        self.assertEqual(normalize_path("  /docs/ARCHITECTURE.md  "), "docs/ARCHITECTURE.md")

    def test_docs_site_packaging_and_non_build_scripts_only_run_scripts_site(self) -> None:
        for files in (
            ["README.md", "docs/ARCHITECTURE.md"],
            ["site/index.html", "site/app.js", "site/styles.css"],
            ["packaging/homebrew/Casks/vela.rb"],
            ["benchmarks/vela-bench/schema.py"],
            ["scripts/privacy-scan.sh", "scripts/check-site-and-ui.py"],
            [".github/workflows/pages.yml"],
        ):
            with self.subTest(files=files):
                self._assert_scope(files)

    def test_single_platform_routine_prs(self) -> None:
        self._assert_scope(
            ["macos/Sources/VelaHostCore/InputAndAXEngine.swift"],
            macos=True,
        )
        self._assert_scope(
            ["android/app/src/main/java/app/vela/android/MainActivity.kt"],
            android=True,
        )
        self._assert_scope(
            ["windows/src/tray.rs"],
            windows=True,
        )

    def test_shared_rust_core_routine_pr(self) -> None:
        self._assert_scope(
            ["core/vela-transport/src/lib.rs"],
            rust_core=True,
            macos=True,
            windows=True,
            android=True,
            full_release_check=False,
        )

    def test_full_release_check_triggers(self) -> None:
        for rust_manifest in (["core/Cargo.toml"], ["core/Cargo.lock"]):
            with self.subTest(files=rust_manifest):
                self._assert_scope(
                    rust_manifest,
                    rust_core=True,
                    macos=True,
                    windows=True,
                    android=True,
                    full_release_check=True,
                )

        for win_cfg in (
            ["windows/Cargo.toml"],
            ["windows/Cargo.lock"],
            ["windows/installer/vela.iss"],
            ["windows/build.rs"],
        ):
            with self.subTest(files=win_cfg):
                self._assert_scope(win_cfg, windows=True, full_release_check=True)

        for android_cfg in (
            ["android/app/build.gradle.kts"],
            ["android/build.gradle.kts"],
            ["android/app/proguard-rules.pro"],
            ["android/gradle.properties"],
            ["android/gradle/wrapper/gradle-wrapper.properties"],
        ):
            with self.subTest(files=android_cfg):
                self._assert_scope(android_cfg, android=True, full_release_check=True)

        self._assert_scope(["macos/Package.swift"], macos=True, full_release_check=True)
        self._assert_scope(["scripts/build-macos-app.sh"], macos=True, full_release_check=True)
        self._assert_scope(["scripts/package-macos-release.sh"], macos=True, full_release_check=True)
        self._assert_scope(["scripts/build-rust-android.sh"], android=True, full_release_check=True)
        self._assert_scope(["scripts/package-android-release.sh"], android=True, full_release_check=True)
        self._assert_scope(
            ["scripts/build-generic.sh"],
            rust_core=True,
            macos=True,
            windows=True,
            android=True,
            full_release_check=True,
        )

        for ci_file in ([".github/workflows/ci.yml"], ["./.github/workflows/ci.yml"]):
            with self.subTest(files=ci_file):
                self._assert_scope(
                    ci_file,
                    rust_core=True,
                    macos=True,
                    windows=True,
                    android=True,
                    full_release_check=True,
                )

        self._assert_scope(["docs/brand/Vela.icns"], macos=True, full_release_check=True)

    def test_multi_platform_combination(self) -> None:
        self._assert_scope(
            [
                "macos/Sources/VelaHostCore/Foo.swift",
                "android/app/src/main/java/app/vela/android/Bar.kt",
            ],
            macos=True,
            android=True,
            rust_core=False,
            windows=False,
            full_release_check=False,
        )

    def test_event_level_full_checks(self) -> None:
        for event_name, ref in (
            ("push", "refs/heads/main"),
            ("push", "refs/tags/v0.7.5"),
            ("workflow_dispatch", "refs/heads/main"),
            ("pull_request", "refs/tags/v0.7.5"),
        ):
            with self.subTest(event_name=event_name, ref=ref):
                self._assert_scope(
                    ["README.md"],
                    event_name=event_name,
                    ref=ref,
                    rust_core=True,
                    macos=True,
                    windows=True,
                    android=True,
                    full_release_check=True,
                )

    def test_failsafe_empty_and_unknown_root_file(self) -> None:
        self._assert_scope(
            [],
            rust_core=True,
            macos=True,
            windows=True,
            android=True,
            full_release_check=True,
        )
        self._assert_scope(
            ["new-tool.toml"],
            rust_core=True,
            macos=True,
            windows=True,
            android=True,
            full_release_check=True,
        )

    def test_cli_git_diff_and_github_output(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-ci-scope-test-") as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            _git(repo, "init", "-b", "main")
            _git(repo, "config", "user.name", "Test User")
            _git(repo, "config", "user.email", "test@example.com")

            (repo / "docs").mkdir()
            (repo / "docs/README.md").write_text("base\n", encoding="utf-8")
            _git(repo, "add", "docs/README.md")
            _git(repo, "commit", "-m", "base")
            base_sha = _git(repo, "rev-parse", "HEAD")

            _git(repo, "checkout", "-b", "pr-docs")
            (repo / "docs/README.md").write_text("updated\n", encoding="utf-8")
            _git(repo, "add", "docs/README.md")
            _git(repo, "commit", "-m", "update docs")
            head_sha = _git(repo, "rev-parse", "HEAD")

            gh_out = Path(tmp) / "github_output.txt"
            proc = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(_SCRIPT_PATH),
                    "--event-name",
                    "pull_request",
                    "--base-sha",
                    base_sha,
                    "--head-sha",
                    head_sha,
                    "--repo-root",
                    str(repo),
                    "--github-output",
                    str(gh_out),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertIn("docs/README.md", proc.stdout)
            lines = gh_out.read_text(encoding="utf-8").splitlines()
            self.assertEqual(
                lines,
                [
                    "rust_core=false",
                    "macos=false",
                    "windows=false",
                    "android=false",
                    "full_release_check=false",
                    "scripts_site=true",
                ],
            )

    def test_local_macos_attestation_skips_only_macos_on_routine_pr(self) -> None:
        head_sha = "1234567890abcdef1234567890abcdef12345678"
        tree_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        base_scope = classify_scope(["core/vela-transport/src/lib.rs"], event_name="pull_request")
        self.assertTrue(base_scope["macos"])
        self.assertFalse(base_scope["full_release_check"])

        def fake_api(endpoint: str, _token: str):
            self.assertEqual(
                endpoint,
                f"repos/Surfire/Vela/commits/{head_sha}/statuses?per_page=100",
            )
            return [
                {
                    "context": "vela/local-macos-verified",
                    "state": "success",
                    "description": f"tree={tree_sha} arch=arm64 macOS=15.4 31s",
                    "creator": {"login": "Surfire", "type": "User"},
                }
            ]

        updated, note = apply_local_macos_attestation(
            base_scope,
            event_name="pull_request",
            ref="refs/pull/140/merge",
            repo="Surfire/Vela",
            head_sha=head_sha,
            token="tok",
            repo_root=Path("."),
            force_cloud_macos=False,
            api_fn=fake_api,
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertFalse(updated["macos"])
        self.assertTrue(updated["rust_core"])
        self.assertTrue(updated["windows"])
        self.assertTrue(updated["android"])
        self.assertTrue(updated["scripts_site"])
        self.assertIn("Skipping cloud verify-macos", note or "")

    def test_local_macos_attestation_escape_hatches_and_fail_closed(self) -> None:
        head_sha = "1234567890abcdef1234567890abcdef12345678"
        tree_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        stale_tree = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        pr_macos_scope = classify_scope(["macos/Sources/VelaHostCore/Foo.swift"], event_name="pull_request")
        full_macos_scope = classify_scope(["macos/Package.swift"], event_name="pull_request")
        main_scope = classify_scope(["macos/Sources/VelaHostCore/Foo.swift"], event_name="push", ref="refs/heads/main")

        def must_not_call(_ep: str, _tok: str):
            raise AssertionError("GitHub API should not be called when escape hatch is active")

        # 1. force-cloud-macos label never skips
        updated, note = apply_local_macos_attestation(
            pr_macos_scope,
            event_name="pull_request",
            ref="refs/pull/140/merge",
            repo="Surfire/Vela",
            head_sha=head_sha,
            token="tok",
            repo_root=Path("."),
            force_cloud_macos=True,
            api_fn=must_not_call,
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(updated["macos"])
        self.assertIn("force-cloud-macos", note or "")

        # 2. full_release_check=true never skips
        updated, note = apply_local_macos_attestation(
            full_macos_scope,
            event_name="pull_request",
            ref="refs/pull/140/merge",
            repo="Surfire/Vela",
            head_sha=head_sha,
            token="tok",
            repo_root=Path("."),
            force_cloud_macos=False,
            api_fn=must_not_call,
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(updated["macos"])
        self.assertIn("full_release_check=true", note or "")

        # 3. push to main never skips
        updated, note = apply_local_macos_attestation(
            main_scope,
            event_name="push",
            ref="refs/heads/main",
            repo="Surfire/Vela",
            head_sha=head_sha,
            token="tok",
            repo_root=Path("."),
            force_cloud_macos=False,
            api_fn=must_not_call,
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(updated["macos"])
        self.assertIn("event='push'", note or "")

        # 4. stale PR base (tree mismatch) fails closed
        updated, note = apply_local_macos_attestation(
            pr_macos_scope,
            event_name="pull_request",
            ref="refs/pull/140/merge",
            repo="Surfire/Vela",
            head_sha=head_sha,
            token="tok",
            repo_root=Path("."),
            force_cloud_macos=False,
            api_fn=lambda _ep, _tok: [
                {
                    "context": "vela/local-macos-verified",
                    "state": "success",
                    "description": f"tree={stale_tree} arch=arm64 macOS=15.4 30s",
                    "creator": {"login": "Surfire", "type": "User"},
                }
            ],
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(updated["macos"])
        self.assertIn("tree mismatch", note or "")

        # 5. non-owner creator fails closed
        updated, note = apply_local_macos_attestation(
            pr_macos_scope,
            event_name="pull_request",
            ref="refs/pull/140/merge",
            repo="Surfire/Vela",
            head_sha=head_sha,
            token="tok",
            repo_root=Path("."),
            force_cloud_macos=False,
            api_fn=lambda _ep, _tok: [
                {
                    "context": "vela/local-macos-verified",
                    "state": "success",
                    "description": f"tree={tree_sha} arch=arm64 macOS=15.4 30s",
                    "creator": {"login": "fork-attacker", "type": "User"},
                }
            ],
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(updated["macos"])
        self.assertIn("non-owner", note or "")

        # 6. API error fails closed
        updated, note = apply_local_macos_attestation(
            pr_macos_scope,
            event_name="pull_request",
            ref="refs/pull/140/merge",
            repo="Surfire/Vela",
            head_sha=head_sha,
            token="tok",
            repo_root=Path("."),
            force_cloud_macos=False,
            api_fn=lambda _ep, _tok: (_ for _ in ()).throw(RuntimeError("timeout")),
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(updated["macos"])
        self.assertIn("lookup failed", note or "")


if __name__ == "__main__":
    unittest.main()
