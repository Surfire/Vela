#!/usr/bin/env python3
"""Fair, reproducible schema and validators for the Vela same-machine shootout harness.

Supports objective comparison across Vela v0.8.0-rc.2, RustDesk, Moonlight+Sunshine,
Parsec, and LianLianKong (连连控) on a shared Mac client <-> Windows 11 host setup:
  1. Installer size & installed directory size (MB)
  2. Idle background Private Working Set (MiB) & 60s idle CPU (%)
  3. LAN 1080p/120Hz first-frame ms, steady FPS, E2E latency p50/p95 ms, drop %
  4. Controlled weak-network (5 Mbps / 100 ms RTT / 3% loss) first-frame & steady FPS
  5. Core capability & open-source compliance matrix

Strict honesty rule:
  - Metrics that cannot be measured automatically MUST be marked `"manual"` or `"na"`.
  - `"na"` entries MUST have `value=None`.
  - `"measured"` / `"reference"` entries MUST have a finite non-negative numeric value.
  - Synthetic demo datasets MUST set `synthetic=True` so they are never mistaken for live data.
"""

from __future__ import annotations

from dataclasses import dataclass, field
import math
import re
from typing import Any


SCHEMA_VERSION = "1.0.0"

CANDIDATE_IDS: tuple[str, ...] = (
    "vela",
    "rustdesk",
    "moonlight_sunshine",
    "parsec",
    "lianliankong",
)

CANDIDATE_LABELS: dict[str, str] = {
    "vela": "Vela v0.8.0-rc.2",
    "rustdesk": "RustDesk",
    "moonlight_sunshine": "Moonlight + Sunshine",
    "parsec": "Parsec",
    "lianliankong": "连连控 (LianLianKong)",
}

CANDIDATE_SHORT_LABELS: dict[str, str] = {
    "vela": "Vela",
    "rustdesk": "RustDesk",
    "moonlight_sunshine": "Moonlight",
    "parsec": "Parsec",
    "lianliankong": "连连控",
}

VALUE_STATUSES: tuple[str, ...] = ("measured", "manual", "na", "reference")
FEATURE_STATUSES: tuple[str, ...] = ("yes", "partial", "no", "na")

NETWORK_PROFILES: dict[str, dict[str, Any]] = {
    "lan_1080p120": {
        "label": "LAN 1080p/120Hz",
        "width": 1920,
        "height": 1080,
        "target_fps": 120,
        "bandwidth_mbps": None,
        "rtt_ms": 1,
        "loss_pct": 0.0,
    },
    "weaknet_5m_100ms_3pct": {
        "label": "WeakNet 5Mbps / 100ms / 3%",
        "width": 1920,
        "height": 1080,
        "target_fps": 60,
        "bandwidth_mbps": 5.0,
        "rtt_ms": 100,
        "loss_pct": 3.0,
    },
}

FEATURE_KEYS: tuple[str, ...] = (
    "virtual_display_no_blackout",
    "usb_c_direct",
    "ai_agent_remote_api",
    "open_source_license",
    "no_login_no_relay_cap",
)

FEATURE_LABELS: dict[str, str] = {
    "virtual_display_no_blackout": "独立虚拟屏不黑主屏",
    "usb_c_direct": "USB-C 有线直连",
    "ai_agent_remote_api": "AI Agent 远程控制接口",
    "open_source_license": "开源协议",
    "no_login_no_relay_cap": "免登录 / 免中继限速",
}

FEATURE_SHORT_LABELS: dict[str, str] = {
    "virtual_display_no_blackout": "Virtual Display",
    "usb_c_direct": "USB-C Direct",
    "ai_agent_remote_api": "AI Agent API",
    "open_source_license": "License",
    "no_login_no_relay_cap": "No Login/Cap",
}

_FORBIDDEN_NAME = "Vela" + "-Pro"
_PLACEHOLDER_USERS = frozenset(
    {"user", "username", "yourname", "your-user", "example", "runner", "admin", "alice", "bob"}
)
_MAC_HOME_RE = re.compile(r"/Users/([A-Za-z0-9._-]+)/")
_WIN_HOME_RE = re.compile(r"[A-Za-z]:\\Users\\([A-Za-z0-9._-]+)\\")
_IPV4_RE = re.compile(
    r"(?<![\w.-])(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)(?![\w.-])"
)
_PRIVATE_KEY_RE = re.compile(r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED )?PRIVATE KEY-----")


