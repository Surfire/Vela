//! One-click, idempotent, non-destructive multi-client plugin & MCP installer for Vela.
//!
//! Supports:
//! - **Antigravity**: `<home>/.gemini/config/plugins/vela/plugin.json`,
//!   `<home>/.gemini/config/plugins/vela/skills/vela-computer-use/SKILL.md`, and
//!   JSON deep-merge of `mcpServers.vela` in `<home>/.gemini/config/mcp_config.json`.
//! - **Claude Code**: JSON deep-merge of `mcpServers.vela` in `<home>/.claude.json` and
//!   `<home>/.claude/skills/vela-computer-use/SKILL.md`.
//! - **Cursor**: JSON deep-merge of `mcpServers.vela` in `<home>/.cursor/mcp.json` and
//!   `<home>/.cursor/skills/vela-computer-use/SKILL.md`.
//! - **Codex**: `<home>/.codex/skills/vela-computer-use/SKILL.md` and idempotent
//!   `[mcp_servers.vela]` upsert/removal in `<home>/.codex/config.toml`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const CODEX_BEGIN_MARKER: &str = "# BEGIN VELA MANAGED MCP SERVER";
const CODEX_END_MARKER: &str = "# END VELA MANAGED MCP SERVER";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginTarget {
    Antigravity,
    Claude,
    Cursor,
    Codex,
}

