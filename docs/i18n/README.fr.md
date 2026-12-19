<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Transformez votre tablette ou téléphone Android en écran secondaire 120 Hz sans extinction de l'écran principal et en bureau à distance sans VPN pour macOS & Windows.**

*Moteur Rust pur `vela-rtc` (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + FEC Reed-Solomon 0-RTT + Pacer fluide + IPv6 double pile) · 120 Hz natif zéro-copie LAN / USB-C · Écran virtuel sans écran noir · `AdaptivePlayoutPacer` · `vela` CLI / MCP open source (`vela guide` + échelle d'action L1/L2/L3)*

**[Site Web](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[Benchmarks](#benchmarks-réels-rd-bench)** &nbsp;·&nbsp; **[Architecture](../../docs/ARCHITECTURE.md)**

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
<b>Français</b> ·
<a href="README.es.md">Español</a> ·
<a href="README.pt-BR.md">Português</a>
</sub>

<!-- UPCOMING_DEMO_20S_SLOT: Démo vidéo 20 s sur matériel réel (docs/assets/demo-20s.mp4). Cut 1 : split-screen sur même Mac et réseau WAN à pertes (fluidité FEC Reed-Solomon 0-RTT + texte net dès l'arrêt du défilement). Cut 2 : écran virtuel 120 Hz sans écran noir, rotation fluide, tactile natif, déverrouillage biométrique et aperçu 4 s de Vela Pro Live. -->

</div>

<br />

> La plupart des outils de bureau à distance imposent des compromis pénibles : gel d'un aller-retour complet (240 ms) à la moindre perte de paquet UDP, écran principal éteint lors de l'extension sur tablette, ou VPN obligatoire.
>
> **Vela est une suite native en Rust sans compte, sans télémétrie et sans VPN obligatoire.** En LAN et USB-C, elle tourne jusqu'à 120 Hz zéro-copie tout en gardant votre écran principal allumé ; sur les liens 5G et WAN à pertes, **`vela-rtc`** (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **FEC Reed-Solomon 0-RTT** + Pacer fluide + IPv6 double pile, plancher tunnel RFC 9000 **`1200 o`**) reconstruit localement les paquets perdus en 0 ms.

---

## Démarrage rapide

Demandez à votre agent IA de l'installer et de le vérifier :

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Téléchargements (canaux anti-404)

Chaque version inclut `SHA256SUMS.txt` et des manifestes de mise à jour signés Ed25519 (`*.json.sig`).

| Plateforme | Prérequis | **Préversion `v0.8.0-rc.1`** *(en ligne — inclut `vela-rtc` & `vela` CLI/MCP)* | **Canal Stable GA** *(liens sûrs pré-GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Hôte + Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Hôte + Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Page Latest Stable`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Téléphone / Tablette / Pliable) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **Gatekeeper macOS & persistance des autorisations** :  
> Les builds communautaires macOS sont signés en ad-hoc. Après avoir copié `VelaHost.app` dans `/Applications`, exécutez une seule fois :
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> Pour conserver les autorisations d'enregistrement d'écran et d'accessibilité après chaque mise à jour, exécutez une fois `./scripts/setup-local-signing.sh`.

---

## Architecture : `vela-rtc`, transport sans VPN & Remote Computer Use open source

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Architecture Vela v0.8" />
</picture>
</div>

<br />

- **Moteur `vela-rtc` en Rust pur** : `DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **FEC Reed-Solomon 0-RTT** + Pacer micro-rafales fluide + **IPv6 double pile** + plancher RFC 9000 `1200 o` (PMTUD désactivé) ; `StreamPerFrame` sans surcoût en LAN/USB-C.
- **120 Hz zéro-copie & écran virtuel sans écran noir** : macOS `CGVirtualDisplay` (`60s` closed-GOP + netteté post-défilement), Windows VDD stabilisé + 10-bit HDR PQ, Android NDK zéro-GC + **`AdaptivePlayoutPacer`** (reprise instantanée, rotation fluide, manettes double vibration, déverrouillage biométrique).
- **Remote Computer Use open source (`vela` CLI + stdio `vela mcp` + `SKILL.md`)** : calque cyan lecture seule (**`vela guide`**), arbre AX/UIA à disjoncteur 80 ms (lecture zéro des mots de passe), **échelle d'action non intrusive à 3 niveaux (L1 sémantique arrière-plan / L2 bac à sable virtuel / L3 écran principal)**, `dry-run` par défaut et arrêt d'urgence global **double `Esc`**.

---

## Comparaison & limites actuelles

| Capacité | **Vela v0.8 (AGPL-3.0 + Protocole MIT)** | TailRemote v2.1 | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Récupération WAN à pertes** | **`vela-rtc`** (FEC RS 0-RTT + GCC + Pacer) | WebRTC C maison | UDP RTP/FEC | BUD propriétaire | TCP / UDP / Relais | DeskRT propriétaire |
| **Accès distant sans VPN** | `iroh` P2P intégré + IPv6 double pile | Tailscale requis | Manuel / VPN | Courtier cloud | Auto-hébergé / Relais | Relais cloud |
| **Écran virtuel sans écran noir** | macOS natif + Win VDD (retour auto) | macOS headless | VDD tiers | Payant (Warp) | Limité | Non |
| **Mode filaire USB-C** | Priorité auto (`adb reverse`) | Non | Manuel | Non | Non | Non |
| **Mobile 120 Hz + vibrations** | Android NDK + `AdaptivePlayoutPacer` + Rumble | Navigateur seul | Natif + Rumble | Android bêta | Natif (sans vibration) | Natif |
| **Sandbox Agent CLI / MCP** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 | `SKILL.md` seul | Non | Non | Non | Non |
| **Client iOS / iPadOS** | **Pas encore** | Tout navigateur | Oui | Non | Oui | Oui |

- **Limites actuelles** : pas encore de client iOS/iPadOS ni d'hôte Linux ; sous Windows, l'écran virtuel utilise MTT VDD / SudoVDA (open source gratuit) et les vibrations manette `ViGEmBus`.

---

## Benchmarks réels (`rd-bench`)

Selon notre règle stricte d'**équivalence de protocole**, aucune simulation de transport pré-encodée ni chiffre fabriqué n'est mélangé aux tableaux comparatifs. Les captures vidéo réelles sur matériel et réseau identiques avec [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) non modifié (**Vela v0.8** vs **TailRemote v2.1**, **Moonlight**, **Parsec**, **RustDesk** et **AnyDesk**) sont actuellement en cours et seront publiées avec les vidéos brutes 40 Mbps, les commandes de reproduction complètes et `SHA256SUMS.txt`.

<!-- UPCOMING_RDBENCH_SVG_SLOT: Restaurer docs/assets/benchmark-template-{dark,light}.svg une fois les captures publiées
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Comparatif Vela v0.8 et emplacements rd-bench" />
</picture>
</div>
-->

---

## Vela Pro Live *(Compagnon commercial optionnel · Aperçu)*

`Surfire/Vela` inclut tout le socle open source (120 Hz, `vela-rtc`, transport sans VPN, `vela` CLI/MCP). Pour un copilote vocal + visuel temps réel local sur Apple Silicon (ou BYOK) avec HUD encoche macOS, suivez l'aperçu **Vela Pro Live** sur [le site Vela](https://surfire.github.io/Vela/) *(l'accès anticipé y sera annoncé)*.

---

## Aussi par Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Recherche disque à la milliseconde, Quick Switch Ouvrir/Enregistrer, surlignage PDF & IA locale gratuite sur macOS & Windows en Rust natif (MIT).

---

## Licence & marque

- **Moteur principal & applications (`v0.8+`)** : **[GNU AGPL-3.0-or-later](../../LICENSE)** (avec option **double licence commerciale**).
- **Protocole, Skills & documentation** : `vela-protocol`, `SKILL.md` et la documentation restent sous **licence MIT** ; les versions historiques `v0.1–v0.7.x` restent définitivement **MIT**.
- **Marque** : les licences open source couvrent le code source uniquement ; le nom « Vela » et les logos officiels sont réservés aux versions officielles.
