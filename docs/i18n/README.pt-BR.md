<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**O segundo monitor 120 Hz e área de trabalho remota sem VPN que continua fluida mesmo em redes ruins.**

*Sem contas, sem assinaturas, sem telas pretas. Transforme qualquer celular, tablet ou notebook em um monitor nativo via USB-C, Wi-Fi ou internet — com controle remoto por IA open source que roda em uma tela virtual sem roubar o seu mouse.*

**[Site Oficial](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[Benchmarks](#benchmarks-verificados)** &nbsp;·&nbsp; **[Início rápido](#início-rápido)** &nbsp;·&nbsp; **[Por baixo dos panos](#por-baixo-dos-panos)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)**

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

</div>

<br />

- **Recuperação de pacotes sem espera** — Outras ferramentas travam ao perder um pacote. O Vela reconstrói perdas localmente em 0 ms (correção 0-RTT), mantendo links intercontinentais fluidos e texto nítido ao parar a rolagem.
- **Segunda tela 120 Hz sem apagar a principal** — 120 Hz nativos via USB-C ou Wi-Fi. Cria uma tela virtual na proporção exata do celular ou tablet, gira sem tela preta e devolve as janelas ao desconectar.
- **Feito para celulares e tablets** — Gestos multitoque nível Mac, digitação direta e voz sem sujar a área de transferência, controles com vibração dupla e desbloqueio por digital ou rosto.
- **Controle remoto IA open source sem roubar o mouse** — Conecte Antigravity, Claude Code ou Codex em uma frase. A IA trabalha primeiro em uma tela virtual isolada, bloqueia senhas por hardware e para na hora com duplo `Esc`.

---

## Benchmarks verificados

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Benchmarks Vela v0.8: comparativo 240ms + 2% perda e perfis verificados" />
</picture>
</div>

<br />

### Medições verificadas do Vela v0.8

Reproduzíveis com [`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) e na execução pública GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776).

| Cenário | Resultado verificado | Notas |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s Soak** | **119.77 fps** / **120.0 fps** | 0% não recuperado · 47.3 Mbps · maior intervalo 11.8 ms · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% perda |
| **WAN regional (`150ms + 1% perda`)** | **57.18 fps** | 0 quadros não recuperados |
| **WAN intercontinental (`240ms + 2% perda`)** | **56.27 fps** | 0 quadros não recuperados |
| **WAN intercontinental (`240ms + 3% perda`)** | **54.45 fps** | 0 quadros não recuperados |
| **Link real China↔LA Telecom IPv6** (~298–310ms RTT + limitação, 3.5 Mbps 720p60) | **47.81 fps** (**7,6×** vs 6.33 fps) | **157.8 ms** latência p50 (**203×** menor que 32,044 ms) |
| **Cloud 60s 5.11% perda + jitter 40–80ms** | **2/2 PASS** | 3,272 quadros · maior intervalo `303.1 ms` (Run `50453302776`) |

### Referência comparativa (`240ms + 2% perda` WAN intercontinental)

| Ferramenta | FPS entregues (`240ms + 2%`) | Notas |
| :--- | :---: | :--- |
| **Vela v0.8 (`vela-rtc`, Chaos Proxy\*)** | **56.27 fps** | 0 não recuperado · mais **47.81 fps** China↔LA IPv6 e **120.0 fps** USB/LAN |
| **TailRemote v2.1†** | **53.2 fps** | 56.1 fps LAN (6.5% perda) |
| **Moonlight + Sunshine†** | **49.3 fps** | `rd-bench` publicado |
| **Parsec†** | **45.8 fps** | 11 congelamentos graves |
| **RustDesk†** | **33.0 fps** | `rd-bench` publicado |
| **Windows RDP†** | **21.0 fps** | `rd-bench` publicado |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | Slideshow sob perda |

> **Transparência metodológica:**  
> **\*** Os valores do Vela `56.27 fps` (`240ms / 2%`) e `119.77 fps` (LAN) foram medidos com QUIC criptografado real + H.264 via nosso Chaos Proxy open source ([`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)); `47.81 fps` em um link real Telecom IPv6 ~300ms China↔LA.  
> **†** Os números dos concorrentes foram citados das capturas reais `rd-bench` publicadas pelo TailRemote. Um vídeo comparativo sem cortes na mesma máquina está sendo gravado com `v0.8.0-rc.2+`.

---

## Comparativo no dia a dia

| O que importa | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **Redes ruins e perda** | Reparo local 0 ms (**56.27 fps** @ 240ms/2%) | 53.2 fps (sem FEC 0-RTT) | 45.8–49.3 fps (Parsec: 11 freezes) | 11–33 fps (slideshow) |
| **Acesso sem VPN** | Sem VPN · P2P e IPv6 integrados, sem conta | Exige Tailscale / VPN | Moonlight: VPN/portas; Parsec: nuvem | Relays em nuvem, contas ou auto-hospedado |
| **Segunda tela sem apagão** | Proporção exata, tela principal acesa, retorno auto | Só macOS headless | Tela preta / proporção errada (Warp pago) | Sem tela virtual adaptativa |
| **USB-C cabeado 120 Hz** | Prioridade auto (**120.0 fps**) | Não | Sem prioridade USB-C auto | Não |
| **Digitação e toque mobile** | Gestos Mac, digitação direta, vibração, digital | Só navegador | Entrada mobile travada | UI de desktop reduzida, sem vibração |
| **Controle IA open source** | CLI + MCP integrados, sandbox virtual, duplo `Esc` | Só script de instalação | Não | Não |
| **Preço e privacidade** | Grátis · AGPL-3.0 + MIT · zero telemetria | Grátis · AGPL-3.0 | Moonlight GPL · Parsec freemium | Contas, assinaturas ou cobranças |

- **Limitações honestas**: ainda não há cliente iOS/iPadOS nem host Linux; no Windows a tela virtual usa [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA (open source gratuito) e a vibração `ViGEmBus`.

---

## Início rápido

Peça ao seu agente de código IA para instalar e verificar:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Downloads (canais anti-404)

Todas as versões acompanham `SHA256SUMS.txt` e manifestos assinados com Ed25519 (`*.json.sig`).

| Plataforma | Requisitos | **Pré-lançamento `v0.8.0-rc.1`** *(disponível)* | **Canal Stable GA** *(seguro pré-GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Página Latest Stable`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Celular / Tablet / Dobrável) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **Gatekeeper do macOS e permissões**: após copiar de um DMG manual, execute uma vez `xattr -dr com.apple.quarantine /Applications/VelaHost.app`. `./scripts/setup-local-signing.sh` mantém as permissões após atualizações.

---

## Por baixo dos panos

Detalhes técnicos completos em [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md).

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Arquitetura do Vela v0.8" />
</picture>
</div>

<br />

- **Motor `vela-rtc` em Rust puro**: **`DelayBoundedBbr`** (Direct QUIC `quinn`) / **`P2pDelayBoundedCubic`** (`iroh` P2P) + **`UnifiedRateController`** + **GCC** + **FEC Reed-Solomon 0-RTT** + **`2.0 ms` Micro-Burst Pacer** + **IPv6 dual-stack** + piso RFC 9000 **`1200 B`** (PMTUD desativado); **`StreamPerFrame`** em LAN/USB-C.
- **120 Hz zero-copy e telas virtuais**: macOS **`CGVirtualDisplay`** (`60s` closed-GOP + nitidez pós-rolagem), Windows VDD + HDR PQ 10-bit (BT.2020), Android NDK zero-GC **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`.
- **Entrada, periféricos e cofre biométrico**: Touchpad Gestures 2.0, **`rolling-sentinel`** CJK/voz, controles com vibração dupla (`ViGEmBus`), **`AndroidKeyStore`** + **`BiometricPrompt`**.
- **Remote Computer Use open source (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: camada ciano somente leitura (**`vela guide`**), árvore AX/UIA com disjuntor **`80ms`** (leitura zero de senhas), **escada de ação de 3 níveis (L1/L2/L3)**, **`dry-run`** padrão e **duplo `Esc`** de emergência.

---

## Vela Pro Live *(Companheiro comercial opcional · Prévia)*

O `Surfire/Vela` entrega toda a base open source. O copiloto de voz e visão em tempo real com HUD no notch do macOS será anunciado separadamente no [site do Vela](https://surfire.github.io/Vela/).

---

## Também da Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Busca em disco em milissegundos, Quick Switch Abrir/Salvar, destaque de PDF e IA offline gratuita para macOS e Windows em Rust nativo (MIT).

---

## Licença e marca

- **Motor principal e aplicativos (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (código-fonte correspondente e compilação em [SOURCE.md](../../SOURCE.md), com opção de **dupla licença comercial**).
- **Protocolo, Skills, modelos de plugins e documentação**: `vela-protocol` ([`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)), [`SKILL.md`](../../SKILL.md), modelos de plugins, documentação e versões `v0.1–v0.7.x` permanecem permanentemente **[MIT License](../../LICENSE-MIT)**.
- **Aviso de marca**: as licenças cobrem apenas o código-fonte; o nome “Vela” e os logotipos oficiais são reservados aos lançamentos oficiais.
