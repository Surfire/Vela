//! Local IPC Daemon maintaining a persistent QUIC+mTLS `RemoteAgentSession` across
//! stateless `vela` CLI subcommands and `vela mcp` tool calls.
//!
//! Uses an owner-only (`0o600`) Unix Domain Socket on macOS/Linux (never occupies TCP ports
//! like `127.0.0.1:8765`), and auto-disconnects after the idle timeout expires so the remote
//! host's single active session is cleanly released.

pub mod session;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, Notify};
use vela_protocol::StillFormat;

use crate::core::ApiResponse;
use crate::core::coords::CoordSpace;
use crate::daemon::session::{ConnectParams, RemoteAgentSession, StepSpec};
use crate::store::{daemon_socket_path, state_dir};

/// Bounded LRU capacity for daemon-managed async `vela_delegate` jobs so long-running
/// daemons never leak memory.
pub const MAX_DELEGATE_JOBS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum DaemonRequest {
    Connect(ConnectParams),
    Disconnect,
    Status,
    Displays,
    Windows,
    WindowLocations {
        #[serde(default)]
        app_filter: Option<String>,
    },
    MoveWindow {
        window_id: Option<u32>,
        app: Option<String>,
        target_display: String,
        #[serde(default = "default_true_flag")]
        fit: bool,
        #[serde(default)]
        execute: bool,
        #[serde(default)]
        dry_run: bool,
        #[serde(default)]
        confirm: Option<String>,
    },
    Shot {
        out_path: Option<PathBuf>,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_width: u16,
        format: StillFormat,
        grid: bool,
    },
    Tree {
        display_id: Option<String>,
        window_id: Option<u32>,
        max_depth: u8,
        max_nodes: u16,
    },
    State {
        out_path: Option<PathBuf>,
        display_id: Option<String>,
        window_id: Option<u32>,
        max_width: u16,
        max_depth: u8,
        max_nodes: u16,
        format: StillFormat,
        grid: bool,
    },
    AxInspect {
        x: f64,
        y: f64,
        coord_space: CoordSpace,
    },
    Act {
        token: String,
        action: String,
        text: Option<String>,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Click {
        x: f64,
        y: f64,
        coord_space: CoordSpace,
        button: String,
        double: bool,
        ladder: String,
        force_borrow: bool,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Drag {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        coord_space: CoordSpace,
        button: String,
        steps: u8,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Scroll {
        x: f64,
        y: f64,
        dx: f32,
        dy: f32,
        coord_space: CoordSpace,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Type {
        text: String,
        multiline_paste: bool,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Key {
        combo: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Instant {
        command: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Window {
        op: String,
        window_id: Option<u32>,
        #[serde(default)]
        app: Option<String>,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Display {
        target: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    ClipGet,
    ClipSet {
        text: String,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    FilePush {
        path: PathBuf,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    RunSteps {
        steps: Vec<StepSpec>,
        observe_end: bool,
        out_path: Option<PathBuf>,
        execute: bool,
        dry_run: bool,
        confirm: Option<String>,
    },
    Guide {
        annotations: Vec<vela_protocol::GuideAnnotation>,
        clear: bool,
    },
    DelegateStart {
        goal: String,
        #[serde(default = "default_virtual_display")]
        target_display: String,
        #[serde(default)]
        dry_run: bool,
        #[serde(default = "default_delegate_max_steps")]
        max_steps: u32,
        #[serde(default)]
        provider: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        mira_url: Option<String>,
        #[serde(default)]
        confirm: Option<String>,
    },
    DelegateStatus {
        job_id: String,
    },
    DelegateCancel {
        job_id: String,
    },
    Shutdown,
}

fn default_true_flag() -> bool {
    true
}

fn default_virtual_display() -> String {
    "virtual".to_string()
}

fn default_delegate_max_steps() -> u32 {
    12
}

#[derive(Default)]
pub struct DaemonState {
    pub active: Option<Arc<RemoteAgentSession>>,
}

pub async fn dispatch_request(
    state: &Arc<Mutex<DaemonState>>,
    req: DaemonRequest,
    shutdown: &Arc<Notify>,
) -> ApiResponse {
    match req {
        DaemonRequest::Shutdown => {
            if let Some(prev) = state.lock().await.active.take() {
                let _ = prev.disconnect().await;
            }
            shutdown.notify_waiters();
            ApiResponse::ok(serde_json::json!({ "daemon_shutdown": true }))
        }
        DaemonRequest::Connect(params) => {
            if let Some(prev) = state.lock().await.active.take() {
                let _ = prev.disconnect().await;
            }
            match RemoteAgentSession::connect(params).await {
                Ok(sess) => {
                    let sess = Arc::new(sess);
                    let resp = sess.status_json();
                    state.lock().await.active = Some(sess);
                    resp
                }
                Err(err) => *err,
            }
        }
        DaemonRequest::Disconnect => {
            if let Some(prev) = state.lock().await.active.take() {
                let resp = prev.disconnect().await;
                shutdown.notify_waiters();
                resp
            } else {
                shutdown.notify_waiters();
                ApiResponse::ok(serde_json::json!({ "disconnected": true, "was_connected": false }))
            }
        }
        DaemonRequest::DelegateStatus { job_id } => {
            let _ = job_id;
            ApiResponse::err(
                "FEATURE_UNAVAILABLE",
                "vela_delegate_status requires Vela-Pro.",
                false,
            )
        }
        DaemonRequest::DelegateCancel { job_id } => {
            let _ = job_id;
            ApiResponse::err(
                "FEATURE_UNAVAILABLE",
                "vela_delegate_cancel requires Vela-Pro.",
                false,
            )
        }
        DaemonRequest::Status => {
            let guard = state.lock().await;
            if let Some(ref sess) = guard.active {
                sess.status_json()
            } else {
                ApiResponse::ok(serde_json::json!({
                    "connected": false,
                    "daemon_running": true,
                }))
            }
        }
        other => {
            let sess = {
                let mut guard = state.lock().await;
                if let Some(ref s) = guard.active
                    && s.is_disconnected()
                {
                    guard.active = None;
                }
                guard.active.clone()
            };
            let Some(sess) = sess else {
                return ApiResponse::err(
                    "NOT_CONNECTED",
                    "no active remote session; run `vela connect <host>` first",
                    true,
                );
            };
            match other {
                DaemonRequest::Displays => sess.displays_json(),
                DaemonRequest::Windows => sess.list_windows().await,
                DaemonRequest::WindowLocations { app_filter } => {
                    sess.list_window_locations(app_filter).await
                }
                DaemonRequest::MoveWindow {
                    window_id,
                    app,
                    target_display,
                    fit,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.move_window_to_display(
                        window_id,
                        app,
                        target_display,
                        fit,
                        execute,
                        dry_run,
                        confirm,
                    )
                    .await
                }
                DaemonRequest::Shot {
                    out_path,
                    display_id,
                    window_id,
                    max_width,
                    format,
                    grid,
                } => {
                    sess.shot(out_path, display_id, window_id, max_width, format, grid)
                        .await
                }
                DaemonRequest::Tree {
                    display_id,
                    window_id,
                    max_depth,
                    max_nodes,
                } => sess.tree(display_id, window_id, max_depth, max_nodes).await,
                DaemonRequest::State {
                    out_path,
                    display_id,
                    window_id,
                    max_width,
                    max_depth,
                    max_nodes,
                    format,
                    grid,
                } => {
                    sess.state_observe(
                        out_path, display_id, window_id, max_width, max_depth, max_nodes, format,
                        grid,
                    )
                    .await
                }
                DaemonRequest::AxInspect { x, y, coord_space } => {
                    sess.ax_inspect(x, y, coord_space).await
                }
                DaemonRequest::Act {
                    token,
                    action,
                    text,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.act(token, action, text, execute, dry_run, confirm)
                        .await
                }
                DaemonRequest::Click {
                    x,
                    y,
                    coord_space,
                    button,
                    double,
                    ladder,
                    force_borrow,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.click(
                        x,
                        y,
                        coord_space,
                        &button,
                        double,
                        &ladder,
                        force_borrow,
                        execute,
                        dry_run,
                        confirm,
                    )
                    .await
                }
                DaemonRequest::Drag {
                    x1,
                    y1,
                    x2,
                    y2,
                    coord_space,
                    button,
                    steps,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.drag(
                        x1,
                        y1,
                        x2,
                        y2,
                        coord_space,
                        &button,
                        steps,
                        execute,
                        dry_run,
                        confirm,
                    )
                    .await
                }
                DaemonRequest::Scroll {
                    x,
                    y,
                    dx,
                    dy,
                    coord_space,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.scroll(x, y, dx, dy, coord_space, execute, dry_run, confirm)
                        .await
                }
                DaemonRequest::Type {
                    text,
                    multiline_paste,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.type_text(text, multiline_paste, execute, dry_run, confirm)
                        .await
                }
                DaemonRequest::Key {
                    combo,
                    execute,
                    dry_run,
                    confirm,
                } => sess.key_combo(combo, execute, dry_run, confirm).await,
                DaemonRequest::Instant {
                    command,
                    execute,
                    dry_run,
                    confirm,
                } => sess.instant(command, execute, dry_run, confirm).await,
                DaemonRequest::Window {
                    op,
                    window_id,
                    app,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.window_op(&op, window_id, app, execute, dry_run, confirm)
                        .await
                }
                DaemonRequest::Display {
                    target,
                    execute,
                    dry_run,
                    confirm,
                } => sess.display_target(target, execute, dry_run, confirm).await,
                DaemonRequest::ClipGet => sess.clip_get(),
                DaemonRequest::ClipSet {
                    text,
                    execute,
                    dry_run,
                    confirm,
                } => sess.clip_set(text, execute, dry_run, confirm).await,
                DaemonRequest::FilePush {
                    path,
                    execute,
                    dry_run,
                    confirm,
                } => sess.file_push(path, execute, dry_run, confirm).await,
                DaemonRequest::RunSteps {
                    steps,
                    observe_end,
                    out_path,
                    execute,
                    dry_run,
                    confirm,
                } => {
                    sess.run_steps(steps, observe_end, out_path, execute, dry_run, confirm)
                        .await
                }
                DaemonRequest::Guide { annotations, clear } => sess.guide(annotations, clear).await,
                DaemonRequest::DelegateStart {
                    goal,
                    target_display,
                    dry_run,
                    max_steps,
                    provider,
                    model,
                    mira_url,
                    confirm,
                } => {
                    let _ = (
                        goal,
                        target_display,
                        dry_run,
                        max_steps,
                        provider,
                        model,
                        mira_url,
                        confirm,
                    );
                    ApiResponse::err(
                        "FEATURE_UNAVAILABLE",
                        "vela_delegate requires Vela-Pro.",
                        false,
                    )
                }
                DaemonRequest::Connect(_)
                | DaemonRequest::Disconnect
                | DaemonRequest::Status
                | DaemonRequest::DelegateStatus { .. }
                | DaemonRequest::DelegateCancel { .. }
                | DaemonRequest::Shutdown => unreachable!(),
            }
        }
    }
}

#[cfg(unix)]
pub async fn run_daemon_server(sock_path: Option<PathBuf>) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;

    let path = sock_path.unwrap_or_else(daemon_socket_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create state dir failed: {e}"))?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    if path.exists() {
        let _ = fs::remove_file(&path);
    }

    let listener = UnixListener::bind(&path)
        .map_err(|e| format!("bind daemon socket {} failed: {e}", path.display()))?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));

    let state = Arc::new(Mutex::new(DaemonState::default()));
    let shutdown = Arc::new(Notify::new());

    // Idle watchdog: releases host's single active session cleanly when agent goes idle.
    let idle_state = Arc::clone(&state);
    let idle_shutdown = Arc::clone(&shutdown);
    let watchdog = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        let mut idle_without_session_ticks = 0u32;
        loop {
            tick.tick().await;
            let expired_sess = {
                let mut guard = idle_state.lock().await;
                let has_running_jobs = false;

                if let Some(ref sess) = guard.active {
                    idle_without_session_ticks = 0;
                    if sess.is_disconnected() || (!has_running_jobs && sess.is_idle_expired()) {
                        guard.active.take()
                    } else {
                        None
                    }
                } else {
                    if !has_running_jobs {
                        idle_without_session_ticks += 1;
                    }
                    None
                }
            };
            if let Some(sess) = expired_sess {
                let _ = sess.disconnect().await;
                idle_shutdown.notify_waiters();
                break;
            }
            if idle_without_session_ticks >= 12 {
                // 60s without any connected session -> exit daemon cleanly.
                idle_shutdown.notify_waiters();
                break;
            }
        }
    });

    loop {
        tokio::select! {
            _ = shutdown.notified() => break,
            accept_res = listener.accept() => {
                let Ok((stream, _)) = accept_res else { continue };
                let st = Arc::clone(&state);
                let sd = Arc::clone(&shutdown);
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut lines = BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if line.trim().is_empty() {
                            continue;
                        }
                        let resp = match serde_json::from_str::<DaemonRequest>(&line) {
                            Ok(req) => dispatch_request(&st, req, &sd).await,
                            Err(e) => ApiResponse::err("BAD_IPC_REQUEST", e.to_string(), false),
                        };
                        if let Ok(mut out) = serde_json::to_string(&resp) {
                            out.push('\n');
                            let _ = writer.write_all(out.as_bytes()).await;
                            let _ = writer.flush().await;
                        }
                    }
                });
            }
        }
    }

    watchdog.abort();
    if let Some(sess) = state.lock().await.active.take() {
        let _ = sess.disconnect().await;
    }
    let _ = fs::remove_file(&path);
    Ok(())
}

#[cfg(not(unix))]
pub async fn run_daemon_server(_sock_path: Option<PathBuf>) -> Result<(), String> {
    use tokio::net::TcpListener;

    let dir = state_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("create state dir failed: {e}"))?;
    let port_file = dir.join("daemon.port");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("bind loopback daemon failed: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    fs::write(&port_file, port.to_string()).map_err(|e| e.to_string())?;

    let state = Arc::new(Mutex::new(DaemonState::default()));
    let shutdown = Arc::new(Notify::new());
    loop {
        tokio::select! {
            _ = shutdown.notified() => break,
            accept_res = listener.accept() => {
                let Ok((stream, _)) = accept_res else { continue };
                let st = Arc::clone(&state);
                let sd = Arc::clone(&shutdown);
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut lines = BufReader::new(reader).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        if line.trim().is_empty() { continue; }
                        let resp = match serde_json::from_str::<DaemonRequest>(&line) {
                            Ok(req) => dispatch_request(&st, req, &sd).await,
                            Err(e) => ApiResponse::err("BAD_IPC_REQUEST", e.to_string(), false),
                        };
                        if let Ok(mut out) = serde_json::to_string(&resp) {
                            out.push('\n');
                            let _ = writer.write_all(out.as_bytes()).await;
                            let _ = writer.flush().await;
                        }
                    }
                });
            }
        }
    }
    let _ = fs::remove_file(&port_file);
    Ok(())
}

