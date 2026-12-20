#!/usr/bin/env python3
"""Fair comparator, importer, Markdown reporter, and SHA256 evidence CLI for Vela shootout runs."""

from __future__ import annotations

import argparse
from dataclasses import replace
import json
from pathlib import Path
import sys
from typing import Any

# Support both package-relative execution and standalone `python3 benchmarks/vela-bench/compare.py`.
_HERE = Path(__file__).resolve().parent
if str(_HERE) not in sys.path:
    sys.path.insert(0, str(_HERE))

import evidence  # noqa: E402
import schema  # noqa: E402


def format_metric(metric: schema.MetricValue, precision: int = 1) -> str:
    if metric.status == "na" or (metric.status == "manual" and metric.value is None):
        return "manual" if metric.status == "manual" else "N/A"
    assert metric.value is not None
    txt = f"{metric.value:.{precision}f}"
    if metric.status == "reference":
        return f"{txt} (ref)"
    if metric.status == "manual":
        return f"{txt} (manual)"
    return txt


def compute_delta_vs_vela(
    metric: schema.MetricValue,
    vela_metric: schema.MetricValue,
    *,
    lower_is_better: bool,
) -> float | None:
    """Return % difference vs Vela ONLY when both values are strictly `measured`."""
    if metric.status != "measured" or vela_metric.status != "measured":
        return None
    if metric.value is None or vela_metric.value is None or metric.value == 0.0:
        return None
    if lower_is_better:
        # Positive means Vela is smaller/faster than competitor.
        return round((metric.value - vela_metric.value) / metric.value * 100.0, 1)
    # Positive means Vela is higher/smoother than competitor.
    return round((vela_metric.value - metric.value) / metric.value * 100.0, 1)


def summarize_comparison(run: schema.ShootoutRun) -> dict[str, Any]:
    by_id = {c.id: c for c in run.candidates}
    vela = by_id.get("vela")
    rows: list[dict[str, Any]] = []
    for cand in run.candidates:
        deltas: dict[str, float | None] = {}
        if vela is not None and cand.id != "vela":
            deltas = {
                "installed_dir_mb_saving_pct": compute_delta_vs_vela(
                    cand.footprint.installed_dir_mb, vela.footprint.installed_dir_mb, lower_is_better=True
                ),
                "idle_private_ws_saving_pct": compute_delta_vs_vela(
                    cand.footprint.idle_private_ws_mib, vela.footprint.idle_private_ws_mib, lower_is_better=True
                ),
                "lan_steady_fps_gain_pct": compute_delta_vs_vela(
                    cand.lan.steady_fps, vela.lan.steady_fps, lower_is_better=False
                ),
                "weaknet_steady_fps_gain_pct": compute_delta_vs_vela(
                    cand.weaknet.steady_fps, vela.weaknet.steady_fps, lower_is_better=False
                ),
            }
        rows.append(
            {
                "id": cand.id,
                "display_name": cand.display_name,
                "version": cand.version,
                "footprint": cand.footprint.to_dict(),
                "lan": cand.lan.to_dict(),
                "weaknet": cand.weaknet.to_dict(),
                "features": {k: cand.features[k].to_dict() for k in schema.FEATURE_KEYS},
                "deltas_vs_vela": deltas,
            }
        )
    return {
        "schema_version": run.schema_version,
        "run_id": run.run_id,
        "vela_version": run.vela_version,
        "synthetic": run.synthetic,
        "environment": run.environment.to_dict(),
        "privacy_issues": run.validate_privacy(),
        "candidates": rows,
        "notes": run.notes,
    }


