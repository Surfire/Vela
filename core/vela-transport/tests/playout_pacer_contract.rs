//! Cross-platform golden contract test for `AdaptivePlayoutPacer` verifying Rust against the
//! shared `playout_pacer_contract_vectors.json` fixture also executed by macOS Swift (via Rust
//! C-ABI) and Android Kotlin.

use serde::Deserialize;
use vela_transport::AdaptivePlayoutPacer;

#[derive(Deserialize)]
struct ContractFile {
    schema_version: u32,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    initial_fps: u32,
    steps: Vec<Step>,
    expect_estimated_fps: Option<u32>,
    expect_peak_jitter_ms_max: Option<f64>,
    expect_anchor_arrival_ns: Option<i64>,
    #[serde(default)]
    stale_checks: Vec<StaleCheck>,
}

#[derive(Deserialize)]
struct Step {
    now_ns: i64,
    pts_us: u64,
    fallback_fps: u32,
    ull: bool,
    last_input_ns: i64,
    expect_paced: bool,
    expect_min_offset_ns: Option<i64>,
    expect_max_offset_ns: Option<i64>,
    expect_min_gap_from_prev_ns: Option<i64>,
}

#[derive(Deserialize)]
struct StaleCheck {
    backlog: usize,
    age_ms: u32,
    expect_drop: bool,
}

#[test]
fn adaptive_playout_pacer_matches_shared_contract_vectors() {
    let raw = include_str!("playout_pacer_contract_vectors.json");
    let contract: ContractFile = serde_json::from_str(raw).expect("valid contract JSON");
    assert_eq!(contract.schema_version, 1);
    assert!(!contract.scenarios.is_empty());

    // Verify exact C-ABI POD layout invariants (112 bytes, 8-byte aligned, Copy).
    assert_eq!(std::mem::size_of::<AdaptivePlayoutPacer>(), 112);
    assert_eq!(std::mem::align_of::<AdaptivePlayoutPacer>(), 8);

    for scenario in &contract.scenarios {
        let mut pacer = AdaptivePlayoutPacer::new(scenario.initial_fps);
        let mut prev_ts: Option<i64> = None;

        for (idx, step) in scenario.steps.iter().enumerate() {
            let out = pacer.compute_render_timestamp_ns_with_mode(
                step.now_ns,
                step.pts_us,
                step.fallback_fps,
                step.ull,
                step.last_input_ns,
            );
            assert_eq!(
                out.is_some(),
                step.expect_paced,
                "scenario={} step #{idx}: expected paced={}, got {:?}",
                scenario.name,
                step.expect_paced,
                out
            );
            if let Some(ts) = out {
                assert!(
                    ts >= step.now_ns,
                    "scenario={} step #{idx}: render ts {ts} < now {}",
                    scenario.name,
                    step.now_ns
                );
                let offset = ts - step.now_ns;
                if let Some(min_off) = step.expect_min_offset_ns {
                    assert!(
                        offset >= min_off,
                        "scenario={} step #{idx}: offset {offset} < min {min_off}",
                        scenario.name
                    );
                }
                if let Some(max_off) = step.expect_max_offset_ns {
                    assert!(
                        offset <= max_off,
                        "scenario={} step #{idx}: offset {offset} > max {max_off}",
                        scenario.name
                    );
                }
                if let (Some(min_gap), Some(prev)) = (step.expect_min_gap_from_prev_ns, prev_ts) {
                    assert!(
                        ts - prev >= min_gap,
                        "scenario={} step #{idx}: gap {} < min {min_gap}",
                        scenario.name,
                        ts - prev
                    );
                }
                prev_ts = Some(ts);
            } else {
                prev_ts = None;
            }
        }

        if let Some(expected_fps) = scenario.expect_estimated_fps {
            assert_eq!(
                pacer.estimated_cadence_fps(),
                expected_fps,
                "scenario={}: estimated_cadence_fps mismatch",
                scenario.name
            );
        }
        if let Some(max_jitter) = scenario.expect_peak_jitter_ms_max {
            assert!(
                pacer.peak_jitter_ms() <= max_jitter,
                "scenario={}: peak_jitter_ms={} > max={max_jitter}",
                scenario.name,
                pacer.peak_jitter_ms()
            );
        }
        if let Some(expected_anchor) = scenario.expect_anchor_arrival_ns {
            assert_eq!(
                pacer.anchor_arrival_ns(),
                expected_anchor,
                "scenario={}: anchor_arrival_ns mismatch",
                scenario.name
            );
        }
        for (idx, check) in scenario.stale_checks.iter().enumerate() {
            assert_eq!(
                pacer.should_drop_stale_decoded_frame(check.backlog, check.age_ms),
                check.expect_drop,
                "scenario={} stale_check #{idx} (backlog={}, age_ms={})",
                scenario.name,
                check.backlog,
                check.age_ms
            );
        }
    }
}
