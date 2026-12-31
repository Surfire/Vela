//! Single-source-of-truth, zero-allocation Content-Aware Budget & Progressive In-Stream
//! Refinement Engine (`vision.rs`).
//!
//! Shared directly by Windows Host (via DXGI `DirtyRects` + `MoveRects` metadata with `0.0ms`
//! pixel readback) and macOS Host (via `vela_vision_*` C-ABI POD fed by a `<= 15Hz` 16×16 luma
//! grid from Plane 0 of the resident IOSurface):
//! - **Pan-vs-Redraw Novelty Estimation**: distinguishes uniform scrolling/panning (`moved_ratio`
//!   high -> `novelty = changed * (1 - moved)^2` low) from full-screen high-entropy redraws
//!   (`HighMotion` / `SceneCut`), preventing scroll blur and 600+ KiB frame explosions.
//! - **Cursor-Blink Immunity**: localized UI changes (`changed_permille < 15`, i.e. `< 1.5%`
//!   screen area) classify as `UiLocalEdit` and NEVER cancel or thrash idle refinement.
//! - **Single-Stream Progressive Refinement**: replaces the legacy dual-stream unlocked PNG
//!   `StillOverlay` side-channel with 1–2 lightweight low-QP in-stream P-frames (`Pass1` at
//!   `+120ms`, `Pass2` at `+320ms`), immediately preempted by real motion and gated off whenever
//!   transport `pacer_queue_delay_ms > 0`.
//! - **Zero-Allocation Fixed-Layout POD**: `#[repr(C)]`, `Copy`, `0` heap allocations forever.

use crate::abr::{ABR_HARD_MAX_KBPS, ABR_MIN_KBPS};

/// Sparse luma probe side length (`16 × 16 = 256` bytes total).
pub const VISION_LUMA_GRID_DIM: usize = 16;
/// Total cell count of the sparse luma probe (`256` bytes).
pub const VISION_LUMA_GRID_LEN: usize = VISION_LUMA_GRID_DIM * VISION_LUMA_GRID_DIM;
/// Minimum per-cell luma delta (`> 4` on `0..=255`) counted as visually changed (filters 8-bit noise).
pub const VISION_LUMA_DIFF_THRESHOLD: u8 = 4;
/// Minimum changed-area ratio (`1.5%` = `15 / 1000`) required to count as real motion rather than
/// a blinking text caret or 1 Hz status-bar clock tick.
pub const VISION_LOCAL_EDIT_MAX_PERMILLE: u16 = 15;
/// Minimum `moved_permille` (`35%`) required to classify a frame as `ScrollPan`.
pub const VISION_SCROLL_PAN_MIN_MOVED_PERMILLE: u16 = 350;
/// Novelty threshold (`>= 45%`) classifying an abrupt full-screen redraw as `SceneCut`.
pub const VISION_SCENE_CUT_MIN_NOVELTY_PERMILLE: u16 = 450;
/// Novelty threshold (`>= 12%`) classifying sustained motion/gaming as `HighMotion`.
pub const VISION_HIGH_MOTION_MIN_NOVELTY_PERMILLE: u16 = 120;
/// Idle settle delay (`120ms`) after real motion before emitting Refine Pass 1 (non-keyframe P-frame).
pub const VISION_REFINE_PASS1_DELAY_NS: i64 = 120_000_000;
/// Idle settle delay (`320ms`) after real motion before emitting optional Refine Pass 2.
pub const VISION_REFINE_PASS2_DELAY_NS: i64 = 320_000_000;
/// Minimum WAN bitrate (`6 Mbps`) required before emitting optional Refine Pass 2 (`Pass1` still runs).
pub const VISION_REFINE_PASS2_MIN_WAN_KBPS: u32 = 6_000;
/// Target `MaxQP` hint for Refine Pass 1 (crisp text convergence without IDR overhead).
pub const VISION_REFINE_PASS1_MAX_QP: u8 = 24;
/// Target `MaxQP` hint for Refine Pass 2 (near-lossless static text convergence).
pub const VISION_REFINE_PASS2_MAX_QP: u8 = 18;