impl PluginTarget {
    pub const ALL: [Self; 4] = [Self::Antigravity, Self::Claude, Self::Cursor, Self::Codex];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PluginInstallOptions {
    pub targets: Vec<PluginTarget>,
    pub dry_run: bool,
    pub uninstall: bool,
    pub home_override: Option<PathBuf>,
    pub command_override: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileAction {
    Create,
    Update,
    Unchanged,
    Remove,
    Noop,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlannedOperation {
    pub client: String,
    pub path: String,
    pub kind: String,
    pub action: FileAction,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInstallReport {
    pub mode: String,
    pub dry_run: bool,
    pub home: String,
    pub command: String,
    pub clients: Vec<String>,
    pub operations: Vec<PlannedOperation>,
    pub instructions: Vec<String>,
}

/// Resolves the home directory used for plugin installation:
/// explicit `--home` > `VELA_PLUGIN_HOME` > `HOME` / `USERPROFILE`.
pub fn resolve_home_dir(override_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = override_dir {
        if p.as_os_str().is_empty() {
            return Err("--home path must not be empty".into());
        }
        return Ok(p.to_path_buf());
    }
    if let Ok(env_home) = std::env::var("VELA_PLUGIN_HOME")
        && !env_home.trim().is_empty()
    {
        return Ok(PathBuf::from(env_home));
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "could not determine home directory (pass --home <dir> or set HOME)".to_string()
        })
}

/// Resolves the executable path written into MCP configs (`command`).
/// Prefers explicit override or `VELA_BIN`, then `current_exe()` when it is an actual `vela`
/// binary (not a Cargo test harness binary), falling back to `"vela"`.
pub fn resolve_vela_command(override_cmd: Option<&str>) -> String {
    if let Some(cmd) = override_cmd
        && !cmd.trim().is_empty()
    {
        return cmd.trim().to_string();
    }
    if let Ok(bin) = std::env::var("VELA_BIN")
        && !bin.trim().is_empty()
    {
        return bin.trim().to_string();
    }
    if let Ok(exe) = std::env::current_exe() {
        let is_vela_bin = exe
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("vela"));
        let in_cargo_deps = exe
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "deps");
        if is_vela_bin && !in_cargo_deps {
            return exe.display().to_string();
        }
    }
    "vela".to_string()
}

pub fn render_skill_markdown() -> String {
    format!(
        r#"---
name: vela-computer-use
description: Operate a remote or local macOS/Windows desktop over Vela's zero-trust QUIC+mTLS/P2P tunnel via `vela` CLI or `vela mcp` (stdio), using 1-RTT hybrid Snapshot + sparse AX/UIA observation (`norm1000`), a 3-level non-intrusive Action Ladder (L1 semantic background -> L2 virtual display sandbox -> L3 primary), Safety Gate + default dry-run, 1ms Instant Commands, and Six Clocks telemetry.
---

# Vela Remote Computer Use Skill (`v{version}`)

Use this skill whenever an agent needs to inspect or operate a macOS or Windows computer running Vela Host locally or remotely over LAN, Tailscale, or `iroh` P2P without VNC/RDP port exposure or hijacking the human user's screen.

## 1. Zero-Trust Pairing & Session Lifecycle

`vela` maintains its own independent Ed25519 mTLS identity (`~/.config/vela-cli/identity/`), separate from any human Desktop Viewer, so the remote host can grant `observe_only`, `virtual_only`, or `full_control` independently.

- `vela_hosts` / `vela hosts list` (or `import-desktop` for read-only address import)
- `vela_connect` / `vela connect <host> --display virtual [--live]` (defaults to safe `dry-run` unless `live: true`)
- `vela_status` / `vela status`
- `vela_disconnect` / `vela disconnect` (always release the single active host session when done)

## 2. Base MCP Observation & Action Primitives (Action Ladder)

Always choose the least intrusive rung that solves the task:

1. **Rung 0 — Zero-Pixel Shortcuts**: `vela_displays`, `vela_windows`, `vela_clip`, `vela_file_push`, `vela_instant` (1ms deterministic actions like `scroll-down`, `tab-next`, `copy`, `paste`, `undo`, `space-right`), `vela_telemetry`.
2. **Rung 1 (L1) — Hybrid Observation + Semantic Background Action**:
   - Call `vela_state` (`max_width: 1280`, `grid: true`) to capture a 1-RTT snapshot + bounded sparse AX/UIA tree with snapshot-bound `element_token`s (`s<hex>:<idx>`).
   - Call `vela_act` (`press` / `set_value` / `focus` / `show_menu`) against non-secure elements without stealing cursor/focus. Re-run `vela_state` on `STALE_ELEMENT`.
3. **Rung 2 (L2) — Virtual Display Sandbox (Recommended)**:
   - Keep active display on `"virtual"` (`vela_display`) and move target windows onto `"virtual"` (`vela_move_window` / `vela_window`), returning them afterward (`vela_return_window`).
   - Use `norm1000` (`0..1000`) coordinates with `vela_click`, `vela_type`, `vela_key`, `vela_run_steps`, or read-only `vela_guide` overlays.
4. **Rung 3 (L3) — Primary Display (Last Resort)**:
   - Only switch to `"primary"` when explicitly requested. Never pass `force_borrow: true` without explicit user permission.

## 3. Non-Negotiable Safety Rules

- Never attempt to read or type into `is_secure: true` password fields (`SECURE_FIELD_BLOCKED`).
- When Safety Gate returns `CONFIRMATION_REQUIRED` with a single-use `confirm_token`, explain the exact planned action and get explicit user approval before confirming.
- Never auto-submit terminal commands without verifying what was typed first.
"#,
        version = env!("CARGO_PKG_VERSION")
    )
}

pub fn render_antigravity_plugin_json() -> String {
    let manifest = json!({
        "name": "vela",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Zero-trust remote macOS/Windows computer-use CLI, local session daemon, stdio MCP server, and skill bundle for Vela.",
        "repository": "https://github.com/Surfire/Vela"
    });
    serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "{\"name\":\"vela\"}\n".into())
        + "\n"
}

