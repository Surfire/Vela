//! Zero-bloat structured CLI parser and dispatcher for `vela`.
//!
//! Every subcommand emits structured JSON on stdout (`{ "ok": true|false, "data": ..., "error": ..., "clocks": ... }`)
//! so AI agents and shell pipelines can parse results deterministically.

use std::fs;
use std::io::Read;
use std::path::PathBuf;

use serde_json::json;
use vela_domain::PairingPayload;
use vela_protocol::{DEFAULT_PORT, StillFormat};

use crate::core::ApiResponse;
use crate::core::coords::CoordSpace;
use crate::core::telemetry::{default_telemetry_path, tail_records};
use crate::daemon::session::{ConnectParams, StepSpec};
use crate::daemon::{DaemonRequest, run_daemon_server, send_rpc};
use crate::mcp::run_mcp_stdio;
use crate::plugin::{PluginInstallOptions, PluginTarget, run_plugin_install};
use crate::readiness::{ReadinessOptions, format_human_summary, run_readiness_check};
use crate::store::{
    SavedCliHost, cli_client_id, ensure_cli_identity, identity_dir, import_desktop_hosts,
    load_hosts, remove_host, resolve_host, split_host_port, state_dir, upsert_host,
};

pub const HELP_TEXT: &str = r#"vela — Zero-Trust Remote Computer Use CLI, Local Daemon & MCP Server (v0.8.0 track)

USAGE:
  vela <command> [args] [options]

TRUST & HOSTS:
  vela readiness [--json] [--mira-url <url>] Read-only <300ms local readiness check (permissions, displays, VDD, Mira)
  vela identity                              Show CLI's independent Ed25519 fingerprint & peer_id
  vela hosts list                            List saved remote Vela hosts
  vela hosts import-desktop                  Import host addresses/fingerprints read-only from Desktop Viewer
  vela hosts remove <host>                   Remove a saved host entry
  vela pair <pairing-json | host:port> [--token <tok>] [--fp <hex>] [--p2p <id>] [--name <alias>] [--display virtual|primary] [--live]

SESSION (persistent local Unix Socket / Named Pipe daemon):
  vela connect <host> [--token <tok>] [--display virtual|primary|physical:id] [--size 1440x900] [--live] [--idle-timeout 600]
  vela status                                Show live session status, mode (dry-run/live), display & active app
  vela disconnect                            Disconnect remote session and stop local daemon

OBSERVE (zero video decoding):
  vela displays                              List selectable host displays
  vela windows [--app <name>]               List windows with spatial display placement
  vela shot [--out path.jpg] [--display id] [--window wid] [--width 1280] [--format jpeg|png|webp] [--grid]
  vela tree [--display id] [--window wid] [--depth 5] [--nodes 120]
  vela state [--out path.jpg] [--display id] [--window wid] [--width 1280] [--depth 5] [--nodes 120] [--format jpeg|png|webp] [--grid]
  vela ax <x> <y> [--coord-space norm1000|norm01|px]

ACT (default dry-run; pass --execute or connect --live; high-risk always gates with CONFIRMATION_REQUIRED):
  vela act <element_token> <press|set_value|focus|show_menu> [--text ...] [--execute] [--dry-run] [--confirm <tok>]
  vela click <x> <y> [--coord-space norm1000|norm01|px] [--button left|right|middle] [--double] [--ladder auto|semantic|virtual|primary] [--force-borrow] [--execute] [--dry-run] [--confirm <tok>]
  vela drag <x1> <y1> <x2> <y2> [--coord-space ...] [--button left|right|middle] [--steps 8] [--execute] [--dry-run] [--confirm <tok>]
  vela scroll <x> <y> <dx> <dy> [--coord-space ...] [--execute] [--dry-run] [--confirm <tok>]
  vela type <text> [--no-multiline-paste] [--execute] [--dry-run] [--confirm <tok>]
  vela key <combo> [--execute] [--dry-run] [--confirm <tok>]
  vela instant <scroll-down|tab-next|zoom-in|copy|paste|undo|...> [--execute] [--dry-run] [--confirm <tok>]
  vela window <pull|focus|return|return-all|move> ... [--execute] [--dry-run] [--confirm <tok>]
    e.g. vela window move [--id <u32> | --app <name>] --display <virtual|primary|physical:ID> [--fit]
         vela window return [--id <u32> | --app <name> | --all]
  vela display <virtual|primary|physical:id> [--execute] [--dry-run] [--confirm <tok>]
  vela run-steps <steps.json | --stdin> [--observe-end] [--out path.png] [--execute] [--dry-run] [--confirm <tok>]

