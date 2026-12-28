//! Deterministic remote display resolution, DPI scale, refresh-rate, and virtual/mirror/extend
//! topology planner shared across Vela desktop and mobile viewers.

use serde::{Deserialize, Serialize};
use vela_protocol::Orientation;

/// Display density & resolution policy for Vela viewer sessions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerDisplayMode {
    /// Matches the local monitor's logical UI proportion (`1:1` icon & text scale).
    #[default]
    Auto,
    /// `1920x1080 @ 100%` DPI (low bandwidth, balanced icon size).
    Hd1080p,
    /// `3840x2160 @ 200%` DPI (4K HiDPI, sharp text).
    Uhd4k,
    /// `2560x1440 @ 100%` DPI (high workspace density).
    Qhd1440p,
    /// Adapts to viewer canvas aspect ratio at `100%` DPI (`scale = 1`).
    Native1x,
    /// Forces full physical pixel dimensions at `200%` DPI (`scale = 2`).
    Retina2x,
}

impl ViewerDisplayMode {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Hd1080p,
        Self::Uhd4k,
        Self::Qhd1440p,
        Self::Native1x,
        Self::Retina2x,
    ];

    pub fn label(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Auto, true) => "匹配本机比例（推荐）",
            (Self::Auto, false) => "Match Local Scale (Recommended)",
            (Self::Hd1080p, true) => "1080p · 100%（省流均衡）",
            (Self::Hd1080p, false) => "1080p · 100% (Low Bandwidth)",
            (Self::Uhd4k, true) => "4K 高清 · 200%（极清）",
            (Self::Uhd4k, false) => "4K HiDPI · 200% (Crisp)",
            (Self::Qhd1440p, true) => "2K (1440p) · 100%（更多内容）",
            (Self::Qhd1440p, false) => "1440p · 100% (More Space)",
            (Self::Native1x, true) => "自适应 · 100% 缩放",
            (Self::Native1x, false) => "Adaptive · 100%",
            (Self::Retina2x, true) => "自适应高清 · 200% 缩放",
            (Self::Retina2x, false) => "Adaptive HiDPI · 200%",
        }
    }

    pub fn short_badge(self, is_zh: bool) -> &'static str {
        match (self, is_zh) {
            (Self::Auto, true) => "匹配本机",
            (Self::Auto, false) => "Auto",
            (Self::Hd1080p, _) => "1080p",
            (Self::Uhd4k, _) => "4K",
            (Self::Qhd1440p, _) => "1440p",
            (Self::Native1x, _) => "100%",
            (Self::Retina2x, _) => "200%",
        }
    }

    pub const fn adapts_to_window_resize(self) -> bool {
        matches!(self, Self::Auto | Self::Native1x | Self::Retina2x)
    }
}

/// High-level remote display topology preference (virtual sandbox, mirror primary, or extend).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayTopologyMode {
    /// Dedicated host virtual display sandbox (non-intrusive default).
    #[default]
    Virtual,
    /// Mirror the host's primary physical display.
    Mirror,
    /// Extend onto an existing secondary physical display, falling back to virtual when absent.
    Extend,
}

/// Minimal host-reported display descriptor used by [`plan_display_topology`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySurfaceDescriptor {
    pub id: String,
    pub is_virtual: bool,
    pub is_primary: bool,
    pub width: u16,
    pub height: u16,
    pub scale: u8,
}

/// Deterministic reducer action emitted by [`plan_display_topology`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayPlanAction {
    /// Keep the currently active display without renegotiating geometry.
    KeepCurrent { display_id: String },
    /// Switch to an existing display and request the planned resolution/DPI target.
    SelectDisplay {
        display_id: String,
        target: ViewerDisplayTarget,
    },
    /// Request provisioning of a virtual display with the planned target geometry.
    ProvisionVirtual { target: ViewerDisplayTarget },
}

/// Concrete remote display target computed by [`plan_display_target`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerDisplayTarget {
    pub width: u16,
    pub height: u16,
    pub scale: u8,
    pub orientation: Orientation,
}

pub const MIN_RETINA_AUTO_PHYSICAL_WIDTH: u16 = 2880;
pub const MIN_WIDTH: u16 = 1280;
pub const MIN_HEIGHT: u16 = 720;
pub const MAX_WIDTH: u16 = 3840;
pub const MAX_HEIGHT: u16 = 2400;

