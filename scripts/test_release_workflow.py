#!/usr/bin/env python3
"""Regression tests for release workflow packaging paths, flake guards, and macOS packaging script."""

from __future__ import annotations

from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest


REPO_ROOT = Path(__file__).resolve().parent.parent
RELEASE_YML = REPO_ROOT / ".github" / "workflows" / "release.yml"
PACKAGE_MACOS_SH = REPO_ROOT / "scripts" / "package-macos-release.sh"


class ReleaseWorkflowRegressionTests(unittest.TestCase):
    def test_release_notes_use_the_published_build_for_v084(self) -> None:
        renderer = REPO_ROOT / "scripts" / "render-release-notes.py"
        common_args = ["--changelog", str(REPO_ROOT / "CHANGELOG.md"), "--tag", "v0.8.4", "--strict"]
        for mode, options in (("body", ["--build", "46"]), ("summary", [])):
            with self.subTest(mode=mode):
                result = subprocess.run(
                    [sys.executable, "-B", str(renderer), mode, *common_args, *options],
                    check=True,
                    capture_output=True,
                    text=True,
                )
                notes = result.stdout
                self.assertIn("跨版本鼠标不跟手/回跳与四角死区", notes)
                self.assertNotIn("build 45", notes)
                if mode == "body":
                    self.assertIn("Vela v0.8.4（build 46", notes)
                    self.assertIn("Screen & System Audio Recording", notes)
                    self.assertLess(notes.index("Before upgrading on macOS"), notes.index("核心更新"))

    def test_release_yml_src_archive_uses_absolute_output_path(self) -> None:
        text = RELEASE_YML.read_text(encoding="utf-8")
        self.assertNotIn(
            '-o "release-assets/',
            text,
            "git -C repo archive must not use a relative release-assets/ output path",
        )
        self.assertIn(
            'git -C repo archive --format=tar.gz --prefix="Vela-${TAG}/" HEAD '
            '-o "$PWD/release-assets/Vela-${TAG}-src.tar.gz"',
            text,
        )
        for match in re.finditer(r'git\s+-C\s+\S+\s+archive\b[^\n]*-o\s+("?)([^"\s|]+)\1', text):
            out_path = match.group(2)
            self.assertTrue(
                out_path.startswith(("/", "$PWD/", "${PWD}/")),
                f"Expected absolute archive output path after git -C, got {out_path!r}",
            )

    def test_git_c_archive_with_absolute_output_succeeds_without_repo_subdir(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-rel-archive-") as tmp:
            base = Path(tmp)
            repo = base / "repo"
            out_dir = base / "release-assets"
            repo.mkdir()
            out_dir.mkdir()

            subprocess.run(["git", "init", str(repo)], check=True, capture_output=True)
            subprocess.run(
                ["git", "-C", str(repo), "config", "user.name", "Vela Test"],
                check=True,
                capture_output=True,
            )
            subprocess.run(
                ["git", "-C", str(repo), "config", "user.email", "test@example.com"],
                check=True,
                capture_output=True,
            )
            (repo / "README.md").write_text("hello vela\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "README.md"], check=True, capture_output=True)
            subprocess.run(
                ["git", "-C", str(repo), "commit", "-m", "init"],
                check=True,
                capture_output=True,
            )

            # Confirm the old relative path bug fails when repo/release-assets does not exist.
            rel_proc = subprocess.run(
                [
                    "git",
                    "-C",
                    "repo",
                    "archive",
                    "--format=tar.gz",
                    "--prefix=Vela-v0.8.0/",
                    "HEAD",
                    "-o",
                    "release-assets/Vela-v0.8.0-src.tar.gz",
                ],
                cwd=base,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(rel_proc.returncode, 0)
            self.assertIn("No such file or directory", rel_proc.stderr)

            # Confirm the fixed absolute $PWD path writes the expected archive.
            subprocess.run(
                [
                    "sh",
                    "-c",
                    'TAG=v0.8.0; git -C repo archive --format=tar.gz --prefix="Vela-${TAG}/" '
                    'HEAD -o "$PWD/release-assets/Vela-${TAG}-src.tar.gz"',
                ],
                cwd=base,
                check=True,
                capture_output=True,
                text=True,
            )
            archive_path = out_dir / "Vela-v0.8.0-src.tar.gz"
            self.assertTrue(archive_path.is_file())
            with tarfile.open(archive_path, "r:gz") as tf:
                self.assertIn("Vela-v0.8.0/README.md", tf.getnames())

    def test_ci_and_release_run_perf_gate_sequentially(self) -> None:
        for workflow in (RELEASE_YML, RELEASE_YML.with_name("ci.yml")):
            with self.subTest(workflow=workflow.name):
                text = workflow.read_text(encoding="utf-8")
                self.assertIn(
                    "cargo test --manifest-path core/Cargo.toml --locked --workspace "
                    "-- --skip wan_150ms_1pct_perf_gate --skip eu240_2pct_perf_gate --skip mobile_5g_60ms_spikes_perf_gate",
                    text,
                )
                self.assertIn(
                    "cargo test --manifest-path core/Cargo.toml --locked -p vela-transport "
                    "--test rtc_quic_e2e_perf_gate -- --test-threads=1",
                    text,
                )

    def test_package_macos_script_syntax_and_hdiutil_retry(self) -> None:
        proc = subprocess.run(
            ["sh", "-n", str(PACKAGE_MACOS_SH)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        text = PACKAGE_MACOS_SH.read_text(encoding="utf-8")
        self.assertIn("dmg_max_attempts=4", text)
        self.assertIn("until /usr/bin/hdiutil create ", text)
        self.assertIn("sync", text)
        self.assertIn('sleep "$dmg_delay"', text)

    def test_release_yml_scopes_write_permissions_and_attests_release_assets(self) -> None:
        text = RELEASE_YML.read_text(encoding="utf-8")
        top = text.split("\njobs:", 1)[0]
        self.assertIn("contents: read", top)
        self.assertNotIn("contents: write", top)
        self.assertNotIn("id-token: write", top)
        self.assertNotIn("attestations: write", top)

        pub_start = text.index("\n  publish:\n")
        build_section = text[:pub_start]
        pub_section = text[pub_start:]
        self.assertNotIn("contents: write", build_section)
        self.assertNotIn("id-token: write", build_section)
        self.assertNotIn("attestations: write", build_section)

        pub_header = pub_section.split("\n    steps:", 1)[0]
        self.assertIn("contents: write", pub_header)
        self.assertIn("id-token: write", pub_header)
        self.assertIn("attestations: write", pub_header)
        self.assertRegex(pub_section, r"uses:\s*actions/attest-build-provenance@[0-9a-f]{40}\b")
        self.assertIn("subject-path: release-assets/*", pub_section)


if __name__ == "__main__":
    unittest.main()