pub fn run_plugin_install(opts: &PluginInstallOptions) -> Result<PluginInstallReport, String> {
    let home = resolve_home_dir(opts.home_override.as_deref())?;
    let command = resolve_vela_command(opts.command_override.as_deref());

    let mut targets = Vec::new();
    if opts.targets.is_empty() {
        targets.extend_from_slice(&PluginTarget::ALL);
    } else {
        for &t in &opts.targets {
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }

    let skill_md = render_skill_markdown();
    let plugin_json = render_antigravity_plugin_json();

    let mut operations = Vec::new();
    let mut instructions = Vec::new();

    for &target in &targets {
        match target {
            PluginTarget::Antigravity => {
                let plugin_root = home
                    .join(".gemini")
                    .join("config")
                    .join("plugins")
                    .join("vela");
                let manifest_path = plugin_root.join("plugin.json");
                let skill_path = plugin_root
                    .join("skills")
                    .join("vela-computer-use")
                    .join("SKILL.md");
                let mcp_cfg_path = home.join(".gemini").join("config").join("mcp_config.json");

                if opts.uninstall {
                    operations.push(remove_managed_file(
                        "antigravity",
                        &skill_path,
                        "skill",
                        opts.dry_run,
                    )?);
                    operations.push(remove_managed_file(
                        "antigravity",
                        &manifest_path,
                        "plugin_manifest",
                        opts.dry_run,
                    )?);
                    if !opts.dry_run {
                        prune_empty_dirs(&[
                            plugin_root.join("skills").join("vela-computer-use"),
                            plugin_root.join("skills"),
                            plugin_root,
                        ]);
                    }
                    operations.push(remove_json_mcp_server(
                        "antigravity",
                        &mcp_cfg_path,
                        "vela",
                        opts.dry_run,
                    )?);
                    instructions.push(
                        "Antigravity: removed Vela plugin files and `mcpServers.vela` from ~/.gemini/config/mcp_config.json."
                            .into(),
                    );
                } else {
                    operations.push(write_managed_file(
                        "antigravity",
                        &manifest_path,
                        "plugin_manifest",
                        &plugin_json,
                        opts.dry_run,
                    )?);
                    operations.push(write_managed_file(
                        "antigravity",
                        &skill_path,
                        "skill",
                        &skill_md,
                        opts.dry_run,
                    )?);
                    operations.push(merge_json_mcp_server(
                        "antigravity",
                        &mcp_cfg_path,
                        "vela",
                        &command,
                        opts.dry_run,
                    )?);
                    instructions.push(
                        "Antigravity: installed Vela plugin + SKILL.md under ~/.gemini/config/plugins/vela and merged `mcpServers.vela` into ~/.gemini/config/mcp_config.json. Reload Antigravity to pick up updated MCP tools."
                            .into(),
                    );
                }
            }
            PluginTarget::Claude => {
                let mcp_cfg_path = home.join(".claude.json");
                let skill_dir = home
                    .join(".claude")
                    .join("skills")
                    .join("vela-computer-use");
                let skill_path = skill_dir.join("SKILL.md");

                if opts.uninstall {
                    operations.push(remove_json_mcp_server(
                        "claude",
                        &mcp_cfg_path,
                        "vela",
                        opts.dry_run,
                    )?);
                    operations.push(remove_managed_file(
                        "claude",
                        &skill_path,
                        "skill",
                        opts.dry_run,
                    )?);
                    if !opts.dry_run {
                        prune_empty_dirs(&[skill_dir]);
                    }
                    instructions.push(
                        "Claude Code: removed `mcpServers.vela` from ~/.claude.json and removed ~/.claude/skills/vela-computer-use/SKILL.md."
                            .into(),
                    );
                } else {
                    operations.push(merge_json_mcp_server(
                        "claude",
                        &mcp_cfg_path,
                        "vela",
                        &command,
                        opts.dry_run,
                    )?);
                    operations.push(write_managed_file(
                        "claude",
                        &skill_path,
                        "skill",
                        &skill_md,
                        opts.dry_run,
                    )?);
                    instructions.push(
                        "Claude Code: merged `mcpServers.vela` into ~/.claude.json and deployed ~/.claude/skills/vela-computer-use/SKILL.md. Restart Claude Code or run `/mcp` to verify `vela`."
                            .into(),
                    );
                }
            }
            PluginTarget::Cursor => {
                let mcp_cfg_path = home.join(".cursor").join("mcp.json");
                let skill_dir = home
                    .join(".cursor")
                    .join("skills")
                    .join("vela-computer-use");
                let skill_path = skill_dir.join("SKILL.md");

                if opts.uninstall {
                    operations.push(remove_json_mcp_server(
                        "cursor",
                        &mcp_cfg_path,
                        "vela",
                        opts.dry_run,
                    )?);
                    operations.push(remove_managed_file(
                        "cursor",
                        &skill_path,
                        "skill",
                        opts.dry_run,
                    )?);
                    if !opts.dry_run {
                        prune_empty_dirs(&[skill_dir]);
                    }
                    instructions.push(
                        "Cursor: removed `mcpServers.vela` from ~/.cursor/mcp.json and removed ~/.cursor/skills/vela-computer-use/SKILL.md."
                            .into(),
                    );
                } else {
                    operations.push(merge_json_mcp_server(
                        "cursor",
                        &mcp_cfg_path,
                        "vela",
                        &command,
                        opts.dry_run,
                    )?);
                    operations.push(write_managed_file(
                        "cursor",
                        &skill_path,
                        "skill",
                        &skill_md,
                        opts.dry_run,
                    )?);
                    instructions.push(
                        "Cursor: merged `mcpServers.vela` into ~/.cursor/mcp.json and deployed ~/.cursor/skills/vela-computer-use/SKILL.md. Open Cursor Settings -> MCP to confirm `vela` is active."
                            .into(),
                    );
                }
            }
            PluginTarget::Codex => {
                let skill_dir = home.join(".codex").join("skills").join("vela-computer-use");
                let skill_path = skill_dir.join("SKILL.md");
                let config_toml = home.join(".codex").join("config.toml");

                if opts.uninstall {
                    operations.push(remove_managed_file(
                        "codex",
                        &skill_path,
                        "skill",
                        opts.dry_run,
                    )?);
                    if !opts.dry_run {
                        prune_empty_dirs(&[skill_dir]);
                    }
                    operations.push(remove_codex_toml_mcp_server(&config_toml, opts.dry_run)?);
                    instructions.push(
                        "Codex: removed ~/.codex/skills/vela-computer-use/SKILL.md and `[mcp_servers.vela]` from ~/.codex/config.toml."
                            .into(),
                    );
                } else {
                    operations.push(write_managed_file(
                        "codex",
                        &skill_path,
                        "skill",
                        &skill_md,
                        opts.dry_run,
                    )?);
                    operations.push(upsert_codex_toml_mcp_server(
                        &config_toml,
                        &command,
                        opts.dry_run,
                    )?);
                    instructions.push(
                        "Codex: deployed ~/.codex/skills/vela-computer-use/SKILL.md and configured `[mcp_servers.vela]` in ~/.codex/config.toml. Start a new Codex session to use `$vela-computer-use` and Vela MCP tools."
                            .into(),
                    );
                }
            }
        }
    }

    Ok(PluginInstallReport {
        mode: if opts.uninstall {
            "uninstall".into()
        } else {
            "install".into()
        },
        dry_run: opts.dry_run,
        home: home.display().to_string(),
        command,
        clients: targets.iter().map(|t| t.as_str().to_string()).collect(),
        operations,
        instructions,
    })
}

fn write_managed_file(
    client: &str,
    path: &Path,
    kind: &str,
    content: &str,
    dry_run: bool,
) -> Result<PlannedOperation, String> {
    let action = if path.exists() {
        let existing = fs::read_to_string(path)
            .map_err(|e| format!("failed reading {}: {e}", path.display()))?;
        if existing == content {
            FileAction::Unchanged
        } else {
            FileAction::Update
        }
    } else {
        FileAction::Create
    };

    if !dry_run && matches!(action, FileAction::Create | FileAction::Update) {
        write_text_atomic(path, content)?;
    }

    Ok(PlannedOperation {
        client: client.to_string(),
        path: path.display().to_string(),
        kind: kind.to_string(),
        action,
        detail: match action {
            FileAction::Create => format!("create managed {kind}"),
            FileAction::Update => format!("update managed {kind}"),
            FileAction::Unchanged => format!("managed {kind} already up to date"),
            _ => String::new(),
        },
    })
}

fn remove_managed_file(
    client: &str,
    path: &Path,
    kind: &str,
    dry_run: bool,
) -> Result<PlannedOperation, String> {
    if !path.exists() {
        return Ok(PlannedOperation {
            client: client.to_string(),
            path: path.display().to_string(),
            kind: kind.to_string(),
            action: FileAction::Noop,
            detail: format!("managed {kind} not present"),
        });
    }
    if !dry_run {
        fs::remove_file(path).map_err(|e| format!("failed removing {}: {e}", path.display()))?;
    }
    Ok(PlannedOperation {
        client: client.to_string(),
        path: path.display().to_string(),
        kind: kind.to_string(),
        action: FileAction::Remove,
        detail: format!("remove managed {kind}"),
    })
}

fn merge_json_mcp_server(
    client: &str,
    path: &Path,
    server_name: &str,
    command: &str,
    dry_run: bool,
) -> Result<PlannedOperation, String> {
    let existed = path.exists();
    let mut root = if existed {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed reading {}: {e}", path.display()))?;
        if raw.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str::<Value>(&raw).map_err(|e| {
                format!(
                    "refusing to overwrite invalid JSON in {} ({e})",
                    path.display()
                )
            })?
        }
    } else {
        Value::Object(Map::new())
    };

    let root_obj = root.as_object_mut().ok_or_else(|| {
        format!(
            "refusing to overwrite {}: top-level JSON value must be an object",
            path.display()
        )
    })?;

    let desired_entry = json!({
        "command": command,
        "args": ["mcp"]
    });

    let servers_val = root_obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers_obj = servers_val.as_object_mut().ok_or_else(|| {
        format!(
            "refusing to overwrite {}: `mcpServers` must be a JSON object",
            path.display()
        )
    })?;

    let unchanged = servers_obj.get(server_name) == Some(&desired_entry);
    let action = if !existed {
        FileAction::Create
    } else if unchanged {
        FileAction::Unchanged
    } else {
        FileAction::Update
    };

    if !unchanged {
        servers_obj.insert(server_name.to_string(), desired_entry);
    }

    if !dry_run && matches!(action, FileAction::Create | FileAction::Update) {
        let rendered = serde_json::to_string_pretty(&root)
            .map_err(|e| format!("failed serializing {}: {e}", path.display()))?
            + "\n";
        write_text_atomic(path, &rendered)?;
    }

    Ok(PlannedOperation {
        client: client.to_string(),
        path: path.display().to_string(),
        kind: "mcp_json".to_string(),
        action,
        detail: match action {
            FileAction::Create => format!("create MCP config with mcpServers.{server_name}"),
            FileAction::Update => {
                format!("merge mcpServers.{server_name} preserving unrelated entries")
            }
            FileAction::Unchanged => format!("mcpServers.{server_name} already up to date"),
            _ => String::new(),
        },
    })
}