BYPASS, GUIDE, BRAIN & MCP:
  vela guide <circle|highlight|arrow|label> <x> <y> [--w 0] [--h 0] [--label "..."] [--ttl 4500] | vela guide clear
  vela plugin install [--antigravity] [--codex] [--claude] [--cursor] [--all] [--dry-run] [--uninstall] [--home <dir>]
  vela agent | do "<goal>" [--provider mira|gemini] [--model ...] [--mira-url http://127.0.0.1:8003/v1] [--max-steps 6] [--live] [--guide] [--confirm <tok>]
  vela talk (--text "<utterance>" | --audio <wav> | --probe-live) [--provider mira|gemini] [--model ...] [--live] [--guide] [--confirm <tok>]
  vela live [--provider gemini|mira] [--tts-model moss-tts-nano|qwen3-tts] [--display id] [--prompt "<text>"] [--fps 1.0] [--width 1024] [--voice Aoede] [--live] [--guide] [--stdio-bridge] [--max-secs 0]
  vela clip get | set <text> [--execute] [--dry-run] [--confirm <tok>]
  vela file push <local_path> [--execute] [--dry-run] [--confirm <tok>]
  vela telemetry tail [--n 20]               Show recent Six Clocks JSONL latency telemetry
  vela daemon [--socket <path>]              Run local IPC daemon in foreground
  vela mcp                                   Run JSON-RPC 2.0 MCP server over stdio
"#;

#[derive(Default)]
struct WriteFlags {
    execute: bool,
    dry_run: bool,
    confirm: Option<String>,
}

fn parse_duration_secs(raw: &str) -> Result<u64, String> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(m) = s.strip_suffix('m') {
        m.parse::<u64>()
            .map(|v| v * 60)
            .map_err(|_| format!("invalid duration '{raw}'"))
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.parse::<u64>()
            .map_err(|_| format!("invalid duration '{raw}'"))
    } else {
        s.parse::<u64>()
            .map_err(|_| format!("invalid duration '{raw}'"))
    }
}

fn parse_size(raw: &str) -> Result<(u16, u16), String> {
    let lower = raw.trim().to_ascii_lowercase();
    let (w, h) = lower
        .split_once('x')
        .ok_or_else(|| format!("invalid --size '{raw}' (expected WxH, e.g. 1440x900)"))?;
    let width = w
        .parse::<u16>()
        .map_err(|_| format!("invalid width in --size '{raw}'"))?;
    let height = h
        .parse::<u16>()
        .map_err(|_| format!("invalid height in --size '{raw}'"))?;
    Ok((width, height))
}

fn parse_still_format(raw: &str) -> Result<StillFormat, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "png" => Ok(StillFormat::Png),
        "webp" => Ok(StillFormat::WebP),
        "jpeg" | "jpg" => Ok(StillFormat::Jpeg),
        other => Err(format!(
            "unsupported image format '{other}' (expected png|webp|jpeg)"
        )),
    }
}

fn consume_write_flag(args: &[String], i: &mut usize, wf: &mut WriteFlags) -> Result<bool, String> {
    match args[*i].as_str() {
        "--execute" | "--exec" => {
            wf.execute = true;
            *i += 1;
            Ok(true)
        }
        "--dry-run" => {
            wf.dry_run = true;
            *i += 1;
            Ok(true)
        }
        "--confirm" => {
            *i += 1;
            let tok = args
                .get(*i)
                .ok_or_else(|| "--confirm requires a confirmation token".to_string())?;
            wf.confirm = Some(tok.clone());
            *i += 1;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub async fn run_cli(args: Vec<String>) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print!("{HELP_TEXT}");
        return 0;
    }
    if matches!(args[0].as_str(), "-V" | "--version" | "version") {
        println!(
            "{}",
            json!({
                "ok": true,
                "data": {
                    "name": "vela",
                    "package_version": env!("CARGO_PKG_VERSION"),
                    "protocol_track": "0.8.0",
                }
            })
        );
        return 0;
    }

    match args[0].as_str() {
        "daemon" => {
            if args.get(1).map(String::as_str) == Some("stop") {
                let resp = send_rpc(&DaemonRequest::Shutdown, false).await;
                if let Ok(s) = serde_json::to_string_pretty(&resp) {
                    println!("{s}");
                }
                return if resp.ok { 0 } else { 1 };
            }
            let mut sock = None;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--socket" && i + 1 < args.len() {
                    sock = Some(PathBuf::from(&args[i + 1]));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if let Err(e) = run_daemon_server(sock).await {
                eprintln!("{e}");
                return 1;
            }
            return 0;
        }
        "mcp" => {
            if let Err(e) = run_mcp_stdio().await {
                eprintln!("{e}");
                return 1;
            }
            return 0;
        }
        "readiness" => {
            let mut json_mode = false;
            let mut opts = ReadinessOptions::default();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    "--mira-url" if i + 1 < args.len() => {
                        opts.mira_url = args[i + 1].clone();
                        i += 2;
                    }
                    other => {
                        let err = ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}' for `vela readiness`"),
                            false,
                        );
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&err)
                                .unwrap_or_else(|_| "{\"ok\":false}".into())
                        );
                        return 1;
                    }
                }
            }
            let report = run_readiness_check(&opts).await;
            if json_mode {
                let resp = ApiResponse::ok(json!(report));
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{\"ok\":false}".into())
                );
            } else {
                print!("{}", format_human_summary(&report));
            }
            return 0;
        }
        "live" if args.iter().any(|a| a == "--stdio-bridge") => {
            println!(
                "{}",
                json!({
                    "type": "error",
                    "code": "FEATURE_UNAVAILABLE",
                    "message": "vela live requires Vela-Pro (autonomous vision/voice brain)."
                })
            );
            return 1;
        }
        _ => {}
    }

    let resp = dispatch_cli_command(&args).await;
    let exit_code = if resp.ok { 0 } else { 1 };
    println!(
        "{}",
        serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{\"ok\":false}".into())
    );
    exit_code
}

