//! Cross-platform golden contract test for `VisionEngine` verifying Rust against the shared
//! `vision_contract_vectors.json` fixture also executed by macOS Swift (via `vela_vision_*` C-ABI),
//! plus sparse 16x16 luma pan-vs-redraw detection tests.

use serde::Deserialize;
use vela_transport::{
    VISION_LUMA_GRID_DIM, VISION_LUMA_GRID_LEN, VisionDirective, VisionEngine, VisionSceneClass,
    estimate_luma_change_and_pan,
};

#[derive(Deserialize)]
struct ContractFile {
    schema_version: u32,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    width: u16,
    height: u16,
    target_fps: u8,
    events: Vec<Event>,
}

#[derive(Deserialize)]
struct Event {
    kind: String,
    now_ns: i64,
    changed: Option<u16>,
    moved: Option<u16>,
    budget_kbps: u32,
    is_lan: bool,
    queue_delay_ms: Option<u32>,
    expect_scene: Option<u8>,
    expect_min_novelty: Option<u16>,
    expect_max_novelty: Option<u16>,
    expect_refine: Option<bool>,
    expect_pass: Option<u8>,
    expect_max_qp: Option<u8>,
    expect_next_delay_ms: Option<i32>,
}

#[test]
fn vision_engine_matches_shared_contract_vectors() {
    let raw = include_str!("vision_contract_vectors.json");
    let contract: ContractFile = serde_json::from_str(raw).expect("valid vision contract JSON");
    assert_eq!(contract.schema_version, 1);
    assert!(!contract.scenarios.is_empty());

    // Exact C-ABI POD layout invariants matching `vela_ffi.h`.
    assert_eq!(std::mem::size_of::<VisionEngine>(), 296);
    assert_eq!(std::mem::align_of::<VisionEngine>(), 8);
    assert_eq!(std::mem::size_of::<VisionDirective>(), 16);
    assert_eq!(std::mem::align_of::<VisionDirective>(), 4);

    for scenario in &contract.scenarios {
        let mut engine = VisionEngine::new(scenario.width, scenario.height, scenario.target_fps);
        for (idx, ev) in scenario.events.iter().enumerate() {
            let dir = match ev.kind.as_str() {
                "rects" => engine.on_frame_rects(
                    ev.now_ns,
                    ev.changed.unwrap_or(0),
                    ev.moved.unwrap_or(0),
                    ev.budget_kbps,
                    ev.is_lan,
                ),
                "poll" => engine.poll_refine(
                    ev.now_ns,
                    ev.budget_kbps,
                    ev.is_lan,
                    ev.queue_delay_ms.unwrap_or(0),
                ),
                other => panic!("unknown event kind: {other}"),
            };

            if let Some(scene) = ev.expect_scene {
                assert_eq!(
                    dir.scene_class, scene,
                    "scenario={} ev #{idx}: scene mismatch",
                    scenario.name
                );
            }
            if let Some(min_nov) = ev.expect_min_novelty {
                assert!(
                    dir.novelty_permille >= min_nov,
                    "scenario={} ev #{idx}: novelty {} < min {min_nov}",
                    scenario.name,
                    dir.novelty_permille
                );
            }
            if let Some(max_nov) = ev.expect_max_novelty {
                assert!(
                    dir.novelty_permille <= max_nov,
                    "scenario={} ev #{idx}: novelty {} > max {max_nov}",
                    scenario.name,
                    dir.novelty_permille
                );
            }
            if let Some(exp_refine) = ev.expect_refine {
                assert_eq!(
                    dir.is_refinement_frame != 0,
                    exp_refine,
                    "scenario={} ev #{idx}: refine flag mismatch",
                    scenario.name
                );
            }
            if let Some(exp_pass) = ev.expect_pass {
                assert_eq!(
                    dir.refine_pass, exp_pass,
                    "scenario={} ev #{idx}: refine_pass mismatch",
                    scenario.name
                );
            }
            if let Some(exp_qp) = ev.expect_max_qp {
                assert_eq!(
                    dir.max_qp_hint, exp_qp,
                    "scenario={} ev #{idx}: max_qp_hint mismatch",
                    scenario.name
                );
            }
            if let Some(exp_delay) = ev.expect_next_delay_ms {
                assert_eq!(
                    engine.next_refine_delay_ms(ev.now_ns),
                    exp_delay,
                    "scenario={} ev #{idx}: next_refine_delay_ms mismatch",
                    scenario.name
                );
            }
        }
    }
}

#[test]
fn sparse_luma_probe_distinguishes_vertical_scroll_pan_from_scene_cut() {
    // Build a textured 16x16 grid with distinct horizontal stripes (like lines of code).
    let mut frame_a = [0u8; VISION_LUMA_GRID_LEN];
    for y in 0..VISION_LUMA_GRID_DIM {
        for x in 0..VISION_LUMA_GRID_DIM {
            frame_a[y * VISION_LUMA_GRID_DIM + x] = (((y * 37 + x * 13) % 220) + 15) as u8;
        }
    }

    // Frame B: vertical scroll up by 1 cell (row y gets old row y + 1).
    let mut frame_b = [0u8; VISION_LUMA_GRID_LEN];
    for y in 0..VISION_LUMA_GRID_DIM {
        let src_y = (y + 1).min(VISION_LUMA_GRID_DIM - 1);
        for x in 0..VISION_LUMA_GRID_DIM {
            frame_b[y * VISION_LUMA_GRID_DIM + x] = frame_a[src_y * VISION_LUMA_GRID_DIM + x];
        }
    }

    let (changed_scroll, moved_scroll) = estimate_luma_change_and_pan(&frame_a, &frame_b);
    assert!(
        changed_scroll >= 700,
        "scroll must change most direct cells: {changed_scroll}"
    );
    assert!(
        moved_scroll >= 850,
        "scroll must be recognized as high moved_permille: {moved_scroll}"
    );

    let mut engine = VisionEngine::new(2560, 1440, 60);
    let _ = engine.on_frame_luma(1_000_000_000, &frame_a, 25_000, true);
    let scroll_dir = engine.on_frame_luma(1_016_667_000, &frame_b, 25_000, true);
    assert_eq!(scroll_dir.scene_class, VisionSceneClass::ScrollPan as u8);
    assert!(scroll_dir.novelty_permille < 100);

    // Frame C: unrelated inverted pattern (scene cut, not pan).
    let mut frame_c = [0u8; VISION_LUMA_GRID_LEN];
    for i in 0..VISION_LUMA_GRID_LEN {
        frame_c[i] = 255u8.wrapping_sub(frame_b[i]).wrapping_add((i * 7) as u8);
    }
    let cut_dir = engine.on_frame_luma(1_033_334_000, &frame_c, 25_000, true);
    assert_eq!(cut_dir.scene_class, VisionSceneClass::SceneCut as u8);
    assert!(cut_dir.novelty_permille >= 600);
}
