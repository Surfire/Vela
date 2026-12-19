<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Transforme seu tablet ou celular Android em um segundo monitor 120 Hz sem apagar a tela principal e em uma área de trabalho remota sem VPN para macOS e Windows.**

*Motor Rust puro `vela-rtc` (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + FEC Reed-Solomon 0-RTT + Pacer suave + IPv6 dual-stack) · 120 Hz nativo zero-copy em LAN / USB-C · Tela virtual sem apagão · `AdaptivePlayoutPacer` · `vela` CLI / MCP open source (`vela guide` + escada de ação L1/L2/L3)*

**[Site Oficial](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[Benchmarks](#benchmarks-reais-rd-bench)** &nbsp;·&nbsp; **[Arquitetura](../../docs/ARCHITECTURE.md)**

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
<a href="README.es.md">Español</a> ·
<b>Português</b>
</sub>

<!-- UPCOMING_DEMO_20S_SLOT: Vídeo demo de 20 s em hardware real (docs/assets/demo-20s.mp4). Corte 1: tela dividida no mesmo Mac e WAN com perda de pacotes (fluidez do FEC Reed-Solomon 0-RTT + texto nítido ao parar a rolagem). Corte 2: tela virtual 120 Hz sem apagão, rotação suave, toque nativo, desbloqueio biométrico e prévia de 4 s do Vela Pro Live. -->

</div>

<br />

> A maioria das ferramentas de acesso remoto obriga você a escolher: congelar 240 ms a cada pacote UDP perdido em links intercontinentais, apagar o monitor principal ao estender para um tablet ou configurar uma VPN obrigatória.
>
> **O Vela é uma suíte nativa em Rust sem contas, sem telemetria e sem VPN obrigatória.** Em LAN e USB-C roda a até 120 Hz zero-copy mantendo o monitor principal aceso; em redes 5G e WAN com perda, o **`vela-rtc`** (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **FEC Reed-Solomon 0-RTT** + Pacer suave + IPv6 dual-stack, piso RFC 9000 **`1200 B`**) reconstrói pacotes perdidos localmente em 0 ms.

---

## Início rápido

Peça ao seu agente de código IA para instalar e verificar:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Downloads (canais anti-404)

Todas as versões acompanham `SHA256SUMS.txt` e manifestos de atualização assinados com Ed25519 (`*.json.sig`).

| Plataforma | Requisitos | **Pré-lançamento `v0.8.0-rc.1`** *(disponível — inclui `vela-rtc` e `vela` CLI/MCP)* | **Canal Stable GA** *(links seguros pré-GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Página Latest Stable`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Celular / Tablet / Dobrável) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **Gatekeeper do macOS e persistência de permissões**:  
> Os builds comunitários de macOS usam assinatura ad-hoc. Após arrastar `VelaHost.app` para `/Applications`, execute uma única vez:
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> Para preservar as permissões de Gravação de Tela e Acessibilidade após atualizações no app, execute uma vez `./scripts/setup-local-signing.sh`.

---

## Arquitetura: `vela-rtc`, transporte sem VPN e Remote Computer Use open source

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Arquitetura do Vela v0.8" />
</picture>
</div>

<br />

- **Motor `vela-rtc` em Rust puro**: `DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **FEC Reed-Solomon 0-RTT** + Pacer suave + **IPv6 dual-stack** + piso RFC 9000 `1200 B` (PMTUD desativado), mantendo `StreamPerFrame` sem overhead em LAN/USB-C.
- **120 Hz zero-copy e tela virtual sem apagão**: macOS `CGVirtualDisplay` (`60s` closed-GOP + nitidez pós-rolagem), Windows VDD estabilizado + HDR PQ 10-bit, Android NDK zero-GC + **`AdaptivePlayoutPacer`** (rotação suave, retomada instantânea, controles com vibração dupla e desbloqueio biométrico).
- **Remote Computer Use open source (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: camada ciano somente leitura (**`vela guide`**), árvore AX/UIA com disjuntor de 80 ms (leitura zero de senhas), **escada não intrusiva de 3 níveis (L1 semântico em segundo plano / L2 sandbox de tela virtual / L3 tela principal)**, `dry-run` padrão e parada de emergência **duplo `Esc`**.

---

## Comparativo e limitações atuais

| Recurso | **Vela v0.8 (AGPL-3.0 + Protocolo MIT)** | TailRemote v2.1 | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Recuperação WAN com perda** | **`vela-rtc`** (FEC RS 0-RTT + GCC + Pacer) | WebRTC C próprio | UDP RTP/FEC | BUD proprietário | TCP / UDP / Relay | DeskRT proprietário |
| **Acesso remoto sem VPN** | `iroh` P2P integrado + IPv6 dual-stack | Exige Tailscale | Manual / VPN | Broker na nuvem | Auto-hospedado / Relay | Relay na nuvem |
| **Tela virtual sem apagão** | macOS nativo + Win VDD (retorno auto) | macOS headless | VDD de terceiros | Pago (Warp) | Limitado | Não |
| **Modo cabeado USB-C** | Prioridade auto (`adb reverse`) | Não | Manual | Não | Não | Não |
| **Mobile 120 Hz + vibração** | Android NDK + `AdaptivePlayoutPacer` + vibração | Só navegador | Nativo + vibração | Android beta | Nativo (sem vibração) | Nativo |
| **Sandbox Agent CLI / MCP** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 | Apenas `SKILL.md` | Não | Não | Não | Não |
| **Cliente iOS / iPadOS** | **Ainda não** | Qualquer navegador | Sim | Não | Sim | Sim |

- **Limitações atuais**: ainda não há cliente iOS/iPadOS nem host Linux; no Windows a tela virtual usa MTT VDD / SudoVDA (open source gratuito) e a vibração de controles usa `ViGEmBus`.

---

## Benchmarks reais (`rd-bench`)

Seguimos uma regra rígida de **mesma metodologia**: nunca misturamos simulações de transporte pré-codificadas nem números fabricados em tabelas comparativas entre aplicativos. Capturas reais no mesmo hardware e rede usando [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) sem modificações (**Vela v0.8** vs **TailRemote v2.1**, **Moonlight**, **Parsec**, **RustDesk** e **AnyDesk**) estão em andamento e serão publicadas com gravações brutas a 40 Mbps, comandos completos de reprodução e `SHA256SUMS.txt`.

<!-- UPCOMING_RDBENCH_SVG_SLOT: Restaurar docs/assets/benchmark-template-{dark,light}.svg após a publicação das capturas reais
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Comparativo Vela v0.8 e espaços rd-bench" />
</picture>
</div>
-->

---

## Vela Pro Live *(Companheiro comercial opcional · Prévia)*

O `Surfire/Vela` entrega toda a base open source (120 Hz, `vela-rtc`, transporte sem VPN, `vela` CLI/MCP). Para um copiloto local em tempo real de voz + visão no Apple Silicon (ou BYOK) com HUD no notch do macOS, acompanhe a prévia do **Vela Pro Live** no [site do Vela](https://surfire.github.io/Vela/) *(novidades de acesso antecipado serão publicadas lá)*.

---

## Também da Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Busca em disco em milissegundos, Quick Switch Abrir/Salvar, destaque de PDF e IA offline gratuita para macOS e Windows em Rust nativo (MIT).

---

## Licença e marca

- **Motor principal e aplicativos (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (com opção de **dupla licença comercial**).
- **Protocolo, Skills e documentação**: `vela-protocol`, `SKILL.md` e documentação permanecem sob **licença MIT**; versões históricas `v0.1–v0.7.x` permanecem permanentemente **MIT**.
- **Aviso de marca**: as licenças open source cobrem apenas o código-fonte; o nome “Vela” e os logotipos oficiais são reservados aos lançamentos oficiais.
