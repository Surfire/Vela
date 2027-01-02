//! Tokio contention benchmark & concurrency regression tests verifying that splitting
//! `shard_frame_with_fec` outside `Mutex<RtcSenderEngine>` and offloading heavy FEC blocks to
//! `tokio::task::spawn_blocking` eliminates pacer & feedback lock stalls.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use vela_protocol::{
    RTC_FEC_RS_GF256, RTC_FEC_XOR, RTC_MAX_DATAGRAM_BYTES, VIDEO_FLAG_KEYFRAME, VideoCodec,
    VideoFeedbackDatagram, VideoFrameHeader,
};
use vela_transport::rtc::{
    FramePrepareDecision, RtcRoutingPolicy, RtcSenderEngine, VideoTransportMode,
    should_offload_fec_sharding,
};

fn make_keyframe(gop_id: u32, frame_id: u32, payload_len: usize) -> (VideoFrameHeader, Bytes) {
    let header = VideoFrameHeader {
        codec: VideoCodec::Hevc,
        flags: VIDEO_FLAG_KEYFRAME,
        gop_id,
        frame_id,
        width: 1920,
        height: 1080,
        pts_us: u64::from(frame_id) * 16_666,
    };
    let payload: Vec<u8> = (0..payload_len)
        .map(|i| ((i as u32).wrapping_mul(31).wrapping_add(frame_id) & 0xFF) as u8)
        .collect();
    (header, Bytes::from(payload))
}

fn new_active_lossy_sender(t0: Instant, loss_rate: f64) -> RtcSenderEngine {
    let mut sender = RtcSenderEngine::new(
        20_000,
        50_000,
        120,
        RtcRoutingPolicy::ForceRtcIfNegotiated,
        t0,
    );
    sender.set_peer_capabilities(
        1,
        RTC_MAX_DATAGRAM_BYTES as u16,
        RTC_FEC_XOR | RTC_FEC_RS_GF256,
        true,
    );
    let mode = sender.evaluate_mode(t0, Duration::from_millis(60), loss_rate, Some(1200));
    assert_eq!(mode, VideoTransportMode::VelaRtc);
    sender.set_observed_loss_rate(loss_rate);
    sender
}

fn percentile_us(samples: &mut [u64], pct: f64) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    samples.sort_unstable();
    let idx = (((samples.len() - 1) as f64) * pct).round() as usize;
    samples[idx.min(samples.len() - 1)]
}

#[derive(Debug)]
struct ContentionMetrics {
    frames_sent: usize,
    pacer_samples: usize,
    feedback_samples: usize,
    pacer_wait_p50_us: u64,
    pacer_wait_p99_us: u64,
    feedback_wait_p50_us: u64,
    feedback_wait_p99_us: u64,
    send_hold_p50_us: u64,
    send_hold_p99_us: u64,
    enqueue_p50_us: u64,
    enqueue_p99_us: u64,
}

