#!/usr/bin/env python3
"""Regression tests for release workflow packaging paths, flake guards, and macOS packaging script."""

from __future__ import annotations

import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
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
                    "cargo nextest run --manifest-path core/Cargo.toml --locked --workspace --no-fail-fast "
                    "-E 'not (test(wan_150ms_1pct_perf_gate) | test(eu240_2pct_perf_gate) | test(mobile_5g_60ms_spikes_perf_gate))'",
                    text,
                )
                self.assertIn(
                    "cargo nextest run --manifest-path core/Cargo.toml --locked --workspace "
                    "--test rtc_quic_e2e_perf_gate --test-threads=1",
                    text,
                )
                self.assertNotIn(
                    "-p vela-transport --test rtc_quic_e2e_perf_gate",
                    text,
                    f"{workflow.name} must reuse --workspace build artifacts to avoid secondary iroh/quinn recompile bloat",
                )

    def test_release_yml_shares_ci_caches_and_supports_verified_ci_skip(self) -> None:
        text = RELEASE_YML.read_text(encoding="utf-8")
        self.assertIn('shared-key: "macos-ffi"', text)
        self.assertIn('shared-key: "android-ffi"', text)
        self.assertIn('shared-key: "windows-host"', text)
        self.assertIn("gradle/actions/setup-gradle@v4", text)
        self.assertIn("path: macos/.build", text)
        self.assertIn("force_full_checks:", text)
        self.assertIn("scripts/check-verified-ci.py verify-release-ci", text)
        self.assertIn("VELA_SKIP_GRADLE_ASSEMBLE=1", text)
        for manifest in (REPO_ROOT / "core" / "Cargo.toml", REPO_ROOT / "windows" / "Cargo.toml"):
            manifest_text = manifest.read_text(encoding="utf-8")
            release_section = manifest_text.split("[profile.release]", 1)[1]
            self.assertIn('lto = "thin"', release_section)
            self.assertNotIn("codegen-units = 1\n", release_section)

    def test_android_armv7_targets_packaging_and_metadata_gates(self) -> None:
        ci_text = RELEASE_YML.with_name("ci.yml").read_text(encoding="utf-8")
        rel_text = RELEASE_YML.read_text(encoding="utf-8")

        self.assertIn("targets: aarch64-linux-android, armv7-linux-androideabi", ci_text)
        self.assertIn("if: needs.scope.outputs.android_armv7 == 'true'", ci_text)
        self.assertIn("--target armv7-linux-androideabi -- -D warnings", ci_text)
        self.assertIn("--expected-abi armeabi-v7a", ci_text)
        self.assertIn("if: needs.scope.outputs.full_release_check == 'true' && needs.scope.outputs.android_armv7 == 'true'", ci_text)

        self.assertIn("targets: aarch64-linux-android, armv7-linux-androideabi", rel_text)
        self.assertIn("include_armv7:", rel_text)
        self.assertIn('VELA_ANDROID_ABIS="arm64-v8a,armeabi-v7a"', rel_text)
        self.assertIn('VELA_ANDROID_ABIS="arm64-v8a"', rel_text)
        self.assertIn("export VELA_INCLUDE_ARMV7=1", rel_text)
        self.assertIn("export VELA_INCLUDE_ARMV7=0", rel_text)
        self.assertIn("--apk android-dist/Vela-android-armv7.apk", rel_text)
        self.assertIn("--expected-abi armeabi-v7a", rel_text)
        self.assertIn("--manifest android-dist/vela-update-android.json", rel_text)
        self.assertIn("--skip-armv7", rel_text)
        self.assertNotIn(
            "Lint Rust vela-ffi for Android armeabi-v7a|Run Android unit tests",
            rel_text,
            "release.yml must not require armeabi-v7a lint to reuse verified arm64 CI",
        )

        for script_name in ("build-rust-android.sh", "package-android-release.sh", "dev-install.sh"):
            proc = subprocess.run(
                ["bash", "-n", str(REPO_ROOT / "scripts" / script_name)],
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_release_yml_supports_optional_macos_cloud_skip_fasttrack(self) -> None:
        rel_text = RELEASE_YML.read_text(encoding="utf-8")
        self.assertIn("include_macos:", rel_text)
        self.assertIn("if: ${{ github.event_name != 'workflow_dispatch' || inputs.include_macos != false }}", rel_text)
        self.assertIn("tag: ${{ steps.android_meta.outputs.tag }}", rel_text)
        self.assertIn("version: ${{ steps.android_meta.outputs.version }}", rel_text)
        self.assertIn("build_number: ${{ steps.android_meta.outputs.build_number }}", rel_text)
        self.assertIn("is_prerelease: ${{ steps.android_meta.outputs.is_prerelease }}", rel_text)
        self.assertIn("ref: ${{ needs.build-macos.outputs.tag || needs.build-android.outputs.tag }}", rel_text)
        self.assertIn("MACOS_INCLUDED: ${{ needs.build-macos.result == 'success' }}", rel_text)
        self.assertIn('[ "$MACOS_INCLUDED" != "true" ] && RENDER_ARGS+=(--skip-macos)', rel_text)

        for script_name in ("publish-local-macos.sh", "release-orchestrate.sh"):
            script_path = REPO_ROOT / "scripts" / script_name
            self.assertTrue(script_path.is_file(), f"Missing {script_path}")
            proc = subprocess.run(
                ["bash", "-n", str(script_path)],
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)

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

    @unittest.skipUnless(sys.platform == "darwin" and platform.machine() == "arm64", "needs Apple Silicon macOS")
    def test_community_package_preserves_signed_bundle_identity(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-package-identity-test-") as tmp:
            base = Path(tmp)
            scripts = base / "scripts"
            scripts.mkdir()
            package = scripts / PACKAGE_MACOS_SH.name
            shutil.copyfile(PACKAGE_MACOS_SH, package)
            fixture = base / "Fixture.app"
            binaries = fixture / "Contents" / "MacOS"
            binaries.mkdir(parents=True)
            for name in ("VelaHost", "vela"):
                executable = binaries / name
                shutil.copyfile("/usr/bin/true", executable)
                executable.chmod(0o755)
            plist = {
                "CFBundleExecutable": "VelaHost",
                "CFBundleIdentifier": "app.vela.host",
                "CFBundlePackageType": "APPL",
                "CFBundleShortVersionString": "0.8.5-rc.2",
                "CFBundleVersion": "46",
            }
            (binaries.parent / "Info.plist").write_bytes(plistlib.dumps(plist))
            build = scripts / "build-macos-app.sh"
            build.write_text(
                '#!/bin/sh\n'
                'set -eu\n'
                'test "$VELA_CODESIGN_IDENTITY" = -\n'
                '/usr/bin/ditto "$FIXTURE_BUNDLE" "$VELA_BUILD_APP_DIR"\n'
                'if [ "${VELA_SKIP_SIGN:-0}" != 1 ]; then\n'
                '    /usr/bin/codesign --force --sign - --timestamp=none --identifier app.vela.cli "$VELA_BUILD_APP_DIR/Contents/MacOS/vela"\n'
                '    /usr/bin/codesign --force --sign - --timestamp=none --identifier "$FIXTURE_SIGN_ID" "$VELA_BUILD_APP_DIR"\n'
                'fi\n',
                encoding="utf-8",
            )
            build.chmod(0o755)
            notes = base / "notes.txt"
            notes.write_text("Temporary ad-hoc identity test\n", encoding="utf-8")

            for sign_id, skip_sign in (("app.fixture.wrong", "0"), ("app.vela.host", "1")):
                with self.subTest(sign_id=sign_id):
                    out = base / sign_id
                    env = {
                        "PATH": os.defpath,
                        "TMPDIR": tmp,
                        "VELA_ALLOW_UNSIGNED": "1",
                        "VELA_SKIP_SIGN": skip_sign,
                        "FIXTURE_BUNDLE": str(fixture),
                        "FIXTURE_SIGN_ID": sign_id,
                    }
                    result = subprocess.run(
                        ["/bin/sh", str(package), str(out), str(notes)],
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=60,
                    )
                    if sign_id != "app.vela.host":
                        self.assertNotEqual(result.returncode, 0, result.stdout)
                        self.assertIn("test-requirement", result.stderr)
                        self.assertEqual(list(out.iterdir()), [])
                        continue

                    self.assertEqual(result.returncode, 0, result.stderr)
                    restored = base / "restored"
                    subprocess.run(
                        ["/usr/bin/ditto", "-x", "-k", str(out / "Vela-macos-arm64.zip"), str(restored)],
                        check=True,
                        timeout=15,
                    )
                    subprocess.run(
                        [
                            "/usr/bin/codesign", "--verify", "--deep", "--strict", "--all-architectures",
                            '-R=identifier "app.vela.host"', str(restored / "VelaHost.app"),
                        ],
                        check=True,
                        timeout=15,
                    )


if __name__ == "__main__":
    unittest.main()