async fn dispatch_cli_command(args: &[String]) -> ApiResponse {
    match args[0].as_str() {
        "identity" => match ensure_cli_identity() {
            Ok(id) => {
                let fp = id.fingerprint_hex();
                ApiResponse::ok(json!({
                    "client_id": cli_client_id(),
                    "peer_id": format!("tls:{fp}"),
                    "fingerprint": fp,
                    "identity_dir": identity_dir().display().to_string(),
                }))
            }
            Err(e) => ApiResponse::err("IDENTITY_ERROR", e, false),
        },

        "hosts" => {
            let sub = args.get(1).map(String::as_str).unwrap_or("list");
            match sub {
                "list" | "ls" => match load_hosts() {
                    Ok(hosts) => ApiResponse::ok(json!({ "hosts": hosts })),
                    Err(e) => ApiResponse::err("STORE_ERROR", e, false),
                },
                "import-desktop" => match import_desktop_hosts() {
                    Ok(imported) => ApiResponse::ok(json!({
                        "imported_count": imported.len(),
                        "hosts": imported,
                        "note": "Imported host addresses/fingerprints only; CLI uses its own independent Ed25519 keypair. Run `vela pair <host> --token <token>` once to enroll."
                    })),
                    Err(e) => ApiResponse::err("IMPORT_FAILED", e, false),
                },
                "remove" | "rm" => {
                    let Some(target) = args.get(2) else {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            "usage: vela hosts remove <host>",
                            false,
                        );
                    };
                    match remove_host(target) {
                        Ok(removed) => {
                            ApiResponse::ok(json!({ "removed": removed, "query": target }))
                        }
                        Err(e) => ApiResponse::err("STORE_ERROR", e, false),
                    }
                }
                other => ApiResponse::err(
                    "INVALID_ARG",
                    format!(
                        "unknown hosts subcommand '{other}' (expected list|import-desktop|remove)"
                    ),
                    false,
                ),
            }
        }

        "pair" => {
            let Some(raw_target) = args.get(1) else {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela pair <pairing-json | host:port> [--token <tok>] [--fp <hex>] [--p2p <id>] [--name <alias>] [--display virtual|primary] [--live]",
                    false,
                );
            };
            let mut token: Option<String> = None;
            let mut fp_override: Option<String> = None;
            let mut p2p_override: Option<String> = None;
            let mut name_override: Option<String> = None;
            let mut display: Option<String> = None;
            let mut live = false;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--token" if i + 1 < args.len() => {
                        token = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--fp" if i + 1 < args.len() => {
                        fp_override = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--p2p" if i + 1 < args.len() => {
                        p2p_override = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--name" if i + 1 < args.len() => {
                        name_override = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--display" if i + 1 < args.len() => {
                        display = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--live" => {
                        live = true;
                        i += 1;
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}'"),
                            false,
                        );
                    }
                }
            }

            let mut host = if raw_target.trim_start().starts_with('{') {
                match PairingPayload::from_json(raw_target) {
                    Ok(payload) => {
                        if token.is_none() {
                            token = payload.pairing_token.clone();
                        }
                        SavedCliHost::from_pairing_payload(&payload)
                    }
                    Err(e) => {
                        return ApiResponse::err("INVALID_PAIRING_JSON", e.to_string(), false);
                    }
                }
            } else {
                let (addr, port) = split_host_port(raw_target, DEFAULT_PORT);
                SavedCliHost {
                    id: name_override
                        .clone()
                        .unwrap_or_else(|| addr.replace(['.', ':'], "-")),
                    name: name_override.clone().unwrap_or_else(|| addr.clone()),
                    host_os: "unknown".into(),
                    addresses: vec![addr],
                    port,
                    fingerprint: String::new(),
                    p2p_endpoint_id: String::new(),
                    last_connected_unix: 0,
                }
            };

            if let Some(fp) = fp_override {
                host.fingerprint = fp.trim().to_ascii_lowercase();
            }
            if let Some(p2p) = p2p_override {
                host.p2p_endpoint_id = p2p.trim().to_string();
            }
            if let Some(name) = name_override {
                host.name = name;
            }
            if let Err(e) = upsert_host(host.clone()) {
                return ApiResponse::err("STORE_ERROR", e, false);
            }

            send_rpc(
                &DaemonRequest::Connect(ConnectParams {
                    host,
                    pairing_token: token,
                    display,
                    width: 1440,
                    height: 900,
                    live,
                    idle_timeout_secs: 600,
                }),
                true,
            )
            .await
        }

        "connect" => {
            let Some(host_query) = args.get(1) else {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela connect <host> [options]",
                    false,
                );
            };
            let host = match resolve_host(host_query) {
                Ok(h) => h,
                Err(e) => return ApiResponse::err("HOST_NOT_FOUND", e, false),
            };
            let mut token = None;
            let mut display = None;
            let mut width = 1440u16;
            let mut height = 900u16;
            let mut live = false;
            let mut idle_timeout_secs = 600u64;

            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--token" if i + 1 < args.len() => {
                        token = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--display" if i + 1 < args.len() => {
                        display = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--size" if i + 1 < args.len() => match parse_size(&args[i + 1]) {
                        Ok((w, h)) => {
                            width = w;
                            height = h;
                            i += 2;
                        }
                        Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    },
                    "--live" => {
                        live = true;
                        i += 1;
                    }
                    "--idle-timeout" if i + 1 < args.len() => {
                        match parse_duration_secs(&args[i + 1]) {
                            Ok(s) => {
                                idle_timeout_secs = s;
                                i += 2;
                            }
                            Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                        }
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}'"),
                            false,
                        );
                    }
                }
            }

            send_rpc(
                &DaemonRequest::Connect(ConnectParams {
                    host,
                    pairing_token: token,
                    display,
                    width,
                    height,
                    live,
                    idle_timeout_secs,
                }),
                true,
            )
            .await
        }

        "status" => send_rpc(&DaemonRequest::Status, false).await,
        "disconnect" => send_rpc(&DaemonRequest::Disconnect, false).await,
        "displays" => send_rpc(&DaemonRequest::Displays, false).await,
        "windows" => {
            let mut app_filter = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--app" if i + 1 < args.len() => {
                        app_filter = Some(args[i + 1].clone());
                        i += 2;
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}' for `vela windows`"),
                            false,
                        );
                    }
                }
            }
            send_rpc(&DaemonRequest::WindowLocations { app_filter }, false).await
        }

        "shot" => match parse_shot_request(args) {
            Ok(req) => send_rpc(&req, false).await,
            Err(resp) => *resp,
        },

        "tree" => {
            let mut display_id = None;
            let mut window_id = None;
            let mut max_depth = 5u8;
            let mut max_nodes = 120u16;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--display" if i + 1 < args.len() => {
                        display_id = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--window" if i + 1 < args.len() => match args[i + 1].parse::<u32>() {
                        Ok(w) => {
                            window_id = Some(w);
                            i += 2;
                        }
                        Err(_) => {
                            return ApiResponse::err("INVALID_ARG", "invalid --window id", false);
                        }
                    },
                    "--depth" if i + 1 < args.len() => match args[i + 1].parse::<u8>() {
                        Ok(d) => {
                            max_depth = d;
                            i += 2;
                        }
                        Err(_) => return ApiResponse::err("INVALID_ARG", "invalid --depth", false),
                    },
                    "--nodes" if i + 1 < args.len() => match args[i + 1].parse::<u16>() {
                        Ok(n) => {
                            max_nodes = n;
                            i += 2;
                        }
                        Err(_) => return ApiResponse::err("INVALID_ARG", "invalid --nodes", false),
                    },
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}'"),
                            false,
                        );
                    }
                }
            }
            send_rpc(
                &DaemonRequest::Tree {
                    display_id,
                    window_id,
                    max_depth,
                    max_nodes,
                },
                false,
            )
            .await
        }

        "state" => match parse_state_request(args) {
            Ok(req) => send_rpc(&req, false).await,
            Err(resp) => *resp,
        },

        "ax" => {
            if args.len() < 3 {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela ax <x> <y> [--coord-space norm1000|norm01|px]",
                    false,
                );
            }
            let (Ok(x), Ok(y)) = (args[1].parse::<f64>(), args[2].parse::<f64>()) else {
                return ApiResponse::err("INVALID_COORDS", "x and y must be numeric", false);
            };
            let mut coord_space = CoordSpace::Norm1000;
            let mut i = 3;
            while i < args.len() {
                if args[i] == "--coord-space" && i + 1 < args.len() {
                    match CoordSpace::parse(&args[i + 1]) {
                        Ok(cs) => {
                            coord_space = cs;
                            i += 2;
                        }
                        Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    }
                } else {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        format!("unknown option '{}'", args[i]),
                        false,
                    );
                }
            }
            send_rpc(&DaemonRequest::AxInspect { x, y, coord_space }, false).await
        }

        "act" => {
            if args.len() < 3 {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela act <element_token> <action> [--text ...] [--execute] [--dry-run] [--confirm <tok>]",
                    false,
                );
            }
            let token = args[1].clone();
            let action = args[2].clone();
            let mut text = None;
            let mut wf = WriteFlags::default();
            let mut i = 3;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {}
                }
                if args[i] == "--text" && i + 1 < args.len() {
                    text = Some(args[i + 1].clone());
                    i += 2;
                } else {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        format!("unknown option '{}'", args[i]),
                        false,
                    );
                }
            }
            send_rpc(
                &DaemonRequest::Act {
                    token,
                    action,
                    text,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "click" => {
            if args.len() < 3 {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela click <x> <y> [--coord-space norm1000|norm01|px] [--button left|right|middle] [--double] [--ladder auto|semantic|virtual|primary] [--force-borrow] [--execute] [--dry-run] [--confirm <tok>]",
                    false,
                );
            }
            let (Ok(x), Ok(y)) = (args[1].parse::<f64>(), args[2].parse::<f64>()) else {
                return ApiResponse::err("INVALID_COORDS", "x and y must be numeric", false);
            };
            let mut coord_space = CoordSpace::Norm1000;
            let mut button = "left".to_string();
            let mut double = false;
            let mut ladder = "auto".to_string();
            let mut force_borrow = false;
            let mut wf = WriteFlags::default();
            let mut i = 3;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {}
                }
                match args[i].as_str() {
                    "--coord-space" if i + 1 < args.len() => {
                        match CoordSpace::parse(&args[i + 1]) {
                            Ok(cs) => {
                                coord_space = cs;
                                i += 2;
                            }
                            Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                        }
                    }
                    "--button" if i + 1 < args.len() => {
                        button = args[i + 1].clone();
                        i += 2;
                    }
                    "--double" => {
                        double = true;
                        i += 1;
                    }
                    "--ladder" if i + 1 < args.len() => {
                        ladder = args[i + 1].clone();
                        i += 2;
                    }
                    "--semantic" => {
                        ladder = "semantic".into();
                        i += 1;
                    }
                    "--force-borrow" => {
                        force_borrow = true;
                        i += 1;
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}'"),
                            false,
                        );
                    }
                }
            }
            send_rpc(
                &DaemonRequest::Click {
                    x,
                    y,
                    coord_space,
                    button,
                    double,
                    ladder,
                    force_borrow,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "drag" => {
            if args.len() < 5 {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela drag <x1> <y1> <x2> <y2> [options]",
                    false,
                );
            }
            let (Ok(x1), Ok(y1), Ok(x2), Ok(y2)) = (
                args[1].parse::<f64>(),
                args[2].parse::<f64>(),
                args[3].parse::<f64>(),
                args[4].parse::<f64>(),
            ) else {
                return ApiResponse::err(
                    "INVALID_COORDS",
                    "drag coordinates must be numeric",
                    false,
                );
            };
            let mut coord_space = CoordSpace::Norm1000;
            let mut button = "left".to_string();
            let mut steps = 8u8;
            let mut wf = WriteFlags::default();
            let mut i = 5;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {}
                }
                match args[i].as_str() {
                    "--coord-space" if i + 1 < args.len() => {
                        match CoordSpace::parse(&args[i + 1]) {
                            Ok(cs) => {
                                coord_space = cs;
                                i += 2;
                            }
                            Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                        }
                    }
                    "--button" if i + 1 < args.len() => {
                        button = args[i + 1].clone();
                        i += 2;
                    }
                    "--steps" if i + 1 < args.len() => {
                        steps = args[i + 1].parse().unwrap_or(8);
                        i += 2;
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}'"),
                            false,
                        );
                    }
                }
            }
            send_rpc(
                &DaemonRequest::Drag {
                    x1,
                    y1,
                    x2,
                    y2,
                    coord_space,
                    button,
                    steps,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "scroll" => {
            if args.len() < 5 {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela scroll <x> <y> <dx> <dy> [--coord-space ...]",
                    false,
                );
            }
            let (Ok(x), Ok(y), Ok(dx), Ok(dy)) = (
                args[1].parse::<f64>(),
                args[2].parse::<f64>(),
                args[3].parse::<f32>(),
                args[4].parse::<f32>(),
            ) else {
                return ApiResponse::err(
                    "INVALID_COORDS",
                    "scroll arguments must be numeric",
                    false,
                );
            };
            let mut coord_space = CoordSpace::Norm1000;
            let mut wf = WriteFlags::default();
            let mut i = 5;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {}
                }
                if args[i] == "--coord-space" && i + 1 < args.len() {
                    match CoordSpace::parse(&args[i + 1]) {
                        Ok(cs) => {
                            coord_space = cs;
                            i += 2;
                        }
                        Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    }
                } else {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        format!("unknown option '{}'", args[i]),
                        false,
                    );
                }
            }
            send_rpc(
                &DaemonRequest::Scroll {
                    x,
                    y,
                    dx,
                    dy,
                    coord_space,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "type" => {
            let Some(text) = args.get(1).cloned() else {
                return ApiResponse::err("INVALID_ARG", "usage: vela type <text> [options]", false);
            };
            let mut multiline_paste = true;
            let mut wf = WriteFlags::default();
            let mut i = 2;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {}
                }
                if args[i] == "--no-multiline-paste" {
                    multiline_paste = false;
                    i += 1;
                } else {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        format!("unknown option '{}'", args[i]),
                        false,
                    );
                }
            }
            send_rpc(
                &DaemonRequest::Type {
                    text,
                    multiline_paste,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "key" => {
            let Some(combo) = args.get(1).cloned() else {
                return ApiResponse::err("INVALID_ARG", "usage: vela key <combo> [options]", false);
            };
            let mut wf = WriteFlags::default();
            let mut i = 2;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{}'", args[i]),
                            false,
                        );
                    }
                }
            }
            send_rpc(
                &DaemonRequest::Key {
                    combo,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "instant" => {
            let Some(command) = args.get(1).cloned() else {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela instant <command> [options]",
                    false,
                );
            };
            let mut wf = WriteFlags::default();
            let mut i = 2;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{}'", args[i]),
                            false,
                        );
                    }
                }
            }
            send_rpc(
                &DaemonRequest::Instant {
                    command,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "window" => {
            let Some(op) = args.get(1).cloned() else {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela window <pull|focus|return|return-all|move> [<window_id>]",
                    false,
                );
            };
            let norm_op = op.trim().to_ascii_lowercase();
            let mut window_id = None;
            let mut app = None;
            let mut target_display: Option<String> = None;
            let mut fit = true;
            let mut all = false;
            let mut wf = WriteFlags::default();
            let mut i = 2;
            if let Some(arg) = args.get(i)
                && !arg.starts_with("--")
                && let Ok(wid) = arg.parse::<u32>()
            {
                window_id = Some(wid);
                i += 1;
            }
            while i < args.len() {
                match args[i].as_str() {
                    "--id" if i + 1 < args.len() => {
                        let Ok(wid) = args[i + 1].parse::<u32>() else {
                            return ApiResponse::err(
                                "INVALID_ARG",
                                format!("invalid --id '{}'", args[i + 1]),
                                false,
                            );
                        };
                        window_id = Some(wid);
                        i += 2;
                    }
                    "--app" if i + 1 < args.len() => {
                        app = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--display" if i + 1 < args.len() => {
                        target_display = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--fit" => {
                        fit = true;
                        i += 1;
                    }
                    "--no-fit" => {
                        fit = false;
                        i += 1;
                    }
                    "--all" => {
                        all = true;
                        i += 1;
                    }
                    _ => match consume_write_flag(args, &mut i, &mut wf) {
                        Ok(true) => continue,
                        Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                        Ok(false) => {
                            return ApiResponse::err(
                                "INVALID_ARG",
                                format!("unknown option '{}'", args[i]),
                                false,
                            );
                        }
                    },
                }
            }
            if norm_op == "move" {
                let Some(display) = target_display else {
                    return ApiResponse::err(
                        "INVALID_ARG",
                        "usage: vela window move [--id <u32> | --app <name>] --display <virtual|primary|physical:ID> [--fit]",
                        false,
                    );
                };
                send_rpc(
                    &DaemonRequest::MoveWindow {
                        window_id,
                        app,
                        target_display: display,
                        fit,
                        execute: wf.execute,
                        dry_run: wf.dry_run,
                        confirm: wf.confirm,
                    },
                    false,
                )
                .await
            } else {
                let final_op = if norm_op == "return" && all {
                    "return-all".to_string()
                } else {
                    op
                };
                send_rpc(
                    &DaemonRequest::Window {
                        op: final_op,
                        window_id,
                        app,
                        execute: wf.execute,
                        dry_run: wf.dry_run,
                        confirm: wf.confirm,
                    },
                    false,
                )
                .await
            }
        }

        "display" => {
            let Some(target) = args.get(1).cloned() else {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela display <virtual|primary|physical:id>",
                    false,
                );
            };
            let mut wf = WriteFlags::default();
            let mut i = 2;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{}'", args[i]),
                            false,
                        );
                    }
                }
            }
            send_rpc(
                &DaemonRequest::Display {
                    target,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "run-steps" => {
            let mut raw_json: Option<String> = None;
            let mut observe_end = false;
            let mut out_path = None;
            let mut wf = WriteFlags::default();
            let mut i = 1;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {}
                }
                match args[i].as_str() {
                    "--stdin" => {
                        let mut buf = String::new();
                        if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
                            return ApiResponse::err("IO_ERROR", e.to_string(), false);
                        }
                        raw_json = Some(buf);
                        i += 1;
                    }
                    "--observe-end" => {
                        observe_end = true;
                        i += 1;
                    }
                    "--out" | "-o" if i + 1 < args.len() => {
                        out_path = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    other if !other.starts_with("--") && raw_json.is_none() => {
                        if other.trim_start().starts_with('[') {
                            raw_json = Some(other.to_string());
                        } else {
                            match fs::read_to_string(other) {
                                Ok(content) => raw_json = Some(content),
                                Err(e) => {
                                    return ApiResponse::err(
                                        "IO_ERROR",
                                        format!("failed reading steps file '{other}': {e}"),
                                        false,
                                    );
                                }
                            }
                        }
                        i += 1;
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}'"),
                            false,
                        );
                    }
                }
            }
            let Some(json_str) = raw_json else {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela run-steps <steps.json | '[...]' | --stdin> [--observe-end]",
                    false,
                );
            };
            let steps: Vec<StepSpec> = match serde_json::from_str(&json_str) {
                Ok(s) => s,
                Err(e) => {
                    return ApiResponse::err(
                        "INVALID_JSON",
                        format!("parse steps JSON failed: {e}"),
                        false,
                    );
                }
            };
            send_rpc(
                &DaemonRequest::RunSteps {
                    steps,
                    observe_end,
                    out_path,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "clip" => {
            let sub = args.get(1).map(String::as_str).unwrap_or("get");
            match sub {
                "get" => send_rpc(&DaemonRequest::ClipGet, false).await,
                "set" => {
                    let Some(text) = args.get(2).cloned() else {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            "usage: vela clip set <text>",
                            false,
                        );
                    };
                    let mut wf = WriteFlags::default();
                    let mut i = 3;
                    while i < args.len() {
                        match consume_write_flag(args, &mut i, &mut wf) {
                            Ok(true) => continue,
                            Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                            Ok(false) => {
                                return ApiResponse::err(
                                    "INVALID_ARG",
                                    format!("unknown option '{}'", args[i]),
                                    false,
                                );
                            }
                        }
                    }
                    send_rpc(
                        &DaemonRequest::ClipSet {
                            text,
                            execute: wf.execute,
                            dry_run: wf.dry_run,
                            confirm: wf.confirm,
                        },
                        false,
                    )
                    .await
                }
                other => ApiResponse::err(
                    "INVALID_ARG",
                    format!("unknown clip subcommand '{other}' (expected get|set)"),
                    false,
                ),
            }
        }

        "file" => {
            let sub = args.get(1).map(String::as_str).unwrap_or("");
            if sub != "push" || args.len() < 3 {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela file push <local_path>",
                    false,
                );
            }
            let path = PathBuf::from(&args[2]);
            let mut wf = WriteFlags::default();
            let mut i = 3;
            while i < args.len() {
                match consume_write_flag(args, &mut i, &mut wf) {
                    Ok(true) => continue,
                    Err(e) => return ApiResponse::err("INVALID_ARG", e, false),
                    Ok(false) => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{}'", args[i]),
                            false,
                        );
                    }
                }
            }
            send_rpc(
                &DaemonRequest::FilePush {
                    path,
                    execute: wf.execute,
                    dry_run: wf.dry_run,
                    confirm: wf.confirm,
                },
                false,
            )
            .await
        }

        "guide" => {
            let Some(sub) = args.get(1) else {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela guide <circle|highlight|arrow|label> <x> <y> [--w ...] [--h ...] [--label ...] [--ttl 4500] | vela guide clear",
                    false,
                );
            };
            if sub.eq_ignore_ascii_case("clear") {
                return send_rpc(
                    &DaemonRequest::Guide {
                        annotations: Vec::new(),
                        clear: true,
                    },
                    false,
                )
                .await;
            }
            if args.len() < 4 {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela guide <circle|highlight|arrow|label> <x> <y> [--w ...] [--h ...] [--label ...] [--ttl 4500]",
                    false,
                );
            }
            let (Ok(x), Ok(y)) = (args[2].parse::<u16>(), args[3].parse::<u16>()) else {
                return ApiResponse::err(
                    "INVALID_COORDS",
                    "guide x and y must be integers in 0..1000",
                    false,
                );
            };
            let kind = crate::parse_guide_kind(sub);
            let mut w = 0u16;
            let mut h = 0u16;
            let mut label = String::new();
            let mut ttl_ms = 4500u32;
            let mut i = 4;
            while i < args.len() {
                match args[i].as_str() {
                    "--w" if i + 1 < args.len() => {
                        w = args[i + 1].parse().unwrap_or(0);
                        i += 2;
                    }
                    "--h" if i + 1 < args.len() => {
                        h = args[i + 1].parse().unwrap_or(0);
                        i += 2;
                    }
                    "--label" if i + 1 < args.len() => {
                        label = args[i + 1].clone();
                        i += 2;
                    }
                    "--ttl" | "--ttl-ms" if i + 1 < args.len() => {
                        ttl_ms = args[i + 1].parse().unwrap_or(4500);
                        i += 2;
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}'"),
                            false,
                        );
                    }
                }
            }
            let ann = vela_protocol::GuideAnnotation {
                kind,
                x_1000: x.min(1000),
                y_1000: y.min(1000),
                w_1000: w.min(1000),
                h_1000: h.min(1000),
                label,
                ttl_ms: ttl_ms.clamp(500, 30_000),
            };
            send_rpc(
                &DaemonRequest::Guide {
                    annotations: vec![ann],
                    clear: false,
                },
                false,
            )
            .await
        }

        "plugin" => {
            let sub = args.get(1).map(String::as_str).unwrap_or("");
            if !matches!(sub, "install" | "uninstall") {
                return ApiResponse::err(
                    "INVALID_ARG",
                    "usage: vela plugin install [--antigravity] [--codex] [--claude] [--cursor] [--all] [--dry-run] [--uninstall] [--home <dir>]",
                    false,
                );
            }
            let mut opts = PluginInstallOptions {
                uninstall: sub == "uninstall",
                ..PluginInstallOptions::default()
            };
            let mut all_flag = false;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--antigravity" | "--agy" => {
                        opts.targets.push(PluginTarget::Antigravity);
                        i += 1;
                    }
                    "--codex" => {
                        opts.targets.push(PluginTarget::Codex);
                        i += 1;
                    }
                    "--claude" | "--claude-code" => {
                        opts.targets.push(PluginTarget::Claude);
                        i += 1;
                    }
                    "--cursor" => {
                        opts.targets.push(PluginTarget::Cursor);
                        i += 1;
                    }
                    "--all" => {
                        all_flag = true;
                        i += 1;
                    }
                    "--dry-run" => {
                        opts.dry_run = true;
                        i += 1;
                    }
                    "--uninstall" => {
                        opts.uninstall = true;
                        i += 1;
                    }
                    "--home" if i + 1 < args.len() => {
                        opts.home_override = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    "--command" if i + 1 < args.len() => {
                        opts.command_override = Some(args[i + 1].clone());
                        i += 2;
                    }
                    other => {
                        return ApiResponse::err(
                            "INVALID_ARG",
                            format!("unknown option '{other}' for `vela plugin {sub}`"),
                            false,
                        );
                    }
                }
            }
            if all_flag {
                opts.targets = PluginTarget::ALL.to_vec();
            }
            match run_plugin_install(&opts) {
                Ok(report) => ApiResponse::ok(json!(report)),
                Err(e) => ApiResponse::err("PLUGIN_INSTALL_FAILED", e, false),
            }
        }

        "agent" | "do" => ApiResponse::err(
            "FEATURE_UNAVAILABLE",
            "vela agent / vela do requires Vela-Pro. Use the open-source CLI/MCP observation and action primitives.",
            false,
        ),

        "talk" => ApiResponse::err("FEATURE_UNAVAILABLE", "vela talk requires Vela-Pro.", false),

        "live" => ApiResponse::err("FEATURE_UNAVAILABLE", "vela live requires Vela-Pro.", false),

        "telemetry" => {
            let mut limit = 20usize;
            let mut i = 1;
            if args.get(i).map(String::as_str) == Some("tail") {
                i += 1;
            }
            while i < args.len() {
                if (args[i] == "--n" || args[i] == "-n") && i + 1 < args.len() {
                    limit = args[i + 1].parse().unwrap_or(20);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let path = default_telemetry_path(&state_dir());
            match tail_records(&path, limit) {
                Ok(records) => ApiResponse::ok(json!({
                    "path": path.display().to_string(),
                    "count": records.len(),
                    "records": records,
                })),
                Err(e) => ApiResponse::err("IO_ERROR", e.to_string(), false),
            }
        }

        other => ApiResponse::err(
            "UNKNOWN_COMMAND",
            format!("unknown command '{other}' (run `vela --help`)"),
            false,
        ),
    }
}