fn remove_json_mcp_server(
    client: &str,
    path: &Path,
    server_name: &str,
    dry_run: bool,
) -> Result<PlannedOperation, String> {
    if !path.exists() {
        return Ok(PlannedOperation {
            client: client.to_string(),
            path: path.display().to_string(),
            kind: "mcp_json".to_string(),
            action: FileAction::Noop,
            detail: "MCP config file not present".into(),
        });
    }

    let raw =
        fs::read_to_string(path).map_err(|e| format!("failed reading {}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(PlannedOperation {
            client: client.to_string(),
            path: path.display().to_string(),
            kind: "mcp_json".to_string(),
            action: FileAction::Noop,
            detail: "MCP config file is empty".into(),
        });
    }

    let mut root: Value = serde_json::from_str(&raw).map_err(|e| {
        format!(
            "refusing to modify invalid JSON in {} ({e})",
            path.display()
        )
    })?;
    let Some(root_obj) = root.as_object_mut() else {
        return Err(format!(
            "refusing to modify {}: top-level JSON value must be an object",
            path.display()
        ));
    };

    let removed = root_obj
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .and_then(|m| m.remove(server_name))
        .is_some();

    if !removed {
        return Ok(PlannedOperation {
            client: client.to_string(),
            path: path.display().to_string(),
            kind: "mcp_json".to_string(),
            action: FileAction::Noop,
            detail: format!("mcpServers.{server_name} not present"),
        });
    }

    if !dry_run {
        let rendered = serde_json::to_string_pretty(&root)
            .map_err(|e| format!("failed serializing {}: {e}", path.display()))?
            + "\n";
        write_text_atomic(path, &rendered)?;
    }

    Ok(PlannedOperation {
        client: client.to_string(),
        path: path.display().to_string(),
        kind: "mcp_json".to_string(),
        action: FileAction::Update,
        detail: format!("remove mcpServers.{server_name} preserving unrelated entries"),
    })
}

