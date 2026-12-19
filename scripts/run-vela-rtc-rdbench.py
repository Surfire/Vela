#!/usr/bin/env python3
"""End-to-End Real Video-Bitstream + Encrypted QUIC + UDP Chaos Proxy + TailRemote rd-bench Harness.

Builds a genuine 22-second 4-stage `rd-bench` video stream (`01 Code` with scrolling + hard stop
windows for post-scroll SSIM, `02 UI` dark QP-pump + light scene cut, `03 3D` high-motion sphere,
`04 Texture` pan/zoom over `workload/texture.avif`) stamped with exact native `rd-bench` 36-cell
CRC-8 barcodes, encodes it with real `ffmpeg` H.264/HEVC (Annex-B, zero B-frames, real IPPP GOPs),
transmits every Access Unit at real wall-clock cadence through `rtc_rdbench_pipe` (real `VelaServer`
+ `VelaSession` encrypted QUIC + deterministic SplitMix64 bidirectional UDP Chaos Proxy enforcing
the RFC 9000 <= 1200 B floor), decodes ONLY received valid IPPP frames via real `ffmpeg` through a
causal low-latency VSync display compositor (holding on late/dropped frames and broken GOPs), and
analyzes the resulting viewer `.mp4` with TailRemote's unmodified `python3 -m rd_bench analyze` and
`python3 -m rd_bench compare`.
"""

from __future__ import annotations

import argparse
import collections
import dataclasses
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Optional

import numpy as np

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_RD_BENCH_DIR = Path(
    os.environ.get(
        "RD_BENCH_DIR",
        str(REPO_ROOT.parent / "rd-bench"),
    )
)


@dataclasses.dataclass(frozen=True)
class BenchProfile:
    key: str
    tool_label: str
    network_label: str
    mode: str  # "vela-rtc" | "legacy-stream"
    fps: int
    rtt_ms: int
    jitter_ms: float
    spike_interval_ms: int
    spike_ms: int
    loss_fwd: float
    loss_rev: float
    seed: int
    bitrate_kbps: int
    group: str  # "lan" | "wan"


PROFILES: list[BenchProfile] = [
    BenchProfile(
        key="lan_60",
        tool_label="Vela (LAN 60fps)",
        network_label="lan_2ms_0pct",
        mode="vela-rtc",
        fps=60,
        rtt_ms=2,
        jitter_ms=0.0,
        spike_interval_ms=0,
        spike_ms=0,
        loss_fwd=0.0,
        loss_rev=0.0,
        seed=0x5645_0001,
        bitrate_kbps=12_000,
        group="lan",
    ),
    BenchProfile(
        key="lan_120",
        tool_label="Vela (LAN 120fps)",
        network_label="lan_2ms_0pct_120fps",
        mode="vela-rtc",
        fps=120,
        rtt_ms=2,
        jitter_ms=0.0,
        spike_interval_ms=0,
        spike_ms=0,
        loss_fwd=0.0,
        loss_rev=0.0,
        seed=0x5645_0002,
        bitrate_kbps=18_000,
        group="lan",
    ),
    BenchProfile(
        key="5g_60ms",
        tool_label="Vela (vela-rtc 5G)",
        network_label="5g_60ms_jitter_0.5pct",
        mode="vela-rtc",
        fps=60,
        rtt_ms=60,
        jitter_ms=10.0,
        spike_interval_ms=500,
        spike_ms=50,
        loss_fwd=0.005,
        loss_rev=0.005,
        seed=0x5645_0003,
        bitrate_kbps=12_000,
        group="wan",
    ),
    BenchProfile(
        key="wan_150ms_1pct",
        tool_label="Vela (vela-rtc WAN 150ms)",
        network_label="wan_150ms_1pct",
        mode="vela-rtc",
        fps=60,
        rtt_ms=150,
        jitter_ms=4.0,
        spike_interval_ms=0,
        spike_ms=0,
        loss_fwd=0.01,
        loss_rev=0.01,
        seed=0x5645_0004,
        bitrate_kbps=12_000,
        group="wan",
    ),
    BenchProfile(
        key="eu240_2pct",
        tool_label="Vela (vela-rtc EU240 2%)",
        network_label="eu240_2pct",
        mode="vela-rtc",
        fps=60,
        rtt_ms=240,
        jitter_ms=6.0,
        spike_interval_ms=0,
        spike_ms=0,
        loss_fwd=0.02,
        loss_rev=0.02,
        seed=0x5645_0005,
        bitrate_kbps=12_000,
        group="wan",
    ),
    BenchProfile(
        key="eu240_3pct",
        tool_label="Vela (vela-rtc EU240 3%)",
        network_label="eu240_3pct",
        mode="vela-rtc",
        fps=60,
        rtt_ms=240,
        jitter_ms=6.0,
        spike_interval_ms=0,
        spike_ms=0,
        loss_fwd=0.03,
        loss_rev=0.02,
        seed=0x5645_0006,
        bitrate_kbps=12_000,
        group="wan",
    ),
    BenchProfile(
        key="eu240_2pct_legacy",
        tool_label="Vela Legacy (Stream-per-Frame EU240 2%)",
        network_label="eu240_2pct",
        mode="legacy-stream",
        fps=60,
        rtt_ms=240,
        jitter_ms=6.0,
        spike_interval_ms=0,
        spike_ms=0,
        loss_fwd=0.02,
        loss_rev=0.02,
        seed=0x5645_0005,  # Exact same chaos seed as eu240_2pct for A/B fairness!
        bitrate_kbps=12_000,
        group="wan",
    ),
]


def crc8(data: bytes) -> int:
    crc = 0
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = ((crc << 1) ^ 0x07) & 0xFF if (crc & 0x80) else (crc << 1) & 0xFF
    return crc


def encode_barcode_bits(mode_id: int, phase_id: int, frame_id: int) -> list[int]:
    """Exact match to rd_bench/barcode.py encode_bits()."""
    b0 = (0xA << 4) | ((mode_id & 0x3) << 2) | (phase_id & 0x3)
    b1 = (frame_id >> 8) & 0xFF
    b2 = frame_id & 0xFF
    b3 = crc8(bytes((b0, b1, b2)))
    bits = [0, 1]
    for byte in (b0, b1, b2, b3):
        for shift in range(7, -1, -1):
            bits.append((byte >> shift) & 1)
    bits.extend((1, 0))
    return bits


def find_cargo() -> str:
    found = shutil.which("cargo")
    if found:
        return found
    candidate = Path.home() / ".cargo" / "bin" / "cargo"
    if candidate.is_file():
        return str(candidate)
    raise RuntimeError("cargo binary not found in PATH or ~/.cargo/bin")


def build_rust_pipe(release: bool = True) -> Path:
    cargo = find_cargo()
    env = os.environ.copy()
    cargo_bin = str(Path(cargo).parent)
    if cargo_bin not in env.get("PATH", ""):
        env["PATH"] = f"{cargo_bin}:{env.get('PATH', '')}"
    cmd = [
        cargo,
        "build",
        "--manifest-path",
        str(REPO_ROOT / "core" / "Cargo.toml"),
        "-p",
        "vela-transport",
        "--example",
        "rtc_rdbench_pipe",
    ]
    if release:
        cmd.append("--release")
    print(f"[build] {' '.join(cmd)}", flush=True)
    subprocess.run(cmd, env=env, check=True)
    profile_dir = "release" if release else "debug"
    binary = REPO_ROOT / "core" / "target" / profile_dir / "examples" / "rtc_rdbench_pipe"
    if not binary.is_file():
        raise RuntimeError(f"Expected built example binary at {binary}")
    return binary


