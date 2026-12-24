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
WORKFLOWS_DIR = REPO_ROOT / ".github" / "workflows"
RELEASE_YML = WORKFLOWS_DIR / "release.yml"
PAGES_YML = WORKFLOWS_DIR / "pages.yml"
PACKAGE_MACOS_SH = REPO_ROOT / "scripts" / "package-macos-release.sh"
ALLOWED_TOP_LEVEL_PERMISSION_LEVELS = frozenset({"read", "none"})


def _strip_yaml_comment(line: str) -> str:
    return line.split("#", 1)[0].rstrip()


def check_workflow_top_level_permissions(name: str, text: str) -> list[str]:
    """Verify a GitHub Actions workflow declares explicit read-only top-level permissions."""
    lines = text.splitlines()
    found = False
    errors: list[str] = []

    i = 0
    while i < len(lines):
        raw = lines[i]
        stripped = _strip_yaml_comment(raw)
        m = re.match(r"^permissions\s*:(.*)$", stripped)
        if not m:
            i += 1
            continue

        found = True
        inline = m.group(1).strip()
        if inline:
            if inline in ("read-all", "{}"):
                pass
            elif inline == "write-all":
                errors.append(f"{name}: top-level permissions must not use 'write-all'")
            elif inline.startswith("{") and inline.endswith("}"):
                inner = inline[1:-1].strip()
                if inner:
                    for part in inner.split(","):
                        if ":" not in part:
                            errors.append(f"{name}: malformed top-level permission entry {part.strip()!r}")
                            continue
                        scope, level = (p.strip() for p in part.split(":", 1))
                        if level not in ALLOWED_TOP_LEVEL_PERMISSION_LEVELS:
                            errors.append(
                                f"{name}: top-level permission '{scope}: {level}' is not read-only "
                                f"(allowed: {sorted(ALLOWED_TOP_LEVEL_PERMISSION_LEVELS)})"
                            )
            else:
                errors.append(f"{name}: unsupported top-level permissions value {inline!r}")
            i += 1
            continue

        entries = 0
        i += 1
        while i < len(lines):
            sub_raw = lines[i]
            sub_clean = _strip_yaml_comment(sub_raw)
            if not sub_clean.strip():
                i += 1
                continue
            if not sub_raw.startswith((" ", "\t")):
                break
            entry_m = re.match(r"^\s+([A-Za-z0-9_-]+)\s*:\s*([A-Za-z0-9_-]+)\s*$", sub_clean)
            if not entry_m:
                errors.append(f"{name}: malformed top-level permission line: {sub_raw.strip()!r}")
            else:
                entries += 1
                scope, level = entry_m.group(1), entry_m.group(2)
                if level not in ALLOWED_TOP_LEVEL_PERMISSION_LEVELS:
                    errors.append(
                        f"{name}: top-level permission '{scope}: {level}' is not read-only "
                        f"(allowed: {sorted(ALLOWED_TOP_LEVEL_PERMISSION_LEVELS)})"
                    )
            i += 1
        if entries == 0:
            errors.append(f"{name}: top-level permissions block is empty")

    if not found:
        errors.append(f"{name}: missing explicit top-level 'permissions:' block")
    return errors


def _extract_job_header(workflow_text: str, job_name: str) -> str:
    jobs_match = re.search(r"(?m)^jobs:\s*$", workflow_text)
    if not jobs_match:
        raise AssertionError("Workflow is missing top-level jobs: section")
    jobs_section = workflow_text[jobs_match.end() :]
    marker = f"\n  {job_name}:\n"
    start = jobs_section.find(marker)
    if start < 0:
        raise AssertionError(f"Job not found in workflow: {job_name!r}")
    rest = jobs_section[start + len(marker) :]
    next_job = re.search(r"(?m)^  [A-Za-z0-9_-]+:\s*$", rest)
    job_block = rest[: next_job.start()] if next_job else rest
    steps_match = re.search(r"(?m)^    steps:\s*$", job_block)
    return job_block[: steps_match.start()] if steps_match else job_block


