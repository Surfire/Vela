//! Keep this as the only test in this executable. GetProcessHandleCount also
//! counts unrelated handles opened by parallel tests in the same process.
#![cfg(windows)]

use vela_win::lock_screen::switch_current_thread_to_input_desktop;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

fn process_handle_count() -> u32 {
    let mut count = 0;
    unsafe {
        GetProcessHandleCount(GetCurrentProcess(), &mut count)
            .expect("GetProcessHandleCount must succeed");
    }
    count
}

#[test]
fn switch_input_desktop_1000_times_keeps_process_handle_count_bounded() {
    // Warm up the calling thread before taking one baseline.
    let _ = switch_current_thread_to_input_desktop();
    let before = process_handle_count();
    let mut succeeded = 0;
    for _ in 0..1_000 {
        if switch_current_thread_to_input_desktop() {
            succeeded += 1;
        }
    }
    let after = process_handle_count();
    let delta = after.saturating_sub(before);
    eprintln!(
        "HDESK probe: succeeded={succeeded}/1000, before={before}, after={after}, delta={delta}"
    );
    assert!(delta <= 1, "HDESK handle leak detected across 1,000 calls");
    assert!(
        succeeded > 0,
        "no successful input desktop access in this session"
    );
}