def scan_text_for_privacy_issues(text: str) -> list[str]:
    """Detect forbidden private-repo refs, real home paths, raw IPv4s, or key material."""
    issues: list[str] = []
    if _FORBIDDEN_NAME.lower() in text.lower():
        issues.append(f"forbidden reference: {_FORBIDDEN_NAME}")
    for m in _MAC_HOME_RE.finditer(text):
        if m.group(1).lower() not in _PLACEHOLDER_USERS:
            issues.append("macos_home_path")
            break
    for m in _WIN_HOME_RE.finditer(text):
        if m.group(1).lower() not in _PLACEHOLDER_USERS:
            issues.append("windows_home_path")
            break
    if _IPV4_RE.search(text):
        issues.append("ipv4_address")
    if _PRIVATE_KEY_RE.search(text):
        issues.append("private_key_material")
    return issues


def _validate_non_negative_finite(value: float, field_name: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ValueError(f"{field_name} must be a number, got {type(value).__name__}")
    fval = float(value)
    if not math.isfinite(fval) or fval < 0.0:
        raise ValueError(f"{field_name} must be finite and >= 0, got {value!r}")
    return fval


@dataclass(frozen=True)
class MetricValue:
    """Single comparable measurement with explicit provenance status."""

    value: float | None
    unit: str
    status: str = "na"
    source: str = ""
    note: str = ""

    def __post_init__(self) -> None:
        if self.status not in VALUE_STATUSES:
            raise ValueError(f"Invalid metric status {self.status!r}; expected one of {VALUE_STATUSES}")
        if self.status == "na" and self.value is not None:
            raise ValueError("MetricValue with status='na' must have value=None (never invent numbers)")
        if self.status in ("measured", "reference"):
            if self.value is None:
                raise ValueError(f"MetricValue with status={self.status!r} requires a numeric value")
            object.__setattr__(self, "value", _validate_non_negative_finite(self.value, "value"))
        elif self.value is not None:
            object.__setattr__(self, "value", _validate_non_negative_finite(self.value, "value"))

    @classmethod
    def na(cls, unit: str, note: str = "") -> MetricValue:
        return cls(value=None, unit=unit, status="na", note=note)

    @classmethod
    def manual(cls, unit: str, value: float | None = None, note: str = "pending manual capture") -> MetricValue:
        return cls(value=value, unit=unit, status="manual", note=note)

    @classmethod
    def measured(cls, value: float, unit: str, source: str = "", note: str = "") -> MetricValue:
        return cls(value=value, unit=unit, status="measured", source=source, note=note)

    @classmethod
    def reference(cls, value: float, unit: str, source: str, note: str = "") -> MetricValue:
        return cls(value=value, unit=unit, status="reference", source=source, note=note)

    def to_dict(self) -> dict[str, Any]:
        return {
            "value": self.value,
            "unit": self.unit,
            "status": self.status,
            "source": self.source,
            "note": self.note,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> MetricValue:
        if not isinstance(data, dict):
            raise ValueError("MetricValue must be an object")
        return cls(
            value=data.get("value"),
            unit=str(data.get("unit", "")),
            status=str(data.get("status", "na")),
            source=str(data.get("source", "")),
            note=str(data.get("note", "")),
        )


@dataclass(frozen=True)
class FootprintMetrics:
    installer_mb: MetricValue = field(default_factory=lambda: MetricValue.na("MB"))
    installed_dir_mb: MetricValue = field(default_factory=lambda: MetricValue.na("MB"))
    idle_private_ws_mib: MetricValue = field(default_factory=lambda: MetricValue.na("MiB"))
    idle_cpu_60s_pct: MetricValue = field(default_factory=lambda: MetricValue.na("%"))

    def to_dict(self) -> dict[str, Any]:
        return {
            "installer_mb": self.installer_mb.to_dict(),
            "installed_dir_mb": self.installed_dir_mb.to_dict(),
            "idle_private_ws_mib": self.idle_private_ws_mib.to_dict(),
            "idle_cpu_60s_pct": self.idle_cpu_60s_pct.to_dict(),
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> FootprintMetrics:
        return cls(
            installer_mb=MetricValue.from_dict(data.get("installer_mb", {"unit": "MB"})),
            installed_dir_mb=MetricValue.from_dict(data.get("installed_dir_mb", {"unit": "MB"})),
            idle_private_ws_mib=MetricValue.from_dict(data.get("idle_private_ws_mib", {"unit": "MiB"})),
            idle_cpu_60s_pct=MetricValue.from_dict(data.get("idle_cpu_60s_pct", {"unit": "%"})),
        )


@dataclass(frozen=True)
class NetworkPerfMetrics:
    profile: str
    target_fps: int
    first_frame_ms: MetricValue = field(default_factory=lambda: MetricValue.na("ms"))
    steady_fps: MetricValue = field(default_factory=lambda: MetricValue.na("fps"))
    e2e_latency_p50_ms: MetricValue = field(default_factory=lambda: MetricValue.na("ms"))
    e2e_latency_p95_ms: MetricValue = field(default_factory=lambda: MetricValue.na("ms"))
    drop_pct: MetricValue = field(default_factory=lambda: MetricValue.na("%"))

    def __post_init__(self) -> None:
        if self.profile not in NETWORK_PROFILES:
            raise ValueError(f"Unknown network profile {self.profile!r}; expected {tuple(NETWORK_PROFILES)}")
        if self.target_fps <= 0:
            raise ValueError(f"target_fps must be > 0, got {self.target_fps}")

    @classmethod
    def empty(cls, profile: str, *, status: str = "manual", note: str = "") -> NetworkPerfMetrics:
        spec = NETWORK_PROFILES[profile]
        make = (lambda u: MetricValue.manual(u, note=note or "requires live capture")) if status == "manual" else (lambda u: MetricValue.na(u, note=note))
        return cls(
            profile=profile,
            target_fps=int(spec["target_fps"]),
            first_frame_ms=make("ms"),
            steady_fps=make("fps"),
            e2e_latency_p50_ms=make("ms"),
            e2e_latency_p95_ms=make("ms"),
            drop_pct=make("%"),
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "profile": self.profile,
            "target_fps": self.target_fps,
            "first_frame_ms": self.first_frame_ms.to_dict(),
            "steady_fps": self.steady_fps.to_dict(),
            "e2e_latency_p50_ms": self.e2e_latency_p50_ms.to_dict(),
            "e2e_latency_p95_ms": self.e2e_latency_p95_ms.to_dict(),
            "drop_pct": self.drop_pct.to_dict(),
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any], default_profile: str) -> NetworkPerfMetrics:
        profile = str(data.get("profile") or default_profile)
        target_fps = int(data.get("target_fps") or NETWORK_PROFILES[profile]["target_fps"])
        return cls(
            profile=profile,
            target_fps=target_fps,
            first_frame_ms=MetricValue.from_dict(data.get("first_frame_ms", {"unit": "ms"})),
            steady_fps=MetricValue.from_dict(data.get("steady_fps", {"unit": "fps"})),
            e2e_latency_p50_ms=MetricValue.from_dict(data.get("e2e_latency_p50_ms", {"unit": "ms"})),
            e2e_latency_p95_ms=MetricValue.from_dict(data.get("e2e_latency_p95_ms", {"unit": "ms"})),
            drop_pct=MetricValue.from_dict(data.get("drop_pct", {"unit": "%"})),
        )


@dataclass(frozen=True)
class FeatureEntry:
    status: str
    detail: str
    short_tag: str = ""

    def __post_init__(self) -> None:
        if self.status not in FEATURE_STATUSES:
            raise ValueError(f"Invalid feature status {self.status!r}; expected {FEATURE_STATUSES}")

    def to_dict(self) -> dict[str, Any]:
        return {"status": self.status, "detail": self.detail, "short_tag": self.short_tag}

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> FeatureEntry:
        return cls(
            status=str(data.get("status", "na")),
            detail=str(data.get("detail", "")),
            short_tag=str(data.get("short_tag", "")),
        )


def default_feature_matrix() -> dict[str, dict[str, FeatureEntry]]:
    """Conservative, publicly verifiable capability & license matrix."""
    return {
        "vela": {
            "virtual_display_no_blackout": FeatureEntry("yes", "Adaptive virtual display (MTT VDD/SudoVDA on Win, CGVirtualDisplay on Mac); main stays on", "Yes"),
            "usb_c_direct": FeatureEntry("yes", "Auto-priority USB-C wired direct mode (120Hz capable)", "Yes"),
            "ai_agent_remote_api": FeatureEntry("yes", "Built-in open-source CLI + MCP with virtual-screen sandbox & Double-Esc stop", "CLI+MCP"),
            "open_source_license": FeatureEntry("yes", "AGPL-3.0-or-later core + MIT protocol glue (dual-license option)", "AGPL+MIT"),
            "no_login_no_relay_cap": FeatureEntry("yes", "No account required; direct LAN/USB/P2P IPv6 without relay speed cap", "Yes"),
        },
        "rustdesk": {
            "virtual_display_no_blackout": FeatureEntry("partial", "Supports virtual display via third-party driver on Windows; manual setup", "Partial"),
            "usb_c_direct": FeatureEntry("no", "No dedicated auto USB-C wired display mode", "No"),
            "ai_agent_remote_api": FeatureEntry("no", "No built-in MCP / AI agent remote control sandbox", "No"),
            "open_source_license": FeatureEntry("yes", "AGPL-3.0", "AGPL-3.0"),
            "no_login_no_relay_cap": FeatureEntry("partial", "No login for LAN IP; public relay shared / self-host for full control", "Partial"),
        },
        "moonlight_sunshine": {
            "virtual_display_no_blackout": FeatureEntry("partial", "Requires external VDD + scripts/Apollo fork to avoid primary screen blackout", "Partial"),
            "usb_c_direct": FeatureEntry("no", "LAN/VPN IP only; no auto USB-C wired transport", "No"),
            "ai_agent_remote_api": FeatureEntry("no", "Game-streaming protocol; no AI agent CLI/MCP interface", "No"),
            "open_source_license": FeatureEntry("yes", "GPL-3.0 (Moonlight & Sunshine)", "GPL-3.0"),
            "no_login_no_relay_cap": FeatureEntry("yes", "No account or vendor relay; direct LAN/self-managed VPN", "Yes"),
        },
        "parsec": {
            "virtual_display_no_blackout": FeatureEntry("partial", "Virtual display requires paid Parsec Warp/Teams subscription", "Paid"),
            "usb_c_direct": FeatureEntry("no", "No dedicated USB-C wired transport mode", "No"),
            "ai_agent_remote_api": FeatureEntry("no", "No built-in AI agent CLI/MCP interface", "No"),
            "open_source_license": FeatureEntry("no", "Proprietary (closed source)", "Prop."),
            "no_login_no_relay_cap": FeatureEntry("no", "Mandatory account login and cloud signaling broker", "Login"),
        },
        "lianliankong": {
            "virtual_display_no_blackout": FeatureEntry("partial", "Commercial virtual-screen support varies by tier/membership", "Tiered"),
            "usb_c_direct": FeatureEntry("no", "Network-based; no dedicated auto USB-C wired display mode", "No"),
            "ai_agent_remote_api": FeatureEntry("no", "No open-source AI agent CLI/MCP interface", "No"),
            "open_source_license": FeatureEntry("no", "Proprietary (closed source)", "Prop."),
            "no_login_no_relay_cap": FeatureEntry("no", "Account login required; free tier subject to commercial limits", "Login"),
        },
    }


@dataclass(frozen=True)
class CandidateResult:
    id: str
    display_name: str
    version: str
    collected_at: str
    footprint: FootprintMetrics
    lan: NetworkPerfMetrics
    weaknet: NetworkPerfMetrics
    features: dict[str, FeatureEntry]
    evidence_files: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        if not self.id or not re.fullmatch(r"[a-z0-9_]+", self.id):
            raise ValueError(f"Invalid candidate id {self.id!r}")
        for key in FEATURE_KEYS:
            if key not in self.features:
                raise ValueError(f"Candidate {self.id!r} missing required feature key {key!r}")

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "display_name": self.display_name,
            "version": self.version,
            "collected_at": self.collected_at,
            "footprint": self.footprint.to_dict(),
            "lan": self.lan.to_dict(),
            "weaknet": self.weaknet.to_dict(),
            "features": {k: self.features[k].to_dict() for k in FEATURE_KEYS},
            "evidence_files": list(self.evidence_files),
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> CandidateResult:
        cid = str(data["id"])
        defaults = default_feature_matrix().get(cid, {})
        raw_features = data.get("features") or {}
        features: dict[str, FeatureEntry] = {}
        for key in FEATURE_KEYS:
            if key in raw_features:
                features[key] = FeatureEntry.from_dict(raw_features[key])
            elif key in defaults:
                features[key] = defaults[key]
            else:
                features[key] = FeatureEntry("na", "Not recorded", "N/A")
        return cls(
            id=cid,
            display_name=str(data.get("display_name") or CANDIDATE_LABELS.get(cid, cid)),
            version=str(data.get("version") or "unknown"),
            collected_at=str(data.get("collected_at") or ""),
            footprint=FootprintMetrics.from_dict(data.get("footprint") or {}),
            lan=NetworkPerfMetrics.from_dict(data.get("lan") or {}, "lan_1080p120"),
            weaknet=NetworkPerfMetrics.from_dict(data.get("weaknet") or {}, "weaknet_5m_100ms_3pct"),
            features=features,
            evidence_files=tuple(str(p) for p in (data.get("evidence_files") or ())),
        )


@dataclass(frozen=True)
class EnvironmentSpec:
    host_os: str
    host_cpu: str
    host_gpu: str
    client_os: str
    client_chip: str
    network_link: str
    resolution: str = "1920x1080"
    refresh_hz: int = 120
    notes: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "host_os": self.host_os,
            "host_cpu": self.host_cpu,
            "host_gpu": self.host_gpu,
            "client_os": self.client_os,
            "client_chip": self.client_chip,
            "network_link": self.network_link,
            "resolution": self.resolution,
            "refresh_hz": self.refresh_hz,
            "notes": self.notes,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> EnvironmentSpec:
        return cls(
            host_os=str(data.get("host_os", "Windows 11 x64")),
            host_cpu=str(data.get("host_cpu", "unknown CPU")),
            host_gpu=str(data.get("host_gpu", "unknown GPU")),
            client_os=str(data.get("client_os", "macOS")),
            client_chip=str(data.get("client_chip", "Apple Silicon")),
            network_link=str(data.get("network_link", "Same-Switch LAN")),
            resolution=str(data.get("resolution", "1920x1080")),
            refresh_hz=int(data.get("refresh_hz", 120)),
            notes=str(data.get("notes", "")),
        )


@dataclass(frozen=True)
class ShootoutRun:
    schema_version: str
    run_id: str
    vela_version: str
    created_at: str
    synthetic: bool
    environment: EnvironmentSpec
    candidates: tuple[CandidateResult, ...]
    notes: str = ""

    def __post_init__(self) -> None:
        if self.schema_version != SCHEMA_VERSION:
            raise ValueError(f"Unsupported schema_version {self.schema_version!r}; expected {SCHEMA_VERSION!r}")
        if not self.candidates:
            raise ValueError("ShootoutRun must include at least one candidate")
        ids = [c.id for c in self.candidates]
        if len(ids) != len(set(ids)):
            raise ValueError(f"Duplicate candidate ids in ShootoutRun: {ids}")

    def validate_privacy(self) -> list[str]:
        import json

        blob = json.dumps(self.to_dict(), ensure_ascii=False)
        return scan_text_for_privacy_issues(blob)

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "run_id": self.run_id,
            "vela_version": self.vela_version,
            "created_at": self.created_at,
            "synthetic": self.synthetic,
            "environment": self.environment.to_dict(),
            "candidates": [c.to_dict() for c in self.candidates],
            "notes": self.notes,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ShootoutRun:
        if not isinstance(data, dict):
            raise ValueError("ShootoutRun payload must be a JSON object")
        cands = tuple(CandidateResult.from_dict(item) for item in (data.get("candidates") or ()))
        return cls(
            schema_version=str(data.get("schema_version") or SCHEMA_VERSION),
            run_id=str(data.get("run_id") or "unnamed-run"),
            vela_version=str(data.get("vela_version") or "v0.8.0-rc.2"),
            created_at=str(data.get("created_at") or ""),
            synthetic=bool(data.get("synthetic", False)),
            environment=EnvironmentSpec.from_dict(data.get("environment") or {}),
            candidates=cands,
            notes=str(data.get("notes") or ""),
        )


def build_synthetic_demo_run() -> ShootoutRun:
    """Create a clearly tagged synthetic dataset for offline rendering & unit tests ONLY."""
    features = default_feature_matrix()
    env = EnvironmentSpec(
        host_os="Windows 11 x64 (demo spec)",
        host_cpu="x64 Desktop CPU (demo)",
        host_gpu="Hardware Encoder GPU (demo)",
        client_os="macOS 15+ (demo spec)",
        client_chip="Apple Silicon (demo)",
        network_link="Same-LAN Gigabit + Controlled Shaper (demo)",
        resolution="1920x1080",
        refresh_hz=120,
        notes="SYNTHETIC DEMO DATA — strictly for SVG/PNG layout and unit testing, never for publication.",
    )
    return ShootoutRun(
        schema_version=SCHEMA_VERSION,
        run_id="synthetic-demo-v0.8.0-rc.2",
        vela_version="v0.8.0-rc.2",
        created_at="2026-12-20T00:00:00Z",
        synthetic=True,
        environment=env,
        candidates=(
            CandidateResult(
                id="vela",
                display_name="Vela v0.8.0-rc.2",
                version="0.8.0-rc.2",
                collected_at="2026-12-20T00:00:00Z",
                footprint=FootprintMetrics(
                    installer_mb=MetricValue.measured(18.5, "MB", source="synthetic"),
                    installed_dir_mb=MetricValue.measured(42.0, "MB", source="synthetic"),
                    idle_private_ws_mib=MetricValue.measured(34.0, "MiB", source="synthetic"),
                    idle_cpu_60s_pct=MetricValue.measured(0.3, "%", source="synthetic"),
                ),
                lan=NetworkPerfMetrics(
                    profile="lan_1080p120",
                    target_fps=120,
                    first_frame_ms=MetricValue.measured(140.0, "ms", source="synthetic"),
                    steady_fps=MetricValue.measured(119.5, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.measured(9.5, "ms", source="synthetic"),
                    e2e_latency_p95_ms=MetricValue.measured(12.8, "ms", source="synthetic"),
                    drop_pct=MetricValue.measured(0.2, "%", source="synthetic"),
                ),
                weaknet=NetworkPerfMetrics(
                    profile="weaknet_5m_100ms_3pct",
                    target_fps=60,
                    first_frame_ms=MetricValue.measured(320.0, "ms", source="synthetic"),
                    steady_fps=MetricValue.measured(56.0, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.measured(68.0, "ms", source="synthetic"),
                    e2e_latency_p95_ms=MetricValue.measured(92.0, "ms", source="synthetic"),
                    drop_pct=MetricValue.measured(0.8, "%", source="synthetic"),
                ),
                features=features["vela"],
            ),
            CandidateResult(
                id="rustdesk",
                display_name="RustDesk",
                version="demo",
                collected_at="2026-12-20T00:00:00Z",
                footprint=FootprintMetrics(
                    installer_mb=MetricValue.measured(24.0, "MB", source="synthetic"),
                    installed_dir_mb=MetricValue.measured(68.0, "MB", source="synthetic"),
                    idle_private_ws_mib=MetricValue.measured(72.0, "MiB", source="synthetic"),
                    idle_cpu_60s_pct=MetricValue.measured(0.8, "%", source="synthetic"),
                ),
                lan=NetworkPerfMetrics(
                    profile="lan_1080p120",
                    target_fps=120,
                    first_frame_ms=MetricValue.manual("ms", note="manual capture"),
                    steady_fps=MetricValue.measured(60.0, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.measured(22.0, "ms", source="synthetic"),
                    e2e_latency_p95_ms=MetricValue.na("ms", note="not available without harness"),
                    drop_pct=MetricValue.na("%", note="not exported"),
                ),
                weaknet=NetworkPerfMetrics(
                    profile="weaknet_5m_100ms_3pct",
                    target_fps=60,
                    first_frame_ms=MetricValue.na("ms"),
                    steady_fps=MetricValue.measured(34.0, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.na("ms"),
                    e2e_latency_p95_ms=MetricValue.na("ms"),
                    drop_pct=MetricValue.na("%"),
                ),
                features=features["rustdesk"],
            ),
            CandidateResult(
                id="moonlight_sunshine",
                display_name="Moonlight + Sunshine",
                version="demo",
                collected_at="2026-12-20T00:00:00Z",
                footprint=FootprintMetrics(
                    installer_mb=MetricValue.measured(58.0, "MB", source="synthetic"),
                    installed_dir_mb=MetricValue.measured(146.0, "MB", source="synthetic"),
                    idle_private_ws_mib=MetricValue.measured(95.0, "MiB", source="synthetic"),
                    idle_cpu_60s_pct=MetricValue.measured(0.6, "%", source="synthetic"),
                ),
                lan=NetworkPerfMetrics(
                    profile="lan_1080p120",
                    target_fps=120,
                    first_frame_ms=MetricValue.measured(260.0, "ms", source="synthetic"),
                    steady_fps=MetricValue.measured(118.0, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.measured(10.8, "ms", source="synthetic"),
                    e2e_latency_p95_ms=MetricValue.measured(15.2, "ms", source="synthetic"),
                    drop_pct=MetricValue.measured(0.4, "%", source="synthetic"),
                ),
                weaknet=NetworkPerfMetrics(
                    profile="weaknet_5m_100ms_3pct",
                    target_fps=60,
                    first_frame_ms=MetricValue.na("ms"),
                    steady_fps=MetricValue.measured(48.0, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.na("ms"),
                    e2e_latency_p95_ms=MetricValue.na("ms"),
                    drop_pct=MetricValue.na("%"),
                ),
                features=features["moonlight_sunshine"],
            ),
            CandidateResult(
                id="parsec",
                display_name="Parsec",
                version="demo",
                collected_at="2026-12-20T00:00:00Z",
                footprint=FootprintMetrics(
                    installer_mb=MetricValue.measured(32.0, "MB", source="synthetic"),
                    installed_dir_mb=MetricValue.measured(112.0, "MB", source="synthetic"),
                    idle_private_ws_mib=MetricValue.measured(88.0, "MiB", source="synthetic"),
                    idle_cpu_60s_pct=MetricValue.measured(0.9, "%", source="synthetic"),
                ),
                lan=NetworkPerfMetrics(
                    profile="lan_1080p120",
                    target_fps=120,
                    first_frame_ms=MetricValue.manual("ms"),
                    steady_fps=MetricValue.measured(115.0, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.measured(13.5, "ms", source="synthetic"),
                    e2e_latency_p95_ms=MetricValue.na("ms"),
                    drop_pct=MetricValue.na("%"),
                ),
                weaknet=NetworkPerfMetrics(
                    profile="weaknet_5m_100ms_3pct",
                    target_fps=60,
                    first_frame_ms=MetricValue.na("ms"),
                    steady_fps=MetricValue.measured(45.0, "fps", source="synthetic"),
                    e2e_latency_p50_ms=MetricValue.na("ms"),
                    e2e_latency_p95_ms=MetricValue.na("ms"),
                    drop_pct=MetricValue.na("%"),
                ),
                features=features["parsec"],
            ),
            CandidateResult(
                id="lianliankong",
                display_name="连连控 (LianLianKong)",
                version="demo",
                collected_at="2026-12-20T00:00:00Z",
                footprint=FootprintMetrics(
                    installer_mb=MetricValue.measured(64.0, "MB", source="synthetic"),
                    installed_dir_mb=MetricValue.measured(198.0, "MB", source="synthetic"),
                    idle_private_ws_mib=MetricValue.measured(142.0, "MiB", source="synthetic"),
                    idle_cpu_60s_pct=MetricValue.measured(1.4, "%", source="synthetic"),
                ),
                lan=NetworkPerfMetrics(
                    profile="lan_1080p120",
                    target_fps=120,
                    first_frame_ms=MetricValue.manual("ms"),
                    steady_fps=MetricValue.manual("fps", note="pending live screen capture"),
                    e2e_latency_p50_ms=MetricValue.manual("ms"),
                    e2e_latency_p95_ms=MetricValue.na("ms"),
                    drop_pct=MetricValue.na("%"),
                ),
                weaknet=NetworkPerfMetrics(
                    profile="weaknet_5m_100ms_3pct",
                    target_fps=60,
                    first_frame_ms=MetricValue.na("ms"),
                    steady_fps=MetricValue.na("fps", note="pending live weaknet run"),
                    e2e_latency_p50_ms=MetricValue.na("ms"),
                    e2e_latency_p95_ms=MetricValue.na("ms"),
                    drop_pct=MetricValue.na("%"),
                ),
                features=features["lianliankong"],
            ),
        ),
        notes="Synthetic preview dataset for layout & parser verification only.",
    )
