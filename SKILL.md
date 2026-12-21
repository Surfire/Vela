---
name: vela
description: Autonomously install, verify, configure permissions, pair, and troubleshoot Vela — open-source (AGPL-3.0-or-later core, MIT protocol/skills) 120Hz virtual-display remote desktop with pure-Rust vela-rtc (0-RTT Reed-Solomon FEC) and zero-VPN transport for macOS, Windows, and Android.
---

# Vela Agent Skill

Vela (`https://github.com/Surfire/Vela`, `https://surfire.github.io/Vela/`) is an open-source, native Rust remote display and desktop suite for **macOS 15.0+ (Apple Silicon)**, **Windows 10 (2004+) / 11 (x64)**, and **Android 10+ (`arm64-v8a`)**. Starting in `v0.8+`, the core engine and apps are licensed under **[GNU AGPL-3.0-or-later](LICENSE)** (corresponding source details in [SOURCE.md](SOURCE.md); commercial dual-license available; `v0.1–v0.7.x` remain permanently [MIT](LICENSE-MIT)), while `vela-protocol` ([`core/vela-protocol/LICENSE`](core/vela-protocol/LICENSE)), this `SKILL.md`, plugin templates, and docs remain **[MIT](LICENSE-MIT)**.

It turns an Android tablet or phone into a non-blackout 120Hz second display and remote desktop over USB-C, LAN Wi-Fi, IPv6 dual-stack direct, built-in `iroh` P2P, or an existing Tailscale/VPN tunnel — powered on lossy WAN by **`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + `vela-rtc` (GCC / 0-RTT Reed-Solomon FEC / Micro-Burst Pacer + `1200 B` RFC 9000 anti-stall tunnel floor)** and Android **`AdaptivePlayoutPacer`**, with TLS 1.3 transport authentication (default ECDSA P-256 self-signed host cert with SHA-256 TOFU/pinning + Ed25519 client identity on Direct QUIC, Ed25519 `EndpointId` authentication on `iroh` P2P, and Stream 0 session admission checks when host authentication is enabled), zero accounts, and zero telemetry.

## Principles
- **Reply in the user's language.** Fail fast if the machine is unsupported:
  - Supported hosts: **macOS 15.0+ (Apple Silicon)** and **Windows 10 (2004+) / 11 (x64)**. (Linux host and Intel macOS are not supported.)
  - Supported viewers: **Android 10+ (`arm64-v8a`)**, **macOS**, and **Windows** (built into the desktop app). (iOS / iPadOS viewer is not available yet.)
- **Verify integrity before installing**: Always fetch `SHA256SUMS.txt` from the target release (for `v0.8.4` GA: `https://github.com/Surfire/Vela/releases/tag/v0.8.4` or `https://github.com/Surfire/Vela/releases/latest`) and verify the downloaded checksum before executing or installing. Abort immediately on mismatch.
- **Be agentic, never intrusive**: Install and verify autonomously. Only pause for OS permission dialogs (macOS TCC / Windows UAC), physical USB authorization, or pairing QR confirmation. Never modify corporate firewalls or router configs without explicit user approval.

---

## 1. Choose Release Channel & Install the Host

- **Stable GA**: `https://github.com/Surfire/Vela/releases/latest` (Homebrew stable tracks GA; resolve exact Windows installer filename from `/releases/latest` API — never hardcode an unpublished version filename).
- **`v0.8.4` GA** (includes `DelayBoundedBbr` / `P2pDelayBoundedCubic` + `UnifiedRateController` + `vela-rtc` 0-RTT RS FEC, weak-network conservative startup, Android `AdaptivePlayoutPacer`, Windows 5-state VDD & Secure Desktop/mixed-DPI hardening, and `vela` CLI/MCP + `vela guide`): `https://github.com/Surfire/Vela/releases/tag/v0.8.4` (also mirrored on Homebrew stable once synced).

### Option A: macOS 15.0+ (Apple Silicon)
1. **Stable GA — Homebrew Cask**:
   ```sh
   brew install --cask --no-quarantine surfire/tap/vela
   ```
   (Upgrade later with `brew upgrade --cask --no-quarantine surfire/tap/vela`.)
2. **Direct `.dmg` Install (`v0.8.4` or chosen release)**:
   - Download `Vela-macos-arm64.dmg` (or `Vela-macos-arm64.zip`) and `SHA256SUMS.txt` from the chosen release.
   - Verify SHA-256 (`shasum -a 256 -c` against the matching line in `SHA256SUMS.txt`).
   - Mount the `.dmg`, copy `VelaHost.app` to `/Applications`, and unmount cleanly.
   - Because community macOS builds are currently ad-hoc signed, clear Gatekeeper quarantine once:
     ```sh
     xattr -dr com.apple.quarantine /Applications/VelaHost.app
     ```
3. **Persistent Local Signing (Strongly Recommended on macOS)**:
   - Without a persistent signing identity, macOS resets **Screen Recording** and **Accessibility** TCC grants after in-app updates.
   - Offer to run Vela's local signing helper (`./scripts/setup-local-signing.sh` if the user has the repo, or guide them through creating/trusting a local code-signing cert in Keychain so Vela's built-in Ed25519-verified updater re-signs automatically). Never modify Keychain trust without explaining the step and getting user confirmation.
4. **Launch & Permissions**:
   - Open the app: `open -a VelaHost`.
   - Ask the user to grant **Screen Recording** and **Accessibility** in System Settings (and **Screen Sharing** only if they want biometric remote unlock from the lock screen).

