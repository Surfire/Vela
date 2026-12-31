import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "e2e-live-smoke-audit.py"
SPEC = importlib.util.spec_from_file_location("e2e_live_smoke_audit", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
AUDIT = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = AUDIT
SPEC.loader.exec_module(AUDIT)


class E2eLiveSmokeAuditTests(unittest.TestCase):
    def test_rc6_ocean_fishing_failure_fixture_fails_expected_gates(self) -> None:
        # Faithfully reproduces the v0.9.0-rc.6 regressions observed on LAN:
        # - 3s periodic unrequested IDR (~0.33/s -> 3-4 unrequested IDRs per 10s bucket)
        # - 25% of capture buckets hitting the 4ms async MFT timeout cliff (>= 3900us)
        # - 0.35% LAN packet loss during StreamPerFrame bursts
        win_lines = [
            "2026-04-06T21:20:00Z INFO [abr] mode=StreamPerFrame target=45000kbps wire=45000kbps gain=1.00x 60fps rtt=1ms cwnd=210KiB send=36000kbps lost=35/10000 cong=6 rtc(loss=0.0% acked=0k fec=0% rtx=0 pli=0 locked=false) reason=congestion_bitrate",
            "2026-04-06T21:20:10Z INFO [vela-win-capture] 59.4 fps (target=60 bitrate=45000kbps enc_avg=890us enc_max=4050us kf=3(req=0) max_kb=712 drops=disp:0/ref:0 total=600 stills=0)",
            "2026-04-06T21:20:20Z INFO [vela-win-capture] 59.5 fps (target=60 bitrate=45000kbps enc_avg=620us enc_max=1850us kf=4(req=0) max_kb=640 drops=disp:0/ref:0 total=1200 stills=0)",
            "2026-04-06T21:20:30Z INFO [vela-win-capture] 59.6 fps (target=60 bitrate=45000kbps enc_avg=590us enc_max=1720us kf=3(req=0) max_kb=590 drops=disp:0/ref:0 total=1800 stills=0)",
            "2026-04-06T21:20:40Z INFO [vela-win-capture] 59.2 fps (target=60 bitrate=45000kbps enc_avg=780us enc_max=3960us kf=3(req=0) max_kb=744 drops=disp:0/ref:0 total=2400 stills=0)",
        ]
        win = AUDIT.parse_windows_log("\n".join(win_lines))
        passed, gates = AUDIT.evaluate_audit_gates(win, None, AUDIT.AuditThresholds(profile="lan"))
        self.assertFalse(passed)
        by_name = {g.name: g for g in gates}
        self.assertEqual(by_name["lan_loss_pct"].status, "FAIL")
        self.assertEqual(by_name["enc_max_4ms_pct"].status, "FAIL")
        self.assertEqual(by_name["unrequested_idr_rate"].status, "FAIL")
        self.assertEqual(by_name["frame_drops"].status, "PASS")

    def test_rc7_clean_lan_fixture_passes_all_gates(self) -> None:
        win_lines = [
            "2026-04-06T22:00:00Z INFO [abr] mode=StreamPerFrame target=45000kbps wire=45000kbps gain=1.00x 60fps rtt=1ms cwnd=256KiB send=34000kbps lost=2/25000 cong=0 rtc(loss=0.0% acked=0k fec=0% rtx=0 pli=0 locked=false) reason=healthy",
            "2026-04-06T22:00:10Z INFO [vela-win-capture] 59.9 fps (target=60 bitrate=45000kbps enc_avg=410us enc_max=1520us kf=1(req=0) max_kb=240 drops=disp:0/ref:0 total=600 refines=2)",
            "2026-04-06T22:00:20Z INFO [vela-win-capture] 59.8 fps (target=60 bitrate=45000kbps enc_avg=405us enc_max=1480us kf=0(req=0) max_kb=168 drops=disp:0/ref:0 total=1200 refines=4)",
            "2026-04-06T22:00:30Z INFO [vela-win-capture] 59.9 fps (target=60 bitrate=45000kbps enc_avg=415us enc_max=1610us kf=0(req=0) max_kb=172 drops=disp:0/ref:0 total=1800 refines=4)",
            "2026-04-06T22:00:40Z INFO [vela-win-capture] 59.8 fps (target=60 bitrate=45000kbps enc_avg=400us enc_max=1550us kf=1(req=0) max_kb=230 drops=disp:0/ref:0 total=2400 refines=6)",
            "2026-04-06T22:00:41Z INFO [vela-win-input] mode=raw dpi_pct=100 uipi_drops=0 focus_drops=0 cum_recovered=0 last_err=0",
        ]
        mac_lines = [
            "2026-04-06 22:00:10.000 [INFO] [viewer] Stats host=win-lan rtt=1ms fps=60 bitrate=45000kbps targetHz=60",
            "2026-04-06 22:00:20.050 [INFO] [viewer] Stats host=win-lan rtt=1ms fps=60 bitrate=45000kbps targetHz=60",
            "2026-04-06 22:00:30.080 [INFO] [viewer] Stats host=win-lan rtt=1ms fps=59 bitrate=45000kbps targetHz=60",
            "2026-04-06 22:00:40.090 [INFO] [viewer] Stats host=win-lan rtt=1ms fps=60 bitrate=45000kbps targetHz=60",
        ]
        win = AUDIT.parse_windows_log("\n".join(win_lines))
        mac = AUDIT.parse_macos_log("\n".join(mac_lines))
        passed, gates = AUDIT.evaluate_audit_gates(win, mac, AUDIT.AuditThresholds(profile="lan"))
        self.assertTrue(passed, AUDIT.format_report(passed, gates, "lan"))
        for g in gates:
            self.assertEqual(g.status, "PASS", f"Expected {g.name} PASS, got {g}")

    def test_mac_stats_gap_fps_parity_and_fake_wan_1ms_rtt_fail(self) -> None:
        win_lines = [
            "2026-04-06T22:10:10Z INFO [vela-win-capture] 59.8 fps (target=60 bitrate=20000kbps enc_avg=450us enc_max=1500us kf=0(req=0) max_kb=150 drops=disp:0/ref:0 total=600 stills=0)",
        ]
        mac_lines = [
            "2026-04-06 22:10:00.000 [INFO] [viewer] Route class updated host=win-wan wan=true rtt=1ms",
            "2026-04-06 22:10:10.000 [INFO] [viewer] Stats host=win-wan rtt=38ms fps=52 bitrate=20000kbps targetHz=60",
            "2026-04-06 22:10:28.500 [INFO] [viewer] Stats host=win-wan rtt=40ms fps=53 bitrate=20000kbps targetHz=60",
        ]
        win = AUDIT.parse_windows_log("\n".join(win_lines))
        mac = AUDIT.parse_macos_log("\n".join(mac_lines))
        passed, gates = AUDIT.evaluate_audit_gates(win, mac, AUDIT.AuditThresholds(profile="wan"))
        self.assertFalse(passed)
        by_name = {g.name: g for g in gates}
        self.assertEqual(by_name["fps_parity_gap"].status, "FAIL")
        self.assertEqual(by_name["mac_stats_gap_sec"].status, "FAIL")
        self.assertEqual(by_name["fake_wan_1ms_rtt"].status, "FAIL")

    def test_focus_drops_frame_drops_and_pipeline_reopens_fail(self) -> None:
        win_lines = [
            "2026-04-06T22:20:10Z INFO [vela-win-capture] 59.8 fps (target=60 bitrate=45000kbps enc_avg=410us enc_max=1300us kf=0(req=0) max_kb=150 drops=disp:0/ref:2 total=600 stills=0)",
            "2026-04-06T22:20:12Z WARN [vela-win-capture] recycling pipeline after error (consecutive=1, reopen=#1) in 50ms: DXGI_ERROR_ACCESS_LOST",
            "2026-04-06T22:20:15Z WARN [vela-win-input] SendInput returned 0 (expected=1, win32_err=5, mode=raw, dpi_pct=100, uipi_drops=0, focus_drops=3, cum_recovered=0)",
        ]
        win = AUDIT.parse_windows_log("\n".join(win_lines))
        passed, gates = AUDIT.evaluate_audit_gates(win, None, AUDIT.AuditThresholds(profile="lan"))
        self.assertFalse(passed)
        by_name = {g.name: g for g in gates}
        self.assertEqual(by_name["frame_drops"].status, "FAIL")
        self.assertEqual(by_name["pipeline_reopens"].status, "FAIL")
        self.assertEqual(by_name["focus_drops"].status, "FAIL")

    def test_live_collectors_with_mocked_subprocesses(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            mac_log = Path(tmp) / "vela-host.log"
            mac_log.write_text(
                "2026-04-06 22:30:10.000 [INFO] [viewer] Stats host=win rtt=1ms fps=60 bitrate=45000kbps targetHz=60\n",
                encoding="utf-8",
            )

            def fake_mac_runner(cmd, _timeout):
                if cmd[0] == "pgrep":
                    return subprocess.CompletedProcess(cmd, 0, "12345\n", "")
                if cmd[0] == "lsof":
                    return subprocess.CompletedProcess(cmd, 0, "VelaHost 12345 user 12u IPv4 UDP *:47890\n", "")
                raise AssertionError(f"unexpected command: {cmd}")

            mac_probe, mac_text = AUDIT.collect_local_mac_live(mac_log, runner=fake_mac_runner)
            self.assertTrue(mac_probe.reachable)
            self.assertTrue(mac_probe.service_running)
            self.assertTrue(mac_probe.udp_port_listening)
            self.assertIn("Stats host=win", mac_text)

            def fake_win_runner(cmd, _timeout):
                self.assertEqual(cmd[0], "ssh")
                out = (
                    "SVC=Running PROC=2 UDP=1\n"
                    "---VELA-LOG-BEGIN---\n"
                    "2026-04-06T22:30:10Z INFO [vela-win-capture] 59.9 fps (target=60 bitrate=45000kbps enc_avg=400us enc_max=1200us kf=0(req=0) max_kb=150 drops=disp:0/ref:0 total=600 stills=0)\n"
                )
                return subprocess.CompletedProcess(cmd, 0, out, "")

            win_probe, win_text = AUDIT.collect_remote_windows_live(
                "mock-win-host", "/mnt/c/ProgramData/Vela/logs/vela-host.log", runner=fake_win_runner
            )
            self.assertTrue(win_probe.reachable)
            self.assertTrue(win_probe.service_running)
            self.assertTrue(win_probe.udp_port_listening)

            passed, gates = AUDIT.evaluate_audit_gates(
                AUDIT.parse_windows_log(win_text),
                AUDIT.parse_macos_log(mac_text),
                AUDIT.AuditThresholds(profile="lan"),
                live_probes=[mac_probe, win_probe],
            )
            self.assertTrue(passed, AUDIT.format_report(passed, gates, "lan"))

    def test_cli_offline_json_and_self_test(self) -> None:
        self_test = subprocess.run(
            [sys.executable, "-B", str(SCRIPT_PATH), "--self-test"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(self_test.returncode, 0, self_test.stderr)

        with tempfile.TemporaryDirectory() as tmp:
            win_log = Path(tmp) / "win.log"
            win_log.write_text(
                "2026-04-06T22:40:10Z INFO [vela-win-capture] 60.0 fps (target=60 bitrate=45000kbps enc_avg=420us enc_max=1350us kf=0(req=0) max_kb=140 drops=disp:0/ref:0 total=600 stills=0)\n",
                encoding="utf-8",
            )
            proc = subprocess.run(
                [
                    sys.executable,
                    "-B",
                    str(SCRIPT_PATH),
                    "--offline-logs",
                    "--win-log",
                    str(win_log),
                    "--json",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            payload = json.loads(proc.stdout)
            self.assertTrue(payload["passed"])


if __name__ == "__main__":
    unittest.main()
