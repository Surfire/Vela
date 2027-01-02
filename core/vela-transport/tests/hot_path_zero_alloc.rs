//! Zero-allocation hot-path contract tests for Vela's frame/packet-rate control engines.
//!
//! Uses a thread-local gated counting `GlobalAlloc` so allocations on other threads or in test
//! setup never interfere, proving that steady-state hot-path ticks perform strictly `0` heap
//! allocations across:
//! - `AdaptivePlayoutPacer` (normal, jitter, ULL, interactive, and pathological inputs)
//! - `AdaptiveAudioJitterTracker` (10ms/20ms frames, spikes, silence pauses, underruns)
//! - `AbrController` (steady-state 250ms ticks after initial capacity reservation)
//! - `StreamBurstPacerPlan` (`compute_stream_burst_pacer_plan`)
//! - `GccController` (steady-state TWCC feedback updates)

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

use vela_protocol::{TwccArrivalSample, VideoFeedbackDatagram};
use vela_transport::abr::{AbrController, TransportStatsSample};
use vela_transport::rtc::GccController;
use vela_transport::{
    AdaptiveAudioJitterTracker, AdaptivePlayoutPacer, VISION_LUMA_GRID_LEN, VisionEngine,
    compute_stream_burst_pacer_plan,
};

thread_local! {
    static COUNTING_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static ALLOC_COUNT: Cell<usize> = const { Cell::new(0) };
}

struct ThreadLocalCountingAlloc;