/// Computes target remote `(width, height, scale, orientation)` for a Vela viewer canvas.
#[allow(clippy::too_many_arguments)]
pub fn plan_display_target(
    mode: ViewerDisplayMode,
    canvas_logical_w: f64,
    canvas_logical_h: f64,
    dpi_scale: f64,
    is_full_screen: bool,
    host_os: &str,
    monitor_logical_size: Option<(f64, f64)>,
    prefer_low_bandwidth: bool,
) -> ViewerDisplayTarget {
    match mode {
        ViewerDisplayMode::Hd1080p => {
            return ViewerDisplayTarget {
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
            };
        }
        ViewerDisplayMode::Qhd1440p => {
            return ViewerDisplayTarget {
                width: 2560,
                height: 1440,
                scale: 1,
                orientation: Orientation::Landscape,
            };
        }
        ViewerDisplayMode::Uhd4k => {
            return ViewerDisplayTarget {
                width: 3840,
                height: 2160,
                scale: 2,
                orientation: Orientation::Landscape,
            };
        }
        ViewerDisplayMode::Auto | ViewerDisplayMode::Native1x | ViewerDisplayMode::Retina2x => {}
    }

    let safe_w = if canvas_logical_w.is_finite() && canvas_logical_w >= 320.0 {
        canvas_logical_w
    } else {
        1440.0
    };
    let safe_h = if canvas_logical_h.is_finite() && canvas_logical_h >= 240.0 {
        canvas_logical_h
    } else {
        900.0
    };
    let safe_scale = if dpi_scale.is_finite() && dpi_scale >= 1.0 {
        dpi_scale.min(2.0)
    } else {
        1.0
    };
    let aspect = safe_w / safe_h;
    let raw_phys_w = safe_w * safe_scale;
    let raw_phys_h = safe_h * safe_scale;
    let normalized_os = host_os.trim().to_ascii_lowercase();

    match mode {
        ViewerDisplayMode::Native1x => {
            let target_long = if is_full_screen {
                safe_w.clamp(1920.0, 2560.0)
            } else {
                let factor = if safe_scale >= 1.5 { 1.5 } else { 1.0 };
                (safe_w * factor).clamp(1680.0, 2560.0)
            };
            let (width, height) = clamp_even_dimensions(target_long, target_long / aspect);
            ViewerDisplayTarget {
                width,
                height,
                scale: 1,
                orientation: if height > width {
                    Orientation::Portrait
                } else {
                    Orientation::Landscape
                },
            }
        }
        ViewerDisplayMode::Retina2x => {
            let (width, height) = clamp_even_dimensions(raw_phys_w, raw_phys_h);
            ViewerDisplayTarget {
                width,
                height,
                scale: 2,
                orientation: if height > width {
                    Orientation::Portrait
                } else {
                    Orientation::Landscape
                },
            }
        }
        ViewerDisplayMode::Auto => {
            if normalized_os == "macos" {
                let (pw, ph) = clamp_even_dimensions(raw_phys_w, raw_phys_h);
                if safe_scale >= 1.5 && pw >= MIN_RETINA_AUTO_PHYSICAL_WIDTH {
                    return ViewerDisplayTarget {
                        width: pw,
                        height: ph,
                        scale: 2,
                        orientation: if ph > pw {
                            Orientation::Portrait
                        } else {
                            Orientation::Landscape
                        },
                    };
                }
                let base_w = safe_w.max(1440.0);
                let (width, height) = clamp_even_dimensions(base_w, base_w / aspect);
                return ViewerDisplayTarget {
                    width,
                    height,
                    scale: 1,
                    orientation: if height > width {
                        Orientation::Portrait
                    } else {
                        Orientation::Landscape
                    },
                };
            }

            let monitor_logical_w = match monitor_logical_size {
                Some((mw, _)) if mw.is_finite() && mw >= 640.0 => mw,
                _ => {
                    if is_full_screen {
                        safe_w
                    } else {
                        safe_w.max(1512.0)
                    }
                }
            };

            if monitor_logical_w > 2100.0 {
                return ViewerDisplayTarget {
                    width: 2560,
                    height: 1440,
                    scale: 1,
                    orientation: Orientation::Landscape,
                };
            }
            if safe_scale >= 1.5 && (is_full_screen || !prefer_low_bandwidth) {
                return ViewerDisplayTarget {
                    width: 3840,
                    height: 2160,
                    scale: 2,
                    orientation: Orientation::Landscape,
                };
            }
            ViewerDisplayTarget {
                width: 1920,
                height: 1080,
                scale: 1,
                orientation: Orientation::Landscape,
            }
        }
        ViewerDisplayMode::Hd1080p | ViewerDisplayMode::Qhd1440p | ViewerDisplayMode::Uhd4k => {
            unreachable!()
        }
    }
}

