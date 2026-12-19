<div align="center">

<br />

<img src="docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Turn your Android tablet or phone into a 120Hz non-blackout second display and zero-VPN remote desktop for macOS & Windows.**

*Pure-Rust `vela-rtc` (`DelayBoundedBbr` for Direct QUIC / `P2pDelayBoundedCubic` for `iroh` P2P + `UnifiedRateController` + GCC + 0-RTT Reed-Solomon FEC + Micro-Burst Pacer + IPv6 dual-stack) · Native 120Hz zero-copy on LAN / USB-C · Non-blackout adaptive virtual displays · `AdaptivePlayoutPacer` mobile smoothing · Open-source `vela` CLI / MCP (`vela guide` + L1/L2/L3 Action Ladder)*

**[Website](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[Benchmarks (`[PENDING_LIVE_RDBENCH]`)](#real-world-benchmarks-rd-bench)** &nbsp;·&nbsp; **[Architecture](docs/ARCHITECTURE.md)**

<p>
  <a href="https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1"><img src="https://img.shields.io/github/v/release/Surfire/Vela?include_prereleases&style=flat-square&color=0284c7&label=Release" alt="Latest Release" /></a>
  <a href="https://github.com/Surfire/Vela/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Surfire/Vela/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status" /></a>
  <img src="https://img.shields.io/badge/Host-macOS_15%2B_(Apple_Silicon)_%7C_Windows_10%2F11_x64-1e293b?style=flat-square" alt="Host Platforms" />
  <img src="https://img.shields.io/badge/Viewer-Android_10%2B_%7C_macOS_%7C_Windows-0f172a?style=flat-square" alt="Viewer Platforms" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-AGPL--3.0--or--later_%2B_MIT_Protocol-16a34a?style=flat-square" alt="AGPL-3.0-or-later + MIT Protocol" /></a>
</p>

<sub>
<b>English</b> ·
<a href="docs/i18n/README.zh-CN.md">简体中文</a> ·
<a href="docs/i18n/README.zh-TW.md">繁體中文</a> ·
<a href="docs/i18n/README.ja.md">日本語</a> ·
<a href="docs/i18n/README.ko.md">한국어</a> ·
<a href="docs/i18n/README.de.md">Deutsch</a> ·
<a href="docs/i18n/README.fr.md">Français</a> ·
<a href="docs/i18n/README.es.md">Español</a> ·
<a href="docs/i18n/README.pt-BR.md">Português</a>
</sub>

<br /><br />

<!--
  [MEDIA SLOT — REPLACE WITH LIVE 20s TWO-CUT SHOOTOUT RECORDING BEFORE v0.8.0 GA]
  Drop the 20-second real-hardware recording here (16:9 MP4/GIF, NO concept animation).
  Cut 1 (00–08s): Same-machine, same-network split-screen under high-loss WAN showing
  0-RTT Reed-Solomon FEC smoothness + instant post-scroll text crispness.
  Cut 2 (08–20s): Native 120Hz zero-copy non-blackout virtual display rotation, native
  mobile touch & IME, plus final 4s restrained Vela Pro Live HUD preview (Branch B).
-->
> **[Demo Video Slot — 20s Real-Hardware Two-Cut Shootout (`[TBD: docs/assets/demo-20s.mp4]`)]**  
> *Cut 1: Same-machine high-loss WAN split-screen (`[PENDING_LIVE_RDBENCH]`) with 0-RTT Reed-Solomon FEC + instant post-scroll crisp text · Cut 2: 120Hz zero-copy non-blackout virtual display rotation, native mobile touch/IME, biometric unlock, and a 4s Vela Pro Live preview.*

</div>

<br />

> Most remote desktop tools force an awkward trade-off: stall for a full 240 ms round-trip whenever a single UDP packet drops on cross-continent WAN, black out your physical monitor when extending to a tablet, force a separate VPN mesh just to reach home, or settle for browser-level latency and broken CJK/voice input.
>
> **Vela is a native Rust remote display and desktop suite with zero accounts, zero telemetry, and no mandatory VPN.** On LAN and USB-C it runs zero-copy at up to 120Hz while your physical display stays on; on lossy 5G and cross-continent links, its pure-Rust **`vela-rtc`** stack (**`DelayBoundedBbr`** on Direct QUIC / **`P2pDelayBoundedCubic`** on `iroh` P2P + `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + Micro-Burst Pacer + IPv6 dual-stack) pinned to an RFC 9000 **`1200 B` anti-stall tunnel floor** recovers lost packets locally in 0 ms.

---

## Quick Start

Ask your AI coding agent to install and verify it:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Download & Anti-404 Channel Guide

All release artifacts ship with `SHA256SUMS.txt` and Ed25519-signed update manifests (`*.json.sig`).

<!--
  ANTI-404 RELEASE LINK POLICY (PRE-GA vs GA CUTOVER):
  - Pre-GA (before v0.8.0 GA tag is published): NEVER point directly to a not-yet-published
    v0.8.0 filename. Keep Stable pointing to /releases/latest (which resolves safely to the
    current GA release page) and link explicitly to verified live v0.8.0-rc.1 assets below.
  - GA Cutover (once v0.8.0 GA tag is live): promote GA direct asset links and remove the
    prerelease notice on Homebrew stable.
-->

| Platform | Requirements | **`v0.8.0-rc.1` Prerelease** *(Live Now — includes `vela-rtc` & `vela` CLI/MCP)* | **Stable GA Channel** *(Pre-GA safe; GA cutover slot)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Desktop Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Desktop Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Latest Stable Release Page`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Phone / Tablet / Fold) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS Gatekeeper & Persistent Permissions Note:**  
> Community macOS builds are currently ad-hoc signed. After dragging `VelaHost.app` into `/Applications` from `.dmg` (when not using Homebrew `--no-quarantine`), clear quarantine once:
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> To keep **Screen Recording** and **Accessibility** intact across in-app updates, run `./scripts/setup-local-signing.sh` once to create a persistent local signing identity on your Mac — future updates automatically re-sign with it.

**3 steps to connect:**
1. Launch **Vela** on macOS or Windows and grant Screen Recording / Accessibility (on Windows, optionally check `VelaHostService` for Lock Screen / UAC control, and install open-source [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) or SudoVDA for an adaptive virtual display).
2. Install **`Vela-android-arm64.apk`** on your Android tablet or phone (or open the built-in Desktop Viewer on another Mac/Windows machine).
3. Tap your host over LAN auto-discovery (`_vela._udp`), plug in USB-C (auto-prioritized via `adb reverse tcp:47891 tcp:47891`), or scan the one-time blurred QR code to pair over built-in `iroh` P2P / IPv6 dual-stack direct / your existing Tailscale tunnel.

---

## Architecture: `vela-rtc`, Zero-VPN Transport & Open-Source Remote Computer Use

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-zero-vpn-light.svg" />
  <img src="docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 vela-rtc, Zero-VPN Transport and Non-Intrusive Agent Action Ladder Architecture" />
</picture>
</div>

<br />

- **Pure-Rust `vela-rtc` Adaptive Real-Time Media Engine**: Combines **`DelayBoundedBbr`** (BBRv1 + `O(1)` `DelayBoundState` on Direct QUIC `quinn`) / **`P2pDelayBoundedCubic`** (on `iroh` P2P), **`UnifiedRateController`**, closed-loop **GCC**, **0-RTT Reed-Solomon FEC**, and a smooth **`2.0 ms` Micro-Burst Pacer** over **IPv6 dual-stack**. On lossy 5G and cross-continent WAN, dropped shards are reconstructed locally in 0 ms without waiting a full 240 ms RTT retransmission — while strictly pinning RFC 9000's **`1200 B` UDP payload floor** (PMTUD off) and keeping clean LAN/USB-C links on zero-overhead `StreamPerFrame`.
- **Native 120Hz Zero-Copy & Non-Blackout Virtual Displays**: `ScreenCaptureKit + VideoToolbox` (`60s` closed-GOP + post-scroll settle sharpness boost) on macOS, `DXGI/WGC + NVENC / Media Foundation` (10-bit HDR PQ BT.2020) on Windows, and zero-GC NDK `AMediaCodec` + native `libaaudio.so` on Android. Your physical monitor stays lit and undisturbed (`CGVirtualDisplay` 2x HiDPI on macOS / stabilized VDD on Windows), returning every window cleanly on disconnect.
- **Mobile WAN Smoothing & Interaction Polish (`AdaptivePlayoutPacer`)**: Zero-allocation **`AdaptivePlayoutPacer`** passes LAN frames through with zero delay (`<4 ms` jitter) and smoothly schedules lossy-WAN frames on Android; paired with jitter-free soft-keyboard pointer tracking, instant background-to-foreground resume, smooth portrait/landscape rotation transitions, Mac-grade Touchpad Gestures 2.0, zero-drop CJK/voice IME, dual-rumble gamepads, and hardware-backed biometric unlock.
- **Open-Source Remote Computer Use Foundation (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: Bundled at `VelaHost.app/Contents/MacOS/vela` with 1-RTT hybrid Snapshot + **`80ms` circuit-breaker AX/UIA semantic tree** (hard zero password reads), read-only cyan guidance overlay (**`vela guide`**), **3-level non-intrusive Action Ladder** (**L1** semantic background → **L2** virtual display sandbox → **L3** primary display), default `dry-run` + `--confirm <token>` Safety Gate, live 3-tier macOS MenuBar permissions, and global **Double-`Esc` emergency kill switch**.

<details>
<summary><strong>Under the hood: security, zero-trust mTLS & system guardrails</strong></summary>

- **Zero-trust transport**: Mutual Ed25519 mTLS 1.3 on every session; Stream 0 checks `AuthorizedClientsStore` with one-time pairing token rotation (unauthenticated peers rejected with QUIC `401`). Zero plaintext cloud relays.
- **Zero-VPN multi-path racing**: Happy Eyeballs races USB-C (`adb reverse`), LAN Wi-Fi (`_vela._udp`), IPv6 dual-stack direct endpoints, built-in `iroh` P2P, and any existing Tailscale/WireGuard/proxy tunnel — never hijacking Android's single `VpnService` slot.
- **Multi-host hot standby**: Pair up to 4 Mac/Windows hosts and swipe-switch without reconnecting; background hosts pause video encoding automatically.
- **On-device biometric vault**: Optional lock-screen credentials stay inside `AndroidKeyStore` bound to `BiometricPrompt`, decrypted on demand and zeroized immediately after send.
- **Native Desktop-to-Desktop Viewer**: Built into both macOS (`VTDecompressionSession + IOSurface`, driverless Xbox One USB GIP) and Windows (`DXVA/D3D11`, `WASAPI`, 1:1 `WindowsNative` key passthrough).

</details>

---

## How Vela Compares

Every remote desktop architecture makes real trade-offs. Here is where **Vela v0.8** stands on verified capabilities — including what it does **not** do yet:

| Capability | **Vela v0.8 (AGPL-3.0 + MIT Protocol)** | TailRemote v2.1 (AGPL) | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Lossy WAN Recovery** | **`DelayBoundedBbr`** (Direct QUIC) / **`P2pDelayBoundedCubic`** (`iroh` P2P) + `UnifiedRateController` + **`vela-rtc`** (GCC / **0-RTT RS FEC** / Micro-Burst Pacer) | Custom C WebRTC (`TailRTC`) | UDP RTP / FEC (LAN-first) | Proprietary BUD | TCP / UDP / Relay | Proprietary DeskRT |
| **Zero-VPN Remote Access** | Built-in `iroh` P2P + IPv6 dual-stack + LAN | Requires Tailscale / VPN | Manual port / VPN | Cloud broker | Self-host / relay | Cloud relay |
| **Non-Blackout Virtual Display** | macOS native + Win VDD (auto return) | Headless macOS | 3rd-party VDD | Paid (Warp) | Limited | No |
| **USB-C Wired Low-Latency Mode** | Auto-priority (`adb reverse`) | No | Manual tether | No | No | No |
| **10-bit HDR PQ & Post-Scroll Sharpness** | Win 10-bit HDR + macOS settle boost + 4:4:4 static | No HDR | Yes | Paid (Warp) | No | Partial |
| **Native 120Hz Mobile + Playout Smoothing** | Android NDK + `AdaptivePlayoutPacer` + IME + Rumble | Browser viewer only | Native client + Rumble | Android beta | Native client (no rumble) | Native client |
| **Biometric Lock-Screen Unlock** | Mac RFB 3.889 + Win `SendSAS` | Optional remote unlock | No | Paid / Service | Unattended pwd | Unattended pwd |
| **Open-Source Agent CLI / MCP** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 + Double-`Esc` | `SKILL.md` install only | No | No | No | No |
| **iOS / iPadOS Viewer** | **Not yet** | Any browser | Yes | No | Yes | Yes |
| **Pricing & Telemetry** | Free · AGPL-3.0 (+ Commercial Dual-License) · Zero telemetry | Free · AGPL-3.0 | Free · GPL | Freemium / Sub | Open-core / Sub | Commercial Sub |

### Current Limitations (Honest Scope)
- **No iOS / iPadOS viewer yet**: Today Vela supports Android 10+ mobile/tablet viewers and native macOS/Windows desktop viewers.
- **No Linux host yet**: Hosts currently cover macOS 15+ (Apple Silicon) and Windows 10/11 (x64).
- **Windows virtual display & rumble require free third-party drivers**: Adaptive virtual displays on Windows use open-source [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) or SudoVDA; gamepad rumble uses `ViGEmBus`.
- **Same-methodology live `rd-bench` shootout pending**: Controlled transport-layer checks exist in CI, but cross-app FPS/freeze/SSIM cells below remain strictly `[PENDING_LIVE_RDBENCH]` until back-to-back live screen-capture runs on identical hardware are published with raw recordings and checksums.

---

## Real-World Benchmarks (`rd-bench`)

We follow a strict **same-methodology rule**: no pre-encoded transport simulation numbers are mixed into cross-app comparison tables. All cross-competitor metrics below remain **`[PENDING_LIVE_RDBENCH]`** until Vela v0.8, TailRemote v2.1, RustDesk, AnyDesk, and Parsec are recorded back-to-back on the same Mac, same receiver, and same network using unmodified [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark), accompanied by raw 40 Mbps recordings and `SHA256SUMS.txt`.

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/benchmark-template-light.svg" />
  <img src="docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 Verified Capabilities and PENDING_LIVE_RDBENCH Benchmark Slots" />
</picture>
</div>

<details>
<summary><strong>Same-machine <code>rd-bench</code> capture matrix (<code>[PENDING_LIVE_RDBENCH]</code>)</strong></summary>

| Profile | Network Condition | Vela v0.8 (`vela-rtc`) | TailRemote v2.1 | RustDesk | AnyDesk | Parsec | Raw Artifacts |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :--- |
| **LAN 120Hz / USB-C** | `0% loss`, native decode | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` |
| **Mobile 5G WAN** | `60ms ± 20ms, 0.5% loss` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` |
| **Regional WAN** | `150ms RTT, 1% loss` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` |
| **Cross-Continent WAN** | `240ms RTT, 2–3% loss` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` | `[PENDING_LIVE_RDBENCH]` |

</details>

---

## Build from Source

<details>
<summary><strong>Build & test commands (Rust workspace, macOS Swift 6, Windows x64, Android NDK)</strong></summary>

```sh
# 1. Shared Rust core (protocol / QUIC / vela-rtc / iroh / Apple RFB / FFI)
cargo fmt --manifest-path core/Cargo.toml --all --check
cargo clippy --manifest-path core/Cargo.toml --workspace --locked --all-targets -- -D warnings
cargo test --manifest-path core/Cargo.toml --locked --workspace

# 2. macOS Host (Apple Silicon)
./scripts/build-rust-macos.sh
(cd macos && swift test)

# 3. Windows Host (Windows 10/11 x64 PowerShell)
cargo fmt --manifest-path windows/Cargo.toml --check
cargo clippy --manifest-path windows/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path windows/Cargo.toml --locked

# 4. Android Client (JDK 17 + Android NDK)
./scripts/build-rust-android.sh
(cd android && ./gradlew :app:testDebugUnitTest :app:assembleRelease)

# 5. Consistency & privacy checks
python3 -B scripts/check-version-sync.py
./scripts/privacy-scan.sh
```

</details>

---

## Vela Pro Live *(Optional Commercial Companion — Preview)*

`Surfire/Vela` (this repo) includes the full open-source 120Hz remote display, pure-Rust `vela-rtc` engine, zero-VPN transport, non-blackout virtual displays, hardware peripherals, and `vela` CLI/MCP base.

If you want a **real-time voice + vision desktop copilot** built on top of Vela — featuring a macOS Notch live HUD, cross-display spatial window orchestration, and hands-free mobile voice control running locally on Apple Silicon (or BYOK) — follow the upcoming **Vela Pro Live** preview on [the Vela website](https://surfire.github.io/Vela/) *(early-access link: `[TBD: URL]`)*.

---

## Also from Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Millisecond whole-disk file search, Open/Save Quick Switch, PDF highlight & free offline AI for macOS & Windows — native Rust (MIT).

---

## License & Trademark

- **Core Engine & Apps (`v0.8+`)**: Licensed under **[GNU AGPL-3.0-or-later](LICENSE)**, with a **Commercial Dual-License** available for proprietary embedding or closed-source commercial redistribution.
- **Protocol, Skills & Documentation**: `vela-protocol`, `SKILL.md`, and documentation remain under the **MIT License**.
- **Historical Releases (`v0.1–v0.7.x`)**: Permanently remain under the **MIT License** (non-retroactive).
- **Trademark Notice**: Open-source licenses apply to source code only and do not grant trademark rights. The **"Vela"** name and official logo assets (`docs/brand/`, `windows/assets/vela.ico`, `site/assets/brand/`) are reserved for official releases from `Surfire/Vela`. Third-party forks or commercial derivatives must use distinct names and branding.
