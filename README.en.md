<p align="center">
  <img src="docs/brand/vela-favicon.svg" width="68" alt="Vela Logo">
</p>

<h1 align="center">Vela</h1>

<p align="center">
  <strong>Turn your Android phone or tablet into a 120Hz native wireless display &amp; remote desktop for Mac and Windows.</strong><br>
  One shared Rust QUIC / iroh core wrapped in pure native OS shells for Apple Silicon macOS, Windows 11/10, and Android 10+—no black screen, no lock-out, instant portrait/landscape adaptation, 120Hz hardware streaming &amp; event-driven DXGI / 10-bit HDR PQ on Windows, Touchpad Gestures 2.0, cross-platform hardware &amp; virtual gamepads with rumble, universal CJK/voice IME, USB-C ADB auto-priority &amp; self-heal, unified Ed25519 mTLS 1.3, macOS/Windows Desktop-to-Desktop Viewers, and biometric remote unlock.
</p>

<p align="center">
  <a href="https://github.com/Surfire/Vela/releases/latest"><img src="https://img.shields.io/github/v/release/Surfire/Vela?style=flat-square&color=0c7c94&label=Release" alt="Latest Release"></a>
  <a href="https://github.com/Surfire/Vela/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Surfire/Vela/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status"></a>
  <img src="https://img.shields.io/badge/Platform-macOS_15%2B_%7C_Windows_11%2F10_x64_%7C_Android_10%2B-1e293b?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Stack-Rust_QUIC_%2B_Swift_6_%2B_Win32%2FDXGI_%2B_Kotlin-052028?style=flat-square" alt="Stack">
  <a href="#license-commercial-dual-licensing--trademark-notice"><img src="https://img.shields.io/badge/License-AGPL--3.0_%7C_MIT_Glue_%7C_Commercial-2d8a4e?style=flat-square" alt="AGPL-3.0 + MIT Glue + Commercial Dual-License"></a>
</p>

<p align="center">
  <a href="README.md">简体中文</a> ·
  <strong>English</strong> ·
  <a href="https://surfire.github.io/Vela/?lang=en">Website &amp; Teaser Film</a> ·
  <a href="docs/ARCHITECTURE.md">Architecture</a> ·
  <a href="docs/VERIFICATION_MATRIX.md">Verification Matrix</a> ·
  <a href="docs/RELEASING.md">Releasing</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

<p align="center">
  <a href="https://surfire.github.io/Vela/?lang=en#film">
    <img src="site/assets/video/poster-teaser.jpg" width="96%" alt="Vela — Fluid Remote Workspace (click to watch the 15s teaser film on the website)">
  </a>
</p>

| **120 Hz** · End-to-end hardware pipeline | **1.20 ms** · Measured LAN QUIC RTT | **1200 B** · RFC 9000 floor · PMTUD off | **$0 · AGPL-3.0** · Free for personal use |
| :---: | :---: | :---: | :---: |
| Zero-GC NDK decode + native AAudio | Windows 10-bit HDR PQ + flicker-free HEVC | LAN / USB / 5G IPv6 / Tailscale / iroh P2P | Mutual Ed25519 mTLS 1.3 + signed CDN updates |

---

## 30-Second Role-First Start (Choose Your Scenario First)

