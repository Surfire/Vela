<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Android タブレットやスマートフォンを、macOS / Windows の 120Hz 画面暗転なしセカンドディスプレイ＆VPN 不要リモートデスクトップに変えるネイティブ Rust スイート。**

*純 Rust `vela-rtc`（`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + 0-RTT Reed-Solomon FEC + スムーズ Pacer + IPv6 デュアルスタック）· LAN / USB-C ネイティブ 120Hz ゼロコピー · メイン画面常時オンの仮想サブディスプレイ · `AdaptivePlayoutPacer` · オープンソース `vela` CLI / MCP（`vela guide` + L1/L2/L3 アクションラダー）*

**[公式サイト](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[ベンチマーク](#実測ベンチマークrd-bench)** &nbsp;·&nbsp; **[アーキテクチャ](../../docs/ARCHITECTURE.md)**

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
<b>日本語</b> ·
<a href="README.ko.md">한국어</a> ·
<a href="README.de.md">Deutsch</a> ·
<a href="README.fr.md">Français</a> ·
<a href="README.es.md">Español</a> ·
<a href="README.pt-BR.md">Português</a>
</sub>

<!-- UPCOMING_DEMO_20S_SLOT: 20 秒実機デモ動画（docs/assets/demo-20s.mp4）。Cut 1：同一マシン・同一高遅延 WAN 分割比較（0-RTT RS FEC の滑らかさとスクロール停止直後の鮮明な文字描画）。Cut 2：120Hz ゼロコピー仮想サブディスプレイ回転、ネイティブタッチ／IME、生体認証ロック解除、および 4 秒間の Vela Pro Live プレビュー。 -->

</div>

<br />

> 従来のリモートデスクトップは、高遅延 WAN でパケットを 1 つ落とすだけで 240 ms の再送待ちフリーズが起きたり、タブレット拡張時にメイン画面が暗転したり、外出先からの接続に別途 VPN 構築を強いられたりします。
>
> **Vela はアカウント不要・テレメトリゼロ・VPN 必須なしのネイティブ Rust リモートディスプレイ＆デスクトップツールです。** LAN / USB-C ではメイン画面をつけたまま最大 120Hz ゼロコピー動作し、パケットロスの多い 5G / 大陸間 WAN では純 Rust の **`vela-rtc`**（`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + スムーズ Pacer + IPv6 デュアルスタック、RFC 9000 **`1200 B` 固定フロア**）が 0 ms でローカル復元します。

---

## クイックスタート

AI コーディングエージェントにセットアップを任せる場合：

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### ダウンロード（404 防止チャネル案内）

すべてのバイナリに `SHA256SUMS.txt` と Ed25519 署名済みアップデートマニフェスト（`*.json.sig`）が付属します。

| プラットフォーム | 動作要件 | **`v0.8.0-rc.1` プレリリース** *(配信中・`vela-rtc` & `vela` CLI/MCP 収録)* | **Stable GA チャネル** *(Pre-GA 404 回避リンク)* |
| :--- | :--- | :--- | :--- |
| **macOS**（Host + Desktop Viewer + `vela` CLI） | macOS 15.0+（Apple Silicon） | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows**（Host + Desktop Viewer） | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Latest Stable ページ`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android**（スマホ / タブレット / 折りたたみ） | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS Gatekeeper と権限維持について**：  
> コミュニティ向け macOS ビルドは Ad-hoc 署名です。`.dmg` から `/Applications` にコピーした後、初回起動前に 1 度だけ次を実行してください：
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> アプリ内アップデート後も「画面収録」「アクセシビリティ」権限を維持するには、`./scripts/setup-local-signing.sh` を一度実行してローカル永続署名を作成してください。

---

## アーキテクチャ：`vela-rtc`、VPN 不要トランスポート＆オープンソース Remote Computer Use

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 アーキテクチャ図" />
</picture>
</div>

<br />

- **純 Rust `vela-rtc` 適応リアルタイムメディアエンジン**：`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + スムーズマイクロバースト Pacer + **IPv6 デュアルスタック**。RFC 9000 **`1200 B` フロア**でトンネル詰まりを防止しつつ、LAN / USB-C ではオーバーヘッドゼロの `StreamPerFrame` を維持。
- **120Hz ゼロコピー＆メイン画面常時オン仮想ディスプレイ**：macOS `CGVirtualDisplay`（`60s` クローズド GOP＋スクロール停止直後の鮮明化）、Windows 安定化 VDD + 10-bit HDR PQ、Android ゼロ GC NDK + **`AdaptivePlayoutPacer`**（キーボード・バックグラウンド復帰・画面回転の滑らかな回復）。
- **オープンソース Remote Computer Use（`vela` CLI + stdio `vela mcp` + `SKILL.md`）**：読み取り専用シアンオーバーレイ（**`vela guide`**）、80ms サーキットブレーカー付き AX/UIA セマンティック層（パスワード欄は完全非読み取り）、**3 段階非侵入アクションラダー（L1 バックグラウンド意味操作 / L2 仮想ディスプレイサンドボックス / L3 メイン画面）**、デフォルト `dry-run`、およびグローバル **`Esc` 2 回押し緊急停止**。

