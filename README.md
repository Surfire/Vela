<div align="center">

<br />

<img src="docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**The 120Hz zero-VPN second display & remote desktop that stays smooth even on bad networks.**

*No accounts, no subscriptions, no black screens. Turn any phone, tablet, or laptop into a crisp native display over USB-C, Wi-Fi, or the open internet — with built-in open-source AI remote control that runs in a virtual screen without stealing your mouse.*

**[Website](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[Benchmarks](#verified-benchmarks)** &nbsp;·&nbsp; **[Quick Start](#quick-start)** &nbsp;·&nbsp; **[Under the Hood](#under-the-hood)** &nbsp;·&nbsp; **[SKILL.md](SKILL.md)** &nbsp;·&nbsp; **[v0.8.4](https://github.com/Surfire/Vela/releases/tag/v0.8.4)**

<p>
  <a href="https://github.com/Surfire/Vela/releases/tag/v0.8.4"><img src="https://img.shields.io/github/v/release/Surfire/Vela?style=flat-square&color=0284c7&label=Release" alt="Latest Release" /></a>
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

</div>

<br />

- **Zero-Wait Packet Recovery** — Other tools freeze on packet loss and wait a full round-trip to re-send. Vela rebuilds lost packets locally in 0 ms (0-RTT error correction), keeping cross-continent links smooth and snapping text razor-sharp the instant you stop scrolling.
- **120Hz Non-Blackout Second Display** — Plug in USB-C or connect over Wi-Fi for native 120Hz with near-zero latency. Vela creates a crisp virtual screen matched to your phone or tablet aspect ratio, rotates cleanly without going black, and moves every window back when you disconnect.
- **Built for Phones & Tablets, Not Shrunk Desktops** — Mac-grade multi-finger touchpad gestures, direct Chinese and voice typing without overwriting your clipboard, hardware and virtual gamepads with dual-motor rumble, and one-tap fingerprint/face unlock for your computer.
- **Open-Source AI Remote Control, Without Stealing Your Mouse** — Connect Antigravity, Claude Code, or Codex in one sentence. AI works inside an isolated virtual screen first, supports read-only visual guidance rings, hardware-blocks password reads, and stops instantly on Double-`Esc`.

---

## Verified Benchmarks

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/benchmark-template-light.svg" />
  <img src="docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 Benchmarks: 240ms + 2% Loss WAN Comparison and Verified Profiles" />
</picture>
</div>

<br />

### Vela v0.8 Verified Measurements

Reproducible with [`scripts/run-vela-rtc-rdbench.py`](scripts/run-vela-rtc-rdbench.py) and public GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776).

| Scenario | Verified Result | Notes |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s Soak** | **119.77 fps** / **120.0 fps** | 0% unrecovered · 47.3 Mbps · 11.8 ms worst gap · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% drop |
| **Regional WAN (`150ms + 1% loss`)** | **57.18 fps** | 0 unrecovered frames |
| **Cross-Continent WAN (`240ms + 2% loss`)** | **56.27 fps** | 0 unrecovered frames |
| **Cross-Continent WAN (`240ms + 3% loss`)** | **54.45 fps** | 0 unrecovered frames |
| **Real China↔LA Telecom IPv6** (~298–310ms RTT + carrier QUIC throttling, 3.5 Mbps 720p60) | **47.81 fps** (**7.6×** vs legacy 6.33 fps) | **157.8 ms** p50 transport latency (**203×** lower than 32,044 ms) |
| **Cloud 60s 5.11% Loss + 40–80ms Jitter Soak** | **2/2 PASS** | 3,272 frames · `303.1 ms` worst gap (Run `50453302776`) |

### Reference Comparison (`240ms + 2% loss` Cross-Continent WAN)

| Tool | Delivered FPS (`240ms + 2%`) | Notes |
| :--- | :---: | :--- |
| **Vela v0.8 (`vela-rtc`, Chaos Proxy\*)** | **56.27 fps** | 0 unrecovered · plus **47.81 fps** real China↔LA IPv6 & **120.0 fps** USB/LAN |
| **TailRemote v2.1†** | **53.2 fps** | 56.1 fps LAN (6.5% drop) |
| **Moonlight + Sunshine†** | **49.3 fps** | Published `rd-bench` |
| **Parsec†** | **45.8 fps** | 11 major freezes |
| **RustDesk†** | **33.0 fps** | Published `rd-bench` |
| **Windows RDP†** | **21.0 fps** | Published `rd-bench` |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | Slideshow under packet loss |

> **Methodology Transparency:**  
> **\*** Vela `56.27 fps` (`240ms / 2%`) & `119.77 fps` (LAN) are measured with real encrypted QUIC + H.264 through our open-source Chaos Proxy ([`scripts/run-vela-rtc-rdbench.py`](scripts/run-vela-rtc-rdbench.py)); `47.81 fps` is measured over a real ~300ms China↔Los Angeles Telecom IPv6 link.  
> **†** Competitor figures are cited from TailRemote's published `rd-bench` live screen-capture results for transparent reference. The open-source same-machine shootout harness lives in [`benchmarks/vela-bench/`](benchmarks/vela-bench/), and anyone can reproduce our transport benchmarks today with `v0.8.4`.

---

## How Vela Compares

| What Matters | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **Bad networks & packet loss** | 0 ms local packet repair (**56.27 fps** @ 240ms/2%) | 53.2 fps — no 0-RTT FEC recovery | 45.8–49.3 fps — Parsec saw 11 major freezes | 11–33 fps — stalls into a slideshow |
| **Connecting from anywhere** | Zero VPN · direct P2P & IPv6, no accounts | Requires Tailscale / VPN | Moonlight needs VPN/ports; Parsec cloud broker | Cloud relays, accounts, or self-hosted servers |
| **Second display (no black screen)** | Matches phone/tablet ratio, main stays on, auto-return | Headless macOS only | Often blacks out / wrong ratio; paid Warp | No native adaptive virtual display |
| **120Hz wired USB-C mode** | Auto-priority (**120.0 fps**) | No | No auto USB-C mode | No |
| **Phone & tablet ergonomics** | Mac gestures, direct CJK/voice, dual-rumble, fingerprint unlock | Browser viewer only | Clunky mobile typing & touch | Shrunk desktop UI, no rumble |
| **Open-source AI remote control** | Built-in CLI + MCP, virtual screen sandbox, Double-`Esc` | Install script only | None | None |
| **Price, privacy & license** | Free · AGPL-3.0 + MIT Protocol · zero telemetry | Free · AGPL-3.0 | Moonlight GPL · Parsec freemium/paid | Accounts, subscriptions, or paywalls |

### Honest Limitations
- **No iOS / iPadOS viewer yet** — pick TailRemote (browser), Moonlight, RustDesk, or AnyDesk if you need iPad or iPhone today.
- **No Linux host yet** — hosts currently cover macOS 15+ (Apple Silicon) and Windows 10 (2004+) / 11 (x64).
- **Windows virtual display & rumble use free third-party drivers** — open-source [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) or SudoVDA for virtual screens, and `ViGEmBus` for gamepad rumble.
- **Ad-hoc community macOS builds** — manual upgrades may require granting Accessibility and screen recording access again.

---

## Quick Start

Ask your AI coding agent to install and verify it:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Download & Verification Guide

All release artifacts ship with `SHA256SUMS.txt`, license notices, corresponding source archive (`Vela-v0.8.4-src.tar.gz`), and Ed25519-signed update manifests (`*.json.sig`).

| Platform | Requirements | **`v0.8.4` GA** *(Direct Download)* | **Rolling Latest Channel** |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Desktop Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Desktop Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.4-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-0.8.4-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-windows-x64-portable.zip) | [`Latest Stable Release Page`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Phone / Tablet / Fold) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS installation and upgrade permissions**
> After dragging `VelaHost.app` into `/Applications` from `.dmg` (when not using Homebrew `--no-quarantine`), clear quarantine once:
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
>
> Community builds are ad-hoc signed. Upgrade when you have local access to the Mac. If Vela shows permissions as pending, open **System Settings → Privacy & Security** and grant the updated VelaHost **Accessibility** and **Screen & System Audio Recording**. If an enabled entry still does not work, remove the old entry in the affected list and add `/Applications/VelaHost.app` again. Quit and reopen Vela after granting access.
>
> For optional in-app updates with a persistent local signing identity, run `./scripts/setup-local-signing.sh` from a repository checkout on the Mac. The first switch to local signing may require granting access again.

