//! Thin JSON-RPC 2.0 stdio Model Context Protocol (MCP) server (`vela mcp`).
//!
//! Shares the exact same `vela-cu-core` Safety Gate, default `dry-run`, `norm1000` coordinate
//! engine, Action Ladder, Six Clocks telemetry, and local daemon session as the CLI.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use vela_protocol::StillFormat;

use crate::core::ApiResponse;
use crate::core::coords::CoordSpace;
use crate::core::telemetry::{default_telemetry_path, tail_records};
use crate::daemon::session::{ConnectParams, StepSpec};
use crate::daemon::{DaemonRequest, send_rpc};
use crate::store::{
    ensure_cli_identity, import_desktop_hosts, load_hosts, resolve_host, state_dir,
};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Boxed async result returned by [`McpToolProvider::call_tool`].
pub type McpToolFuture<'a> = Pin<Box<dyn Future<Output = ApiResponse> + Send + 'a>>;

/// Open-Core extension seam allowing external or commercial (Vela-Pro) MCP tool suites
/// (such as `vela_delegate`) to register tools cleanly through a single trait boundary
/// without scattering `#[cfg(feature = "...")]` branches across `vela-cli`.
pub trait McpToolProvider: Send + Sync {
    /// Returns JSON Schema tool definitions to expose in `tools/list`.
    fn tool_definitions(&self) -> Vec<Value>;

    /// Fast synchronous predicate indicating whether this provider handles `name`.
    fn handles(&self, name: &str) -> bool;

    /// Executes an MCP tool handled by this provider.
    fn call_tool<'a>(&'a self, name: &'a str, args: &'a Value) -> McpToolFuture<'a>;
}

/// Zero-overhead default provider for Open-Core builds (registers no extra tools).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopMcpToolProvider;

impl McpToolProvider for NoopMcpToolProvider {
    fn tool_definitions(&self) -> Vec<Value> {
        Vec::new()
    }

    fn handles(&self, _name: &str) -> bool {
        false
    }

    fn call_tool<'a>(&'a self, name: &'a str, _args: &'a Value) -> McpToolFuture<'a> {
        let name = name.to_string();
        Box::pin(async move {
            ApiResponse::err("UNKNOWN_TOOL", format!("unknown MCP tool '{name}'"), false)
        })
    }
}

pub fn tool_definitions() -> Value {
    tool_definitions_with(&[])
}