async fn run_contention_workload(split_and_offload: bool, window: Duration) -> ContentionMetrics {
    let t0 = Instant::now();
    let sender = Arc::new(Mutex::new(new_active_lossy_sender(t0, 0.20)));
    let stop = Arc::new(AtomicBool::new(false));
    let offload_sem = Arc::new(tokio::sync::Semaphore::new(1));

    // Seed an initial keyframe so pacer immediately has work to drain.
    {
        let (seed_hdr, seed_pay) = make_keyframe(1, 0, 64_000);
        let mut guard = sender.lock().unwrap();
        let _ = guard.enqueue_video_frame(&seed_hdr, &seed_pay, t0).unwrap();
    }

    // Concurrent pacer thread polling `poll_next_datagram` every 2 ms.
    // Dedicated OS thread guarantees it never co-locates on the baseline sender's blocked Tokio worker.
    let pacer_sender = sender.clone();
    let pacer_stop = stop.clone();
    let pacer_thread = std::thread::spawn(move || {
        let mut waits_us = Vec::with_capacity(512);
        while !pacer_stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
            let lock_start = Instant::now();
            let mut guard = pacer_sender.lock().unwrap();
            let wait_us = lock_start.elapsed().as_micros() as u64;
            let now = Instant::now();
            for _ in 0..8 {
                if guard.poll_next_datagram(now).ok().flatten().is_none() {
                    break;
                }
            }
            drop(guard);
            waits_us.push(wait_us);
        }
        waits_us
    });

    // Concurrent feedback thread feeding `on_feedback_for_epoch` every 10 ms.
    let fb_sender = sender.clone();
    let fb_stop = stop.clone();
    let fb_thread = std::thread::spawn(move || {
        let mut waits_us = Vec::with_capacity(128);
        let mut seq = 1u32;
        while !fb_stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(10));
            let fb = VideoFeedbackDatagram {
                flags: 0,
                feedback_seq: seq,
                echo_send_ts_us: 0,
                hold_time_us: 0,
                highest_decoded_gop_id: 1,
                highest_decoded_frame_id: 0,
                loss_rate_q16: 13_107, // ~20% loss (0.20 * 65535)
                pli_gop_id: 0,
                twcc_samples: Vec::new(),
                nack_entries: Vec::new(),
                rx_counters_v2: None,
            };
            seq = seq.wrapping_add(1);
            let lock_start = Instant::now();
            let mut guard = fb_sender.lock().unwrap();
            let wait_us = lock_start.elapsed().as_micros() as u64;
            let _ = guard.on_feedback_for_epoch(0, &fb, Instant::now(), Duration::from_millis(60));
            // Keep 20% observed loss active throughout the benchmark window.
            guard.set_observed_loss_rate(0.20);
            drop(guard);
            waits_us.push(wait_us);
        }
        waits_us
    });

    // Pre-build a 120 KB keyframe payload so payload allocation isn't measured.
    let (_, template_payload) = make_keyframe(2, 1, 120_000);
    let mut send_holds_us = Vec::with_capacity(256);
    let mut enqueue_latencies_us = Vec::with_capacity(256);

    let start = Instant::now();
    let mut gop_id = 2u32;
    let mut frame_id = 1u32;
    while start.elapsed() < window || frame_id <= 20 {
        let header = VideoFrameHeader {
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
            gop_id,
            frame_id,
            width: 1920,
            height: 1080,
            pts_us: u64::from(frame_id) * 16_666,
        };
        let frame_start = Instant::now();
        if split_and_offload {
            let snap_start = Instant::now();
            let decision = {
                let mut guard = sender.lock().unwrap();
                guard.prepare_frame_snapshot(&header, template_payload.len(), Instant::now())
            };
            let snap_hold_us = snap_start.elapsed().as_micros() as u64;
            send_holds_us.push(snap_hold_us);

            if let FramePrepareDecision::Prepare(snapshot) = decision {
                assert!(should_offload_fec_sharding(
                    &header,
                    template_payload.len(),
                    snapshot.fec_loss
                ));
                let permit = offload_sem.clone().acquire_owned().await.unwrap();
                let payload_owned = template_payload.clone();
                let prepared = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    RtcSenderEngine::prepare_frame_shards(header, &payload_owned, snapshot)
                })
                .await
                .unwrap()
                .unwrap();

                let commit_start = Instant::now();
                {
                    let mut guard = sender.lock().unwrap();
                    let outcome = guard.commit_prepared_frame(prepared, Instant::now());
                    assert!(outcome.is_committed());
                }
                let commit_hold_us = commit_start.elapsed().as_micros() as u64;
                send_holds_us.push(commit_hold_us);
            }
        } else {
            let hold_start = Instant::now();
            {
                let mut guard = sender.lock().unwrap();
                let _ = guard
                    .enqueue_video_frame(&header, &template_payload, Instant::now())
                    .unwrap();
            }
            let hold_us = hold_start.elapsed().as_micros() as u64;
            send_holds_us.push(hold_us);
        }
        enqueue_latencies_us.push(frame_start.elapsed().as_micros() as u64);
        // Non-harmonic inter-frame gap prevents phase-locking with the 2ms pacer / 10ms feedback
        // intervals while keeping continuous keyframe load across the measurement window.
        tokio::time::sleep(Duration::from_micros(350)).await;
        gop_id = gop_id.wrapping_add(1);
        frame_id = frame_id.wrapping_add(1);
    }

    stop.store(true, Ordering::Release);
    let mut pacer_waits = pacer_thread.join().unwrap();
    let mut fb_waits = fb_thread.join().unwrap();

    ContentionMetrics {
        frames_sent: (frame_id - 1) as usize,
        pacer_samples: pacer_waits.len(),
        feedback_samples: fb_waits.len(),
        pacer_wait_p50_us: percentile_us(&mut pacer_waits, 0.50),
        pacer_wait_p99_us: percentile_us(&mut pacer_waits, 0.99),
        feedback_wait_p50_us: percentile_us(&mut fb_waits, 0.50),
        feedback_wait_p99_us: percentile_us(&mut fb_waits, 0.99),
        send_hold_p50_us: percentile_us(&mut send_holds_us, 0.50),
        send_hold_p99_us: percentile_us(&mut send_holds_us, 0.99),
        enqueue_p50_us: percentile_us(&mut enqueue_latencies_us, 0.50),
        enqueue_p99_us: percentile_us(&mut enqueue_latencies_us, 0.99),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pacer_drains_queued_shards_while_large_keyframe_runs_fec_on_spawn_blocking() {
    let t0 = Instant::now();
    let sender = Arc::new(Mutex::new(new_active_lossy_sender(t0, 0.20)));

    // Enqueue an initial frame so the pacer has queued shards ready to drain.
    let (hdr0, pay0) = make_keyframe(1, 0, 24_000);
    {
        let mut guard = sender.lock().unwrap();
        let _ = guard.enqueue_video_frame(&hdr0, &pay0, t0).unwrap();
        assert!(guard.telemetry().pending_pacer_shards > 0);
    }

    // Snapshot a large 120 KB keyframe at 20% loss.
    let (hdr1, pay1) = make_keyframe(2, 1, 120_000);
    let snapshot = {
        let mut guard = sender.lock().unwrap();
        match guard.prepare_frame_snapshot(&hdr1, pay1.len(), t0 + Duration::from_millis(5)) {
            FramePrepareDecision::Prepare(s) => s,
            FramePrepareDecision::Skip { .. } => panic!("expected Prepare decision"),
        }
    };
    assert!(should_offload_fec_sharding(
        &hdr1,
        pay1.len(),
        snapshot.fec_loss
    ));

    // Synchronize so we prove `rtc_pacer_handle` drains shards WHILE `spawn_blocking` is active.
    let (fec_started_tx, fec_started_rx) = tokio::sync::oneshot::channel::<()>();
    let (allow_fec_finish_tx, allow_fec_finish_rx) = tokio::sync::oneshot::channel::<()>();

    let fec_task = tokio::task::spawn_blocking(move || {
        let _ = fec_started_tx.send(());
        let prepared = RtcSenderEngine::prepare_frame_shards(hdr1, &pay1, snapshot).unwrap();
        // Hold the blocking task open until the concurrent pacer confirms it drained shards.
        let _ = allow_fec_finish_rx.blocking_recv();
        prepared
    });

    // Wait until the blocking FEC task is actively executing.
    fec_started_rx.await.unwrap();

    // Concurrently poll the pacer while the blocking FEC job is in flight.
    let pacer_sender = sender.clone();
    let drained_count = tokio::spawn(async move {
        let mut drained = 0usize;
        let mut now = t0 + Duration::from_millis(10);
        for _ in 0..32 {
            let mut guard = pacer_sender.lock().unwrap();
            if let Some(due) = guard.next_send_deadline()
                && due > now
            {
                now = due;
            }
            if guard.poll_next_datagram(now).unwrap().is_some() {
                drained += 1;
            } else {
                break;
            }
        }
        drained
    })
    .await
    .unwrap();

    assert!(
        drained_count > 0,
        "pacer must continue draining queued shards while spawn_blocking encodes keyframe FEC"
    );

    // Release the blocking task and commit the prepared keyframe.
    let _ = allow_fec_finish_tx.send(());
    let prepared = fec_task.await.unwrap();
    let outcome = {
        let mut guard = sender.lock().unwrap();
        guard.commit_prepared_frame(prepared, t0 + Duration::from_millis(20))
    };
    assert!(outcome.is_committed());
    assert_eq!(sender.lock().unwrap().telemetry().frames_enqueued, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtc_sender_mutex_contention_before_and_after_benchmark() {
    let window = Duration::from_millis(450);
    let baseline = run_contention_workload(false, window).await;
    let post_fix = run_contention_workload(true, window).await;

    let pacer_drop_pct = if baseline.pacer_wait_p99_us > 0 {
        100.0 * (1.0 - (post_fix.pacer_wait_p99_us as f64 / baseline.pacer_wait_p99_us as f64))
    } else {
        0.0
    };
    let fb_drop_pct = if baseline.feedback_wait_p99_us > 0 {
        100.0
            * (1.0 - (post_fix.feedback_wait_p99_us as f64 / baseline.feedback_wait_p99_us as f64))
    } else {
        0.0
    };

    eprintln!(
        "\n=== RTC Sender Mutex Contention Benchmark (120 KB keyframes @ 20% loss) ===\n\
         Baseline : frames={:<4} pacer(n={}) p50={:>5}us p99={:>6}us | fb(n={}) p50={:>5}us p99={:>6}us | hold p50={:>5}us p99={:>6}us | enq p50={:>5}us p99={:>6}us\n\
         Post-fix : frames={:<4} pacer(n={}) p50={:>5}us p99={:>6}us | fb(n={}) p50={:>5}us p99={:>6}us | hold p50={:>5}us p99={:>6}us | enq p50={:>5}us p99={:>6}us\n\
         Reduction: pacer p99 lock wait drop = {:.1}% | feedback p99 lock wait drop = {:.1}%\n",
        baseline.frames_sent,
        baseline.pacer_samples,
        baseline.pacer_wait_p50_us,
        baseline.pacer_wait_p99_us,
        baseline.feedback_samples,
        baseline.feedback_wait_p50_us,
        baseline.feedback_wait_p99_us,
        baseline.send_hold_p50_us,
        baseline.send_hold_p99_us,
        baseline.enqueue_p50_us,
        baseline.enqueue_p99_us,
        post_fix.frames_sent,
        post_fix.pacer_samples,
        post_fix.pacer_wait_p50_us,
        post_fix.pacer_wait_p99_us,
        post_fix.feedback_samples,
        post_fix.feedback_wait_p50_us,
        post_fix.feedback_wait_p99_us,
        post_fix.send_hold_p50_us,
        post_fix.send_hold_p99_us,
        post_fix.enqueue_p50_us,
        post_fix.enqueue_p99_us,
        pacer_drop_pct,
        fb_drop_pct,
    );

    assert!(
        post_fix.pacer_wait_p99_us * 10 <= baseline.pacer_wait_p99_us,
        "expected >=90% drop in pacer p99 lock wait time (baseline={}us, post_fix={}us, drop={:.1}%)",
        baseline.pacer_wait_p99_us,
        post_fix.pacer_wait_p99_us,
        pacer_drop_pct,
    );
    assert!(
        post_fix.feedback_wait_p99_us * 10 <= baseline.feedback_wait_p99_us,
        "expected >=90% drop in feedback p99 lock wait time (baseline={}us, post_fix={}us, drop={:.1}%)",
        baseline.feedback_wait_p99_us,
        post_fix.feedback_wait_p99_us,
        fb_drop_pct,
    );
}
