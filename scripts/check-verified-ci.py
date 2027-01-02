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
import re
import subprocess
import sys
import unittest
import urllib.parse
import urllib.request

LOCAL_MACOS_CONTEXT = "vela/local-macos-verified"
_HEX40_RE = re.compile(r"^[0-9a-fA-F]{40}$")
_TREE_DESC_RE = re.compile(r"\btree=([0-9a-fA-F]{40})\b")
_ZERO_SHA = "0" * 40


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
        if job_data.get("status") not in (None, "completed"):
            continue
        if job_data.get("conclusion") not in (None, "success"):
            continue
        if job_data.get("head_sha") not in (None, sha):
            continue
        step_status = {
            step.get("name"): (step.get("status"), step.get("conclusion"))
            for step in job_data.get("steps", [])
            if isinstance(step, dict)
        }
        if all(step_status.get(req) == ("completed", "success") for req in required_steps):
            return job_id
    return None


def check_job_passed_step_sets(
    repo: str,
    candidate_shas: list[str],
    local_tree: str,
    job_name: str,
    required_step_sets: list[list[str]],
    token: str,
    *,
    allow_local_macos_attestation: bool = False,
    api_fn=gh_api_json,
) -> tuple[bool, str]:
    """Check whether `job_name` passed any required step-set on any candidate SHA for `local_tree`."""
    if not candidate_shas:
        return False, f"No candidate commits for tree {local_tree[:12]}."

    for cand in candidate_shas:
        for step_set in required_step_sets:
            try:
                job_id = job_passed_steps(
                    repo,
                    cand,
                    job_name,
                    step_set,
                    token,
                    api_fn=api_fn,
                )
                if job_id is not None:
                    return True, f"{job_name} (job {job_id}, commit {cand[:12]}, tree {local_tree[:12]})"
            except Exception as exc:
                print(
                    f"Warning: check lookup failed for job '{job_name}' on {cand[:12]}: {exc}",
                    file=sys.stderr,
                )

    if allow_local_macos_attestation and job_name == "verify-macos":
        for cand in candidate_shas:
            attested, attest_reason = check_local_macos_attestation(
                repo,
                cand,
                local_tree,
                token,
                api_fn=api_fn,
            )
            if attested:
                return (
                    True,
                    f"{job_name} (local attestation {LOCAL_MACOS_CONTEXT}, commit {cand[:12]}, tree {local_tree[:12]})",
                )
            print(
                f"Info: local macOS attestation not accepted on {cand[:12]}: {attest_reason}",
                file=sys.stderr,
            )

    return (
        False,
        f"No verified CI job '{job_name}' with required steps {required_step_sets} found for tree {local_tree[:12]}.",
    )


def resolve_local_tree(repo_root: Path, sha: str) -> str:
    return subprocess.check_output(
        ["git", "rev-parse", f"{sha}^{{tree}}"],
        cwd=str(repo_root),
        text=True,
    ).strip()


def check_local_macos_attestation(
    repo: str,
    head_sha: str,
    expected_tree: str,
    token: str,
    *,
    context: str = LOCAL_MACOS_CONTEXT,
    api_fn=gh_api_json,
) -> tuple[bool, str]:
    """Fail-closed check for an owner-authored local macOS verification Commit Status."""
    if not repo or "/" not in repo:
        return False, "Missing or invalid GitHub repository; running cloud macOS."
    repo_owner = repo.split("/", 1)[0].strip()
    if not repo_owner:
        return False, "Missing repository owner; running cloud macOS."
    if not head_sha or head_sha == _ZERO_SHA:
        return False, "Missing PR head SHA; running cloud macOS."
    if not expected_tree or not _HEX40_RE.match(expected_tree):
        return False, f"Invalid expected tree SHA {expected_tree!r}; running cloud macOS."
    if not token:
        return False, "Missing GITHUB_TOKEN; running cloud macOS."

    try:
        statuses = api_fn(
            f"repos/{repo}/commits/{head_sha}/statuses?per_page=100",
            token,
        )
    except Exception as exc:
        return (
            False,
            f"Local macOS attestation lookup failed on {head_sha[:12]} ({exc}); running cloud macOS.",
        )

    if not isinstance(statuses, list):
        return False, "Unexpected GitHub statuses payload; running cloud macOS."

    matching = [
        item
        for item in statuses
        if isinstance(item, dict) and item.get("context") == context
    ]
    if not matching:
        return False, f"No '{context}' commit status found on {head_sha[:12]}."

    if all(isinstance(item.get("created_at"), str) and item.get("created_at") for item in matching):
        newest = max(
            matching,
            key=lambda item: (
                item["created_at"],
                item.get("id") if isinstance(item.get("id"), int) else -1,
            ),
        )
    else:
        newest = matching[0]

    state = newest.get("state")
    if state != "success":
        return (
            False,
            f"Newest '{context}' status on {head_sha[:12]} has state={state!r} (expected 'success').",
        )

    creator = newest.get("creator")
    if not isinstance(creator, dict):
        return False, f"Newest '{context}' status on {head_sha[:12]} is missing creator metadata."

    creator_login = creator.get("login")
    creator_type = creator.get("type")
    if not isinstance(creator_login, str) or creator_login.lower() != repo_owner.lower():
        return (
            False,
            f"Rejecting '{context}' status from non-owner creator {creator_login!r} "
            f"(expected {repo_owner!r}).",
        )
    if creator_type != "User":
        return (
            False,
            f"Rejecting '{context}' status with creator.type={creator_type!r} (expected 'User').",
        )

    description = newest.get("description")
    if not isinstance(description, str):
        return False, f"Newest '{context}' status on {head_sha[:12]} has no description."

    match = _TREE_DESC_RE.search(description)
    if not match:
        return (
            False,
            f"Newest '{context}' status on {head_sha[:12]} is missing a valid 'tree=<40-hex>' token.",
        )

    attested_tree = match.group(1).lower()
    if attested_tree != expected_tree.lower():
        return (
            False,
            f"Local macOS attestation tree mismatch on {head_sha[:12]} "
            f"(attested {attested_tree[:12]} != checkout {expected_tree[:12]}).",
        )

    return (
        True,
        f"Verified owner '{context}' attestation by {creator_login} on {head_sha[:12]} "
        f"matching tree {expected_tree[:12]} ({description}).",
    )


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
        found_label: str | None = None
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
                    found_label = f"{job_name} (job {job_id}, commit {cand[:12]})"
                    break
            except Exception as exc:
                print(
                    f"Warning: check lookup failed for job '{job_name}' on {cand[:12]}: {exc}",
                    file=sys.stderr,
                )
        if found_label is None and job_name == "verify-macos":
            for cand in candidates:
                attested, attest_reason = check_local_macos_attestation(
                    repo,
                    cand,
                    local_tree,
                    token,
                    api_fn=api_fn,
                )
                if attested:
                    found_label = (
                        f"{job_name} (local attestation {LOCAL_MACOS_CONTEXT}, commit {cand[:12]})"
                    )
                    break
                print(
                    f"Info: local macOS attestation not accepted on {cand[:12]}: {attest_reason}",
                    file=sys.stderr,
                )
        if found_label is None:
            return (
                False,
                f"No verified CI job '{job_name}' with required steps {required_steps} found for "
                f"tree {local_tree[:12]}; running full gates.",
            )
        matched.append(found_label)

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
