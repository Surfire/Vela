<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**把你的安卓平板或手机，变成 Mac 与 Windows 的 120Hz 不黑屏扩展副屏与免 VPN 远程桌面。**

*纯 Rust `vela-rtc`（`DelayBoundedBbr`（Direct QUIC）/ `P2pDelayBoundedCubic`（`iroh` P2P）+ `UnifiedRateController` + GCC + 0-RTT Reed-Solomon FEC + 平滑 Pacer + IPv6 双栈）· 局域网 / USB-C 原生 120Hz 零拷贝 · 不黑主屏自适应虚拟副屏 · `AdaptivePlayoutPacer` 移动端弱网平滑 · 开源 `vela` CLI / MCP（`vela guide` + L1/L2/L3 非侵入操作阶梯）*

**[官网主页](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1 预发布](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[实测榜单](#实测基准rd-bench)** &nbsp;·&nbsp; **[架构文档](../../docs/ARCHITECTURE.md)**

<p>
  <a href="https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1"><img src="https://img.shields.io/github/v/release/Surfire/Vela?include_prereleases&style=flat-square&color=0284c7&label=Release" alt="Latest Release" /></a>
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

<!-- UPCOMING_DEMO_20S_SLOT: 20 秒真机两刀法实拍演示（docs/assets/demo-20s.mp4）。第一刀：同机同网弱网分屏（0-RTT Reed-Solomon FEC 防卡死 + 停滚文字秒锐利）；第二刀：120Hz 零拷贝不黑屏虚拟副屏旋转、移动端原生触控与输入法、刷指纹解锁及 4 秒 Vela Pro Live 预告。 -->

</div>

<br />

> 大多数远程桌面工具都让你做妥协：跨洲或 5G 弱网只要丢一个包就硬等 240 ms 重传卡成幻灯片；把平板当副屏时电脑主屏跟着变黑；出门连回家还得折腾 VPN 组网；或者只能忍受浏览器端延迟和残缺的中文/语音输入。
>
> **Vela 是一套原生 Rust 打造的跨屏与远程桌面工具，零账号、零遥测、免强制 VPN。** 局域网和 USB-C 下以 120Hz 零拷贝运行且实体主屏全程常亮；弱网下自动切换纯 Rust **`vela-rtc`** 引擎（`DelayBoundedBbr`（Direct QUIC）/ `P2pDelayBoundedCubic`（`iroh` P2P）+ `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + 平滑微突发 Pacer + IPv6 双栈），配合 RFC 9000 **`1200 B` 防卡死隧道地板**，丢包本地 0 ms 还原。

---

## 快速上手

直接让你的 AI 编程 Agent 自动安装并验证：

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### 下载通道（防 404 分阶段指引）

所有发行包均附带 `SHA256SUMS.txt` 校验文件与 Ed25519 签名更新清单（`*.json.sig`）。

<!-- ANTI-404: Pre-GA 期间 Stable 通道仅指向 /releases/latest 与稳定资产，GA 打标后统一切换 -->

| 平台 | 系统要求 | **`v0.8.0-rc.1` 预发布版** *(已上线，含 `vela-rtc` 与 `vela` CLI/MCP)* | **Stable 正式版通道** *(Pre-GA 防 404 安全链接)* |
| :--- | :--- | :--- | :--- |
| **macOS**（宿主 + 桌面 Viewer + `vela` CLI） | macOS 15.0+（Apple Silicon） | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`最新稳定版 (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows**（宿主 + 桌面 Viewer） | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`便携版 .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`最新稳定版发布页`](https://github.com/Surfire/Vela/releases/latest) · [`便携版 .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android**（手机 / 平板 / 折叠屏） | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`最新稳定版 (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS 首次启动与持久权限说明**：  
> 社区 macOS 构建当前采用 Ad-hoc 签名。若从 `.dmg` 拖入 `/Applications` 安装，首次打开前请在终端执行一次解除隔离：
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> 如希望后续应用内一键更新自动保留「屏幕录制」与「辅助功能」权限，运行一次 `./scripts/setup-local-signing.sh` 建立本机持久代码签名证书即可。

**3 步连上电脑**：
1. 在 Mac 或 Windows 启动 **Vela** 并授予屏幕录制/辅助功能权限（Windows 如需锁屏解锁与 UAC 控制，安装时勾选 `VelaHostService`；如需自适应虚拟副屏，搭配免费开源驱动 [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) 或 SudoVDA）。
2. 在安卓平板/手机安装 **`Vela-android-arm64.apk`**（或在另一台 Mac/Windows 直接打开内置桌面互控 Viewer）。
3. 同 Wi-Fi 点击自动发现的主机（`_vela._udp`）、直插 USB-C（自动优先走 `adb reverse tcp:47891 tcp:47891`），或扫一次性模糊二维码通过内置 `iroh` P2P / IPv6 双栈 / 既有 Tailscale 隧道配对。

---

## 核心架构：`vela-rtc`、零 VPN 传输与开源 Remote Computer Use

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 架构图：vela-rtc、零 VPN 传输与三级非侵入操作阶梯" />
</picture>
</div>

<br />

- **纯 Rust `vela-rtc` 弱网自适应媒体引擎**：融合 **`DelayBoundedBbr`**（Direct QUIC，`quinn` BBRv1 + `O(1)` `DelayBoundState`）/ **`P2pDelayBoundedCubic`**（`iroh` P2P）、**`UnifiedRateController`**、**GCC 闭环码控**、**0-RTT Reed-Solomon FEC** 与平滑 **`2.0 ms` Micro-Burst Pacer**，支持 **IPv6 双栈**。高丢包弱网下 0 ms 本地数学还原丢包帧，严守 RFC 9000 **`1200 B` 防卡死隧道地板**（关闭 PMTUD）；局域网与 USB-C 保持零冗余 `StreamPerFrame`。
- **原生 120Hz 零拷贝与不黑主屏虚拟副屏**：macOS 原生 `CGVirtualDisplay`（2x HiDPI、`60s` 闭环 GOP + 停滚瞬间文字锐化）、Windows 稳态 VDD + 10-bit HDR PQ（BT.2020）、Android 零 GC NDK `AMediaCodec` + 原生 `libaaudio.so`。电脑实体主屏全程常亮不打扰，断开连接窗口幂等自动归位。
- **移动端弱网平滑与原生体验（`AdaptivePlayoutPacer`）**：零分配 **`AdaptivePlayoutPacer`** 在局域网零延迟直通、弱网平滑防抖动，配合软键盘不跳鼠、切后台瞬时恢复、丝滑旋屏过渡、Mac 级触控板手势 2.0、全输入法中文/语音零吞字、手柄双马达震动与硬件加密刷指纹解锁。
- **开源 Remote Computer Use 底座（`vela` CLI + stdio `vela mcp` + `SKILL.md`）**：内置于 `VelaHost.app/Contents/MacOS/vela`，提供只读青色引导层（**`vela guide`**）、**80ms 熔断 AX/UIA 语义层**（密码框零读取）、**三级非侵入操作阶梯**（**L1 后台语义** → **L2 虚拟显示沙盒** → **L3 主屏**）、默认 `dry-run` + `--confirm <token>` 门禁与全局**双击 `Esc` 急停**。

---

## 竞品能力对比与诚实局限

| 能力维度 | **Vela v0.8（AGPL-3.0 + MIT 协议层）** | TailRemote v2.1 (AGPL) | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **弱网丢包恢复** | **`vela-rtc`**（`DelayBoundedBbr`（Direct QUIC）/ `P2pDelayBoundedCubic`（`iroh` P2P）+ `UnifiedRateController` + GCC + **0-RTT RS FEC** + Pacer） | 自研 C WebRTC | UDP RTP/FEC（偏局域网） | 私有 BUD | TCP / UDP / 中继 | 私有 DeskRT |
| **免 VPN 公网直连** | 内置 `iroh` P2P + IPv6 双栈 + LAN | 需配 Tailscale / VPN | 手动端口 / VPN | 云中转 | 自建 / 中继 | 云中转 |
| **不黑主屏虚拟副屏** | macOS 原生 + Win VDD（断开自动归位） | 无头 macOS | 第三方 VDD | 付费 Warp | 有限 | 无 |
| **USB-C 有线低延迟** | 自动优先（`adb reverse`） | 无 | 手动共享 | 无 | 无 | 无 |
| **10-bit HDR & 停滚锐利** | Win 10-bit HDR + macOS 停滚增强 + 4:4:4 静态 | 无 HDR | 支持 | 付费 Warp | 无 | 部分 |
| **原生 120Hz 移动端 + 平滑** | Android NDK + `AdaptivePlayoutPacer` + 输入法 + 震动 | 仅浏览器观看 | 原生 + 震动 | Android Beta | 原生（无震动） | 原生 |
| **锁屏刷指纹解锁** | Mac RFB 3.889 + Win `SendSAS` | 可选远程解锁 | 无 | 付费 / 服务 | 无人值守密码 | 无人值守密码 |
| **开源 Agent CLI / MCP** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 + 双击 `Esc` | 仅 `SKILL.md` 安装 | 无 | 无 | 无 | 无 |
| **iOS / iPadOS 客户端** | **暂不支持** | 任意浏览器 | 支持 | 无 | 支持 | 支持 |
| **许可与隐私** | 免费 · AGPL-3.0（可商业双许可）· 零遥测 | 免费 · AGPL-3.0 | 免费 · GPL | 订阅 | 开源核心 / 订阅 | 商业订阅 |

### 当前局限（坦诚说明）
- **暂不支持 iOS / iPadOS 客户端**：目前支持 Android 10+ 手机/平板与 macOS / Windows 桌面 Viewer。
- **暂不支持 Linux 宿主**：宿主端支持 Apple Silicon macOS 15+ 与 Windows 10/11 (x64)。
- **Windows 虚拟副屏与手柄震动需免费开源驱动**：分别依赖 MTT VDD / SudoVDA 与 `ViGEmBus`。
- **同机同网 `rd-bench` 跨软件实拍进行中**：严守同口径铁律，不混入预编码传输仿真数字；同机同网实拍完成后将连同 40 Mbps 原始录屏、完整复现命令与 `SHA256SUMS.txt` 一并公布。

---

## 实测基准（`rd-bench`）

我们严格遵守**同口径铁律**：绝不将内部仿真数据或伪造数值与竞品真机实拍混表对比。基于未修改 [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark) 的同硬件、同网络真机实拍（对比 **Vela v0.8** 与 **TailRemote v2.1**、**Moonlight**、**Parsec**、**RustDesk**、**AnyDesk**）正在录制中，完成后将随 40 Mbps 原始录屏、完整复现命令与 `SHA256SUMS.txt` 一并发布。

<!-- UPCOMING_RDBENCH_SVG_SLOT: 实拍数据回填后恢复渲染 docs/assets/benchmark-template-{dark,light}.svg
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 能力矩阵与 rd-bench 实测槽位" />
</picture>
</div>
-->

---

## Vela Pro Live *（可选商业伴侣 · 预告）*

`Surfire/Vela`（本仓库）完整包含开源 120Hz 跨屏、纯 Rust `vela-rtc`、零 VPN 传输、不黑屏虚拟副屏与 `vela` CLI/MCP 底座。如果你期待基于 Vela 的**实时本地语音 + 视觉桌面副驾**（Apple Silicon 本地或 BYOK、macOS 刘海实时 HUD 与移动端语音跨屏调度），可关注 [Vela 官网](https://surfire.github.io/Vela/) 后续发布的 **Vela Pro Live** 预告（早鸟通道将随后续预览版在官网公布）。

---

## Surfire 同厂开源项目

- **[Lumen](https://github.com/Surfire/Lumen)** — 毫秒级全盘文件搜索、打开/保存弹窗秒切、PDF 高亮与免费离线本地 AI（macOS & Windows，原生 Rust，MIT 开源）。

---

## 开源协议与商标声明

- **核心引擎与应用（`v0.8+`）**：采用 **[GNU AGPL-3.0-or-later](../../LICENSE)** 协议开源，并提供 **Commercial Dual-License（商业双许可）** 供闭源商用或专有集成选择。
- **协议层、Skill 与文档**：`vela-protocol`、`SKILL.md` 与文档继续保持 **MIT License**。
- **历史版本（`v0.1–v0.7.x`）**：永久保持 **MIT License**（不追溯撤销）。
- **商标保留**：开源协议仅授权源代码，**"Vela"** 名称与官方图标资产（`docs/brand/`、`windows/assets/vela.ico`、`site/assets/brand/`）仅限官方发行版使用。
