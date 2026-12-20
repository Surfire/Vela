#!/usr/bin/env python3
"""Offline unit tests and static audits for benchmarks/vela-bench."""

from __future__ import annotations

import json
from pathlib import Path
import re
import shutil
import sys
import tempfile
import unittest

BENCH_DIR = Path(__file__).resolve().parent
if str(BENCH_DIR) not in sys.path:
    sys.path.insert(0, str(BENCH_DIR))

import compare  # noqa: E402
import evidence  # noqa: E402
import schema  # noqa: E402
import svg_render  # noqa: E402


class SchemaTests(unittest.TestCase):
    def test_metric_honesty_invariants(self) -> None:
        with self.assertRaises(ValueError):
            schema.MetricValue(value=10.0, unit="fps", status="na")
        with self.assertRaises(ValueError):
            schema.MetricValue(value=None, unit="fps", status="measured")
        with self.assertRaises(ValueError):
            schema.MetricValue(value=float("nan"), unit="ms", status="measured")
        with self.assertRaises(ValueError):
            schema.MetricValue(value=-1.0, unit="MB", status="measured")
        self.assertIsNone(schema.MetricValue.na("ms").value)
        self.assertIsNone(schema.MetricValue.manual("fps").value)

    def test_demo_run_round_trip_and_privacy_clean(self) -> None:
        demo = schema.build_synthetic_demo_run()
        self.assertTrue(demo.synthetic)
        self.assertEqual(demo.validate_privacy(), [])
        restored = schema.ShootoutRun.from_dict(json.loads(json.dumps(demo.to_dict())))
        self.assertEqual(restored.run_id, demo.run_id)
        self.assertEqual(len(restored.candidates), 5)
        self.assertEqual([c.id for c in restored.candidates], list(schema.CANDIDATE_IDS))

    def test_privacy_scanner_catches_forbidden_tokens(self) -> None:
        forbidden_repo = "Vela" + "-Pro"
        fake_mac = "/Users/" + "johndoe" + "/secret"
        fake_ip = "192." + "168." + "1." + "42"
        issues = schema.scan_text_for_privacy_issues(f"{forbidden_repo} {fake_mac} {fake_ip}")
        self.assertTrue(any("forbidden reference" in i for i in issues))
        self.assertIn("macos_home_path", issues)
        self.assertIn("ipv4_address", issues)