| Scenario | Controller → Host | Capabilities & Operating Conditions | Recommended Channel |
| :--- | :--- | :--- | :--- |
| **Phone → PC** | Android 10+ Phone → macOS / Windows | Non-intrusive adaptive virtual display, instant portrait/landscape switching, Mac-grade Touchpad Gestures 2.0 (preserving edge-back), hardware & on-screen virtual gamepads with rumble, universal CJK/voice IME, and biometric lock-screen unlock (Windows virtual display uses MTT VDD / SudoVDA, gamepads use ViGEmBus, unlock requires macOS Screen Sharing or Windows `VelaHostService`) | **Stable `v0.7.4` GA** |
| **Tablet as Wireless Display** | Android 10+ Tablet / Foldable → macOS / Windows | Keeps physical monitors bright while extending at 60/90/120Hz (subject to screen & link bandwidth), with Touchpad Gestures 2.0, trackpad/mouse capture, Xbox/PS5/Switch Pro gamepads, stylus pressure/tilt, and USB-C plug-in auto-switch (`adb reverse`) | **Stable `v0.7.4` GA** |
| **Desktop → Desktop Viewer** | macOS / Windows → macOS / Windows | Native **Desktop-to-Desktop Viewer** with up to 4 hot-standby hosts, zero-copy hardware decode, low-latency audio, bidirectional clipboard, automatic macOS keep-awake, driverless macOS Xbox One USB GIP gamepad passthrough, and live virtual ↔ physical display switching | **Stable `v0.7.4` GA (macOS & Windows built-in)** |