fn format_codex_vela_block(command: &str) -> String {
    let escaped = escape_toml_basic_string(command);
    format!(
        "{CODEX_BEGIN_MARKER}\n[mcp_servers.vela]\ncommand = \"{escaped}\"\nargs = [\"mcp\"]\n{CODEX_END_MARKER}\n"
    )
}

fn escape_toml_basic_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn is_toml_table_header(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    let without_comment = trimmed.split('#').next().unwrap_or(trimmed).trim();
    if without_comment.starts_with('[') && without_comment.ends_with(']') {
        Some(without_comment[1..without_comment.len() - 1].trim())
    } else {
        None
    }
}

fn is_vela_mcp_table(table: &str) -> bool {
    let compact: String = table.chars().filter(|c| !c.is_whitespace()).collect();
    compact == "mcp_servers.vela"
        || compact == "mcp_servers.\"vela\""
        || compact == "mcp_servers.'vela'"
}

/// Removes either a Vela managed marker block or a standalone `[mcp_servers.vela]` table
/// while preserving all unrelated TOML sections, comments, and keys.
fn strip_codex_vela_section(raw: &str) -> (String, bool) {
    let lines: Vec<&str> = raw.lines().collect();
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    let mut removed = false;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == CODEX_BEGIN_MARKER {
            removed = true;
            i += 1;
            while i < lines.len() {
                if lines[i].trim() == CODEX_END_MARKER {
                    i += 1;
                    break;
                }
                i += 1;
            }
            // Drop one trailing blank line that separated the removed block.
            if i < lines.len()
                && lines[i].trim().is_empty()
                && kept.last().is_none_or(|l| l.trim().is_empty())
            {
                i += 1;
            }
            continue;
        }
        if let Some(table) = is_toml_table_header(lines[i])
            && is_vela_mcp_table(table)
        {
            removed = true;
            i += 1;
            while i < lines.len() {
                if is_toml_table_header(lines[i]).is_some()
                    || lines[i].trim().starts_with("[[")
                    || lines[i].trim() == CODEX_BEGIN_MARKER
                {
                    break;
                }
                i += 1;
            }
            continue;
        }
        kept.push(lines[i]);
        i += 1;
    }

    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }

    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    (out, removed)
}

