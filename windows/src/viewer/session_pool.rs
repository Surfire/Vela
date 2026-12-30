//! Thread-safe, pure-state multi-host session pool (up to 4 concurrent connected hosts) for
//! Windows Desktop Viewer (parity with macOS `VelaViewerSessionPool`).
//!
//! Enforces:
//! 1. Strict single active slot media isolation (`is_slot_active` safe on hot-path worker threads).
//! 2. Capability-gated warm standby (`VideoStreamControl` is sent ONLY if host advertised
//!    `HostDisplaysUpdate`).
//! 3. PC-to-PC `"primary"` default display target + per-host `preferred_display_target` preservation.

use crate::viewer::client_conn::DisconnectKind;
use crate::viewer::display_planner::{ViewerDisplayMode, ViewerDisplayTarget};
use crate::viewer::renderer::{VideoColorRange, resolve_video_color_range};
use crate::viewer::saved_hosts::SavedHost;
use std::collections::HashMap;
use std::sync::Mutex;
use vela_protocol::HostDisplayInfo;

pub const MAX_CONCURRENT_HOSTS: usize = 4;

/// Per-host session state inside [`ViewerSessionPool`].
#[derive(Clone, Debug, PartialEq)]
pub struct ViewerHostSlotState {
    pub id: String,
    pub saved_host: SavedHost,
    pub host_name: String,
    pub host_os: String,
    pub is_connecting: bool,
    pub is_connected: bool,
    pub is_disconnected: bool,
    pub is_handoff_reconnecting: bool,
    pub is_standby: bool,
    pub has_received_first_frame: bool,
    pub disconnect_kind: Option<DisconnectKind>,
    pub disconnect_reason: String,
    pub status_text: String,

    // Display target & v0.6 capability gating
    pub supports_display_target_and_pause: bool,
    pub displays: Vec<HostDisplayInfo>,
    pub active_display_id: String,
    pub virtual_supported: bool,
    pub did_apply_initial_display_target: bool,

    // Media & control preferences / telemetry
    pub host_audio_supported: bool,
    pub audio_enabled: bool,
    pub display_mode: ViewerDisplayMode,
    pub preferred_refresh_hz: u16,
    pub remote_resolution_text: String,
    pub remote_video_size: (u32, u32),
    pub live_fps: u32,
    pub live_rtt_ms: Option<u32>,
    pub remote_bitrate_kbps: u32,
    pub remote_resolved_scale: u8,
    pub did_auto_correct_dpi: bool,
    pub is_likely_wan_route: bool,
    pub last_applied_refresh_hz: u16,
    pub last_requested_target: Option<ViewerDisplayTarget>,
    pub focus_notice_text: Option<String>,
    pub pending_focus_notice_point: (f64, f64),
    pub remote_screen_locked: bool,
    pub color_is_hdr_pq: bool,
    pub negotiated_color_range: Option<String>,
    pub color_range: VideoColorRange,
}

impl ViewerHostSlotState {
    pub fn new(saved_host: SavedHost) -> Self {
        let active_display_id = saved_host.resolved_display_target().to_string();
        let initial_color_range = resolve_video_color_range(None, Some(&saved_host.host_os));
        Self {
            id: saved_host.id.clone(),
            host_name: saved_host.name.clone(),
            host_os: saved_host.host_os.clone(),
            audio_enabled: saved_host.audio_enabled,
            display_mode: saved_host.display_mode,
            preferred_refresh_hz: saved_host.preferred_refresh_hz,
            saved_host,
            is_connecting: true,
            is_connected: false,
            is_disconnected: false,
            is_handoff_reconnecting: false,
            is_standby: false,
            has_received_first_frame: false,
            disconnect_kind: None,
            disconnect_reason: String::new(),
            status_text: "正在建立连接并验证配对权限…".to_string(),
            supports_display_target_and_pause: false,
            displays: Vec::new(),
            active_display_id,
            virtual_supported: false,
            did_apply_initial_display_target: false,
            host_audio_supported: false,
            remote_resolution_text: String::new(),
            remote_video_size: (0, 0),
            live_fps: 0,
            live_rtt_ms: None,
            remote_bitrate_kbps: 0,
            remote_resolved_scale: 1,
            did_auto_correct_dpi: false,
            is_likely_wan_route: false,
            last_applied_refresh_hz: 0,
            last_requested_target: None,
            focus_notice_text: None,
            pending_focus_notice_point: (0.5, 0.5),
            remote_screen_locked: false,
            color_is_hdr_pq: false,
            negotiated_color_range: None,
            color_range: initial_color_range,
        }
    }

    /// Recomputes and stores `self.color_range` from `negotiated_color_range` (if received via
    /// `MediaCapabilitiesV2`) with legacy `host_os` fallback (`"macos"` -> `Full`, else `Limited`).
    pub fn refresh_color_range(&mut self) -> VideoColorRange {
        let resolved =
            resolve_video_color_range(self.negotiated_color_range.as_deref(), Some(&self.host_os));
        self.color_range = resolved;
        resolved
    }