/// Content scene classification emitted by [`VisionEngine`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionSceneClass {
    Static = 0,
    UiLocalEdit = 1,
    ScrollPan = 2,
    HighMotion = 3,
    SceneCut = 4,
}

/// Progressive in-stream refinement pass stage.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisionRefinePass {
    None = 0,
    Pass1 = 1,
    Pass2 = 2,
}

/// Fixed-layout C-ABI POD encoding directive returned by [`VisionEngine`].
/// Size = 16 bytes, 4-byte aligned, zero implicit padding.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisionDirective {
    /// [`VisionSceneClass`] discriminant (`0..=4`).
    pub scene_class: u8,
    /// [`VisionRefinePass`] discriminant (`0..=2`).
    pub refine_pass: u8,
    /// `1` when caller should emit a non-keyframe refinement P-frame now, `0` otherwise.
    pub is_refinement_frame: u8,
    /// Suggested `MaxQP` override (`0` = use encoder default / restore normal QP ceiling).
    pub max_qp_hint: u8,
    /// Content-aware effective target bitrate (kbps) bounded cleanly by network budget.
    pub effective_bitrate_kbps: u32,
    /// Single-frame VBV byte ceiling hint preventing 600+ KiB bursts on high-entropy scenes.
    pub max_frame_bytes_hint: u32,
    /// Computed frame novelty in permille (`0..=1000`, `changed * (1 - moved)^2`).
    pub novelty_permille: u16,
    /// Estimated uniform translation / scroll fraction in permille (`0..=1000`).
    pub moved_permille: u16,
}

impl Default for VisionDirective {
    fn default() -> Self {
        Self {
            scene_class: VisionSceneClass::Static as u8,
            refine_pass: VisionRefinePass::None as u8,
            is_refinement_frame: 0,
            max_qp_hint: 0,
            effective_bitrate_kbps: ABR_MIN_KBPS,
            max_frame_bytes_hint: 64 * 1024,
            novelty_permille: 0,
            moved_permille: 0,
        }
    }
}

/// Fixed-layout C-ABI POD state for Vela's Content-Aware Budget & Progressive In-Stream
/// Refinement Engine (`296` bytes, 8-byte aligned, `Copy`, strictly `0` heap allocations).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VisionEngine {
    width: u16,
    height: u16,
    target_fps: u8,
    has_prev_luma: u8,
    refine_stage_done: u8,
    needs_refine: u8,
    last_scene_class: u8,
    last_was_high_motion: u8,
    _pad0: [u8; 6],
    last_motion_ns: i64,
    last_frame_ns: i64,
    last_encoded_bytes: u32,
    ema_novelty_permille: u16,
    ema_moved_permille: u16,
    prev_luma: [u8; VISION_LUMA_GRID_LEN],
}

impl Default for VisionEngine {
    fn default() -> Self {
        Self::new(1920, 1080, 60)
    }
}

impl VisionEngine {
    pub const fn new(width: u16, height: u16, target_fps: u8) -> Self {
        let clamped_w = if width < 64 { 1920 } else { width };
        let clamped_h = if height < 64 { 1080 } else { height };
        let clamped_fps = if target_fps < 15 {
            60
        } else if target_fps > 120 {
            120
        } else {
            target_fps
        };
        Self {
            width: clamped_w,
            height: clamped_h,
            target_fps: clamped_fps,
            has_prev_luma: 0,
            refine_stage_done: 0,
            needs_refine: 0,
            last_scene_class: VisionSceneClass::Static as u8,
            last_was_high_motion: 0,
            _pad0: [0; 6],
            last_motion_ns: 0,
            last_frame_ns: 0,
            last_encoded_bytes: 0,
            ema_novelty_permille: 0,
            ema_moved_permille: 0,
            prev_luma: [0; VISION_LUMA_GRID_LEN],
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.width, self.height, self.target_fps);
    }