fn parse_shot_request(args: &[String]) -> Result<DaemonRequest, Box<ApiResponse>> {
    let mut out_path = None;
    let mut display_id = None;
    let mut window_id = None;
    let mut max_width = 1280u16;
    let mut format = StillFormat::Jpeg;
    let mut grid = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" if i + 1 < args.len() => {
                out_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--display" if i + 1 < args.len() => {
                display_id = Some(args[i + 1].clone());
                i += 2;
            }
            "--window" if i + 1 < args.len() => match args[i + 1].parse::<u32>() {
                Ok(w) => {
                    window_id = Some(w);
                    i += 2;
                }
                Err(_) => {
                    return Err(Box::new(ApiResponse::err(
                        "INVALID_ARG",
                        "invalid --window id",
                        false,
                    )));
                }
            },
            "--width" if i + 1 < args.len() => match args[i + 1].parse::<u16>() {
                Ok(w) => {
                    max_width = w;
                    i += 2;
                }
                Err(_) => {
                    return Err(Box::new(ApiResponse::err(
                        "INVALID_ARG",
                        "invalid --width",
                        false,
                    )));
                }
            },
            "--format" if i + 1 < args.len() => match parse_still_format(&args[i + 1]) {
                Ok(f) => {
                    format = f;
                    i += 2;
                }
                Err(e) => return Err(Box::new(ApiResponse::err("INVALID_ARG", e, false))),
            },
            "--grid" => {
                grid = true;
                i += 1;
            }
            other => {
                return Err(Box::new(ApiResponse::err(
                    "INVALID_ARG",
                    format!("unknown option '{other}'"),
                    false,
                )));
            }
        }
    }
    Ok(DaemonRequest::Shot {
        out_path,
        display_id,
        window_id,
        max_width,
        format,
        grid,
    })
}