**3 steps to connect:**
1. Launch **Vela** on macOS or Windows and grant Screen Recording / Accessibility (on Windows, optionally check `VelaHostService` for Lock Screen / UAC control, and install [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) or SudoVDA for an adaptive virtual display).
2. Install **`Vela-android-arm64.apk`** on your Android tablet or phone (or open the built-in Desktop Viewer on another Mac/Windows machine).
3. Tap your host on Wi-Fi (`_vela._udp`), plug in USB-C (auto-prioritized via `adb reverse tcp:47891 tcp:47891`), or scan the one-time blurred QR code to connect over the open internet.

---

## Under the Hood

Full engineering receipts for Rust developers and protocol reviewers — see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for deep dives.

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/architecture-zero-vpn-light.svg" />
  <img src="docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 vela-rtc, Zero-VPN Transport and Non-Intrusive Agent Action Ladder Architecture" />
</picture>
</div>

<br />

- **Pure-Rust `vela-rtc` Transport & Congestion Control**: Combines **`DelayBoundedBbr`** (BBRv1 + `O(1)` `DelayBoundState` on Direct QUIC `quinn`) / **`P2pDelayBoundedCubic`** (on `iroh` P2P), **`UnifiedRateController`**, closed-loop **GCC**, **0-RTT Reed-Solomon FEC**, and a **`2.0 ms` Micro-Burst Pacer** over **IPv6 dual-stack** — strictly pinning RFC 9000's **`1200 B` UDP payload floor** (PMTUD off) while keeping clean LAN/USB-C links on zero-overhead **`StreamPerFrame`**.
- **Native 120Hz Zero-Copy & Non-Blackout Virtual Displays**: `ScreenCaptureKit + VideoToolbox` with **`CGVirtualDisplay`** (2x HiDPI, **`60s` closed-GOP** + post-scroll settle sharpness boost) on macOS, `DXGI/WGC + NVENC / Media Foundation` (10-bit HDR PQ BT.2020) + stabilized VDD on Windows, and zero-GC NDK **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so` on Android.
- **Input Engine, Peripherals & Biometric Vault**: Touchpad Gestures 2.0 (edge-back safe), **`rolling-sentinel`** CJK/voice IME with zero clipboard pollution, dual-rumble Xbox/PS5/Switch Pro controllers (`ViGEmBus` on Windows), and lock-screen unlock backed by **`AndroidKeyStore`** + **`BiometricPrompt`** (zeroed immediately after send).
- **Open-Source Remote Computer Use (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: Bundled at `VelaHost.app/Contents/MacOS/vela` with read-only cyan guidance overlay (**`vela guide`**), **`80ms` circuit-breaker AX/UIA semantic tree** (hard zero password reads), **3-level Action Ladder** (**L1** semantic background → **L2** virtual display sandbox → **L3** primary display), default **`dry-run`** + `--confirm <token>` Safety Gate, and global **Double-`Esc` emergency kill switch**.

<details>
<summary><strong>Security, zero-trust mTLS & multi-path racing details</strong></summary>

- **Zero-trust transport**: Direct QUIC uses TLS 1.3 with a default **ECDSA P-256** self-signed host certificate (verified via SHA-256 **TOFU / fingerprint pinning**) and an **Ed25519** client certificate, while `iroh` P2P authenticates peers by **Ed25519 `EndpointId`**. When host authentication enforcement is enabled (default for persistent hosts), Stream 0 checks `AuthorizedClientsStore` or a single-use TTL-bounded `Hello.pairing_token` before admitting a session (unauthenticated peers rejected with QUIC `401`). Zero plaintext cloud relays.
- **Zero-VPN multi-path racing**: Happy Eyeballs races USB-C (`adb reverse`), LAN Wi-Fi (`_vela._udp`), IPv6 dual-stack direct endpoints, built-in `iroh` P2P, and any existing Tailscale/WireGuard/proxy tunnel — never hijacking Android's single `VpnService` slot.
- **Multi-host hot standby**: Pair up to 4 Mac/Windows hosts and swipe-switch without reconnecting; background hosts pause video encoding automatically.
- **Native Desktop-to-Desktop Viewer**: Built into both macOS (`VTDecompressionSession + IOSurface`, driverless Xbox One USB GIP) and Windows (`DXVA/D3D11`, `WASAPI`, 1:1 `WindowsNative` key passthrough).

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
python3 -B scripts/check-version-sync.py --strict
python3 -B scripts/check-design-tokens.py
python3 -B scripts/check-site-and-ui.py --require-node
./scripts/privacy-scan.sh
```