    pub fn should_apply_display_target(&self, planned: ViewerDisplayTarget, force: bool) -> bool {
        if !self.is_connected {
            return false;
        }
        if self.supports_display_target_and_pause && self.active_display_id != "virtual" {
            return false;
        }
        force || self.last_requested_target != Some(planned)
    }

    fn reset_for_reconnect(&mut self, updated_host: Option<SavedHost>, status_text: &str) {
        if let Some(host) = updated_host {
            self.saved_host = host;
            self.host_name = self.saved_host.name.clone();
            self.host_os = self.saved_host.host_os.clone();
        }
        self.audio_enabled = self.saved_host.audio_enabled;
        self.display_mode = self.saved_host.display_mode;
        self.preferred_refresh_hz = self.saved_host.preferred_refresh_hz;

        self.is_connecting = true;
        self.is_connected = false;
        self.is_disconnected = false;
        self.is_handoff_reconnecting = false;
        self.is_standby = false;
        self.has_received_first_frame = false;
        self.disconnect_kind = None;
        self.disconnect_reason.clear();
        self.status_text = status_text.to_string();

        self.supports_display_target_and_pause = false;
        self.displays.clear();
        self.active_display_id = self.saved_host.resolved_display_target().to_string();
        self.virtual_supported = false;
        self.did_apply_initial_display_target = false;

        self.host_audio_supported = false;
        self.remote_resolution_text.clear();
        self.remote_video_size = (0, 0);
        self.live_fps = 0;
        self.live_rtt_ms = None;
        self.remote_bitrate_kbps = 0;
        self.remote_resolved_scale = 1;
        self.did_auto_correct_dpi = false;
        self.is_likely_wan_route = false;
        self.last_applied_refresh_hz = 0;
        self.last_requested_target = None;
        self.focus_notice_text = None;
        self.pending_focus_notice_point = (0.5, 0.5);
        self.remote_screen_locked = false;
        self.color_is_hdr_pq = false;
        self.negotiated_color_range = None;
        self.color_range = resolve_video_color_range(None, Some(&self.host_os));
    }
}