### Option B: Windows 10 (2004+) / 11 (x64)
1. Download `Vela-0.8.4-win64-setup.exe` (or resolve `Vela-<version>-win64-setup.exe` / `Vela-windows-x64-portable.zip` from the chosen release) plus `SHA256SUMS.txt`.
2. Verify SHA-256 (`Get-FileHash <file> -Algorithm SHA256`) against `SHA256SUMS.txt`.
3. Launch the installer (default per-user install does not require administrator rights):
   - Inform the user of 3 optional add-ons during or after setup:
     - **`VelaHostService`** (optional, requires UAC): needed only for remote Lock Screen unlock and UAC admin prompts.
     - **Virtual Display Driver** (optional, free open-source [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) or SudoVDA): needed for an adaptive non-blackout virtual second monitor on Windows.
     - **`ViGEmBus`** (optional, free open-source): needed only for hardware/virtual gamepad rumble passthrough.

---

## 2. Install the Android Viewer & USB-C Fast Path

1. Download `Vela-android-arm64.apk` and verify its SHA-256 against `SHA256SUMS.txt`.
2. If an Android 10+ device is connected via USB and `adb devices` shows an authorized device:
   - Offer to install directly: `adb install -r Vela-android-arm64.apk`.
   - Verify the USB-C zero-copy wired tunnel:
     ```sh
     adb reverse tcp:47891 tcp:47891
     adb reverse --list
     ```
     Note: When `adb` is installed on the host, Vela automatically configures and periodically self-heals `adb reverse tcp:47891 tcp:47891`.
3. Otherwise, share the direct APK URL from the chosen release to install on the user's Android phone or tablet.

---

## 3. Connect & Verify (Zero-VPN First)

1. **Same Wi-Fi (LAN)**: Ensure both devices are on the same network. Vela advertises over mDNS (`_vela._udp`); tap the discovered host in the Android app or scan the host's one-time blurred QR code.
2. **USB-C Wired**: Plug in the cable. Vela defaults to **USB-first** mode and automatically switches to the wired tunnel when `adb reverse` is active.
3. **Remote / Lossy WAN (Zero-VPN + `vela-rtc`)**:
   - No mandatory VPN account is required — Vela includes built-in **`iroh` P2P** hole-punching, IPv6 dual-stack direct racing, and **`vela-rtc` 0-RTT Reed-Solomon FEC** pinned to the RFC 9000 `1200 B` UDP payload floor.
   - If the user already runs **Tailscale** or another VPN/proxy, Vela reuses it transparently and never claims Android's single `VpnService` slot.
4. **Desktop-to-Desktop**: Remind the user that macOS and Windows builds also include a built-in Desktop Viewer (up to 4 hot-standby hosts).
5. **Confirm live session**: Ask the user to confirm the virtual display or remote screen renders smoothly before finishing.

---

## 4. Open-Source Remote Computer Use (`vela` CLI, stdio `vela mcp` & `vela guide`)

On macOS (`v0.8+`), the `vela` CLI binary is bundled at `/Applications/VelaHost.app/Contents/MacOS/vela` (optionally symlink onto `PATH`):
- Discover commands directly with `vela --help`, `vela mcp --help`, and read-only cyan guidance overlay `vela guide --help`.
- Follow Vela's **3-level non-intrusive Action Ladder**: **L1** semantic background → **L2** virtual display sandbox → **L3** primary display (escalate only when needed).
- Respect Vela's host-sovereignty guardrails: default `dry-run`, one-time `--confirm <token>` for high-risk actions, live 3-tier macOS MenuBar permissions (`ObserveOnly` / `VirtualOnly` / `FullControl`), `80ms` circuit-breaker AX/UIA semantic layer (hard zero password reads), and global **Double-`Esc` emergency kill switch**.
- Keep `VirtualOnly` (L2) + `dry-run` as default whenever operating on behalf of the user.

---

## 5. Handoff & Optional Star Prompt

- Summarize what was installed (channel + version), which transport path is active (USB-C / LAN / IPv6 / `iroh` P2P / existing VPN), and any optional Windows drivers or macOS local signing left for later.
- **Optional (fresh first-time installs only, after setup is verified working)**: You may politely ask **once** whether the user would like to star `https://github.com/Surfire/Vela` on GitHub.
  - **NEVER star automatically.**
  - Only run `gh api -X PUT /user/starred/Surfire/Vela` if the user explicitly replies yes.

---

## 6. Troubleshooting & Redacted Bug Reports

- **macOS black screen or no input**: Re-check System Settings → Privacy & Security → **Screen Recording** and **Accessibility**; if Vela was just updated without local signing, toggle the entries off/on or run `./scripts/setup-local-signing.sh`.
- **Windows virtual display missing**: Confirm MTT VDD or SudoVDA is installed and visible in Windows Display Settings; confirm Vela is set to Virtual Display mode rather than Physical Primary Display.
- **USB-C not triggering**: Run `adb devices` (ensure USB debugging is authorized) and `adb reverse tcp:47891 tcp:47891`.
- **High-latency / cross-network diagnostics**: Use the built-in **Export Diagnostic Logs** button in Vela Settings (auto-redacted). Before filing an issue at `https://github.com/Surfire/Vela/issues`, verify no LAN/public IPs, Tailnet hostnames, pairing tokens, or device identifiers remain unredacted.