fn parse_state_request(args: &[String]) -> Result<DaemonRequest, Box<ApiResponse>> {
    let mut out_path = None;
    let mut display_id = None;
    let mut window_id = None;
    let mut max_width = 1280u16;
    let mut max_depth = 5u8;
    let mut max_nodes = 120u16;
    let mut format = StillFormat::Jpeg;
    let mut grid = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" if i + 1 < args.len() => {
                out_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--display" if i + 1 < args.len() => {
                display_id = Some(args[i + 1].clone());
                i += 2;
            }
            "--window" if i + 1 < args.len() => match args[i + 1].parse::<u32>() {
                Ok(w) => {
                    window_id = Some(w);
                    i += 2;
                }
                Err(_) => {
                    return Err(Box::new(ApiResponse::err(
                        "INVALID_ARG",
                        "invalid --window id",
                        false,
                    )));
                }
            },
            "--width" if i + 1 < args.len() => match args[i + 1].parse::<u16>() {
                Ok(w) => {
                    max_width = w;
                    i += 2;
                }
                Err(_) => {
                    return Err(Box::new(ApiResponse::err(
                        "INVALID_ARG",
                        "invalid --width",
                        false,
                    )));
                }
            },
            "--depth" if i + 1 < args.len() => match args[i + 1].parse::<u8>() {
                Ok(d) => {
                    max_depth = d;
                    i += 2;
                }
                Err(_) => {
                    return Err(Box::new(ApiResponse::err(
                        "INVALID_ARG",
                        "invalid --depth",
                        false,
                    )));
                }
            },
            "--nodes" if i + 1 < args.len() => match args[i + 1].parse::<u16>() {
                Ok(n) => {
                    max_nodes = n;
                    i += 2;
                }
                Err(_) => {
                    return Err(Box::new(ApiResponse::err(
                        "INVALID_ARG",
                        "invalid --nodes",
                        false,
                    )));
                }
            },
            "--format" if i + 1 < args.len() => match parse_still_format(&args[i + 1]) {
                Ok(f) => {
                    format = f;
                    i += 2;
                }
                Err(e) => return Err(Box::new(ApiResponse::err("INVALID_ARG", e, false))),
            },
            "--grid" => {
                grid = true;
                i += 1;
            }
            other => {
                return Err(Box::new(ApiResponse::err(
                    "INVALID_ARG",
                    format!("unknown option '{other}'"),
                    false,
                )));
            }
        }
    }
    Ok(DaemonRequest::State {
        out_path,
        display_id,
        window_id,
        max_width,
        max_depth,
        max_nodes,
        format,
        grid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shot_and_state_default_to_jpeg_and_honor_explicit_png() {
        let shot_default = parse_shot_request(&["shot".into()]).unwrap();
        match shot_default {
            DaemonRequest::Shot { format, grid, .. } => {
                assert_eq!(format, StillFormat::Jpeg);
                assert!(!grid);
            }
            other => panic!("expected Shot, got {other:?}"),
        }

        let shot_png = parse_shot_request(&[
            "shot".into(),
            "--format".into(),
            "png".into(),
            "--grid".into(),
        ])
        .unwrap();
        match shot_png {
            DaemonRequest::Shot { format, grid, .. } => {
                assert_eq!(format, StillFormat::Png);
                assert!(grid);
            }
            other => panic!("expected Shot, got {other:?}"),
        }

        let state_default = parse_state_request(&["state".into(), "--grid".into()]).unwrap();
        match state_default {
            DaemonRequest::State { format, grid, .. } => {
                assert_eq!(format, StillFormat::Jpeg);
                assert!(grid);
            }
            other => panic!("expected State, got {other:?}"),
        }

        let state_png =
            parse_state_request(&["state".into(), "--format".into(), "png".into()]).unwrap();
        match state_png {
            DaemonRequest::State { format, .. } => {
                assert_eq!(format, StillFormat::Png);
            }
            other => panic!("expected State, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn open_core_build_returns_feature_unavailable_for_brain_commands() {
        for cmd in ["agent", "do", "talk", "live"] {
            let resp = dispatch_cli_command(&[cmd.into(), "hello".into()]).await;
            assert!(!resp.ok);
            assert_eq!(resp.error.unwrap().code, "FEATURE_UNAVAILABLE");
        }
    }
}
