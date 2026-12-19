<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**L'écran secondaire 120 Hz et bureau à distance sans VPN qui reste fluide même sur les mauvais réseaux.**

*Sans compte, sans abonnement, sans écran noir. Transformez n'importe quel téléphone, tablette ou PC en écran natif via USB-C, Wi-Fi ou Internet — avec un contrôle à distance par IA open source qui travaille dans un écran virtuel sans voler votre souris.*

**[Site Web](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[Benchmarks](#benchmarks-vérifiés)** &nbsp;·&nbsp; **[Démarrage rapide](#démarrage-rapide)** &nbsp;·&nbsp; **[Sous le capot](#sous-le-capot)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)**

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

</div>

<br />

- **Récupération de paquets sans attente** — Les autres outils figent à la moindre perte de paquet. Vela répare les pertes localement en 0 ms (correction 0-RTT), gardant les liaisons intercontinentales fluides avec un texte net dès l'arrêt du défilement.
- **Écran secondaire 120 Hz sans écran noir** — 120 Hz natifs en USB-C ou Wi-Fi. Vela crée un écran virtuel adapté au ratio de votre téléphone ou tablette, pivote sans écran noir et replace toutes les fenêtres à la déconnexion.
- **Pensé pour téléphones et tablettes** — Gestes multi-doigts dignes d'un Mac, saisie directe et dictée sans polluer le presse-papiers, manettes double vibration et déverrouillage par empreinte ou visage.
- **Contrôle IA open source sans voler votre souris** — Connectez Antigravity, Claude Code ou Codex en une phrase. L'IA travaille d'abord dans un écran virtuel isolé, bloque la lecture des mots de passe au niveau matériel et s'arrête instantanément avec double `Esc`.

---

## Benchmarks vérifiés

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Benchmarks Vela v0.8 : comparaison 240ms + 2% perte et profils vérifiés" />
</picture>
</div>

<br />

### Mesures vérifiées de Vela v0.8

Reproductibles via [`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) et l'exécution publique GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776).

| Scénario | Résultat vérifié | Notes |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s Soak** | **119.77 fps** / **120.0 fps** | 0% non récupéré · 47.3 Mbps · écart max 11.8 ms · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% perte |
| **WAN régional (`150ms + 1% perte`)** | **57.18 fps** | 0 image non récupérée |
| **WAN intercontinental (`240ms + 2% perte`)** | **56.27 fps** | 0 image non récupérée |
| **WAN intercontinental (`240ms + 3% perte`)** | **54.45 fps** | 0 image non récupérée |
| **Lien réel Chine↔LA Telecom IPv6** (~298–310ms RTT + bridage, 3.5 Mbps 720p60) | **47.81 fps** (**7,6×** vs 6.33 fps) | **157.8 ms** latence p50 (**203×** plus basse que 32,044 ms) |
| **Cloud 60s 5.11% perte + jitter 40–80ms** | **2/2 PASS** | 3,272 images · écart max `303.1 ms` (Run `50453302776`) |

### Référence comparative (`240ms + 2% perte` WAN intercontinental)

| Outil | FPS délivrés (`240ms + 2%`) | Notes |
| :--- | :---: | :--- |
| **Vela v0.8 (`vela-rtc`, Chaos Proxy\*)** | **56.27 fps** | 0 non récupéré · plus **47.81 fps** Chine↔LA IPv6 & **120.0 fps** USB/LAN |
| **TailRemote v2.1†** | **53.2 fps** | 56.1 fps LAN (6.5% perte) |
| **Moonlight + Sunshine†** | **49.3 fps** | `rd-bench` publié |
| **Parsec†** | **45.8 fps** | 11 gels majeurs |
| **RustDesk†** | **33.0 fps** | `rd-bench` publié |
| **Windows RDP†** | **21.0 fps** | `rd-bench` publié |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | Diaporama en cas de perte |

> **Transparence méthodologique :**  
> **\*** Les valeurs Vela `56.27 fps` (`240ms / 2%`) et `119.77 fps` (LAN) sont mesurées en vrai QUIC chiffré + H.264 via notre Chaos Proxy open source ([`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)) ; `47.81 fps` provient d'un vrai lien Telecom IPv6 ~300ms Chine↔LA.  
> **†** Les chiffres concurrents sont cités depuis les captures réelles `rd-bench` publiées par TailRemote. Une vidéo comparative brute sur la même machine est en cours d'enregistrement avec `v0.8.0-rc.2+`.

---

## Comparaison au quotidien

| Critère | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **Mauvais réseaux & pertes** | Réparation locale 0 ms (**56.27 fps** @ 240ms/2%) | 53.2 fps (sans FEC 0-RTT) | 45.8–49.3 fps (Parsec : 11 gels) | 11–33 fps (diaporama) |
| **Connexion sans VPN** | Sans VPN · P2P & IPv6 intégrés, sans compte | Tailscale / VPN requis | Moonlight : VPN/ports ; Parsec : cloud | Relais cloud, comptes ou auto-hébergé |
| **Écran secondaire sans noir** | Ratio adapté, écran principal allumé, retour auto | macOS headless uniquement | Souvent noir / mauvais ratio (Warp payant) | Pas d'écran virtuel adaptatif |
| **USB-C filaire 120 Hz** | Priorité auto (**120.0 fps**) | Non | Pas de priorité USB-C auto | Non |
| **Saisie & tactile mobile** | Gestes Mac, saisie directe, vibrations, empreinte | Navigateur uniquement | Saisie mobile maladroite | UI bureau réduite, sans vibration |
| **Contrôle IA open source** | CLI + MCP intégrés, sandbox virtuelle, double `Esc` | Script d'install seul | Non | Non |
| **Prix & confidentialité** | Gratuit · AGPL-3.0 + MIT · zéro télémétrie | Gratuit · AGPL-3.0 | Moonlight GPL · Parsec freemium | Comptes, abonnements ou paywalls |

- **Limites actuelles** : pas encore de client iOS/iPadOS ni d'hôte Linux ; sous Windows, l'écran virtuel utilise [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA (open source gratuit) et les vibrations `ViGEmBus`.

---

## Démarrage rapide

Demandez à votre agent IA de l'installer et de le vérifier :

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### Téléchargements (canaux anti-404)

Chaque version inclut `SHA256SUMS.txt` et des manifestes de mise à jour signés Ed25519 (`*.json.sig`).

| Plateforme | Prérequis | **Préversion `v0.8.0-rc.1`** *(en ligne)* | **Canal Stable GA** *(sûr pré-GA)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Hôte + Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Hôte + Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Page Latest Stable`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (Téléphone / Tablette / Pliable) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **Gatekeeper macOS & autorisations** : après copie manuelle depuis le DMG, exécutez une fois `xattr -dr com.apple.quarantine /Applications/VelaHost.app`. `./scripts/setup-local-signing.sh` préserve les autorisations lors des mises à jour.

---

## Sous le capot

Détails complets dans [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md).

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Architecture Vela v0.8" />
</picture>
</div>

<br />

- **Moteur `vela-rtc` en Rust pur** : **`DelayBoundedBbr`** (Direct QUIC `quinn`) / **`P2pDelayBoundedCubic`** (`iroh` P2P) + **`UnifiedRateController`** + **GCC** + **FEC Reed-Solomon 0-RTT** + **`2.0 ms` Micro-Burst Pacer** + **IPv6 double pile** + plancher RFC 9000 **`1200 B`** (PMTUD désactivé) ; **`StreamPerFrame`** sur LAN/USB-C.
- **120 Hz zéro-copie & écrans virtuels** : macOS **`CGVirtualDisplay`** (`60s` closed-GOP + netteté post-défilement), Windows VDD + 10-bit HDR PQ (BT.2020), Android NDK zéro-GC **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`.
- **Saisie, périphériques & coffre biométrique** : Touchpad Gestures 2.0, **`rolling-sentinel`** CJK/voix, manettes double vibration (`ViGEmBus`), **`AndroidKeyStore`** + **`BiometricPrompt`**.
- **Remote Computer Use open source (`vela` CLI + stdio `vela mcp` + `SKILL.md`)** : calque cyan lecture seule (**`vela guide`**), arbre AX/UIA disjoncteur **`80ms`** (lecture zéro des mots de passe), **échelle d'action 3 niveaux (L1/L2/L3)**, **`dry-run`** par défaut et **double `Esc`** d'urgence.

---

## Vela Pro Live *(Compagnon commercial optionnel · Aperçu)*

`Surfire/Vela` inclut tout le socle open source. Le copilote vocal + visuel temps réel avec HUD encoche macOS sera annoncé séparément sur [le site Vela](https://surfire.github.io/Vela/).

---

## Aussi par Surfire

- **[Lumen](https://github.com/Surfire/Lumen)** — Recherche disque à la milliseconde, Quick Switch Ouvrir/Enregistrer, surlignage PDF & IA locale gratuite sur macOS & Windows en Rust natif (MIT).

---

## Licence & marque

- **Moteur principal & applications (`v0.8+`)** : **[GNU AGPL-3.0-or-later](../../LICENSE)** (code source correspondant et compilation dans [SOURCE.md](../../SOURCE.md), option **double licence commerciale**).
- **Protocole, Skills, modèles de plugins & documentation** : `vela-protocol` ([`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)), [`SKILL.md`](../../SKILL.md), modèles de plugins, documentation et versions `v0.1–v0.7.x` restent définitivement **[MIT License](../../LICENSE-MIT)**.
- **Marque** : les licences couvrent le code uniquement ; le nom « Vela » et les logos officiels sont réservés aux versions officielles.
