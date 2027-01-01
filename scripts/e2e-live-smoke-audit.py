#!/usr/bin/env python3
"""Pre-release real-device black-box smoke and telemetry audit gate for Vela.

Zero-dependency Python 3 CLI that verifies real streaming cadence, encoder health,
input integrity, and transport invariants across macOS Viewer/Host and Windows Host.

Modes:
  1. --offline-logs: Parse saved Windows and/or macOS rolling logs and evaluate
     hard PASS/FAIL gates (CI-safe, deterministic, no network).
  2. --live: Strictly read-only health probe of local macOS VelaHost + optional
     remote Windows Host over SSH (--win-ssh or VELA_SMOKE_WIN_SSH), collecting
     process/service/UDP-47890 health and rolling log slices before evaluating
     the exact same PASS/FAIL gates.
  3. --self-test: Run a fast built-in synthetic sanity check (verifies a broken
     rc.6 profile fails and a clean rc.7 profile passes).

Zero PII, usernames, host aliases, or IP addresses are hardcoded or printed.
"""

from __future__ import annotations

import argparse
import base64
import dataclasses
import datetime as dt
import json
import os
import re
import shlex
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Callable, Sequence

# --- Hard Pre-Release Gate Thresholds (v0.9.0-rc.7+) ---
DEFAULT_LAN_MAX_LOSS_PCT = 0.10
DEFAULT_MAX_ENC_4MS_PCT = 5.0
DEFAULT_ENC_4MS_US = 3900
DEFAULT_MAX_UNREQUESTED_IDR_PER_SEC = 0.05  # <= 1 unrequested IDR per 20s (30s GOP compliance)
DEFAULT_MAX_FPS_PARITY_GAP = 2.5
DEFAULT_MAX_MAC_STATS_GAP_SEC = 13.0
DEFAULT_SESSION_BREAK_GAP_SEC = 120.0
DEFAULT_CAPTURE_BUCKET_SEC = 10.0

# Windows tracing timestamp prefix: e.g. 2026-04-06T21:00:00.123456Z
WIN_TS_RE = re.compile(
    r"^(?P<ts>\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)"
)
# macOS VelaDiagnosticLog timestamp prefix: e.g. 2026-04-06 21:00:00.123 or 2026-04-06T21:00:00.123Z
MAC_TS_RE = re.compile(
    r"^\[?(?P<ts>\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)\]?"
)

# [vela-win-capture] 59.8 fps (target=60 bitrate=45000kbps enc_avg=412us enc_max=1820us kf=1(req=0) max_kb=180 drops=disp:0/ref:0 total=1200 refines=2)
# Accepts both legacy `stills=N` (<= rc.6) and single-stream `refines=N` (rc.7+).
WIN_CAPTURE_RE = re.compile(
    r"\[vela-win-capture\]\s+"
    r"(?P<fps>\d+(?:\.\d+)?)\s+fps\s+\("
    r"target=(?P<target>\d+)\s+"
    r"bitrate=(?P<bitrate>\d+)kbps\s+"
    r"enc_avg=(?P<enc_avg>\d+)us\s+"
    r"enc_max=(?P<enc_max>\d+)us\s+"
    r"kf=(?P<kf>\d+)\(req=(?P<req>\d+)\)\s+"
    r"max_kb=(?P<max_kb>\d+)\s+"
    r"drops=disp:(?P<drops_disp>\d+)/ref:(?P<drops_ref>\d+)\s+"
    r"total=(?P<total>\d+)\s+"
    r"(?:stills|refines)=(?P<stills>\d+)\)"
)

# [abr] mode=StreamPerFrame target=45000kbps ... rtt=1ms cwnd=210KiB send=38000kbps lost=0/4200 cong=0 ...
WIN_ABR_RE = re.compile(
    r"\[abr\]\s+mode=(?P<mode>\S+)\s+"
    r"target=(?P<target>\d+)kbps.*?"
    r"rtt=(?P<rtt>\d+)ms\s+"
    r"cwnd=(?P<cwnd>\d+)KiB\s+"
    r"send=(?P<send>\d+)kbps\s+"
    r"lost=(?P<lost>\d+)/(?P<sent>\d+)\s+"
    r"cong=(?P<cong>\d+)"
)

# [vela-win-input] ... focus_drops=0 ...
WIN_INPUT_RE = re.compile(r"\[vela-win-input\].*?focus_drops=(?P<focus_drops>\d+)")

# [vela-win-capture] recycling pipeline after error ...
WIN_REOPEN_RE = re.compile(r"\[vela-win-capture\]\s+recycling pipeline after error")

# [viewer] Stats host=... rtt=1ms fps=60 bitrate=45000kbps targetHz=60
MAC_VIEWER_STATS_RE = re.compile(
    r"\[viewer\]\s+Stats\s+.*?rtt=(?P<rtt>\d+)ms\s+fps=(?P<fps>\d+(?:\.\d+)?)\s+"
    r"bitrate=(?P<bitrate>\d+)kbps(?:\s+targetHz=(?P<target_hz>\d+))?"
)