unsafe impl GlobalAlloc for ThreadLocalCountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNTING_ACTIVE.with(|active| {
            if active.get() {
                ALLOC_COUNT.with(|c| c.set(c.get().saturating_add(1)));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNTING_ACTIVE.with(|active| {
            if active.get() {
                ALLOC_COUNT.with(|c| c.set(c.get().saturating_add(1)));
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: ThreadLocalCountingAlloc = ThreadLocalCountingAlloc;

fn assert_zero_allocs<F: FnOnce()>(label: &str, f: F) {
    ALLOC_COUNT.with(|c| c.set(0));
    COUNTING_ACTIVE.with(|active| active.set(true));
    f();
    COUNTING_ACTIVE.with(|active| active.set(false));
    let count = ALLOC_COUNT.with(|c| c.get());
    assert_eq!(
        count, 0,
        "{label}: hot path performed {count} heap allocation(s) (expected strictly 0)"
    );
}

#[test]
fn hot_path_playout_pacer_zero_alloc_and_pathological_inputs() {
    let mut pacer = AdaptivePlayoutPacer::new(60);
    assert_zero_allocs("AdaptivePlayoutPacer", || {
        let mut now_ns = 10_000_000_000i64;
        let mut pts_us = 0u64;
        for i in 0..1_000i64 {
            let jitter_ns = if i % 60 == 30 {
                42_000_000
            } else {
                (i % 5) * 400_000
            };
            let ull = i >= 500;
            let input_ns = if i % 3 == 0 { now_ns - 50_000_000 } else { 0 };
            let _ = pacer.compute_render_timestamp_ns_with_mode(
                now_ns + jitter_ns,
                pts_us,
                60,
                ull,
                input_ns,
            );
            let _ = pacer.should_drop_stale_decoded_frame(3, 85);
            let _ = pacer.estimated_cadence_fps();
            let _ = pacer.peak_jitter_ms();
            now_ns += 16_667_000;
            pts_us += 16_667;
        }
        // Pathological edge inputs: backwards clocks, overflow PTS, zero FPS.
        let _ = pacer.compute_render_timestamp_ns_with_mode(i64::MIN, u64::MAX, 0, false, i64::MAX);
        let _ = pacer.compute_render_timestamp_ns_with_mode(0, 0, 999, true, -1);
        pacer.reset();
    });
}

#[test]
fn hot_path_audio_jitter_tracker_zero_alloc() {
    let mut tracker = AdaptiveAudioJitterTracker::new();
    assert_zero_allocs("AdaptiveAudioJitterTracker", || {
        let mut pts_us = 0u64;
        let mut now_ms = 1_000u64;
        for i in 0..1_000u64 {
            let spike = if i % 150 == 75 { 45 } else { 0 };
            let silence = i % 200 == 199;
            let underrun = if i == 300 { 1 } else { 0 };
            let (t, s) = tracker.observe(pts_us, now_ms + spike, silence, underrun);
            std::hint::black_box((t, s, tracker.ewma_jitter_ms(), tracker.peak_late_ms()));
            pts_us += 10_000;
            now_ms += 10;
        }
        tracker.reset_stream();
        tracker.reset_all();
    });
}

#[test]
fn hot_path_stream_burst_pacer_plan_zero_alloc() {
    assert_zero_allocs("compute_stream_burst_pacer_plan", || {
        for i in 0..1_000usize {
            let payload_bytes = (i * 751) % (750 * 1024);
            let is_kf = i % 17 == 0;
            let audio = i % 2 == 0;
            let kbps = 2_000 + ((i as u32 * 997) % 48_000);
            let fps = [30u8, 60, 90, 120][i % 4];
            let plan = compute_stream_burst_pacer_plan(payload_bytes, is_kf, audio, kbps, fps);
            std::hint::black_box(plan);
        }
    });
}

#[test]
fn hot_path_abr_controller_steady_state_zero_alloc() {
    let mut abr = AbrController::with_caps(25_000, 45_000, 60);
    let mut now = Instant::now();
    // Warm up 1 tick outside counter.
    let _ = abr.on_network_sample_at(
        now,
        TransportStatsSample {
            rtt: Duration::from_millis(2),
            lost_packets_delta: 0,
            sent_packets_delta: 500,
            congestion_events_delta: 0,
            cwnd_bytes: 240 * 1024,
            actual_send_kbps: Some(25_000),
        },
        false,
    );
    assert_zero_allocs("AbrController::on_network_sample_at", || {
        // 400 x 250ms = 100s steady state (rolling 20s window holds <= 80 samples < prealloc 96).
        for tick in 0..400u64 {
            now += Duration::from_millis(250);
            let lost = if tick % 80 == 40 { 8 } else { 0 };
            let rtt_ms = if tick % 50 == 25 { 18 } else { 2 };
            let action = abr.on_network_sample_at(
                now,
                TransportStatsSample {
                    rtt: Duration::from_millis(rtt_ms),
                    lost_packets_delta: lost,
                    sent_packets_delta: 1_000,
                    congestion_events_delta: if lost > 0 { 1 } else { 0 },
                    cwnd_bytes: 220 * 1024,
                    actual_send_kbps: Some(24_000),
                },
                false,
            );
            std::hint::black_box(action);
        }
    });
}

#[test]
fn hot_path_gcc_controller_steady_state_zero_alloc() {
    let mut gcc = GccController::new(12_000, 45_000, 60);
    let mut now = Instant::now();
    // Pre-allocate feedback sample slice outside the zero-alloc measurement window so we verify
    // `GccController::on_feedback` itself performs zero heap allocations per TWCC tick.
    let mut samples = [TwccArrivalSample {
        transport_seq: 0,
        send_ts_us: 0,
        recv_ts_us: 0,
    }; 8];
    let mut seq = 1u32;
    let mut time_us = 100_000u32;

    // Warm 30 cycles (~600ms) so fixed-window VecDeques reach steady capacity.
    for _ in 0..30 {
        now += Duration::from_millis(20);
        for s in &mut samples {
            s.transport_seq = seq;
            s.send_ts_us = time_us;
            s.recv_ts_us = time_us.wrapping_add(25_000);
            seq = seq.wrapping_add(1);
            time_us = time_us.wrapping_add(2_000);
        }
        let fb = VideoFeedbackDatagram {
            flags: 0,
            feedback_seq: seq,
            echo_send_ts_us: time_us,
            hold_time_us: 500,
            highest_decoded_gop_id: 1,
            highest_decoded_frame_id: seq,
            pli_gop_id: 0,
            loss_rate_q16: 0,
            twcc_samples: samples.to_vec(),
            nack_entries: Vec::new(),
            rx_counters_v2: None,
        };
        let _ = gcc.on_feedback(&fb, now, Duration::from_millis(25));
    }

    // Build reusable `VideoFeedbackDatagram` outside the zero-alloc block and mutate in place.
    let mut fb = VideoFeedbackDatagram {
        flags: 0,
        feedback_seq: seq,
        echo_send_ts_us: time_us,
        hold_time_us: 500,
        highest_decoded_gop_id: 1,
        highest_decoded_frame_id: seq,
        pli_gop_id: 0,
        loss_rate_q16: 0,
        twcc_samples: samples.to_vec(),
        nack_entries: Vec::new(),
        rx_counters_v2: None,
    };
    assert_zero_allocs("GccController::on_feedback", || {
        for tick in 0..200u32 {
            now += Duration::from_millis(20);
            fb.feedback_seq = seq;
            fb.highest_decoded_frame_id = seq;
            // Exercise hard loss-wall recording & ProbeUp wall memory in the zero-alloc gate.
            fb.loss_rate_q16 = if tick == 50 || tick == 140 { 8_500 } else { 0 };
            let delay_bump = if tick % 40 == 20 { 8_000 } else { 0 };
            for s in &mut fb.twcc_samples {
                s.transport_seq = seq;
                s.send_ts_us = time_us;
                s.recv_ts_us = time_us.wrapping_add(25_000 + delay_bump);
                seq = seq.wrapping_add(1);
                time_us = time_us.wrapping_add(2_000);
            }
            fb.echo_send_ts_us = time_us;
            let action = gcc.on_feedback_with_rates(
                &fb,
                now,
                Duration::from_millis(25),
                Some(5_800),
                Some(5_100),
            );
            std::hint::black_box(action);
        }
    });
}

#[test]
fn hot_path_vision_engine_zero_alloc_and_pathological_inputs() {
    let mut engine = VisionEngine::new(2560, 1440, 60);
    let mut grid_a = [0u8; VISION_LUMA_GRID_LEN];
    let mut grid_b = [0u8; VISION_LUMA_GRID_LEN];
    for i in 0..VISION_LUMA_GRID_LEN {
        grid_a[i] = ((i * 29) & 0xFF) as u8;
        grid_b[i] = (((i + 16) * 29) & 0xFF) as u8;
    }

    assert_zero_allocs("VisionEngine", || {
        let mut now_ns = 1_000_000_000i64;
        for i in 0..1_000u32 {
            let grid = if i % 2 == 0 { &grid_a } else { &grid_b };
            let dir = if i % 3 == 0 {
                engine.on_frame_luma(now_ns, grid, 30_000, true)
            } else {
                engine.on_frame_rects(
                    now_ns,
                    ((i * 97) % 1001) as u16,
                    ((i * 53) % 1001) as u16,
                    15_000,
                    false,
                )
            };
            engine.on_encoded(dir.max_frame_bytes_hint, i % 180 == 0, false);
            let _ = engine.next_refine_delay_ms(now_ns + 50_000_000);
            let refine = engine.poll_refine(now_ns + 200_000_000, 30_000, true, 0);
            std::hint::black_box((dir, refine));
            now_ns += 16_667_000;
        }
        // Pathological inputs: zero/max timestamps, overflow ratios, zero budget, zero geometry.
        engine.set_geometry(0, 0, 0);
        let d1 = engine.on_frame_rects(i64::MIN, u16::MAX, u16::MAX, 0, false);
        let d2 = engine.poll_refine(i64::MAX, u32::MAX, true, u32::MAX);
        std::hint::black_box((d1, d2));
        engine.reset();
    });
}

#[test]
fn hot_path_micro_probe_controller_zero_alloc() {
    use vela_transport::rtc::probe::{MicroProbeController, ProbeStartContext};

    let t0 = Instant::now();
    let mut ctrl = MicroProbeController::new(t0);
    assert_zero_allocs("MicroProbeController", || {
        let mut now = t0 + Duration::from_secs(5);
        for cycle in 0..40u32 {
            let started = ctrl.maybe_start(ProbeStartContext {
                now,
                epoch: t0,
                rtt: Duration::from_millis(30),
                c_hat_kbps: 8_000,
                max_kbps: 50_000,
                send_kbps: 7_400,
                deliv_kbps: 7_400,
                loss_rate: 0.0,
                standing_queue_ms: 0.5,
                standing_queue_hold_ms: 12.0,
                is_static_idle: false,
                peer_supports_probe_pad: true,
            });
            if started {
                let pid = ctrl.active_probe_id();
                for step in 0..20u64 {
                    let t = now + Duration::from_millis(step * 2);
                    if let Some((pad_pid, pad_len)) = ctrl.poll_next_probe_pad(t, t0) {
                        ctrl.on_datagram_admitted(pad_pid, usize::from(pad_len) + 16, true);
                    }
                    let ts_us = t.saturating_duration_since(t0).as_micros() as u32;
                    ctrl.observe_twcc_sample(pid, 1_000, ts_us, ts_us.wrapping_add(15_000));
                }
                let fb_t = now + Duration::from_millis(120);
                let out = ctrl.on_feedback(
                    fb_t,
                    t0,
                    fb_t.saturating_duration_since(t0).as_micros() as u32,
                    0.5,
                    12.0,
                    0.0,
                    Some(8_000 + (cycle % 2) * 1_200),
                    None,
                    false,
                    false,
                );
                std::hint::black_box(out);
            }
            now += Duration::from_secs(35);
        }
    });
}