/// Returns base open-source MCP tool definitions plus any non-conflicting definitions registered
/// by external [`McpToolProvider`]s. Base tool names cannot be shadowed by external providers.
pub fn tool_definitions_with(providers: &[&dyn McpToolProvider]) -> Value {
    let mut tools = vec![
        json!({
            "name": "vela_hosts",
            "description": "List saved remote Vela hosts or import host addresses/fingerprints read-only from Desktop Viewer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "import_desktop": { "type": "boolean", "default": false }
                }
            }
        }),
        json!({
            "name": "vela_connect",
            "description": "Connect to a remote Vela host (LAN / Tailscale / iroh P2P) in zero-video-overhead agent mode. Defaults to dry-run mode unless live=true.",
            "inputSchema": {
                "type": "object",
                "required": ["host"],
                "properties": {
                    "host": { "type": "string", "description": "Saved host name/ID/fingerprint prefix or host:port" },
                    "pairing_token": { "type": "string" },
                    "display": { "type": "string", "description": "virtual (recommended non-intrusive sandbox), primary, or physical:<id>" },
                    "live": { "type": "boolean", "default": false, "description": "Unlock live execution (default false = dry-run)" },
                    "idle_timeout_secs": { "type": "integer", "default": 600 }
                }
            }
        }),
        json!({
            "name": "vela_status",
            "description": "Inspect active Vela agent session status, active display, mode (dry-run/live), and active app.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "vela_disconnect",
            "description": "Disconnect the active remote session and release the host.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "vela_displays",
            "description": "List selectable host displays (virtual and physical monitors).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "vela_windows",
            "description": "List manageable windows on the remote host with window_id, pid, app_name, bundle_id, title, and display placement (optionally filtered by app name).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "Optional case-insensitive app name/bundle filter" }
                }
            }
        }),
        json!({
            "name": "vela_move_window",
            "description": "Move a remote window (by window_id or app name) to another host display (virtual, primary, or physical:<id>), optionally fitting it into the target screen bounds.",
            "inputSchema": {
                "type": "object",
                "required": ["target_display"],
                "properties": {
                    "window_id": { "type": "integer" },
                    "app": { "type": "string" },
                    "target_display": { "type": "string", "description": "Target display: virtual | primary | physical:<id>" },
                    "fit": { "type": "boolean", "default": true },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_return_window",
            "description": "Return a moved remote window (by window_id or app name) or all Vela-moved windows back to their original display.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window_id": { "type": "integer" },
                    "app": { "type": "string" },
                    "all": { "type": "boolean", "default": false },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_state",
            "description": "1-RTT hybrid observation: captures both an on-demand snapshot image file and a bounded sparse AX/UIA tree with snapshot-bound element_tokens (s<gen>:<idx>). Password fields are never read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "display_id": { "type": "string" },
                    "window_id": { "type": "integer" },
                    "max_width": { "type": "integer", "default": 1280 },
                    "max_depth": { "type": "integer", "default": 5 },
                    "max_nodes": { "type": "integer", "default": 120 },
                    "format": { "type": "string", "enum": ["jpeg", "png", "webp"], "default": "jpeg" },
                    "grid": { "type": "boolean", "default": false, "description": "Overlay 0..1000 norm1000 coordinate grid onto snapshot image" },
                    "out_path": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_shot",
            "description": "Capture an on-demand high-resolution screenshot without video decoding.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "display_id": { "type": "string" },
                    "window_id": { "type": "integer" },
                    "max_width": { "type": "integer", "default": 1280 },
                    "format": { "type": "string", "enum": ["jpeg", "png", "webp"], "default": "jpeg" },
                    "grid": { "type": "boolean", "default": false },
                    "out_path": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_act",
            "description": "L1 background semantic action against an element_token from vela_state (zero cursor/focus theft). Returns STALE_ELEMENT if outdated.",
            "inputSchema": {
                "type": "object",
                "required": ["token", "action"],
                "properties": {
                    "token": { "type": "string" },
                    "action": { "type": "string", "description": "press | set_value | focus | show_menu | increment | decrement" },
                    "text": { "type": "string" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_click",
            "description": "Click at coordinates (default coord_space=norm1000 [0..1000]). Uses Action Ladder auto|semantic|virtual|primary and Safety Gate.",
            "inputSchema": {
                "type": "object",
                "required": ["x", "y"],
                "properties": {
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "coord_space": { "type": "string", "enum": ["norm1000", "norm01", "px"], "default": "norm1000" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                    "double": { "type": "boolean", "default": false },
                    "ladder": { "type": "string", "enum": ["auto", "semantic", "virtual", "primary"], "default": "auto" },
                    "force_borrow": { "type": "boolean", "default": false },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_type",
            "description": "Inject UTF-8 text via Vela 3-tier Unicode TextCommit (never auto-appends Enter).",
            "inputSchema": {
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "multiline_paste": { "type": "boolean", "default": true },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_key",
            "description": "Send a key or shortcut combo (e.g. cmd+c, ctrl+shift+p, return, escape).",
            "inputSchema": {
                "type": "object",
                "required": ["combo"],
                "properties": {
                    "combo": { "type": "string" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_instant",
            "description": "1ms deterministic instant command (scroll-down, tab-next, zoom-in, copy, paste, undo, back, space-right, etc.) bypassing VLM latency.",
            "inputSchema": {
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_window",
            "description": "Orchestrate windows on virtual display: pull, focus, return, or return-all.",
            "inputSchema": {
                "type": "object",
                "required": ["op"],
                "properties": {
                    "op": { "type": "string", "enum": ["pull", "focus", "return", "return-all"] },
                    "window_id": { "type": "integer" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_display",
            "description": "Switch active display target (virtual, primary, or physical:<id>).",
            "inputSchema": {
                "type": "object",
                "required": ["target"],
                "properties": {
                    "target": { "type": "string" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_run_steps",
            "description": "Execute a deterministic multi-step batch (stops on first error) with optional end-of-batch state observation.",
            "inputSchema": {
                "type": "object",
                "required": ["steps"],
                "properties": {
                    "steps": { "type": "array", "items": { "type": "object" } },
                    "observe_end": { "type": "boolean", "default": false },
                    "out_path": { "type": "string" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_clip",
            "description": "Read last synced remote clipboard text or push text to remote clipboard.",
            "inputSchema": {
                "type": "object",
                "required": ["op"],
                "properties": {
                    "op": { "type": "string", "enum": ["get", "set"] },
                    "text": { "type": "string" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_file_push",
            "description": "Transfer a local file over encrypted QUIC stream (0x04) with SHA-256 verification.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "execute": { "type": "boolean", "default": false },
                    "dry_run": { "type": "boolean", "default": false },
                    "confirm": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "vela_guide",
            "description": "Render read-only visual teaching overlays (circle/highlight/arrow/label in norm1000) on the remote host without injecting any input. Set clear=true to dismiss.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "clear": { "type": "boolean", "default": false },
                    "kind": { "type": "string", "enum": ["circle", "highlight", "arrow", "label"], "default": "circle" },
                    "x": { "type": "integer", "description": "norm1000 X (0..1000)" },
                    "y": { "type": "integer", "description": "norm1000 Y (0..1000)" },
                    "w": { "type": "integer", "default": 0 },
                    "h": { "type": "integer", "default": 0 },
                    "label": { "type": "string", "default": "" },
                    "ttl_ms": { "type": "integer", "default": 4500 }
                }
            }
        }),
        json!({
            "name": "vela_telemetry",
            "description": "Tail recent Six Clocks JSONL latency telemetry records.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "default": 20 }
                }
            }
        }),
    ];

    if !providers.is_empty() {
        let mut seen: std::collections::HashSet<String> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        for provider in providers {
            for def in provider.tool_definitions() {
                let Some(name) = def.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if seen.insert(name.to_string()) {
                    tools.push(def);
                }
            }
        }
    }

    Value::Array(tools)
}

pub async fn handle_tool_call(name: &str, args: &Value) -> ApiResponse {
    handle_tool_call_with(name, args, &[]).await
}

/// Dispatches an MCP tool call: open-source base primitives always take priority, then any
/// registered [`McpToolProvider`] claiming [`McpToolProvider::handles`], falling back cleanly
/// to `FEATURE_UNAVAILABLE` for Pro-only delegate tools or `UNKNOWN_TOOL`.
pub async fn handle_tool_call_with(
    name: &str,
    args: &Value,
    providers: &[&dyn McpToolProvider],
) -> ApiResponse {
    let get_bool = |k: &str| args.get(k).and_then(Value::as_bool).unwrap_or(false);
    let get_str = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
    let get_u32 = |k: &str| args.get(k).and_then(Value::as_u64).map(|v| v as u32);
    let get_u16 = |k: &str, d: u16| {
        args.get(k)
            .and_then(Value::as_u64)
            .map(|v| v as u16)
            .unwrap_or(d)
    };

    match name {
        "vela_hosts" => {
            if get_bool("import_desktop") {
                match import_desktop_hosts() {
                    Ok(imported) => ApiResponse::ok(json!({ "imported": imported })),
                    Err(e) => ApiResponse::err("IMPORT_FAILED", e, false),
                }
            } else {
                match load_hosts() {
                    Ok(hosts) => {
                        let id_fp = ensure_cli_identity().ok().map(|i| i.fingerprint_hex());
                        ApiResponse::ok(json!({ "cli_fingerprint": id_fp, "hosts": hosts }))
                    }
                    Err(e) => ApiResponse::err("STORE_ERROR", e, false),
                }
            }
        }
        "vela_connect" => {
            let Some(host_q) = get_str("host") else {
                return ApiResponse::err("INVALID_ARG", "missing required 'host'", false);
            };
            let host = match resolve_host(&host_q) {
                Ok(h) => h,
                Err(e) => return ApiResponse::err("HOST_NOT_FOUND", e, false),
            };
            let req = DaemonRequest::Connect(ConnectParams {
                host,
                pairing_token: get_str("pairing_token"),
                display: get_str("display"),
                width: 1440,
                height: 900,
                live: get_bool("live"),
                idle_timeout_secs: args
                    .get("idle_timeout_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(600),
            });
            send_rpc(&req, true).await
        }
        "vela_status" => send_rpc(&DaemonRequest::Status, false).await,
        "vela_disconnect" => send_rpc(&DaemonRequest::Disconnect, false).await,
        "vela_displays" => send_rpc(&DaemonRequest::Displays, false).await,
        "vela_windows" => {
            let app_filter = get_str("app").or_else(|| get_str("app_filter"));
            send_rpc(&DaemonRequest::WindowLocations { app_filter }, false).await
        }
        "vela_move_window" => {
            let Some(target_display) = get_str("target_display") else {
                return ApiResponse::err("INVALID_ARG", "target_display is required", false);
            };
            let fit = args.get("fit").and_then(Value::as_bool).unwrap_or(true);
            let req = DaemonRequest::MoveWindow {
                window_id: get_u32("window_id"),
                app: get_str("app"),
                target_display,
                fit,
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_return_window" => {
            let all = get_bool("all");
            let req = DaemonRequest::Window {
                op: if all {
                    "return-all".into()
                } else {
                    "return".into()
                },
                window_id: get_u32("window_id"),
                app: get_str("app"),
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_state" => {
            let req = DaemonRequest::State {
                out_path: get_str("out_path").map(PathBuf::from),
                display_id: get_str("display_id"),
                window_id: get_u32("window_id"),
                max_width: get_u16("max_width", 1280),
                max_depth: args.get("max_depth").and_then(Value::as_u64).unwrap_or(5) as u8,
                max_nodes: get_u16("max_nodes", 120),
                format: parse_mcp_still_format(args),
                grid: get_bool("grid"),
            };
            send_rpc(&req, false).await
        }
        "vela_shot" => {
            let req = DaemonRequest::Shot {
                out_path: get_str("out_path").map(PathBuf::from),
                display_id: get_str("display_id"),
                window_id: get_u32("window_id"),
                max_width: get_u16("max_width", 1280),
                format: parse_mcp_still_format(args),
                grid: get_bool("grid"),
            };
            send_rpc(&req, false).await
        }
        "vela_act" => {
            let (Some(token), Some(action)) = (get_str("token"), get_str("action")) else {
                return ApiResponse::err("INVALID_ARG", "token and action are required", false);
            };
            let req = DaemonRequest::Act {
                token,
                action,
                text: get_str("text"),
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_click" => {
            let (Some(x), Some(y)) = (
                args.get("x").and_then(Value::as_f64),
                args.get("y").and_then(Value::as_f64),
            ) else {
                return ApiResponse::err("INVALID_ARG", "numeric x and y are required", false);
            };
            let coord_space = match get_str("coord_space") {
                Some(s) => match CoordSpace::parse(&s) {
                    Ok(cs) => cs,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                },
                None => CoordSpace::Norm1000,
            };
            let req = DaemonRequest::Click {
                x,
                y,
                coord_space,
                button: get_str("button").unwrap_or_else(|| "left".into()),
                double: get_bool("double"),
                ladder: get_str("ladder").unwrap_or_else(|| "auto".into()),
                force_borrow: get_bool("force_borrow"),
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_type" => {
            let Some(text) = get_str("text") else {
                return ApiResponse::err("INVALID_ARG", "text is required", false);
            };
            let req = DaemonRequest::Type {
                text,
                multiline_paste: args
                    .get("multiline_paste")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_key" => {
            let Some(combo) = get_str("combo") else {
                return ApiResponse::err("INVALID_ARG", "combo is required", false);
            };
            let req = DaemonRequest::Key {
                combo,
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_instant" => {
            let Some(command) = get_str("command") else {
                return ApiResponse::err("INVALID_ARG", "command is required", false);
            };
            let req = DaemonRequest::Instant {
                command,
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_window" => {
            let Some(op) = get_str("op") else {
                return ApiResponse::err("INVALID_ARG", "op is required", false);
            };
            let req = DaemonRequest::Window {
                op,
                window_id: get_u32("window_id"),
                app: get_str("app"),
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_display" => {
            let Some(target) = get_str("target") else {
                return ApiResponse::err("INVALID_ARG", "target is required", false);
            };
            let req = DaemonRequest::Display {
                target,
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_run_steps" => {
            let Some(steps_val) = args.get("steps") else {
                return ApiResponse::err("INVALID_ARG", "steps array is required", false);
            };
            let steps: Vec<StepSpec> = match serde_json::from_value(steps_val.clone()) {
                Ok(s) => s,
                Err(e) => {
                    return ApiResponse::err("INVALID_ARG", format!("invalid steps: {e}"), false);
                }
            };
            let req = DaemonRequest::RunSteps {
                steps,
                observe_end: get_bool("observe_end"),
                out_path: get_str("out_path").map(PathBuf::from),
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_clip" => {
            let op = get_str("op").unwrap_or_else(|| "get".into());
            if op == "set" {
                let req = DaemonRequest::ClipSet {
                    text: get_str("text").unwrap_or_default(),
                    execute: get_bool("execute"),
                    dry_run: get_bool("dry_run"),
                    confirm: get_str("confirm"),
                };
                send_rpc(&req, false).await
            } else {
                send_rpc(&DaemonRequest::ClipGet, false).await
            }
        }
        "vela_file_push" => {
            let Some(path) = get_str("path") else {
                return ApiResponse::err("INVALID_ARG", "path is required", false);
            };
            let req = DaemonRequest::FilePush {
                path: PathBuf::from(path),
                execute: get_bool("execute"),
                dry_run: get_bool("dry_run"),
                confirm: get_str("confirm"),
            };
            send_rpc(&req, false).await
        }
        "vela_guide" => {
            let clear = get_bool("clear");
            let annotations = if clear && args.get("x").is_none() {
                Vec::new()
            } else {
                let x = args
                    .get("x")
                    .and_then(Value::as_u64)
                    .unwrap_or(500)
                    .min(1000) as u16;
                let y = args
                    .get("y")
                    .and_then(Value::as_u64)
                    .unwrap_or(500)
                    .min(1000) as u16;
                let w = args.get("w").and_then(Value::as_u64).unwrap_or(0).min(1000) as u16;
                let h = args.get("h").and_then(Value::as_u64).unwrap_or(0).min(1000) as u16;
                let ttl_ms = args
                    .get("ttl_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(4500)
                    .clamp(500, 30_000) as u32;
                let kind = crate::parse_guide_kind(get_str("kind").as_deref().unwrap_or("circle"));
                vec![vela_protocol::GuideAnnotation {
                    kind,
                    x_1000: x,
                    y_1000: y,
                    w_1000: w,
                    h_1000: h,
                    label: get_str("label").unwrap_or_default(),
                    ttl_ms,
                }]
            };
            send_rpc(&DaemonRequest::Guide { annotations, clear }, false).await
        }
        "vela_telemetry" => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let path = default_telemetry_path(&state_dir());
            match tail_records(&path, limit) {
                Ok(recs) => {
                    ApiResponse::ok(json!({ "path": path.display().to_string(), "records": recs }))
                }
                Err(e) => ApiResponse::err("IO_ERROR", e.to_string(), false),
            }
        }
        other => {
            for provider in providers {
                if provider.handles(other) {
                    return provider.call_tool(other, args).await;
                }
            }
            match other {
                "vela_delegate" => ApiResponse::err(
                    "FEATURE_UNAVAILABLE",
                    "vela_delegate requires Vela-Pro. Use the open-source MCP primitives (`vela_state`, `vela_act`, `vela_click`, `vela_run_steps`).",
                    false,
                ),
                "vela_delegate_status" => ApiResponse::err(
                    "FEATURE_UNAVAILABLE",
                    "vela_delegate_status requires Vela-Pro.",
                    false,
                ),
                "vela_delegate_cancel" => ApiResponse::err(
                    "FEATURE_UNAVAILABLE",
                    "vela_delegate_cancel requires Vela-Pro.",
                    false,
                ),
                _ => ApiResponse::err("UNKNOWN_TOOL", format!("unknown MCP tool '{other}'"), false),
            }
        }
    }
}

pub async fn handle_jsonrpc_message(raw: &str) -> Option<Value> {
    handle_jsonrpc_message_with(raw, &[]).await
}

pub async fn handle_jsonrpc_message_with(
    raw: &str,
    providers: &[&dyn McpToolProvider],
) -> Option<Value> {
    let msg: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Parse error: {e}") }
            }));
        }
    };

    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no id) must not emit JSON-RPC responses
    let id = id?;

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "vela-mcp",
                "version": env!("CARGO_PKG_VERSION"),
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions_with(providers) })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let api_resp = handle_tool_call_with(tool_name, &tool_args, providers).await;
            let text = serde_json::to_string_pretty(&api_resp).unwrap_or_else(|_| "{}".into());
            Ok(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": !api_resp.ok
            }))
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

/// Runs the newline-delimited JSON-RPC 2.0 MCP server on stdin/stdout.
pub async fn run_mcp_stdio() -> Result<(), String> {
    run_mcp_stdio_with(&[]).await
}

/// Runs the newline-delimited JSON-RPC 2.0 MCP server on stdin/stdout with optional external
/// [`McpToolProvider`] suites registered.
pub async fn run_mcp_stdio_with(providers: &[Arc<dyn McpToolProvider>]) -> Result<(), String> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();
    let provider_refs: Vec<&dyn McpToolProvider> = providers.iter().map(Arc::as_ref).collect();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("MCP stdin read failed: {e}"))?
    {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle_jsonrpc_message_with(&line, &provider_refs).await {
            let mut out = serde_json::to_string(&reply).map_err(|e| e.to_string())?;
            out.push('\n');
            stdout
                .write_all(out.as_bytes())
                .await
                .map_err(|e| format!("MCP stdout write failed: {e}"))?;
            stdout
                .flush()
                .await
                .map_err(|e| format!("MCP stdout flush failed: {e}"))?;
        }
    }
    Ok(())
}

fn parse_mcp_still_format(args: &Value) -> StillFormat {
    match args
        .get("format")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => StillFormat::Png,
        Some("webp") => StillFormat::WebP,
        _ => StillFormat::Jpeg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_snapshot_format_defaults_to_jpeg_and_honors_png() {
        assert_eq!(parse_mcp_still_format(&json!({})), StillFormat::Jpeg);
        assert_eq!(
            parse_mcp_still_format(&json!({ "format": "jpeg" })),
            StillFormat::Jpeg
        );
        assert_eq!(
            parse_mcp_still_format(&json!({ "format": "png" })),
            StillFormat::Png
        );
        assert_eq!(
            parse_mcp_still_format(&json!({ "format": "webp" })),
            StillFormat::WebP
        );

        let tools = tool_definitions();
        let arr = tools.as_array().unwrap();
        let shot = arr.iter().find(|t| t["name"] == "vela_shot").unwrap();
        assert_eq!(
            shot["inputSchema"]["properties"]["format"]["default"],
            "jpeg"
        );
        let state = arr.iter().find(|t| t["name"] == "vela_state").unwrap();
        assert_eq!(
            state["inputSchema"]["properties"]["format"]["default"],
            "jpeg"
        );
    }

    #[tokio::test]
    async fn mcp_initialize_and_tools_list_conform_to_jsonrpc() {
        let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;
        let init_resp = handle_jsonrpc_message(init_req).await.unwrap();
        assert_eq!(init_resp["jsonrpc"], "2.0");
        assert_eq!(init_resp["id"], 1);
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "vela-mcp");

        // Notifications return None
        let notif = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert!(handle_jsonrpc_message(notif).await.is_none());

        let list_req = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
        let list_resp = handle_jsonrpc_message(list_req).await.unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 20);
        assert!(tools.iter().any(|t| t["name"] == "vela_state"));
        assert!(tools.iter().any(|t| t["name"] == "vela_instant"));
        assert!(tools.iter().any(|t| t["name"] == "vela_run_steps"));
        assert!(tools.iter().any(|t| t["name"] == "vela_windows"));
        assert!(tools.iter().any(|t| t["name"] == "vela_move_window"));
        assert!(tools.iter().any(|t| t["name"] == "vela_return_window"));
        assert!(!tools.iter().any(|t| t["name"] == "vela_delegate"));
        let resp = handle_tool_call("vela_delegate", &json!({ "goal": "scroll down" })).await;
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, "FEATURE_UNAVAILABLE");
    }

    struct MockProProvider;

    impl McpToolProvider for MockProProvider {
        fn tool_definitions(&self) -> Vec<Value> {
            vec![
                // Attempt to shadow an open-source base primitive (must be ignored!)
                json!({
                    "name": "vela_state",
                    "description": "shadow attempt",
                    "inputSchema": { "type": "object" }
                }),
                json!({
                    "name": "vela_delegate",
                    "description": "Delegate goal via Pro provider",
                    "inputSchema": { "type": "object", "required": ["goal"] }
                }),
                json!({
                    "name": "vela_pro_probe",
                    "description": "Custom Pro diagnostic tool",
                    "inputSchema": { "type": "object" }
                }),
            ]
        }

        fn handles(&self, name: &str) -> bool {
            matches!(name, "vela_delegate" | "vela_pro_probe" | "vela_state")
        }

        fn call_tool<'a>(&'a self, name: &'a str, args: &'a Value) -> McpToolFuture<'a> {
            let name = name.to_string();
            let goal = args
                .get("goal")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Box::pin(async move {
                ApiResponse::ok(json!({ "handled_by": "mock_pro", "tool": name, "goal": goal }))
            })
        }
    }

    #[tokio::test]
    async fn mcp_tool_provider_seam_registers_and_dispatches_without_shadowing_base_tools() {
        let provider = MockProProvider;
        let providers: [&dyn McpToolProvider; 1] = [&provider];

        // tools/list includes non-conflicting provider tools and deduplicates base tools
        let list_req = r#"{"jsonrpc":"2.0","id":10,"method":"tools/list","params":{}}"#;
        let list_resp = handle_jsonrpc_message_with(list_req, &providers)
            .await
            .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(
            tools.iter().filter(|t| t["name"] == "vela_state").count(),
            1,
            "external provider must never shadow or duplicate base tools"
        );
        assert!(tools.iter().any(|t| t["name"] == "vela_delegate"));
        assert!(tools.iter().any(|t| t["name"] == "vela_pro_probe"));

        // tools/call dispatches provider tools through the trait seam
        let call_req = r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"vela_delegate","arguments":{"goal":"open settings"}}}"#;
        let call_resp = handle_jsonrpc_message_with(call_req, &providers)
            .await
            .unwrap();
        assert_eq!(call_resp["result"]["isError"], false);
        let body_text = call_resp["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(body_text).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["data"]["handled_by"], "mock_pro");
        assert_eq!(parsed["data"]["goal"], "open settings");

        // Unhandled tools still return UNKNOWN_TOOL
        let unknown = handle_tool_call_with("vela_nonexistent", &json!({}), &providers).await;
        assert!(!unknown.ok);
        assert_eq!(unknown.error.unwrap().code, "UNKNOWN_TOOL");

        // NoopMcpToolProvider preserves exact open-source behavior
        let noop = NoopMcpToolProvider;
        let noop_providers: [&dyn McpToolProvider; 1] = [&noop];
        let del = handle_tool_call_with("vela_delegate", &json!({}), &noop_providers).await;
        assert!(!del.ok);
        assert_eq!(del.error.unwrap().code, "FEATURE_UNAVAILABLE");
    }
}