# [viewer] Route class updated host=... wan=true rtt=1ms
MAC_ROUTE_CLASS_RE = re.compile(
    r"\[viewer\]\s+Route class updated\s+.*?wan=(?P<wan>true|false)\s+rtt=(?P<rtt>\d+)ms"
)

# [capture] Encoder recovery triggered ...
MAC_ENCODER_RECOVERY_RE = re.compile(r"\[capture\]\s+Encoder recovery triggered")

# Session disconnect markers on macOS Viewer (ignored when checking consecutive stats gaps)
MAC_DISCONNECT_RE = re.compile(
    r"\[viewer\]\s+(?:Disconnected|Session ended|Closing viewer|Stopping viewer)",
    re.IGNORECASE,
)


@dataclasses.dataclass(frozen=True)
class WinCaptureSample:
    ts: float | None
    fps: float
    target_fps: int
    bitrate_kbps: int
    enc_avg_us: int
    enc_max_us: int
    kf: int
    kf_req: int
    max_kb: int
    drops_disp: int
    drops_ref: int
    total_frames: int
    stills: int


@dataclasses.dataclass(frozen=True)
class WinAbrSample:
    ts: float | None
    mode: str
    target_kbps: int
    rtt_ms: int
    cwnd_kib: int
    send_kbps: int
    lost: int
    sent: int
    cong: int


@dataclasses.dataclass(frozen=True)
class WinInputSample:
    ts: float | None
    focus_drops: int


@dataclasses.dataclass(frozen=True)
class MacViewerStatSample:
    ts: float | None
    rtt_ms: int
    fps: float
    bitrate_kbps: int
    target_hz: int


@dataclasses.dataclass(frozen=True)
class MacRouteSample:
    ts: float | None
    is_wan: bool
    rtt_ms: int


@dataclasses.dataclass
class ParsedWindowsLog:
    capture_samples: list[WinCaptureSample] = dataclasses.field(default_factory=list)
    abr_samples: list[WinAbrSample] = dataclasses.field(default_factory=list)
    input_samples: list[WinInputSample] = dataclasses.field(default_factory=list)
    pipeline_reopens: int = 0
    latest_ts: float | None = None


@dataclasses.dataclass
class ParsedMacLog:
    viewer_stats: list[MacViewerStatSample] = dataclasses.field(default_factory=list)
    route_updates: list[MacRouteSample] = dataclasses.field(default_factory=list)
    disconnect_timestamps: list[float] = dataclasses.field(default_factory=list)
    encoder_recoveries: int = 0
    latest_ts: float | None = None


@dataclasses.dataclass(frozen=True)
class GateResult:
    name: str
    status: str  # "PASS", "FAIL", "SKIP"
    observed: str
    threshold: str
    detail: str = ""


@dataclasses.dataclass(frozen=True)
class LiveHostProbe:
    platform: str
    reachable: bool
    service_running: bool
    udp_port_listening: bool
    detail: str


@dataclasses.dataclass(frozen=True)
class AuditThresholds:
    profile: str = "lan"
    lan_max_loss_pct: float = DEFAULT_LAN_MAX_LOSS_PCT
    max_enc_4ms_pct: float = DEFAULT_MAX_ENC_4MS_PCT
    enc_4ms_us: int = DEFAULT_ENC_4MS_US
    max_unrequested_idr_per_sec: float = DEFAULT_MAX_UNREQUESTED_IDR_PER_SEC
    max_fps_parity_gap: float = DEFAULT_MAX_FPS_PARITY_GAP
    max_mac_stats_gap_sec: float = DEFAULT_MAX_MAC_STATS_GAP_SEC
    session_break_gap_sec: float = DEFAULT_SESSION_BREAK_GAP_SEC
    require_active_session: bool = False


def parse_timestamp(line: str, regex: re.Pattern[str]) -> float | None:
    match = regex.match(line)
    if not match:
        return None
    raw = match.group("ts").strip()
    if raw.endswith("Z"):
        raw = raw[:-1] + "+00:00"
    # Normalize space separator and fractional seconds to 6 digits max for Python <3.11 safety
    raw = raw.replace(" ", "T", 1)
    frac_match = re.search(r"\.(\d+)", raw)
    if frac_match and len(frac_match.group(1)) > 6:
        raw = raw[: frac_match.start(1)] + frac_match.group(1)[:6] + raw[frac_match.end(1) :]
    try:
        parsed = dt.datetime.fromisoformat(raw)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.timestamp()


def _filter_window(items: list[Any], latest_ts: float | None, window_minutes: float | None) -> list[Any]:
    if window_minutes is None or window_minutes <= 0 or latest_ts is None:
        return items
    cutoff = latest_ts - (window_minutes * 60.0)
    return [item for item in items if item.ts is None or item.ts >= cutoff]