/// Deterministic virtual/mirror/extend topology reducer over host-reported displays.
pub fn plan_display_topology(
    topology: DisplayTopologyMode,
    displays: &[DisplaySurfaceDescriptor],
    active_display_id: Option<&str>,
    desired_target: ViewerDisplayTarget,
) -> DisplayPlanAction {
    let chosen: Option<&DisplaySurfaceDescriptor> = match topology {
        DisplayTopologyMode::Virtual => displays.iter().find(|d| d.is_virtual),
        DisplayTopologyMode::Mirror => displays
            .iter()
            .find(|d| !d.is_virtual && d.is_primary)
            .or_else(|| displays.iter().find(|d| !d.is_virtual))
            .or_else(|| displays.first()),
        DisplayTopologyMode::Extend => displays
            .iter()
            .find(|d| !d.is_virtual && !d.is_primary)
            .or_else(|| displays.iter().find(|d| d.is_virtual))
            .or_else(|| displays.iter().find(|d| d.is_primary))
            .or_else(|| displays.first()),
    };

    let Some(surface) = chosen else {
        return DisplayPlanAction::ProvisionVirtual {
            target: desired_target,
        };
    };

    let already_active = active_display_id.is_some_and(|id| id == surface.id);
    let geometry_matches = surface.width == desired_target.width
        && surface.height == desired_target.height
        && surface.scale == desired_target.scale;

    if already_active && (!surface.is_virtual || geometry_matches) {
        return DisplayPlanAction::KeepCurrent {
            display_id: surface.id.clone(),
        };
    }

    let effective_target = if surface.is_virtual {
        desired_target
    } else {
        ViewerDisplayTarget {
            width: surface.width.max(MIN_WIDTH) & !1,
            height: surface.height.max(MIN_HEIGHT) & !1,
            scale: surface.scale.max(1),
            orientation: if surface.height > surface.width {
                Orientation::Portrait
            } else {
                Orientation::Landscape
            },
        }
    };

    DisplayPlanAction::SelectDisplay {
        display_id: surface.id.clone(),
        target: effective_target,
    }
}

/// Detects mismatched host DPI scale (e.g., stale workspace profile) and returns a corrective target.
pub fn corrective_fallback_target(
    mode: ViewerDisplayMode,
    requested: Option<ViewerDisplayTarget>,
    resolved_w: u16,
    resolved_h: u16,
    resolved_scale: u8,
) -> Option<ViewerDisplayTarget> {
    if resolved_w < 640 || resolved_h < 360 {
        return None;
    }
    let orient = if resolved_h > resolved_w {
        Orientation::Portrait
    } else {
        Orientation::Landscape
    };

    if let Some(req) = requested {
        if req.scale == 1 && resolved_scale >= 2 {
            return Some(ViewerDisplayTarget {
                width: resolved_w & !1,
                height: resolved_h & !1,
                scale: 1,
                orientation: orient,
            });
        }
        let long_edge = resolved_w.max(resolved_h);
        if req.scale >= 2 && resolved_scale == 1 && long_edge >= MIN_RETINA_AUTO_PHYSICAL_WIDTH {
            return Some(ViewerDisplayTarget {
                width: resolved_w & !1,
                height: resolved_h & !1,
                scale: req.scale,
                orientation: orient,
            });
        }
    }

    if mode != ViewerDisplayMode::Auto || resolved_scale < 2 {
        return None;
    }
    if resolved_w.max(resolved_h) >= MIN_RETINA_AUTO_PHYSICAL_WIDTH {
        return None;
    }
    if resolved_w >= 2400 {
        return Some(ViewerDisplayTarget {
            width: 1920,
            height: 1080,
            scale: 1,
            orientation: Orientation::Landscape,
        });
    }
    Some(ViewerDisplayTarget {
        width: resolved_w & !1,
        height: resolved_h & !1,
        scale: 1,
        orientation: orient,
    })
}

/// Computes automatic refresh rate ceiling based on live RTT when user selected Auto (`0`).
pub fn recommended_auto_refresh_hz(
    screen_max_hz: u16,
    rtt_ms: Option<u32>,
    is_likely_wan: bool,
) -> u16 {
    let cap = screen_max_hz.clamp(60, 120);
    if let Some(rtt) = rtt_ms {
        return if rtt <= 15 { cap } else { 60 };
    }
    if is_likely_wan { 60 } else { cap }
}