def load_natural_texture(rd_bench_dir: Path, width: int, height: int) -> np.ndarray:
    """Decode rd-bench's real workload/texture.avif via ffmpeg, or synthesize a crisp fallback."""
    tex_path = rd_bench_dir / "workload" / "texture.avif"
    tw = max(width * 2, 1920)
    th = max(height * 2, 1080)
    if tex_path.is_file():
        cmd = [
            "ffmpeg",
            "-v",
            "error",
            "-i",
            str(tex_path),
            "-vf",
            f"scale={tw}:{th}:flags=lanczos",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ]
        res = subprocess.run(cmd, capture_output=True)
        expected = tw * th * 3
        if res.returncode == 0 and len(res.stdout) >= expected:
            img = np.frombuffer(res.stdout[:expected], dtype=np.uint8).reshape((th, tw, 3))
            # Mirror-tile 2x2 so seamless pan/zoom stays high-entropy everywhere.
            top = np.concatenate([img, img[:, ::-1, :]], axis=1)
            return np.concatenate([top, top[::-1, :, :]], axis=0)
    # Deterministic high-frequency macro leaf-vein procedural fallback.
    yy, xx = np.mgrid[0:th, 0:tw].astype(np.float32)
    vein = np.sin(xx * 0.045 + np.sin(yy * 0.025) * 4.0) * 0.5 + 0.5
    fine = np.sin(xx * 0.21 - yy * 0.17) * np.cos(xx * 0.13 + yy * 0.29) * 0.5 + 0.5
    rng = np.random.default_rng(0x1EAF_7E1A)
    grain = rng.integers(0, 28, size=(th, tw, 1), dtype=np.uint8)
    r = np.clip((18 + vein * 42 + fine * 35), 0, 225).astype(np.uint8)
    g = np.clip((48 + vein * 115 + fine * 65), 0, 225).astype(np.uint8)
    b = np.clip((26 + vein * 48 + fine * 30), 0, 225).astype(np.uint8)
    base = np.stack([r, g, b], axis=-1) + grain
    top = np.concatenate([base, base[:, ::-1, :]], axis=1)
    return np.concatenate([top, top[::-1, :, :]], axis=0)