    pub fn set_geometry(&mut self, width: u16, height: u16, target_fps: u8) {
        let next_w = if width < 64 { self.width } else { width };
        let next_h = if height < 64 { self.height } else { height };
        let next_fps = target_fps.clamp(15, 120);
        if next_w != self.width || next_h != self.height {
            self.width = next_w;
            self.height = next_h;
            self.has_prev_luma = 0;
        }
        self.target_fps = next_fps;
    }

    pub fn last_scene_class(&self) -> VisionSceneClass {
        match self.last_scene_class {
            1 => VisionSceneClass::UiLocalEdit,
            2 => VisionSceneClass::ScrollPan,
            3 => VisionSceneClass::HighMotion,
            4 => VisionSceneClass::SceneCut,
            _ => VisionSceneClass::Static,
        }
    }

    pub fn needs_refine(&self) -> bool {
        self.needs_refine != 0
    }

    pub fn refine_stage_done(&self) -> u8 {
        self.refine_stage_done
    }

    /// Evaluates one live video frame using a 16×16 sparse luma probe (e.g. macOS IOSurface Plane 0).
    ///
    /// Computes both direct cell difference (`changed_permille`) and uniform ±1/±2 grid shift
    /// correlation (`moved_permille`), then delegates to [`Self::on_frame_rects`].
    pub fn on_frame_luma(
        &mut self,
        now_ns: i64,
        luma_16x16: &[u8; VISION_LUMA_GRID_LEN],
        network_budget_kbps: u32,
        is_lan: bool,
    ) -> VisionDirective {
        if self.has_prev_luma == 0 {
            self.prev_luma.copy_from_slice(luma_16x16);
            self.has_prev_luma = 1;
            // Treat first frame of a stream/resize as a clean SceneCut so post-start idle refines.
            return self.on_frame_rects(now_ns, 1000, 0, network_budget_kbps, is_lan);
        }

        let (changed_permille, moved_permille) =
            estimate_luma_change_and_pan(&self.prev_luma, luma_16x16);
        self.prev_luma.copy_from_slice(luma_16x16);
        self.on_frame_rects(
            now_ns,
            changed_permille,
            moved_permille,
            network_budget_kbps,
            is_lan,
        )
    }

    /// Evaluates one live video frame directly from OS-native changed/moved surface coverage ratios
    /// in permille (`0..=1000`), e.g. Windows DXGI `GetFrameDirtyRects` + `GetFrameMoveRects` with
    /// zero GPU/CPU pixel readback.
    pub fn on_frame_rects(
        &mut self,
        now_ns: i64,
        changed_permille: u16,
        moved_permille: u16,
        network_budget_kbps: u32,
        is_lan: bool,
    ) -> VisionDirective {
        let changed = changed_permille.min(1000);
        // Move coverage cannot logically exceed total touched area (`changed.max(moved)`).
        let moved = moved_permille.min(1000);
        let total_touched = changed.max(moved);

        // TailVision-inspired novelty metric: `changed * (1 - moved)^2` in permille.
        // Pure uniform scroll (`changed=800, moved=850`) yields very low novelty (~18 permille),
        // whereas full-screen redraw (`changed=800, moved=0`) yields 800 permille!
        let one_minus_moved = u64::from(1000u16.saturating_sub(moved));
        let novelty_u64 =
            (u64::from(total_touched) * one_minus_moved * one_minus_moved) / 1_000_000u64;
        let novelty = (novelty_u64.min(1000)) as u16;

        // Smooth EWMA (alpha = 0.35) for stable bitrate guidance without per-frame ping-pong.
        self.ema_novelty_permille = (((u32::from(self.ema_novelty_permille) * 65)
            + (u32::from(novelty) * 35))
            / 100) as u16;
        self.ema_moved_permille =
            (((u32::from(self.ema_moved_permille) * 65) + (u32::from(moved) * 35)) / 100) as u16;

        let scene = classify_scene(total_touched, moved, novelty);
        self.last_scene_class = scene as u8;
        self.last_frame_ns = now_ns;

        match scene {
            VisionSceneClass::Static => {
                // Zero pixel change: preserve any pending refine countdown untouched.
            }
            VisionSceneClass::UiLocalEdit => {
                // Cursor blink / tiny local UI change (< 1.5% area):
                // Do NOT reset `last_motion_ns` or cancel an already-converged static screen!
                // If no refine has run yet after a cold start, leave `needs_refine` as-is.
            }
            VisionSceneClass::ScrollPan
            | VisionSceneClass::HighMotion
            | VisionSceneClass::SceneCut => {
                // Genuine motion preempts/arms progressive refinement upon settle.
                self.last_motion_ns = now_ns;
                self.needs_refine = 1;
                self.refine_stage_done = 0;
                self.last_was_high_motion = u8::from(matches!(
                    scene,
                    VisionSceneClass::HighMotion | VisionSceneClass::SceneCut
                ));
            }
        }

        let (eff_kbps, max_frame_bytes) =
            self.compute_motion_budget(scene, novelty, network_budget_kbps, is_lan);

        VisionDirective {
            scene_class: scene as u8,
            refine_pass: VisionRefinePass::None as u8,
            is_refinement_frame: 0,
            max_qp_hint: 0,
            effective_bitrate_kbps: eff_kbps,
            max_frame_bytes_hint: max_frame_bytes,
            novelty_permille: novelty,
            moved_permille: moved,
        }
    }

