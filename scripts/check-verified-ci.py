#!/usr/bin/env python3
"""Verify via GitHub API whether the exact Git tree already passed required CI jobs.

Used by `.github/workflows/release.yml` to skip duplicate fmt/clippy/test/lint work
when releasing a commit (or merge commit whose tree matches an already-verified PR head)
that has already passed the required CI jobs and steps.

Always fails safe: on any API/network error, missing token, or ambiguous state, it
emits `skip_tests=false` so release jobs run the full verification gates.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
import urllib.parse
import urllib.request


def write_outputs(path: str | None, values: dict[str, str]) -> None:
    if path:
        with open(path, "a", encoding="utf-8") as fh:
            for key, value in values.items():
                fh.write(f"{key}={value}\n")
    for key, value in values.items():
        print(f"{key}={value}")


def gh_api_json(endpoint: str, token: str) -> object:
    api_base = os.environ.get("GITHUB_API_URL", "https://api.github.com").rstrip("/")
    url = f"{api_base}/{endpoint.lstrip('/')}"
    req = urllib.request.Request(
        url,
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token}",
            "X-GitHub-Api-Version": "2022-11-28",
            "User-Agent": "vela-ci-helper",
        },
    )
    with urllib.request.urlopen(req, timeout=15) as resp:
        return json.loads(resp.read().decode("utf-8"))


def parse_job_requirements(
    require_jobs: list[str] | None,
    job: str | None = None,
    required_steps: list[str] | None = None,
) -> list[tuple[str, list[str]]]:
    """Parse job/step requirements from `--require-job` and/or `--job`/`--required-step`."""
    requirements: list[tuple[str, list[str]]] = []
    if job:
        steps = [s.strip() for s in (required_steps or []) if s.strip()]
        if not steps:
            raise ValueError("--job requires at least one non-empty --required-step")
        requirements.append((job.strip(), steps))

    for spec in require_jobs or []:
        if "=" not in spec:
            raise ValueError(f"Invalid --require-job spec {spec!r}: expected 'JOB=STEP1|STEP2'")
        job_name, raw_steps = spec.split("=", 1)
        job_name = job_name.strip()
        steps = [s.strip() for s in raw_steps.split("|") if s.strip()]
        if not job_name or not steps:
            raise ValueError(f"Invalid --require-job spec {spec!r}: empty job name or steps")
        requirements.append((job_name, steps))

    if not requirements:
        raise ValueError("At least one --require-job or --job/--required-step must be specified")
    return requirements


def job_passed_steps(
    repo: str,
    sha: str,
    job_name: str,
    required_steps: list[str],
    token: str,
    *,
    api_fn=gh_api_json,
) -> int | None:
    encoded_job = urllib.parse.quote(job_name, safe="")
    checks_data = api_fn(
        f"repos/{repo}/commits/{sha}/check-runs?check_name={encoded_job}&per_page=20",
        token,
    )
    if not isinstance(checks_data, dict):
        return None

    for run in checks_data.get("check_runs", []):
        if not isinstance(run, dict):
            continue
        if run.get("name") != job_name:
            continue
        if run.get("status") != "completed" or run.get("conclusion") != "success":
            continue
        job_id = run.get("id")
        if not isinstance(job_id, int):
            continue
        job_data = api_fn(f"repos/{repo}/actions/jobs/{job_id}", token)
        if not isinstance(job_data, dict):
            continue
        step_status = {
            step.get("name"): (step.get("status"), step.get("conclusion"))
            for step in job_data.get("steps", [])
            if isinstance(step, dict)
        }
        if all(step_status.get(req) == ("completed", "success") for req in required_steps):
            return job_id
    return None


def resolve_local_tree(repo_root: Path, sha: str) -> str:
    return subprocess.check_output(
        ["git", "rev-parse", f"{sha}^{{tree}}"],
        cwd=str(repo_root),
        text=True,
    ).strip()


def find_candidate_shas(
    repo: str,
    sha: str,
    local_tree: str,
    token: str,
    *,
    api_fn=gh_api_json,
) -> list[str]:
    candidates: list[str] = [sha]
    try:
        pulls = api_fn(f"repos/{repo}/commits/{sha}/pulls", token)
        if isinstance(pulls, list):
            for pr in pulls:
                if not isinstance(pr, dict):
                    continue
                if pr.get("merge_commit_sha") != sha:
                    continue
                base = pr.get("base") or {}
                head = pr.get("head") or {}
                head_sha = head.get("sha")
                if base.get("ref") != "main" or not head_sha:
                    continue
                head_commit = api_fn(f"repos/{repo}/git/commits/{head_sha}", token)
                head_tree = (
                    (head_commit.get("tree") or {}).get("sha")
                    if isinstance(head_commit, dict)
                    else None
                )
                if head_tree == local_tree and head_sha not in candidates:
                    candidates.append(head_sha)
    except Exception as exc:
        print(f"Warning: could not query associated PRs for {sha}: {exc}", file=sys.stderr)
    return candidates


def verify_tree_passed_ci(
    repo: str,
    sha: str,
    requirements: list[tuple[str, list[str]]],
    token: str,
    repo_root: Path,
    *,
    api_fn=gh_api_json,
    tree_fn=resolve_local_tree,
) -> tuple[bool, str]:
    try:
        local_tree = tree_fn(repo_root, sha)
    except Exception as exc:
        return False, f"Could not resolve local Git tree for {sha} ({exc}); running full gates."

    candidates = find_candidate_shas(repo, sha, local_tree, token, api_fn=api_fn)
    matched: list[str] = []

    for job_name, required_steps in requirements:
        found_for_job: tuple[int, str] | None = None
        for cand in candidates:
            try:
                job_id = job_passed_steps(
                    repo,
                    cand,
                    job_name,
                    required_steps,
                    token,
                    api_fn=api_fn,
                )
                if job_id is not None:
                    found_for_job = (job_id, cand)
                    break
            except Exception as exc:
                print(
                    f"Warning: check lookup failed for job '{job_name}' on {cand[:12]}: {exc}",
                    file=sys.stderr,
                )
        if found_for_job is None:
            return (
                False,
                f"No verified CI job '{job_name}' with required steps {required_steps} found for "
                f"tree {local_tree[:12]}; running full gates.",
            )
        job_id, cand = found_for_job
        matched.append(f"{job_name} (job {job_id}, commit {cand[:12]})")

    return (
        True,
        f"Exact Git tree {local_tree[:12]} already passed CI: {', '.join(matched)}; "
        "skipping duplicate verification gates.",
    )


def cmd_verify_release_ci(args: argparse.Namespace) -> int:
    def emit(skip: bool, reason: str) -> int:
        print(reason, file=sys.stderr)
        write_outputs(args.github_output, {"skip_tests": "true" if skip else "false"})
        return 0

    if str(args.force_full).lower() in ("1", "true", "yes"):
        return emit(False, "force_full_checks requested; running full verification gates.")

    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN") or ""
    if not token or not args.repo or not args.sha:
        return emit(False, "Missing GITHUB_TOKEN/repo/sha; running full verification gates.")

    try:
        requirements = parse_job_requirements(args.require_job, args.job, args.required_step)
    except ValueError as exc:
        return emit(False, f"{exc}; running full verification gates.")

    skip, reason = verify_tree_passed_ci(
        args.repo,
        args.sha,
        requirements,
        token,
        Path(args.repo_root).resolve(),
    )
    return emit(skip, reason)


def run_self_test() -> int:
    test_file = Path(__file__).resolve().with_name("test_check_verified_ci.py")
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


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Vela release CI verification deduplication helper."
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run the check-verified-ci unittest suite.",
    )
    sub = parser.add_subparsers(dest="command")

    p_rel = sub.add_parser("verify-release-ci")
    p_rel.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    p_rel.add_argument("--sha", default=os.environ.get("GITHUB_SHA", ""))
    p_rel.add_argument(
        "--require-job",
        action="append",
        default=[],
        help="Required CI job and pipe-separated step names: 'JOB=STEP1|STEP2'. Repeatable.",
    )
    p_rel.add_argument("--job", default="", help="Single required CI job name (with --required-step).")
    p_rel.add_argument("--required-step", action="append", default=[])
    p_rel.add_argument("--force-full", default="false")
    p_rel.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT"))
    p_rel.add_argument(
        "--repo-root",
        default=str(Path(__file__).resolve().parents[1]),
    )

    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()
    if args.command == "verify-release-ci":
        return cmd_verify_release_ci(args)

    parser.print_help(sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
