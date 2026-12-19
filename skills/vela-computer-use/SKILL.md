---
name: vela-computer-use
description: Operate a remote or local macOS/Windows desktop over Vela's zero-trust QUIC+mTLS/P2P tunnel via `vela` CLI or `vela mcp` (stdio), using 1-RTT hybrid Snapshot + sparse AX/UIA observation (`norm1000`), a 3-level non-intrusive Action Ladder (L1 semantic background -> L2 virtual display sandbox -> L3 primary), Safety Gate + default dry-run, 1ms Instant Commands, and Six Clocks telemetry.
---

# Vela Remote Computer Use Skill (`v0.8.0` Track)

Use this skill whenever an agent needs to inspect or operate a macOS (or Windows) computer running Vela Host — locally (`127.0.0.1`) or remotely over LAN, Tailscale, or `iroh` P2P — without VNC/RDP port exposure or hijacking the human user's screen.

---

## 1. Prerequisites & Zero-Trust Pairing

`vela` maintains its own independent Ed25519 mTLS identity (`~/.config/vela-cli/identity/`, `0600`) separate from any human Vela Desktop Viewer, so the remote host can assign `observe_only` / `virtual_only` / `full_control` or revoke the agent independently.

```bash
# Inspect CLI cryptographic identity (peer_id = tls:<64hex>)
vela identity

# Optional: import host addresses/fingerprints read-only from local Desktop Viewer (never shares private keys)
vela hosts import-desktop

# First-time pairing using Vela Host QR JSON or host:port + one-time pairing token
vela pair '<pairing-json>' --display virtual
# or:
vela pair 192.168.1.50:47890 --token <32-hex-token> --name studio-mac --display virtual

# Reconnect an already-enrolled host (starts local Unix Socket daemon; default mode = dry-run!)
vela connect studio-mac --display virtual
# Unlock live execution for low-risk actions (high-risk still gated by Safety Gate):
vela connect studio-mac --display virtual --live --idle-timeout 10m
```

> **Single Active Session Rule**: Vela Host currently serves one active remote session at a time. Always run `vela disconnect` when finished so the user's phone or desktop viewer is released cleanly.

---

## 2. Core Operating Loop (Minimum Information Entropy)

Follow this strict priority ladder — **always pick the cheapest, least intrusive rung that solves the task**:

### Rung 0 — Zero-Pixel Shortcuts (Fastest, Cheapest)
Before taking screenshots or clicking pixels:
- `vela displays` / `vela windows`: inspect monitors and manageable windows (`window_id`, `app_name`, `title`).
- `vela clip get` / `vela clip set "<text>"`: transfer long text via synced clipboard instead of typing.
- `vela file push <local_path>`: transfer scripts/assets over encrypted QUIC stream (`0x04`) with SHA-256 verification.
- `vela instant <cmd>`: **1ms deterministic shortcuts** skipping VLM latency (`scroll-down`, `scroll-up`, `page-down`, `page-up`, `tab-next`, `tab-prev`, `tab-new`, `tab-close`, `zoom-in`, `zoom-out`, `zoom-reset`, `back`, `forward`, `copy`, `paste`, `undo`, `redo`, `save`, `find`, `refresh`, `spotlight`, `escape`, `space-left`, `space-right`).

### Rung 1 (L1) — Hybrid Observation + Semantic Background Action (Preferred)
1. Call **`vela state`** (1 RTT: fetches an on-demand high-res PNG snapshot + bounded 80ms-fused sparse AX tree concurrently with zero video decoding):
   ```bash
   vela state --width 1280 --grid
   ```
2. Inspect returned `tree.elements` first: each node carries a snapshot-bound `token` (`s<8hex>:<idx>`), `role`, `name`, `center_1000`, `actions`, and `is_secure`.
3. If the target control exposes `AXPress` / `set_value` / `focus` and `is_secure == false`, act directly in the background without stealing cursor or window focus:
   ```bash
   vela act s00000001:4 press --execute
   ```
4. If the host replies `STALE_ELEMENT` (`retryable: true`), re-run `vela state` to obtain fresh tokens — never guess token indices.

### Rung 2 (L2) — Isolated Virtual Display Sandbox (Vela Exclusive)
When a target control does not support pure AX actions (e.g. canvas, custom Electron UI, drag/drop):
1. Ensure active display is `"virtual"` (`vela display virtual`).
2. Pull the target window onto the virtual display (`vela window pull <window_id>`) so the remote human user's primary display remains undisturbed.
3. Observe with `vela state --grid` (or `vela shot --grid`) and act using **`norm1000`** (`0..1000` integer coordinates):
   ```bash
   vela click 420 685 --coord-space norm1000
   vela type "git status"
   vela key return
   ```
4. When finished, return pulled windows cleanly: `vela window return-all`.

