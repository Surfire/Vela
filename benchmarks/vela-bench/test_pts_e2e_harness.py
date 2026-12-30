#!/usr/bin/env python3
"""Unit tests for benchmarks/vela-bench/pts_e2e_harness.py."""

from __future__ import annotations

import json
from pathlib import Path
import sys
import tempfile
import unittest

BENCH_DIR = Path(__file__).resolve().parent
if str(BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(BENCH_DIR))

import pts_e2e_harness  # noqa: E402
import schema  # noqa: E402


class PtsE2eHarnessTests(unittest.TestCase):
    def test_honesty_invariant_without_real_logs_never_emits_measured(self) -> None:
        record = pts_e2e_harness.build_schema_record(
            capture_log=None,
            present_log=None,
            profile="lan_1080p120",
        )
        self.assertFalse(record["measured"])
        net = schema.NetworkPerfMetrics.from_dict(record["network_perf"], "lan_1080p120")
        for metric in (
            net.first_frame_ms,
            net.steady_fps,
            net.e2e_latency_p50_ms,
            net.e2e_latency_p95_ms,
            net.drop_pct,
        ):
            self.assertNotEqual(metric.status, "measured")
            self.assertIsNone(metric.value)

        cand = schema.CandidateResult.from_dict(record["candidate"])
        self.assertEqual(cand.id, "vela")
        self.assertEqual(schema.scan_text_for_privacy_issues(json.dumps(record)), [])

    def test_real_logs_compute_exact_p50_p95_p99_fps_first_frame_and_drop_rate(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-pts-test-") as tmp:
            root = Path(tmp)
            cap_path = root / "capture.jsonl"
            pres_path = root / "present.jsonl"

            # 100 captured frames at 100 fps (10ms step), 5 dropped -> 95 matched.
            # Latencies for matched frames (i = 0..94): 10.0ms + i * 0.2ms -> [10.0 .. 28.8]ms.
            cap_lines: list[str] = []
            pres_lines: list[str] = [json.dumps({"event": "connect_start", "ts_us": 900_000})]
            dropped_indices = {10, 25, 50, 75, 99}
            base_us = 1_000_000
            matched_idx = 0
            for i in range(100):
                pts_us = i * 10_000
                cap_ts = base_us + pts_us
                cap_lines.append(
                    json.dumps({"frame_id": i, "pts_us": pts_us, "capture_ts_us": cap_ts})
                )
                if i not in dropped_indices:
                    lat_us = 10_000 + matched_idx * 200
                    pres_lines.append(
                        json.dumps(
                            {
                                "frame_id": i,
                                "pts_us": pts_us,
                                "present_ts_us": cap_ts + lat_us,
                            }
                        )
                    )
                    matched_idx += 1

            # Also include one orphan present record and one malformed line to verify robustness.
            pres_lines.append(json.dumps({"frame_id": 9999, "pts_us": 99_999_999, "present_ts_us": 2_500_000}))
            pres_lines.append("{malformed json")

            cap_path.write_text("\n".join(cap_lines) + "\n", encoding="utf-8")
            pres_path.write_text("\n".join(pres_lines) + "\n", encoding="utf-8")

            record = pts_e2e_harness.build_schema_record(
                capture_log=cap_path,
                present_log=pres_path,
                profile="lan_1080p120",
                collected_at="2026-12-28T00:00:00Z",
            )
            self.assertTrue(record["measured"])

            stats = record["pts_e2e_stats"]
            self.assertEqual(stats["captured_frames"], 100)
            self.assertEqual(stats["matched_frames"], 95)
            self.assertEqual(stats["dropped_frames"], 5)
            self.assertEqual(stats["orphan_present_frames"], 1)
            self.assertEqual(stats["negative_or_invalid_samples"], 0)
            self.assertAlmostEqual(stats["drop_pct"], 5.0, places=3)
            # Sorted latencies: 10.0 + 0.2 * k for k=0..94.
            # p50 -> pos 47.0 -> 19.4ms
            # p95 -> pos 0.95 * 94 = 89.3 -> 10.0 + 0.2 * 89.3 = 27.86ms
            # p99 -> pos 0.99 * 94 = 93.06 -> 10.0 + 0.2 * 93.06 = 28.612ms
            self.assertAlmostEqual(stats["e2e_latency_p50_ms"], 19.4, places=3)
            self.assertAlmostEqual(stats["e2e_latency_p95_ms"], 27.86, places=3)
            self.assertAlmostEqual(stats["e2e_latency_p99_ms"], 28.612, places=3)
            # First frame present at 1_010_000 - connect_start 900_000 = 110.0ms
            self.assertAlmostEqual(stats["first_frame_ms"], 110.0, places=3)
            self.assertIsNotNone(stats["steady_fps"])
            self.assertEqual(len(stats["capture_sha256"]), 64)
            self.assertEqual(len(stats["present_sha256"]), 64)

            # Validate full schema.ShootoutRun compatibility & privacy cleanliness.
            cand = schema.CandidateResult.from_dict(record["candidate"])
            self.assertEqual(cand.lan.e2e_latency_p50_ms.status, "measured")
            self.assertEqual(cand.lan.e2e_latency_p95_ms.status, "measured")
            self.assertEqual(cand.lan.drop_pct.status, "measured")
            self.assertEqual(cand.lan.first_frame_ms.status, "measured")
            self.assertEqual(cand.lan.steady_fps.status, "measured")
            self.assertIn("p99=28.612ms", cand.lan.e2e_latency_p95_ms.note)

            run = schema.ShootoutRun(
                schema_version=schema.SCHEMA_VERSION,
                run_id="pts-unit-test-run",
                vela_version="v0.8.2",
                created_at="2026-12-28T00:00:00Z",
                synthetic=False,
                environment=schema.EnvironmentSpec(
                    host_os="macOS 15",
                    host_cpu="Apple Silicon",
                    host_gpu="VideoToolbox",
                    client_os="Android 15",
                    client_chip="Snapdragon",
                    network_link="LAN Gigabit",
                ),
                candidates=(cand,),
            )
            self.assertEqual(run.validate_privacy(), [])

    def test_clock_offset_and_negative_samples_and_empty_match_honesty(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-pts-neg-") as tmp:
            root = Path(tmp)
            cap_path = root / "cap.jsonl"
            pres_path = root / "pres.jsonl"
            cap_path.write_text(
                json.dumps({"pts_us": 1000, "capture_ts_us": 500_000}) + "\n"
                + json.dumps({"pts_us": 2000, "capture_ts_us": 516_667}) + "\n",
                encoding="utf-8",
            )
            # Client clock is +50ms ahead; true latencies are 12ms and -5ms (invalid).
            pres_path.write_text(
                json.dumps({"pts_us": 1000, "present_ts_us": 562_000}) + "\n"
                + json.dumps({"pts_us": 2000, "present_ts_us": 561_667}) + "\n",
                encoding="utf-8",
            )

            summary = pts_e2e_harness.evaluate_pts_logs(
                cap_path,
                pres_path,
                profile="weaknet_5m_100ms_3pct",
                clock_offset_us=50_000.0,
            )
            self.assertEqual(summary.matched_frames, 1)
            self.assertEqual(summary.negative_or_invalid_samples, 1)
            self.assertAlmostEqual(summary.latency_p50_ms or 0.0, 12.0, places=3)
            self.assertIsNone(summary.steady_fps)  # < 2 matched frames -> na

            # Empty match must never emit measured.
            empty_pres = root / "empty.jsonl"
            empty_pres.write_text("", encoding="utf-8")
            rec = pts_e2e_harness.build_schema_record(
                capture_log=cap_path,
                present_log=empty_pres,
                profile="weaknet_5m_100ms_3pct",
            )
            self.assertFalse(rec["measured"])
            self.assertEqual(rec["network_perf"]["e2e_latency_p50_ms"]["status"], "manual")
            self.assertIsNone(rec["network_perf"]["e2e_latency_p50_ms"]["value"])

    def test_cli_entry_point_writes_json_file(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-pts-cli-") as tmp:
            root = Path(tmp)
            out_json = root / "out.json"
            rc = pts_e2e_harness.main(["--profile", "lan_1080p120", "--out", str(out_json)])
            self.assertEqual(rc, 0)
            data = json.loads(out_json.read_text(encoding="utf-8"))
            self.assertFalse(data["measured"])
            self.assertEqual(data["network_perf"]["e2e_latency_p50_ms"]["status"], "manual")


if __name__ == "__main__":
    unittest.main()