    /// Records feedback from the hardware encoder after an encoded frame is produced.
    pub fn on_encoded(&mut self, encoded_bytes: u32, was_keyframe: bool, was_refinement: bool) {
        self.last_encoded_bytes = encoded_bytes;
        if was_refinement {
            return;
        }
        // If a real non-refinement keyframe was just emitted at high LAN bitrate on a static
        // scene, it already carries strong intra detail; still permit Pass 1 on WAN or constrained
        // frames, and keep Pass 1 armed after motion.
        if was_keyframe && self.last_scene_class == VisionSceneClass::Static as u8 {
            self.needs_refine = 0;
        }
    }

    /// Returns milliseconds until the next progressive refinement frame should be polled:
    /// - `-1`: no refinement pending (already converged or never moved).
    /// - `0`: due immediately (call [`Self::poll_refine`]).
    /// - `> 0`: wait duration in milliseconds (ideal for event-driven timers like macOS `asyncAfter`).
    pub fn next_refine_delay_ms(&self, now_ns: i64) -> i32 {
        if self.needs_refine == 0 || self.last_motion_ns <= 0 {
            return -1;
        }
        let target_delay_ns = match self.refine_stage_done {
            0 => VISION_REFINE_PASS1_DELAY_NS,
            1 => VISION_REFINE_PASS2_DELAY_NS,
            _ => return -1,
        };
        let elapsed_ns = now_ns.saturating_sub(self.last_motion_ns);
        if elapsed_ns < 0 {
            return -1;
        }
        if elapsed_ns >= target_delay_ns {
            0
        } else {
            let rem_ms = ((target_delay_ns - elapsed_ns) + 999_999) / 1_000_000;
            rem_ms.clamp(1, i64::from(i32::MAX)) as i32
        }
    }

