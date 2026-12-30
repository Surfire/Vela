//! Lock-free hot-path, deadlock-free callback drain barrier shared by C-ABI (`lib.rs`)
//! and Android JNI (`android_jni.rs`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

thread_local! {
    /// Zero-allocation single-slot fast TLS depth cache `(barrier_key, depth)` for the 99.99%
    /// single-barrier case; spills to `CALLBACK_BARRIER_OVERFLOW` only if a single thread nests
    /// two distinct `CallbackBarrier` instances simultaneously.
    static CALLBACK_BARRIER_FAST_DEPTH: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
    static CALLBACK_BARRIER_OVERFLOW_LEN: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    static CALLBACK_BARRIER_OVERFLOW: std::cell::RefCell<Vec<(usize, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Unified, lock-free-hot-path, deadlock-free callback drain barrier shared by C-ABI (`lib.rs`)
/// and Android JNI (`android_jni.rs`).
///
/// Guarantees:
/// - Hot-path `run()` performs a single `AtomicUsize::fetch_add` on entry and `fetch_sub` on exit
///   with ZERO mutex or condvar operations unless `STOPPED_BIT` has been set.
/// - Once `mark_stopped()` returns, no new callback invocation can begin (strict `AcqRel`
///   linearization on the single atomic `state` word).
/// - `drain()` blocks deterministically until every sibling thread currently executing a callback
///   on this barrier has exited, even when called from a Tokio worker thread or re-entrantly from
///   inside a callback on this barrier.
/// - Panics unwinding out of a callback still release the in-flight count and wake `drain()`.
pub(crate) struct CallbackBarrier {
    /// High bit = `STOPPED_BIT`; lower bits = live in-flight callback count.
    state: AtomicUsize,
    drain_lock: Mutex<()>,
    drain_cvar: Condvar,
}

impl CallbackBarrier {
    const STOPPED_BIT: usize = 1usize << (usize::BITS - 1);
    const COUNT_MASK: usize = !Self::STOPPED_BIT;

    pub(crate) fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
            drain_lock: Mutex::new(()),
            drain_cvar: Condvar::new(),
        }
    }

    #[inline]
    fn key(&self) -> usize {
        (self as *const Self) as usize
    }

    #[inline]
    pub(crate) fn is_stopped(&self) -> bool {
        (self.state.load(Ordering::Acquire) & Self::STOPPED_BIT) != 0
    }

    /// Marks the barrier stopped so no future `run()` invocation can start.
    /// Linearizes strictly on `self.state`'s single atomic modification order so every concurrent
    /// `run()` orders either before (counted in `state & COUNT_MASK` and awaited by `drain()`)
    /// or after (rejected immediately without executing `f`).
    pub(crate) fn mark_stopped(&self) {
        self.state.fetch_or(Self::STOPPED_BIT, Ordering::AcqRel);
    }

    #[inline]
    fn inc_thread_depth(key: usize) {
        let _ = CALLBACK_BARRIER_FAST_DEPTH.try_with(|fast| {
            let (fk, fd) = fast.get();
            if fk == key {
                fast.set((key, fd + 1));
            } else if fd == 0 {
                fast.set((key, 1));
            } else {
                let _ = CALLBACK_BARRIER_OVERFLOW.try_with(|ov| {
                    let mut depths = ov.borrow_mut();
                    if let Some((_, count)) = depths.iter_mut().find(|(k, _)| *k == key) {
                        *count += 1;
                    } else {
                        depths.push((key, 1));
                        let _ = CALLBACK_BARRIER_OVERFLOW_LEN.try_with(|n| n.set(depths.len()));
                    }
                });
            }
        });
    }

    #[inline]
    fn dec_thread_depth(key: usize) {
        let _ = CALLBACK_BARRIER_FAST_DEPTH.try_with(|fast| {
            let (fk, fd) = fast.get();
            if fk == key && fd > 0 {
                if fd == 1 {
                    fast.set((0, 0));
                } else {
                    fast.set((key, fd - 1));
                }
            } else {
                let _ = CALLBACK_BARRIER_OVERFLOW.try_with(|ov| {
                    let mut depths = ov.borrow_mut();
                    if let Some(pos) = depths.iter().position(|(k, _)| *k == key) {
                        if depths[pos].1 > 1 {
                            depths[pos].1 -= 1;
                        } else {
                            depths.swap_remove(pos);
                            let _ = CALLBACK_BARRIER_OVERFLOW_LEN.try_with(|n| n.set(depths.len()));
                        }
                    }
                });
            }
        });
    }

    #[inline]
    fn current_thread_depth(key: usize) -> usize {
        let fast_d = CALLBACK_BARRIER_FAST_DEPTH
            .try_with(|fast| {
                let (fk, fd) = fast.get();
                if fk == key { fd } else { 0 }
            })
            .unwrap_or(0);
        let ov_len = CALLBACK_BARRIER_OVERFLOW_LEN
            .try_with(std::cell::Cell::get)
            .unwrap_or(0);
        if ov_len == 0 {
            return fast_d;
        }
        let ov_d = CALLBACK_BARRIER_OVERFLOW
            .try_with(|ov| {
                ov.borrow()
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map_or(0, |(_, count)| *count)
            })
            .unwrap_or(0);
        fast_d + ov_d
    }

    #[inline]
    fn notify_drain_waiters(&self) {
        let _guard = self.drain_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.drain_cvar.notify_all();
    }

    /// Executes `f` while counted in `state`, or returns `false` without invoking `f` once stopped.
    #[inline]
    pub(crate) fn run<F: FnOnce()>(&self, f: F) -> bool {
        if (self.state.load(Ordering::Acquire) & Self::STOPPED_BIT) != 0 {
            return false;
        }
        let prev = self.state.fetch_add(1, Ordering::AcqRel);
        if (prev & Self::STOPPED_BIT) != 0 {
            self.state.fetch_sub(1, Ordering::AcqRel);
            self.notify_drain_waiters();
            return false;
        }
        let key = self.key();
        Self::inc_thread_depth(key);
        let _guard = CallbackGuard { barrier: self, key };
        f();
        true
    }

    /// Marks the barrier stopped (if not already) and waits until all sibling threads have exited
    /// their callbacks (`in_flight <= current_thread_depth`), draining all sibling callback threads
    /// deterministically without self-deadlock even on re-entrant teardown.
    pub(crate) fn drain(&self) {
        let key = self.key();
        let self_depth = Self::current_thread_depth(key);
        let prev = self.state.fetch_or(Self::STOPPED_BIT, Ordering::AcqRel);
        if (prev & Self::COUNT_MASK) <= self_depth {
            return;
        }
        let mut guard = self.drain_lock.lock().unwrap_or_else(|e| e.into_inner());
        while (self.state.load(Ordering::Acquire) & Self::COUNT_MASK) > self_depth {
            guard = self
                .drain_cvar
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(test)]
    pub(crate) fn active_count(&self) -> usize {
        self.state.load(Ordering::Acquire) & Self::COUNT_MASK
    }

    #[cfg(test)]
    pub(crate) fn current_thread_depth_for_test(&self) -> usize {
        Self::current_thread_depth(self.key())
    }
}

pub(crate) struct CallbackGuard<'a> {
    barrier: &'a CallbackBarrier,
    key: usize,
}

