//! Bound the wait for a disappearing Winlogon agent, without changing QUIC's
//! idle timeout for ordinary sessions or requiring a new peer protocol.
use super::{ControlMessage, Duration, QuicConn};
use std::sync::{Arc, Mutex};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use vela_protocol::DesktopStateKind;

const HANDOFF_WINDOW: Duration = Duration::from_secs(30);
const PROBE_INTERVAL: Duration = Duration::from_millis(100);
const ACK_BUDGET: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(super) struct UnlockWatch {
    windows: bool,
    locked: bool,
    desktop_v2: bool,
    request: Option<u32>,
    probe: Option<JoinHandle<()>>,
    pub(super) timed_out: bool,
}

impl UnlockWatch {
    pub(super) fn cancel(&mut self) {
        self.request = None;
        if let Some(task) = self.probe.take() {
            task.abort();
        }
    }

    pub(super) fn observe(watch: &Mutex<Self>, msg: &ControlMessage) {
        match msg {
            ControlMessage::HostCapabilities { host_os, .. } => {
                let mut state = watch.lock().unwrap();
                state.windows = host_os.eq_ignore_ascii_case("windows");
                if !state.windows {
                    state.cancel();
                }
            }
            ControlMessage::ScreenLockState { locked, .. } => {
                let mut state = watch.lock().unwrap();
                if !state.desktop_v2 {
                    state.locked = *locked;
                }
            }
            ControlMessage::DesktopStateV2 { state, .. } => {
                let mut watch = watch.lock().unwrap();
                watch.desktop_v2 = true;
                watch.locked =
                    matches!(state, DesktopStateKind::Locked | DesktopStateKind::PreLogon);
                if *state == DesktopStateKind::AccessDenied {
                    watch.cancel();
                }
            }
            ControlMessage::UnlockSessionResponse {
                request_id,
                accepted: false,
                ..
            } => {
                let mut state = watch.lock().unwrap();
                if state.request == Some(*request_id) {
                    state.cancel();
                }
            }
            ControlMessage::Disconnect => watch.lock().unwrap().cancel(),
            _ => {}
        }
    }

    // Reserve before writing: a rejection on the receive task may race write completion.
    pub(super) fn prepare(&mut self, id: u32) {
        self.cancel();
        if self.windows && self.locked {
            self.request = Some(id);
        }
    }

    pub(super) fn start(watch: &Arc<Mutex<Self>>, conn: &QuicConn) {
        let mut state = watch.lock().unwrap();
        if state.request.is_none() {
            return;
        }
        let watch = Arc::downgrade(watch);
        let conn = conn.clone();
        state.probe = Some(tokio::spawn(async move {
            if !matches!(timeout(HANDOFF_WINDOW, lost_path(&conn)).await, Ok(true)) {
                return;
            }
            if let Some(watch) = watch.upgrade() {
                let mut state = watch.lock().unwrap();
                // abort() cannot revoke a task already executing on another worker.
                if state
                    .probe
                    .as_ref()
                    .is_some_and(|p| p.id() == tokio::task::id())
                    && !conn.is_closed()
                {
                    state.timed_out = true;
                    conn.close();
                }
            }
        }));
    }
}

// Existing authenticated QUIC ACKs already prove a return path, including on
// multipath connections. Do not send an extra stream on a busy connection.
fn acknowledgements(conn: &QuicConn) -> u64 {
    match conn {
        QuicConn::Direct { conn, .. } => conn.stats().frame_rx.acks,
        QuicConn::P2p { conn, .. } => {
            let rx = conn.stats().frame_rx;
            rx.acks.saturating_add(rx.path_acks)
        }
    }
}

async fn lost_path(conn: &QuicConn) -> bool {
    let mut acks = acknowledgements(conn);
    loop {
        sleep(PROBE_INTERVAL).await;
        if conn.is_closed() {
            return false;
        }
        let current = acknowledgements(conn);
        if current != acks {
            acks = current;
            continue;
        }

        // A zero-length FIN is ACK-eliciting. The peer reads EOF before any
        // stream kind, so even a busy Winlogon worker need not handle a Ping.
        // Lack of stream credit alone is not evidence of a failed path.
        let Ok(mut stream) = conn.open_uni().await else {
            return false;
        };
        stream.finish();
        let budget = ACK_BUDGET.max(conn.rtt().saturating_mul(4));
        if timeout(budget, stream.stopped()).await.is_err() && acknowledgements(conn) == current {
            return true;
        }
        acks = acknowledgements(conn);
    }
}
