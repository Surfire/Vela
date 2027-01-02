#!/usr/bin/env python3
"""Unit tests for scripts/check-verified-ci.py."""

from __future__ import annotations

import importlib.util
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock


SCRIPT_PATH = Path(__file__).resolve().with_name("check-verified-ci.py")


def _load_module():
    spec = importlib.util.spec_from_file_location("check_verified_ci", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


MOD = _load_module()


class CheckVerifiedCiTests(unittest.TestCase):
    def test_parse_job_requirements_single_and_multi(self) -> None:
        reqs = MOD.parse_job_requirements(
            [
                "verify-rust=Verify Rust formatting, lints, and tests",
                "verify-macos=Build Swift packages and tests (warnings as errors)|Test Swift packages",
            ]
        )
        self.assertEqual(
            reqs,
            [
                ("verify-rust", ["Verify Rust formatting, lints, and tests"]),
                (
                    "verify-macos",
                    [
                        "Build Swift packages and tests (warnings as errors)",
                        "Test Swift packages",
                    ],
                ),
            ],
        )

        legacy = MOD.parse_job_requirements([], "verify-windows", ["Step A", "Step B"])
        self.assertEqual(legacy, [("verify-windows", ["Step A", "Step B"])])

    def test_parse_job_requirements_rejects_malformed(self) -> None:
        with self.assertRaises(ValueError):
            MOD.parse_job_requirements([])
        with self.assertRaises(ValueError):
            MOD.parse_job_requirements(["missing-equals"])
        with self.assertRaises(ValueError):
            MOD.parse_job_requirements(["job="])
        with self.assertRaises(ValueError):
            MOD.parse_job_requirements([], "job-without-steps", [])

    def test_verify_tree_passes_when_all_required_jobs_and_steps_succeeded(self) -> None:
        def fake_api(endpoint: str, _token: str):
            if endpoint.endswith("/pulls"):
                return []
            if "check_name=verify-rust" in endpoint:
                return {
                    "check_runs": [
                        {
                            "id": 101,
                            "name": "verify-rust",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            if "check_name=verify-macos" in endpoint:
                return {
                    "check_runs": [
                        {
                            "id": 202,
                            "name": "verify-macos",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            if endpoint == "repos/Surfire/Vela/actions/jobs/101":
                return {
                    "steps": [
                        {
                            "name": "Verify Rust formatting, lints, and tests",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            if endpoint == "repos/Surfire/Vela/actions/jobs/202":
                return {
                    "steps": [
                        {
                            "name": "Build Swift packages and tests (warnings as errors)",
                            "status": "completed",
                            "conclusion": "success",
                        },
                        {
                            "name": "Test Swift packages",
                            "status": "completed",
                            "conclusion": "success",
                        },
                    ]
                }
            raise AssertionError(f"Unexpected endpoint: {endpoint}")

        reqs = MOD.parse_job_requirements(
            [
                "verify-rust=Verify Rust formatting, lints, and tests",
                "verify-macos=Build Swift packages and tests (warnings as errors)|Test Swift packages",
            ]
        )
        skip, reason = MOD.verify_tree_passed_ci(
            "Surfire/Vela",
            "aaaa111122223333444455556666777788889999",
            reqs,
            "tok",
            Path("."),
            api_fn=fake_api,
            tree_fn=lambda _root, _sha: "tree1234567890abcdef",
        )
        self.assertTrue(skip, reason)
        self.assertIn("verify-rust (job 101", reason)
        self.assertIn("verify-macos (job 202", reason)

    def test_verify_tree_fails_safe_when_one_required_step_was_skipped(self) -> None:
        def fake_api(endpoint: str, _token: str):
            if endpoint.endswith("/pulls"):
                return []
            if "check_name=verify-android" in endpoint:
                return {
                    "check_runs": [
                        {
                            "id": 303,
                            "name": "verify-android",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            if endpoint == "repos/Surfire/Vela/actions/jobs/303":
                return {
                    "steps": [
                        {
                            "name": "Lint Rust vela-ffi for Android arm64-v8a",
                            "status": "completed",
                            "conclusion": "success",
                        },
                        {
                            "name": "Run Android unit tests, lint, and release assembly (full release check)",
                            "status": "completed",
                            "conclusion": "skipped",
                        },
                    ]
                }
            raise AssertionError(f"Unexpected endpoint: {endpoint}")

        reqs = MOD.parse_job_requirements(
            [
                "verify-android=Lint Rust vela-ffi for Android arm64-v8a|"
                "Run Android unit tests, lint, and release assembly (full release check)"
            ]
        )
        skip, reason = MOD.verify_tree_passed_ci(
            "Surfire/Vela",
            "bbbb111122223333444455556666777788889999",
            reqs,
            "tok",
            Path("."),
            api_fn=fake_api,
            tree_fn=lambda _root, _sha: "tree1234567890abcdef",
        )
        self.assertFalse(skip)
        self.assertIn("No verified CI job 'verify-android'", reason)

    def test_verify_tree_matches_pr_head_with_identical_tree(self) -> None:
        merge_sha = "1111111111111111111111111111111111111111"
        pr_head_sha = "2222222222222222222222222222222222222222"
        tree_sha = "9999999999999999999999999999999999999999"

        def fake_api(endpoint: str, _token: str):
            if endpoint == f"repos/Surfire/Vela/commits/{merge_sha}/pulls":
                return [
                    {
                        "merge_commit_sha": merge_sha,
                        "base": {"ref": "main"},
                        "head": {"sha": pr_head_sha},
                    }
                ]
            if endpoint == f"repos/Surfire/Vela/git/commits/{pr_head_sha}":
                return {"tree": {"sha": tree_sha}}
            if f"/commits/{merge_sha}/check-runs" in endpoint:
                return {"check_runs": []}
            if f"/commits/{pr_head_sha}/check-runs" in endpoint:
                return {
                    "check_runs": [
                        {
                            "id": 404,
                            "name": "verify-windows",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            if endpoint == "repos/Surfire/Vela/actions/jobs/404":
                return {
                    "steps": [
                        {
                            "name": "Verify Windows Host formatting, lints, tests, and build",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            raise AssertionError(f"Unexpected endpoint: {endpoint}")

        reqs = MOD.parse_job_requirements(
            ["verify-windows=Verify Windows Host formatting, lints, tests, and build"]
        )
        skip, reason = MOD.verify_tree_passed_ci(
            "Surfire/Vela",
            merge_sha,
            reqs,
            "tok",
            Path("."),
            api_fn=fake_api,
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(skip, reason)
        self.assertIn(pr_head_sha[:12], reason)

    def test_verify_tree_fails_safe_on_api_error(self) -> None:
        def boom(_endpoint: str, _token: str):
            raise RuntimeError("network timeout")

        reqs = MOD.parse_job_requirements(["verify-rust=Verify Rust formatting, lints, and tests"])
        skip, reason = MOD.verify_tree_passed_ci(
            "Surfire/Vela",
            "cccc111122223333444455556666777788889999",
            reqs,
            "tok",
            Path("."),
            api_fn=boom,
            tree_fn=lambda _root, _sha: "tree1234567890abcdef",
        )
        self.assertFalse(skip)
        self.assertIn("running full gates", reason)

    def test_force_full_checks_bypasses_api_and_writes_output(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-verified-ci-") as tmp:
            out_file = Path(tmp) / "gh_output.txt"
            with mock.patch.dict(os.environ, {"GITHUB_TOKEN": "tok"}, clear=False):
                rc = MOD.main(
                    [
                        "verify-release-ci",
                        "--repo",
                        "Surfire/Vela",
                        "--sha",
                        "deadbeef",
                        "--require-job",
                        "verify-rust=Step 1",
                        "--force-full",
                        "true",
                        "--github-output",
                        str(out_file),
                    ]
                )
            self.assertEqual(rc, 0)
            self.assertEqual(out_file.read_text(encoding="utf-8").strip(), "skip_tests=false")

    def test_local_macos_attestation_accepts_valid_owner_and_matching_tree(self) -> None:
        head_sha = "aaaa111122223333444455556666777788889999"
        tree_sha = "0123456789abcdef0123456789abcdef01234567"

        def fake_api(endpoint: str, _token: str):
            self.assertEqual(
                endpoint,
                f"repos/Surfire/Vela/commits/{head_sha}/statuses?per_page=100",
            )
            return [
                {
                    "id": 20,
                    "context": "vela/local-macos-verified",
                    "state": "success",
                    "description": f"tree={tree_sha} arch=arm64 macOS=15.4 42s",
                    "created_at": "2026-12-30T14:00:00Z",
                    "creator": {"login": "surfire", "type": "User"},
                },
                {
                    "id": 10,
                    "context": "vela/local-macos-verified",
                    "state": "failure",
                    "description": f"tree={tree_sha} arch=arm64 macOS=15.4 10s",
                    "created_at": "2026-12-30T13:00:00Z",
                    "creator": {"login": "Surfire", "type": "User"},
                },
            ]

        ok, reason = MOD.check_local_macos_attestation(
            "Surfire/Vela",
            head_sha,
            tree_sha,
            "tok",
            api_fn=fake_api,
        )
        self.assertTrue(ok, reason)
        self.assertIn(tree_sha[:12], reason)

    def test_local_macos_attestation_rejects_untrusted_or_stale_cases(self) -> None:
        head_sha = "bbbb111122223333444455556666777788889999"
        tree_sha = "fedcba9876543210fedcba9876543210fedcba98"
        other_tree = "1111111111111111111111111111111111111111"

        cases = [
            (
                "non-owner fork author",
                [
                    {
                        "context": "vela/local-macos-verified",
                        "state": "success",
                        "description": f"tree={tree_sha} arch=arm64 macOS=15.4 20s",
                        "creator": {"login": "external-fork-user", "type": "User"},
                    }
                ],
                "non-owner",
            ),
            (
                "bot creator",
                [
                    {
                        "context": "vela/local-macos-verified",
                        "state": "success",
                        "description": f"tree={tree_sha} arch=arm64 macOS=15.4 20s",
                        "creator": {"login": "Surfire", "type": "Bot"},
                    }
                ],
                "creator.type",
            ),
            (
                "newest status failed despite older success (list order)",
                [
                    {
                        "context": "vela/local-macos-verified",
                        "state": "failure",
                        "description": f"tree={tree_sha} arch=arm64 macOS=15.4 20s",
                        "creator": {"login": "Surfire", "type": "User"},
                    },
                    {
                        "context": "vela/local-macos-verified",
                        "state": "success",
                        "description": f"tree={tree_sha} arch=arm64 macOS=15.4 20s",
                        "creator": {"login": "Surfire", "type": "User"},
                    },
                ],
                "state='failure'",
            ),
            (
                "newest status pending by timestamp",
                [
                    {
                        "id": 1,
                        "context": "vela/local-macos-verified",
                        "state": "success",
                        "description": f"tree={tree_sha} arch=arm64 macOS=15.4 20s",
                        "created_at": "2026-12-30T13:00:00Z",
                        "creator": {"login": "Surfire", "type": "User"},
                    },
                    {
                        "id": 2,
                        "context": "vela/local-macos-verified",
                        "state": "pending",
                        "description": f"tree={tree_sha} arch=arm64 macOS=15.4 20s",
                        "created_at": "2026-12-30T14:00:00Z",
                        "creator": {"login": "Surfire", "type": "User"},
                    },
                ],
                "state='pending'",
            ),
            (
                "tree mismatch (stale PR base)",
                [
                    {
                        "context": "vela/local-macos-verified",
                        "state": "success",
                        "description": f"tree={other_tree} arch=arm64 macOS=15.4 20s",
                        "creator": {"login": "Surfire", "type": "User"},
                    }
                ],
                "tree mismatch",
            ),
            (
                "missing tree token",
                [
                    {
                        "context": "vela/local-macos-verified",
                        "state": "success",
                        "description": "arch=arm64 macOS=15.4 20s",
                        "creator": {"login": "Surfire", "type": "User"},
                    }
                ],
                "missing a valid 'tree=<40-hex>'",
            ),
            (
                "unexpected non-list payload",
                {"message": "not a list"},
                "Unexpected GitHub statuses payload",
            ),
        ]

        for label, payload, expected_substr in cases:
            with self.subTest(case=label):
                ok, reason = MOD.check_local_macos_attestation(
                    "Surfire/Vela",
                    head_sha,
                    tree_sha,
                    "tok",
                    api_fn=lambda _ep, _tok, p=payload: p,
                )
                self.assertFalse(ok, f"{label} unexpectedly passed: {reason}")
                self.assertIn(expected_substr, reason)

    def test_local_macos_attestation_fails_closed_on_api_error(self) -> None:
        ok, reason = MOD.check_local_macos_attestation(
            "Surfire/Vela",
            "cccc111122223333444455556666777788889999",
            "0123456789abcdef0123456789abcdef01234567",
            "tok",
            api_fn=lambda _ep, _tok: (_ for _ in ()).throw(RuntimeError("HTTP 503")),
        )
        self.assertFalse(ok)
        self.assertIn("lookup failed", reason)

    def test_verify_release_ci_accepts_owner_local_macos_attestation_only_for_verify_macos(
        self,
    ) -> None:
        merge_sha = "1111111111111111111111111111111111111111"
        pr_head_sha = "2222222222222222222222222222222222222222"
        tree_sha = "abcdef0123456789abcdef0123456789abcdef01"

        def fake_api(endpoint: str, _token: str):
            if endpoint == f"repos/Surfire/Vela/commits/{merge_sha}/pulls":
                return [
                    {
                        "merge_commit_sha": merge_sha,
                        "base": {"ref": "main"},
                        "head": {"sha": pr_head_sha},
                    }
                ]
            if endpoint == f"repos/Surfire/Vela/git/commits/{pr_head_sha}":
                return {"tree": {"sha": tree_sha}}
            if f"/commits/{merge_sha}/check-runs?check_name=verify-rust" in endpoint:
                return {
                    "check_runs": [
                        {
                            "id": 501,
                            "name": "verify-rust",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            if endpoint == "repos/Surfire/Vela/actions/jobs/501":
                return {
                    "steps": [
                        {
                            "name": "Verify Rust formatting, lints, and tests",
                            "status": "completed",
                            "conclusion": "success",
                        }
                    ]
                }
            if "check-runs?check_name=verify-macos" in endpoint:
                return {"check_runs": []}
            if endpoint == f"repos/Surfire/Vela/commits/{merge_sha}/statuses?per_page=100":
                return []
            if endpoint == f"repos/Surfire/Vela/commits/{pr_head_sha}/statuses?per_page=100":
                return [
                    {
                        "context": "vela/local-macos-verified",
                        "state": "success",
                        "description": f"tree={tree_sha} arch=arm64 macOS=15.4 55s",
                        "creator": {"login": "Surfire", "type": "User"},
                    }
                ]
            if "check-runs?check_name=verify-android" in endpoint:
                return {"check_runs": []}
            raise AssertionError(f"Unexpected endpoint: {endpoint}")

        reqs = MOD.parse_job_requirements(
            [
                "verify-rust=Verify Rust formatting, lints, and tests",
                "verify-macos=Build Swift packages and tests (warnings as errors)|Test Swift packages",
            ]
        )
        skip, reason = MOD.verify_tree_passed_ci(
            "Surfire/Vela",
            merge_sha,
            reqs,
            "tok",
            Path("."),
            api_fn=fake_api,
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertTrue(skip, reason)
        self.assertIn("local attestation vela/local-macos-verified", reason)
        self.assertIn(pr_head_sha[:12], reason)

        # Ensure local macOS attestation never satisfies non-macOS jobs such as verify-android.
        android_reqs = MOD.parse_job_requirements(["verify-android=Run Android tests"])
        skip_android, reason_android = MOD.verify_tree_passed_ci(
            "Surfire/Vela",
            merge_sha,
            android_reqs,
            "tok",
            Path("."),
            api_fn=fake_api,
            tree_fn=lambda _root, _sha: tree_sha,
        )
        self.assertFalse(skip_android)
        self.assertIn("verify-android", reason_android)

    def test_check_job_passed_step_sets_and_head_sha_guard(self) -> None:
        sha = "3333333333333333333333333333333333333333"
        tree = "4444444444444444444444444444444444444444"

        def fake_api(endpoint: str, _token: str):
            if f"/commits/{sha}/check-runs?check_name=verify-android" in endpoint:
                return {
                    "check_runs": [
                        {"id": 701, "name": "verify-android", "status": "completed", "conclusion": "success"},
                        {"id": 702, "name": "verify-android", "status": "completed", "conclusion": "success"},
                    ]
                }
            if endpoint == "repos/Surfire/Vela/actions/jobs/701":
                # Mismatched head_sha must be rejected.
                return {
                    "head_sha": "9" * 40,
                    "status": "completed",
                    "conclusion": "success",
                    "steps": [
                        {"name": "Lint Rust vela-ffi for Android arm64-v8a", "status": "completed", "conclusion": "success"},
                        {"name": "Run Android unit tests, lint, and debug assembly (PR fast path)", "status": "completed", "conclusion": "success"},
                    ],
                }
            if endpoint == "repos/Surfire/Vela/actions/jobs/702":
                return {
                    "head_sha": sha,
                    "status": "completed",
                    "conclusion": "success",
                    "steps": [
                        {"name": "Lint Rust vela-ffi for Android arm64-v8a", "status": "completed", "conclusion": "success"},
                        {"name": "Run Android unit tests, lint, and debug assembly (PR fast path)", "status": "completed", "conclusion": "success"},
                    ],
                }
            raise AssertionError(f"Unexpected endpoint: {endpoint}")

        ok, detail = MOD.check_job_passed_step_sets(
            "Surfire/Vela",
            [sha],
            tree,
            "verify-android",
            [
                ["Lint Rust vela-ffi for Android arm64-v8a", "Run Android unit tests, lint, and debug assembly (PR fast path)"],
                ["Lint Rust vela-ffi for Android arm64-v8a", "Run Android unit tests, lint, and release assembly (full release check)"],
            ],
            "tok",
            api_fn=fake_api,
        )
        self.assertTrue(ok, detail)
        self.assertIn("job 702", detail)


if __name__ == "__main__":
    unittest.main()
