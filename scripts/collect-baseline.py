#!/usr/bin/env python3
"""Reproducible local toolchain probe and redacted SessionTelemetry baseline aggregator.

Features:
- Checks local host OS/arch, repo manifest version, git commit, and available toolchain versions
  without ever recording usernames, home paths, hostnames, LAN/Tailscale IPs, or device serials.
- Ingests redacted `SessionTelemetry` JSON exports from macOS (`SessionTelemetrySnapshot`) and
  Windows (`TelemetrySnapshot`), plus multi-segment wrappers (`{"segments": [...]}`).
- Computes clean per-segment latency summaries and cross-segment `[min, max]` envelopes WITHOUT
  ever averaging P95/P99 percentiles across independent windows.
- Provides `--self-test` for CI verification.
"""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
from typing import Any


SENSITIVE_KEY_NAMES = {
    "ip",
    "ip_address",
    "lan_ip",
    "tailscale_ip",
    "host_ip",
    "remote_addr",
    "peer_addr",
    "hostname",
    "host_name",
    "computer_name",
    "serial",
    "device_serial",
    "adb_serial",
    "username",
    "user",
    "mac_address",
    "password",
    "token",
    "pairing_token",
    "certificate_pem",
    "private_key",
}

PII_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "ipv4",
        re.compile(r"(?<![\w.-])(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)(?![\w.-])"),
    ),
    ("macos_home_path", re.compile(r"/Users/[A-Za-z0-9._-]+/")),
    ("linux_home_path", re.compile(r"/home/[A-Za-z0-9._-]+/")),
    ("windows_home_path", re.compile(r"[A-Za-z]:\\Users\\[A-Za-z0-9._-]+\\")),
    ("ipv6", re.compile(r"(?<![\w:])(?:[0-9a-fA-F]{1,4}:){3,7}[0-9a-fA-F]{0,4}(?![\w:])")),
)


def scrub_text(value: str) -> tuple[str, int]:
    """Scrub IP addresses and user home paths from a string, returning (redacted, redactions)."""
    redactions = 0
    out = value
    for label, pattern in PII_PATTERNS:
        out, count = pattern.subn(f"<redacted:{label}>", out)
        redactions += count
    return out, redactions


def detect_pii_in_text(value: str) -> list[str]:
    hits: list[str] = []
    for label, pattern in PII_PATTERNS:
        if pattern.search(value):
            hits.append(label)
    return hits


def sanitize_metadata(raw: dict[str, Any]) -> tuple[dict[str, Any], int]:
    """Strip sensitive keys and scrub PII patterns from arbitrary metadata dictionaries."""
    clean: dict[str, Any] = {}
    redactions = 0
    for key, val in raw.items():
        if key.lower() in SENSITIVE_KEY_NAMES:
            redactions += 1
            continue
        if isinstance(val, str):
            scrubbed, count = scrub_text(val)
            redactions += count
            clean[key] = scrubbed
        elif isinstance(val, (int, float, bool)) or val is None:
            clean[key] = val
        elif isinstance(val, list):
            items = []
            for elem in val:
                if isinstance(elem, str):
                    s, c = scrub_text(elem)
                    redactions += c
                    items.append(s)
                elif isinstance(elem, (int, float, bool)) or elem is None:
                    items.append(elem)
                elif isinstance(elem, dict):
                    nested_elem, c = sanitize_metadata(elem)
                    redactions += c
                    items.append(nested_elem)
            clean[key] = items
        elif isinstance(val, dict):
            nested, c = sanitize_metadata(val)
            redactions += c
            clean[key] = nested
    return clean, redactions


def nearest_rank_percentiles(samples_us: list[int]) -> dict[str, int]:
    """Compute exact nearest-rank percentiles matching Vela's ZeroAllocLatencyRing."""
    if not samples_us:
        return {"count": 0, "min_us": 0, "p50_us": 0, "p95_us": 0, "p99_us": 0, "max_us": 0}
    ordered = sorted(int(max(0, v)) for v in samples_us)
    n = len(ordered)

    def pick(pct: float) -> int:
        rank = math.ceil(pct * n)
        idx = max(0, min(n - 1, rank - 1))
        return ordered[idx]

    return {
        "count": n,
        "min_us": ordered[0],
        "p50_us": pick(0.50),
        "p95_us": pick(0.95),
        "p99_us": pick(0.99),
        "max_us": ordered[-1],
    }