def _extract_job_permissions(workflow_text: str, job_name: str) -> dict[str, str]:
    header = _extract_job_header(workflow_text, job_name)
    lines = header.splitlines()
    perms: dict[str, str] = {}
    i = 0
    while i < len(lines):
        clean = _strip_yaml_comment(lines[i])
        m = re.match(r"^    permissions\s*:(.*)$", clean)
        if not m:
            i += 1
            continue
        inline = m.group(1).strip()
        if inline.startswith("{") and inline.endswith("}"):
            inner = inline[1:-1].strip()
            if inner:
                for part in inner.split(","):
                    scope, level = (p.strip() for p in part.split(":", 1))
                    perms[scope] = level
            i += 1
            continue
        i += 1
        while i < len(lines):
            sub_clean = _strip_yaml_comment(lines[i])
            if not sub_clean.strip():
                i += 1
                continue
            if not lines[i].startswith("      "):
                break
            entry_m = re.match(r"^\s+([A-Za-z0-9_-]+)\s*:\s*([A-Za-z0-9_-]+)\s*$", sub_clean)
            if entry_m:
                perms[entry_m.group(1)] = entry_m.group(2)
            i += 1
    return perms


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

    def test_all_workflows_enforce_least_privilege_permissions(self) -> None:
        workflow_files = sorted(
            p for p in WORKFLOWS_DIR.iterdir() if p.is_file() and p.suffix in (".yml", ".yaml")
        )
        self.assertTrue(workflow_files, "Expected at least one workflow file under .github/workflows/")

        for wf_path in workflow_files:
            rel = f".github/workflows/{wf_path.name}"
            with self.subTest(workflow=rel):
                errs = check_workflow_top_level_permissions(rel, wf_path.read_text(encoding="utf-8"))
                self.assertEqual(errs, [], f"Least-privilege top-level permissions violation in {rel}: {errs}")

        # Release workflow: only publish holds contents: write; build jobs inherit read-only scopes.
        release_text = RELEASE_YML.read_text(encoding="utf-8")
        for build_job in ("build-macos", "build-android", "build-windows"):
            build_perms = _extract_job_permissions(release_text, build_job)
            self.assertFalse(
                any(level == "write" for level in build_perms.values()),
                f"{build_job} must not declare write permissions: {build_perms}",
            )
        publish_perms = _extract_job_permissions(release_text, "publish")
        self.assertEqual(publish_perms.get("contents"), "write")

        # Pages workflow: split read-only build job and write-scoped deploy job.
        pages_text = PAGES_YML.read_text(encoding="utf-8")
        pages_build_perms = _extract_job_permissions(pages_text, "build")
        self.assertFalse(any(level == "write" for level in pages_build_perms.values()), pages_build_perms)
        deploy_header = _extract_job_header(pages_text, "deploy")
        self.assertRegex(deploy_header, r"(?m)^    needs:\s*(\[\s*build\s*\]|build)\s*$")
        deploy_perms = _extract_job_permissions(pages_text, "deploy")
        self.assertEqual(deploy_perms.get("pages"), "write")
        self.assertEqual(deploy_perms.get("id-token"), "write")

        # Negative fixtures: omitted permissions and top-level write scopes MUST fail.
        missing_perms = "name: Bad\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps: []\n"
        self.assertTrue(
            any("missing explicit top-level 'permissions:'" in e for e in check_workflow_top_level_permissions("bad.yml", missing_perms))
        )
        top_write = "name: Bad\non: [push]\npermissions:\n  contents: write\njobs:\n  test:\n    runs-on: ubuntu-latest\n"
        self.assertTrue(
            any("not read-only" in e for e in check_workflow_top_level_permissions("bad.yml", top_write))
        )
        top_pages_write = "name: Bad\non: [push]\npermissions:\n  contents: read\n  pages: write\njobs:\n  deploy:\n    runs-on: ubuntu-latest\n"
        self.assertTrue(
            any("pages: write" in e for e in check_workflow_top_level_permissions("bad.yml", top_pages_write))
        )
        write_all = "name: Bad\non: [push]\npermissions: write-all\njobs:\n  test:\n    runs-on: ubuntu-latest\n"
        self.assertTrue(
            any("write-all" in e for e in check_workflow_top_level_permissions("bad.yml", write_all))
        )


if __name__ == "__main__":
    unittest.main()
