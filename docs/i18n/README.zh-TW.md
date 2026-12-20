<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**不黑屏、免 VPN、跨國弱網也絲滑的開源副螢幕與遠端桌面**

*把手機、平板或另一台電腦變成 120Hz 高解析延伸螢幕。免帳號、零訂閱、不經過第三方雲端中轉；高鐵 5G 與跨國高掉包下不卡成投影片，還內建開源 AI 遠端控機底座，讓 AI 在虛擬副螢幕裡幹活、不搶你滑鼠。*

**[官方網站](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[實測數據](#實測數據)** &nbsp;·&nbsp; **[快速開始](#快速開始)** &nbsp;·&nbsp; **[底層技術原理](#底層技術原理)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)**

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
<b>繁體中文</b> ·
<a href="README.ja.md">日本語</a> ·
<a href="README.ko.md">한국어</a> ·
<a href="README.de.md">Deutsch</a> ·
<a href="README.fr.md">Français</a> ·
<a href="README.es.md">Español</a> ·
<a href="README.pt-BR.md">Português</a>
</sub>

</div>

<br />

- **跨國弱網不卡投影片** — 別的工具掉包就停下來苦等重傳、畫面凍成投影片；Vela 本地 0 毫秒瞬時補回掉包（0-RTT 糾錯），跨洲高延遲下依然絲滑跟手，停捲文字瞬間銳利。
- **120Hz 原生副螢幕，主螢幕不黑屏** — 插 USB-C 或連 Wi-Fi 跑滿原生 120Hz 零感延遲；自動依手機/平板比例產生清晰虛擬副螢幕，橫豎旋轉不黑屏，斷線視窗自動歸位。
- **為手機和平板量身打磨** — Mac 級多指觸控板手勢、直接打中文與語音輸入不污染剪貼簿、實體/虛擬手把雙馬達震動、手機指紋/面容一鍵遠端解鎖電腦。
- **開源 AI 遠端控機，不搶滑鼠** — 一句話接入 Antigravity / Claude Code / Codex；AI 優先在獨立虛擬副螢幕裡運作不搶主螢幕鍵鼠，支援唯讀畫圈指路，密碼框硬體級零讀取，雙擊 `Esc` 隨時急停。

---

## 實測數據

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 實測數據：240ms + 2% 掉包橫評與已驗證指標" />
</picture>
</div>

<br />

### Vela v0.8 已核驗實測結果

可透過 [`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) 與公開 GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776) 重現。

| 測試場景 | 實測結果 | 備註 |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s 壓測** | **119.77 fps** / **120.0 fps** | 0% 未恢復 · 47.3 Mbps · 最大幀間隔 11.8 ms · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% 掉幀 |
| **區域 WAN（`150ms + 1% 掉包`）** | **57.18 fps** | 0 未恢復幀 |
| **跨洲 WAN（`240ms + 2% 掉包`）** | **56.27 fps** | 0 未恢復幀 |
| **跨洲 WAN（`240ms + 3% 掉包`）** | **54.45 fps** | 0 未恢復幀 |
| **真實中美電信 IPv6**（~298–310ms RTT 含電信 QUIC 限速，3.5 Mbps 720p60） | **47.81 fps**（較舊版 6.33 fps 提升 **7.6×**） | **157.8 ms** p50 傳輸延遲（較 32,044 ms 降 **203×**） |
| **雲端 60s 5.11% 掉包 + 40–80ms 抖動壓測** | **2/2 PASS** | 3,272 幀 · `303.1 ms` 最大幀間隔（Run `50453302776`） |

### 產業公開參考對比（`240ms + 2% 掉包` 跨洲弱網）

| 工具 | 輸出幀率（`240ms + 2%`） | 說明 |
| :--- | :---: | :--- |
| **Vela v0.8（`vela-rtc`，Chaos Proxy\*）** | **56.27 fps** | 0 未恢復幀 · 另有真實中美 IPv6 **47.81 fps** 與 USB/LAN **120.0 fps** |
| **TailRemote v2.1†** | **53.2 fps** | LAN 56.1 fps（6.5% 掉幀） |
| **Moonlight + Sunshine†** | **49.3 fps** | 公開 `rd-bench` 參考 |
| **Parsec†** | **45.8 fps** | 11 次嚴重凍結 |
| **RustDesk†** | **33.0 fps** | 公開 `rd-bench` 參考 |
| **Windows RDP†** | **21.0 fps** | 公開 `rd-bench` 參考 |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | 弱網下卡成投影片 |

> **測試口徑透明說明：**  
> **\*** Vela `56.27 fps`（`240ms / 2%`）與 `119.77 fps`（LAN）使用真實加密 QUIC + H.264 透過開源 Chaos Proxy（[`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)）實測；`47.81 fps` 為真實 ~300ms 中國↔洛杉磯電信 IPv6 鏈路實測。  
> **†** 競品數據引用自 TailRemote 公開的 `rd-bench` 實機錄影結果，僅供透明參考。同機同網一鏡到底錄影橫評影片正隨 `v0.8.0-rc.2+` 錄製中——現在即可使用 `v0.8.0-rc.1` 重現我們的傳輸基準。

---

## 日常體驗對比

| 在意面向 | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **跨國弱網掉包** | 0 ms 本地瞬時糾錯（**56.27 fps** @ 240ms/2%） | 53.2 fps，無 0-RTT FEC 糾錯 | 45.8–49.3 fps，Parsec 出現 11 次嚴重凍結 | 11–33 fps，掉包即卡成投影片 |
| **出門免 VPN 直連** | 免 VPN · 內建 P2P 與 IPv6，免帳號 | 需自架 Tailscale / VPN | Moonlight 需 VPN/開埠，Parsec 走雲端 | 雲端中繼、帳號或自架伺服器 |
| **副螢幕不黑屏** | 符合手機/平板比例，主螢幕常亮，自動歸位 | 僅無頭 macOS | 常黑屏或比例錯位；Parsec 需付費 Warp | 無原生自適應虛擬副螢幕 |
| **USB-C 120Hz 有線** | 插線自動優先（**120.0 fps**） | 無 | 無自動 USB-C 優先 | 無 |
| **手機與平板打字/觸控** | Mac 級手勢、中文/語音直打、手把震動、指紋解鎖 | 僅瀏覽器觀看 | 行動端打字與觸控生硬 | 縮小版桌面 UI，無手把震動 |
| **開源 AI 遠端控機** | 內建 CLI + MCP、虛擬副螢幕沙盒、雙擊 `Esc` 急停 | 僅安裝腳本 | 無 | 無 |
| **費用、隱私與授權** | 免費 · AGPL-3.0 + MIT 協定層 · 零遙測 | 免費 · AGPL-3.0 | Moonlight GPL · Parsec 付費/訂閱 | 帳號限制、訂閱或商業付費 |

- **目前誠實限制**：尚未支援 iOS / iPadOS 客戶端與 Linux 主機；Windows 虛擬副螢幕需搭配免費開源 [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA，手把震動需 `ViGEmBus`；社群 macOS 建置為 Ad-hoc 簽章。

---

## 快速開始

直接請你的 AI 開發 Agent 自動安裝並驗證：

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### 下載通道（防 404 分階段指引）

所有發行檔案均隨附 `SHA256SUMS.txt` 校驗碼與 Ed25519 簽章更新清單（`*.json.sig`）。

| 平台 | 系統需求 | **`v0.8.0-rc.1` 預發布版** *(已上線)* | **Stable 正式版通道** *(Pre-GA 安全連結)* |
| :--- | :--- | :--- | :--- |
| **macOS**（主機 + 桌面 Viewer + `vela` CLI） | macOS 15.0+（Apple Silicon） | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`最新穩定版 (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows**（主機 + 桌面 Viewer） | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`免安裝 .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`最新穩定版發布頁`](https://github.com/Surfire/Vela/releases/latest) · [`免安裝 .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android**（手機 / 平板 / 摺疊機） | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`最新穩定版 (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS 首次啟動與持久權限說明**：從 `.dmg` 拖曳至 `/Applications` 後，首次開啟請執行 `xattr -dr com.apple.quarantine /Applications/VelaHost.app`。執行一次 `./scripts/setup-local-signing.sh` 可在日後應用內更新自動保留螢幕錄製與輔助使用權限。

---

## 底層技術原理

完整技術細節見 [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md)。

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 架構圖" />
</picture>
</div>

<br />

- **純 Rust `vela-rtc` 傳輸與擁塞控制**：結合 **`DelayBoundedBbr`**（Direct QUIC，`quinn`）/ **`P2pDelayBoundedCubic`**（`iroh` P2P）、**`UnifiedRateController`**、閉環 **GCC**、**0-RTT Reed-Solomon FEC** 與 **`2.0 ms` Micro-Burst Pacer**（支援 **IPv6 雙堆疊**），鎖定 RFC 9000 **`1200 B` 防卡死地板**（關閉 PMTUD）；區網與 USB-C 保持零冗餘 **`StreamPerFrame`**。
- **原生 120Hz 零拷貝與不黑屏虛擬副螢幕**：macOS **`CGVirtualDisplay`**（2x HiDPI、**`60s` closed-GOP** + 停捲清晰化）、Windows 穩態 VDD + 10-bit HDR PQ（BT.2020）、Android 零 GC NDK **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`。
- **輸入引擎、周邊與硬體保險庫**：觸控板手勢 2.0（不劫持邊緣返回）、**`rolling-sentinel`** 中文/語音直注（零剪貼簿污染）、雙馬達手把震動（Windows `ViGEmBus`），以及 **`AndroidKeyStore`** + **`BiometricPrompt`** 硬體加密鎖屏解鎖。
- **開源 Remote Computer Use 底座（`vela` CLI + stdio `vela mcp` + `SKILL.md`）**：內建唯讀青色引導層（**`vela guide`**）、**`80ms` 熔斷 AX/UIA 語意樹**（密碼欄位零讀取）、**三級操作階梯**（**L1 背景語意** → **L2 虛擬顯示沙盒** → **L3 主螢幕**）、預設 **`dry-run`** 與全域**雙擊 `Esc` 急停**。

---

## Vela Pro Live *（可選商業伴侶 · 預告）*

`Surfire/Vela` 已完整提供開源 120Hz 副螢幕、`vela-rtc`、零 VPN 傳輸與 `vela` CLI/MCP 底座。即時本地語音 + 視覺桌面副駕（Apple Silicon 本地或 BYOK、macOS 瀏海即時 HUD）將於 [Vela 官網](https://surfire.github.io/Vela/) 另行公布。

---

## Surfire 其他開源專案

- **[Lumen](https://github.com/Surfire/Lumen)** — 毫秒級全碟檔案搜尋、開啟/儲存對話框秒切、PDF 標註與免費離線 AI（macOS & Windows，原生 Rust，MIT）。

---

## 授權與商標聲明

- **核心引擎與應用程式（`v0.8+`）**：採用 **[GNU AGPL-3.0-or-later](../../LICENSE)**（對應原始碼與建置說明見 [SOURCE.md](../../SOURCE.md)），另提供 **商業雙授權（Commercial Dual-License）**。
- **協定、Skill、外掛範本與文件**：`vela-protocol`（[`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)）、[`SKILL.md`](../../SKILL.md)、外掛範本與文件維持 **[MIT License](../../LICENSE-MIT)**；`v0.1–v0.7.x` 歷史版本永久維持 **[MIT License](../../LICENSE-MIT)**。
- **商標聲明**：開源授權僅適用於原始碼，「Vela」名稱與官方圖示資產保留供官方發行版使用。
