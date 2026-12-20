<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**El segundo monitor de 120 Hz y escritorio remoto sin VPN que sigue fluido incluso en malas redes.**

*Sin cuentas, sin suscripciones, sin pantallas negras. Convierte cualquier teléfono, tablet o portátil en una pantalla nativa por USB-C, Wi-Fi o internet — con control remoto por IA open source que trabaja en una pantalla virtual sin robarte el ratón.*

**[Sitio Web](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[Benchmarks](#benchmarks-verificados)** &nbsp;·&nbsp; **[Inicio rápido](#inicio-rápido)** &nbsp;·&nbsp; **[Bajo el capó](#bajo-el-capó)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)**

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

</div>

<br />

- **Recuperación instantánea sin esperas** — Otras herramientas se congelan al perder un paquete. Vela lo reconstruye localmente en 0 ms (corrección 0-RTT), manteniendo fluidos los enlaces intercontinentales y dejando el texto nítido al instante.
- **Segundo monitor 120 Hz sin pantalla negra** — 120 Hz nativos por USB-C o Wi-Fi. Crea una pantalla virtual ajustada a la proporción de tu móvil o tablet, rota sin apagarse y devuelve todas las ventanas al desconectar.
- **Diseñado para móviles y tablets** — Gestos multitáctiles estilo Mac, escritura directa y voz sin ensuciar el portapapeles, mandos con doble vibración y desbloqueo por huella o rostro.
- **Control remoto IA open source sin robar el ratón** — Conecta Antigravity, Claude Code o Codex en una frase. La IA trabaja en una pantalla virtual aislada, bloquea contraseñas por hardware y se detiene al instante con doble `Esc`.

---

## Benchmarks verificados

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Benchmarks Vela v0.8: comparativa 240ms + 2% pérdida y perfiles verificados" />
</picture>
</div>

<br />

### Mediciones verificadas de Vela v0.8

Reproducibles con [`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) y la ejecución pública GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776).

| Escenario | Resultado verificado | Notas |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s Soak** | **119.77 fps** / **120.0 fps** | 0% no recuperado · 47.3 Mbps · brecha máx 11.8 ms · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% caída |
| **WAN regional (`150ms + 1% pérdida`)** | **57.18 fps** | 0 frames sin recuperar |
| **WAN intercontinental (`240ms + 2% pérdida`)** | **56.27 fps** | 0 frames sin recuperar |
| **WAN intercontinental (`240ms + 3% pérdida`)** | **54.45 fps** | 0 frames sin recuperar |
| **Enlace real China↔LA Telecom IPv6** (~298–310ms RTT + limitación, 3.5 Mbps 720p60) | **47.81 fps** (**7,6×** vs 6.33 fps) | **157.8 ms** latencia p50 (**203×** menor que 32,044 ms) |
| **Cloud 60s 5.11% pérdida + jitter 40–80ms** | **2/2 PASS** | 3,272 frames · brecha máx `303.1 ms` (Run `50453302776`) |

### Referencia comparativa (`240ms + 2% pérdida` WAN intercontinental)

| Herramienta | FPS entregados (`240ms + 2%`) | Notas |
| :--- | :---: | :--- |
| **Vela v0.8 (`vela-rtc`, Chaos Proxy\*)** | **56.27 fps** | 0 sin recuperar · más **47.81 fps** China↔LA IPv6 y **120.0 fps** USB/LAN |
| **TailRemote v2.1†** | **53.2 fps** | 56.1 fps LAN (6.5% caída) |
| **Moonlight + Sunshine†** | **49.3 fps** | `rd-bench` publicado |
| **Parsec†** | **45.8 fps** | 11 congelaciones graves |
| **RustDesk†** | **33.0 fps** | `rd-bench` publicado |
| **Windows RDP†** | **21.0 fps** | `rd-bench` publicado |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | Presentación de diapositivas |

> **Transparencia metodológica:**  
> **\*** Vela `56.27 fps` (`240ms / 2%`) y `119.77 fps` (LAN) se miden con QUIC cifrado real + H.264 mediante nuestro Chaos Proxy open source ([`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)); `47.81 fps` en un enlace real Telecom IPv6 ~300ms China↔LA.  
> **†** Las cifras de competidores se citan de las capturas reales `rd-bench` publicadas por TailRemote. Un vídeo comparativo sin cortes en la misma máquina se está grabando con `v0.8.0-rc.2+`.

---

## Comparativa en el día a día

| Qué importa | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **Redes malas y pérdida** | Reparación local 0 ms (**56.27 fps** @ 240ms/2%) | 53.2 fps (sin FEC 0-RTT) | 45.8–49.3 fps (Parsec: 11 freezes) | 11–33 fps (diapositivas) |
| **Conexión sin VPN** | Sin VPN · P2P e IPv6 integrados, sin cuenta | Requiere Tailscale / VPN | Moonlight: VPN/puertos; Parsec: nube | Relays en nube, cuentas o autoalojado |
| **Segunda pantalla sin apagón** | Proporción exacta, monitor principal encendido, retorno auto | Solo macOS headless | Apagones / proporción errónea (Warp pago) | Sin pantalla virtual adaptativa |
| **USB-C cableado 120 Hz** | Prioridad auto (**120.0 fps**) | No | Sin prioridad USB-C auto | No |
| **Escritura y tacto móvil** | Gestos Mac, escritura directa, vibración, huella | Solo navegador | Entrada móvil incómoda | UI de escritorio reducida, sin vibración |
| **Control IA open source** | CLI + MCP integrados, sandbox virtual, doble `Esc` | Solo script de instalación | No | No |
| **Precio y privacidad** | Gratis · AGPL-3.0 + MIT · cero telemetría | Gratis · AGPL-3.0 | Moonlight GPL · Parsec freemium | Cuentas, suscripciones o muros de pago |

- **Limitaciones honestas**: aún no hay visor iOS/iPadOS ni host Linux; en Windows la pantalla virtual usa [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA (open source gratuito) y la vibración `ViGEmBus`.

---

## Inicio rápido

Pídele a tu agente de código IA que lo instale y verifique:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Descargas (canales anti-404)

Todas las versiones incluyen `SHA256SUMS.txt` y manifiestos firmados con Ed25519 (`*.json.sig`).

| Plataforma | Requisitos | **Prelanzamiento `v0.8.0-rc.1`** *(disponible)* | **Canal Stable GA** *(seguro pre-GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Página Latest Stable`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Teléfono / Tablet / Plegable) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **Gatekeeper de macOS y permisos**: tras copiar desde DMG manual, ejecuta una vez `xattr -dr com.apple.quarantine /Applications/VelaHost.app`. `./scripts/setup-local-signing.sh` conserva permisos entre actualizaciones.

---

## Bajo el capó

Detalles técnicos completos en [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md).

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Arquitectura de Vela v0.8" />
</picture>
</div>

<br />

- **Motor `vela-rtc` en Rust puro**: **`DelayBoundedBbr`** (Direct QUIC `quinn`) / **`P2pDelayBoundedCubic`** (`iroh` P2P) + **`UnifiedRateController`** + **GCC** + **FEC Reed-Solomon 0-RTT** + **`2.0 ms` Micro-Burst Pacer** + **IPv6 doble pila** + piso RFC 9000 **`1200 B`** (PMTUD desactivado); **`StreamPerFrame`** en LAN/USB-C.
- **120 Hz sin copias y pantallas virtuales**: macOS **`CGVirtualDisplay`** (`60s` closed-GOP + nitidez tras detener scroll), Windows VDD + HDR PQ 10-bit (BT.2020), Android NDK sin GC **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`.
- **Entrada, periféricos y bóveda biométrica**: Touchpad Gestures 2.0, **`rolling-sentinel`** CJK/voz, mandos con doble vibración (`ViGEmBus`), **`AndroidKeyStore`** + **`BiometricPrompt`**.
- **Remote Computer Use open source (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: superposición cian de solo lectura (**`vela guide`**), árbol AX/UIA con corte **`80ms`** (cero lectura de contraseñas), **escalera de acción de 3 niveles (L1/L2/L3)**, **`dry-run`** por defecto y **doble `Esc`** de emergencia.

---

## Vela Pro Live *(Acompañante comercial opcional · Avance)*

`Surfire/Vela` incluye toda la base open source. El copiloto de voz y visión en tiempo real con HUD en el notch de macOS se anunciará por separado en [el sitio de Vela](https://surfire.github.io/Vela/).

---

## También de Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Búsqueda de disco en milisegundos, Quick Switch Abrir/Guardar, resaltado PDF e IA local gratuita para macOS y Windows en Rust nativo (MIT).

---

## Licencia y marca

- **Motor principal y aplicaciones (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (código fuente correspondiente e instrucciones de compilación en [SOURCE.md](../../SOURCE.md), opción de **doble licencia comercial**).
- **Protocolo, Skills, plantillas de plugins y documentación**: `vela-protocol` ([`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)), [`SKILL.md`](../../SKILL.md), plantillas de plugins, documentación y versiones `v0.1–v0.7.x` permanecen permanentemente bajo **[MIT License](../../LICENSE-MIT)**.
- **Aviso de marca**: las licencias cubren solo el código; el nombre «Vela» y los logotipos oficiales quedan reservados para lanzamientos oficiales.
