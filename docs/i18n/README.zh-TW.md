<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**把你的 Android 平板或手機，變成 Mac 與 Windows 的 120Hz 不黑屏延伸副螢幕與免 VPN 遠端桌面。**

*純 Rust `vela-rtc`（`DelayBoundedBbr`（Direct QUIC）/ `P2pDelayBoundedCubic`（`iroh` P2P）+ `UnifiedRateController` + GCC + 0-RTT Reed-Solomon FEC + 平滑 Pacer + IPv6 雙堆疊）· 區網 / USB-C 原生 120Hz 零拷貝 · 不黑主螢幕自適應虛擬副螢幕 · `AdaptivePlayoutPacer` 行動端弱網平滑 · 開源 `vela` CLI / MCP（`vela guide` + L1/L2/L3 非侵入操作階梯）*

**[官方網站](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1 預發布](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[實測基準](#實測基準rd-bench)** &nbsp;·&nbsp; **[架構文件](../../docs/ARCHITECTURE.md)**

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

<!-- UPCOMING_DEMO_20S_SLOT: 20 秒實機兩刀法演示（docs/assets/demo-20s.mp4）。第一刀：同機同網弱網分割畫面（0-RTT Reed-Solomon FEC 防卡頓 + 停捲文字秒銳利）；第二刀：120Hz 零拷貝不黑屏虛擬副螢幕旋轉、行動端原生觸控與輸入法、指紋解鎖及 4 秒 Vela Pro Live 預告。 -->

</div>

<br />

> 多數遠端桌面工具總逼人妥協：跨洲或 5G 弱網只要掉一個封包就得乾等整整 240 ms 重傳；把平板當副螢幕時電腦主螢幕跟著變黑；出門連線還得另外架設 VPN；或是忍受瀏覽器延遲與破碎的中文輸入體驗。
>
> **Vela 是一套原生 Rust 打造的跨螢幕與遠端桌面工具，零帳號、零遙測、免強制 VPN。** 在區網與 USB-C 下以 120Hz 零拷貝運行且實體主螢幕全程保持亮屏；在掉包弱網下啟用純 Rust **`vela-rtc`** 引擎（`DelayBoundedBbr`（Direct QUIC）/ `P2pDelayBoundedCubic`（`iroh` P2P）+ `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + 平滑微突發 Pacer + IPv6 雙堆疊），並鎖定 RFC 9000 **`1200 B` 防卡死隧道地板**，於接收端 0 ms 本地數學還原掉包。

---

## 快速開始

直接請你的 AI 開發 Agent 自動安裝並驗證：

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### 下載通道（防 404 分階段指引）

所有發行檔案均隨附 `SHA256SUMS.txt` 校驗碼與 Ed25519 簽章更新清單（`*.json.sig`）。

| 平台 | 系統需求 | **`v0.8.0-rc.1` 預發布版** *(已上線，含 `vela-rtc` 與 `vela` CLI/MCP)* | **Stable 正式版通道** *(Pre-GA 防 404 安全連結)* |
| :--- | :--- | :--- | :--- |
| **macOS**（主機 + 桌面 Viewer + `vela` CLI） | macOS 15.0+（Apple Silicon） | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`最新穩定版 (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows**（主機 + 桌面 Viewer） | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`免安裝 .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`最新穩定版發布頁`](https://github.com/Surfire/Vela/releases/latest) · [`免安裝 .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android**（手機 / 平板 / 摺疊機） | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`最新穩定版 (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS 首次啟動與持久權限說明**：  
> 社群版 macOS 建置目前為 Ad-hoc 簽章。從 `.dmg` 拖曳至 `/Applications` 後，首次開啟請先於終端機執行一次：
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> 若希望日後應用內更新自動保留「螢幕錄製」與「輔助使用」權限，可執行一次 `./scripts/setup-local-signing.sh` 建立本機持久簽章憑證。

---

## 核心架構：`vela-rtc`、零 VPN 傳輸與開源 Remote Computer Use

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 架構圖" />
</picture>
</div>

<br />

- **純 Rust `vela-rtc` 弱網自適應媒體引擎**：結合 **`DelayBoundedBbr`**（Direct QUIC）/ **`P2pDelayBoundedCubic`**（`iroh` P2P）、**`UnifiedRateController`**、**GCC 閉環碼控**、**0-RTT Reed-Solomon FEC** 與平滑 Micro-Burst Pacer，支援 **IPv6 雙堆疊**，並鎖定 RFC 9000 **`1200 B` 防卡死地板**；區網與 USB-C 則保持零冗餘 `StreamPerFrame`。
- **原生 120Hz 零拷貝與不黑屏虛擬副螢幕**：macOS `CGVirtualDisplay`（2x HiDPI、`60s` 閉環 GOP + 停捲清晰化）、Windows 穩態 VDD + 10-bit HDR PQ、Android 零 GC NDK + **`AdaptivePlayoutPacer`** 弱網平滑（鍵鼠/切背景/旋屏絲滑恢復）。
- **開源 Remote Computer Use 底座（`vela` CLI + stdio `vela mcp` + `SKILL.md`）**：內建唯讀青色引導層（**`vela guide`**）、**80ms 熔斷 AX/UIA 語意層**（密碼欄位硬性零讀取）、**三級非侵入操作階梯**（**L1 背景語意** → **L2 虛擬顯示沙盒** → **L3 主螢幕**）、預設 `dry-run` 與全域**雙擊 `Esc` 急停**。

---

## 競品對比與目前限制

| 項目 | **Vela v0.8（AGPL-3.0 + MIT 協議層）** | TailRemote v2.1 | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **弱網掉包恢復** | **`vela-rtc`**（0-RTT RS FEC + GCC + Pacer） | 自研 C WebRTC | UDP RTP/FEC | 私有 BUD | TCP / UDP / 中繼 | 私有 DeskRT |
| **免 VPN 遠端連線** | 內建 `iroh` P2P + IPv6 雙堆疊 | 需 Tailscale / VPN | 手動開埠 / VPN | 雲端仲介 | 自架 / 中繼 | 雲端中繼 |
| **不黑主螢幕虛擬副螢幕** | macOS 原生 + Win VDD（斷線自動歸位） | 無頭 macOS | 第三方 VDD | 付費 Warp | 有限 | 無 |
| **USB-C 有線低延遲** | 自動優先（`adb reverse`） | 無 | 手動分享 | 無 | 無 | 無 |
| **原生 120Hz 行動端 + 手把震動** | Android NDK + `AdaptivePlayoutPacer` + 震動 | 僅瀏覽器 | 原生 + 震動 | Android Beta | 原生（無震動） | 原生 |
| **開源 Agent CLI / MCP** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 | 僅 `SKILL.md` | 無 | 無 | 無 | 無 |
| **iOS / iPadOS 客戶端** | **尚未支援** | 任意瀏覽器 | 支援 | 無 | 支援 | 支援 |

- **目前誠實限制**：尚未支援 iOS / iPadOS 客戶端與 Linux 主機；Windows 虛擬副螢幕需搭配免費開源 MTT VDD / SudoVDA，手把震動需 `ViGEmBus`；同機同網 `rd-bench` 實機錄製正進行中。

---

## 實測基準（`rd-bench`）

我們嚴守**同口徑鐵律**：絕不將內部預編碼傳輸模擬數據或偽造數值與競品實機錄影混表比較。使用未修改 [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) 的同硬體、同網路實拍（對比 **Vela v0.8** 與 **TailRemote v2.1**、**Moonlight**、**Parsec**、**RustDesk**、**AnyDesk**）目前正在進行中，完成後將連同 40 Mbps 原始錄影、完整重現指令與 `SHA256SUMS.txt` 一併公布。

<!-- UPCOMING_RDBENCH_SVG_SLOT: 實拍數據回填後恢復渲染 docs/assets/benchmark-template-{dark,light}.svg
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 能力矩陣與 rd-bench 實測槽位" />
</picture>
</div>
-->

---

## Vela Pro Live *（可選商業伴侶 · 預告）*

`Surfire/Vela` 已完整提供開源 120Hz 跨螢幕、純 Rust `vela-rtc`、零 VPN 傳輸與 `vela` CLI/MCP 底座。若你需要即時本地語音 + 視覺桌面副駕（Apple Silicon 本地或 BYOK、macOS 瀏海即時 HUD 與行動端語音跨屏調度），可關注 [Vela 官網](https://surfire.github.io/Vela/) 後續公布的 **Vela Pro Live** 預告（搶先通知將隨後續預覽版於官網公布）。

---

## Surfire 其他開源專案

- **[Lumen](https://github.com/Surfire/Lumen)** — 毫秒級全碟檔案搜尋、開啟/儲存對話框秒切、PDF 標註與免費離線 AI（macOS & Windows，原生 Rust，MIT）。

---

## 授權與商標聲明

- **核心引擎與應用程式（`v0.8+`）**：採用 **[GNU AGPL-3.0-or-later](../../LICENSE)**，另提供 **商業雙授權（Commercial Dual-License）**。
- **協定、Skill 與文件**：`vela-protocol`、`SKILL.md` 與文件維持 **MIT License**；`v0.1–v0.7.x` 歷史版本永久維持 **MIT License**。
- **商標聲明**：開源授權僅適用於原始碼，「Vela」名稱與官方圖示資產保留供官方發行版使用。