def parse_windows_log(text: str, window_minutes: float | None = None) -> ParsedWindowsLog:
    parsed = ParsedWindowsLog()
    reopen_timestamps: list[float | None] = []
    for line in text.splitlines():
        ts = parse_timestamp(line, WIN_TS_RE)
        if ts is not None and (parsed.latest_ts is None or ts > parsed.latest_ts):
            parsed.latest_ts = ts

        cap_m = WIN_CAPTURE_RE.search(line)
        if cap_m:
            parsed.capture_samples.append(
                WinCaptureSample(
                    ts=ts,
                    fps=float(cap_m.group("fps")),
                    target_fps=int(cap_m.group("target")),
                    bitrate_kbps=int(cap_m.group("bitrate")),
                    enc_avg_us=int(cap_m.group("enc_avg")),
                    enc_max_us=int(cap_m.group("enc_max")),
                    kf=int(cap_m.group("kf")),
                    kf_req=int(cap_m.group("req")),
                    max_kb=int(cap_m.group("max_kb")),
                    drops_disp=int(cap_m.group("drops_disp")),
                    drops_ref=int(cap_m.group("drops_ref")),
                    total_frames=int(cap_m.group("total")),
                    stills=int(cap_m.group("stills")),
                )
            )
            continue

        abr_m = WIN_ABR_RE.search(line)
        if abr_m:
            parsed.abr_samples.append(
                WinAbrSample(
                    ts=ts,
                    mode=abr_m.group("mode"),
                    target_kbps=int(abr_m.group("target")),
                    rtt_ms=int(abr_m.group("rtt")),
                    cwnd_kib=int(abr_m.group("cwnd")),
                    send_kbps=int(abr_m.group("send")),
                    lost=int(abr_m.group("lost")),
                    sent=int(abr_m.group("sent")),
                    cong=int(abr_m.group("cong")),
                )
            )
            continue

        inp_m = WIN_INPUT_RE.search(line)
        if inp_m:
            parsed.input_samples.append(
                WinInputSample(ts=ts, focus_drops=int(inp_m.group("focus_drops")))
            )
            continue

        if WIN_REOPEN_RE.search(line):
            reopen_timestamps.append(ts)

    if window_minutes is not None and window_minutes > 0 and parsed.latest_ts is not None:
        cutoff = parsed.latest_ts - (window_minutes * 60.0)
        parsed.capture_samples = _filter_window(
            parsed.capture_samples, parsed.latest_ts, window_minutes
        )
        parsed.abr_samples = _filter_window(parsed.abr_samples, parsed.latest_ts, window_minutes)
        parsed.input_samples = _filter_window(
            parsed.input_samples, parsed.latest_ts, window_minutes
        )
        parsed.pipeline_reopens = sum(
            1 for r_ts in reopen_timestamps if r_ts is None or r_ts >= cutoff
        )
    else:
        parsed.pipeline_reopens = len(reopen_timestamps)

    return parsed


def parse_macos_log(text: str, window_minutes: float | None = None) -> ParsedMacLog:
    parsed = ParsedMacLog()
    recovery_timestamps: list[float | None] = []
    for line in text.splitlines():
        ts = parse_timestamp(line, MAC_TS_RE)
        if ts is not None and (parsed.latest_ts is None or ts > parsed.latest_ts):
            parsed.latest_ts = ts

        stat_m = MAC_VIEWER_STATS_RE.search(line)
        if stat_m:
            parsed.viewer_stats.append(
                MacViewerStatSample(
                    ts=ts,
                    rtt_ms=int(stat_m.group("rtt")),
                    fps=float(stat_m.group("fps")),
                    bitrate_kbps=int(stat_m.group("bitrate")),
                    target_hz=int(stat_m.group("target_hz") or 0),
                )
            )
            continue

        route_m = MAC_ROUTE_CLASS_RE.search(line)
        if route_m:
            parsed.route_updates.append(
                MacRouteSample(
                    ts=ts,
                    is_wan=(route_m.group("wan") == "true"),
                    rtt_ms=int(route_m.group("rtt")),
                )
            )
            continue

        if MAC_ENCODER_RECOVERY_RE.search(line):
            recovery_timestamps.append(ts)
            continue

        if ts is not None and MAC_DISCONNECT_RE.search(line):
            parsed.disconnect_timestamps.append(ts)

    if window_minutes is not None and window_minutes > 0 and parsed.latest_ts is not None:
        cutoff = parsed.latest_ts - (window_minutes * 60.0)
        parsed.viewer_stats = _filter_window(parsed.viewer_stats, parsed.latest_ts, window_minutes)
        parsed.route_updates = _filter_window(
            parsed.route_updates, parsed.latest_ts, window_minutes
        )
        parsed.disconnect_timestamps = [t for t in parsed.disconnect_timestamps if t >= cutoff]
        parsed.encoder_recoveries = sum(
            1 for r_ts in recovery_timestamps if r_ts is None or r_ts >= cutoff
        )
    else:
        parsed.encoder_recoveries = len(recovery_timestamps)

    return parsed


