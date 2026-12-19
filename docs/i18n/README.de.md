<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Verwandle dein Android-Tablet oder Smartphone in ein 120-Hz-Zweitdisplay ohne verdunkelten Hauptbildschirm und einen Zero-VPN-Remote-Desktop für macOS & Windows.**

*Reines Rust `vela-rtc` (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + 0-RTT Reed-Solomon FEC + Smooth Pacer + IPv6 Dual-Stack) · Natives 120-Hz-Zero-Copy über LAN / USB-C · Virtuelles Display ohne Blackout · `AdaptivePlayoutPacer` · Open-Source `vela` CLI / MCP (`vela guide` + L1/L2/L3-Aktionsleiter)*

**[Website](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[Benchmarks](#reale-benchmarks-rd-bench)** &nbsp;·&nbsp; **[Architektur](../../docs/ARCHITECTURE.md)**

<p>
  <a href="https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1"><img src="https://img.shields.io/github/v/release/Surfire/Vela?include_prereleases&style=flat-square&color=0284c7&label=Release" alt="Latest Release" /></a>
  <a href="https://github.com/Surfire/Vela/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Surfire/Vela/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status" /></a>
  <img src="https://img.shields.io/badge/Host-macOS_15%2B_(Apple_Silicon)_%7C_Windows_10%2F11_x64-1e293b?style=flat-square" alt="Host Platforms" />
  <img src="https://img.shields.io/badge/Viewer-Android_10%2B_%7C_macOS_%7C_Windows-0f172a?style=flat-square" alt="Viewer Platforms" />
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/License-AGPL--3.0--or--later_%2B_MIT_Protocol-16a34a?style=flat-square" alt="AGPL-3.0-or-later + MIT Protocol" /></a>
</p>

<sub>
<a href="../../README.md">English</a> ·
<a href="README.zh-CN.md">简体中文</a> ·
<a href="README.zh-TW.md">繁體中文</a> ·
<a href="README.ja.md">日本語</a> ·
<a href="README.ko.md">한국어</a> ·
<b>Deutsch</b> ·
<a href="README.fr.md">Français</a> ·
<a href="README.es.md">Español</a> ·
<a href="README.pt-BR.md">Português</a>
</sub>

<!-- UPCOMING_DEMO_20S_SLOT: 20-Sek.-Echtgeräte-Demo (docs/assets/demo-20s.mp4). Cut 1: Split-Screen auf identischem Mac und WAN mit Paketverlust (0-RTT Reed-Solomon FEC + gestochen scharfer Text nach dem Scrollen). Cut 2: 120-Hz-Zero-Copy-Zweitdisplay ohne Blackout, flüssige Rotation, natives Touch/IME, biometrisches Entsperren und 4-Sek.-Vorschau auf Vela Pro Live. -->

</div>

<br />

> Die meisten Remote-Desktop-Tools verlangen schmerzhafte Kompromisse: 240 ms Standbild bei jedem verlorenen UDP-Paket über Kontinente, ein schwarzer Hauptmonitor bei der Tablet-Erweiterung oder ein verpflichtendes VPN-Mesh.
>
> **Vela ist eine native Rust-Remote-Display- und Desktop-Suite — ohne Konten, ohne Telemetrie und ohne VPN-Zwang.** Über LAN und USB-C läuft Vela mit bis zu 120 Hz Zero-Copy, während dein Hauptmonitor eingeschaltet bleibt; auf verlustbehafteten 5G- und WAN-Strecken rekonstruiert **`vela-rtc`** (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + Smooth Pacer + IPv6 Dual-Stack, RFC 9000 **`1200-B`-Tunnel-Floor**) verlorene Pakete lokal in 0 ms.

---

## Schnellstart

Lass deinen AI-Coding-Agent die Einrichtung übernehmen:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Downloads (404-sichere Kanalübersicht)

Alle Pakete enthalten `SHA256SUMS.txt` sowie Ed25519-signierte Update-Manifeste (`*.json.sig`).

| Plattform | Voraussetzungen | **`v0.8.0-rc.1` Prerelease** *(jetzt verfügbar — inkl. `vela-rtc` & `vela` CLI/MCP)* | **Stable-GA-Kanal** *(404-sicher vor GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Desktop Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Desktop Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Latest Stable Release-Seite`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Phone / Tablet / Fold) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS Gatekeeper & dauerhafte Berechtigungen**:  
> Community-Builds für macOS sind derzeit Ad-hoc-signiert. Nach dem Kopieren von `VelaHost.app` nach `/Applications` einmalig ausführen:
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> Um Bildschirmaufnahme- und Bedienungshilfen-Rechte über In-App-Updates hinweg zu behalten, einmalig `./scripts/setup-local-signing.sh` ausführen.

---

## Architektur: `vela-rtc`, Zero-VPN & Open-Source Remote Computer Use

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 Architekturdiagramm" />
</picture>
</div>

<br />

- **Reines Rust `vela-rtc`**: `DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + Smooth Micro-Burst Pacer + **IPv6 Dual-Stack** + RFC 9000 `1200-B`-Floor (PMTUD aus), während LAN/USB-C ohne Overhead auf `StreamPerFrame` bleiben.
- **120 Hz Zero-Copy & Virtuelles Zweitdisplay**: macOS `CGVirtualDisplay` (`60s` Closed-GOP + Nachschärfung nach Scroll-Stopp), stabilisiertes Windows VDD + 10-bit HDR PQ, Android Zero-GC NDK + **`AdaptivePlayoutPacer`** (flüssige Rotation, schnelle Hintergrund-Wiederherstellung, Dual-Rumble-Gamepads, biometrisches Entsperren).
- **Open-Source Remote Computer Use (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: schreibgeschütztes Cyan-Overlay (**`vela guide`**), 80-ms-AX/UIA-Schutzschalter (keine Passwort-Auslesung), **3-stufige nicht-intrusive Aktionsleiter (L1 semantisch im Hintergrund / L2 virtuelle Display-Sandbox / L3 Hauptbildschirm)**, Standard-`dry-run` und globaler **Doppel-`Esc`-Not-Aus**.

---

## Vergleich & aktuelle Einschränkungen

| Funktion | **Vela v0.8 (AGPL-3.0 + MIT-Protokoll)** | TailRemote v2.1 | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **WAN-Paketverlust-Recovery** | **`vela-rtc`** (0-RTT RS FEC + GCC + Pacer) | Eigenes C-WebRTC | UDP RTP/FEC | Proprietär BUD | TCP / UDP / Relay | Proprietär DeskRT |
| **Zero-VPN-Fernzugriff** | Eingebautes `iroh` P2P + IPv6 Dual-Stack | Benötigt Tailscale | Manuell / VPN | Cloud-Broker | Self-Host / Relay | Cloud-Relay |
| **Virtuelles Display ohne Blackout** | macOS nativ + Win VDD (Auto-Rückführung) | Headless macOS | Drittanbieter-VDD | Kostenpflichtig (Warp) | Begrenzt | Nein |
| **USB-C-Kabelmodus** | Auto-Priorität (`adb reverse`) | Nein | Manuell | Nein | Nein | Nein |
| **120 Hz Mobile + Rumble** | Android NDK + `AdaptivePlayoutPacer` + Rumble | Nur Browser | Nativ + Rumble | Android Beta | Nativ (kein Rumble) | Nativ |
| **Agent CLI / MCP Sandbox** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 | Nur `SKILL.md` | Nein | Nein | Nein | Nein |
| **iOS / iPadOS Viewer** | **Noch nicht** | Jeder Browser | Ja | Nein | Ja | Ja |

- **Ehrliche Grenzen**: Noch kein iOS/iPadOS-Viewer und kein Linux-Host; Windows benötigt für virtuelle Displays kostenloses MTT VDD / SudoVDA und für Gamepad-Rumble `ViGEmBus`.

---

## Reale Benchmarks (`rd-bench`)

Aus Prinzip der **Methodengleichheit** mischen wir keine vorab kodierten Transportsimulationen oder geschätzten Zahlen in Vergleichstabellen. Live-Bildschirmaufnahmen auf identischer Hardware und identischem Netzwerk mit unverändertem [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) (**Vela v0.8** vs. **TailRemote v2.1**, **Moonlight**, **Parsec**, **RustDesk** und **AnyDesk**) werden derzeit erstellt und samt 40-Mbps-Rohaufnahmen, vollständigen Reproduktionsbefehlen und `SHA256SUMS.txt` veröffentlicht.

<!-- UPCOMING_RDBENCH_SVG_SLOT: Nach Veröffentlichung der Live-Messdaten docs/assets/benchmark-template-{dark,light}.svg wieder einblenden
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 Vergleich und rd-bench Slots" />
</picture>
</div>
-->

---

## Vela Pro Live *(Optionaler kommerzieller Begleiter · Vorschau)*

`Surfire/Vela` bietet den kompletten Open-Source-Kern inkl. 120-Hz-Zweitdisplay, `vela-rtc`, Zero-VPN und `vela` CLI/MCP. Wer zusätzlich einen lokalen Echtzeit-Sprach- und Vision-Copilot auf Apple Silicon (oder BYOK) mit macOS-Notch-HUD sucht, findet die Vorschau auf **Vela Pro Live** auf [der Vela-Website](https://surfire.github.io/Vela/) *(Early-Access-Hinweise werden dort veröffentlicht)*.

---

## Ebenfalls von Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Millisekunden-Festplattensuche, Open/Save Quick Switch, PDF-Markierungen & kostenlose Offline-KI für macOS & Windows in nativem Rust (MIT).

---

## Lizenz & Markenhinweis

- **Kern-Engine & Apps (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (inkl. **Commercial Dual-License**-Option).
- **Protokoll, Skills & Doku**: `vela-protocol`, `SKILL.md` und Dokumentation bleiben **MIT License**; historische Releases (`v0.1–v0.7.x`) bleiben dauerhaft **MIT License**.
- **Markenhinweis**: Open-Source-Lizenzen gelten nur für den Quellcode; der Name „Vela“ und offizielle Logos sind offiziellen Releases vorbehalten.