/// Clamps `(width, height)` into `[MIN_WIDTH..MAX_WIDTH] x [MIN_HEIGHT..MAX_HEIGHT]` and rounds to even.
pub fn clamp_even_dimensions(width: f64, height: f64) -> (u16, u16) {
    let mut w = width.max(f64::from(MIN_WIDTH));
    let mut h = height.max(f64::from(MIN_HEIGHT));
    let down = (f64::from(MAX_WIDTH) / w)
        .min(f64::from(MAX_HEIGHT) / h)
        .min(1.0);
    w *= down;
    h *= down;
    let even_w = (w.round() as u16).clamp(MIN_WIDTH, MAX_WIDTH) & !1;
    let even_h = (h.round() as u16).clamp(MIN_HEIGHT, MAX_HEIGHT) & !1;
    (even_w, even_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_windows_and_macos_targets_cleanly() {
        let t = plan_display_target(
            ViewerDisplayMode::Auto,
            1440.0,
            900.0,
            2.0,
            false,
            "windows",
            Some((1920.0, 1080.0)),
            false,
        );
        assert_eq!(
            t,
            ViewerDisplayTarget {
                width: 3840,
                height: 2160,
                scale: 2,
                orientation: Orientation::Landscape,
            }
        );

        let t2 = plan_display_target(
            ViewerDisplayMode::Auto,
            1920.0,
            1080.0,
            1.0,
            true,
            "windows",
            Some((2560.0, 1440.0)),
            false,
        );
        assert_eq!(t2.width, 2560);
        assert_eq!(t2.height, 1440);
        assert_eq!(t2.scale, 1);

        let t3 = plan_display_target(
            ViewerDisplayMode::Auto,
            1500.0,
            1000.0,
            2.0,
            true,
            "macos",
            Some((1500.0, 1000.0)),
            false,
        );
        assert_eq!(t3.width, 3000);
        assert_eq!(t3.height, 2000);
        assert_eq!(t3.scale, 2);

        assert_eq!(recommended_auto_refresh_hz(120, Some(4), false), 120);
        assert_eq!(recommended_auto_refresh_hz(120, Some(40), false), 60);
        assert_eq!(recommended_auto_refresh_hz(120, None, true), 60);
    }

    #[test]
    fn corrective_fallback_fixes_stale_dpi() {
        let req = ViewerDisplayTarget {
            width: 3840,
            height: 2160,
            scale: 2,
            orientation: Orientation::Landscape,
        };
        let fix = corrective_fallback_target(ViewerDisplayMode::Auto, Some(req), 3840, 2160, 1);
        assert_eq!(fix.unwrap().scale, 2);

        let fix2 = corrective_fallback_target(ViewerDisplayMode::Auto, Some(req), 2560, 1600, 2);
        assert_eq!(fix2.unwrap().width, 1920);
        assert_eq!(fix2.unwrap().scale, 1);
    }

    #[test]
    fn topology_planner_handles_virtual_mirror_and_extend_modes() {
        let desired = ViewerDisplayTarget {
            width: 2560,
            height: 1440,
            scale: 1,
            orientation: Orientation::Landscape,
        };
        let primary = DisplaySurfaceDescriptor {
            id: "physical:1".into(),
            is_virtual: false,
            is_primary: true,
            width: 1920,
            height: 1080,
            scale: 1,
        };
        let secondary = DisplaySurfaceDescriptor {
            id: "physical:2".into(),
            is_virtual: false,
            is_primary: false,
            width: 2560,
            height: 1440,
            scale: 1,
        };
        let virt = DisplaySurfaceDescriptor {
            id: "virtual".into(),
            is_virtual: true,
            is_primary: false,
            width: 2560,
            height: 1440,
            scale: 1,
        };

        // Virtual mode provisions when no virtual display exists yet
        assert_eq!(
            plan_display_topology(
                DisplayTopologyMode::Virtual,
                std::slice::from_ref(&primary),
                None,
                desired
            ),
            DisplayPlanAction::ProvisionVirtual { target: desired }
        );
        // Virtual mode keeps active matching virtual display without thrashing
        assert_eq!(
            plan_display_topology(
                DisplayTopologyMode::Virtual,
                &[primary.clone(), virt.clone()],
                Some("virtual"),
                desired
            ),
            DisplayPlanAction::KeepCurrent {
                display_id: "virtual".into()
            }
        );
        // Mirror mode selects primary physical display at its native dimensions
        assert_eq!(
            plan_display_topology(
                DisplayTopologyMode::Mirror,
                &[secondary.clone(), primary.clone(), virt.clone()],
                Some("virtual"),
                desired
            ),
            DisplayPlanAction::SelectDisplay {
                display_id: "physical:1".into(),
                target: ViewerDisplayTarget {
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    orientation: Orientation::Landscape,
                },
            }
        );
        // Extend mode prefers secondary physical display, falling back to virtual
        assert_eq!(
            plan_display_topology(
                DisplayTopologyMode::Extend,
                &[primary.clone(), secondary.clone(), virt.clone()],
                None,
                desired
            ),
            DisplayPlanAction::SelectDisplay {
                display_id: "physical:2".into(),
                target: desired,
            }
        );
        assert_eq!(
            plan_display_topology(
                DisplayTopologyMode::Extend,
                &[primary, virt],
                None,
                desired
            ),
            DisplayPlanAction::SelectDisplay {
                display_id: "virtual".into(),
                target: desired,
            }
        );
    }
}