/// Control command emitted by [`ViewerSessionPool`] transitions for wire dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerSlotCommandKind {
    VideoStreamPaused(bool),
    AudioEnabled(bool),
    RequestKeyframe,
    DisplayTarget(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerSlotCommand {
    pub slot_id: String,
    pub kind: ViewerSlotCommandKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenSlotResult {
    pub slot_id: String,
    pub did_switch_existing: bool,
    pub did_reopen_disconnected: bool,
    pub at_capacity: bool,
    pub commands: Vec<ViewerSlotCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchSlotResult {
    pub switched: bool,
    pub commands: Vec<ViewerSlotCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoveSlotResult {
    pub next_active_slot_id: Option<String>,
    pub commands: Vec<ViewerSlotCommand>,
}

/// Result of atomically marking a slot connected under a single pool lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotConnectedOutcome {
    pub is_active: bool,
    pub audio_enabled: bool,
}

#[derive(Default)]
struct PoolInner {
    slots: HashMap<String, ViewerHostSlotState>,
    order: Vec<String>,
    active_id: Option<String>,
}

/// Thread-safe multi-host session pool (up to 4 concurrent hosts with warm standby).
#[derive(Default)]
pub struct ViewerSessionPool {
    inner: Mutex<PoolInner>,
}

impl ViewerSessionPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_slot_id(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_id
            .clone()
    }

    pub fn slot_order(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .order
            .clone()
    }

    pub fn ordered_slots(&self) -> Vec<ViewerHostSlotState> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.order
            .iter()
            .filter_map(|id| g.slots.get(id).cloned())
            .collect()
    }

    pub fn active_slot(&self) -> Option<ViewerHostSlotState> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.active_id
            .as_deref()
            .and_then(|id| g.slots.get(id).cloned())
    }

    pub fn slot(&self, id: &str) -> Option<ViewerHostSlotState> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slots
            .get(id)
            .cloned()
    }

    /// Hot-path gate checked by background media/audio/cursor tasks so standby slots NEVER touch
    /// the shared hardware decoder, swapchain, or audio renderer.
    pub fn is_slot_active(&self, slot_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_id
            .as_deref()
            == Some(slot_id)
    }

    pub fn update_slot<F: FnOnce(&mut ViewerHostSlotState)>(&self, slot_id: &str, f: F) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = g.slots.get_mut(slot_id) {
            f(entry);
        }
    }

    /// Atomically checks whether `slot_id` is active and marks it connected (after `HelloAck`
    /// peer confirmation) under a single `Mutex` acquisition.
    pub fn mark_slot_connected(
        &self,
        slot_id: &str,
        remote_label: &str,
        is_likely_wan: bool,
    ) -> Option<SlotConnectedOutcome> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let is_active = g.active_id.as_deref() == Some(slot_id);
        let entry = g.slots.get_mut(slot_id)?;
        let preserve_last_frame = entry.is_handoff_reconnecting && entry.has_received_first_frame;
        entry.is_connecting = false;
        entry.is_connected = true;
        entry.is_disconnected = false;
        entry.is_handoff_reconnecting = false;
        entry.disconnect_kind = None;
        entry.disconnect_reason.clear();
        entry.has_received_first_frame = preserve_last_frame;
        entry.is_likely_wan_route = is_likely_wan;
        entry.status_text = if preserve_last_frame {
            format!("已恢复会话 · {remote_label}")
        } else {
            format!("已确认连接 · 等待首帧 · {remote_label}")
        };
        entry.is_standby = !is_active;
        Some(SlotConnectedOutcome {
            is_active,
            audio_enabled: entry.audio_enabled,
        })
    }

    /// Marks the active slot as having received and rendered real video frames, updating live
    /// resolution/FPS telemetry under one lock.
    pub fn mark_slot_media_stats(
        &self,
        slot_id: &str,
        fps: u32,
        width: u32,
        height: u32,
        codec_label: &str,
        hw_accel: bool,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = g.slots.get_mut(slot_id) {
            entry.live_fps = fps;
            if width > 0 && height > 0 {
                entry.has_received_first_frame = true;
                entry.remote_video_size = (width, height);
                let hw = if hw_accel { "HW" } else { "SW" };
                entry.remote_resolution_text = format!("{width}x{height} · {codec_label} {hw}");
                if entry.is_connected {
                    entry.status_text = format!("已连接 · {width}x{height}");
                }
            }
        }
    }

    /// Atomically transitions a slot into a visible disconnected/error state (without deleting it
    /// from the viewer tab bar) so pairing rejection or transient network drops stay visible and
    /// actionable. Returns `Some(is_active)` if the slot existed.
    pub fn mark_slot_disconnected(
        &self,
        slot_id: &str,
        kind: DisconnectKind,
        reason: String,
    ) -> Option<bool> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let is_active = g.active_id.as_deref() == Some(slot_id);
        let entry = g.slots.get_mut(slot_id)?;
        entry.is_connecting = false;
        entry.is_connected = false;
        entry.is_disconnected = true;
        entry.is_handoff_reconnecting = false;
        entry.is_standby = false;
        entry.has_received_first_frame = false;
        entry.live_fps = 0;
        entry.live_rtt_ms = None;
        entry.focus_notice_text = None;
        entry.remote_screen_locked = false;
        entry.disconnect_kind = Some(kind);
        entry.status_text = match kind {
            DisconnectKind::PairingRejected => {
                "配对被拒绝（配对码无效或已过期），请重新配对".to_string()
            }
            DisconnectKind::NetworkLost => "网络已中断 · 点击「重新连接」恢复".to_string(),
            DisconnectKind::RemoteClosed => "远程主机已断开连接 · 可点击「重新连接」".to_string(),
            DisconnectKind::UserRequested => "已断开连接".to_string(),
        };
        entry.disconnect_reason = reason;
        Some(is_active)
    }

    /// Cancels an in-flight connecting slot cleanly without deleting the tab, transitioning it
    /// into a ready-to-retry `UserRequested` disconnected state. Returns `Some(is_active)` if the
    /// slot existed and was connecting.
    pub fn cancel_connecting_slot(&self, slot_id: &str) -> Option<bool> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let is_active = g.active_id.as_deref() == Some(slot_id);
        let entry = g.slots.get_mut(slot_id)?;
        if !entry.is_connecting {
            return None;
        }
        entry.is_connecting = false;
        entry.is_connected = false;
        entry.is_disconnected = true;
        entry.is_handoff_reconnecting = false;
        entry.is_standby = false;
        entry.has_received_first_frame = false;
        entry.live_fps = 0;
        entry.live_rtt_ms = None;
        entry.disconnect_kind = Some(DisconnectKind::UserRequested);
        entry.disconnect_reason.clear();
        entry.did_apply_initial_display_target = false;
        entry.did_auto_correct_dpi = false;
        entry.status_text = "已取消连接 · 可点击「重新连接」重试".to_string();
        Some(is_active)
    }

    /// Prepares a disconnected slot for in-place reconnection, returning its `SavedHost`.
    pub fn mark_slot_reconnecting(&self, slot_id: &str) -> Option<SavedHost> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.slots.get_mut(slot_id)?;
        entry.reset_for_reconnect(None, "正在重新连接并验证配对权限…");
        Some(entry.saved_host.clone())
    }

    /// Marks `slot_id` as undergoing a seamless remote session handoff (`"正在切换远程会话…"`),
    /// keeping `has_received_first_frame` and `remote_video_size` intact so the D3D11 canvas
    /// continues displaying the last rendered frame without flashing black or exiting fullscreen.
    pub fn mark_slot_handoff_reconnecting(
        &self,
        slot_id: &str,
        status_text: &str,
    ) -> Option<SavedHost> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.slots.get_mut(slot_id)?;
        entry.is_handoff_reconnecting = true;
        entry.is_connecting = true;
        entry.is_connected = false;
        entry.is_disconnected = false;
        entry.disconnect_kind = None;
        entry.disconnect_reason.clear();
        entry.status_text = status_text.to_string();
        entry.live_fps = 0;
        entry.did_apply_initial_display_target = false;
        entry.did_auto_correct_dpi = false;
        entry.focus_notice_text = None;
        Some(entry.saved_host.clone())
    }

    pub fn open_slot(&self, host: SavedHost) -> OpenSlotResult {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing_id) = find_existing_slot_id(&g, &host) {
            let was_disconnected = g.slots.get(&existing_id).is_some_and(|s| s.is_disconnected);
            let sw = switch_to_slot_locked(&mut g, &existing_id);
            if was_disconnected && let Some(entry) = g.slots.get_mut(&existing_id) {
                entry.reset_for_reconnect(Some(host), "正在建立连接并验证配对权限…");
                return OpenSlotResult {
                    slot_id: existing_id,
                    did_switch_existing: false,
                    did_reopen_disconnected: true,
                    at_capacity: false,
                    commands: sw.commands,
                };
            }
            return OpenSlotResult {
                slot_id: existing_id,
                did_switch_existing: true,
                did_reopen_disconnected: false,
                at_capacity: false,
                commands: sw.commands,
            };
        }

        if g.order.len() >= MAX_CONCURRENT_HOSTS {
            return OpenSlotResult {
                slot_id: g.active_id.clone().unwrap_or_default(),
                did_switch_existing: false,
                did_reopen_disconnected: false,
                at_capacity: true,
                commands: Vec::new(),
            };
        }

        let mut cmds = Vec::new();
        if let Some(prev_id) = g.active_id.clone()
            && let Some(prev) = g.slots.get_mut(&prev_id)
        {
            prev.is_standby = true;
            if prev.is_connected {
                if prev.supports_display_target_and_pause {
                    cmds.push(ViewerSlotCommand {
                        slot_id: prev_id.clone(),
                        kind: ViewerSlotCommandKind::VideoStreamPaused(true),
                    });
                }
                cmds.push(ViewerSlotCommand {
                    slot_id: prev_id,
                    kind: ViewerSlotCommandKind::AudioEnabled(false),
                });
            }
        }

        let created = ViewerHostSlotState::new(host);
        let id = created.id.clone();
        g.slots.insert(id.clone(), created);
        g.order.push(id.clone());
        g.active_id = Some(id.clone());

        OpenSlotResult {
            slot_id: id,
            did_switch_existing: false,
            did_reopen_disconnected: false,
            at_capacity: false,
            commands: cmds,
        }
    }

    pub fn switch_to_slot(&self, target_slot_id: &str) -> SwitchSlotResult {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        switch_to_slot_locked(&mut g, target_slot_id)
    }

    pub fn cycle_slot(&self, forward: bool) -> SwitchSlotResult {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.order.len() <= 1 {
            return SwitchSlotResult {
                switched: false,
                commands: Vec::new(),
            };
        }
        let Some(cur) = g.active_id.as_deref() else {
            return SwitchSlotResult {
                switched: false,
                commands: Vec::new(),
            };
        };
        let Some(idx) = g.order.iter().position(|id| id == cur) else {
            return SwitchSlotResult {
                switched: false,
                commands: Vec::new(),
            };
        };
        let count = g.order.len();
        let next_idx = if forward {
            (idx + 1) % count
        } else {
            (idx + count - 1) % count
        };
        let target = g.order[next_idx].clone();
        switch_to_slot_locked(&mut g, &target)
    }

    pub fn slot_id_at_shortcut(&self, number_1_based: usize) -> Option<String> {
        if number_1_based == 0 {
            return None;
        }
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.order.get(number_1_based - 1).cloned()
    }

    pub fn handle_host_displays_update(
        &self,
        slot_id: &str,
        displays: Vec<HostDisplayInfo>,
        active_display_id: String,
        virtual_supported: bool,
    ) -> Vec<ViewerSlotCommand> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let is_active = g.active_id.as_deref() == Some(slot_id);
        let Some(entry) = g.slots.get_mut(slot_id) else {
            return Vec::new();
        };

        entry.supports_display_target_and_pause = true;
        entry.displays = displays;
        entry.active_display_id = active_display_id.clone();
        entry.virtual_supported = virtual_supported;

        let mut cmds = Vec::new();
        if !is_active {
            entry.is_standby = true;
            if entry.is_connected {
                cmds.push(ViewerSlotCommand {
                    slot_id: slot_id.to_string(),
                    kind: ViewerSlotCommandKind::VideoStreamPaused(true),
                });
            }
        } else if !entry.did_apply_initial_display_target {
            entry.did_apply_initial_display_target = true;
            let desired = entry.saved_host.resolved_display_target().to_string();
            let available = entry.displays.iter().any(|d| d.id == desired);
            if desired != active_display_id && available {
                entry.active_display_id = desired.clone();
                cmds.push(ViewerSlotCommand {
                    slot_id: slot_id.to_string(),
                    kind: ViewerSlotCommandKind::DisplayTarget(desired),
                });
            }
        }
        cmds
    }

    /// Updates `saved_host` metadata on `slot_id` without renaming the runtime `slot_id` key, so
    /// background media/control callbacks carrying `slot_id` stay aligned with `active_id`.
    pub fn reconcile_persisted_host(
        &self,
        slot_id: &str,
        saved_host: SavedHost,
    ) -> (String, Option<String>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.slots.contains_key(slot_id) {
            return (slot_id.to_string(), None);
        }
        let dup_id = g
            .order
            .iter()
            .find(|id| {
                id.as_str() != slot_id
                    && g.slots
                        .get(id.as_str())
                        .is_some_and(|s| s.saved_host.id == saved_host.id)
            })
            .cloned();
        if let Some(entry) = g.slots.get_mut(slot_id) {
            if entry.host_name.is_empty() {
                entry.host_name = saved_host.name.clone();
            }
            entry.saved_host = saved_host;
        }
        (slot_id.to_string(), dup_id)
    }

    /// Returns all active runtime `slot_id` keys matching either runtime `slot_id` directly OR
    /// `slot.saved_host.id` (so deleting a persisted host cleanly disconnects slots whose runtime
    /// `slot_id` originated from a draft/discovered UUID before `reconcile_persisted_host`).
    pub fn find_slot_ids_matching(&self, id_or_saved_host_id: &str) -> Vec<String> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.order
            .iter()
            .filter(|runtime_id| {
                runtime_id.as_str() == id_or_saved_host_id
                    || g.slots
                        .get(runtime_id.as_str())
                        .is_some_and(|s| s.saved_host.id == id_or_saved_host_id)
            })
            .cloned()
            .collect()
    }

    pub fn remove_slot(&self, slot_id: &str) -> RemoveSlotResult {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.slots.remove(slot_id);
        g.order.retain(|id| id != slot_id);

        if g.active_id.as_deref() != Some(slot_id) {
            return RemoveSlotResult {
                next_active_slot_id: g.active_id.clone(),
                commands: Vec::new(),
            };
        }

        let Some(next_id) = g.order.first().cloned() else {
            g.active_id = None;
            return RemoveSlotResult {
                next_active_slot_id: None,
                commands: Vec::new(),
            };
        };

        g.active_id = Some(next_id.clone());
        let mut cmds = Vec::new();
        if let Some(next) = g.slots.get_mut(&next_id) {
            next.is_standby = false;
            if next.is_connected {
                if next.supports_display_target_and_pause {
                    cmds.push(ViewerSlotCommand {
                        slot_id: next_id.clone(),
                        kind: ViewerSlotCommandKind::VideoStreamPaused(false),
                    });
                }
                cmds.push(ViewerSlotCommand {
                    slot_id: next_id.clone(),
                    kind: ViewerSlotCommandKind::RequestKeyframe,
                });
                cmds.push(ViewerSlotCommand {
                    slot_id: next_id.clone(),
                    kind: ViewerSlotCommandKind::AudioEnabled(next.audio_enabled),
                });
            }
        }
        RemoveSlotResult {
            next_active_slot_id: Some(next_id),
            commands: cmds,
        }
    }

    pub fn clear_all(&self) -> Vec<String> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let ids = std::mem::take(&mut g.order);
        g.slots.clear();
        g.active_id = None;
        ids
    }
}