fn upsert_codex_toml_content(existing: &str, command: &str) -> String {
    let block = format_codex_vela_block(command);
    let (cleaned, _) = strip_codex_vela_section(existing);
    if cleaned.trim().is_empty() {
        block
    } else {
        format!("{cleaned}\n{block}")
    }
}

fn upsert_codex_toml_mcp_server(
    path: &Path,
    command: &str,
    dry_run: bool,
) -> Result<PlannedOperation, String> {
    let existed = path.exists();
    let existing = if existed {
        fs::read_to_string(path).map_err(|e| format!("failed reading {}: {e}", path.display()))?
    } else {
        String::new()
    };

    let updated = upsert_codex_toml_content(&existing, command);
    let action = if !existed {
        FileAction::Create
    } else if existing == updated {
        FileAction::Unchanged
    } else {
        FileAction::Update
    };

    if !dry_run && matches!(action, FileAction::Create | FileAction::Update) {
        write_text_atomic(path, &updated)?;
    }

    Ok(PlannedOperation {
        client: "codex".to_string(),
        path: path.display().to_string(),
        kind: "codex_toml".to_string(),
        action,
        detail: match action {
            FileAction::Create => "create ~/.codex/config.toml with [mcp_servers.vela]".into(),
            FileAction::Update => {
                "upsert [mcp_servers.vela] in ~/.codex/config.toml preserving unrelated sections"
                    .into()
            }
            FileAction::Unchanged => "[mcp_servers.vela] already up to date".into(),
            _ => String::new(),
        },
    })
}

fn remove_codex_toml_mcp_server(path: &Path, dry_run: bool) -> Result<PlannedOperation, String> {
    if !path.exists() {
        return Ok(PlannedOperation {
            client: "codex".to_string(),
            path: path.display().to_string(),
            kind: "codex_toml".to_string(),
            action: FileAction::Noop,
            detail: "Codex config.toml not present".into(),
        });
    }
    let existing =
        fs::read_to_string(path).map_err(|e| format!("failed reading {}: {e}", path.display()))?;
    let (cleaned, removed) = strip_codex_vela_section(&existing);
    if !removed {
        return Ok(PlannedOperation {
            client: "codex".to_string(),
            path: path.display().to_string(),
            kind: "codex_toml".to_string(),
            action: FileAction::Noop,
            detail: "[mcp_servers.vela] not present".into(),
        });
    }
    if !dry_run {
        write_text_atomic(path, &cleaned)?;
    }
    Ok(PlannedOperation {
        client: "codex".to_string(),
        path: path.display().to_string(),
        kind: "codex_toml".to_string(),
        action: FileAction::Update,
        detail: "remove [mcp_servers.vela] preserving unrelated TOML sections".into(),
    })
}

fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {} failed: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("vela-tmp-{}", std::process::id()));
    fs::write(&tmp, content.as_bytes())
        .map_err(|e| format!("write temp file {} failed: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {} failed: {e}", tmp.display(), path.display())
    })
}