- **Release Channels**: [**Stable (`v0.7.4` GA)**](https://github.com/Surfire/Vela/releases/latest) ships both macOS and Windows Hosts + native Desktop Viewers, Android Touchpad Gestures 2.0, cross-platform hardware & virtual gamepads with rumble, USB-C ADB auto-priority/self-heal, universal CJK/voice IME, and unified Ed25519 identity; switch to the [**Prerelease / RC Channel**](https://github.com/Surfire/Vela/releases) in-app anytime for early-access builds.

| Workflow | What Vela Does Immediately |
| :--- | :--- |
| **1-Tap LAN Discovery & QR Pairing** | Automatic mDNS (`_vela._udp`) host discovery + privacy-masked one-time QR pairing, unified cross-transport Ed25519 identity, and instant multi-host switching across Macs and Windows PCs |
| **Wired USB-C Ultra-Low Latency** | Defaults to **Prefer USB** (plus **USB Only** & **Wireless First**) with plug-in auto-switch, 4 MiB bridge buffers, `<5ms` EOF fail-fast, and automatic host `adb reverse tcp:47891 tcp:47891` self-heal |
| **Off-LAN Access Without VPN Conflict** | Transparently reuses existing **Tailscale / FlClash TUN** setups and races built-in **iroh P2P** NAT traversal via Happy Eyeballs |
| **Non-Intrusive Virtual Display** | Dynamic virtual monitor on Mac (`CGVirtualDisplay`) and Windows (`MTT VDD` / `SudoVDA`); physical screens stay bright, rotation resizes in place, new windows follow, and disconnect returns windows idempotently |
| **Biometric Remote Unlock** | Unlocks sleeping Macs via pure-Rust Apple RFB 3.889 4096-bit DH (12-byte banner race) and locked Windows PCs via `VelaHostService` `SendSAS` + Winlogon hardware scancodes |
| **Universal CJK/Voice IME, Gestures 2.0 & Gamepads** | Rolling-sentinel + standard `updateSelection` echo works cleanly across Metasequoia, WeType, Sogou, Jovi, and Gboard (zero double-backspace or clipboard pollution), alongside 3 Touchpad Gestures 2.0 presets, Xbox/PS5/Switch Pro & virtual gamepads with rumble, and stylus tilt/pressure |

---

## Six Flagship Capabilities

### 01 · Non-Intrusive Virtual Displays & Instant Rotation (macOS + Windows)
- **macOS 15+ (Apple Silicon)**: Session-scoped 2x HiDPI `CGVirtualDisplay` (side-by-side placement or 1px diagonal corner isolation) with physical displays staying active; pulled windows return automatically on disconnect.
- **Windows 11 / 10 (x64)**: Pure-Rust Win32 host with 3-tier adaptive capture (`WGC → zero-copy DXGI Duplication → GDI`). When paired with an open-source Virtual Display Driver (**MTT VDD** / **SudoVDA** / Parsec VDD), Vela configures dynamic resolution, 120Hz refresh rate, CCD DPI scaling, and fast portrait↔landscape rotation matching macOS.
- **Cross-OS Active-Screen Window Following**: Newly opened desktop windows automatically follow onto the active virtual display after recent remote input, paired with live multi-monitor Mission Control thumbnails for 1-tap pull/return.

### 02 · True 120Hz Zero-Copy Decode & Flicker-Free Color Accuracy
- **Fluid Motion**: Hardware HEVC (8/10-bit, 60/90/120Hz) via `VideoToolbox` (`MaxFrameDelayCount=0`) on macOS and 3-slot GPU ring `NVENC` / Media Foundation with HLSL `FP16 → 10-bit HDR PQ (BT.2020)` (230+ fps on RTX 4070 Ti SUPER) on Windows, decoded directly onto `SurfaceView` via `dlopen` zero-GC Android NDK `AMediaCodec` with native `dlopen("libaaudio.so")` audio and `baseline.prof`.
- **Flicker-Free Color Accuracy & Lock-Screen Still Frames**: Active desktop sessions stream continuously over high-bitrate hardware HEVC (with calibrated BT.709 Studio-Range on Windows) for zero layer-swap flicker, while Winlogon lock-screen previews and Java fallback decoding automatically present crisp lossless still overlays (`BitmapOverlay`).

### 03 · Universal CJK/Voice IME, Touchpad Gestures 2.0 & Cross-Platform Gamepads
- **Universal Android IME Compatibility**: Rolling zero-width sentinel pool + standard `InputMethodManager.updateSelection(...)` selection echoes with 120Hz local composition preview work cleanly across Metasequoia (MSIME), WeType, Sogou, Jovi, and Gboard—eliminating dropped characters, broken empty-buffer backspaces, and voice-input first-backspace double deletes.
- **Direct UTF-16 Unicode Injection**: 3-tier macOS pipeline (`AXSelectedText → CGEventKeyboardSetUnicodeString → TransientType` atomic clipboard) and native Windows `SendInput(KEYEVENTF_UNICODE)` with terminal/IDE detection, Bracketed Paste (`\x1b[200~...\x1b[201~`), and terminal-safe voice preview capsules (never auto-appending Enter).
- **Touchpad Gestures 2.0, Gamepads & Stylus**: 3 switchable Mac-grade gesture presets preserving Android 10+ edge-back gestures; Xbox / PlayStation DualSense & DS4 / Switch Pro hardware controllers, driverless macOS Xbox One USB GIP passthrough, Android on-screen virtual gamepads with dual-motor rumble (Windows `ViGEmBus`); plus 120Hz delta cursors (`0x06`) and full `TOOL_TYPE_STYLUS` pressure/tilt/hover/eraser mapping.

### 04 · Biometric Lock-Screen Unlock (Mac & Windows)
- **macOS**: Built-in pure-Rust Apple RFB 3.8 / 3.889 (Security Type 30 4096-bit DH) with 30s display-wake assertion and zero-CPU keepalive so `screensharingd` never re-locks on handoff.
- **Windows**: Optional `VelaHostService` (`LocalSystem`) installed by the Windows installer invokes `sas.dll` `SendSAS`, switches into `WinSta0\Winlogon`, types credentials via hardware scancodes, and enables UAC/admin window control.
- **Hardware Credential Vault**: Optional saved passwords stay strictly inside `AndroidKeyStore` AES-256-GCM bound to `BiometricPrompt`, decrypted on demand and wiped from memory immediately after use.

### 05 · Multi-Path Transport: LAN / USB / Tailscale / iroh P2P
- Shared Rust `quinn` **QUIC Stream-per-Frame** + **Unreliable Datagrams (`0x05 FastInput` / `0x06 CursorPosition`)** transport with **ABR 2.0 (sliding-window `min-RTT` + BBR3 across direct & `iroh` P2P)**, `gop_id` epoch fencing (never silently resetting mid-GOP reference P-frames), and RFC 9000 `1200`-byte minimum UDP payload floor with PMTUD disabled (avoiding blackholes on 1280B IPv6/VPN tunnels; paths whose inner UDP budget drops below 1200B fall back to USB or `iroh` relay).
- Races LAN mDNS, USB-C `adb reverse`, Tailscale, and `iroh` P2P automatically via Happy Eyeballs—**never embedding a conflicting VPN that steals Android's single `VpnService` slot**.

### 06 · Multi-Host Management & Desktop-to-Desktop Productivity Loop
- Manage and switch between up to 4 paired Macs and Windows PCs (`VelaHostStore`) with **native Desktop-to-Desktop Viewers built into both macOS and Windows** — macOS via `VTDecompressionSession + IOSurface` (+ automatic keep-awake & driverless Xbox USB GIP), Windows via Media Foundation `DXVA/D3D11` zero-copy decode + WASAPI Opus/PCM16 + 1:1 `WindowsNative` keymap — plus per-device `WorkspaceProfileStore`.
- Includes low-latency system audio (macOS SCK / Windows WASAPI → native Android AAudio), opt-in bidirectional Virtual Mic (`0x08`), anti-loop clipboard sync, SHA-256-verified file transfer, Ed25519-signed Stable/RC updates with 3-tier CDN/mirror fallback, macOS persistent local signing (`setup-local-signing.sh` to preserve TCC permissions across updates), and unified Vela Design Language 2.0 (Abyssal Teal).

---

## Four Hard Privacy & OS Boundaries

1. **Zero-Trust Mutual Ed25519 mTLS 1.3**: TLS 1.3 verifies mutual Ed25519 certificates and Stream 0 enforces `AuthorizedClientsStore` + rotatable CSPRNG pairing tokens (rejecting unauthorized peers with QUIC `401`); all media, input, clipboard, and file streams travel end-to-end encrypted with zero plaintext relay servers.
2. **Hardware-Backed Unlock Vault**: Optional lock-screen credentials live strictly inside `AndroidKeyStore` AES-256-GCM + `BiometricPrompt` and are wiped from memory immediately after unlock.
3. **Zero Telemetry & Zero VPN Hijacking**: No accounts or analytics; coexists cleanly with FlClash, Tailscale, and WireGuard.
4. **Honest Single-Seat & 80ms Circuit Breaker**: Anchors focus arbitration to OS HID idle telemetry (`1.5s`) and runs all AX/UIA probes on a dedicated serial queue with an `80ms` timeout.

---

## Quick Install

Download verified binaries (with `SHA256SUMS.txt`) from [GitHub Releases](https://github.com/Surfire/Vela/releases/latest) or the [Vela Website](https://surfire.github.io/Vela/?lang=en):

### 1. macOS Host (Apple Silicon · macOS 15.0+)
- **Homebrew (Recommended)**:
  ```sh
  brew install --cask --no-quarantine surfire/tap/vela
  ```
  Upgrade with `brew upgrade --cask --no-quarantine surfire/tap/vela` (pass `--zap` on uninstall to clean local preferences). The in-repo template at [`packaging/homebrew/Casks/vela.rb`](packaging/homebrew/Casks/vela.rb) stays synced with [`Surfire/homebrew-tap`](https://github.com/Surfire/homebrew-tap) on release.
- **Manual DMG Install**: Download **`Vela-macos-arm64.dmg`** (or `.zip`), drag `VelaHost.app` into `/Applications`, and clear quarantine once for community ad-hoc builds:
  ```sh
  xattr -dr com.apple.quarantine /Applications/VelaHost.app
  ```
- **Keep macOS Permissions Across Updates (Optional)**: Run `./scripts/setup-local-signing.sh` once to create a persistent local signing certificate so in-app updates automatically re-sign and preserve **Screen Recording** and **Accessibility** grants.
- Open Vela from the menu bar and grant **Screen Recording** and **Accessibility** (optionally enable macOS **Screen Sharing** for biometric lock-screen unlock).

### 2. Windows Host & Desktop Viewer (Windows 11 / 10 2004+ · x64)
- **Installer (Recommended)**: Download **`Vela-0.7.4-win64-setup.exe`** from [GitHub Releases](https://github.com/Surfire/Vela/releases/latest) — per-user by default, with optional **`VelaHostService`** installation (for Winlogon unlock & UAC control) and a link to install the Virtual Display Driver.
- **Portable ZIP**: **`Vela-windows-x64-portable.zip`** — unzip and run with zero registry footprint.
- **Desktop-to-Desktop Viewer (Built into Stable GA)**: Open "Control Other PCs" in the sidebar, use the tray menu, or launch with `--viewer` to control up to 4 hot-standby Windows or macOS hosts.
- **Adaptive Virtual Display & Gamepads (Optional)**: Install [Virtual Display Driver (MTT VDD)](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) or SudoVDA for dynamic Mac-like virtual screens, and install `ViGEmBus` for cross-platform gamepad injection & rumble.

### 3. Android Client (Android 10+ · `arm64-v8a`)
1. Install **`Vela-android-arm64.apk`** on any Android 10+ phone, tablet, or foldable.
2. Tap a LAN-discovered computer or scan the host QR code to pair. Android defaults to **Prefer USB** (with plug-in auto-switch and **USB Only** mode); hosts with `adb` installed automatically configure and self-heal `adb reverse tcp:47891 tcp:47891` (only run manually if your host lacks `adb` on `PATH`).

---

## Build from Source & Docs

- **Verification Commands**: See [CONTRIBUTING.md](CONTRIBUTING.md) for full `core`, `macos`, `windows`, and `android` test & packaging commands.
- **Documentation**: [Website](https://surfire.github.io/Vela/?lang=en) · [Architecture](docs/ARCHITECTURE.md) · [Verification Matrix](docs/VERIFICATION_MATRIX.md) · [Releasing Guide](docs/RELEASING.md) · [Contributing](CONTRIBUTING.md) · [Security Policy](SECURITY.md) · [Third-Party Notices](THIRD_PARTY.md) · [Changelog](CHANGELOG.md)

## License, Commercial Dual-Licensing & Trademark Notice

Starting in **v0.8**, Vela uses a **Tiered Open-Core + Commercial Dual-License** model:

- **Core Engine & Apps (`Surfire/Vela` v0.8+)**: Licensed under **GNU AGPL-3.0-or-later** with a **Commercial Dual-License** option (RustDesk-style).
- **Protocol & Ecosystem Glue**: `vela-protocol`, Agent `SKILL.md`, plugin templates, and documentation remain under the **MIT License** for zero-friction third-party MCP, Agent, and tooling integrations.
- **`Vela-Pro` Commercial Edition**: Proprietary (**All Rights Reserved**).
- **Name & Official Icon (Trademark Notice)**: Open-source licenses apply to the source code and do not grant trademark or branding rights. The **Vela** name and official origami wing-sail icon/logo assets (`docs/brand/`, `windows/assets/vela.ico`, `site/assets/brand/`) are reserved for official releases published from `Surfire/Vela`. Third-party forks, redistributions, or commercial derivatives must use a distinct name and icon and must not imply official endorsement.
- Built with ♥ and **Gemini** ✨

### Why AGPL-3.0 Starting in v0.8?

1. **Historical versions remain unchanged**: `v0.1–v0.7.x` releases remain permanently under the **MIT License** and are never retroactively revoked.
2. **Zero impact on personal & self-hosted users**: Downloading, compiling, modifying, and running Vela for personal or self-hosted use remains **100% free with zero restrictions**.
3. **Sustainable open-source development**: Prevents closed-source rebranding/repackaging or proprietary paid relay SaaS clones that monetize `vela-rtc` and virtual display engineering without contributing back to the community.
4. **Clear Commercial Dual-Licensing**: Enterprises and OEMs needing closed-source integration or commercial redistribution have a straightforward commercial license path (following the proven RustDesk / Grafana model).