def _compute_observed_capture_seconds(samples: Sequence[WinCaptureSample]) -> float:
    if not samples:
        return 0.0
    ts_list = [s.ts for s in samples if s.ts is not None]
    if len(ts_list) >= 2:
        # Each 10s stats line represents a ~10s window; span + 1 bucket approximates active time
        # without counting multi-minute pauses between separate sessions.
        active_span = DEFAULT_CAPTURE_BUCKET_SEC
        for prev, curr in zip(ts_list, ts_list[1:]):
            gap = curr - prev
            if 0.0 < gap <= 30.0:
                active_span += gap
            elif gap > 30.0:
                active_span += DEFAULT_CAPTURE_BUCKET_SEC
        return active_span
    return len(samples) * DEFAULT_CAPTURE_BUCKET_SEC


def _compute_max_mac_stats_gap(mac: ParsedMacLog, session_break_gap_sec: float) -> float | None:
    ts_list = [s.ts for s in mac.viewer_stats if s.ts is not None]
    if len(ts_list) < 2:
        return None
    max_gap = 0.0
    for prev, curr in zip(ts_list, ts_list[1:]):
        gap = curr - prev
        if gap <= 0.0 or gap >= session_break_gap_sec:
            continue
        if any(prev < disc < curr for disc in mac.disconnect_timestamps):
            continue
        if gap > max_gap:
            max_gap = gap
    return max_gap