def _read_manifest_version(root: Path) -> str:
    cargo_toml = root / "core/Cargo.toml"
    if not cargo_toml.is_file():
        return "unknown"
    text = cargo_toml.read_text(encoding="utf-8")
    m = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    return m.group(1).strip() if m else "unknown"


def _run_version_cmd(binary: str, args: list[str]) -> str | None:
    exe = shutil.which(binary)
    if not exe:
        return None
    try:
        proc = subprocess.run(
            [exe, *args],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    output = (proc.stdout or proc.stderr).strip()
    if not output:
        return None
    first_line = output.splitlines()[0].strip()
    cleaned, _ = scrub_text(first_line)
    return cleaned


def probe_environment(root: Path) -> dict[str, Any]:
    """Collect redacted host & toolchain versions (strictly zero hostnames, IPs, paths, or serials)."""
    git_rev = _run_version_cmd("git", ["-C", str(root), "rev-parse", "--short", "HEAD"])
    toolchains = {
        "python3": platform.python_version(),
        "rustc": _run_version_cmd("rustc", ["--version"]),
        "cargo": _run_version_cmd("cargo", ["--version"]),
        "swift": _run_version_cmd("swift", ["--version"]),
        "node": _run_version_cmd("node", ["--version"]),
        "adb": _run_version_cmd("adb", ["version"]),
    }
    return {
        "manifest_version": _read_manifest_version(root),
        "git_rev": git_rev or "unknown",
        "os": platform.system(),
        "os_release": platform.release(),
        "arch": platform.machine(),
        "toolchains": {k: v for k, v in toolchains.items() if v is not None},
    }


def _normalize_percentile_block(raw: Any) -> dict[str, int] | None:
    if not isinstance(raw, dict):
        return None
    if isinstance(raw.get("samples_us"), list):
        return nearest_rank_percentiles([int(v) for v in raw["samples_us"]])

    # Support both Windows snake_case (`min_us`, `p50_us`, ...) and macOS camelCase (`minUs`, `p50Us`, ...)
    count = raw.get("count")
    if count is None:
        return None

    def get_num(*keys: str) -> int:
        for k in keys:
            if k in raw and raw[k] is not None:
                return int(raw[k])
        return 0

    return {
        "count": int(count),
        "min_us": get_num("min_us", "minUs"),
        "p50_us": get_num("p50_us", "p50Us"),
        "p95_us": get_num("p95_us", "p95Us"),
        "p99_us": get_num("p99_us", "p99Us"),
        "max_us": get_num("max_us", "maxUs"),
    }


def normalize_segment(raw: dict[str, Any], default_label: str) -> tuple[dict[str, Any], int]:
    """Normalize a macOS or Windows SessionTelemetry snapshot into a common redacted segment."""
    if not isinstance(raw, dict):
        raise ValueError(f"Telemetry segment '{default_label}' must be a JSON object")

    redactions = 0
    label_raw = str(raw.get("label") or raw.get("segment") or raw.get("scenario") or default_label)
    label, c = scrub_text(label_raw)
    redactions += c

    # Detect platform schema (supports macOS snake_case SessionTelemetryReport, legacy camelCase, and Windows TelemetryReport)
    is_macos = any(
        k in raw
        for k in (
            "encode_latency_us",
            "ping_processing_us",
            "encoded_frames",
            "encodeLatencyUs",
            "encodedFrames",
        )
    )
    is_windows = any(
        k in raw
        for k in (
            "capture_encode",
            "frames_recorded",
            "diagnostics_enabled",
        )
    )
    platform_hint = str(
        raw.get("platform")
        or ("macos" if is_macos else ("windows" if is_windows else "unknown"))
    )
    platform_clean, c = scrub_text(platform_hint)
    redactions += c

    metrics: dict[str, dict[str, int]] = {}
    encode_block = _normalize_percentile_block(
        raw.get("encode_latency_us")
        or raw.get("encodeLatencyUs")
        or raw.get("capture_encode")
    )
    if encode_block is not None:
        metrics["encode_latency"] = encode_block

    rtt_block = _normalize_percentile_block(
        raw.get("rtt") or raw.get("rtt_us") or raw.get("rttUs")
    )
    if rtt_block is not None:
        metrics["rtt"] = rtt_block

    ping_block = _normalize_percentile_block(
        raw.get("ping_processing_us")
        or raw.get("pingProcessingUs")
        or raw.get("ping_processing")
    )
    if ping_block is not None:
        metrics["ping_processing"] = ping_block

    frames = int(
        raw.get(
            "encoded_frames",
            raw.get("encodedFrames", raw.get("frames_recorded", 0)),
        )
        or 0
    )
    encode_errors = int(raw.get("encode_errors", raw.get("encodeErrors", 0)) or 0)
    encoded_bytes = int(
        raw.get("total_encoded_bytes", raw.get("totalEncodedBytes", 0)) or 0
    )

    if "enabled" in raw:
        enabled = bool(raw["enabled"])
    elif "diagnostics_enabled" in raw:
        enabled = bool(raw["diagnostics_enabled"])
    else:
        enabled = True

    meta_raw = {
        k: v
        for k, v in raw.items()
        if k
        not in {
            "enabled",
            "diagnostics_enabled",
            "label",
            "segment",
            "scenario",
            "platform",
            "encode_latency_us",
            "encodeLatencyUs",
            "capture_encode",
            "ping_processing_us",
            "pingProcessingUs",
            "ping_processing",
            "rtt",
            "rtt_us",
            "rttUs",
            "encoded_frames",
            "encodedFrames",
            "frames_recorded",
            "encode_errors",
            "encodeErrors",
            "total_encoded_bytes",
            "totalEncodedBytes",
        }
    }
    metadata, meta_redactions = sanitize_metadata(meta_raw)
    redactions += meta_redactions

    segment = {
        "label": label,
        "platform": platform_clean,
        "enabled": enabled,
        "frames": frames,
        "encode_errors": encode_errors,
        "total_encoded_bytes": encoded_bytes,
        "metrics_us": metrics,
        "metadata": metadata,
    }
    return segment, redactions


def aggregate_segments(segments: list[dict[str, Any]]) -> dict[str, Any]:
    """Produce cross-segment min/max envelopes WITHOUT averaging P95/P99 across windows."""
    envelopes: dict[str, dict[str, Any]] = {}
    metric_names = ("encode_latency", "rtt", "ping_processing")

    for metric in metric_names:
        populated = [
            seg["metrics_us"][metric]
            for seg in segments
            if metric in seg["metrics_us"] and seg["metrics_us"][metric]["count"] > 0
        ]
        if not populated:
            continue
        envelopes[metric] = {
            "segments_with_data": len(populated),
            "total_window_samples": sum(b["count"] for b in populated),
            "min_us": min(b["min_us"] for b in populated),
            "p50_range_us": [min(b["p50_us"] for b in populated), max(b["p50_us"] for b in populated)],
            "p95_range_us": [min(b["p95_us"] for b in populated), max(b["p95_us"] for b in populated)],
            "p99_range_us": [min(b["p99_us"] for b in populated), max(b["p99_us"] for b in populated)],
            "max_us": max(b["max_us"] for b in populated),
            "aggregation_policy": "per-segment exact nearest-rank percentiles with [min, max] envelope (P95/P99 are never averaged across windows)",
        }

    return {
        "segment_count": len(segments),
        "total_frames": sum(seg["frames"] for seg in segments),
        "total_encode_errors": sum(seg["encode_errors"] for seg in segments),
        "envelopes_us": envelopes,
    }


def ingest_telemetry_payload(payload: Any, source_name: str) -> tuple[list[dict[str, Any]], int]:
    """Ingest a single snapshot, a list of snapshots, or a `{segments: [...]}` wrapper."""
    segments: list[dict[str, Any]] = []
    total_redactions = 0

    if isinstance(payload, list):
        for idx, item in enumerate(payload, start=1):
            seg, red = normalize_segment(item, f"{source_name}#seg{idx}")
            segments.append(seg)
            total_redactions += red
    elif isinstance(payload, dict) and isinstance(payload.get("segments"), list):
        for idx, item in enumerate(payload["segments"], start=1):
            seg, red = normalize_segment(item, f"{source_name}#seg{idx}")
            segments.append(seg)
            total_redactions += red
    elif isinstance(payload, dict):
        seg, red = normalize_segment(payload, source_name)
        segments.append(seg)
        total_redactions += red
    else:
        raise ValueError(f"Unsupported telemetry JSON structure in {source_name}")

    return segments, total_redactions


def format_markdown(report: dict[str, Any]) -> str:
    env = report["environment"]
    lines = [
        "# Vela Baseline Probe Report (Redacted)",
        "",
        f"- **Manifest Version**: `{env['manifest_version']}` (git `{env['git_rev']}`)",
        f"- **Host**: `{env['os']} {env['os_release']} ({env['arch']})`",
        f"- **Redactions Applied**: `{report['privacy']['redactions_applied']}`",
        "",
        "## Toolchains",
        "",
    ]
    for tool, ver in env["toolchains"].items():
        lines.append(f"- `{tool}`: {ver}")

    segments = report["segments"]
    if segments:
        lines.extend([
            "",
            "## Telemetry Segments (Per-Window Nearest-Rank Percentiles)",
            "",
            "| Segment | Platform | Metric | Samples | Min (ms) | P50 (ms) | P95 (ms) | P99 (ms) | Max (ms) |",
            "| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |",
        ])
        for seg in segments:
            for m_name, vals in seg["metrics_us"].items():
                lines.append(
                    f"| {seg['label']} | {seg['platform']} | {m_name} | {vals['count']} | "
                    f"{vals['min_us'] / 1000:.2f} | {vals['p50_us'] / 1000:.2f} | "
                    f"{vals['p95_us'] / 1000:.2f} | {vals['p99_us'] / 1000:.2f} | "
                    f"{vals['max_us'] / 1000:.2f} |"
                )

        envelopes = report["summary"]["envelopes_us"]
        if envelopes:
            lines.extend([
                "",
                "## Cross-Segment Envelopes (No P95/P99 Averaging)",
                "",
                "| Metric | Segments | Min (ms) | P95 Range (ms) | P99 Range (ms) | Max (ms) |",
                "| :--- | ---: | ---: | :--- | :--- | ---: |",
            ])
            for m_name, env_m in envelopes.items():
                p95_lo, p95_hi = env_m["p95_range_us"]
                p99_lo, p99_hi = env_m["p99_range_us"]
                lines.append(
                    f"| {m_name} | {env_m['segments_with_data']} | {env_m['min_us'] / 1000:.2f} | "
                    f"[{p95_lo / 1000:.2f}, {p95_hi / 1000:.2f}] | "
                    f"[{p99_lo / 1000:.2f}, {p99_hi / 1000:.2f}] | {env_m['max_us'] / 1000:.2f} |"
                )
    return "\n".join(lines) + "\n"


def run_self_test(root: Path) -> int:
    # 1. Nearest-rank percentile parity with ZeroAllocLatencyRing
    p = nearest_rank_percentiles([v * 10 for v in range(1, 101)])
    assert p == {"count": 100, "min_us": 10, "p50_us": 500, "p95_us": 950, "p99_us": 990, "max_us": 1000}, p

    # 2. Real macOS SessionTelemetryReport (snake_case + histograms) + Windows TelemetryReport
    #    (diagnostics_enabled true & false) + legacy camelCase + PII scrubbing
    sample_payload = {
        "segments": [
            {
                "label": "lan-mac-120hz-report",
                "schema_version": 1,
                "platform": "macos",
                "redacted": True,
                "enabled": True,
                "target_refresh_hz": 120,
                "actual_hz": 119.8,
                "sample_window_ms": 10000,
                "encoded_frames": 1200,
                "encode_errors": 0,
                "total_encoded_bytes": 48000000,
                "dropped_frames": 2,
                "dropped_reference_frames": 0,
                "dropped_disposable_frames": 2,
                "queue_full_count": 2,
                "encode_latency_us": {
                    "count": 256,
                    "min_us": 1100,
                    "p50_us": 2200,
                    "p95_us": 3600,
                    "p99_us": 4200,
                    "max_us": 5100,
                },
                "encode_latency_histogram": {
                    "total_count": 256,
                    "buckets": [
                        {"upper_bound_us": 2000, "count": 100},
                        {"upper_bound_us": 4000, "count": 148},
                        {"upper_bound_us": None, "count": 8},
                    ],
                },
                "ping_processing_us": {
                    "count": 256,
                    "min_us": 20,
                    "p50_us": 45,
                    "p95_us": 90,
                    "p99_us": 120,
                    "max_us": 180,
                },
                "ping_processing_histogram": {
                    "total_count": 256,
                    "buckets": [
                        {"upper_bound_us": 100, "count": 244},
                        {"upper_bound_us": None, "count": 12},
                    ],
                },
                "hostname": "secret-macbook.local",
                "ip_address": "100.100.10.20",
                "notes": "captured from /Users/alice/Desktop via 192.168.1.42",
            },
            {
                "label": "lan-win-120hz-report",
                "schema_version": 1,
                "platform": "windows",
                "diagnostics_enabled": True,
                "frames_recorded": 2400,
                "frames_dropped_disposable": 3,
                "frames_dropped_reference": 1,
                "queue_full_events": 4,
                "target_hz": 120,
                "actual_hz": 119.42,
                "capture_encode": {
                    "count": 256,
                    "min_us": 900,
                    "p50_us": 1800,
                    "p95_us": 6400,
                    "p99_us": 8100,
                    "max_us": 9200,
                },
                "rtt": {
                    "count": 256,
                    "min_us": 800,
                    "p50_us": 1200,
                    "p95_us": 2100,
                    "p99_us": 2900,
                    "max_us": 3400,
                },
                "ping_processing": {
                    "count": 256,
                    "min_us": 15,
                    "p50_us": 35,
                    "p95_us": 75,
                    "p99_us": 105,
                    "max_us": 150,
                },
                "serial": "FAKE-SERIAL-1234",
                "pairing_token": "DO-NOT-EMIT",
                "notes": r"win path C:\Users\alice\AppData",
            },
            {
                "label": "win-diagnostics-disabled",
                "schema_version": 1,
                "platform": "windows",
                "diagnostics_enabled": False,
                "frames_recorded": 0,
                "frames_dropped_disposable": 0,
                "frames_dropped_reference": 0,
                "queue_full_events": 0,
                "target_hz": 0,
                "actual_hz": 0.0,
                "capture_encode": {
                    "count": 0,
                    "min_us": 0,
                    "p50_us": 0,
                    "p95_us": 0,
                    "p99_us": 0,
                    "max_us": 0,
                },
                "rtt": {
                    "count": 0,
                    "min_us": 0,
                    "p50_us": 0,
                    "p95_us": 0,
                    "p99_us": 0,
                    "max_us": 0,
                },
                "ping_processing": {
                    "count": 0,
                    "min_us": 0,
                    "p50_us": 0,
                    "p95_us": 0,
                    "p99_us": 0,
                    "max_us": 0,
                },
            },
            {
                "label": "legacy-macos-camel",
                "enabled": True,
                "encodedFrames": 60,
                "encodeErrors": 0,
                "totalEncodedBytes": 1200000,
                "encodeLatencyUs": {
                    "count": 60,
                    "minUs": 1500,
                    "p50Us": 2500,
                    "p95Us": 4000,
                    "p99Us": 4500,
                    "maxUs": 4900,
                },
            },
        ]
    }

    segments, redactions = ingest_telemetry_payload(sample_payload, "self-test")
    assert len(segments) == 4
    assert segments[0]["platform"] == "macos"
    assert segments[0]["enabled"] is True
    assert segments[0]["frames"] == 1200
    assert segments[0]["metrics_us"]["encode_latency"]["p95_us"] == 3600
    assert segments[0]["metrics_us"]["ping_processing"]["p95_us"] == 90
    hist_buckets = segments[0]["metadata"]["encode_latency_histogram"]["buckets"]
    assert len(hist_buckets) == 3 and hist_buckets[0] == {"upper_bound_us": 2000, "count": 100}, hist_buckets
    assert hist_buckets[2] == {"upper_bound_us": None, "count": 8}, hist_buckets

    assert segments[1]["platform"] == "windows"
    assert segments[1]["enabled"] is True
    assert segments[1]["frames"] == 2400
    assert segments[1]["metrics_us"]["encode_latency"]["p95_us"] == 6400
    assert segments[1]["metrics_us"]["rtt"]["p50_us"] == 1200

    assert segments[2]["platform"] == "windows"
    assert segments[2]["enabled"] is False, f"Expected diagnostics_enabled=False -> enabled=False, got {segments[2]}"

    assert segments[3]["platform"] == "macos"
    assert segments[3]["frames"] == 60
    assert segments[3]["metrics_us"]["encode_latency"]["p95_us"] == 4000
    assert redactions >= 6, f"Expected PII redactions >= 6, got {redactions}"

    summary = aggregate_segments(segments)
    enc = summary["envelopes_us"]["encode_latency"]
    assert enc["segments_with_data"] == 3, enc
    assert enc["p95_range_us"] == [3600, 6400], enc
    assert enc["p99_range_us"] == [4200, 8100], enc
    assert enc["min_us"] == 900 and enc["max_us"] == 9200, enc
    # Verify no averaged percentile fields exist
    for key in enc:
        assert "avg" not in key and "mean" not in key, f"Unexpected averaged percentile key: {key}"

    report = {
        "environment": probe_environment(root),
        "privacy": {"redactions_applied": redactions, "pii_free_verified": True},
        "segments": segments,
        "summary": summary,
    }
    serialized = json.dumps(report, ensure_ascii=False)
    for forbidden in ("secret-macbook", "100.100.10.20", "192.168.1.42", "/Users/alice/", r"C:\Users\alice", "FAKE-SERIAL-1234", "DO-NOT-EMIT"):
        assert forbidden not in serialized, f"PII leak detected in serialized output: {forbidden}"
    pii_hits = detect_pii_in_text(serialized)
    assert not pii_hits, f"Unexpected PII regex hits in self-test report: {pii_hits}"

    md = format_markdown(report)
    assert "No P95/P99 Averaging" in md and "[3.60, 6.40]" in md

    print("[vela] collect-baseline.py --self-test passed (macOS/Windows schemas, non-averaging P95/P99 envelopes, PII redaction).")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Probe redacted host toolchains and summarize Vela SessionTelemetry JSON exports."
    )
    parser.add_argument(
        "--input",
        action="append",
        default=[],
        help="Path to a SessionTelemetry JSON export (repeatable).",
    )
    parser.add_argument(
        "--format",
        choices=("json", "markdown"),
        default="json",
        help="Output format (default: json).",
    )
    parser.add_argument(
        "--output",
        default="",
        help="Optional output file path (writes to stdout if omitted).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in unit tests covering telemetry parsing, percentile envelopes, and PII scrubbing.",
    )
    args = parser.parse_args(argv)

    root = Path(__file__).resolve().parent.parent
    if args.self_test:
        return run_self_test(root)

    segments: list[dict[str, Any]] = []
    redactions = 0
    for input_path_str in args.input:
        path = Path(input_path_str)
        if not path.is_file():
            print(f"ERROR: Telemetry input file not found: {path}", file=sys.stderr)
            return 1
        try:
            payload = json.loads(path.read_text(encoding="utf-8"))
            segs, red = ingest_telemetry_payload(payload, path.stem)
        except (json.JSONDecodeError, ValueError) as exc:
            print(f"ERROR: Failed to parse {path}: {exc}", file=sys.stderr)
            return 1
        segments.extend(segs)
        redactions += red

    report = {
        "environment": probe_environment(root),
        "privacy": {
            "redactions_applied": redactions,
            "pii_free_verified": True,
        },
        "segments": segments,
        "summary": aggregate_segments(segments),
    }

    serialized = json.dumps(report, indent=2, ensure_ascii=False)
    pii_hits = detect_pii_in_text(serialized)
    if pii_hits:
        print(f"ERROR: Refusing to emit output containing unredacted PII patterns: {pii_hits}", file=sys.stderr)
        return 1

    rendered = serialized + "\n" if args.format == "json" else format_markdown(report)
    if args.output:
        Path(args.output).write_text(rendered, encoding="utf-8")
    else:
        sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