</details>

---

## Vela Pro Live *(Optional Commercial Companion — Preview)*

`Surfire/Vela` (this repo) includes the complete open-source 120Hz remote display, `vela-rtc` engine, zero-VPN transport, non-blackout virtual displays, hardware peripherals, and `vela` CLI/MCP base.

If you want a **real-time voice + vision desktop copilot** built on top of Vela — featuring a macOS Notch live HUD, cross-display spatial window orchestration, and hands-free mobile voice control running locally on Apple Silicon (or BYOK) — follow the upcoming **Vela Pro Live** preview on [the Vela website](https://surfire.github.io/Vela/).

---

## Also from Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Millisecond whole-disk file search, Open/Save Quick Switch, PDF highlight & free offline AI for macOS & Windows — native Rust (MIT).

---

## License & Trademark

- **Core Engine & Apps (`v0.8+`)**: Licensed under **[GNU AGPL-3.0-or-later](LICENSE)** (see **[SOURCE.md](SOURCE.md)** for corresponding source archives & build instructions and **[THIRD_PARTY.md](THIRD_PARTY.md)** for third-party notices), with a **Commercial Dual-License** available for proprietary embedding or closed-source commercial redistribution.
- **Protocol, Skills, Plugin Templates & Documentation**: `vela-protocol` ([`core/vela-protocol/LICENSE`](core/vela-protocol/LICENSE)), [`SKILL.md`](SKILL.md), plugin templates, and documentation remain under the **[MIT License](LICENSE-MIT)**.
- **Historical Releases (`v0.1–v0.7.x`)**: Permanently remain under the **[MIT License](LICENSE-MIT)** (non-retroactive).
- **Trademark Notice**: Open-source licenses apply to source code only and do not grant trademark rights. The **"Vela"** name and official logo assets (`docs/brand/`, `windows/assets/vela.ico`, `site/assets/brand/`) are reserved for official releases from `Surfire/Vela`. Third-party forks or commercial derivatives must use distinct names and branding.