def evaluate_audit_gates(
    win: ParsedWindowsLog | None,
    mac: ParsedMacLog | None,
    thresholds: AuditThresholds = AuditThresholds(),
    live_probes: Sequence[LiveHostProbe] = (),
) -> tuple[bool, list[GateResult]]:
    gates: list[GateResult] = []
    profile = thresholds.profile.lower()

    # 0. Live host health probes (when in --live mode)
    for probe in live_probes:
        ok = probe.reachable and probe.service_running and probe.udp_port_listening
        gates.append(
            GateResult(
                name=f"live_{probe.platform}_health",
                status="PASS" if ok else "FAIL",
                observed=(
                    f"reachable={probe.reachable} service={probe.service_running} "
                    f"udp47890={probe.udp_port_listening}"
                ),
                threshold="reachable & service & udp47890",
                detail=probe.detail,
            )
        )

    has_win_cap = bool(win and win.capture_samples)
    has_win_abr = bool(win and win.abr_samples)
    has_mac_stats = bool(mac and mac.viewer_stats)

    if thresholds.require_active_session and not (has_win_cap or has_mac_stats):
        gates.append(
            GateResult(
                name="active_session_telemetry",
                status="FAIL",
                observed="0 capture/viewer samples",
                threshold=">= 1 active telemetry sample",
                detail="No active streaming telemetry found in requested audit window",
            )
        )

    # 1. LAN packet loss percentage (StreamPerFrame ABR samples)
    if has_win_abr and win is not None:
        stream_samples = [
            s for s in win.abr_samples if s.mode.lower() in ("streamperframe", "stream_per_frame")
        ]
        target_samples = stream_samples if profile == "lan" and stream_samples else win.abr_samples
        total_lost = sum(s.lost for s in target_samples)
        total_sent = sum(s.sent for s in target_samples)
        loss_pct = (100.0 * total_lost / total_sent) if total_sent > 0 else 0.0
        if profile == "lan":
            passed = loss_pct <= thresholds.lan_max_loss_pct
            gates.append(
                GateResult(
                    name="lan_loss_pct",
                    status="PASS" if passed else "FAIL",
                    observed=f"{loss_pct:.3f}% ({total_lost}/{total_sent})",
                    threshold=f"<= {thresholds.lan_max_loss_pct:.2f}%",
                    detail=f"samples={len(target_samples)}",
                )
            )
        else:
            gates.append(
                GateResult(
                    name="wan_loss_observed",
                    status="PASS",
                    observed=f"{loss_pct:.3f}% ({total_lost}/{total_sent})",
                    threshold="informational (wan profile)",
                    detail=f"samples={len(target_samples)}",
                )
            )
    else:
        gates.append(
            GateResult(
                name="lan_loss_pct" if profile == "lan" else "wan_loss_observed",
                status="SKIP",
                observed="no [abr] samples",
                threshold=f"<= {thresholds.lan_max_loss_pct:.2f}%",
            )
        )

    # 2. Async MFT 4ms ceiling bucket rate (enc_max >= 3900us)
    if has_win_cap and win is not None:
        total_buckets = len(win.capture_samples)
        hit_buckets = sum(
            1 for s in win.capture_samples if s.enc_max_us >= thresholds.enc_4ms_us
        )
        hit_pct = 100.0 * hit_buckets / total_buckets
        max_enc = max(s.enc_max_us for s in win.capture_samples)
        passed = hit_pct <= thresholds.max_enc_4ms_pct
        gates.append(
            GateResult(
                name="enc_max_4ms_pct",
                status="PASS" if passed else "FAIL",
                observed=f"{hit_pct:.1f}% ({hit_buckets}/{total_buckets}, max={max_enc}us)",
                threshold=f"<= {thresholds.max_enc_4ms_pct:.1f}% (>={thresholds.enc_4ms_us}us)",
            )
        )

        # 3. Capture / transport frame drops
        disp_drops = sum(s.drops_disp for s in win.capture_samples)
        ref_drops = sum(s.drops_ref for s in win.capture_samples)
        drops_ok = (ref_drops == 0 and disp_drops == 0) if profile == "lan" else (ref_drops == 0)
        gates.append(
            GateResult(
                name="frame_drops",
                status="PASS" if drops_ok else "FAIL",
                observed=f"disp={disp_drops} ref={ref_drops}",
                threshold="disp=0 ref=0" if profile == "lan" else "ref=0",
            )
        )

        # 4. Unrequested IDR rate (verifies 30s GOP vs legacy 3s periodic IDR storm)
        total_kf = sum(s.kf for s in win.capture_samples)
        total_req = sum(s.kf_req for s in win.capture_samples)
        unrequested_kf = max(0, total_kf - total_req)
        obs_secs = _compute_observed_capture_seconds(win.capture_samples)
        idr_rate = unrequested_kf / max(obs_secs, 1.0)
        idr_ok = idr_rate <= thresholds.max_unrequested_idr_per_sec
        gates.append(
            GateResult(
                name="unrequested_idr_rate",
                status="PASS" if idr_ok else "FAIL",
                observed=f"{idr_rate:.3f}/s (unreq={unrequested_kf}, total_kf={total_kf}, req={total_req}, span={obs_secs:.0f}s)",
                threshold=f"<= {thresholds.max_unrequested_idr_per_sec:.3f}/s",
            )
        )
    else:
        for name, thresh in (
            ("enc_max_4ms_pct", f"<= {thresholds.max_enc_4ms_pct:.1f}%"),
            ("frame_drops", "disp=0 ref=0"),
            ("unrequested_idr_rate", f"<= {thresholds.max_unrequested_idr_per_sec:.3f}/s"),
        ):
            gates.append(
                GateResult(
                    name=name,
                    status="SKIP",
                    observed="no [vela-win-capture] samples",
                    threshold=thresh,
                )
            )

    # 5. Windows input focus_drops == 0
    if win is not None and win.input_samples:
        # `focus_drops` is cumulative per process; within a window check delta if >=2 samples,
        # or value itself if single sample, AND flag any non-zero increase / value.
        if len(win.input_samples) >= 2:
            first_fd = win.input_samples[0].focus_drops
            last_fd = win.input_samples[-1].focus_drops
            max_fd = max(s.focus_drops for s in win.input_samples)
            observed_fd = max(max_fd - first_fd, last_fd - first_fd) if last_fd >= first_fd else max_fd
            if first_fd > 0 and observed_fd == 0:
                observed_fd = max_fd
        else:
            observed_fd = win.input_samples[0].focus_drops
        gates.append(
            GateResult(
                name="focus_drops",
                status="PASS" if observed_fd == 0 else "FAIL",
                observed=str(observed_fd),
                threshold="== 0",
                detail=f"samples={len(win.input_samples)}",
            )
        )
    else:
        gates.append(
            GateResult(
                name="focus_drops",
                status="PASS" if win is not None else "SKIP",
                observed="0 (no input drop warnings)" if win is not None else "no Windows log",
                threshold="== 0",
            )
        )

    # 6. Mac vs Win FPS parity gap <= 2.5 fps
    if has_win_cap and has_mac_stats and win is not None and mac is not None:
        win_mean_fps = sum(s.fps for s in win.capture_samples) / len(win.capture_samples)
        mac_active = [s.fps for s in mac.viewer_stats if s.fps > 0.0]
        if mac_active:
            mac_mean_fps = sum(mac_active) / len(mac_active)
            gap = abs(win_mean_fps - mac_mean_fps)
            gates.append(
                GateResult(
                    name="fps_parity_gap",
                    status="PASS" if gap <= thresholds.max_fps_parity_gap else "FAIL",
                    observed=f"{gap:.2f} fps (win={win_mean_fps:.1f}, mac={mac_mean_fps:.1f})",
                    threshold=f"<= {thresholds.max_fps_parity_gap:.1f} fps",
                )
            )
        else:
            gates.append(
                GateResult(
                    name="fps_parity_gap",
                    status="SKIP",
                    observed="mac viewer stats had 0 active fps samples",
                    threshold=f"<= {thresholds.max_fps_parity_gap:.1f} fps",
                )
            )
    else:
        gates.append(
            GateResult(
                name="fps_parity_gap",
                status="SKIP",
                observed="requires both Win capture and Mac viewer stats",
                threshold=f"<= {thresholds.max_fps_parity_gap:.1f} fps",
            )
        )

    # 7. Mac viewer stats continuity gap <= 13s
    if has_mac_stats and mac is not None:
        max_gap = _compute_max_mac_stats_gap(mac, thresholds.session_break_gap_sec)
        if max_gap is not None:
            gates.append(
                GateResult(
                    name="mac_stats_gap_sec",
                    status="PASS" if max_gap <= thresholds.max_mac_stats_gap_sec else "FAIL",
                    observed=f"{max_gap:.2f}s",
                    threshold=f"<= {thresholds.max_mac_stats_gap_sec:.1f}s",
                    detail=f"samples={len(mac.viewer_stats)}",
                )
            )
        else:
            gates.append(
                GateResult(
                    name="mac_stats_gap_sec",
                    status="SKIP",
                    observed=f"only {len(mac.viewer_stats)} timestamped sample(s)",
                    threshold=f"<= {thresholds.max_mac_stats_gap_sec:.1f}s",
                )
            )
    else:
        gates.append(
            GateResult(
                name="mac_stats_gap_sec",
                status="SKIP",
                observed="no Mac [viewer] Stats samples",
                threshold=f"<= {thresholds.max_mac_stats_gap_sec:.1f}s",
            )
        )

    # 8. Zero pipeline reopens / encoder recovery restarts
    if win is not None or mac is not None:
        win_reopens = win.pipeline_reopens if win is not None else 0
        mac_recoveries = mac.encoder_recoveries if mac is not None else 0
        total_reopens = win_reopens + mac_recoveries
        gates.append(
            GateResult(
                name="pipeline_reopens",
                status="PASS" if total_reopens == 0 else "FAIL",
                observed=f"{total_reopens} (win={win_reopens}, mac={mac_recoveries})",
                threshold="== 0",
            )
        )
    else:
        gates.append(
            GateResult(
                name="pipeline_reopens",
                status="SKIP",
                observed="no logs provided",
                threshold="== 0",
            )
        )

    # 9. Zero fake <=1ms WAN RTT (catches stale/synthetic 1ms RTT reported on WAN routes)
    if mac is not None or win is not None:
        fake_wan_rtt_hits = 0
        if mac is not None:
            fake_wan_rtt_hits += sum(
                1 for r in mac.route_updates if r.is_wan and r.rtt_ms <= 1
            )
            if profile == "wan":
                fake_wan_rtt_hits += sum(
                    1 for s in mac.viewer_stats if s.fps > 0 and s.rtt_ms <= 1
                )
        if win is not None and profile == "wan":
            fake_wan_rtt_hits += sum(
                1
                for s in win.abr_samples
                if s.mode.lower() in ("velartc", "vela_rtc") and s.rtt_ms <= 1
            )
        gates.append(
            GateResult(
                name="fake_wan_1ms_rtt",
                status="PASS" if fake_wan_rtt_hits == 0 else "FAIL",
                observed=str(fake_wan_rtt_hits),
                threshold="== 0",
            )
        )
    else:
        gates.append(
            GateResult(
                name="fake_wan_1ms_rtt",
                status="SKIP",
                observed="no logs provided",
                threshold="== 0",
            )
        )

    all_passed = all(g.status != "FAIL" for g in gates)
    return all_passed, gates