class EvidenceTests(unittest.TestCase):
    def test_seal_verify_tamper_missing_and_unexpected(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-bench-ev-") as tmp:
            root = Path(tmp)
            (root / "raw").mkdir()
            (root / "summary.json").write_text('{"ok": true}\n', encoding="utf-8")
            (root / "raw" / "vela.json").write_text('{"id": "vela"}\n', encoding="utf-8")

            manifest = evidence.generate_sha256sums(root)
            self.assertEqual(manifest.name, "SHA256SUMS.txt")
            rep = evidence.verify_sha256sums(root)
            self.assertTrue(rep.ok, rep)
            self.assertEqual(rep.verified_count, 2)

            # Tamper
            (root / "summary.json").write_text('{"ok": false}\n', encoding="utf-8")
            rep_tamper = evidence.verify_sha256sums(root)
            self.assertFalse(rep_tamper.ok)
            self.assertEqual(rep_tamper.mismatched, ("summary.json",))

            # Restore and add unexpected file
            (root / "summary.json").write_text('{"ok": true}\n', encoding="utf-8")
            (root / "extra.txt").write_text("stray\n", encoding="utf-8")
            rep_extra = evidence.verify_sha256sums(root)
            self.assertFalse(rep_extra.ok)
            self.assertEqual(rep_extra.unexpected, ("extra.txt",))

            # Delete file
            (root / "extra.txt").unlink()
            (root / "raw" / "vela.json").unlink()
            rep_missing = evidence.verify_sha256sums(root)
            self.assertFalse(rep_missing.ok)
            self.assertEqual(rep_missing.missing, ("raw/vela.json",))

    def test_rejects_path_traversal_in_manifest(self) -> None:
        with tempfile.TemporaryDirectory(prefix="vela-bench-trav-") as tmp:
            root = Path(tmp)
            bad_digest = "0" * 64
            (root / "SHA256SUMS.txt").write_text(f"{bad_digest}  ../escape.txt\n", encoding="utf-8")
            rep = evidence.verify_sha256sums(root)
            self.assertFalse(rep.ok)
            self.assertTrue(any("unsafe path" in e for e in rep.errors))


class CompareTests(unittest.TestCase):
    def test_delta_strictly_requires_both_measured(self) -> None:
        v = schema.MetricValue.measured(56.0, "fps")
        c_meas = schema.MetricValue.measured(40.0, "fps")
        c_ref = schema.MetricValue.reference(40.0, "fps", source="external")
        c_na = schema.MetricValue.na("fps")
        c_man = schema.MetricValue.manual("fps")

        self.assertEqual(compare.compute_delta_vs_vela(c_meas, v, lower_is_better=False), 40.0)
        self.assertIsNone(compare.compute_delta_vs_vela(c_ref, v, lower_is_better=False))
        self.assertIsNone(compare.compute_delta_vs_vela(c_na, v, lower_is_better=False))
        self.assertIsNone(compare.compute_delta_vs_vela(c_man, v, lower_is_better=False))

    def test_markdown_and_rdbench_import(self) -> None:
        demo = schema.build_synthetic_demo_run()
        md = compare.render_markdown_report(demo)
        self.assertIn("SYNTHETIC DEMO DATA", md)
        self.assertIn("manual", md)
        self.assertIn("N/A", md)

        rb_payload = {
            "rd_bench": {
                "overall": {
                    "delivered_fps": 54.75,
                    "drop_pct": 0.4,
                    "interval_p50_ms": 16.8,
                    "interval_p95_ms": 24.5,
                }
            }
        }
        updated = compare.import_rdbench_summary_into_vela(demo, rb_payload, target_slot="weaknet")
        vela = next(c for c in updated.candidates if c.id == "vela")
        self.assertEqual(vela.weaknet.steady_fps.value, 54.75)
        self.assertEqual(vela.weaknet.drop_pct.value, 0.4)
        self.assertEqual(vela.weaknet.e2e_latency_p95_ms.value, 24.5)

    def test_merge_candidate_dir(self) -> None:
        demo = schema.build_synthetic_demo_run()
        with tempfile.TemporaryDirectory(prefix="vela-bench-merge-") as tmp:
            raw_dir = Path(tmp)
            rustdesk = next(c for c in demo.candidates if c.id == "rustdesk").to_dict()
            rustdesk["version"] = "1.3.x-test"
            (raw_dir / "rustdesk.json").write_text(json.dumps(rustdesk), encoding="utf-8")
            merged = compare.merge_candidate_dir(demo, raw_dir)
            rd = next(c for c in merged.candidates if c.id == "rustdesk")
            self.assertEqual(rd.version, "1.3.x-test")


class SvgRenderTests(unittest.TestCase):
    def test_dual_theme_svg_valid_and_no_placeholders(self) -> None:
        demo = schema.build_synthetic_demo_run()
        for theme in ("dark", "light"):
            svg = svg_render.render_svg(demo, theme=theme, manifest_digest="abcdef0123456789")
            issues = svg_render.validate_svg(svg)
            self.assertEqual(issues, [], f"theme={theme} issues={issues}")
            self.assertIn("DEMO DATA", svg)
            self.assertIn("manual", svg)
            self.assertIn("N/A", svg)

    def test_xml_escaping_and_placeholder_rejection(self) -> None:
        demo = schema.build_synthetic_demo_run()
        tricky_env = schema.EnvironmentSpec(
            host_os="Win 11 <Pro> & Dev",
            host_cpu="CPU & Cores",
            host_gpu="GPU <1>",
            client_os="macOS 15+",
            client_chip="Apple Silicon",
            network_link="LAN & Shaper",
        )
        run = schema.ShootoutRun(
            schema_version=demo.schema_version,
            run_id="escape-test",
            vela_version="v0.8.0-rc.2",
            created_at=demo.created_at,
            synthetic=False,
            environment=tricky_env,
            candidates=demo.candidates,
        )
        svg = svg_render.render_svg(run, theme="dark", manifest_digest="0123456789abcdef")
        self.assertEqual(svg_render.validate_svg(svg), [])
        self.assertIn("SHA256 Verified", svg)
        self.assertIn("Win 11 &lt;Pro&gt; &amp; Dev", svg)

        # Ensure validator catches TBD
        bad_svg = svg.replace("SHA256 Verified", "TBD")
        self.assertTrue(any("TBD" in i for i in svg_render.validate_svg(bad_svg)))

    @unittest.skipUnless(shutil.which("rsvg-convert"), "rsvg-convert not installed")
    def test_export_2x_png_both_themes(self) -> None:
        demo = schema.build_synthetic_demo_run()
        with tempfile.TemporaryDirectory(prefix="vela-bench-png-") as tmp:
            out_dir = Path(tmp)
            rc = svg_render.main(["--demo", "--out-dir", str(out_dir), "--scale", "2"])
            self.assertEqual(rc, 0)
            for theme in ("dark", "light"):
                png_path = out_dir / f"vela-shootout-{theme}-2x.png"
                self.assertTrue(png_path.is_file())
                self.assertGreater(png_path.stat().st_size, 15_000)
                w, h = svg_render.read_png_dimensions(png_path)
                self.assertEqual((w, h), (svg_render.CANVAS_W * 2, svg_render.CANVAS_H * 2))


class PowerShellStaticAuditTests(unittest.TestCase):
    def test_ps1_pure_ascii_balanced_and_safe(self) -> None:
        win_dir = BENCH_DIR / "windows"
        ps_files = sorted(win_dir.glob("*.ps1"))
        self.assertEqual(
            [p.name for p in ps_files],
            ["cleanup-win-host.ps1", "common.ps1", "run-win-host-bench.ps1"],
        )
        forbidden_repo = ("Vela" + "-Pro").lower()
        for ps_path in ps_files:
            raw = ps_path.read_bytes()
            # 1. Strictly pure ASCII
            raw.decode("ascii")
            text = raw.decode("ascii")
            # 2. Zero forbidden private refs, auto-downloads, or hardcoded IPs
            self.assertNotIn(forbidden_repo, text.lower(), ps_path.name)
            self.assertIsNone(re.search(r"\b(?:Invoke-WebRequest|iwr|irm|curl|wget)\b", text), ps_path.name)
            self.assertIsNone(
                re.search(r"(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)", text),
                ps_path.name,
            )
            self.assertNotIn("--disconnect-all", text, ps_path.name)
            # 3. Balanced braces & parentheses (outside single/double quoted strings)
            brace_depth = 0
            paren_depth = 0
            in_single = False
            in_double = False
            for line in text.splitlines():
                stripped = line.lstrip()
                if stripped.startswith("#"):
                    continue
                i = 0
                while i < len(line):
                    ch = line[i]
                    if ch == "`" and in_double and i + 1 < len(line):
                        i += 2
                        continue
                    if ch == "'" and not in_double:
                        in_single = not in_single
                    elif ch == '"' and not in_single:
                        in_double = not in_double
                    elif not in_single and not in_double:
                        if ch == "#":
                            break
                        if ch == "{":
                            brace_depth += 1
                        elif ch == "}":
                            brace_depth -= 1
                        elif ch == "(":
                            paren_depth += 1
                        elif ch == ")":
                            paren_depth -= 1
                        self.assertGreaterEqual(brace_depth, 0, f"unmatched }} in {ps_path.name}")
                        self.assertGreaterEqual(paren_depth, 0, f"unmatched ) in {ps_path.name}")
                    i += 1
            self.assertEqual(brace_depth, 0, f"unclosed {{ in {ps_path.name}")
            self.assertEqual(paren_depth, 0, f"unclosed ( in {ps_path.name}")

        run_txt = (win_dir / "run-win-host-bench.ps1").read_text(encoding="ascii")
        self.assertIn("-DryRun", run_txt)
        self.assertIn("-ConfirmLiveHost", run_txt)
        self.assertIn("baseline_services.json", run_txt)
        self.assertIn("installed_temp_manifest.json", run_txt)

        clean_txt = (win_dir / "cleanup-win-host.ps1").read_text(encoding="ascii")
        self.assertIn("-DryRun", clean_txt)
        self.assertIn("-ConfirmLiveHost", clean_txt)
        self.assertIn(".vela-bench-workspace", clean_txt)
        self.assertIn("VelaHostService", clean_txt)
        self.assertIn("installed_temp_manifest.json", clean_txt)


if __name__ == "__main__":
    unittest.main()