def render_markdown_report(run: schema.ShootoutRun) -> str:
    lines: list[str] = [
        f"# Vela {run.vela_version} Same-Machine Shootout Summary",
        "",
    ]
    if run.synthetic:
        lines.extend(
            [
                "> **WARNING — SYNTHETIC DEMO DATA**: Generated for offline layout & unit verification only. Do NOT publish.",
                "",
            ]
        )
    env = run.environment
    lines.extend(
        [
            f"- **Run ID**: `{run.run_id}`",
            f"- **Environment**: {env.host_os} ({env.host_cpu}, {env.host_gpu}) ↔ {env.client_os} ({env.client_chip})",
            f"- **Network**: {env.network_link} · Target `{env.resolution}@{env.refresh_hz}Hz`",
            "",
            "## 1. Footprint & Idle Overhead",
            "",
            "| Candidate | Version | Installer (MB) | Installed Dir (MB) | Idle Private WS (MiB) | Idle CPU 60s (%) |",
            "| :--- | :--- | ---: | ---: | ---: | ---: |",
        ]
    )
    for c in run.candidates:
        fp = c.footprint
        lines.append(
            f"| {c.display_name} | `{c.version}` | {format_metric(fp.installer_mb)} | "
            f"{format_metric(fp.installed_dir_mb)} | {format_metric(fp.idle_private_ws_mib)} | "
            f"{format_metric(fp.idle_cpu_60s_pct, precision=2)} |"
        )

    lines.extend(
        [
            "",
            "## 2. LAN 1080p/120Hz Performance",
            "",
            "| Candidate | First Frame (ms) | Steady FPS | E2E p50 (ms) | E2E p95 (ms) | Drop (%) |",
            "| :--- | ---: | ---: | ---: | ---: | ---: |",
        ]
    )
    for c in run.candidates:
        ln = c.lan
        lines.append(
            f"| {c.display_name} | {format_metric(ln.first_frame_ms)} | {format_metric(ln.steady_fps)} | "
            f"{format_metric(ln.e2e_latency_p50_ms)} | {format_metric(ln.e2e_latency_p95_ms)} | "
            f"{format_metric(ln.drop_pct, precision=2)} |"
        )

    lines.extend(
        [
            "",
            "## 3. Weak Network (5 Mbps / 100 ms RTT / 3% Loss)",
            "",
            "| Candidate | First Frame (ms) | Steady FPS | E2E p50 (ms) | E2E p95 (ms) | Drop (%) |",
            "| :--- | ---: | ---: | ---: | ---: | ---: |",
        ]
    )
    for c in run.candidates:
        wn = c.weaknet
        lines.append(
            f"| {c.display_name} | {format_metric(wn.first_frame_ms)} | {format_metric(wn.steady_fps)} | "
            f"{format_metric(wn.e2e_latency_p50_ms)} | {format_metric(wn.e2e_latency_p95_ms)} | "
            f"{format_metric(wn.drop_pct, precision=2)} |"
        )

    lines.extend(
        [
            "",
            "## 4. Capabilities & Open-Source Compliance",
            "",
            "| Capability | " + " | ".join(c.display_name for c in run.candidates) + " |",
            "| :--- | " + " | ".join(":---:" for _ in run.candidates) + " |",
        ]
    )
    for key in schema.FEATURE_KEYS:
        label = schema.FEATURE_LABELS[key]
        cells = []
        for c in run.candidates:
            fe = c.features[key]
            cells.append(fe.short_tag or fe.status)
        lines.append(f"| {label} | " + " | ".join(cells) + " |")

    lines.extend(
        [
            "",
            "> Honesty rule: `N/A` and `manual` entries represent unmeasured items; deltas are never computed against `N/A`, `manual`, or `reference` values.",
            "",
        ]
    )
    return "\n".join(lines)


def import_rdbench_summary_into_vela(
    run: schema.ShootoutRun,
    rdbench_payload: dict[str, Any],
    *,
    target_slot: str = "weaknet",
    source_label: str = "run-vela-rtc-rdbench.py",
) -> schema.ShootoutRun:
    """Populate Vela's `lan` or `weaknet` slot from an `all_runs.json` entry (`combined_summary.json`)."""
    rb = rdbench_payload.get("rd_bench") or {}
    overall = rb.get("overall") or {}
    delivered_fps = overall.get("delivered_fps")
    drop_pct = overall.get("drop_pct")
    p50_ms = overall.get("interval_p50_ms")
    p95_ms = overall.get("interval_p95_ms")

    if delivered_fps is None:
        raise ValueError("rdbench payload missing rd_bench.overall.delivered_fps")

    updated: list[schema.CandidateResult] = []
    found = False
    for cand in run.candidates:
        if cand.id != "vela":
            updated.append(cand)
            continue
        found = True
        current = cand.lan if target_slot == "lan" else cand.weaknet
        merged = replace(
            current,
            steady_fps=schema.MetricValue.measured(float(delivered_fps), "fps", source=source_label),
            drop_pct=(
                schema.MetricValue.measured(float(drop_pct), "%", source=source_label)
                if drop_pct is not None
                else current.drop_pct
            ),
            e2e_latency_p50_ms=(
                schema.MetricValue.measured(
                    float(p50_ms),
                    "ms",
                    source=source_label,
                    note="frame interval p50 from rd-bench",
                )
                if p50_ms is not None
                else current.e2e_latency_p50_ms
            ),
            e2e_latency_p95_ms=(
                schema.MetricValue.measured(
                    float(p95_ms),
                    "ms",
                    source=source_label,
                    note="frame interval p95 from rd-bench",
                )
                if p95_ms is not None
                else current.e2e_latency_p95_ms
            ),
        )
        updated.append(replace(cand, **{target_slot: merged}))
    if not found:
        raise ValueError("ShootoutRun does not contain candidate 'vela'")
    return replace(run, candidates=tuple(updated))