def _run_cmd(
    cmd: Sequence[str],
    timeout: float = 15.0,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        list(cmd),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        check=False,
    )


def collect_local_mac_live(
    mac_log_path: Path,
    max_log_lines: int = 2000,
    runner: Callable[[Sequence[str], float], subprocess.CompletedProcess[str]] = _run_cmd,
) -> tuple[LiveHostProbe, str]:
    pgrep = runner(["pgrep", "-x", "VelaHost"], 5.0)
    running = pgrep.returncode == 0 and bool(pgrep.stdout.strip())
    lsof = runner(["lsof", "-nP", "-iUDP:47890"], 5.0)
    udp_ok = lsof.returncode == 0 and "47890" in lsof.stdout
    log_text = ""
    if mac_log_path.is_file():
        lines = mac_log_path.read_text(encoding="utf-8", errors="replace").splitlines()
        log_text = "\n".join(lines[-max_log_lines:])
    detail = f"log_present={mac_log_path.is_file()} lines={len(log_text.splitlines())}"
    probe = LiveHostProbe(
        platform="macos",
        reachable=True,
        service_running=running,
        udp_port_listening=udp_ok,
        detail=detail,
    )
    return probe, log_text


def collect_remote_windows_live(
    ssh_alias: str,
    win_log_remote: str,
    max_log_lines: int = 2000,
    runner: Callable[[Sequence[str], float], subprocess.CompletedProcess[str]] = _run_cmd,
) -> tuple[LiveHostProbe, str]:
    # Strictly read-only remote command: checks service/process, UDP 47890, and tails log.
    # PowerShell payload is UTF-16LE base64-encoded (-EncodedCommand) to eliminate bash/pwsh
    # quoting collisions across both WSL and native Windows OpenSSH hosts.
    ps_script = (
        "$svc = Get-Service -Name 'VelaHostService' -ErrorAction SilentlyContinue; "
        "$proc = @(Get-Process -Name 'vela-win' -ErrorAction SilentlyContinue); "
        "$udp = @(Get-NetUDPEndpoint -LocalPort 47890 -ErrorAction SilentlyContinue); "
        "$svcStatus = if ($null -ne $svc) { $svc.Status.ToString() } else { 'None' }; "
        "Write-Output ('SVC=' + $svcStatus + ' PROC=' + $proc.Count + ' UDP=' + $udp.Count)"
    )
    encoded_ps = base64.b64encode(ps_script.encode("utf-16-le")).decode("ascii")
    quoted_log = shlex.quote(win_log_remote)
    remote_script = (
        "PWSH=/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe; "
        "if [ -x \"$PWSH\" ]; then "
        f"  \"$PWSH\" -NoProfile -NonInteractive -EncodedCommand {encoded_ps}; "
        "elif command -v powershell.exe >/dev/null 2>&1; then "
        f"  powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded_ps}; "
        "else echo 'SVC=Unknown PROC=0 UDP=0'; fi; "
        "echo '---VELA-LOG-BEGIN---'; "
        f"if [ -f {quoted_log} ]; then tail -n {int(max_log_lines)} {quoted_log}; fi"
    )
    proc = runner(
        ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", ssh_alias, remote_script],
        20.0,
    )
    if proc.returncode != 0:
        return (
            LiveHostProbe(
                platform="windows",
                reachable=False,
                service_running=False,
                udp_port_listening=False,
                detail=f"ssh_exit={proc.returncode}",
            ),
            "",
        )

    header, _, log_part = proc.stdout.partition("---VELA-LOG-BEGIN---\n")
    svc_running = ("SVC=Running" in header) or (
        bool(re.search(r"PROC=[1-9]", header))
    )
    udp_listening = bool(re.search(r"UDP=[1-9]", header))
    summary_line = header.strip().splitlines()[-1] if header.strip() else "no_header"
    probe = LiveHostProbe(
        platform="windows",
        reachable=True,
        service_running=svc_running,
        udp_port_listening=udp_listening,
        detail=f"{summary_line} lines={len(log_part.splitlines())}",
    )
    return probe, log_part