    /// Polls whether a single-stream progressive refinement P-frame should be emitted right now
    /// while the capture source is idle.
    ///
    /// - Returns `is_refinement_frame == 0` when already converged, still within settle window,
    ///   or when `pacer_queue_delay_ms > 0` (never adds refinement bytes onto a congested pipe!).
    /// - Emits `Pass1` at `+120ms` (`max_qp_hint = 24`) and optional `Pass2` at `+320ms`
    ///   (`max_qp_hint = 18`, skipped on tight `< 6 Mbps` WAN links).
    pub fn poll_refine(
        &mut self,
        now_ns: i64,
        network_budget_kbps: u32,
        is_lan: bool,
        pacer_queue_delay_ms: u32,
    ) -> VisionDirective {
        let clamped_budget = network_budget_kbps.clamp(ABR_MIN_KBPS, ABR_HARD_MAX_KBPS);
        let default_bytes = self.nominal_frame_bytes(clamped_budget);
        let noop = VisionDirective {
            scene_class: self.last_scene_class,
            refine_pass: VisionRefinePass::None as u8,
            is_refinement_frame: 0,
            max_qp_hint: 0,
            effective_bitrate_kbps: clamped_budget,
            max_frame_bytes_hint: default_bytes,
            novelty_permille: self.ema_novelty_permille,
            moved_permille: self.ema_moved_permille,
        };

        if self.needs_refine == 0 || self.last_motion_ns <= 0 || pacer_queue_delay_ms > 0 {
            return noop;
        }
        let elapsed_ns = now_ns.saturating_sub(self.last_motion_ns);
        if elapsed_ns < VISION_REFINE_PASS1_DELAY_NS {
            return noop;
        }

        if self.refine_stage_done == 0 {
            self.refine_stage_done = 1;
            // On tight WAN links (< 6 Mbps), Pass 1 alone gives crisp text while staying lean.
            if !is_lan && clamped_budget < VISION_REFINE_PASS2_MIN_WAN_KBPS {
                self.needs_refine = 0;
            }
            let boost_kbps =
                compute_refine_bitrate_kbps(clamped_budget, is_lan, VisionRefinePass::Pass1);
            let max_bytes =
                compute_refine_max_frame_bytes(clamped_budget, is_lan, VisionRefinePass::Pass1);
            return VisionDirective {
                scene_class: VisionSceneClass::Static as u8,
                refine_pass: VisionRefinePass::Pass1 as u8,
                is_refinement_frame: 1,
                max_qp_hint: VISION_REFINE_PASS1_MAX_QP,
                effective_bitrate_kbps: boost_kbps,
                max_frame_bytes_hint: max_bytes,
                novelty_permille: 0,
                moved_permille: 0,
            };
        }

        if self.refine_stage_done == 1 && elapsed_ns >= VISION_REFINE_PASS2_DELAY_NS {
            self.refine_stage_done = 2;
            self.needs_refine = 0;
            if !is_lan && clamped_budget < VISION_REFINE_PASS2_MIN_WAN_KBPS {
                return noop;
            }
            let boost_kbps =
                compute_refine_bitrate_kbps(clamped_budget, is_lan, VisionRefinePass::Pass2);
            let max_bytes =
                compute_refine_max_frame_bytes(clamped_budget, is_lan, VisionRefinePass::Pass2);
            return VisionDirective {
                scene_class: VisionSceneClass::Static as u8,
                refine_pass: VisionRefinePass::Pass2 as u8,
                is_refinement_frame: 1,
                max_qp_hint: VISION_REFINE_PASS2_MAX_QP,
                effective_bitrate_kbps: boost_kbps,
                max_frame_bytes_hint: max_bytes,
                novelty_permille: 0,
                moved_permille: 0,
            };
        }

        noop
    }

    fn nominal_frame_bytes(&self, bitrate_kbps: u32) -> u32 {
        let fps = u64::from(self.target_fps.max(15));
        let bytes = (u64::from(bitrate_kbps) * 1_000 / 8) / fps;
        bytes.clamp(4 * 1024, 256 * 1024) as u32
    }

