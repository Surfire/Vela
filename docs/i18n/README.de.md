<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Das 120-Hz-Zweitdisplay & Zero-VPN-Remote-Desktop ohne schwarzen Bildschirm — selbst auf schlechten Netzen butterweich.**

*Keine Konten, keine Abos, kein verdunkelter Hauptmonitor. Verwandle jedes Smartphone, Tablet oder Notebook über USB-C, WLAN oder das offene Internet in ein gestochen scharfes Display — inklusive Open-Source-KI-Fernsteuerung, die in einem virtuellen Bildschirm arbeitet, ohne dir die Maus zu klauen.*

**[Website](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[Benchmarks](#verifizierte-benchmarks)** &nbsp;·&nbsp; **[Schnellstart](#schnellstart)** &nbsp;·&nbsp; **[Technik im Detail](#technik-im-detail)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)**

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

</div>

<br />

- **Sofortige Paketrettung ohne Wartezeit** — Andere Tools frieren bei Paketverlust ein und warten eine ganze Umlaufzeit. Vela rekonstruiert verlorene Pakete lokal in 0 ms (0-RTT-Fehlerkorrektur), damit selbst Überseestrecken flüssig bleiben und Text beim Stoppen sofort scharf ist.
- **120-Hz-Zweitdisplay ohne Blackout** — Per USB-C oder WLAN mit nativen 120 Hz und minimaler Latenz. Vela erstellt automatisch ein virtuelles Display im exakten Smartphone-/Tablet-Seitenverhältnis, dreht ohne schwarzen Bildschirm und holt alle Fenster beim Trennen zurück.
- **Für Smartphones & Tablets gemacht** — Mac-reife Mehrfinger-Gesten, direktes Tippen und Diktieren ohne Zwischenablage-Chaos, Gamepads mit Dual-Rumble und Entsperren per Fingerabdruck oder Gesicht.
- **Open-Source-KI-Fernsteuerung ohne Maus-Klau** — Antigravity, Claude Code oder Codex in einem Satz verbinden. Die KI arbeitet bevorzugt in einem eigenen virtuellen Bildschirm, blockiert Passwortfelder auf Hardware-Ebene und stoppt sofort per Doppel-`Esc`.

---

## Verifizierte Benchmarks

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 Benchmarks: 240ms + 2% Paketverlust Vergleich und verifizierte Profile" />
</picture>
</div>

<br />

### Verifizierte Messwerte von Vela v0.8

Reproduzierbar über [`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) und den öffentlichen GitHub-Actions-Lauf [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776).

| Szenario | Messwert | Hinweise |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s Soak** | **119.77 fps** / **120.0 fps** | 0% unrecovered · 47.3 Mbps · 11.8 ms max. Lücke · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% Drop |
| **Regionales WAN (`150ms + 1% Verlust`)** | **57.18 fps** | 0 unrecovered Frames |
| **Kontinental-WAN (`240ms + 2% Verlust`)** | **56.27 fps** | 0 unrecovered Frames |
| **Kontinental-WAN (`240ms + 3% Verlust`)** | **54.45 fps** | 0 unrecovered Frames |
| **Reales China↔LA Telecom IPv6** (~298–310ms RTT + Drosselung, 3.5 Mbps 720p60) | **47.81 fps** (**7,6×** ggü. 6.33 fps) | **157.8 ms** p50-Latenz (**203×** unter 32,044 ms) |
| **Cloud 60s 5.11% Verlust + 40–80ms Jitter Soak** | **2/2 PASS** | 3,272 Frames · `303.1 ms` max. Lücke (Run `50453302776`) |

### Referenzvergleich (`240ms + 2% Verlust` Kontinental-WAN)

| Tool | Gelieferte FPS (`240ms + 2%`) | Hinweise |
| :--- | :---: | :--- |
| **Vela v0.8 (`vela-rtc`, Chaos Proxy\*)** | **56.27 fps** | 0 unrecovered · plus **47.81 fps** China↔LA IPv6 & **120.0 fps** USB/LAN |
| **TailRemote v2.1†** | **53.2 fps** | 56.1 fps LAN (6.5% Drop) |
| **Moonlight + Sunshine†** | **49.3 fps** | Veröffentlichtes `rd-bench` |
| **Parsec†** | **45.8 fps** | 11 schwere Freezes |
| **RustDesk†** | **33.0 fps** | Veröffentlichtes `rd-bench` |
| **Windows RDP†** | **21.0 fps** | Veröffentlichtes `rd-bench` |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | Diashow bei Verlust |

> **Transparente Methodik:**  
> **\*** Vela `56.27 fps` (`240ms / 2%`) und `119.77 fps` (LAN) stammen aus real verschlüsseltem QUIC + H.264 über unseren Open-Source-Chaos-Proxy ([`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)); `47.81 fps` über eine reale ~300ms-China↔LA-Telecom-IPv6-Strecke.  
> **†** Konkurrenzwerte stammen aus TailRemotes veröffentlichten `rd-bench`-Live-Aufnahmen als transparenter Referenzwert. Ein ungeschnittenes Vergleichsvideo auf derselben Hardware entsteht mit `v0.8.0-rc.2+`.

---

## Vergleich im Alltag

| Kriterium | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **Schlechte Netze & Verlust** | 0 ms lokale Reparatur (**56.27 fps** @ 240ms/2%) | 53.2 fps (kein 0-RTT-FEC) | 45.8–49.3 fps (Parsec: 11 Freezes) | 11–33 fps (Diashow) |
| **Zugriff ohne VPN** | Kein VPN · P2P & IPv6 integriert, ohne Konto | Tailscale / VPN nötig | Moonlight: VPN/Ports; Parsec: Cloud | Cloud-Relays, Konten oder Self-Host |
| **Zweitdisplay ohne Blackout** | Passendes Seitenverhältnis, Hauptmonitor an, Auto-Rückkehr | Nur Headless-macOS | Oft schwarz / falsches Format (Warp kostenpflichtig) | Kein natives virtuelles Display |
| **120-Hz-USB-C-Kabelmodus** | Auto-Priorität (**120.0 fps**) | Nein | Kein Auto-USB-Modus | Nein |
| **Mobil-Tipp- & Touch-Gefühl** | Mac-Gesten, direktes Tippen, Rumble, Fingerabdruck | Nur Browser | Unhandliche Mobile-Eingabe | Verkleinerter Desktop, kein Rumble |
| **Open-Source-KI-Steuerung** | CLI + MCP integriert, Sandbox-Display, Doppel-`Esc` | Nur Install-Skript | Nein | Nein |
| **Preis & Privatsphäre** | Kostenlos · AGPL-3.0 + MIT · null Telemetrie | Kostenlos · AGPL-3.0 | Moonlight GPL · Parsec Freemium | Konten, Abos oder Bezahlwände |

- **Ehrliche Grenzen**: Noch kein iOS/iPadOS-Viewer und kein Linux-Host; Windows nutzt für virtuelle Displays kostenloses [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA und für Gamepad-Rumble `ViGEmBus`.

---

## Schnellstart

Lass deinen AI-Coding-Agent die Einrichtung übernehmen:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Downloads (404-sichere Kanäle)

Alle Pakete enthalten `SHA256SUMS.txt` sowie Ed25519-signierte Update-Manifeste (`*.json.sig`).

| Plattform | Voraussetzungen | **`v0.8.0-rc.1` Prerelease** *(live)* | **Stable-GA-Kanal** *(404-sicher vor GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Desktop Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Desktop Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Latest Stable Release-Seite`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Phone / Tablet / Fold) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS Gatekeeper & Berechtigungen**: Nach manuellem DMG-Kopieren einmalig `xattr -dr com.apple.quarantine /Applications/VelaHost.app` ausführen; `./scripts/setup-local-signing.sh` erhält Berechtigungen über Updates hinweg.

---

## Technik im Detail

Vertiefende Dokumentation unter [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md).

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 Architekturdiagramm" />
</picture>
</div>

<br />

- **Reines Rust `vela-rtc`**: **`DelayBoundedBbr`** (Direct QUIC `quinn`) / **`P2pDelayBoundedCubic`** (`iroh` P2P) + **`UnifiedRateController`** + **GCC** + **0-RTT Reed-Solomon FEC** + **`2.0 ms` Micro-Burst Pacer** + **IPv6 Dual-Stack** + RFC 9000 **`1200 B`** Floor (PMTUD aus); **`StreamPerFrame`** auf LAN/USB-C.
- **120 Hz Zero-Copy & Virtuelle Displays**: macOS **`CGVirtualDisplay`** (`60s` closed-GOP + Nachschärfung), Windows VDD + 10-bit HDR PQ (BT.2020), Android Zero-GC NDK **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`.
- **Eingabe, Peripherie & Biometrie**: Touchpad Gestures 2.0, **`rolling-sentinel`** CJK/Sprach-IME, Dual-Rumble-Gamepads (`ViGEmBus`), **`AndroidKeyStore`** + **`BiometricPrompt`**.
- **Open-Source Remote Computer Use (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: schreibgeschütztes Overlay (**`vela guide`**), **`80ms` AX/UIA-Schutzschalter** (keine Passwort-Auslesung), **3-stufige Aktionsleiter (L1/L2/L3)**, Standard-**`dry-run`** und **Doppel-`Esc`-Not-Aus**.

---

## Vela Pro Live *(Optionaler kommerzieller Begleiter · Vorschau)*

`Surfire/Vela` liefert den kompletten Open-Source-Kern. Der optionale Echtzeit-Sprach- und Vision-Copilot mit macOS-Notch-HUD wird separat auf [der Vela-Website](https://surfire.github.io/Vela/) angekündigt.

---

## Ebenfalls von Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Millisekunden-Festplattensuche, Open/Save Quick Switch, PDF-Markierungen & kostenlose Offline-KI für macOS & Windows in nativem Rust (MIT).

---

## Lizenz & Markenhinweis

- **Kern-Engine & Apps (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (zugehöriger Quellcode & Build-Hinweise in [SOURCE.md](../../SOURCE.md), inkl. **Commercial Dual-License**-Option).
- **Protokoll, Skills, Plugin-Vorlagen & Doku**: `vela-protocol` ([`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)), [`SKILL.md`](../../SKILL.md), Plugin-Vorlagen, Dokumentation und `v0.1–v0.7.x` bleiben dauerhaft **[MIT License](../../LICENSE-MIT)**.
- **Markenhinweis**: Open-Source-Lizenzen gelten nur für den Quellcode; der Name „Vela“ und offizielle Logos sind offiziellen Releases vorbehalten.