fn find_existing_slot_id(g: &PoolInner, host: &SavedHost) -> Option<String> {
    if g.slots.contains_key(&host.id) {
        return Some(host.id.clone());
    }
    let fp = host.fingerprint.trim().to_ascii_lowercase();
    let p2p = host.p2p_endpoint_id.trim();
    for id in &g.order {
        if let Some(existing) = g.slots.get(id) {
            if !fp.is_empty() && existing.saved_host.fingerprint == fp {
                return Some(id.clone());
            }
            if !p2p.is_empty() && existing.saved_host.p2p_endpoint_id == p2p {
                return Some(id.clone());
            }
        }
    }
    None
}

fn switch_to_slot_locked(g: &mut PoolInner, target_slot_id: &str) -> SwitchSlotResult {
    if !g.slots.contains_key(target_slot_id) || g.active_id.as_deref() == Some(target_slot_id) {
        return SwitchSlotResult {
            switched: false,
            commands: Vec::new(),
        };
    }

    let mut cmds = Vec::new();
    if let Some(prev_id) = g.active_id.clone()
        && let Some(prev) = g.slots.get_mut(&prev_id)
    {
        prev.is_standby = true;
        if prev.is_connected {
            if prev.supports_display_target_and_pause {
                cmds.push(ViewerSlotCommand {
                    slot_id: prev_id.clone(),
                    kind: ViewerSlotCommandKind::VideoStreamPaused(true),
                });
            }
            cmds.push(ViewerSlotCommand {
                slot_id: prev_id,
                kind: ViewerSlotCommandKind::AudioEnabled(false),
            });
        }
    }

    g.active_id = Some(target_slot_id.to_string());
    if let Some(incoming) = g.slots.get_mut(target_slot_id) {
        incoming.is_standby = false;
        if incoming.is_connected {
            if incoming.supports_display_target_and_pause {
                cmds.push(ViewerSlotCommand {
                    slot_id: target_slot_id.to_string(),
                    kind: ViewerSlotCommandKind::VideoStreamPaused(false),
                });
            }
            cmds.push(ViewerSlotCommand {
                slot_id: target_slot_id.to_string(),
                kind: ViewerSlotCommandKind::RequestKeyframe,
            });
            cmds.push(ViewerSlotCommand {
                slot_id: target_slot_id.to_string(),
                kind: ViewerSlotCommandKind::AudioEnabled(incoming.audio_enabled),
            });
        }
    }

    SwitchSlotResult {
        switched: true,
        commands: cmds,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::display_planner::ViewerDisplayMode;

    fn sample_host(id: &str, fp: &str) -> SavedHost {
        SavedHost {
            id: id.into(),
            name: id.into(),
            host_os: "windows".into(),
            lan_ip: "192.168.1.62".into(),
            tailscale_ip: String::new(),
            global_ipv6s: Vec::new(),
            port: 47890,
            fingerprint: fp.into(),
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 0,
            audio_enabled: true,
            preferred_display_target: None,
            last_connected_at: 1,
        }
    }

    #[test]
    fn multi_host_warm_standby_and_primary_default_work() {
        let pool = ViewerSessionPool::new();
        let h1 = sample_host("win-a", &"aa".repeat(32));
        let h2 = sample_host("mac-b", &"bb".repeat(32));

        let o1 = pool.open_slot(h1);
        assert_eq!(o1.slot_id, "win-a");
        assert!(pool.is_slot_active("win-a"));
        pool.update_slot("win-a", |s| s.is_connected = true);

        // Host reports virtual active initially -> PC-to-PC viewer requests "primary" automatically
        let cmds = pool.handle_host_displays_update(
            "win-a",
            vec![
                HostDisplayInfo {
                    id: "virtual".into(),
                    name: "Virtual".into(),
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    is_primary: false,
                    is_virtual: true,
                },
                HostDisplayInfo {
                    id: "primary".into(),
                    name: "Display 1".into(),
                    width: 3840,
                    height: 2160,
                    scale: 2,
                    is_primary: true,
                    is_virtual: false,
                },
            ],
            "virtual".into(),
            true,
        );
        assert_eq!(
            cmds,
            vec![ViewerSlotCommand {
                slot_id: "win-a".into(),
                kind: ViewerSlotCommandKind::DisplayTarget("primary".into()),
            }]
        );

        // Opening 2nd host pauses 1st host and mutes its audio
        let o2 = pool.open_slot(h2);
        assert_eq!(o2.slot_id, "mac-b");
        assert!(!pool.is_slot_active("win-a"));
        assert!(pool.is_slot_active("mac-b"));
        assert_eq!(
            o2.commands,
            vec![
                ViewerSlotCommand {
                    slot_id: "win-a".into(),
                    kind: ViewerSlotCommandKind::VideoStreamPaused(true),
                },
                ViewerSlotCommand {
                    slot_id: "win-a".into(),
                    kind: ViewerSlotCommandKind::AudioEnabled(false),
                },
            ]
        );

        // Switching back to slot 1 resumes video + requests IDR + restores audio
        pool.update_slot("mac-b", |s| {
            s.is_connected = true;
            s.supports_display_target_and_pause = true;
        });
        let sw = pool.switch_to_slot("win-a");
        assert!(sw.switched);
        assert!(pool.is_slot_active("win-a"));
        assert!(sw.commands.contains(&ViewerSlotCommand {
            slot_id: "win-a".into(),
            kind: ViewerSlotCommandKind::VideoStreamPaused(false),
        }));
        assert!(sw.commands.contains(&ViewerSlotCommand {
            slot_id: "win-a".into(),
            kind: ViewerSlotCommandKind::RequestKeyframe,
        }));
    }

    #[test]
    fn mark_slot_connected_completes_within_timeout_without_reentrant_deadlock() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        use std::time::Duration;

        let pool = Arc::new(ViewerSessionPool::new());
        let h1 = sample_host("win-first", &"11".repeat(32));
        let mut h2 = sample_host("mac-second", &"22".repeat(32));
        h2.host_os = "macos".into();
        h2.audio_enabled = false;

        // Open first slot (active) and second slot (becomes active, pushing first to standby).
        let o1 = pool.open_slot(h1);
        assert_eq!(o1.slot_id, "win-first");

        // Spin concurrent background active-state readers mirroring video/audio/cursor callbacks.
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let pool_bg = Arc::clone(&pool);
        let reader = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let _ = pool_bg.is_slot_active("win-first");
                let _ = pool_bg.is_slot_active("mac-second");
                std::thread::yield_now();
            }
        });

        let (done_tx, done_rx) = mpsc::channel();
        let pool_worker = Arc::clone(&pool);
        std::thread::spawn(move || {
            // 1. First-connect on active slot must complete without self-deadlock.
            let first = pool_worker
                .mark_slot_connected("win-first", "192.168.1.62:47890", false)
                .expect("first slot should exist");
            assert!(first.is_active);
            assert!(first.audio_enabled);
            let s1 = pool_worker.slot("win-first").expect("slot 1");
            assert!(!s1.is_connecting);
            assert!(s1.is_connected);
            assert!(!s1.is_standby);
            assert!(!s1.is_likely_wan_route);
            assert_eq!(s1.status_text, "已确认连接 · 等待首帧 · 192.168.1.62:47890");

            // 2. Open 2nd host, then switch back to 1st BEFORE 2nd finishes connecting -> 2nd
            //    connects while standby, verifying both active and standby branches under 1 lock.
            let o2 = pool_worker.open_slot(h2);
            assert_eq!(o2.slot_id, "mac-second");
            assert!(pool_worker.switch_to_slot("win-first").switched);

            let second = pool_worker
                .mark_slot_connected("mac-second", "100.64.0.9:47890", true)
                .expect("second slot should exist");
            assert!(!second.is_active);
            assert!(!second.audio_enabled);
            let s2 = pool_worker.slot("mac-second").expect("slot 2");
            assert!(!s2.is_connecting);
            assert!(s2.is_connected);
            assert!(s2.is_standby);
            assert!(s2.is_likely_wan_route);

            // 3. Switch to 2nd host and back to 1st cleanly.
            assert!(pool_worker.switch_to_slot("mac-second").switched);
            assert!(pool_worker.is_slot_active("mac-second"));
            assert!(pool_worker.switch_to_slot("win-first").switched);
            assert!(pool_worker.is_slot_active("win-first"));

            // Missing slot returns None cleanly.
            assert!(
                pool_worker
                    .mark_slot_connected("missing-slot", "127.0.0.1:47890", false)
                    .is_none()
            );
            let _ = done_tx.send(());
        });

        let wait_res = done_rx.recv_timeout(Duration::from_secs(2));
        stop.store(true, Ordering::Relaxed);
        let _ = reader.join();
        assert!(
            wait_res.is_ok(),
            "mark_slot_connected deadlocked or exceeded 2s timeout"
        );
    }

    #[test]
    fn find_slot_ids_matching_resolves_both_runtime_slot_id_and_saved_host_id() {
        let pool = ViewerSessionPool::new();
        let fp = "cc".repeat(32);
        let draft = sample_host("draft-temp-uuid", &fp);
        let open = pool.open_slot(draft);
        assert_eq!(open.slot_id, "draft-temp-uuid");

        // Persist merges draft into an already-saved host with a different persisted ID.
        let persisted = sample_host("saved-host-42", &fp);
        let (final_id, dup_id) = pool.reconcile_persisted_host("draft-temp-uuid", persisted);
        assert_eq!(final_id, "draft-temp-uuid");
        assert_eq!(dup_id, None);

        // ViewerDeleteSaved passes `saved-host-42`; MUST match runtime slot `draft-temp-uuid`!
        assert_eq!(
            pool.find_slot_ids_matching("saved-host-42"),
            vec!["draft-temp-uuid".to_string()]
        );
        // Runtime slot_id also matches directly.
        assert_eq!(
            pool.find_slot_ids_matching("draft-temp-uuid"),
            vec!["draft-temp-uuid".to_string()]
        );
        assert!(pool.find_slot_ids_matching("unrelated-id").is_empty());
    }

    #[test]
    fn reconnect_and_reopen_reset_stale_state_refresh_prefs_and_update_active_display_id() {
        let pool = ViewerSessionPool::new();
        let fp = "dd".repeat(32);
        let h1 = sample_host("win-r", &fp);
        let open = pool.open_slot(h1);
        assert_eq!(open.slot_id, "win-r");
        pool.mark_slot_connected("win-r", "192.168.1.50:47890", true);

        // 1. Auto-switch from "virtual" to "primary" optimistically updates active_display_id.
        let cmds = pool.handle_host_displays_update(
            "win-r",
            vec![
                HostDisplayInfo {
                    id: "virtual".into(),
                    name: "Virtual".into(),
                    width: 1920,
                    height: 1080,
                    scale: 1,
                    is_primary: false,
                    is_virtual: true,
                },
                HostDisplayInfo {
                    id: "primary".into(),
                    name: "Primary".into(),
                    width: 2560,
                    height: 1440,
                    scale: 1,
                    is_primary: true,
                    is_virtual: false,
                },
            ],
            "virtual".into(),
            true,
        );
        assert_eq!(
            cmds,
            vec![ViewerSlotCommand {
                slot_id: "win-r".into(),
                kind: ViewerSlotCommandKind::DisplayTarget("primary".into()),
            }]
        );
        assert_eq!(
            pool.slot("win-r").unwrap().active_display_id,
            "primary",
            "handle_host_displays_update must optimistically update active_display_id"
        );

        // Pollute runtime slot state before disconnect.
        pool.update_slot("win-r", |s| {
            s.remote_screen_locked = true;
            s.focus_notice_text = Some("Local HID active".into());
            s.pending_focus_notice_point = (0.2, 0.8);
            s.host_audio_supported = true;
            s.remote_resolution_text = "3840x2160 · HEVC HW".into();
            s.remote_video_size = (3840, 2160);
            s.remote_bitrate_kbps = 24_000;
            s.remote_resolved_scale = 2;
            s.last_applied_refresh_hz = 120;
            s.color_is_hdr_pq = true;
            // Simulate saved_host prefs diverging from runtime fields before reconnect.
            s.saved_host.audio_enabled = false;
            s.saved_host.display_mode = ViewerDisplayMode::Hd1080p;
            s.saved_host.preferred_refresh_hz = 60;
        });

        pool.mark_slot_disconnected("win-r", DisconnectKind::NetworkLost, "timeout".into());
        let after_disc = pool.slot("win-r").unwrap();
        assert!(!after_disc.remote_screen_locked);
        assert!(after_disc.focus_notice_text.is_none());

        // 2. mark_slot_reconnecting resets all stale fields & refreshes SavedHost prefs.
        pool.update_slot("win-r", |s| {
            s.remote_screen_locked = true;
            s.focus_notice_text = Some("stale".into());
        });
        assert!(pool.mark_slot_reconnecting("win-r").is_some());
        let reconnecting = pool.slot("win-r").unwrap();
        assert!(reconnecting.is_connecting);
        assert!(!reconnecting.is_connected);
        assert!(!reconnecting.is_disconnected);
        assert!(!reconnecting.remote_screen_locked);
        assert!(reconnecting.focus_notice_text.is_none());
        assert_eq!(reconnecting.pending_focus_notice_point, (0.5, 0.5));
        assert!(!reconnecting.supports_display_target_and_pause);
        assert!(reconnecting.displays.is_empty());
        assert!(!reconnecting.virtual_supported);
        assert!(!reconnecting.host_audio_supported);
        assert!(!reconnecting.did_apply_initial_display_target);
        assert!(!reconnecting.did_auto_correct_dpi);
        assert!(!reconnecting.color_is_hdr_pq);
        assert_eq!(reconnecting.remote_video_size, (0, 0));
        assert!(reconnecting.remote_resolution_text.is_empty());
        assert_eq!(reconnecting.remote_resolved_scale, 1);
        assert_eq!(reconnecting.active_display_id, "primary");
        assert!(!reconnecting.audio_enabled);
        assert_eq!(reconnecting.display_mode, ViewerDisplayMode::Hd1080p);
        assert_eq!(reconnecting.preferred_refresh_hz, 60);

        // 3. open_slot on a disconnected slot resets stale state & adopts updated SavedHost prefs.
        pool.update_slot("win-r", |s| {
            s.supports_display_target_and_pause = true;
            s.host_audio_supported = true;
            s.remote_screen_locked = true;
            s.focus_notice_text = Some("stale2".into());
            s.color_is_hdr_pq = true;
            s.displays.push(HostDisplayInfo {
                id: "virtual".into(),
                name: "V".into(),
                width: 1280,
                height: 720,
                scale: 1,
                is_primary: false,
                is_virtual: true,
            });
        });
        pool.mark_slot_disconnected("win-r", DisconnectKind::RemoteClosed, "closed".into());

        let mut updated = sample_host("win-r", &fp);
        updated.name = "Renamed Studio".into();
        updated.host_os = "macos".into();
        updated.audio_enabled = true;
        updated.display_mode = ViewerDisplayMode::Retina2x;
        updated.preferred_refresh_hz = 120;
        updated.preferred_display_target = Some("virtual".into());

        let reopened = pool.open_slot(updated);
        assert!(reopened.did_reopen_disconnected);
        let slot = pool.slot("win-r").unwrap();
        assert_eq!(slot.host_name, "Renamed Studio");
        assert_eq!(slot.host_os, "macos");
        assert!(slot.audio_enabled);
        assert_eq!(slot.display_mode, ViewerDisplayMode::Retina2x);
        assert_eq!(slot.preferred_refresh_hz, 120);
        assert_eq!(slot.active_display_id, "virtual");
        assert!(!slot.remote_screen_locked);
        assert!(slot.focus_notice_text.is_none());
        assert!(!slot.supports_display_target_and_pause);
        assert!(slot.displays.is_empty());
        assert!(!slot.host_audio_supported);
        assert!(!slot.color_is_hdr_pq);

        // 4. Standby virtual display resized while inactive triggers adaptive resize on switch back.
        let mut standby_host = sample_host("mac-standby", &"ee".repeat(32));
        standby_host.preferred_display_target = Some("virtual".into());
        let _ = pool.open_slot(standby_host);
        let _ = pool.mark_slot_connected("mac-standby", "192.168.1.51:47890", false);
        let old_target = ViewerDisplayTarget {
            width: 1920,
            height: 1080,
            scale: 1,
            orientation: vela_protocol::Orientation::Landscape,
        };
        let resized_target = ViewerDisplayTarget {
            width: 2560,
            height: 1440,
            scale: 2,
            orientation: vela_protocol::Orientation::Landscape,
        };
        pool.update_slot("mac-standby", |s| {
            s.supports_display_target_and_pause = true;
            s.active_display_id = "virtual".into();
            s.last_requested_target = Some(old_target);
        });
        assert!(pool.switch_to_slot("win-r").switched);
        // Switch back to standby host after viewer window resized/went fullscreen.
        assert!(pool.switch_to_slot("mac-standby").switched);
        let active = pool.active_slot().unwrap();
        assert!(
            !active.should_apply_display_target(old_target, false),
            "unchanged target should not re-send SetOrientation"
        );
        assert!(
            active.should_apply_display_target(resized_target, false),
            "resized window while on standby must trigger adaptive resize on activate_switched_slot"
        );
    }
}