---

## 機能比較と現在の制限

| 機能 | **Vela v0.8 (AGPL-3.0 + MIT プロトコル)** | TailRemote v2.1 | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **高ロス WAN 回復** | **`vela-rtc`**（0-RTT RS FEC + GCC + Pacer） | 独自 C WebRTC | UDP RTP/FEC | 独自 BUD | TCP / UDP / Relay | 独自 DeskRT |
| **VPN 不要リモート接続** | 内蔵 `iroh` P2P + IPv6 デュアルスタック | Tailscale 等が必要 | 手動ポート / VPN | クラウド仲介 | 自前 / 中継 | クラウド中継 |
| **画面暗転なし仮想ディスプレイ** | macOS ネイティブ + Win VDD（切断時自動復帰） | ヘッドレス macOS | サードパーティ VDD | 有料 Warp | 限定的 | なし |
| **USB-C 有線低遅延モード** | 自動優先 (`adb reverse`) | なし | 手動テザリング | なし | なし | なし |
| **120Hz モバイル＋振動対応** | Android NDK + `AdaptivePlayoutPacer` + 振動 | ブラウザのみ | ネイティブ + 振動 | Android Beta | ネイティブ（振動なし） | ネイティブ |
| **Agent CLI / MCP サンドボックス** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 | `SKILL.md` のみ | なし | なし | なし | なし |
| **iOS / iPadOS ビューア** | **未対応** | 任意ブラウザ | 対応 | なし | 対応 | 対応 |

- **正直な制限事項**：現在 iOS / iPadOS ビューアおよび Linux ホストは未対応です。Windows の仮想ディスプレイには無料オープンソースの MTT VDD / SudoVDA、ゲームパッド振動には `ViGEmBus` が必要です。

---

## 実測ベンチマーク（`rd-bench`）

同一条件の原則を徹底し、事前エンコードのシミュレーション数値や捏造データは他アプリとの比較表に混在させません。未改変の [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) を用いた同一ハードウェア・同一ネットワークでの実機キャプチャ（**Vela v0.8** vs **TailRemote v2.1**、**Moonlight**、**Parsec**、**RustDesk**、**AnyDesk**）を現在収録中であり、完了後に 40 Mbps 生録画・完全な再現コマンド・`SHA256SUMS.txt` とあわせて公開します。

<!-- UPCOMING_RDBENCH_SVG_SLOT: 実測データ公開後に docs/assets/benchmark-template-{dark,light}.svg を復元
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 比較と rd-bench スロット" />
</picture>
</div>
-->

---

## Vela Pro Live *（オプション商用コンパニオン · プレビュー）*

`Surfire/Vela` 本体で 120Hz 仮想ディスプレイ、純 Rust `vela-rtc`、VPN 不要接続、`vela` CLI/MCP 基盤をすべてオープンソースで利用できます。Apple Silicon ローカル（または BYOK）のリアルタイム音声＋視覚デスクトップコパイロット（macOS ノッチ HUD 等）については、[公式サイト](https://surfire.github.io/Vela/) の **Vela Pro Live** プレビューをご覧ください（早期案内は公式サイトで順次公開予定）。

---

## Surfire のその他のオープンソース

- **[Lumen](https://github.com/Surfire/Lumen)** — macOS / Windows 向けネイティブ Rust ミリ秒全ディスク検索、Open/Save クイックスイッチ、PDF ハイライト＆無料オフライン AI（MIT）。

---

## ライセンスと商標

- **コアエンジン＆アプリ（`v0.8+`）**：**[GNU AGPL-3.0-or-later](../../LICENSE)**（プロプライエタリ組み込み向けの**商用デュアルライセンス**も提供）。
- **プロトコル・スキル・ドキュメント**：`vela-protocol`、`SKILL.md`、ドキュメントは **MIT License**。`v0.1–v0.7.x` 過去リリースも永久に **MIT License** です。
- **商標表示**：ライセンスはソースコードのみに適用され、「Vela」名称および公式ロゴ資産は公式リリース専用です。