def format_report(passed: bool, gates: Sequence[GateResult], profile: str) -> str:
    lines = [
        f"[vela-smoke-audit] RESULT={'PASS' if passed else 'FAIL'} (profile={profile})",
        f"{'GATE':<26} {'STATUS':<6} {'OBSERVED':<44} {'THRESHOLD'}",
        "-" * 102,
    ]
    for g in gates:
        obs = g.observed if len(g.observed) <= 44 else g.observed[:41] + "..."
        suffix = f"  [{g.detail}]" if g.detail else ""
        lines.append(f"{g.name:<26} {g.status:<6} {obs:<44} {g.threshold}{suffix}")
    return "\n".join(lines)


def run_self_test() -> int:
    # 1. Legacy rc.6 broken LAN profile MUST FAIL (3s IDR, 21% 4ms enc_max, 0.35% loss)
    bad_win = "\n".join(
        [
            "2026-04-06T21:00:00Z INFO [abr] mode=StreamPerFrame target=25000kbps wire=25000kbps gain=1.00x 60fps rtt=1ms cwnd=210KiB send=22000kbps lost=35/10000 cong=4 rtc(loss=0.0% acked=0k fec=0% rtx=0 pli=0 locked=false) reason=congestion_bitrate",
            "2026-04-06T21:00:10Z INFO [vela-win-capture] 59.5 fps (target=60 bitrate=25000kbps enc_avg=920us enc_max=4080us kf=3(req=0) max_kb=680 drops=disp:0/ref:0 total=600 stills=0)",
            "2026-04-06T21:00:20Z INFO [vela-win-capture] 59.6 fps (target=60 bitrate=25000kbps enc_avg=850us enc_max=4010us kf=4(req=0) max_kb=710 drops=disp:0/ref:0 total=1200 stills=0)",
        ]
    )
    bad_passed, bad_gates = evaluate_audit_gates(
        parse_windows_log(bad_win), None, AuditThresholds(profile="lan")
    )
    if bad_passed:
        print("[vela-smoke-audit] SELF-TEST FAILED: rc.6 broken fixture unexpectedly passed", file=sys.stderr)
        return 1
    failed_names = {g.name for g in bad_gates if g.status == "FAIL"}
    expected_fails = {"lan_loss_pct", "enc_max_4ms_pct", "unrequested_idr_rate"}
    if not expected_fails.issubset(failed_names):
        print(
            f"[vela-smoke-audit] SELF-TEST FAILED: expected {expected_fails}, got {failed_names}",
            file=sys.stderr,
        )
        return 1

    # 2. Clean rc.7 LAN profile MUST PASS
    good_win = "\n".join(
        [
            "2026-04-06T21:10:00Z INFO [abr] mode=StreamPerFrame target=45000kbps wire=45000kbps gain=1.00x 60fps rtt=1ms cwnd=240KiB send=36000kbps lost=1/10000 cong=0 rtc(loss=0.0% acked=0k fec=0% rtx=0 pli=0 locked=false) reason=healthy",
            "2026-04-06T21:10:10Z INFO [vela-win-capture] 59.9 fps (target=60 bitrate=45000kbps enc_avg=410us enc_max=1450us kf=1(req=0) max_kb=220 drops=disp:0/ref:0 total=600 stills=0)",
            "2026-04-06T21:10:20Z INFO [vela-win-capture] 59.8 fps (target=60 bitrate=45000kbps enc_avg=400us enc_max=1380us kf=0(req=0) max_kb=160 drops=disp:0/ref:0 total=1200 stills=0)",
            "2026-04-06T21:10:30Z INFO [vela-win-capture] 59.9 fps (target=60 bitrate=45000kbps enc_avg=395us enc_max=1410us kf=0(req=0) max_kb=155 drops=disp:0/ref:0 total=1800 stills=0)",
        ]
    )
    good_mac = "\n".join(
        [
            "2026-04-06 21:10:10.000 [INFO] [viewer] Stats host=win-test rtt=1ms fps=60 bitrate=45000kbps targetHz=60",
            "2026-04-06 21:10:20.020 [INFO] [viewer] Stats host=win-test rtt=1ms fps=60 bitrate=45000kbps targetHz=60",
            "2026-04-06 21:10:30.010 [INFO] [viewer] Stats host=win-test rtt=1ms fps=59 bitrate=45000kbps targetHz=60",
        ]
    )
    good_passed, _ = evaluate_audit_gates(
        parse_windows_log(good_win),
        parse_macos_log(good_mac),
        AuditThresholds(profile="lan"),
    )
    if not good_passed:
        print("[vela-smoke-audit] SELF-TEST FAILED: clean rc.7 fixture failed", file=sys.stderr)
        return 1

    print("[vela-smoke-audit] Self-test passed (rc.6 failure caught, rc.7 clean profile passed).")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Vela pre-release black-box smoke & telemetry audit gate"
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--offline-logs",
        action="store_true",
        help="Audit saved Windows and/or macOS rolling log files offline",
    )
    mode.add_argument(
        "--live",
        action="store_true",
        help="Run read-only live probe against local macOS + optional remote Windows SSH host",
    )
    mode.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in synthetic regression self-test",
    )

    parser.add_argument("--win-log", type=Path, help="Path to local Windows vela-host.log (--offline-logs)")
    parser.add_argument(
        "--mac-log",
        type=Path,
        default=None,
        help="Path to macOS vela-host.log (defaults to ~/Library/Logs/Vela/vela-host.log in --live)",
    )
    parser.add_argument(
        "--win-ssh",
        default=os.environ.get("VELA_SMOKE_WIN_SSH", ""),
        help="Optional SSH host alias for remote Windows host (--live; or VELA_SMOKE_WIN_SSH)",
    )
    parser.add_argument(
        "--win-log-remote",
        default="/mnt/c/ProgramData/Vela/logs/vela-host.log",
        help="Remote Windows rolling log path when using --win-ssh",
    )
    parser.add_argument(
        "--profile",
        choices=("lan", "wan"),
        default="lan",
        help="Audit gate profile (default: lan)",
    )
    parser.add_argument(
        "--window-minutes",
        type=float,
        default=None,
        help="Restrict log audit to trailing N minutes before latest log timestamp",
    )
    parser.add_argument(
        "--sample-secs",
        type=int,
        default=0,
        help="Optional dwell seconds before reading live logs (--live)",
    )
    parser.add_argument(
        "--require-active-session",
        action="store_true",
        help="Fail if zero active capture/viewer telemetry samples exist in the window",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON audit report",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.self_test:
        return run_self_test()

    thresholds = AuditThresholds(
        profile=args.profile,
        require_active_session=args.require_active_session,
    )
    win_parsed: ParsedWindowsLog | None = None
    mac_parsed: ParsedMacLog | None = None
    live_probes: list[LiveHostProbe] = []

    if args.offline_logs:
        if args.win_log is None and args.mac_log is None:
            print("[vela-smoke-audit] ERROR: --offline-logs requires --win-log and/or --mac-log", file=sys.stderr)
            return 2
        if args.win_log is not None:
            win_parsed = parse_windows_log(
                args.win_log.read_text(encoding="utf-8", errors="replace"),
                window_minutes=args.window_minutes,
            )
        if args.mac_log is not None:
            mac_parsed = parse_macos_log(
                args.mac_log.read_text(encoding="utf-8", errors="replace"),
                window_minutes=args.window_minutes,
            )
    elif args.live:
        if args.sample_secs > 0:
            time.sleep(args.sample_secs)
        window = args.window_minutes if args.window_minutes is not None else 15.0
        mac_log_path = args.mac_log or (Path.home() / "Library/Logs/Vela/vela-host.log")
        mac_probe, mac_text = collect_local_mac_live(mac_log_path)
        live_probes.append(mac_probe)
        if mac_text:
            mac_parsed = parse_macos_log(mac_text, window_minutes=window)

        if args.win_ssh:
            win_probe, win_text = collect_remote_windows_live(args.win_ssh, args.win_log_remote)
            live_probes.append(win_probe)
            if win_text:
                win_parsed = parse_windows_log(win_text, window_minutes=window)

    passed, gates = evaluate_audit_gates(
        win_parsed, mac_parsed, thresholds=thresholds, live_probes=live_probes
    )

    if args.json:
        payload = {
            "passed": passed,
            "profile": args.profile,
            "gates": [dataclasses.asdict(g) for g in gates],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(format_report(passed, gates, args.profile))

    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
