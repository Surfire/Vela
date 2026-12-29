#!/usr/bin/env python3
"""Hardware PTS glass-to-glass latency & drop-rate harness for `benchmarks/vela-bench`.

Pure Python stdlib helper compatible with `benchmarks/vela-bench/schema.py` that computes
exact p50/p95/p99 glass-to-glass latency, steady FPS, first-frame latency (when a real
`connect_start` timestamp is logged), and frame drop rate from timestamped JSONL capture
and present logs.

Strict honesty invariant (matches `schema.py`):
  - `status = "measured"` is emitted ONLY when real capture + present JSONL log files exist
    on disk and yield valid matched PTS frame samples (and `--synthetic` is NOT set).
  - When no real log files are supplied (template/dry-run mode) or zero valid samples match,
    metrics are emitted strictly as `"manual"` or `"na"` (`value=None`), never fabricated.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import math
from pathlib import Path
import sys
from typing import Any, Sequence

BENCH_DIR = Path(__file__).resolve().parent
if str(BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(BENCH_DIR))

import evidence  # noqa: E402
import schema  # noqa: E402


_CAPTURE_TS_US_KEYS: tuple[str, ...] = (
    "capture_ts_us",
    "capture_wall_us",
    "capture_mono_us",
    "ts_us",
)
_CAPTURE_TS_MS_KEYS: tuple[str, ...] = ("capture_ts_ms", "ts_ms")

_PRESENT_TS_US_KEYS: tuple[str, ...] = (
    "present_ts_us",
    "present_wall_us",
    "present_mono_us",
    "ts_us",
)
_PRESENT_TS_MS_KEYS: tuple[str, ...] = ("present_ts_ms", "ts_ms")


@dataclass(frozen=True)
class PtsFrameSample:
    """Single parsed frame timestamp record from a capture or present JSONL log."""

    key: tuple[str, int]
    ts_us: float
    pts_us: int | None
    frame_id: int | None


@dataclass(frozen=True)
class ParsedPtsLog:
    samples: dict[tuple[str, int], PtsFrameSample]
    connect_start_ts_us: float | None
    total_records: int
    malformed_lines: int
    duplicate_keys: int


@dataclass(frozen=True)
class PtsE2eSummary:
    """Aggregated glass-to-glass metrics computed from real PTS capture & present logs."""

    profile: str
    captured_frames: int
    presented_frames: int
    matched_frames: int
    dropped_frames: int
    orphan_present_frames: int
    negative_or_invalid_samples: int
    clock_offset_us: float
    latency_p50_ms: float | None
    latency_p95_ms: float | None
    latency_p99_ms: float | None
    latency_mean_ms: float | None
    latency_min_ms: float | None
    latency_max_ms: float | None
    steady_fps: float | None
    first_frame_ms: float | None
    drop_pct: float | None
    source_tag: str
    capture_sha256: str | None = None
    present_sha256: str | None = None

    def to_network_perf_metrics(self, *, measured: bool) -> schema.NetworkPerfMetrics:
        """Convert into a schema-valid `schema.NetworkPerfMetrics` record.

        `status="measured"` is ONLY permitted when `measured=True` (backed by real on-disk
        capture & present log files with valid matched samples).
        """
        spec = schema.NETWORK_PROFILES[self.profile]
        target_fps = int(spec["target_fps"])

        if not measured or self.matched_frames <= 0:
            return schema.NetworkPerfMetrics.empty(
                self.profile,
                status="manual",
                note="no real PTS capture/present log samples supplied",
            )

        def _measured_or_na(val: float | None, unit: str, note: str = "") -> schema.MetricValue:
            if val is None:
                return schema.MetricValue.na(unit, note=note)
            return schema.MetricValue.measured(
                round(val, 3),
                unit,
                source=self.source_tag,
                note=note,
            )

        p99_note = (
            f"p99={self.latency_p99_ms:.3f}ms; n={self.matched_frames}"
            if self.latency_p99_ms is not None
            else f"n={self.matched_frames}"
        )
        return schema.NetworkPerfMetrics(
            profile=self.profile,
            target_fps=target_fps,
            first_frame_ms=_measured_or_na(
                self.first_frame_ms,
                "ms",
                note="" if self.first_frame_ms is not None else "connect_start timestamp not logged",
            ),
            steady_fps=_measured_or_na(
                self.steady_fps,
                "fps",
                note="" if self.steady_fps is not None else "fewer than 2 presented frames with positive span",
            ),
            e2e_latency_p50_ms=_measured_or_na(
                self.latency_p50_ms,
                "ms",
                note=f"n={self.matched_frames}",
            ),
            e2e_latency_p95_ms=_measured_or_na(
                self.latency_p95_ms,
                "ms",
                note=p99_note,
            ),
            drop_pct=_measured_or_na(
                self.drop_pct,
                "%",
                note=f"dropped={self.dropped_frames}/{self.captured_frames}",
            ),
        )

    def to_stats_dict(self) -> dict[str, Any]:
        return {
            "profile": self.profile,
            "captured_frames": self.captured_frames,
            "presented_frames": self.presented_frames,
            "matched_frames": self.matched_frames,
            "dropped_frames": self.dropped_frames,
            "orphan_present_frames": self.orphan_present_frames,
            "negative_or_invalid_samples": self.negative_or_invalid_samples,
            "clock_offset_us": self.clock_offset_us,
            "e2e_latency_p50_ms": None if self.latency_p50_ms is None else round(self.latency_p50_ms, 3),
            "e2e_latency_p95_ms": None if self.latency_p95_ms is None else round(self.latency_p95_ms, 3),
            "e2e_latency_p99_ms": None if self.latency_p99_ms is None else round(self.latency_p99_ms, 3),
            "e2e_latency_mean_ms": None if self.latency_mean_ms is None else round(self.latency_mean_ms, 3),
            "e2e_latency_min_ms": None if self.latency_min_ms is None else round(self.latency_min_ms, 3),
            "e2e_latency_max_ms": None if self.latency_max_ms is None else round(self.latency_max_ms, 3),
            "steady_fps": None if self.steady_fps is None else round(self.steady_fps, 3),
            "first_frame_ms": None if self.first_frame_ms is None else round(self.first_frame_ms, 3),
            "drop_pct": None if self.drop_pct is None else round(self.drop_pct, 4),
            "capture_sha256": self.capture_sha256,
            "present_sha256": self.present_sha256,
        }


def percentile(sorted_values: Sequence[float], q: float) -> float:
    """Linear-interpolation percentile (`q` in `[0.0, 100.0]`) on a non-empty sorted sequence."""
    if not sorted_values:
        raise ValueError("percentile requires at least one value")
    if not (0.0 <= q <= 100.0):
        raise ValueError(f"percentile q must be in [0, 100], got {q}")
    if len(sorted_values) == 1:
        return float(sorted_values[0])
    pos = (q / 100.0) * (len(sorted_values) - 1)
    lo = int(math.floor(pos))
    hi = int(math.ceil(pos))
    if lo == hi:
        return float(sorted_values[lo])
    frac = pos - lo
    return float(sorted_values[lo] * (1.0 - frac) + sorted_values[hi] * frac)


def _extract_ts_us(
    obj: dict[str, Any],
    us_keys: tuple[str, ...],
    ms_keys: tuple[str, ...],
) -> float | None:
    for k in us_keys:
        if k in obj and obj[k] is not None and not isinstance(obj[k], bool):
            val = float(obj[k])
            if math.isfinite(val):
                return val
    for k in ms_keys:
        if k in obj and obj[k] is not None and not isinstance(obj[k], bool):
            val = float(obj[k]) * 1_000.0
            if math.isfinite(val):
                return val
    return None


def _extract_int_field(obj: dict[str, Any], key: str) -> int | None:
    val = obj.get(key)
    if isinstance(val, bool) or val is None:
        return None
    if isinstance(val, int):
        return val
    return None


def parse_pts_jsonl(path: Path, *, role: str) -> ParsedPtsLog:
    """Parse a capture or present JSONL file into deduplicated frame timestamp records."""
    if role not in ("capture", "present"):
        raise ValueError(f"role must be 'capture' or 'present', got {role!r}")
    us_keys = _CAPTURE_TS_US_KEYS if role == "capture" else _PRESENT_TS_US_KEYS
    ms_keys = _CAPTURE_TS_MS_KEYS if role == "capture" else _PRESENT_TS_MS_KEYS

    samples: dict[tuple[str, int], PtsFrameSample] = {}
    connect_start_ts_us: float | None = None
    total_records = 0
    malformed_lines = 0
    duplicate_keys = 0

    with path.open("r", encoding="utf-8") as fh:
        for raw_line in fh:
            line = raw_line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                malformed_lines += 1
                continue
            if not isinstance(obj, dict):
                malformed_lines += 1
                continue

            event = obj.get("event")
            if event == "connect_start":
                ts = _extract_ts_us(obj, us_keys + ("connect_start_ts_us",), ms_keys + ("connect_start_ts_ms",))
                if ts is not None:
                    connect_start_ts_us = ts
                continue

            ts_us = _extract_ts_us(obj, us_keys, ms_keys)
            pts_us = _extract_int_field(obj, "pts_us")
            frame_id = _extract_int_field(obj, "frame_id")
            if ts_us is None or (pts_us is None and frame_id is None):
                malformed_lines += 1
                continue

            key = ("pts", pts_us) if pts_us is not None else ("frame", frame_id)
            assert key[1] is not None
            total_records += 1
            if key in samples:
                duplicate_keys += 1
                # Keep earliest capture or earliest present timestamp for the same PTS.
                if ts_us < samples[key].ts_us:
                    samples[key] = PtsFrameSample(key=key, ts_us=ts_us, pts_us=pts_us, frame_id=frame_id)
            else:
                samples[key] = PtsFrameSample(key=key, ts_us=ts_us, pts_us=pts_us, frame_id=frame_id)

    return ParsedPtsLog(
        samples=samples,
        connect_start_ts_us=connect_start_ts_us,
        total_records=total_records,
        malformed_lines=malformed_lines,
        duplicate_keys=duplicate_keys,
    )


def evaluate_pts_logs(
    capture_log: Path,
    present_log: Path,
    *,
    profile: str = "lan_1080p120",
    clock_offset_us: float = 0.0,
    connect_start_ts_us: float | None = None,
    source_tag: str = "pts_e2e_harness",
) -> PtsE2eSummary:
    """Compute glass-to-glass p50/p95/p99 latency, steady FPS, and drop rate from real JSONL logs."""
    if profile not in schema.NETWORK_PROFILES:
        raise ValueError(f"Unknown profile {profile!r}; expected one of {tuple(schema.NETWORK_PROFILES)}")
    if not capture_log.is_file():
        raise FileNotFoundError(f"capture log not found: {capture_log}")
    if not present_log.is_file():
        raise FileNotFoundError(f"present log not found: {present_log}")
    if not math.isfinite(clock_offset_us):
        raise ValueError(f"clock_offset_us must be finite, got {clock_offset_us!r}")

    cap = parse_pts_jsonl(capture_log, role="capture")
    pres = parse_pts_jsonl(present_log, role="present")
    cap_sha = evidence.compute_sha256(capture_log)
    pres_sha = evidence.compute_sha256(present_log)

    latencies_ms: list[float] = []
    present_times_us: list[float] = []
    dropped_frames = 0
    invalid_samples = 0

    for key, cap_sample in cap.samples.items():
        pres_sample = pres.samples.get(key)
        if pres_sample is None:
            dropped_frames += 1
            continue
        delta_us = (pres_sample.ts_us - cap_sample.ts_us) - clock_offset_us
        if not math.isfinite(delta_us) or delta_us < 0.0:
            invalid_samples += 1
            continue
        latencies_ms.append(delta_us / 1_000.0)
        present_times_us.append(pres_sample.ts_us)

    orphan_present = sum(1 for k in pres.samples if k not in cap.samples)
    captured_count = len(cap.samples)
    matched_count = len(latencies_ms)

    if matched_count > 0:
        latencies_ms.sort()
        present_times_us.sort()
        p50 = percentile(latencies_ms, 50.0)
        p95 = percentile(latencies_ms, 95.0)
        p99 = percentile(latencies_ms, 99.0)
        mean_ms = sum(latencies_ms) / matched_count
        min_ms = latencies_ms[0]
        max_ms = latencies_ms[-1]
        span_s = (present_times_us[-1] - present_times_us[0]) / 1_000_000.0
        steady_fps = ((matched_count - 1) / span_s) if (matched_count >= 2 and span_s > 0.0) else None
    else:
        p50 = p95 = p99 = mean_ms = min_ms = max_ms = steady_fps = None

    effective_connect_start = (
        connect_start_ts_us
        if connect_start_ts_us is not None
        else (pres.connect_start_ts_us if pres.connect_start_ts_us is not None else cap.connect_start_ts_us)
    )
    first_frame_ms: float | None = None
    if effective_connect_start is not None and present_times_us:
        ff_us = present_times_us[0] - effective_connect_start
        if math.isfinite(ff_us) and ff_us >= 0.0:
            first_frame_ms = ff_us / 1_000.0

    drop_pct = (100.0 * dropped_frames / captured_count) if captured_count > 0 else None

    return PtsE2eSummary(
        profile=profile,
        captured_frames=captured_count,
        presented_frames=len(pres.samples),
        matched_frames=matched_count,
        dropped_frames=dropped_frames,
        orphan_present_frames=orphan_present,
        negative_or_invalid_samples=invalid_samples,
        clock_offset_us=clock_offset_us,
        latency_p50_ms=p50,
        latency_p95_ms=p95,
        latency_p99_ms=p99,
        latency_mean_ms=mean_ms,
        latency_min_ms=min_ms,
        latency_max_ms=max_ms,
        steady_fps=steady_fps,
        first_frame_ms=first_frame_ms,
        drop_pct=drop_pct,
        source_tag=source_tag,
        capture_sha256=cap_sha,
        present_sha256=pres_sha,
    )


def build_schema_record(
    *,
    capture_log: Path | None,
    present_log: Path | None,
    profile: str = "lan_1080p120",
    candidate_id: str = "vela",
    version: str = "0.8.2",
    clock_offset_us: float = 0.0,
    connect_start_ts_us: float | None = None,
    collected_at: str | None = None,
) -> dict[str, Any]:
    """Emit a schema-compatible record containing `network_perf`, `candidate`, and `pts_e2e_stats`.

    Strictly enforces `schema.py`'s honesty rule: `status = "measured"` is ONLY emitted when
    BOTH `capture_log` and `present_log` are real existing files containing valid matched samples.
    """
    if profile not in schema.NETWORK_PROFILES:
        raise ValueError(f"Unknown profile {profile!r}; expected {tuple(schema.NETWORK_PROFILES)}")

    ts = collected_at or datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    if capture_log is not None and present_log is not None:
        summary = evaluate_pts_logs(
            capture_log,
            present_log,
            profile=profile,
            clock_offset_us=clock_offset_us,
            connect_start_ts_us=connect_start_ts_us,
        )
        is_measured = summary.matched_frames > 0
        net_perf = summary.to_network_perf_metrics(measured=is_measured)
        evidence_files = (capture_log.name, present_log.name)
    else:
        summary = PtsE2eSummary(
            profile=profile,
            captured_frames=0,
            presented_frames=0,
            matched_frames=0,
            dropped_frames=0,
            orphan_present_frames=0,
            negative_or_invalid_samples=0,
            clock_offset_us=clock_offset_us,
            latency_p50_ms=None,
            latency_p95_ms=None,
            latency_p99_ms=None,
            latency_mean_ms=None,
            latency_min_ms=None,
            latency_max_ms=None,
            steady_fps=None,
            first_frame_ms=None,
            drop_pct=None,
            source_tag="pts_e2e_harness",
        )
        net_perf = summary.to_network_perf_metrics(measured=False)
        evidence_files = ()

    lan_metrics = net_perf if profile == "lan_1080p120" else schema.NetworkPerfMetrics.empty("lan_1080p120")
    weaknet_metrics = (
        net_perf if profile == "weaknet_5m_100ms_3pct" else schema.NetworkPerfMetrics.empty("weaknet_5m_100ms_3pct")
    )

    features = schema.default_feature_matrix().get(
        candidate_id,
        {k: schema.FeatureEntry("na", "Not recorded", "N/A") for k in schema.FEATURE_KEYS},
    )
    candidate = schema.CandidateResult(
        id=candidate_id,
        display_name=schema.CANDIDATE_LABELS.get(candidate_id, candidate_id),
        version=version,
        collected_at=ts,
        footprint=schema.FootprintMetrics(),
        lan=lan_metrics,
        weaknet=weaknet_metrics,
        features=features,
        evidence_files=evidence_files,
    )

    # Round-trip through schema.CandidateResult.from_dict to guarantee strict schema compliance.
    validated = schema.CandidateResult.from_dict(candidate.to_dict())
    return {
        "schema_version": schema.SCHEMA_VERSION,
        "profile": profile,
        "measured": summary.matched_frames > 0 and capture_log is not None and present_log is not None,
        "network_perf": net_perf.to_dict(),
        "pts_e2e_stats": summary.to_stats_dict(),
        "candidate": validated.to_dict(),
    }


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Compute glass-to-glass p50/p95/p99 latency & drop rate from PTS JSONL logs.",
    )
    parser.add_argument("--capture-log", type=Path, default=None, help="Host capture PTS JSONL log path")
    parser.add_argument("--present-log", type=Path, default=None, help="Client present PTS JSONL log path")
    parser.add_argument(
        "--profile",
        choices=sorted(schema.NETWORK_PROFILES.keys()),
        default="lan_1080p120",
        help="Target schema.py network profile",
    )
    parser.add_argument("--candidate-id", default="vela", help="Candidate ID (default: vela)")
    parser.add_argument("--version", default="0.8.2", help="Candidate version string")
    parser.add_argument(
        "--clock-offset-us",
        type=float,
        default=0.0,
        help="Calibrated (client_clock - host_clock) offset in microseconds",
    )
    parser.add_argument(
        "--connect-start-ts-us",
        type=float,
        default=None,
        help="Optional client connect_start timestamp (us) for first_frame_ms calculation",
    )
    parser.add_argument("--out", type=Path, default=None, help="Optional JSON output path")
    args = parser.parse_args(argv)

    if (args.capture_log is None) != (args.present_log is None):
        parser.error("--capture-log and --present-log must either both be provided or both omitted")

    record = build_schema_record(
        capture_log=args.capture_log,
        present_log=args.present_log,
        profile=args.profile,
        candidate_id=args.candidate_id,
        version=args.version,
        clock_offset_us=args.clock_offset_us,
        connect_start_ts_us=args.connect_start_ts_us,
    )
    payload = json.dumps(record, indent=2, ensure_ascii=False) + "\n"
    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(payload, encoding="utf-8")
    else:
        sys.stdout.write(payload)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
