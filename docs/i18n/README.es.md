<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Convierte tu tablet o teléfono Android en un segundo monitor de 120 Hz sin apagar la pantalla principal y en un escritorio remoto sin VPN para macOS y Windows.**

*Motor Rust puro `vela-rtc` (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + FEC Reed-Solomon 0-RTT + Pacer suave + IPv6 doble pila) · 120 Hz nativo sin copias en LAN / USB-C · Pantalla virtual sin apagón · `AdaptivePlayoutPacer` · `vela` CLI / MCP open source (`vela guide` + escalera de acción L1/L2/L3)*

**[Sitio Web](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[Benchmarks](#benchmarks-reales-rd-bench)** &nbsp;·&nbsp; **[Arquitectura](../../docs/ARCHITECTURE.md)**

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
<a href="README.de.md">Deutsch</a> ·
<a href="README.fr.md">Français</a> ·
<b>Español</b> ·
<a href="README.pt-BR.md">Português</a>
</sub>

<!-- UPCOMING_DEMO_20S_SLOT: Video demo de 20 s en hardware real (docs/assets/demo-20s.mp4). Corte 1: pantalla dividida en el mismo Mac y WAN con pérdida de paquetes (fluidez FEC Reed-Solomon 0-RTT + texto nítido al detener el desplazamiento). Corte 2: pantalla virtual 120 Hz sin apagón, rotación fluida, toque nativo, desbloqueo biométrico y avance de 4 s de Vela Pro Live. -->

</div>

<br />

> La mayoría de las herramientas de escritorio remoto obligan a elegir: congelarse 240 ms cada vez que se pierde un paquete UDP intercontinental, apagar el monitor principal al extender a una tablet o configurar una VPN obligatoria.
>
> **Vela es una suite nativa en Rust sin cuentas, sin telemetría y sin VPN obligatoria.** En LAN y USB-C funciona hasta a 120 Hz sin copias manteniendo encendida tu pantalla principal; en redes 5G y WAN con pérdida, **`vela-rtc`** (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **FEC Reed-Solomon 0-RTT** + Pacer suave + IPv6 doble pila, piso RFC 9000 **`1200 B`**) reconstruye localmente los paquetes perdidos en 0 ms.

---

## Inicio rápido

Pídele a tu agente de código IA que lo instale y verifique:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Descargas (canales anti-404)

Todas las versiones incluyen `SHA256SUMS.txt` y manifiestos de actualización firmados con Ed25519 (`*.json.sig`).

| Plataforma | Requisitos | **Prelanzamiento `v0.8.0-rc.1`** *(disponible — incluye `vela-rtc` y `vela` CLI/MCP)* | **Canal Stable GA** *(enlaces seguros pre-GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Página Latest Stable`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Teléfono / Tablet / Plegable) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **Gatekeeper de macOS y persistencia de permisos**:  
> Las compilaciones comunitarias de macOS usan firma ad-hoc. Tras arrastrar `VelaHost.app` a `/Applications`, ejecuta una sola vez:
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> Para conservar los permisos de Grabación de Pantalla y Accesibilidad entre actualizaciones, ejecuta una vez `./scripts/setup-local-signing.sh`.

---

## Arquitectura: `vela-rtc`, transporte sin VPN y Remote Computer Use open source

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Arquitectura de Vela v0.8" />
</picture>
</div>

<br />

- **Motor `vela-rtc` en Rust puro**: `DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **FEC Reed-Solomon 0-RTT** + Pacer suave + **IPv6 doble pila** + piso RFC 9000 `1200 B` (PMTUD desactivado), manteniendo `StreamPerFrame` sin sobrecarga en LAN/USB-C.
- **120 Hz sin copias y pantalla virtual sin apagón**: macOS `CGVirtualDisplay` (`60s` closed-GOP + nitidez tras detener el scroll), Windows VDD estabilizado + HDR PQ 10-bit, Android NDK sin GC + **`AdaptivePlayoutPacer`** (rotación fluida, reanudación instantánea, mandos con doble vibración y desbloqueo biométrico).
- **Remote Computer Use open source (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: superposición cian de solo lectura (**`vela guide`**), árbol AX/UIA con corte de 80 ms (cero lectura de contraseñas), **escalera no intrusiva de 3 niveles (L1 semántico en segundo plano / L2 sandbox de pantalla virtual / L3 pantalla principal)**, `dry-run` por defecto y parada de emergencia **doble `Esc`**.

---

## Comparativa y limitaciones actuales

| Capacidad | **Vela v0.8 (AGPL-3.0 + Protocolo MIT)** | TailRemote v2.1 | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Recuperación WAN con pérdida** | **`vela-rtc`** (FEC RS 0-RTT + GCC + Pacer) | WebRTC C propio | UDP RTP/FEC | BUD propietario | TCP / UDP / Relay | DeskRT propietario |
| **Acceso remoto sin VPN** | `iroh` P2P integrado + IPv6 doble pila | Requiere Tailscale | Manual / VPN | Broker en nube | Autoalojado / Relay | Relay en nube |
| **Pantalla virtual sin apagón** | macOS nativo + Win VDD (retorno auto) | macOS headless | VDD externo | Pago (Warp) | Limitado | No |
| **Modo cableado USB-C** | Prioridad auto (`adb reverse`) | No | Manual | No | No | No |
| **Móvil 120 Hz + vibración** | Android NDK + `AdaptivePlayoutPacer` + vibración | Solo navegador | Nativo + vibración | Android beta | Nativo (sin vibración) | Nativo |
| **Sandbox Agent CLI / MCP** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 | Solo `SKILL.md` | No | No | No | No |
| **Cliente iOS / iPadOS** | **Aún no** | Cualquier navegador | Sí | No | Sí | Sí |

- **Limitaciones actuales**: todavía no hay visor iOS/iPadOS ni host Linux; en Windows la pantalla virtual usa MTT VDD / SudoVDA (gratuito open source) y la vibración de mandos `ViGEmBus`.

---

## Benchmarks reales (`rd-bench`)

Seguimos una regla estricta de **misma metodología**: nunca mezclamos simulaciones de transporte pre-codificadas ni cifras fabricadas en tablas comparativas entre aplicaciones. Actualmente estamos capturando las pruebas reales en el mismo hardware y la misma red con [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) sin modificar (**Vela v0.8** frente a **TailRemote v2.1**, **Moonlight**, **Parsec**, **RustDesk** y **AnyDesk**), y se publicarán con las grabaciones sin comprimir a 40 Mbps, comandos completos de reproducción y `SHA256SUMS.txt`.

<!-- UPCOMING_RDBENCH_SVG_SLOT: Restaurar docs/assets/benchmark-template-{dark,light}.svg al publicar las capturas reales
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Comparativa Vela v0.8 y espacios rd-bench" />
</picture>
</div>
-->

---

## Vela Pro Live *(Acompañante comercial opcional · Avance)*

`Surfire/Vela` incluye toda la base open source (120 Hz, `vela-rtc`, transporte sin VPN, `vela` CLI/MCP). Si buscas un copiloto de voz y visión en tiempo real local en Apple Silicon (o BYOK) con HUD en el notch de macOS, sigue el avance de **Vela Pro Live** en [el sitio de Vela](https://surfire.github.io/Vela/) *(el acceso anticipado se publicará allí)*.

---

## También de Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Búsqueda de disco en milisegundos, Quick Switch Abrir/Guardar, resaltado PDF e IA local gratuita para macOS y Windows en Rust nativo (MIT).

---

## Licencia y marca

- **Motor principal y aplicaciones (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (con opción de **doble licencia comercial**).
- **Protocolo, Skills y documentación**: `vela-protocol`, `SKILL.md` y la documentación permanecen bajo **licencia MIT**; las versiones históricas `v0.1–v0.7.x` permanecen permanentemente bajo **MIT**.
- **Aviso de marca**: las licencias open source cubren únicamente el código fuente; el nombre «Vela» y los logotipos oficiales quedan reservados para lanzamientos oficiales.