#[cfg(unix)]
pub async fn send_rpc_to_socket(
    sock_path: &Path,
    req: &DaemonRequest,
) -> Result<ApiResponse, String> {
    use tokio::net::UnixStream;

    let stream = UnixStream::connect(sock_path)
        .await
        .map_err(|e| format!("connect daemon socket failed: {e}"))?;
    let (reader, mut writer) = stream.into_split();
    let mut payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
    payload.push('\n');
    writer
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| format!("write daemon socket failed: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("flush daemon socket failed: {e}"))?;

    let timeout_secs = if matches!(req, DaemonRequest::Shutdown) {
        2
    } else {
        30
    };
    let mut lines = BufReader::new(reader).lines();
    let line = tokio::time::timeout(Duration::from_secs(timeout_secs), lines.next_line())
        .await
        .map_err(|_| "timed out waiting for daemon reply".to_string())?
        .map_err(|e| format!("read daemon reply failed: {e}"))?
        .ok_or_else(|| "daemon closed connection without replying".to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("parse daemon reply failed: {e}"))
}

#[cfg(not(unix))]
pub async fn send_rpc_to_socket(
    _sock_path: &Path,
    req: &DaemonRequest,
) -> Result<ApiResponse, String> {
    use tokio::net::TcpStream;

    let port_raw = fs::read_to_string(state_dir().join("daemon.port"))
        .map_err(|e| format!("daemon not running: {e}"))?;
    let port: u16 = port_raw
        .trim()
        .parse()
        .map_err(|_| "invalid daemon.port".to_string())?;
    let stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| format!("connect daemon failed: {e}"))?;
    let (reader, mut writer) = stream.into_split();
    let mut payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
    payload.push('\n');
    writer
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())?;
    let mut lines = BufReader::new(reader).lines();
    let line = lines
        .next_line()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "daemon closed connection".to_string())?;
    serde_json::from_str(&line).map_err(|e| e.to_string())
}

/// Sends an IPC request to the local daemon, optionally auto-spawning `vela daemon` if not yet running.
pub async fn send_rpc(req: &DaemonRequest, auto_spawn: bool) -> ApiResponse {
    let sock = daemon_socket_path();
    if let Ok(resp) = send_rpc_to_socket(&sock, req).await {
        return resp;
    }
    if !auto_spawn {
        return ApiResponse::err(
            "DAEMON_NOT_RUNNING",
            "vela daemon is not running; run `vela connect <host>` first",
            true,
        );
    }

    if let Err(e) = spawn_background_daemon() {
        return ApiResponse::err("DAEMON_SPAWN_FAILED", e, true);
    }

    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(resp) = send_rpc_to_socket(&sock, req).await {
            return resp;
        }
    }
    ApiResponse::err(
        "DAEMON_START_TIMEOUT",
        format!(
            "daemon spawned but socket {} did not become ready in 2s",
            sock.display()
        ),
        true,
    )
}

fn spawn_background_daemon() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("resolve current_exe failed: {e}"))?;
    let dir = state_dir();
    let _ = fs::create_dir_all(&dir);
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()
        .map_err(|e| format!("failed to spawn detached vela daemon: {e}"))?;
    Ok(())
}
