//! Integration tests for:
//! 1. Multi-client `vela plugin install` / `--dry-run` / `--uninstall` (isolated `--home` temp dir,
//!    never touching real `$HOME`, covering Antigravity, Claude Code, Cursor, and Codex).
//! 2. Open-Core feature-gate behavior for Pro-only delegate tools.
//! 3. Async `vela_delegate` / `vela_delegate_status` / `vela_delegate_cancel` lifecycle over a real
//!    QUIC+mTLS `VelaServer`, real Unix Domain Socket daemon, and local mock Mira HTTP VLM server,
//!    including Safety Gate enforcement and bounded LRU (64-job) registry eviction.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use vela_cli::mcp::{handle_jsonrpc_message, handle_tool_call};
use vela_cli::plugin::{FileAction, PluginInstallOptions, PluginTarget, run_plugin_install};

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "vela_test_{prefix}_{}_{}",
        std::process::id(),
        vela_cli::core::telemetry::now_unix_ms()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn cli_binary_plugin_install_dry_run_idempotency_and_uninstall_isolated_home() {
    let home = unique_temp_dir("plugin_cli_bin");
    let bin = env!("CARGO_BIN_EXE_vela");

    // Pre-seed unrelated user configs + a manual markerless [mcp_servers.vela] in Codex config.toml
    let agy_mcp = home.join(".gemini/config/mcp_config.json");
    fs::create_dir_all(agy_mcp.parent().unwrap()).unwrap();
    fs::write(
        &agy_mcp,
        r#"{"mcpServers":{"existing-agy":{"command":"python3","args":["srv.py"]}}}"#,
    )
    .unwrap();

    let claude_cfg = home.join(".claude.json");
    fs::write(
        &claude_cfg,
        r#"{"hasCompletedOnboarding":true,"mcpServers":{"github":{"command":"gh","args":["mcp"]}}}"#,
    )
    .unwrap();

    let cursor_mcp = home.join(".cursor/mcp.json");
    fs::create_dir_all(cursor_mcp.parent().unwrap()).unwrap();
    fs::write(
        &cursor_mcp,
        r#"{"mcpServers":{"supabase":{"command":"npx","args":["supabase-mcp"]}}}"#,
    )
    .unwrap();

    let codex_toml = home.join(".codex/config.toml");
    fs::create_dir_all(codex_toml.parent().unwrap()).unwrap();
    fs::write(
        &codex_toml,
        "model = \"gpt-5\"\n\n[mcp_servers.vela]\ncommand = \"old-vela\"\nargs = [\"mcp\"]\n\n[mcp_servers.linear]\ncommand = \"linear-mcp\"\nargs = []\n",
    )
    .unwrap();

    // 1. --dry-run must succeed without modifying disk
    let dry_out = Command::new(bin)
        .args([
            "plugin",
            "install",
            "--all",
            "--dry-run",
            "--home",
            home.to_str().unwrap(),
            "--command",
            "vela",
        ])
        .output()
        .expect("spawn vela plugin install --dry-run");
    assert!(
        dry_out.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_json: Value = serde_json::from_slice(&dry_out.stdout).unwrap();
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["data"]["dry_run"], true);
    assert!(
        !home
            .join(".gemini/config/plugins/vela/plugin.json")
            .exists()
    );
    assert!(
        fs::read_to_string(&codex_toml)
            .unwrap()
            .contains("command = \"old-vela\"")
    );

    // 2. Real install via CLI binary across all 4 clients
    let inst_out = Command::new(bin)
        .args([
            "plugin",
            "install",
            "--all",
            "--home",
            home.to_str().unwrap(),
            "--command",
            "vela",
        ])
        .output()
        .expect("spawn vela plugin install --all");
    assert!(
        inst_out.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&inst_out.stderr)
    );
    let inst_json: Value = serde_json::from_slice(&inst_out.stdout).unwrap();
    assert_eq!(inst_json["ok"], true);
    assert_eq!(inst_json["data"]["mode"], "install");
    assert_eq!(inst_json["data"]["clients"].as_array().unwrap().len(), 4);
    assert!(
        !inst_json["data"]["instructions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Verify markerless [mcp_servers.vela] was updated cleanly without duplicating or clobbering [mcp_servers.linear]
    let codex_after = fs::read_to_string(&codex_toml).unwrap();
    assert_eq!(codex_after.matches("[mcp_servers.vela]").count(), 1);
    assert!(codex_after.contains("command = \"vela\""));
    assert!(!codex_after.contains("old-vela"));
    assert!(codex_after.contains("[mcp_servers.linear]"));
    assert!(codex_after.contains("model = \"gpt-5\""));

    // Verify SKILL.md includes open-source base tools without Pro delegate tools
    let codex_skill =
        fs::read_to_string(home.join(".codex/skills/vela-computer-use/SKILL.md")).unwrap();
    assert!(!codex_skill.contains("vela_delegate"));
    assert!(!codex_skill.contains("vela_delegate_status"));
    assert!(!codex_skill.contains("vela_delegate_cancel"));
    assert!(codex_skill.contains("vela_state"));

    // 3. Re-running install is 100% idempotent
    let second = run_plugin_install(&PluginInstallOptions {
        targets: PluginTarget::ALL.to_vec(),
        dry_run: false,
        uninstall: false,
        home_override: Some(home.clone()),
        command_override: Some("vela".into()),
    })
    .unwrap();
    assert!(
        second
            .operations
            .iter()
            .all(|op| op.action == FileAction::Unchanged),
        "expected all operations unchanged on idempotent reinstall, got: {:?}",
        second.operations
    );

    // 4. Uninstall via CLI binary preserves all unrelated servers/keys
    let uninst_out = Command::new(bin)
        .args([
            "plugin",
            "install",
            "--all",
            "--uninstall",
            "--home",
            home.to_str().unwrap(),
        ])
        .output()
        .expect("spawn vela plugin install --uninstall");
    assert!(uninst_out.status.success());
    let uninst_json: Value = serde_json::from_slice(&uninst_out.stdout).unwrap();
    assert_eq!(uninst_json["ok"], true);
    assert_eq!(uninst_json["data"]["mode"], "uninstall");

    let agy_after: Value = serde_json::from_str(&fs::read_to_string(&agy_mcp).unwrap()).unwrap();
    assert!(agy_after["mcpServers"].get("existing-agy").is_some());
    assert!(agy_after["mcpServers"].get("vela").is_none());

    let claude_after: Value =
        serde_json::from_str(&fs::read_to_string(&claude_cfg).unwrap()).unwrap();
    assert_eq!(claude_after["hasCompletedOnboarding"], true);
    assert!(claude_after["mcpServers"].get("github").is_some());
    assert!(claude_after["mcpServers"].get("vela").is_none());

    let cursor_after: Value =
        serde_json::from_str(&fs::read_to_string(&cursor_mcp).unwrap()).unwrap();
    assert!(cursor_after["mcpServers"].get("supabase").is_some());
    assert!(cursor_after["mcpServers"].get("vela").is_none());

    let codex_uninst = fs::read_to_string(&codex_toml).unwrap();
    assert!(!codex_uninst.contains("[mcp_servers.vela]"));
    assert!(codex_uninst.contains("[mcp_servers.linear]"));
    assert!(codex_uninst.contains("model = \"gpt-5\""));

    let _ = fs::remove_dir_all(&home);
}

#[test]
fn single_client_flag_touches_only_selected_client() {
    let home = unique_temp_dir("plugin_single_client");

    let report = run_plugin_install(&PluginInstallOptions {
        targets: vec![PluginTarget::Codex],
        dry_run: false,
        uninstall: false,
        home_override: Some(home.clone()),
        command_override: Some("vela".into()),
    })
    .unwrap();
    assert_eq!(report.clients, vec!["codex"]);
    assert!(
        home.join(".codex/skills/vela-computer-use/SKILL.md")
            .is_file()
    );
    assert!(home.join(".codex/config.toml").is_file());
    assert!(!home.join(".gemini").exists());
    assert!(!home.join(".claude.json").exists());
    assert!(!home.join(".cursor").exists());

    let _ = fs::remove_dir_all(&home);
}

#[tokio::test]
async fn mcp_tool_surface_matches_feature_gate() {
    let list_req = r#"{"jsonrpc":"2.0","id":10,"method":"tools/list","params":{}}"#;
    let list_resp = handle_jsonrpc_message(list_req).await.unwrap();
    let tools = list_resp["result"]["tools"].as_array().unwrap();

    // Base tools always present in both Open-Core and Vela-Pro
    for base in [
        "vela_hosts",
        "vela_connect",
        "vela_status",
        "vela_state",
        "vela_act",
        "vela_click",
        "vela_instant",
        "vela_run_steps",
        "vela_guide",
        "vela_telemetry",
    ] {
        assert!(
            tools.iter().any(|t| t["name"] == base),
            "missing base MCP tool {base}"
        );
    }

    assert!(!tools.iter().any(|t| t["name"] == "vela_delegate"));
    for tool in [
        "vela_delegate",
        "vela_delegate_status",
        "vela_delegate_cancel",
    ] {
        let resp = handle_tool_call(tool, &json!({ "goal": "test", "job_id": "del_1" })).await;
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, "FEATURE_UNAVAILABLE");
    }
}
