#!/usr/bin/env python3
"""Dual-theme (dark/light) 4-panel SVG + 2x PNG renderer for Vela shootout runs.

Pure Python stdlib for SVG generation and strict XML/placeholder validation.
Uses `rsvg-convert` (if installed) to export crisp 2x PNG previews for
Zhihu / Xiaohongshu / Bilibili / Show HN.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
from xml.etree import ElementTree as ET
from xml.sax.saxutils import escape

_HERE = Path(__file__).resolve().parent
if str(_HERE) not in sys.path:
    sys.path.insert(0, str(_HERE))

import schema  # noqa: E402


CANVAS_W = 1200
CANVAS_H = 820

THEMES: dict[str, dict[str, str]] = {
    "dark": {
        "bg": "#0D1117",
        "frame_stroke": "#30363D",
        "card_bg": "#161B22",
        "card_stroke": "#30363D",
        "divider": "#2D333B",
        "grid": "#262C36",
        "grid_strong": "#3B434E",
        "text": "#E6EDF3",
        "text_muted": "#8B949E",
        "text_soft": "#B1BAC4",
        "track": "#21262D",
        "vela_row_bg": "#0F1F18",
        "vela_row_stroke": "#22C55E",
        "vela_bar": "#22C55E",
        "vela_bar_alt": "#34D399",
        "vela_text": "#4ADE80",
        "vela_sub": "#86EFAC",
        "other_bar": "#4B5563",
        "other_bar_alt": "#38BDF8",
        "accent_cyan": "#38BDF8",
        "badge_bg": "#0F1F18",
        "badge_stroke": "#22C55E",
        "badge_text": "#4ADE80",
        "demo_bg": "#2B1D0E",
        "demo_stroke": "#F59E0B",
        "demo_text": "#FBBF24",
        "pill_yes_bg": "#11291D",
        "pill_yes_stroke": "#22C55E",
        "pill_yes_text": "#4ADE80",
        "pill_part_bg": "#2A210F",
        "pill_part_stroke": "#D97706",
        "pill_part_text": "#FBBF24",
        "pill_no_bg": "#1F242C",
        "pill_no_stroke": "#484F58",
        "pill_no_text": "#9BA3AE",
        "na_bg": "#1C2128",
        "na_stroke": "#484F58",
        "na_text": "#8B949E",
    },
    "light": {
        "bg": "#FFFFFF",
        "frame_stroke": "#D0D7DE",
        "card_bg": "#F6F8FA",
        "card_stroke": "#D0D7DE",
        "divider": "#D8DEE4",
        "grid": "#DFE5EC",
        "grid_strong": "#AFB8C1",
        "text": "#1F2328",
        "text_muted": "#57606A",
        "text_soft": "#424A53",
        "track": "#EAEEF2",
        "vela_row_bg": "#F0FDF4",
        "vela_row_stroke": "#16A34A",
        "vela_bar": "#16A34A",
        "vela_bar_alt": "#059669",
        "vela_text": "#15803D",
        "vela_sub": "#166534",
        "other_bar": "#6E7781",
        "other_bar_alt": "#0284C7",
        "accent_cyan": "#0369A1",
        "badge_bg": "#F0FDF4",
        "badge_stroke": "#16A34A",
        "badge_text": "#15803D",
        "demo_bg": "#FFFBEB",
        "demo_stroke": "#D97706",
        "demo_text": "#B45309",
        "pill_yes_bg": "#DCFCE7",
        "pill_yes_stroke": "#16A34A",
        "pill_yes_text": "#15803D",
        "pill_part_bg": "#FEF3C7",
        "pill_part_stroke": "#D97706",
        "pill_part_text": "#B45309",
        "pill_no_bg": "#EAEEF2",
        "pill_no_stroke": "#C5CDD5",
        "pill_no_text": "#57606A",
        "na_bg": "#F1F5F9",
        "na_stroke": "#CBD5E1",
        "na_text": "#64748B",
    },
}

_FORBIDDEN_PLACEHOLDERS = (
    re.compile(r"\bTBD\b", re.IGNORECASE),
    re.compile(r"\bTODO\b", re.IGNORECASE),
    re.compile(r"\bFIXME\b", re.IGNORECASE),
    re.compile(r"\bPLACEHOLDER\b", re.IGNORECASE),
    re.compile(r"\{\{"),
    re.compile(r"\}\}"),
)

_ROW_SHORT_LABELS: dict[str, str] = {
    "vela": "Vela v0.8",
    "rustdesk": "RustDesk",
    "moonlight_sunshine": "Moonlight+Sun",
    "parsec": "Parsec",
    "lianliankong": "连连控",
}

_MATRIX_FEATURE_LABELS: dict[str, str] = {
    "virtual_display_no_blackout": "虚拟屏不黑主屏",
    "usb_c_direct": "USB-C 有线直连",
    "ai_agent_remote_api": "AI Agent 接口",
    "open_source_license": "开源协议",
    "no_login_no_relay_cap": "免登录/免限速",
}


def _esc(text: str) -> str:
    return escape(text, {'"': "&quot;", "'": "&apos;"})


def _row_label(cand: schema.CandidateResult) -> str:
    return _ROW_SHORT_LABELS.get(cand.id, cand.display_name[:14])


def _truncate(text: str, limit: int) -> str:
    if len(text) <= limit:
        return text
    return text[: max(1, limit - 1)] + "…"


def _is_plottable(m: schema.MetricValue) -> bool:
    return m.status in ("measured", "reference") and m.value is not None


def _short_metric_text(m: schema.MetricValue, suffix: str = "", prec: int = 0) -> str:
    if m.status == "na":
        return "N/A"
    if m.status == "manual" and m.value is None:
        return "manual"
    assert m.value is not None
    base = f"{m.value:.{prec}f}{suffix}"
    if m.status == "reference":
        return f"{base}*"
    return base


def _render_panel_footprint(
    lines: list[str],
    t: dict[str, str],
    candidates: tuple[schema.CandidateResult, ...],
    px: int,
    py: int,
    pw: int,
    ph: int,
) -> None:
    lines.append(f'  <g id="panel-footprint">')
    lines.append(
        f'    <rect x="{px}" y="{py}" width="{pw}" height="{ph}" rx="12" '
        f'fill="{t["card_bg"]}" stroke="{t["card_stroke"]}" stroke-width="1.2" />'
    )
    lines.append(f'    <text x="{px + 18}" y="{py + 25}" class="font sec">1. 安装体积与空载占用</text>')
    lines.append(
        f'    <text x="{px + pw - 18}" y="{py + 25}" text-anchor="end" class="font axis">越低越轻量</text>'
    )
    lines.append(f'    <line x1="{px + 16}" y1="{py + 36}" x2="{px + pw - 16}" y2="{py + 36}" stroke="{t["divider"]}" stroke-width="1" />')

    dir_vals = [c.footprint.installed_dir_mb.value for c in candidates if _is_plottable(c.footprint.installed_dir_mb)]
    mem_vals = [c.footprint.idle_private_ws_mib.value for c in candidates if _is_plottable(c.footprint.idle_private_ws_mib)]
    max_dir = max([100.0, *(v for v in dir_vals if v is not None)]) * 1.12
    max_mem = max([64.0, *(v for v in mem_vals if v is not None)]) * 1.12

    bar_x = px + 146
    bar_w = 224
    val_x = px + 382

    for idx, cand in enumerate(candidates[:5]):
        ry = py + 50 + idx * 45
        is_vela = cand.id == "vela"
        if is_vela:
            lines.append(
                f'    <rect x="{px + 10}" y="{ry - 4}" width="{pw - 20}" height="38" rx="7" '
                f'fill="{t["vela_row_bg"]}" stroke="{t["vela_row_stroke"]}" stroke-width="1" />'
            )
        lbl_cls = "font row-lbl-win" if is_vela else "font row-lbl"
        lines.append(f'    <text x="{px + 18}" y="{ry + 19}" class="{lbl_cls}">{_esc(_row_label(cand))}</text>')

        d_metric = cand.footprint.installed_dir_mb
        m_metric = cand.footprint.idle_private_ws_mib
        cpu_metric = cand.footprint.idle_cpu_60s_pct

        # Upper bar: Installed Dir (MB)
        lines.append(f'    <rect x="{bar_x}" y="{ry + 4}" width="{bar_w}" height="10" rx="3" fill="{t["track"]}" />')
        if _is_plottable(d_metric):
            assert d_metric.value is not None
            w = max(4, min(bar_w, round((d_metric.value / max_dir) * bar_w)))
            fill = t["vela_bar"] if is_vela else t["other_bar"]
            lines.append(f'    <rect x="{bar_x}" y="{ry + 4}" width="{w}" height="10" rx="3" fill="{fill}" />')

        # Lower bar: Idle Private WS (MiB)
        lines.append(f'    <rect x="{bar_x}" y="{ry + 18}" width="{bar_w}" height="10" rx="3" fill="{t["track"]}" />')
        if _is_plottable(m_metric):
            assert m_metric.value is not None
            w = max(4, min(bar_w, round((m_metric.value / max_mem) * bar_w)))
            fill = t["vela_bar_alt"] if is_vela else t["other_bar_alt"]
            lines.append(f'    <rect x="{bar_x}" y="{ry + 18}" width="{w}" height="10" rx="3" fill="{fill}" />')

        val_cls = "mono val-win" if is_vela else "mono val"
        sub_cls = "mono sub-win" if is_vela else "mono sub"
        d_txt = _short_metric_text(d_metric, " MB", prec=1) if _is_plottable(d_metric) else _short_metric_text(d_metric)
        m_txt = _short_metric_text(m_metric, " MiB", prec=0) if _is_plottable(m_metric) else _short_metric_text(m_metric)
        c_txt = _short_metric_text(cpu_metric, "%", prec=1) if _is_plottable(cpu_metric) else _short_metric_text(cpu_metric)
        lines.append(f'    <text x="{val_x}" y="{ry + 13}" class="{val_cls}">{_esc(d_txt)}</text>')
        lines.append(f'    <text x="{val_x}" y="{ry + 27}" class="{sub_cls}">{_esc(f"{m_txt} · {c_txt}")}</text>')

    # Legend
    ly = py + 292
    lines.append(f'    <rect x="{px + 146}" y="{ly - 8}" width="10" height="8" rx="2" fill="{t["vela_bar"]}" />')
    lines.append(f'    <text x="{px + 161}" y="{ly}" class="font axis">装后体积 (MB)</text>')
    lines.append(f'    <rect x="{px + 266}" y="{ly - 8}" width="10" height="8" rx="2" fill="{t["vela_bar_alt"]}" />')
    lines.append(f'    <text x="{px + 281}" y="{ly}" class="font axis">空载内存 Private WS (MiB) · 60s CPU</text>')
    lines.append("  </g>")


def _render_panel_network(
    lines: list[str],
    t: dict[str, str],
    candidates: tuple[schema.CandidateResult, ...],
    *,
    panel_id: str,
    title: str,
    scale_hint: str,
    slot: str,
    axis_max: float,
    ticks: tuple[int, ...],
    px: int,
    py: int,
    pw: int,
    ph: int,
) -> None:
    lines.append(f'  <g id="{panel_id}">')
    lines.append(
        f'    <rect x="{px}" y="{py}" width="{pw}" height="{ph}" rx="12" '
        f'fill="{t["card_bg"]}" stroke="{t["card_stroke"]}" stroke-width="1.2" />'
    )
    lines.append(f'    <text x="{px + 18}" y="{py + 25}" class="font sec">{_esc(title)}</text>')
    lines.append(
        f'    <text x="{px + pw - 18}" y="{py + 25}" text-anchor="end" class="font axis">{_esc(scale_hint)}</text>'
    )
    lines.append(f'    <line x1="{px + 16}" y1="{py + 36}" x2="{px + pw - 16}" y2="{py + 36}" stroke="{t["divider"]}" stroke-width="1" />')

    bar_x = px + 146
    bar_w = 224
    val_x = px + 382

    # Vertical gridlines
    for tick in ticks:
        gx = bar_x + round((tick / axis_max) * bar_w)
        stroke = t["grid_strong"] if tick in (0, int(axis_max)) else t["grid"]
        dash = "" if tick == 0 else ' stroke-dasharray="3 3"'
        lines.append(
            f'    <line x1="{gx}" y1="{py + 46}" x2="{gx}" y2="{py + 272}" '
            f'stroke="{stroke}" stroke-width="1"{dash} />'
        )

    for idx, cand in enumerate(candidates[:5]):
        ry = py + 50 + idx * 45
        is_vela = cand.id == "vela"
        if is_vela:
            lines.append(
                f'    <rect x="{px + 10}" y="{ry - 4}" width="{pw - 20}" height="38" rx="7" '
                f'fill="{t["vela_row_bg"]}" stroke="{t["vela_row_stroke"]}" stroke-width="1" />'
            )
        lbl_cls = "font row-lbl-win" if is_vela else "font row-lbl"
        lines.append(f'    <text x="{px + 18}" y="{ry + 19}" class="{lbl_cls}">{_esc(_row_label(cand))}</text>')

        net: schema.NetworkPerfMetrics = getattr(cand, slot)
        fps_m = net.steady_fps
        ff_m = net.first_frame_ms
        if _is_plottable(fps_m):
            assert fps_m.value is not None
            lines.append(f'    <rect x="{bar_x}" y="{ry + 6}" width="{bar_w}" height="18" rx="4" fill="{t["track"]}" />')
            w = max(4, min(bar_w, round((fps_m.value / axis_max) * bar_w)))
            fill = t["vela_bar"] if is_vela else t["other_bar"]
            if fps_m.status == "reference" and not is_vela:
                fill = t["other_bar_alt"]
            lines.append(f'    <rect x="{bar_x}" y="{ry + 6}" width="{w}" height="18" rx="4" fill="{fill}" />')
            primary_txt = f"{fps_m.value:.1f} fps" + ("*" if fps_m.status == "reference" else "")
            val_cls = "mono val-win" if is_vela else "mono val"
            lines.append(f'    <text x="{val_x}" y="{ry + 13}" class="{val_cls}">{_esc(primary_txt)}</text>')
        else:
            tag = "manual" if fps_m.status == "manual" else "N/A"
            lines.append(
                f'    <rect x="{bar_x}" y="{ry + 6}" width="{bar_w}" height="18" rx="4" '
                f'fill="{t["na_bg"]}" stroke="{t["na_stroke"]}" stroke-width="1" stroke-dasharray="4 3" />'
            )
            lines.append(
                f'    <text x="{bar_x + bar_w // 2}" y="{ry + 19}" text-anchor="middle" '
                f'class="mono axis">{_esc(tag)}</text>'
            )
            lines.append(f'    <text x="{val_x}" y="{ry + 13}" class="mono na-val">{_esc(tag)}</text>')

        sub_cls = "mono sub-win" if is_vela else "mono sub"
        ff_txt = f"1st {_short_metric_text(ff_m, 'ms', prec=0)}"
        if slot == "lan":
            tail = f"p50 {_short_metric_text(net.e2e_latency_p50_ms, 'ms', prec=1)}"
        else:
            tail = f"drop {_short_metric_text(net.drop_pct, '%', prec=1)}"
        lines.append(f'    <text x="{val_x}" y="{ry + 27}" class="{sub_cls}">{_esc(f"{ff_txt} · {tail}")}</text>')

    for tick in ticks:
        gx = bar_x + round((tick / axis_max) * bar_w)
        lines.append(
            f'    <text x="{gx}" y="{py + 292}" text-anchor="middle" class="mono axis">{tick} fps</text>'
        )
    lines.append("  </g>")


def _render_panel_matrix(
    lines: list[str],
    t: dict[str, str],
    candidates: tuple[schema.CandidateResult, ...],
    px: int,
    py: int,
    pw: int,
    ph: int,
) -> None:
    lines.append('  <g id="panel-matrix">')
    lines.append(
        f'    <rect x="{px}" y="{py}" width="{pw}" height="{ph}" rx="12" '
        f'fill="{t["card_bg"]}" stroke="{t["card_stroke"]}" stroke-width="1.2" />'
    )
    lines.append(f'    <text x="{px + 18}" y="{py + 25}" class="font sec">4. 核心能力与开源合规矩阵</text>')
    lines.append(
        f'    <text x="{px + pw - 18}" y="{py + 25}" text-anchor="end" class="font axis">实装协议与公开特性</text>'
    )
    lines.append(f'    <line x1="{px + 16}" y1="{py + 36}" x2="{px + pw - 16}" y2="{py + 36}" stroke="{t["divider"]}" stroke-width="1" />')

    shown = candidates[:5]
    col_start = px + 146
    col_area_w = pw - 162
    col_w = col_area_w / max(1, len(shown))

    # Column headers
    lines.append(f'    <text x="{px + 18}" y="{py + 58}" class="font mat-hdr">能力项</text>')
    for idx, cand in enumerate(shown):
        cx = col_start + idx * col_w + col_w / 2.0
        cls = "font mat-hdr-win" if cand.id == "vela" else "font mat-hdr"
        hdr = _truncate(schema.CANDIDATE_SHORT_LABELS.get(cand.id, cand.display_name), 10)
        lines.append(f'    <text x="{cx:.1f}" y="{py + 58}" text-anchor="middle" class="{cls}">{_esc(hdr)}</text>')

    lines.append(f'    <line x1="{px + 16}" y1="{py + 68}" x2="{px + pw - 16}" y2="{py + 68}" stroke="{t["divider"]}" stroke-width="1" />')

    for r_idx, key in enumerate(schema.FEATURE_KEYS):
        ry = py + 82 + r_idx * 42
        if r_idx % 2 == 1:
            lines.append(
                f'    <rect x="{px + 12}" y="{ry - 6}" width="{pw - 24}" height="34" rx="6" '
                f'fill="{t["track"]}" opacity="0.45" />'
            )
        lines.append(
            f'    <text x="{px + 18}" y="{ry + 15}" class="font row-lbl">{_esc(_MATRIX_FEATURE_LABELS[key])}</text>'
        )
        for c_idx, cand in enumerate(shown):
            entry = cand.features[key]
            cx = col_start + c_idx * col_w + col_w / 2.0
            pill_w = min(68.0, col_w - 8.0)
            pill_x = cx - pill_w / 2.0
            if entry.status == "yes":
                bg, stroke, fg = t["pill_yes_bg"], t["pill_yes_stroke"], t["pill_yes_text"]
            elif entry.status == "partial":
                bg, stroke, fg = t["pill_part_bg"], t["pill_part_stroke"], t["pill_part_text"]
            else:
                bg, stroke, fg = t["pill_no_bg"], t["pill_no_stroke"], t["pill_no_text"]
            tag = _truncate(entry.short_tag or entry.status.upper(), 10)
            lines.append(
                f'    <rect x="{pill_x:.1f}" y="{ry}" width="{pill_w:.1f}" height="22" rx="11" '
                f'fill="{bg}" stroke="{stroke}" stroke-width="1" />'
            )
            lines.append(
                f'    <text x="{cx:.1f}" y="{ry + 15}" text-anchor="middle" fill="{fg}" class="mono pill">{_esc(tag)}</text>'
            )

    lines.append(
        f'    <text x="{px + 18}" y="{py + 292}" class="font axis">绿: 原生支持 / 开源 · 琥珀: 需额外驱动或付费/限条件 · 灰: 无或闭源</text>'
    )
    lines.append("  </g>")


def render_svg(
    run: schema.ShootoutRun,
    theme: str = "dark",
    *,
    manifest_digest: str = "",
) -> str:
    """Render a dual-theme 4-panel shootout SVG string."""
    if theme not in THEMES:
        raise ValueError(f"Unknown theme {theme!r}; expected {tuple(THEMES)}")
    t = THEMES[theme]
    font_stack = (
        '-apple-system, BlinkMacSystemFont, "PingFang SC", "Hiragino Sans GB", '
        '"Microsoft YaHei", "Noto Sans CJK SC", "Segoe UI", Roboto, Helvetica, Arial, sans-serif'
    )
    mono_stack = 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace'

    badge_text = (
        f"{run.vela_version} · DEMO DATA"
        if run.synthetic
        else (f"{run.vela_version} · SHA256 Verified" if manifest_digest else f"{run.vela_version} · Shootout")
    )
    b_bg = t["demo_bg"] if run.synthetic else t["badge_bg"]
    b_stroke = t["demo_stroke"] if run.synthetic else t["badge_stroke"]
    b_text = t["demo_text"] if run.synthetic else t["badge_text"]

    title = f"Vela {run.vela_version} 同网同机横评总览"
    subtitle = (
        "Mac ↔ Windows 11 同机实测框架 · Vela vs RustDesk / Moonlight+Sunshine / Parsec / 连连控"
    )
    if run.synthetic:
        subtitle += " (合成示例预览，非实测数据)"

    env = run.environment
    client_desc = (
        env.client_os
        if (not env.client_chip or env.client_chip.lower() in env.client_os.lower())
        else f"{env.client_os} ({env.client_chip})"
    )
    foot_line1 = (
        f"测试环境：{env.host_os} ({env.host_cpu} / {env.host_gpu}) ↔ "
        f"{client_desc} · {env.network_link} · {env.resolution}@{env.refresh_hz}Hz"
    )
    digest_note = f"SHA256SUMS {manifest_digest[:12]}" if manifest_digest else f"Run {run.run_id}"
    foot_line2 = (
        f"口径声明：N/A / manual 表示无法自动采集或待实拍项，绝不伪造数据；* 表示可复现传输层或公开参考基线。{digest_note}"
    )

    lines: list[str] = [
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {CANVAS_W} {CANVAS_H}" '
        f'width="{CANVAS_W}" height="{CANVAS_H}" role="img" '
        f'aria-label="{_esc(title)} ({theme})">',
        "  <style>",
        f"    .font {{ font-family: {font_stack}; }}",
        f"    .mono {{ font-family: {mono_stack}; }}",
        f'    .title {{ font-size: 21px; font-weight: 700; fill: {t["text"]}; }}',
        f'    .subtitle {{ font-size: 12px; fill: {t["text_muted"]}; }}',
        f'    .badge {{ font-size: 11px; font-weight: 700; fill: {b_text}; }}',
        f'    .sec {{ font-size: 12.2px; font-weight: 700; fill: {t["text"]}; }}',
        f'    .axis {{ font-size: 9.8px; fill: {t["text_muted"]}; }}',
        f'    .row-lbl {{ font-size: 11.4px; font-weight: 600; fill: {t["text"]}; }}',
        f'    .row-lbl-win {{ font-size: 11.6px; font-weight: 700; fill: {t["vela_text"]}; }}',
        f'    .val {{ font-size: 11px; font-weight: 700; fill: {t["text"]}; }}',
        f'    .val-win {{ font-size: 11.2px; font-weight: 700; fill: {t["vela_text"]}; }}',
        f'    .na-val {{ font-size: 10.6px; font-weight: 600; fill: {t["na_text"]}; }}',
        f'    .sub {{ font-size: 9.3px; fill: {t["text_muted"]}; }}',
        f'    .sub-win {{ font-size: 9.3px; font-weight: 600; fill: {t["vela_sub"]}; }}',
        f'    .mat-hdr {{ font-size: 10px; font-weight: 700; fill: {t["text_muted"]}; }}',
        f'    .mat-hdr-win {{ font-size: 10.2px; font-weight: 700; fill: {t["vela_text"]}; }}',
        f'    .pill {{ font-size: 9.4px; font-weight: 700; }}',
        f'    .foot {{ font-size: 9.8px; fill: {t["text_muted"]}; }}',
        "  </style>",
        "",
        f'  <rect x="0" y="0" width="{CANVAS_W}" height="{CANVAS_H}" rx="16" fill="{t["bg"]}" />',
        f'  <rect x="12" y="12" width="{CANVAS_W - 24}" height="{CANVAS_H - 24}" rx="14" '
        f'fill="{t["bg"]}" stroke="{t["frame_stroke"]}" stroke-width="1.2" />',
        "",
        '  <g id="header">',
        f'    <text x="36" y="48" class="font title">{_esc(title)}</text>',
        f'    <text x="36" y="70" class="font subtitle">{_esc(subtitle)}</text>',
        f'    <rect x="928" y="30" width="236" height="30" rx="15" '
        f'fill="{b_bg}" stroke="{b_stroke}" stroke-width="1.2" />',
        f'    <text x="1046" y="49" text-anchor="middle" class="mono badge">{_esc(badge_text)}</text>',
        f'    <line x1="36" y1="88" x2="{CANVAS_W - 36}" y2="88" stroke="{t["divider"]}" stroke-width="1" />',
        "  </g>",
        "",
    ]

    _render_panel_footprint(lines, t, run.candidates, px=36, py=106, pw=554, ph=310)
    _render_panel_network(
        lines,
        t,
        run.candidates,
        panel_id="panel-lan",
        title="2. 局域网 1080p/120Hz 稳态帧率与延迟",
        scale_hint="120 fps 目标 · 越高越流畅",
        slot="lan",
        axis_max=120.0,
        ticks=(0, 30, 60, 90, 120),
        px=610,
        py=106,
        pw=554,
        ph=310,
    )
    _render_panel_network(
        lines,
        t,
        run.candidates,
        panel_id="panel-weaknet",
        title="3. 弱网受控损伤 (5Mbps / 100ms / 3%)",
        scale_hint="60 fps 目标 · 越高越抗丢包",
        slot="weaknet",
        axis_max=60.0,
        ticks=(0, 15, 30, 45, 60),
        px=36,
        py=434,
        pw=554,
        ph=310,
    )
    _render_panel_matrix(lines, t, run.candidates, px=610, py=434, pw=554, ph=310)

    lines.extend(
        [
            "",
            '  <g id="footer">',
            f'    <line x1="36" y1="758" x2="{CANVAS_W - 36}" y2="758" stroke="{t["divider"]}" stroke-width="1" />',
            f'    <text x="36" y="777" class="font foot">{_esc(_truncate(foot_line1, 180))}</text>',
            f'    <text x="36" y="794" class="font foot">{_esc(_truncate(foot_line2, 180))}</text>',
            "  </g>",
            "</svg>",
            "",
        ]
    )
    return "\n".join(lines)


def validate_svg(svg_text: str) -> list[str]:
    """Verify SVG is well-formed XML with 4 panels and zero unresolved placeholders."""
    issues: list[str] = []
    try:
        root = ET.fromstring(svg_text)
    except ET.ParseError as exc:
        return [f"invalid XML: {exc}"]

    if not root.tag.endswith("svg"):
        issues.append(f"unexpected root tag: {root.tag}")
    if root.attrib.get("viewBox") != f"0 0 {CANVAS_W} {CANVAS_H}":
        issues.append(f"unexpected viewBox: {root.attrib.get('viewBox')!r}")

    ids = {elem.attrib["id"] for elem in root.iter() if "id" in elem.attrib}
    for required in ("header", "panel-footprint", "panel-lan", "panel-weaknet", "panel-matrix", "footer"):
        if required not in ids:
            issues.append(f"missing required SVG group id: {required}")

    visible_text = " ".join(part for part in root.itertext() if part)
    for pattern in _FORBIDDEN_PLACEHOLDERS:
        if pattern.search(visible_text):
            issues.append(f"unresolved placeholder matched: {pattern.pattern}")

    issues.extend(schema.scan_text_for_privacy_issues(svg_text))
    return issues


def read_png_dimensions(png_path: Path) -> tuple[int, int]:
    data = png_path.read_bytes()
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"Invalid PNG header in {png_path}")
    width, height = struct.unpack(">II", data[16:24])
    return int(width), int(height)


def export_png(svg_path: Path, png_path: Path, *, scale: int = 2) -> tuple[int, int]:
    """Export SVG to PNG via `rsvg-convert` at `scale`x resolution and return (width, height)."""
    rsvg = shutil.which("rsvg-convert")
    if not rsvg:
        raise RuntimeError("rsvg-convert is required for PNG export (install librsvg)")
    png_path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [rsvg, "-z", str(scale), "-o", str(png_path), str(svg_path)],
        check=True,
    )
    return read_png_dimensions(png_path)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Render dual-theme 4-panel shootout SVG and 2x PNG.")
    parser.add_argument("--input", type=Path, help="ShootoutRun JSON input file.")
    parser.add_argument("--demo", action="store_true", help="Render clearly watermarked synthetic demo run.")
    parser.add_argument("--out-dir", type=Path, required=True, help="Output directory for SVG/PNG files.")
    parser.add_argument("--themes", default="dark,light", help="Comma-separated themes: dark,light.")
    parser.add_argument("--prefix", default="vela-shootout", help="Output filename prefix.")
    parser.add_argument("--scale", type=int, default=2, help="PNG scale factor (default: 2).")
    parser.add_argument("--skip-png", action="store_true", help="Emit SVG only without invoking rsvg-convert.")
    parser.add_argument("--manifest-digest", default="", help="Optional SHA256SUMS digest prefix for verified badge.")
    args = parser.parse_args(argv)

    if args.demo:
        run = schema.build_synthetic_demo_run()
    elif args.input:
        payload = json.loads(args.input.read_text(encoding="utf-8-sig"))
        run = schema.ShootoutRun.from_dict(payload)
    else:
        parser.error("Specify --input <run.json> or --demo.")

    args.out_dir.mkdir(parents=True, exist_ok=True)
    themes = [th.strip() for th in args.themes.split(",") if th.strip()]
    for th in themes:
        svg_text = render_svg(run, theme=th, manifest_digest=args.manifest_digest)
        issues = validate_svg(svg_text)
        if issues:
            print(f"[vela-bench] ERROR: SVG validation failed for theme={th}: {issues}", file=sys.stderr)
            return 1
        svg_path = args.out_dir / f"{args.prefix}-{th}.svg"
        svg_path.write_text(svg_text, encoding="utf-8")
        print(f"[vela-bench] Wrote {svg_path}")
        if not args.skip_png:
            png_path = args.out_dir / f"{args.prefix}-{th}-2x.png"
            w, h = export_png(svg_path, png_path, scale=args.scale)
            print(f"[vela-bench] Exported {png_path} ({w}x{h})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