### Rung 3 (L3) — Primary Display / Explicit Focus Borrow (Last Resort)
- Switch to `"primary"` (`vela display primary`) only when explicitly requested by the user or when a system modal/window cannot be moved onto `"virtual"`.
- If the remote user moved physical mouse/keyboard within the last `1.5s`, Vela Host rejects clicks with **`FOCUS_REQUIRED`**. **STOP immediately and inform the user.** Never pass `--force-borrow` without explicit user permission.

### Batch Execution (`run-steps`)
For deterministic multi-step flows (click input -> type -> press key -> wait -> verify), bundle steps into a single call with end-of-batch observation to cut WAN RTT and LLM turns:
```bash
vela run-steps '[
  {"action":"click","x":350,"y":210,"coord_space":"norm1000"},
  {"action":"type","text":"hello vela"},
  {"action":"wait","wait_ms":150}
]' --observe-end --execute
```

---

## 3. Coordinate & Vision Hygiene

- **Always prefer `norm1000` (`0..1000` integer grid)** — empirically calibrated at 1–2 px average error across Qwen4-35B and Gemini 3.5 Flash Lite (vs ~25 px drift on raw pixel coordinates).
- Use `--width 1280` (default) for crisp readability at low token cost; add `--grid` whenever visual precision is tight.
- **Verify after every mutating step**: never assume a click or shortcut succeeded without checking the resulting `vela state` / `vela shot` or `run-steps --observe-end`.
- **Long-session cache hygiene**: in coding sessions above ~150k tokens or multi-step GUI loops, delegate reading screenshot `.png` files to a lightweight vision subagent returning **text-only** `norm1000` coordinates and UI state so main-session prompt cache is not invalidated.

---

## 4. Non-Negotiable Safety Rules

1. **Default `dry-run` Protection**: All mutating commands default to `dry-run` unless the command includes `--execute` or the session was explicitly connected with `--live`.
2. **High-Risk Safety Gate (`CONFIRMATION_REQUIRED`)**: Actions targeting destructive/external/financial/permission UI (`delete`, `send`, `pay`, `format`, `shutdown`, dangerous terminal `Enter`, `--force-borrow`) are intercepted even in `--live` mode with an ephemeral single-use `confirm_token`. **Always explain the exact planned action and ask the user before re-issuing with `--confirm <token>`.**
3. **Zero Password Interaction (`is_secure: true`)**: Host enforces zero-read on `AXSecureTextField` / `IsPassword` fields and CLI hard-blocks `SECURE_FIELD_BLOCKED`. Never try to work around password fields via pixel clicking or typing credentials; pause and ask the user to enter credentials directly.
4. **Never Auto-Submit Terminals**: `vela type` uses Vela's 3-tier Unicode `TextCommit` with Bracketed Paste for multiline strings and never appends `\r`/`\n`. Always inspect what was typed before sending `vela key return`.
5. **Respect Host Permission Tiers**: If Host returns `TIER_DENIED`, the host admin restricted this agent certificate to `observe_only` or `virtual_only`. Do not retry blocked writes; report the tier limit to the user.

---

## 5. Guide Mode & Host Human Sovereignty

- **Read-Only Guide Overlay ("只指不点")**: Highlight or circle a UI target on the remote host without injecting any mouse/keyboard input (allowed even in `observe_only` tier):
  ```bash
  vela guide circle 500 320 --label "Click Run" --ttl 4500
  vela guide highlight 120 240 --w 300 --h 80 --label "Settings"
  vela guide clear
  ```
- **Host Human Sovereignty**: While an AI agent is connected, macOS Vela Host shows an **「AI 代理已接入」** status & live permission tier switcher (`只读观察` / `仅虚拟副屏` / `完全控制`) in the menu bar and activates an emergency **Double-`Esc`** instant kill switch.
- **Vela-Pro Autonomous Voice/Vision Note**: High-level autonomous loops (`vela agent`, `vela talk`, `vela live`, and `vela_delegate*`) are commercial Vela-Pro capabilities and return `FEATURE_UNAVAILABLE` in open-source `Surfire/Vela` builds. All low-level CLI & MCP observation/action primitives are fully open-source.

---

## 6. Telemetry & MCP Mounting

- **Six Clocks Telemetry**: every command logs `{ capture_ms, transport_ms, inference_ms, dispatch_ms, settle_ms, verify_ms, total_ms }` to `~/.local/state/vela-cli/telemetry.jsonl`. Inspect with `vela telemetry tail --n 20`.
- **Native MCP (`stdio`)**: any MCP-compatible host (Antigravity, Claude Code, Cursor, Codex) can mount the exact same core directly:
  ```json
  {
    "mcpServers": {
      "vela": {
        "command": "vela",
        "args": ["mcp"]
      }
    }
  }
  ```