impl Drop for CallbackGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        CallbackBarrier::dec_thread_depth(self.key);
        let prev = self.barrier.state.fetch_sub(1, Ordering::AcqRel);
        if (prev & CallbackBarrier::STOPPED_BIT) != 0 {
            self.barrier.notify_drain_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CallbackBarrier;
    use crate::SafeRuntime;
    use std::panic::AssertUnwindSafe;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    #[test]
    fn callback_barrier_intentional_disconnect_suppresses_disconnected_and_waits_300ms_inflight() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("vela-jni-barrier-test")
            .build()
            .unwrap();
        let barrier = Arc::new(CallbackBarrier::new());
        let close_notify = Arc::new(Notify::new());

        let inflight_started = Arc::new(AtomicBool::new(false));
        let inflight_finished_before_return = Arc::new(AtomicBool::new(false));
        let disconnect_returned = Arc::new(AtomicBool::new(false));
        let post_disconnect_callbacks = Arc::new(AtomicUsize::new(0));
        let disconnected_emitted = Arc::new(AtomicUsize::new(0));

        // 1. Slow 300ms in-flight callback (longer than SafeRuntime's 250ms shutdown timeout)
        {
            let barrier = barrier.clone();
            let started = inflight_started.clone();
            let finished = inflight_finished_before_return.clone();
            let returned = disconnect_returned.clone();
            let post = post_disconnect_callbacks.clone();
            rt.spawn(async move {
                barrier.run(|| {
                    started.store(true, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(300));
                    if returned.load(Ordering::Acquire) {
                        post.fetch_add(1, Ordering::SeqCst);
                    } else {
                        finished.store(true, Ordering::Release);
                    }
                });
            });
        }

        // 2. Simulated control receive loop that emits `onDisconnected` when session closes
        {
            let barrier = barrier.clone();
            let notify = close_notify.clone();
            let disc = disconnected_emitted.clone();
            let returned = disconnect_returned.clone();
            let post = post_disconnect_callbacks.clone();
            rt.spawn(async move {
                notify.notified().await;
                barrier.run(|| {
                    disc.fetch_add(1, Ordering::SeqCst);
                    if returned.load(Ordering::Acquire) {
                        post.fetch_add(1, Ordering::SeqCst);
                    }
                });
            });
        }

        for _ in 0..200 {
            if inflight_started.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(inflight_started.load(Ordering::Acquire));

        let safe_rt = SafeRuntime::new(rt);
        let t0 = std::time::Instant::now();
        // Exact nativeDisconnect / nativeRfbDisconnect sequence:
        barrier.mark_stopped();
        close_notify.notify_waiters();
        barrier.drain();
        safe_rt.shutdown();
        disconnect_returned.store(true, Ordering::Release);
        let elapsed = t0.elapsed();

        assert!(
            elapsed >= Duration::from_millis(250),
            "barrier.drain() must wait for full 300ms in-flight callback (elapsed={elapsed:?})"
        );
        assert!(
            inflight_finished_before_return.load(Ordering::Acquire),
            "300ms in-flight callback must finish BEFORE disconnect returns"
        );
        assert_eq!(
            disconnected_emitted.load(Ordering::SeqCst),
            0,
            "intentional disconnect must suppress spurious onDisconnected"
        );
        assert_eq!(
            post_disconnect_callbacks.load(Ordering::SeqCst),
            0,
            "ZERO callbacks may execute after disconnect returns"
        );
    }

    #[test]
    fn callback_barrier_persistent_worker_2500_emissions_and_panic_unwind_keep_depth_zero() {
        let barrier = Arc::new(CallbackBarrier::new());
        let executed = Arc::new(AtomicUsize::new(0));
        let b_bg = barrier.clone();
        let e_bg = executed.clone();

        let jh = std::thread::spawn(move || {
            for i in 0..2_500usize {
                let ran = b_bg.run(|| {
                    e_bg.fetch_add(1, Ordering::Relaxed);
                    // Exercise nested re-entrant emission periodically
                    if i.is_multiple_of(250) {
                        assert_eq!(b_bg.current_thread_depth_for_test(), 1);
                        b_bg.run(|| {
                            assert_eq!(b_bg.current_thread_depth_for_test(), 2);
                        });
                        assert_eq!(b_bg.current_thread_depth_for_test(), 1);
                    }
                });
                assert!(ran);
                assert_eq!(b_bg.current_thread_depth_for_test(), 0);
            }

            // Verify panic inside callback still runs Drop guard and cleans depth + active count.
            let panicked = std::panic::catch_unwind(AssertUnwindSafe(|| {
                b_bg.run(|| {
                    assert_eq!(b_bg.current_thread_depth_for_test(), 1);
                    panic!("simulated callback panic");
                });
            }));
            assert!(panicked.is_err());
            assert_eq!(b_bg.current_thread_depth_for_test(), 0);
            assert_eq!(b_bg.active_count(), 0);
        });
        jh.join().unwrap();

        assert_eq!(executed.load(Ordering::SeqCst), 2_500);
        barrier.mark_stopped();
        assert!(!barrier.run(|| {
            executed.fetch_add(1, Ordering::SeqCst);
        }));
        barrier.drain();
        assert_eq!(barrier.active_count(), 0);
        assert_eq!(executed.load(Ordering::SeqCst), 2_500);
    }

    #[test]
    fn callback_barrier_lock_free_reentrant_drain_waits_for_sibling_without_self_deadlock() {
        let barrier = Arc::new(CallbackBarrier::new());
        let sibling_entered = Arc::new(AtomicBool::new(false));
        let sibling_done = Arc::new(AtomicBool::new(false));
        let reentrant_drain_done = Arc::new(AtomicBool::new(false));

        let b_sib = barrier.clone();
        let sib_in = sibling_entered.clone();
        let sib_out = sibling_done.clone();
        let sibling = std::thread::spawn(move || {
            let ran = b_sib.run(|| {
                sib_in.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_millis(80));
                sib_out.store(true, Ordering::Release);
            });
            assert!(ran);
        });

        for _ in 0..200 {
            if sibling_entered.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(sibling_entered.load(Ordering::Acquire));

        // Re-entrant drain from inside `barrier.run(...)` on this thread must wait for sibling
        // to exit (active_count drops 2 -> 1), then return immediately without deadlocking on self.
        let ran = barrier.run(|| {
            assert_eq!(barrier.current_thread_depth_for_test(), 1);
            barrier.drain();
            assert!(
                sibling_done.load(Ordering::Acquire),
                "re-entrant drain must wait until sibling thread finishes its callback"
            );
            reentrant_drain_done.store(true, Ordering::Release);
        });
        assert!(ran);
        sibling.join().unwrap();
        assert!(reentrant_drain_done.load(Ordering::Acquire));
        assert!(barrier.is_stopped());
        assert_eq!(barrier.active_count(), 0);
        assert_eq!(barrier.current_thread_depth_for_test(), 0);
        assert!(!barrier.run(|| panic!("must never invoke callback after drain")));
    }
}