fn prune_empty_dirs(dirs: &[PathBuf]) {
    for dir in dirs {
        if dir.is_dir()
            && fs::read_dir(dir)
                .ok()
                .is_some_and(|mut it| it.next().is_none())
        {
            let _ = fs::remove_dir(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "vela_plugin_{tag}_{}_{}",
            std::process::id(),
            crate::core::telemetry::now_unix_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn install_all_is_idempotent_non_destructive_and_cleanly_uninstallable() {
        let home = temp_home("all_lifecycle");

        // Pre-seed unrelated configs for all 4 clients to verify zero clobbering.
        let agy_mcp = home.join(".gemini/config/mcp_config.json");
        fs::create_dir_all(agy_mcp.parent().unwrap()).unwrap();
        fs::write(
            &agy_mcp,
            r#"{"theme":"dark","mcpServers":{"other-srv":{"command":"node","args":["srv.js"]}}}"#,
        )
        .unwrap();

        let claude_cfg = home.join(".claude.json");
        fs::write(
            &claude_cfg,
            r#"{"numStartups":42,"mcpServers":{"filesystem":{"command":"npx","args":["fs"]}}}"#,
        )
        .unwrap();

        let cursor_mcp = home.join(".cursor/mcp.json");
        fs::create_dir_all(cursor_mcp.parent().unwrap()).unwrap();
        fs::write(
            &cursor_mcp,
            r#"{"mcpServers":{"context7":{"command":"npx","args":["c7"]}}}"#,
        )
        .unwrap();

        let codex_toml = home.join(".codex/config.toml");
        fs::create_dir_all(codex_toml.parent().unwrap()).unwrap();
        fs::write(
            &codex_toml,
            "model = \"gpt-5\"\n\n[mcp_servers.docs]\ncommand = \"docs-mcp\"\nargs = [\"serve\"]\n",
        )
        .unwrap();

        // 1. Dry-run must NOT mutate or create any file.
        let dry_report = run_plugin_install(&PluginInstallOptions {
            targets: PluginTarget::ALL.to_vec(),
            dry_run: true,
            uninstall: false,
            home_override: Some(home.clone()),
            command_override: Some("vela".into()),
        })
        .unwrap();
        assert!(dry_report.dry_run);
        assert!(
            !home
                .join(".gemini/config/plugins/vela/plugin.json")
                .exists()
        );
        assert!(
            !home
                .join(".codex/skills/vela-computer-use/SKILL.md")
                .exists()
        );
        assert!(
            !fs::read_to_string(&codex_toml)
                .unwrap()
                .contains("[mcp_servers.vela]")
        );

        // 2. Real install across all 4 clients.
        let report = run_plugin_install(&PluginInstallOptions {
            targets: PluginTarget::ALL.to_vec(),
            dry_run: false,
            uninstall: false,
            home_override: Some(home.clone()),
            command_override: Some("/usr/local/bin/vela".into()),
        })
        .unwrap();
        assert_eq!(report.mode, "install");
        assert_eq!(report.clients.len(), 4);

        // Antigravity assertions
        assert!(
            home.join(".gemini/config/plugins/vela/plugin.json")
                .is_file()
        );
        let agy_skill = fs::read_to_string(
            home.join(".gemini/config/plugins/vela/skills/vela-computer-use/SKILL.md"),
        )
        .unwrap();
        assert!(!agy_skill.contains("vela_delegate"));
        assert!(!agy_skill.contains("vela_delegate_status"));
        assert!(!agy_skill.contains("vela_delegate_cancel"));
        assert!(agy_skill.contains("vela_state"));
        let agy_json: Value = serde_json::from_str(&fs::read_to_string(&agy_mcp).unwrap()).unwrap();
        assert_eq!(agy_json["theme"], "dark");
        assert_eq!(agy_json["mcpServers"]["other-srv"]["command"], "node");
        assert_eq!(
            agy_json["mcpServers"]["vela"]["command"],
            "/usr/local/bin/vela"
        );
        assert_eq!(agy_json["mcpServers"]["vela"]["args"], json!(["mcp"]));

        // Claude Code assertions
        let claude_json: Value =
            serde_json::from_str(&fs::read_to_string(&claude_cfg).unwrap()).unwrap();
        assert_eq!(claude_json["numStartups"], 42);
        assert_eq!(claude_json["mcpServers"]["filesystem"]["command"], "npx");
        assert_eq!(
            claude_json["mcpServers"]["vela"]["command"],
            "/usr/local/bin/vela"
        );
        assert!(
            home.join(".claude/skills/vela-computer-use/SKILL.md")
                .is_file()
        );

        // Cursor assertions
        let cursor_json: Value =
            serde_json::from_str(&fs::read_to_string(&cursor_mcp).unwrap()).unwrap();
        assert_eq!(cursor_json["mcpServers"]["context7"]["command"], "npx");
        assert_eq!(
            cursor_json["mcpServers"]["vela"]["command"],
            "/usr/local/bin/vela"
        );
        assert!(
            home.join(".cursor/skills/vela-computer-use/SKILL.md")
                .is_file()
        );

        // Codex assertions
        let codex_after = fs::read_to_string(&codex_toml).unwrap();
        assert!(codex_after.contains("model = \"gpt-5\""));
        assert!(codex_after.contains("[mcp_servers.docs]"));
        assert!(codex_after.contains("[mcp_servers.vela]"));
        assert!(codex_after.contains("command = \"/usr/local/bin/vela\""));
        assert!(
            home.join(".codex/skills/vela-computer-use/SKILL.md")
                .is_file()
        );

        // 3. Re-running install is 100% idempotent (every operation is Unchanged).
        let second = run_plugin_install(&PluginInstallOptions {
            targets: PluginTarget::ALL.to_vec(),
            dry_run: false,
            uninstall: false,
            home_override: Some(home.clone()),
            command_override: Some("/usr/local/bin/vela".into()),
        })
        .unwrap();
        assert!(
            second
                .operations
                .iter()
                .all(|op| op.action == FileAction::Unchanged),
            "second install must be idempotent, got: {:?}",
            second.operations
        );

        // 4. Uninstall cleanly removes ONLY Vela's entries/files while keeping all unrelated config!
        let uninst = run_plugin_install(&PluginInstallOptions {
            targets: PluginTarget::ALL.to_vec(),
            dry_run: false,
            uninstall: true,
            home_override: Some(home.clone()),
            command_override: Some("/usr/local/bin/vela".into()),
        })
        .unwrap();
        assert_eq!(uninst.mode, "uninstall");
        assert!(!home.join(".gemini/config/plugins/vela").exists());
        assert!(
            !home
                .join(".claude/skills/vela-computer-use/SKILL.md")
                .exists()
        );
        assert!(
            !home
                .join(".cursor/skills/vela-computer-use/SKILL.md")
                .exists()
        );
        assert!(
            !home
                .join(".codex/skills/vela-computer-use/SKILL.md")
                .exists()
        );

        let agy_after: Value =
            serde_json::from_str(&fs::read_to_string(&agy_mcp).unwrap()).unwrap();
        assert_eq!(agy_after["theme"], "dark");
        assert!(agy_after["mcpServers"].get("other-srv").is_some());
        assert!(agy_after["mcpServers"].get("vela").is_none());

        let claude_after: Value =
            serde_json::from_str(&fs::read_to_string(&claude_cfg).unwrap()).unwrap();
        assert_eq!(claude_after["numStartups"], 42);
        assert!(claude_after["mcpServers"].get("filesystem").is_some());
        assert!(claude_after["mcpServers"].get("vela").is_none());

        let cursor_after: Value =
            serde_json::from_str(&fs::read_to_string(&cursor_mcp).unwrap()).unwrap();
        assert!(cursor_after["mcpServers"].get("context7").is_some());
        assert!(cursor_after["mcpServers"].get("vela").is_none());

        let codex_cleaned = fs::read_to_string(&codex_toml).unwrap();
        assert!(codex_cleaned.contains("model = \"gpt-5\""));
        assert!(codex_cleaned.contains("[mcp_servers.docs]"));
        assert!(!codex_cleaned.contains("[mcp_servers.vela]"));

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn refuses_to_corrupt_malformed_json_config() {
        let home = temp_home("bad_json");
        let cursor_mcp = home.join(".cursor/mcp.json");
        fs::create_dir_all(cursor_mcp.parent().unwrap()).unwrap();
        fs::write(&cursor_mcp, "{not valid json").unwrap();

        let err = run_plugin_install(&PluginInstallOptions {
            targets: vec![PluginTarget::Cursor],
            dry_run: false,
            uninstall: false,
            home_override: Some(home.clone()),
            command_override: Some("vela".into()),
        })
        .unwrap_err();
        assert!(err.contains("invalid JSON"));
        assert_eq!(fs::read_to_string(&cursor_mcp).unwrap(), "{not valid json");
        let _ = fs::remove_dir_all(&home);
    }
}