    fn compute_motion_budget(
        &self,
        scene: VisionSceneClass,
        novelty_permille: u16,
        network_budget_kbps: u32,
        is_lan: bool,
    ) -> (u32, u32) {
        let budget = network_budget_kbps.clamp(ABR_MIN_KBPS, ABR_HARD_MAX_KBPS);
        let nominal = u64::from(self.nominal_frame_bytes(budget));

        match scene {
            VisionSceneClass::Static | VisionSceneClass::UiLocalEdit => {
                // Keep full network ceiling available so local UI edits stay razor sharp.
                (budget, (nominal * 2).clamp(16 * 1024, 192 * 1024) as u32)
            }
            VisionSceneClass::ScrollPan => {
                // Uniform scrolling compresses cleanly via hardware motion vectors:
                // hold 92%..100% bitrate (never slash ABR or starve text!) with a clean 1.6x frame cap.
                let eff = if is_lan {
                    budget
                } else {
                    ((u64::from(budget) * 92) / 100).max(u64::from(ABR_MIN_KBPS)) as u32
                };
                let max_bytes = ((nominal * 16) / 10).clamp(12 * 1024, 160 * 1024) as u32;
                (eff, max_bytes)
            }
            VisionSceneClass::HighMotion => {
                // Sustained 3D game / high-entropy motion (e.g. ocean waves):
                // give full budget on LAN, trim slight VBV overshoot headroom on WAN so P-frames
                // stay inside tight single-frame wire ceilings (`<= 220 KiB` LAN / `<= 120 KiB` WAN).
                let eff = if is_lan {
                    budget
                } else {
                    let trim_pct = if novelty_permille >= 300 {
                        90u64
                    } else {
                        95u64
                    };
                    ((u64::from(budget) * trim_pct) / 100).max(u64::from(ABR_MIN_KBPS)) as u32
                };
                let cap = if is_lan { 220 * 1024 } else { 120 * 1024 };
                let max_bytes = ((nominal * 18) / 10).clamp(12 * 1024, cap) as u32;
                (eff, max_bytes)
            }
            VisionSceneClass::SceneCut => {
                // Full-screen redraw / camera cut: allow up to 2.2x nominal frame budget (capped
                // tightly so a scene cut never explodes into a 600–744 KiB switch-dropping burst!).
                let cap = if is_lan { 256 * 1024 } else { 140 * 1024 };
                let max_bytes = ((nominal * 22) / 10).clamp(16 * 1024, cap) as u32;
                (budget, max_bytes)
            }
        }
    }
}

fn classify_scene(total_touched: u16, moved: u16, novelty: u16) -> VisionSceneClass {
    if total_touched == 0 {
        return VisionSceneClass::Static;
    }
    if total_touched < VISION_LOCAL_EDIT_MAX_PERMILLE {
        return VisionSceneClass::UiLocalEdit;
    }
    if moved >= VISION_SCROLL_PAN_MIN_MOVED_PERMILLE
        && novelty < VISION_SCENE_CUT_MIN_NOVELTY_PERMILLE
    {
        return VisionSceneClass::ScrollPan;
    }
    if novelty >= VISION_SCENE_CUT_MIN_NOVELTY_PERMILLE {
        return VisionSceneClass::SceneCut;
    }
    if novelty >= VISION_HIGH_MOTION_MIN_NOVELTY_PERMILLE {
        return VisionSceneClass::HighMotion;
    }
    VisionSceneClass::UiLocalEdit
}

fn compute_refine_bitrate_kbps(budget_kbps: u32, is_lan: bool, pass: VisionRefinePass) -> u32 {
    // Boost target bitrate transiently for the single idle refinement P-frame so hardware CBR/VBR
    // lowers QP cleanly without exceeding safe ceiling (`<= 50 Mbps` LAN, `<= 1.35x` WAN).
    let mult_pct: u64 = match (is_lan, pass) {
        (true, VisionRefinePass::Pass1) => 135,
        (true, VisionRefinePass::Pass2) => 150,
        (false, VisionRefinePass::Pass1) => 125,
        (false, VisionRefinePass::Pass2) => 135,
        (_, VisionRefinePass::None) => 100,
    };
    let boosted = (u64::from(budget_kbps) * mult_pct) / 100;
    let max_cap = if is_lan {
        ABR_HARD_MAX_KBPS
    } else {
        budget_kbps.saturating_mul(3) / 2
    };
    (boosted as u32).clamp(ABR_MIN_KBPS, max_cap.clamp(ABR_MIN_KBPS, ABR_HARD_MAX_KBPS))
}

