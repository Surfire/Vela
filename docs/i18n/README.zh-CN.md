<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**不黑屏、免 VPN、跨国弱网也丝滑的开源副屏与远程桌面**

*把手机、平板或另一台电脑变成 120Hz 高清扩展屏。免账号、零订阅、不经过第三方云中转；高铁 5G 与跨国高丢包下不卡成 PPT，还自带开源 AI 远程控机底座，让 AI 在虚拟副屏里干活、不抢你鼠标。*

**[官网主页](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[实测数据](#实测数据)** &nbsp;·&nbsp; **[快速上手](#快速上手)** &nbsp;·&nbsp; **[底层技术原理](#底层技术原理)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.4](https://github.com/Surfire/Vela/releases/tag/v0.8.4)**

<p>
  <a href="https://github.com/Surfire/Vela/releases/tag/v0.8.4"><img src="https://img.shields.io/github/v/release/Surfire/Vela?style=flat-square&color=0284c7&label=Release" alt="Latest Release" /></a>
  <a href="https://github.com/Surfire/Vela/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Surfire/Vela/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status" /></a>
  <img src="https://img.shields.io/badge/Host-macOS_15%2B_(Apple_Silicon)_%7C_Windows_10%2F11_x64-1e293b?style=flat-square" alt="Host Platforms" />
  <img src="https://img.shields.io/badge/Viewer-Android_10%2B_%7C_macOS_%7C_Windows-0f172a?style=flat-square" alt="Viewer Platforms" />
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/License-AGPL--3.0--or--later_%2B_MIT_Protocol-16a34a?style=flat-square" alt="AGPL-3.0-or-later + MIT Protocol" /></a>
</p>

<sub>
<a href="../../README.md">English</a> ·
<b>简体中文</b> ·
<a href="README.zh-TW.md">繁體中文</a> ·
<a href="README.ja.md">日本語</a> ·
<a href="README.ko.md">한국어</a> ·
<a href="README.de.md">Deutsch</a> ·
<a href="README.fr.md">Français</a> ·
<a href="README.es.md">Español</a> ·
<a href="README.pt-BR.md">Português</a>
</sub>

</div>

<br />

- **跨国弱网不卡 PPT** — 别人丢包就停下来苦等重传、画面冻成 PPT；Vela 本地 0 毫秒瞬时补回丢包（0-RTT 纠错），跨洲高延迟下依然丝滑跟手，停滚文字瞬间锐利。
- **120Hz 原生副屏，主屏不黑屏** — 插 USB-C 或连 Wi-Fi 跑满原生 120Hz 零感延迟；自动按手机/平板比例生成高清虚拟副屏，横竖屏旋转不黑屏，断开窗口自动归位。
- **为手机和平板量身打磨** — Mac 级多指触控板手势、直接打中文和语音输入不串剪贴板、实体/虚拟手柄双马达震动、手机指纹/面容一键远程解锁电脑。
- **开源 AI 远程控机，不抢鼠标** — 一句话接入 Antigravity / Claude Code / Codex；AI 优先在独立虚拟副屏里干活不抢主屏键鼠，支持只读画圈指路，密码框硬件级零读取，双击 `Esc` 随时一键急停。

---

## 实测数据

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 实测数据：240ms + 2% 丢包横评与已核验指标" />
</picture>
</div>

<br />

### Vela v0.8 已核验实测结果

可通过 [`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) 与公开 GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776) 复现。

| 测试场景 | 实测结果 | 备注 |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s 压测** | **119.77 fps** / **120.0 fps** | 0% 未恢复 · 47.3 Mbps · 最大帧间隔 11.8 ms · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% 丢帧 |
| **区域 WAN（`150ms + 1% 丢包`）** | **57.18 fps** | 0 未恢复帧 |
| **跨洲 WAN（`240ms + 2% 丢包`）** | **56.27 fps** | 0 未恢复帧 |
| **跨洲 WAN（`240ms + 3% 丢包`）** | **54.45 fps** | 0 未恢复帧 |
| **真实中美电信 IPv6**（~298–310ms RTT 含运营商 QUIC 限速，3.5 Mbps 720p60） | **47.81 fps**（较旧版 6.33 fps 提升 **7.6×**） | **157.8 ms** p50 传输延迟（较 32,044 ms 降 **203×**） |
| **云端 60s 5.11% 丢包 + 40–80ms 抖动压测** | **2/2 PASS** | 3,272 帧 · `303.1 ms` 最大帧间隔（Run `50453302776`） |

### 行业公开参考对比（`240ms + 2% 丢包` 跨洲弱网）

| 工具 | 输出帧率（`240ms + 2%`） | 说明 |
| :--- | :---: | :--- |
| **Vela v0.8（`vela-rtc`，Chaos Proxy\*）** | **56.27 fps** | 0 未恢复帧 · 另有真实中美 IPv6 **47.81 fps** 与 USB/LAN **120.0 fps** |
| **TailRemote v2.1†** | **53.2 fps** | LAN 56.1 fps（6.5% 丢帧） |
| **Moonlight + Sunshine†** | **49.3 fps** | 公开 `rd-bench` 参考 |
| **Parsec†** | **45.8 fps** | 11 次严重卡顿冻结 |
| **RustDesk†** | **33.0 fps** | 公开 `rd-bench` 参考 |
| **Windows RDP†** | **21.0 fps** | 公开 `rd-bench` 参考 |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | 弱网下卡成 PPT |

> **测试口径透明说明：**  
> **\*** Vela `56.27 fps`（`240ms / 2%`）与 `119.77 fps`（LAN）使用真实加密 QUIC + H.264 通过开源 Chaos Proxy（[`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)）实测；`47.81 fps` 为真实 ~300ms 中国↔洛杉矶电信 IPv6 链路实测。  
> **†** 竞品数据引用自 TailRemote 公开的 `rd-bench` 实机录屏测试结果，仅供透明参考。开源同机同网横评工具链位于 `benchmarks/vela-bench/`，现在即可使用 `v0.8.4` 自行复现传输层基准。

---

## 日常体验对比

| 你在意什么 | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **跨国弱网丢包** | 0 ms 本地瞬时纠错（**56.27 fps** @ 240ms/2%） | 53.2 fps，无 0-RTT FEC 纠错 | 45.8–49.3 fps，Parsec 出现 11 次严重冻结 | 11–33 fps，丢包即卡成 PPT |
| **出门免 VPN 直连** | 免 VPN · 内置 P2P 与 IPv6，免账号 | 需自搭 Tailscale / VPN | Moonlight 需 VPN/开端口，Parsec 走云端 | 云中转、账号或自建服务器 |
| **副屏不黑屏** | 自动匹配手机/平板比例，主屏常亮，自动归位 | 仅无头 macOS | 常黑屏或比例错位；Parsec 需付费 Warp | 无原生自适应虚拟副屏 |
| **USB-C 120Hz 有线** | 插线自动优先（**120.0 fps**） | 无 | 无自动 USB-C 优先 | 无 |
| **手机与平板打字/触控** | Mac 级手势、中文/语音直打、手柄震动、指纹解锁 | 仅浏览器观看 | 移动端打字与触控生硬 | 缩小版桌面 UI，无手柄震动 |
| **开源 AI 远程控机** | 内置 CLI + MCP、虚拟副屏沙盒、双击 `Esc` 急停 | 仅安装脚本 | 无 | 无 |
| **费用、隐私与协议** | 免费 · AGPL-3.0 + MIT 协议层 · 零遥测 | 免费 · AGPL-3.0 | Moonlight GPL · Parsec 付费/订阅 | 账号限制、订阅或商业付费 |

### 当前局限（坦诚说明）
- **暂不支持 iOS / iPadOS 客户端** — 如需 iPad 或 iPhone 观看端，可选 TailRemote（浏览器）、Moonlight、RustDesk 或 AnyDesk。
- **暂不支持 Linux 宿主** — 当前支持 Apple Silicon macOS 15+ 与 Windows 10 (2004+) / 11 (x64)。
- **Windows 虚拟副屏与手柄震动需免费开源驱动** — 分别使用 [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA 与 `ViGEmBus`。
- **社区 macOS 构建采用 ad-hoc 签名** — 手动升级后可能需要重新授予辅助功能与录屏权限。

---

## 快速上手

直接让你的 AI 编程 Agent 自动安装并验证：

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### 下载通道（防 404 分阶段指引）

所有发行包均附带 `SHA256SUMS.txt` 校验文件与 Ed25519 签名更新清单（`*.json.sig`）。

| 平台 | 系统要求 | **`v0.8.4` 正式版** *(直链下载)* | **滚动最新通道** |
| :--- | :--- | :--- | :--- |
| **macOS**（宿主 + 桌面 Viewer + `vela` CLI） | macOS 15.0+（Apple Silicon） | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`最新稳定版 (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows**（宿主 + 桌面 Viewer） | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.4-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-0.8.4-win64-setup.exe) · [`便携版 .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-windows-x64-portable.zip) | [`最新稳定版发布页`](https://github.com/Surfire/Vela/releases/latest) · [`便携版 .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android**（手机 / 平板 / 折叠屏） | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.4/Vela-android-arm64.apk) | [`最新稳定版 (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS 安装与升级权限**
> 从 `.dmg` 拖入 `/Applications` 后首次打开前请执行一次：
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
>
> 社区构建采用 ad-hoc 签名，请在能直接操作 Mac 时升级。如果 Vela 显示「核心权限待开启」，在「系统设置 → 隐私与安全性」中为新版 VelaHost 开启「辅助功能」和「录屏与系统录音」。若旧条目已开启但仍提示缺少权限，在对应列表中移除旧条目，再添加 `/Applications/VelaHost.app` 并开启权限。退出并重新打开 Vela。
>
> 如需使用基于本机签名的应用内更新，可在 Mac 上从仓库目录运行 `./scripts/setup-local-signing.sh`。首次切换到本机签名后可能需要重新授权。

**3 步连上电脑**：
1. 在 Mac 或 Windows 启动 **Vela** 并授予屏幕录制/辅助功能权限（Windows 如需锁屏/UAC 解锁可勾选 `VelaHostService`；如需虚拟副屏请安装 [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) 或 SudoVDA）。
2. 在安卓手机/平板安装 **`Vela-android-arm64.apk`**（或在另一台电脑打开内置桌面 Viewer）。
3. 同 Wi-Fi 点击自动发现的主机（`_vela._udp`）、直插 USB-C（`adb reverse tcp:47891 tcp:47891`），或扫一次性模糊二维码公网直连。

---

## 底层技术原理

完整技术细节与架构文档见 [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md)。

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 架构图：vela-rtc、零 VPN 传输与三级非侵入操作阶梯" />
</picture>
</div>

<br />

- **纯 Rust `vela-rtc` 传输与拥塞控制**：融合 **`DelayBoundedBbr`**（Direct QUIC，`quinn` BBRv1 + `O(1)` `DelayBoundState`）/ **`P2pDelayBoundedCubic`**（`iroh` P2P）、**`UnifiedRateController`**、闭环 **GCC**、**0-RTT Reed-Solomon FEC** 与 **`2.0 ms` Micro-Burst Pacer**（支持 **IPv6 双栈**），严守 RFC 9000 **`1200 B` 防卡死隧道地板**（关闭 PMTUD）；局域网与 USB-C 保持零冗余 **`StreamPerFrame`**。
- **原生 120Hz 零拷贝与不黑主屏虚拟副屏**：macOS 原生 **`CGVirtualDisplay`**（2x HiDPI、**`60s` closed-GOP** + 停滚文字锐化）、Windows 稳态 VDD + 10-bit HDR PQ（BT.2020）、Android 零 GC NDK **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`。
- **输入引擎、外设与硬件保险库**：触控板手势 2.0（不劫持边缘返回）、**`rolling-sentinel`** 中文/语音直注（零剪贴板污染）、双马达 Xbox/PS5/Switch Pro 手柄（Windows `ViGEmBus`），以及 **`AndroidKeyStore`** + **`BiometricPrompt`** 硬件加密锁屏解锁（发送后立即清零内存）。
- **开源 Remote Computer Use 底座（`vela` CLI + stdio `vela mcp` + `SKILL.md`）**：内置于 `VelaHost.app/Contents/MacOS/vela`，提供只读青色引导层（**`vela guide`**）、**`80ms` 熔断 AX/UIA 语义树**（密码框零读取）、**三级操作阶梯**（**L1 后台语义** → **L2 虚拟显示沙盒** → **L3 主屏**）、默认 **`dry-run`** + `--confirm <token>` 门禁与全局**双击 `Esc` 急停**。

---

## Vela Pro Live *（可选商业伴侣 · 预告）*

`Surfire/Vela` 已完整包含开源 120Hz 副屏、纯 Rust `vela-rtc`、零 VPN 传输与 `vela` CLI/MCP 底座。基于 Vela 的实时本地语音 + 视觉桌面副驾（Apple Silicon 本地或 BYOK、macOS 刘海实时 HUD）将作为独立商业伴侣在 [Vela 官网](https://surfire.github.io/Vela/) 公布。

---

## Surfire 同厂开源项目

- **[Lumen](https://github.com/Surfire/Lumen)** — 毫秒级全盘文件搜索、打开/保存弹窗秒切、PDF 高亮与免费离线本地 AI（macOS & Windows，原生 Rust，MIT 开源）。

---

## 开源协议与商标声明

- **核心引擎与应用（`v0.8+`）**：采用 **[GNU AGPL-3.0-or-later](../../LICENSE)** 协议开源（对应源码与构建说明见 [SOURCE.md](../../SOURCE.md)），并提供 **Commercial Dual-License（商业双许可）**。
- **协议层、Skill、插件模板与文档**：`vela-protocol`（[`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)）、[`SKILL.md`](../../SKILL.md)、插件模板与文档继续保持 **[MIT License](../../LICENSE-MIT)**；`v0.1–v0.7.x` 历史版本永久维持 **[MIT License](../../LICENSE-MIT)**。
- **商标保留**：开源协议仅授权源代码，**"Vela"** 名称与官方图标资产（`docs/brand/`、`windows/assets/vela.ico`、`site/assets/brand/`）仅限官方发行版使用。