def merge_candidate_dir(
    base_run: schema.ShootoutRun,
    raw_dir: Path,
) -> schema.ShootoutRun:
    """Merge per-candidate JSON files produced by `run-win-host-bench.ps1` into `base_run`."""
    by_id = {c.id: c for c in base_run.candidates}
    for json_path in sorted(raw_dir.glob("*.json")):
        payload = json.loads(json_path.read_text(encoding="utf-8-sig"))
        if not isinstance(payload, dict) or "id" not in payload:
            continue
        cand = schema.CandidateResult.from_dict(payload)
        by_id[cand.id] = cand
    ordered: list[schema.CandidateResult] = []
    seen: set[str] = set()
    for cid in schema.CANDIDATE_IDS:
        if cid in by_id:
            ordered.append(by_id[cid])
            seen.add(cid)
    for cid, cand in by_id.items():
        if cid not in seen:
            ordered.append(cand)
    return replace(base_run, candidates=tuple(ordered))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Compare Vela shootout runs, merge raw host exports, and verify SHA256SUMS.txt."
    )
    parser.add_argument("--input", type=Path, help="ShootoutRun JSON input file.")
    parser.add_argument("--merge-raw-dir", type=Path, help="Optional dir of per-candidate raw JSON files.")
    parser.add_argument("--import-rdbench", type=Path, help="Optional combined_summary.json from run-vela-rtc-rdbench.py.")
    parser.add_argument("--rdbench-slot", choices=("lan", "weaknet"), default="weaknet")
    parser.add_argument("--demo", action="store_true", help="Use synthetic demo dataset (marked synthetic=true).")
    parser.add_argument("--json-out", type=Path, help="Optional normalized comparison JSON output path.")
    parser.add_argument("--markdown-out", type=Path, help="Optional Markdown summary output path.")
    parser.add_argument("--seal-evidence", type=Path, help="Generate SHA256SUMS.txt for the given directory.")
    parser.add_argument("--verify-evidence", type=Path, help="Verify SHA256SUMS.txt for the given directory.")
    parser.add_argument("--allow-privacy-issues", action="store_true", help="Warn instead of failing on privacy scan hits.")
    args = parser.parse_args(argv)

    if args.seal_evidence:
        manifest = evidence.generate_sha256sums(args.seal_evidence)
        print(f"[vela-bench] Sealed evidence manifest: {manifest}")
        return 0

    if args.verify_evidence:
        report = evidence.verify_sha256sums(args.verify_evidence)
        print(json.dumps(report.to_dict(), indent=2))
        return 0 if report.ok else 1

    if args.demo:
        run = schema.build_synthetic_demo_run()
    elif args.input:
        payload = json.loads(args.input.read_text(encoding="utf-8-sig"))
        run = schema.ShootoutRun.from_dict(payload)
    else:
        parser.error("Specify --input <run.json>, --demo, --seal-evidence <dir>, or --verify-evidence <dir>.")

    if args.merge_raw_dir:
        run = merge_candidate_dir(run, args.merge_raw_dir)
    if args.import_rdbench:
        rb_payload = json.loads(args.import_rdbench.read_text(encoding="utf-8-sig"))
        run = import_rdbench_summary_into_vela(run, rb_payload, target_slot=args.rdbench_slot)

    issues = run.validate_privacy()
    if issues and not args.allow_privacy_issues:
        print(f"[vela-bench] ERROR: privacy check failed: {issues}", file=sys.stderr)
        return 1

    summary = summarize_comparison(run)
    md = render_markdown_report(run)

    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    if args.markdown_out:
        args.markdown_out.parent.mkdir(parents=True, exist_ok=True)
        args.markdown_out.write_text(md, encoding="utf-8")
    if not args.json_out and not args.markdown_out:
        sys.stdout.write(md)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
