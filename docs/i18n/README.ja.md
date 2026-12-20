<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**画面暗転なし・VPN 不要・高遅延やパケットロス回線でも滑らかなオープンソースのセカンドディスプレイ＆リモートデスクトップ。**

*アカウント不要・サブスク不要・クラウド中継なし。USB-C、Wi-Fi、インターネット経由でスマホ・タブレット・PC を 120Hz ネイティブ拡張画面に。仮想サブ画面内で動くオープンソース AI リモート操作も標準搭載し、あなたのマウスを奪いません。*

**[公式サイト](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[実測ベンチマーク](#実測ベンチマーク)** &nbsp;·&nbsp; **[クイックスタート](#クイックスタート)** &nbsp;·&nbsp; **[内部アーキテクチャ](#内部アーキテクチャ)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)**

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

</div>

<br />

- **待ち時間ゼロのパケット復元** — 他ツールが再送待ちで紙芝居のように固まる回線でも、Vela は 0 ms のローカル復元（0-RTT 誤り訂正）で大陸間 WAN でも滑らか。スクロール停止直後に文字がくっきり鮮明になります。
- **メイン画面を消さない 120Hz 仮想サブディスプレイ** — USB-C や Wi-Fi でネイティブ 120Hz 低遅延。スマホ・タブレットの比率に自動最適化され、縦横回転でも暗転せず、切断時は全ウィンドウが自動で元の画面へ戻ります。
- **スマホ・タブレットに最適化された操作感** — Mac 並みのマルチフィンガータッチパッド、クリップボードを汚さない日本語/中国語・音声入力、デュアルバイブ対応ゲームパッド、指紋/顔認証によるワンタップ PC ロック解除。
- **マウスを奪わないオープンソース AI リモート操作** — Antigravity / Claude Code / Codex を一文で連携。独立した仮想画面内で優先動作し、読み取り専用のガイド表示、パスワード欄のハードウェア遮断、ダブル `Esc` 即時停止を備えます。

---

## 実測ベンチマーク

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 ベンチマーク：240ms + 2% パケットロス比較と実測プロファイル" />
</picture>
</div>

<br />

### Vela v0.8 検証済み計測値

[`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) および公開 GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776) で再現可能です。

| シナリオ | 実測結果 | 備考 |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s 耐久** | **119.77 fps** / **120.0 fps** | 0% 未復元 · 47.3 Mbps · 最大間隔 11.8 ms · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% ドロップ |
| **地域 WAN（`150ms + 1% ロス`）** | **57.18 fps** | 0 未復元フレーム |
| **大陸間 WAN（`240ms + 2% ロス`）** | **56.27 fps** | 0 未復元フレーム |
| **大陸間 WAN（`240ms + 3% ロス`）** | **54.45 fps** | 0 未復元フレーム |
| **実回線 中国↔LA Telecom IPv6**（~298–310ms RTT・キャリア制限あり、3.5 Mbps 720p60） | **47.81 fps**（旧版 6.33 fps 比 **7.6×**） | **157.8 ms** p50 遅延（32,044 ms 比 **203×** 低減） |
| **クラウド 60s 5.11% ロス + 40–80ms ジッタ耐久** | **2/2 PASS** | 3,272 フレーム · 最大間隔 `303.1 ms`（Run `50453302776`） |

### 公開リファレンス比較（`240ms + 2% ロス` 大陸間 WAN）

| ツール | 配信 FPS（`240ms + 2%`） | 備考 |
| :--- | :---: | :--- |
| **Vela v0.8（`vela-rtc`、Chaos Proxy\*）** | **56.27 fps** | 0 未復元 · 実回線 中国↔LA IPv6 **47.81 fps**・USB/LAN **120.0 fps** |
| **TailRemote v2.1†** | **53.2 fps** | LAN 56.1 fps（6.5% ドロップ） |
| **Moonlight + Sunshine†** | **49.3 fps** | 公開 `rd-bench` |
| **Parsec†** | **45.8 fps** | 11 回の重大フリーズ |
| **RustDesk†** | **33.0 fps** | 公開 `rd-bench` |
| **Windows RDP†** | **21.0 fps** | 公開 `rd-bench` |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | パケットロスで紙芝居化 |

> **計測手法の透明性：**  
> **\*** Vela `56.27 fps`（`240ms / 2%`）・`119.77 fps`（LAN）はオープンソース Chaos Proxy（[`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)）経由の実暗号化 QUIC + H.264 計測値、`47.81 fps` は実回線 ~300ms 中国↔ロサンゼルス Telecom IPv6 での計測値です。  
> **†** 競合数値は透明性ある参考として TailRemote 公開 `rd-bench` 実画面キャプチャ結果を引用しています。同一マシン・同一ネットワークの無編集比較動画は `v0.8.0-rc.2+` で収録中です。

---

## 日常利用での比較

| 比較項目 | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **弱回線・パケットロス** | 0 ms ローカル復元（**56.27 fps** @ 240ms/2%） | 53.2 fps（0-RTT FEC なし） | 45.8–49.3 fps（Parsec 重大フリーズ 11 回） | 11–33 fps（紙芝居化） |
| **外出先の VPN 不要接続** | VPN 不要・P2P＆IPv6 内蔵・アカウント不要 | Tailscale / VPN 必須 | Moonlight は VPN/ポート開放、Parsec はクラウド | クラウド中継・アカウント・自前サーバ |
| **暗転なしセカンド画面** | 比率自動一致・主画面点灯・切断時自動復帰 | ヘッドレス macOS のみ | 暗転や比率ズレ多発（Parsec は有料 Warp） | ネイティブ仮想画面なし |
| **120Hz 有線 USB-C** | 自動優先（**120.0 fps**） | なし | 自動優先なし | なし |
| **モバイル入力・操作性** | Mac 風ジェスチャ・直接入力・振動・指紋解除 | ブラウザのみ | モバイル入力が扱いにくい | 縮小デスクトップ UI・振動なし |
| **AI リモート操作** | CLI + MCP 内蔵・仮想画面サンドボックス・ダブル `Esc` | インストール手順のみ | なし | なし |
| **価格・プライバシー** | 無料 · AGPL-3.0 + MIT プロトコル · テレメトリゼロ | 無料 · AGPL-3.0 | Moonlight GPL · Parsec 有料プランあり | アカウント・サブスク・商用課金 |

- **正直な制限事項**：現在 iOS / iPadOS ビューアおよび Linux ホストは未対応です。Windows 仮想ディスプレイには無料オープンソースの [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA、ゲームパッド振動には `ViGEmBus` が必要です。

---

## クイックスタート

AI コーディングエージェントにセットアップを任せる場合：

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### ダウンロード（404 防止チャネル案内）

すべてのバイナリに `SHA256SUMS.txt` と Ed25519 署名マニフェスト（`*.json.sig`）が付属します。

| プラットフォーム | 動作要件 | **`v0.8.0-rc.1` プレリリース** *(配信中)* | **Stable GA チャネル** *(Pre-GA 404 回避)* |
| :--- | :--- | :--- | :--- |
| **macOS**（Host + Desktop Viewer + `vela` CLI） | macOS 15.0+（Apple Silicon） | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows**（Host + Desktop Viewer） | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Latest Stable ページ`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android**（スマホ / タブレット / 折りたたみ） | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS Gatekeeper と権限維持**：手動 DMG インストール後に `xattr -dr com.apple.quarantine /Applications/VelaHost.app` を 1 度実行してください。`./scripts/setup-local-signing.sh` を一度実行すると更新後も画面収録・アクセシビリティ権限を維持できます。

---

## 内部アーキテクチャ

詳細は [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md) をご覧ください。

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 アーキテクチャ図" />
</picture>
</div>

<br />

- **純 Rust `vela-rtc` 輸送・輻輳制御**：**`DelayBoundedBbr`**（Direct QUIC `quinn`）/ **`P2pDelayBoundedCubic`**（`iroh` P2P）+ **`UnifiedRateController`** + 閉ループ **GCC** + **0-RTT Reed-Solomon FEC** + **`2.0 ms` Micro-Burst Pacer** + **IPv6 デュアルスタック** + RFC 9000 **`1200 B` フロア**（PMTUD オフ）。LAN / USB-C ではオーバーヘッドゼロの **`StreamPerFrame`** を維持。
- **120Hz ゼロコピー＆仮想ディスプレイ**：macOS **`CGVirtualDisplay`**（`60s` closed-GOP＋スクロール停止鮮明化）、Windows 安定化 VDD + 10-bit HDR PQ（BT.2020）、Android ゼロ GC NDK **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`。
- **入力・周辺機器・生体認証ボールト**：Touchpad Gestures 2.0、**`rolling-sentinel`** CJK/音声 IME、デュアルバイブ対応コントローラ（Windows `ViGEmBus`）、**`AndroidKeyStore`** + **`BiometricPrompt`** ロック解除。
- **オープンソース Remote Computer Use（`vela` CLI + stdio `vela mcp` + `SKILL.md`）**：読み取り専用シアンオーバーレイ（**`vela guide`**）、**`80ms` サーキットブレーカー AX/UIA セマンティック層**（パスワード欄非読み取り）、**3 段階アクションラダー（L1 背景意味操作 / L2 仮想ディスプレイサンドボックス / L3 主画面）**、デフォルト **`dry-run`**、グローバル**ダブル `Esc` 緊急停止**。

---

## Vela Pro Live *（オプション商用コンパニオン · プレビュー）*

`Surfire/Vela` 本体で 120Hz 仮想画面、`vela-rtc`、VPN 不要接続、`vela` CLI/MCP 基盤をすべて利用できます。Apple Silicon ローカル（または BYOK）のリアルタイム音声＋視覚コパイロットは [公式サイト](https://surfire.github.io/Vela/) で順次公開予定です。

---

## Surfire のその他のオープンソース

- **[Lumen](https://github.com/Surfire/Lumen)** — macOS / Windows 向けネイティブ Rust ミリ秒全ディスク検索、Open/Save クイックスイッチ、PDF ハイライト＆無料オフライン AI（MIT）。

---

## ライセンスと商標

- **コアエンジン＆アプリ（`v0.8+`）**：**[GNU AGPL-3.0-or-later](../../LICENSE)**（対応ソースコードとビルド手順は [SOURCE.md](../../SOURCE.md)、**商用デュアルライセンス**も提供）。
- **プロトコル・スキル・プラグインテンプレート・ドキュメント**：`vela-protocol`（[`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)）、[`SKILL.md`](../../SKILL.md)、プラグインテンプレート、ドキュメントおよび `v0.1–v0.7.x` 過去リリースは永久に **[MIT License](../../LICENSE-MIT)** です。
- **商標表示**：ライセンスはソースコードのみに適用され、「Vela」名称および公式ロゴ資産は公式リリース専用です。