fn compute_refine_max_frame_bytes(budget_kbps: u32, is_lan: bool, pass: VisionRefinePass) -> u32 {
    // Keep idle refinement frames compact (~30–140 KiB, 20–60x smaller than a 2–4 MiB PNG!).
    let base_cap: u32 = match (is_lan, pass) {
        (true, VisionRefinePass::Pass1) => 140 * 1024,
        (true, VisionRefinePass::Pass2) => 96 * 1024,
        (false, VisionRefinePass::Pass1) => 80 * 1024,
        (false, VisionRefinePass::Pass2) => 56 * 1024,
        (_, VisionRefinePass::None) => 64 * 1024,
    };
    // Also scale by 80ms of link budget so even a 2 Mbps link drains Pass 1 in <= 80ms.
    let wire_80ms_bytes = (u64::from(budget_kbps) * 80 / 8) as u32;
    wire_80ms_bytes.clamp(16 * 1024, base_cap)
}

/// Pure zero-allocation 16×16 sparse luma analyzer returning `(changed_permille, moved_permille)`.
///
/// Checks direct cell-by-cell luma differences (`abs_diff > 4`), then tests ±1 and ±2 cell vertical
/// and horizontal shifts (8 candidate scroll vectors total, `< 3 µs` scalar). When a shifted
/// alignment matches substantially more cells than unshifted alignment, reports the matched shifted
/// fraction as `moved_permille`.
pub fn estimate_luma_change_and_pan(
    prev: &[u8; VISION_LUMA_GRID_LEN],
    curr: &[u8; VISION_LUMA_GRID_LEN],
) -> (u16, u16) {
    let mut changed_cells: u32 = 0;
    for i in 0..VISION_LUMA_GRID_LEN {
        if prev[i].abs_diff(curr[i]) > VISION_LUMA_DIFF_THRESHOLD {
            changed_cells += 1;
        }
    }
    let changed_permille = ((changed_cells * 1000) / (VISION_LUMA_GRID_LEN as u32)) as u16;
    if changed_permille < VISION_LOCAL_EDIT_MAX_PERMILLE {
        return (changed_permille, 0);
    }

    let unshifted_matched_permille = 1000u16.saturating_sub(changed_permille);
    let shifts: [(i32, i32); 8] = [
        (0, -1),
        (0, 1),
        (0, -2),
        (0, 2),
        (-1, 0),
        (1, 0),
        (-2, 0),
        (2, 0),
    ];

    let mut best_shifted_match_permille: u16 = 0;
    for (dx, dy) in shifts {
        let mut compared: u32 = 0;
        let mut matched: u32 = 0;
        for y in 0..(VISION_LUMA_GRID_DIM as i32) {
            let py = y - dy;
            if !(0..(VISION_LUMA_GRID_DIM as i32)).contains(&py) {
                continue;
            }
            for x in 0..(VISION_LUMA_GRID_DIM as i32) {
                let px = x - dx;
                if !(0..(VISION_LUMA_GRID_DIM as i32)).contains(&px) {
                    continue;
                }
                compared += 1;
                let prev_idx = (py as usize) * VISION_LUMA_GRID_DIM + (px as usize);
                let curr_idx = (y as usize) * VISION_LUMA_GRID_DIM + (x as usize);
                if prev[prev_idx].abs_diff(curr[curr_idx]) <= VISION_LUMA_DIFF_THRESHOLD {
                    matched += 1;
                }
            }
        }
        if let Some(match_permille) = (matched * 1000).checked_div(compared) {
            let match_permille = match_permille as u16;
            if match_permille > best_shifted_match_permille {
                best_shifted_match_permille = match_permille;
            }
        }
    }

    // Require the shifted alignment to beat unshifted match by >= 20% AND explain >= 55% of overlap
    // so random noise or flat solid fills are never misclassified as scrolling.
    let moved_permille = if best_shifted_match_permille >= 550
        && best_shifted_match_permille >= unshifted_matched_permille.saturating_add(200)
    {
        best_shifted_match_permille
    } else {
        0
    };

    (changed_permille, moved_permille)
}