class RdBenchWorkloadRenderer:
    """Fast vectorized 4-stage rd-bench workload renderer matching workload/index.html."""

    def __init__(self, width: int, height: int, rd_bench_dir: Path) -> None:
        self.w = width
        self.h = height
        self.band_h = max(24, round(height * 0.032))
        self.top_y = self.band_h + 4
        self.body_h = height - self.top_y

        # Precompute 36 barcode cell horizontal spans matching workload/index.html.
        cell_w = width / 36.0
        self.cell_spans = [
            (int(math.floor(i * cell_w)), min(width, int(math.floor(i * cell_w)) + int(math.ceil(cell_w))))
            for i in range(36)
        ]

        # Pre-render Stage 0 assets: tall crisp code block + static chroma/gradient sidebar.
        self.side_w = min(int(round(width * 0.36)), max(int(round(340 * width / 1920)), int(round(width * 0.31))))
        self.code_w = width - self.side_w - 16
        self.code_tile_h = max(height * 4, 2880)
        self.code_strip = self._build_code_strip(self.code_w, self.code_tile_h)
        self.chroma_sidebar = self._build_chroma_sidebar(width - self.code_w, self.body_h)

        # Pre-render Stage 1 assets: dark IDE left static pane + light document scene-cut left pane.
        self.ui_dark_left_w = int(width * 0.60)
        self.ui_dark_base = self._build_ui_dark_base(width, self.body_h, self.ui_dark_left_w)
        self.ui_light_left_w = int(width * 0.54)
        self.ui_light_base = self._build_ui_light_base(width, self.body_h, self.ui_light_left_w)
        self.log_strip = self._build_log_strip(width - self.ui_dark_left_w - 24, max(height * 2, 1440))

        # Precompute normalized coordinates for Stage 2 (3D spiky orb + racing perspective grid).
        yy, xx = np.mgrid[0:self.body_h, 0:width].astype(np.float32)
        self.nx = (xx / float(width)) * 2.0 - 1.0
        self.ny = (yy / float(self.body_h)) * 2.0 - 1.0
        self.px = xx.astype(np.int32)
        self.py = yy.astype(np.int32)

        # Preload real macro leaf-vein texture for Stage 3.
        self.nat_tex = load_natural_texture(rd_bench_dir, width, height)

        # Reusable frame buffer.
        self.buf = np.zeros((height, width, 3), dtype=np.uint8)

    @staticmethod
    def _build_code_strip(w: int, h: int) -> np.ndarray:
        canvas = np.full((h, w, 3), (13, 17, 23), dtype=np.uint8)
        gutter_w = max(48, w // 14)
        canvas[:, :gutter_w] = (22, 27, 34)
        canvas[:, gutter_w : gutter_w + 1] = (48, 54, 61)
        palette = np.array(
            [
                [255, 123, 114],
                [121, 192, 255],
                [210, 168, 255],
                [165, 214, 255],
                [126, 231, 135],
                [255, 166, 87],
                [230, 237, 243],
                [139, 148, 158],
            ],
            dtype=np.uint8,
        )
        rng = np.random.default_rng(0xC0DE_5C80)
        line_h = 20
        glyph_h = 11
        for row_idx, y in enumerate(range(4, h - line_h, line_h)):
            # Sharp line-number glyphs in gutter (1px/2px crisp micro-strokes).
            gx = 10
            for d in range(4):
                pat = (row_idx >> (d * 2)) & 0xF
                for sub_y in range(0, glyph_h, 2):
                    if ((pat + sub_y) & 1) == 0:
                        canvas[y + sub_y : y + sub_y + 2, gx + d * 7 : gx + d * 7 + 5] = (110, 118, 129)
            # Crisp syntax-highlighted code tokens with sub-glyph high-frequency detail.
            indent = int(rng.integers(0, 5)) * 18
            x = gutter_w + 14 + indent
            n_tokens = int(rng.integers(4, 12))
            for tok in range(n_tokens):
                col = palette[(row_idx + tok) % len(palette)]
                tw = int(rng.integers(24, 96))
                if x + tw >= w - 16:
                    break
                # Draw sharp character cells (5px char + 2px spacing with vertical/horizontal stems)
                for cx in range(x, x + tw, 7):
                    h_mask = int(rng.integers(1, 31))
                    canvas[y + 1 : y + glyph_h - 1, cx : min(w - 4, cx + 2)] = col
                    if h_mask & 1:
                        canvas[y + 1 : y + 3, cx : min(w - 4, cx + 5)] = col
                    if h_mask & 2:
                        canvas[y + 5 : y + 7, cx : min(w - 4, cx + 5)] = col
                    if h_mask & 4:
                        canvas[y + glyph_h - 3 : y + glyph_h - 1, cx : min(w - 4, cx + 5)] = col
                    if h_mask & 8:
                        canvas[y + 2 : y + glyph_h - 1, min(w - 4, cx + 3) : min(w - 2, cx + 5)] = col
                x += tw + 10
        return canvas

    @staticmethod
    def _build_chroma_sidebar(w: int, h: int) -> np.ndarray:
        side = np.full((h, w, 3), (11, 15, 23), dtype=np.uint8)
        pad = 14
        side[:2, :] = (48, 54, 61)
        side[-2:, :] = (48, 54, 61)
        side[:, :2] = (48, 54, 61)
        side[:, -2:] = (48, 54, 61)
        iw = max(32, w - pad * 2)
        y = pad
        # Red-on-Blue 4:4:4 chroma swatch
        sh = max(44, h // 9)
        side[y : y + sh, pad : pad + iw] = (10, 28, 68)
        for ry in range(y + 8, y + sh - 8, 12):
            for rx in range(pad + 10, pad + iw - 14, 9):
                side[ry : ry + 6, rx : rx + 2] = (255, 45, 85)
                side[ry : ry + 2, rx : rx + 6] = (255, 45, 85)
        y += sh + 12
        # Blue-on-Red 4:4:4 chroma swatch
        side[y : y + sh, pad : pad + iw] = (74, 14, 28)
        for ry in range(y + 8, y + sh - 8, 12):
            for rx in range(pad + 10, pad + iw - 14, 9):
                side[ry : ry + 6, rx : rx + 2] = (56, 189, 248)
                side[ry + 4 : ry + 6, rx : rx + 6] = (56, 189, 248)
        y += sh + 16
        # 1px R/G and M/C checkerboards (4:2:0 detector)
        gh = max(56, h // 6)
        hw = max(16, (iw - 10) // 2)
        yy, xx = np.mgrid[0:gh, 0:hw]
        chk = ((xx + yy) & 1) == 0
        rg = np.empty((gh, hw, 3), dtype=np.uint8)
        rg[chk] = (255, 23, 68)
        rg[~chk] = (0, 230, 118)
        mc = np.empty((gh, hw, 3), dtype=np.uint8)
        mc[chk] = (255, 0, 255)
        mc[~chk] = (0, 255, 255)
        if y + gh < h - pad:
            side[y : y + gh, pad : pad + hw] = rg
            side[y : y + gh, pad + hw + 10 : pad + hw * 2 + 10] = mc
        y += gh + 18
        # 8-bit dark gradient ramp (banding probe)
        ramp_h = max(48, h // 7)
        if y + ramp_h < h - pad:
            xs = np.linspace(0.0, 1.0, iw, dtype=np.float32)
            r = (13 + xs * 24).astype(np.uint8)
            g = (17 + xs * 30).astype(np.uint8)
            b = (23 + xs * 42).astype(np.uint8)
            side[y : y + ramp_h, pad : pad + iw, 0] = r[None, :]
            side[y : y + ramp_h, pad : pad + iw, 1] = g[None, :]
            side[y : y + ramp_h, pad : pad + iw, 2] = b[None, :]
        y += ramp_h + 18
        # 1px vertical & horizontal hairline bars
        bar_h = min(44, max(16, h - y - pad))
        if bar_h >= 16:
            side[y : y + bar_h, pad : pad + hw] = 0
            side[y : y + bar_h, pad : pad + hw : 2] = 255
            side[y : y + bar_h, pad + hw + 10 : pad + hw * 2 + 10] = 0
            side[y : y + bar_h : 2, pad + hw + 10 : pad + hw * 2 + 10] = 255
        return side

    def _build_ui_dark_base(self, w: int, h: int, left_w: int) -> np.ndarray:
        img = np.full((h, w, 3), (13, 17, 23), dtype=np.uint8)
        # Static IDE code reference on the left 60%
        img[:, :left_w] = self.code_strip[:h, :left_w]
        img[:, left_w : left_w + 2] = (48, 54, 61)
        return img

    @staticmethod
    def _build_ui_light_base(w: int, h: int, left_w: int) -> np.ndarray:
        # Bright light-mode technical document (dark-to-light scene cut)
        img = np.full((h, w, 3), (244, 246, 248), dtype=np.uint8)
        pad = 20
        img[pad : h - pad, pad : left_w - pad] = (255, 255, 255)
        img[pad : pad + 2, pad : left_w - pad] = (203, 213, 225)
        img[h - pad - 2 : h - pad, pad : left_w - pad] = (203, 213, 225)
        img[pad : h - pad, pad : pad + 2] = (203, 213, 225)
        img[pad : h - pad, left_w - pad - 2 : left_w - pad] = (203, 213, 225)
        # High-contrast dark ink typography blocks + crisp 1px table grid
        rng = np.random.default_rng(0xD0C5_1167)
        for y in range(pad + 24, h - pad - 24, 18):
            line_len = int(rng.integers((left_w - pad * 3) // 2, left_w - pad * 3))
            for x in range(pad + 24, pad + 24 + line_len, 7):
                img[y : y + 8, x : x + 2] = (17, 24, 39)
                img[y : y + 2, x : x + 5] = (17, 24, 39)
                img[y + 6 : y + 8, x : x + 5] = (17, 24, 39)
        return img

    @staticmethod
    def _build_log_strip(w: int, h: int) -> np.ndarray:
        strip = np.full((h, w, 3), (11, 15, 23), dtype=np.uint8)
        tag_colors = np.array(
            [
                [56, 189, 248],
                [244, 114, 182],
                [16, 185, 129],
                [251, 191, 36],
                [167, 139, 250],
                [251, 113, 133],
            ],
            dtype=np.uint8,
        )
        rng = np.random.default_rng(0x1065_F00D)
        for row, y in enumerate(range(4, h - 18, 18)):
            strip[y : y + 8, 8:42:5] = (110, 118, 129)
            strip[y : y + 8, 52:88:4] = tag_colors[row % len(tag_colors)]
            end_x = int(rng.integers(max(120, w // 2), max(124, w - 12)))
            for x in range(98, end_x, 6):
                strip[y : y + 7, x : x + 2] = (174, 183, 194)
                strip[y + 3 : y + 5, x : x + 4] = (174, 183, 194)
        return strip

    def render_frame(self, elapsed_sec: float, frame_id: int) -> tuple[np.ndarray, int, int]:
        """Render one RGB24 frame and return (rgb_view, mode_id, phase_id)."""
        t = elapsed_sec % 22.0
        if t < 7.0:
            mode_id = 0
            local_sec = t
            phase_id = self._draw_code_scroll(local_sec, frame_id)
        elif t < 12.0:
            mode_id = 1
            local_sec = t - 7.0
            phase_id = self._draw_ui_motion(local_sec, frame_id)
        elif t < 17.0:
            mode_id = 2
            local_sec = t - 12.0
            phase_id = self._draw_video_motion(local_sec, frame_id)
        else:
            mode_id = 3
            local_sec = t - 17.0
            phase_id = self._draw_natural_texture(local_sec, frame_id)

        self._stamp_barcode(mode_id, phase_id, frame_id & 0xFFFF)
        return self.buf, mode_id, phase_id

    def _stamp_barcode(self, mode_id: int, phase_id: int, frame_id: int) -> None:
        self.buf[: self.top_y, :, :] = 0
        bits = encode_barcode_bits(mode_id, phase_id, frame_id)
        for bit, (x0, x1) in zip(bits, self.cell_spans):
            if bit:
                self.buf[: self.band_h, x0:x1, :] = 255

    def _draw_code_scroll(self, local_sec: float, frame_id: int) -> int:
        cycle = local_sec % 3.5
        is_stopped = cycle >= 2.0
        cycle_idx = int(local_sec // 3.5)
        is_fast = (cycle_idx % 2) == 0
        base_dist = max(1200, int(round(self.h * 2.2)))
        fast_dist = int(round(base_dist * 2.2))
        cycle_dist = fast_dist if is_fast else base_dist
        u = min(1.0, cycle / 2.0)
        in_cycle_px = cycle_dist if is_stopped else int(round(cycle_dist * (u * u * (3.0 - 2.0 * u))))
        scroll_px = (cycle_idx // 2) * (fast_dist + base_dist) + (0 if is_fast else fast_dist) + in_cycle_px
        offset = scroll_px % (self.code_tile_h - self.body_h)

        body = self.buf[self.top_y :, :, :]
        body[:, : self.code_w] = self.code_strip[offset : offset + self.body_h, :]
        body[:, self.code_w :] = self.chroma_sidebar

        # Bottom-left 60-slot cadence sweeper (freezes on STOP hold windows so STOP is 100% static!)
        if not is_stopped:
            slot = frame_id % 60
            sw_y0 = self.body_h - 28
            sw_y1 = self.body_h - 10
            body[sw_y0:sw_y1, 16:256] = (14, 20, 32)
            sx = 20 + slot * 4
            body[sw_y0 + 2 : sw_y1 - 2, sx : sx + 3] = (34, 211, 238)
        return 1 if is_stopped else 0

    def _draw_ui_motion(self, local_sec: float, frame_id: int) -> int:
        cycle_sec = local_sec % 5.0
        is_light = cycle_sec >= 2.5
        body = self.buf[self.top_y :, :, :]

        if not is_light:
            body[:, :, :] = self.ui_dark_base
            rx0 = self.ui_dark_left_w + 12
            rw = self.w - rx0 - 12
            log_h = int(self.body_h * 0.44)
            log_off = int(local_sec * 180.0) % (self.log_strip.shape[0] - log_h)
            body[12 : 12 + log_h, rx0 : rx0 + rw] = self.log_strip[log_off : log_off + log_h, :rw]

            # Panning 1px diagonal grid in bottom-right pane
            gy0 = 24 + log_h
            gh = self.body_h - gy0 - 12
            if gh > 32 and rw > 32:
                ox = int(local_sec * 195.0)
                oy = int(local_sec * 152.0)
                pane = body[gy0 : gy0 + gh, rx0 : rx0 + rw]
                pane[:, :] = (9, 13, 20)
                px = self.px[:gh, :rw]
                py = self.py[:gh, :rw]
                grid = (((px + ox) & 31) == 0) | (((py + oy) & 31) == 0)
                diag = ((px + py + ox + oy) & 63) == 0
                pane[grid] = (31, 41, 55)
                pane[diag] = (56, 189, 248)
        else:
            body[:, :, :] = self.ui_light_base
            rx0 = self.ui_light_left_w + 12
            rw = self.w - rx0 - 12
            ox = int(local_sec * 165.0)
            oy = int(local_sec * 128.0)
            pane = body[20 : self.body_h - 20, rx0 : rx0 + rw]
            gh = pane.shape[0]
            pane[:, :] = (248, 250, 252)
            px = self.px[:gh, :rw]
            py = self.py[:gh, :rw]
            grid = (((px + ox) & 31) == 0) | (((py + oy) & 31) == 0)
            diag = ((px + py + ox + oy) & 63) == 0
            pane[grid] = (203, 213, 225)
            pane[diag] = (37, 99, 235)
            # Moving bright cards on light canvas
            shift_x = int(math.sin(local_sec * 3.4) * 28.0)
            cx0 = max(8, min(rw - 128, rw // 4 + shift_x))
            pane[24:110, cx0 : cx0 + 120] = (2, 132, 199)
            pane[28:106, cx0 + 4 : cx0 + 116] = (255, 255, 255)

        # Sweeper dot
        slot = frame_id % 60
        body[self.body_h - 20 : self.body_h - 8, 20 + slot * 4 : 23 + slot * 4] = (34, 211, 238)
        return 0

    def _draw_video_motion(self, local_sec: float, frame_id: int) -> int:
        body = self.buf[self.top_y :, :, :]
        cx = 0.35 * math.sin(local_sec * 4.8) + 0.08 * math.cos(local_sec * 10.2)
        cy = 0.28 * math.cos(local_sec * 3.9) + 0.06 * math.sin(local_sec * 8.7)
        dx = self.nx - cx
        dy = self.ny - cy
        r2 = dx * dx + dy * dy
        r = np.sqrt(r2 + 1e-6)
        ang = np.arctan2(dy, dx)

        # High-entropy animated gradient + spiky pulsating orb + racing grid
        spikes = 0.42 + 0.14 * np.sin(ang * 9.0 + local_sec * 7.5) * np.cos(r * 14.0 - local_sec * 6.0)
        in_orb = r < spikes
        wave_r = np.sin(self.nx * 3.8 + local_sec * 4.2 + r * 6.0)
        wave_g = np.cos(self.ny * 4.5 - local_sec * 3.7 + ang * 3.0)
        wave_b = np.sin((self.nx - self.ny) * 5.2 + local_sec * 5.1)

        red = ((wave_r * 0.5 + 0.5) * 165.0 + 35.0).astype(np.uint8)
        grn = ((wave_g * 0.5 + 0.5) * 155.0 + 35.0).astype(np.uint8)
        blu = ((wave_b * 0.5 + 0.5) * 185.0 + 40.0).astype(np.uint8)

        body[:, :, 0] = red
        body[:, :, 1] = grn
        body[:, :, 2] = blu

        # Faceted spiky orb highlight
        orb_shade = ((np.sin(dx * 22.0 + local_sec * 9.0) * np.cos(dy * 22.0 - local_sec * 8.0) * 0.5 + 0.5) * 240.0).astype(np.uint8)
        body[in_orb, 0] = np.maximum(body[in_orb, 0], orb_shade[in_orb])
        body[in_orb, 1] = (255 - orb_shade[in_orb] // 2)
        body[in_orb, 2] = ((orb_shade[in_orb] // 2) + 120).clip(0, 255)

        # Racing perspective horizontal & radial lines
        zp = int((local_sec * 240.0)) % 32
        horiz = ((self.py + zp) & 31) == 0
        body[horiz] = (56, 189, 248)

        slot = frame_id % 60
        body[self.body_h - 20 : self.body_h - 8, 20 + slot * 4 : 23 + slot * 4] = (255, 255, 255)
        return 0

    def _draw_natural_texture(self, local_sec: float, frame_id: int) -> int:
        c = local_sec % 5.0
        if c < 1.3:
            u = c / 1.3
            zoom = 0.65 + 0.55 * u * u * (3.0 - 2.0 * u)
            burst = 0.70 * (0.5 - 0.5 * math.cos(math.pi * u))
        elif c < 3.5:
            u = (c - 1.3) / 2.2
            zoom = 1.20 + 0.35 * u * u * (3.0 - 2.0 * u)
            burst = 0.70
        else:
            u = (c - 3.5) / 1.5
            e = 0.5 - 0.5 * math.cos(math.pi * u)
            zoom = 1.55 - 0.90 * e
            burst = 0.70 + 0.60 * e

        th, tw, _ = self.nat_tex.shape
        pan_phase = 0.24 * c + burst
        pan_x = int((pan_phase * 0.42 + 0.06 * math.sin(local_sec * 1.1)) * (tw * 0.5))
        pan_y = int((pan_phase * 0.31 + 0.05 * math.cos(local_sec * 0.9)) * (th * 0.5))

        span_w = max(64, int(self.w / zoom))
        span_h = max(64, int(self.body_h / zoom))
        xs = (np.linspace(pan_x, pan_x + span_w, self.w, endpoint=False).astype(np.int32)) % tw
        ys = (np.linspace(pan_y, pan_y + span_h, self.body_h, endpoint=False).astype(np.int32)) % th

        body = self.buf[self.top_y :, :, :]
        body[:, :, :] = self.nat_tex[ys[:, None], xs[None, :], :]

        slot = frame_id % 60
        body[self.body_h - 20 : self.body_h - 8, 20 + slot * 4 : 23 + slot * 4] = (16, 185, 129)
        return 0


def split_h264_annexb_access_units(data: bytes) -> list[tuple[int, int, bool]]:
    """Split Annex-B H.264 stream with AUDs (`00 00 00 01 09`) into (offset, length, is_keyframe)."""
    aud_marker = b"\x00\x00\x00\x01\x09"
    starts: list[int] = []
    pos = 0
    while True:
        idx = data.find(aud_marker, pos)
        if idx < 0:
            break
        starts.append(idx)
        pos = idx + len(aud_marker)
    if not starts:
        raise RuntimeError("No H.264 AUD markers (00 00 00 01 09) found in encoded bitstream")

    aus: list[tuple[int, int, bool]] = []
    for i, start in enumerate(starts):
        end = starts[i + 1] if i + 1 < len(starts) else len(data)
        au = data[start:end]
        # Scan NAL units in this AU for IDR slice (NAL unit type == 5).
        is_idr = False
        scan = 0
        while scan < len(au) - 4:
            sc4 = au.find(b"\x00\x00\x00\x01", scan)
            sc3 = au.find(b"\x00\x00\x01", scan)
            if sc4 >= 0 and (sc3 < 0 or sc4 <= sc3):
                nal_hdr_idx = sc4 + 4
                scan = nal_hdr_idx
            elif sc3 >= 0:
                nal_hdr_idx = sc3 + 3
                scan = nal_hdr_idx
            else:
                break
            if nal_hdr_idx < len(au):
                nal_type = au[nal_hdr_idx] & 0x1F
                if nal_type == 5:
                    is_idr = True
                    break
        aus.append((start, end - start, is_idr))
    return aus


def generate_encoded_source(
    cache_dir: Path,
    rd_bench_dir: Path,
    width: int,
    height: int,
    fps: int,
    duration_sec: float,
    bitrate_kbps: int,
    gop_override: int = 0,
) -> Path:
    """Generate (or reuse cached) 4-stage rd-bench H.264 Annex-B source + frame manifest."""
    cache_dir.mkdir(parents=True, exist_ok=True)
    gop = gop_override if gop_override > 0 else fps  # Default: 1.0s IPPP GOPs (60 @ 60fps, 120 @ 120fps)
    gop_suffix = f"_gop{gop}" if gop != fps else ""
    tag = f"src_{width}x{height}_{fps}fps_{int(round(duration_sec))}s_{bitrate_kbps}k_h264{gop_suffix}"
    manifest_path = cache_dir / f"{tag}.manifest.json"
    bitstream_path = cache_dir / f"{tag}.h264"
    if manifest_path.is_file() and bitstream_path.is_file():
        print(f"[source] Reusing cached encoded bitstream: {manifest_path.name}", flush=True)
        return manifest_path

    total_frames = int(round(duration_sec * fps))
    maxrate_kbps = int(round(bitrate_kbps * 1.45))
    bufsize_kbps = bitrate_kbps

    print(
        f"[source] Rendering {total_frames} frames ({width}x{height}@{fps}fps, {duration_sec:.1f}s) "
        f"and encoding real H.264 Annex-B ({bitrate_kbps} kbps, GOP={gop})...",
        flush=True,
    )
    t0 = time.monotonic()
    renderer = RdBenchWorkloadRenderer(width, height, rd_bench_dir)
    cmd = [
        "ffmpeg",
        "-y",
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{width}x{height}",
        "-r",
        str(fps),
        "-i",
        "-",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-tune",
        "zerolatency",
        "-pix_fmt",
        "yuv420p",
        "-bf",
        "0",
        "-g",
        str(gop),
        "-keyint_min",
        str(max(15, gop // 4)),
        "-b:v",
        f"{bitrate_kbps}k",
        "-maxrate",
        f"{maxrate_kbps}k",
        "-bufsize",
        f"{bufsize_kbps}k",
        "-x264-params",
        "repeat-headers=1:aud=1:bframes=0:scenecut=40",
        "-f",
        "h264",
        str(bitstream_path),
    ]
    with tempfile.TemporaryFile() as stderr_fh:
        proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stderr=stderr_fh)
        assert proc.stdin is not None
        try:
            for fid in range(total_frames):
                rgb, _, _ = renderer.render_frame(fid / float(fps), fid)
                proc.stdin.write(rgb.tobytes())
            proc.stdin.close()
            rc = proc.wait()
            stderr_fh.seek(0)
            stderr = stderr_fh.read().decode("utf-8", errors="replace")
            if rc != 0:
                raise RuntimeError(f"ffmpeg source encode failed (rc={rc}): {stderr}")
        except Exception:
            proc.kill()
            proc.wait()
            raise

    raw_bytes = bitstream_path.read_bytes()
    aus = split_h264_annexb_access_units(raw_bytes)
    if len(aus) != total_frames:
        raise RuntimeError(f"Expected {total_frames} H.264 Access Units, got {len(aus)}")
    if not aus[0][2]:
        raise RuntimeError("First encoded Access Unit is not an IDR keyframe")

    frames_meta: list[dict[str, Any]] = []
    gop_id = 0
    idr_sizes: list[int] = []
    p_sizes: list[int] = []
    for fid, (offset, length, is_idr) in enumerate(aus):
        if is_idr:
            gop_id += 1
            idr_sizes.append(length)
        else:
            p_sizes.append(length)
        frames_meta.append(
            {
                "frame_id": fid,
                "gop_id": gop_id,
                "pts_us": int(round(fid * 1_000_000.0 / float(fps))),
                "is_keyframe": is_idr,
                "byte_offset": offset,
                "byte_len": length,
            }
        )

    manifest = {
        "width": width,
        "height": height,
        "fps": float(fps),
        "duration_sec": duration_sec,
        "codec": "h264",
        "bitrate_kbps_target": bitrate_kbps,
        "actual_bitrate_kbps": round((len(raw_bytes) * 8.0) / (duration_sec * 1000.0), 1),
        "idr_count": len(idr_sizes),
        "avg_idr_bytes": int(round(sum(idr_sizes) / max(1, len(idr_sizes)))),
        "max_idr_bytes": max(idr_sizes) if idr_sizes else 0,
        "avg_p_bytes": int(round(sum(p_sizes) / max(1, len(p_sizes)))),
        "bitstream_path": str(bitstream_path),
        "frames": frames_meta,
    }
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    elapsed = time.monotonic() - t0
    print(
        f"[source] Ready in {elapsed:.1f}s: actual={manifest['actual_bitrate_kbps']} kbps, "
        f"IDRs={manifest['idr_count']} (avg {manifest['avg_idr_bytes']} B, max {manifest['max_idr_bytes']} B), "
        f"P-frames avg {manifest['avg_p_bytes']} B",
        flush=True,
    )
    return manifest_path


def reconstruct_viewer_mp4(
    run_dir: Path,
    width: int,
    height: int,
    fps: int,
    duration_sec: float,
    max_display_queue: int = 2,
) -> tuple[Path, dict[str, Any]]:
    """Decode ONLY valid received IPPP Annex-B frames and render at causal VSync display slots."""
    delivered_jsonl = run_dir / "delivered_frames.jsonl"
    delivered_annexb = run_dir / "delivered.annexb"
    decodable_annexb = run_dir / "decodable.annexb"
    viewer_mp4 = run_dir / "viewer.mp4"

    records: list[dict[str, Any]] = []
    with delivered_jsonl.open("r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line:
                records.append(json.loads(line))

    if not records:
        raise RuntimeError(f"No frames delivered in {delivered_jsonl}")

    # Strict hardware-decoder IPPP reference-chain gating:
    # A P-frame is decodable ONLY if every preceding frame in its GOP arrived intact.
    raw_delivered = delivered_annexb.read_bytes()
    decodable: list[dict[str, Any]] = []
    broken_gop_discarded = 0
    active_gop: Optional[int] = None
    last_decoded_fid: Optional[int] = None

    with decodable_annexb.open("wb") as out_fh:
        for rec in records:
            gop_id = int(rec["gop_id"])
            fid = int(rec["frame_id"])
            is_key = bool(rec["is_keyframe"])
            if is_key:
                active_gop = gop_id
                last_decoded_fid = fid
                valid = True
            elif active_gop == gop_id and last_decoded_fid is not None and fid == last_decoded_fid + 1:
                last_decoded_fid = fid
                valid = True
            else:
                broken_gop_discarded += 1
                valid = False

            if valid:
                off = int(rec["annexb_offset"])
                ln = int(rec["annexb_len"])
                out_fh.write(raw_delivered[off : off + ln])
                decodable.append(rec)

    if not decodable:
        raise RuntimeError("Zero decodable frames after IPPP GOP validation")

    # Strictly causal adaptive playout smoother mirroring Android's `AdaptivePlayoutPacer`:
    # - Zero-tax LAN invariant: peak jitter < 4ms -> present_wall_us == recv_wall_us, queue cap = 2.
    # - Jittery 5G/WAN: absorb burst arrivals (e.g. 50ms radio stalls releasing 4 frames in 2ms)
    #   via bounded playout smoothing (<= 65ms target delay, <= 80ms lookahead, 0.85 * dt spacing)
    #   and widen display queue to 5 slots so SurfaceFlinger-paced frames are not falsely dropped.
    dt_us = 1_000_000.0 / float(fps)
    jitter_thresh_us = 4_000.0
    max_playout_us = 65_000.0
    max_ahead_us = 80_000.0
    idle_reset_us = 250_000.0
    jitter_decay = 0.96
    last_arrival_us: Optional[float] = None
    last_pts_us: Optional[float] = None
    anchor_arrival_us = 0.0
    anchor_pts_us = 0.0
    last_sched_us = 0.0
    peak_jitter_us = 0.0
    any_jitter_active = False
    present_times_us: list[float] = []
    for rec in decodable:
        arr_us = float(rec["recv_wall_us"])
        pts_us = float(rec["pts_us"])
        if (
            last_arrival_us is None
            or last_pts_us is None
            or (arr_us - last_arrival_us) > idle_reset_us
            or (pts_us - last_pts_us) <= 0.0
            or (pts_us - last_pts_us) > idle_reset_us
        ):
            anchor_arrival_us = arr_us
            anchor_pts_us = pts_us
            last_sched_us = 0.0
            peak_jitter_us *= 0.5
            last_arrival_us = arr_us
            last_pts_us = pts_us
            present_times_us.append(arr_us)
            continue
        dt_arr = arr_us - last_arrival_us
        dt_pts = pts_us - last_pts_us
        excess = max(0.0, dt_arr - dt_pts)
        peak_jitter_us = min(max_playout_us, max(excess, peak_jitter_us * jitter_decay))
        last_arrival_us = arr_us
        last_pts_us = pts_us
        if peak_jitter_us < jitter_thresh_us:
            last_sched_us = arr_us
            present_times_us.append(arr_us)
            continue
        any_jitter_active = True
        playout_delay_us = min(max_playout_us, peak_jitter_us * 1.15)
        pts_target_us = anchor_arrival_us + (pts_us - anchor_pts_us) + playout_delay_us
        if pts_target_us < arr_us:
            anchor_arrival_us = arr_us - (pts_us - anchor_pts_us)
            pts_target_us = arr_us
        min_spaced_us = (last_sched_us + dt_us * 0.85) if last_sched_us > 0.0 else arr_us
        sched_us = min(arr_us + max_ahead_us, max(arr_us, pts_target_us, min_spaced_us))
        assert sched_us >= arr_us, f"non-causal playout timestamp: {sched_us} < {arr_us}"
        last_sched_us = sched_us
        present_times_us.append(sched_us)
    effective_display_queue = max(max_display_queue, 5) if any_jitter_active else max_display_queue

    # Stream real ffmpeg decode of decodable.annexb -> causal VSync compositor -> viewer.mp4.
    # Input `-r <fps>` + `-fps_mode passthrough` guarantees strict 1:1 AU-to-RGB frame decoding at
    # any FPS (60/120Hz) with zero DTS warnings or 25fps raw-H.264 resampling.
    dec_cmd = [
        "ffmpeg",
        "-v",
        "error",
        "-r",
        str(fps),
        "-f",
        "h264",
        "-i",
        str(decodable_annexb),
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-",
    ]
    enc_cmd = [
        "ffmpeg",
        "-y",
        "-v",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-s",
        f"{width}x{height}",
        "-r",
        str(fps),
        "-i",
        "-",
        "-c:v",
        "libx264",
        "-preset",
        "fast",
        "-crf",
        "14",
        "-pix_fmt",
        "yuv420p",
        str(viewer_mp4),
    ]

    frame_bytes = width * height * 3
    t_start_us = present_times_us[0] + 0.25 * dt_us
    t_end_us = max(
        present_times_us[-1] + dt_us,
        t_start_us + duration_sec * 1_000_000.0,
    )
    total_slots = max(1, int(math.ceil((t_end_us - t_start_us) / dt_us)))

    with tempfile.TemporaryFile() as dec_err_fh, tempfile.TemporaryFile() as enc_err_fh:
        dec_proc = subprocess.Popen(dec_cmd, stdout=subprocess.PIPE, stderr=dec_err_fh)
        enc_proc = subprocess.Popen(enc_cmd, stdin=subprocess.PIPE, stderr=enc_err_fh)
        assert dec_proc.stdout is not None and enc_proc.stdin is not None

        vsync_queue: collections.deque[bytes] = collections.deque()
        current_screen: Optional[bytes] = None
        next_rec_idx = 0
        decoded_rgb_count = 0
        vsync_dropped = 0
        vsync_held_slots = 0
        written_slots = 0

        try:
            for slot in range(total_slots):
                slot_t_us = t_start_us + slot * dt_us
                while (
                    next_rec_idx < len(decodable)
                    and present_times_us[next_rec_idx] <= slot_t_us
                ):
                    rgb = dec_proc.stdout.read(frame_bytes)
                    next_rec_idx += 1
                    if len(rgb) < frame_bytes:
                        break
                    decoded_rgb_count += 1
                    vsync_queue.append(rgb)
                    while len(vsync_queue) > effective_display_queue:
                        vsync_queue.popleft()
                        vsync_dropped += 1

                if vsync_queue:
                    current_screen = vsync_queue.popleft()
                else:
                    vsync_held_slots += 1

                if current_screen is not None:
                    enc_proc.stdin.write(current_screen)
                    written_slots += 1

            # Drain any trailing unread stdout so dec_proc exits cleanly without SIGPIPE.
            while dec_proc.stdout.read(frame_bytes):
                decoded_rgb_count += 1

            dec_proc.stdout.close()
            enc_proc.stdin.close()
            dec_rc = dec_proc.wait()
            enc_rc = enc_proc.wait()
            dec_err_fh.seek(0)
            enc_err_fh.seek(0)
            dec_err = dec_err_fh.read().decode("utf-8", errors="replace")
            enc_err = enc_err_fh.read().decode("utf-8", errors="replace")
            if dec_rc != 0:
                raise RuntimeError(f"ffmpeg decode of delivered Annex-B failed (rc={dec_rc}): {dec_err}")
            if enc_rc != 0:
                raise RuntimeError(f"ffmpeg viewer.mp4 encode failed (rc={enc_rc}): {enc_err}")
            if decoded_rgb_count != len(decodable):
                raise RuntimeError(
                    f"Decoded RGB frame count mismatch: expected {len(decodable)}, got {decoded_rgb_count}"
                )
        except Exception:
            dec_proc.kill()
            enc_proc.kill()
            dec_proc.wait()
            enc_proc.wait()
            raise

    decoder_stats = {
        "delivered_records": len(records),
        "decodable_ippp_frames": len(decodable),
        "broken_gop_discarded": broken_gop_discarded,
        "decoded_rgb_frames": decoded_rgb_count,
        "viewer_slots_written": written_slots,
        "vsync_queue_dropped": vsync_dropped,
        "vsync_held_slots": vsync_held_slots,
    }
    return viewer_mp4, decoder_stats


def run_unmodified_rd_bench_analyze(
    rd_bench_dir: Path,
    viewer_mp4: Path,
    tool_label: str,
    network_label: str,
    source_fps: int,
    out_json: Path,
) -> dict[str, Any]:
    """Run TailRemote's exact unmodified `python3 -m rd_bench analyze`."""
    env = os.environ.copy()
    existing_pp = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = f"{rd_bench_dir}:{existing_pp}" if existing_pp else str(rd_bench_dir)
    cmd = [
        sys.executable,
        "-m",
        "rd_bench",
        "analyze",
        str(viewer_mp4),
        "--tool",
        tool_label,
        "--network",
        network_label,
        "--source-fps",
        str(source_fps),
        "--out",
        str(out_json),
    ]
    res = subprocess.run(cmd, env=env, capture_output=True, text=True, check=True)
    if out_json.is_file():
        return json.loads(out_json.read_text(encoding="utf-8"))
    return json.loads(res.stdout)


def run_unmodified_rd_bench_compare(
    rd_bench_dir: Path,
    json_paths: list[Path],
    out_dir: Path,
) -> str:
    """Run TailRemote's exact unmodified `python3 -m rd_bench compare`."""
    env = os.environ.copy()
    existing_pp = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = f"{rd_bench_dir}:{existing_pp}" if existing_pp else str(rd_bench_dir)
    cmd = [
        sys.executable,
        "-m",
        "rd_bench",
        "compare",
        *[str(p) for p in json_paths],
        "--out-dir",
        str(out_dir),
    ]
    res = subprocess.run(cmd, env=env, capture_output=True, text=True, check=True)
    md_lines = [ln for ln in res.stdout.splitlines() if not ln.startswith("Wrote ")]
    return "\n".join(md_lines).strip()


def format_vela_detail_table(runs: list[dict[str, Any]]) -> str:
    lines = [
        "| Profile | Active Mode | Barcode % | Delivered FPS | Drop % | Interval p50/p95/p99 (ms) | Freezes (>200ms) | SSIM 0/500ms | E2E Transport p50/p95/p99 (ms) | FEC / NACK Rec | Broken GOP | Max UDP B |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for item in runs:
        rb = item["rd_bench"]
        tr = item["transport"]
        dec = item["decoder"]
        ov = rb["overall"]
        fc = ov["freeze_count"]
        ft = ov["freeze_total_ms"]
        freezes = f"{fc} ({ft:.0f} ms)" if fc else "0"
        samples = rb.get("post_scroll_clarity", {}).get("samples", {})
        s0 = samples.get("0ms", {}).get("ssim")
        s500 = samples.get("500ms", {}).get("ssim")
        ssim_str = f"{s0:.3f}->{s500:.3f}" if (s0 is not None and s500 is not None) else "-"
        lines.append(
            f"| **{item['profile']}** | `{tr['active_video_mode']}` | {rb['barcode_decode_rate_pct']:.1f}% | "
            f"{ov['delivered_fps']:.2f} | {ov['drop_pct']:.2f}% | "
            f"{ov['interval_p50_ms']:.1f}/{ov['interval_p95_ms']:.1f}/{ov['interval_p99_ms']:.1f} | "
            f"{freezes} | {ssim_str} | "
            f"{tr['transport_latency_p50_ms']:.1f}/{tr['transport_latency_p95_ms']:.1f}/{tr['transport_latency_p99_ms']:.1f} | "
            f"{tr['fec_recovered_frames']} / {tr['nack_recovered_frames']} | "
            f"{dec['broken_gop_discarded']} | {tr['max_udp_bytes']} |"
        )
    return "\n".join(lines) + "\n"


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Run real end-to-end encrypted QUIC + UDP Chaos Proxy + TailRemote rd-bench suite."
    )
    p.add_argument(
        "--out-dir",
        type=Path,
        default=Path(
            os.environ.get(
                "VELA_RDBENCH_OUT_DIR",
                str(Path(tempfile.gettempdir()) / "vela-rtc-rdbench-results"),
            )
        ),
        help="Output directory for artifacts, viewer recordings, and rd-bench JSON/Markdown reports",
    )
    p.add_argument(
        "--rd-bench-dir",
        type=Path,
        default=DEFAULT_RD_BENCH_DIR,
        help="Path to unmodified TailRemote rd-bench repository",
    )
    p.add_argument(
        "--profiles",
        default="all",
        help="Comma-separated profile keys or 'all' (available: " + ",".join(pr.key for pr in PROFILES) + ")",
    )
    p.add_argument("--width", type=int, default=1280, help="Source video width (default: 1280)")
    p.add_argument("--height", type=int, default=720, help="Source video height (default: 720)")
    p.add_argument(
        "--duration-sec",
        type=float,
        default=22.0,
        help="Source video duration in seconds (default: 22.0 matching full 4-stage rd-bench loop)",
    )
    p.add_argument(
        "--warmup-sec",
        type=float,
        default=2.0,
        help="Steady-state pre-measurement warmup seconds over the chaos link (default: 2.0)",
    )
    p.add_argument(
        "--gop",
        type=int,
        default=0,
        help="Optional encoder GOP length override (0 = default 1.0s / fps)",
    )
    p.add_argument("--debug", action="store_true", help="Build rtc_rdbench_pipe in debug mode instead of release")
    p.add_argument("--keep-videos", action="store_true", help="Keep intermediate delivered.annexb/decodable.annexb files")
    return p.parse_args()


def main() -> int:
    args = parse_args()
    if not (args.rd_bench_dir / "rd_bench" / "analyzer.py").is_file():
        raise SystemExit(f"rd-bench not found at {args.rd_bench_dir}; set --rd-bench-dir or RD_BENCH_DIR")

    if args.profiles == "all":
        selected = list(PROFILES)
    else:
        wanted = {k.strip() for k in args.profiles.split(",") if k.strip()}
        by_key = {pr.key: pr for pr in PROFILES}
        unknown = wanted - set(by_key)
        if unknown:
            raise SystemExit(f"Unknown profiles: {sorted(unknown)}")
        selected = [pr for pr in PROFILES if pr.key in wanted]

    out_dir = args.out_dir.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    source_cache = out_dir / "_source_cache"

    pipe_bin = build_rust_pipe(release=not args.debug)

    # Pre-build/cache real H.264 sources grouped by (fps, bitrate_kbps).
    manifest_cache: dict[tuple[int, int], Path] = {}
    for pr in selected:
        key = (pr.fps, pr.bitrate_kbps)
        if key not in manifest_cache:
            manifest_cache[key] = generate_encoded_source(
                cache_dir=source_cache,
                rd_bench_dir=args.rd_bench_dir,
                width=args.width,
                height=args.height,
                fps=pr.fps,
                duration_sec=args.duration_sec,
                bitrate_kbps=pr.bitrate_kbps,
                gop_override=args.gop,
            )

    all_runs: list[dict[str, Any]] = []
    lan_jsons: list[Path] = []
    wan_jsons: list[Path] = []

    for pr in selected:
        run_dir = out_dir / pr.key
        run_dir.mkdir(parents=True, exist_ok=True)
        manifest_path = manifest_cache[(pr.fps, pr.bitrate_kbps)]
        print(
            f"\n=== [{pr.key}] {pr.tool_label} | mode={pr.mode} fps={pr.fps} "
            f"rtt={pr.rtt_ms}ms jitter={pr.jitter_ms}ms loss={pr.loss_fwd*100:.1f}%/{pr.loss_rev*100:.1f}% ===",
            flush=True,
        )
        pipe_cmd = [
            str(pipe_bin),
            "--manifest",
            str(manifest_path),
            "--out-dir",
            str(run_dir),
            "--mode",
            pr.mode,
            "--rtt-ms",
            str(pr.rtt_ms),
            "--jitter-ms",
            str(pr.jitter_ms),
            "--spike-interval-ms",
            str(pr.spike_interval_ms),
            "--spike-ms",
            str(pr.spike_ms),
            "--loss-fwd",
            str(pr.loss_fwd),
            "--loss-rev",
            str(pr.loss_rev),
            "--seed",
            str(pr.seed),
            "--warmup-sec",
            str(args.warmup_sec),
            "--max-kbps",
            str(max(25_000, pr.bitrate_kbps * 2)),
        ]
        subprocess.run(pipe_cmd, check=True)
        transport_stats = json.loads((run_dir / "transport_stats.json").read_text(encoding="utf-8"))

        viewer_mp4, decoder_stats = reconstruct_viewer_mp4(
            run_dir=run_dir,
            width=args.width,
            height=args.height,
            fps=pr.fps,
            duration_sec=args.duration_sec,
        )
        rb_json_path = run_dir / f"rd_bench_{pr.key}.json"
        rb_result = run_unmodified_rd_bench_analyze(
            rd_bench_dir=args.rd_bench_dir,
            viewer_mp4=viewer_mp4,
            tool_label=pr.tool_label,
            network_label=pr.network_label,
            source_fps=pr.fps,
            out_json=rb_json_path,
        )

        if not args.keep_videos:
            for tmp_name in ("delivered.annexb", "decodable.annexb"):
                tmp_path = run_dir / tmp_name
                if tmp_path.is_file():
                    tmp_path.unlink()

        combined = {
            "profile": pr.key,
            "group": pr.group,
            "rd_bench_json": str(rb_json_path),
            "viewer_mp4": str(viewer_mp4),
            "rd_bench": rb_result,
            "transport": transport_stats,
            "decoder": decoder_stats,
        }
        (run_dir / "combined_summary.json").write_text(json.dumps(combined, indent=2) + "\n", encoding="utf-8")
        all_runs.append(combined)

        ov = rb_result["overall"]
        print(
            f"[result:{pr.key}] active={transport_stats['active_video_mode']} "
            f"barcode={rb_result['barcode_decode_rate_pct']:.1f}% "
            f"fps={ov['delivered_fps']:.2f} drop={ov['drop_pct']:.2f}% "
            f"p50/p95/p99={ov['interval_p50_ms']:.1f}/{ov['interval_p95_ms']:.1f}/{ov['interval_p99_ms']:.1f}ms "
            f"freezes={ov['freeze_count']} ({ov['freeze_total_ms']:.0f}ms) "
            f"fec_rec={transport_stats['fec_recovered_frames']} nack_rec={transport_stats['nack_recovered_frames']} "
            f"broken_gop={decoder_stats['broken_gop_discarded']} max_udp={transport_stats['max_udp_bytes']}B",
            flush=True,
        )

        if pr.group == "lan":
            lan_jsons.append(rb_json_path)
        else:
            wan_jsons.append(rb_json_path)

    # Generate unmodified `rd-bench compare` tables against TailRemote official v1.0 baselines!
    md_sections = [
        "# Vela (`vela-rtc`) Real End-to-End `rd-bench` vs TailRemote v1.0 Baselines",
        "",
        "## Vela End-to-End Transport + `rd-bench` Detail",
        "",
        format_vela_detail_table(all_runs),
    ]

    lan_baseline_dir = args.rd_bench_dir / "results" / "v1.0" / "macos_lan"
    if lan_jsons and lan_baseline_dir.is_dir():
        lan_inputs = sorted(lan_baseline_dir.glob("*.json")) + lan_jsons
        lan_table = run_unmodified_rd_bench_compare(
            args.rd_bench_dir, lan_inputs, out_dir / "compare_lan"
        )
        md_sections.extend(["## LAN Head-to-Head (`rd-bench compare` vs Official v1.0 macOS LAN)", "", lan_table, ""])

    eu240_baseline_dir = args.rd_bench_dir / "results" / "v1.0" / "eu240"
    if wan_jsons and eu240_baseline_dir.is_dir():
        wan_inputs = sorted(eu240_baseline_dir.glob("*.json")) + wan_jsons
        wan_table = run_unmodified_rd_bench_compare(
            args.rd_bench_dir, wan_inputs, out_dir / "compare_eu240"
        )
        md_sections.extend(["## WAN / EU 240ms Head-to-Head (`rd-bench compare` vs Official v1.0 EU240)", "", wan_table, ""])

    summary_md = "\n".join(md_sections)
    (out_dir / "summary_report.md").write_text(summary_md, encoding="utf-8")
    (out_dir / "all_runs.json").write_text(json.dumps(all_runs, indent=2) + "\n", encoding="utf-8")
    print("\n" + summary_md, flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
