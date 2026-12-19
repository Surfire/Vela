<p align="center">
  <img src="docs/brand/vela-favicon.svg" width="68" alt="Vela Logo">
</p>

<h1 align="center">Vela</h1>

<p align="center">
  <strong>把手机和平板，变成 Mac 与 Windows 的 120Hz 原生无线副屏与远程桌面。</strong><br>
  共享自研 Rust QUIC / iroh 传输核，原生覆盖 Apple Silicon macOS、Windows 11/10 与 Android 10+：不黑屏、不锁屏、横竖屏自适应、真 120Hz 硬编硬解与 Windows 事件驱动 DXGI / 10-bit HDR PQ、触控板手势 2.0、全平台实体与虚拟手柄双马达震动、全输入法中文/语音零误删、USB-C ADB 自动优先与自愈、跨通道统一 Ed25519 mTLS 1.3、macOS/Windows 桌面互控 Viewer 与刷指纹远程解锁。
</p>

<p align="center">
  <a href="https://github.com/Surfire/Vela/releases/latest"><img src="https://img.shields.io/github/v/release/Surfire/Vela?style=flat-square&color=0c7c94&label=Release" alt="Latest Release"></a>
  <a href="https://github.com/Surfire/Vela/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Surfire/Vela/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status"></a>
  <img src="https://img.shields.io/badge/Platform-macOS_15%2B_%7C_Windows_11%2F10_x64_%7C_Android_10%2B-1e293b?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Stack-Rust_QUIC_%2B_Swift_6_%2B_Win32%2FDXGI_%2B_Kotlin-052028?style=flat-square" alt="Stack">
  <a href="#开源协议商业双许可与商标声明"><img src="https://img.shields.io/badge/License-AGPL--3.0_%7C_MIT_Glue_%7C_Commercial-2d8a4e?style=flat-square" alt="AGPL-3.0 + MIT Glue + Commercial Dual-License"></a>
</p>

<p align="center">
  <strong>简体中文</strong> ·
  <a href="README.en.md">English</a> ·
  <a href="https://surfire.github.io/Vela/">官网主页与概念短片</a> ·
  <a href="docs/ARCHITECTURE.md">架构设计</a> ·
  <a href="docs/VERIFICATION_MATRIX.md">验证矩阵</a> ·
  <a href="docs/RELEASING.md">发布指南</a> ·
  <a href="CHANGELOG.md">更新日志</a>
</p>

<p align="center">
  <a href="https://surfire.github.io/Vela/#film">
    <img src="site/assets/video/poster-teaser.jpg" width="96%" alt="Vela — Fluid Remote Workspace（点击前往官网观看 15 秒折纸概念短片）">
  </a>
</p>

| **120 Hz** · 端到端硬件直出 | **1.20 ms** · 局域网实测 RTT | **1200 B** · RFC 9000 地板 · 禁 PMTUD | **0 元 · AGPL-3.0** · 个人开源免费 |
| :---: | :---: | :---: | :---: |
| Android NDK 零 GC 解码 + 原生 AAudio | Windows 10-bit HDR PQ + 高码率零闪烁 HEVC | 适配 LAN / USB / 5G IPv6 / Tailscale / iroh | 双向 Ed25519 mTLS 1.3 + 国内签名加速更新 |

---

## 30 秒按场景上手（先选角色，再装对应端）

| 使用场景 | 控制端 → 被控端 | 核心能力与适用条件 | 推荐版本通道 |
| :--- | :--- | :--- | :--- |
| **手机控电脑** | Android 10+ 手机 → macOS / Windows | 默认按手机比例生成不黑屏虚拟副屏、横竖屏原位切换、Mac 级触控板手势 2.0（完整归还边缘返回）、屏幕虚拟/实体手柄双马达震动、全输入法中文与语音零误删、刷指纹远程解锁；Windows 虚拟屏需搭配 MTT VDD / SudoVDA、手柄需安装 ViGEmBus，锁屏解锁需按需开启 macOS 屏幕共享或 Windows `VelaHostService` | **Stable `v0.7.4` GA** |
| **平板当副屏** | Android 10+ 平板/折叠屏 → macOS / Windows | 实体主屏全程亮屏，平板作为 60/90/120Hz 无线扩展副屏（实际帧率视屏幕与链路而定），支持触控板手势 2.0、硬件键鼠、Xbox/PS5/Switch Pro 手柄直通、手写笔压感倾角与 USB-C 插线自动切有线（`adb reverse`） | **Stable `v0.7.4` GA** |
| **电脑控电脑** | macOS / Windows → macOS / Windows | 内置原生 **Desktop-to-Desktop Viewer**，支持最多 4 台热待机主机秒切、硬件解码零拷贝渲染、低延迟音频、双向剪贴板、macOS 观看器防熄屏与免驱 Xbox One USB GIP 手柄透传、虚拟屏 ↔ 实体屏热切换 | **Stable `v0.7.4` GA（双端全内置）** |

- **发布通道说明**：[**Stable 正式版（`v0.7.4` GA）**](https://github.com/Surfire/Vela/releases/latest) 已完整包含 macOS / Windows 原生宿主与桌面互控 Viewer、Android 触控板手势 2.0、全平台实体/虚拟手柄双马达震动、USB-C ADB 自动优先/插线自切与规则自愈、全输入法语音退格滚动哨兵及跨通道统一 Ed25519 身份；应用内亦支持随时切入 [**Prerelease / RC 预览通道**](https://github.com/Surfire/Vela/releases) 抢先体验新特性。

| 常用工作流 | Vela 立刻为你搞定 |
| :--- | :--- |
| **同 Wi-Fi / 扫码秒连** | mDNS（`_vela._udp`）自动发现局域网内的 Mac 与 Windows，支持隐私遮蔽一次性二维码配对、跨网统一 Ed25519 身份与首页多主机一键切换 |
| **插上 USB-C 极限低延迟** | 默认「优先 USB」（另有「仅 USB / 优先无线」），支持插线自动切换与 4 MiB 缓冲 / `<5ms` EOF 快速失败；电脑已装 `adb` 时宿主自动配置并周期自愈 `adb reverse tcp:47891 tcp:47891` |
| **外出远程连回家** | 自动透明复用你已有的 **Tailscale / FlClash TUN**，并内置 **iroh P2P** 公网打洞与 Happy Eyeballs 并发竞速 |
| **当无线副屏 & 旋转秒切** | Mac（`CGVirtualDisplay`）与 Windows（`MTT VDD` / `SudoVDA`）实体屏不黑屏，横竖屏原位无缝切换，新开窗口智能跟随、断开幂等精确归位 |
| **锁屏状态刷指纹解锁** | Mac 走纯 Rust Apple RFB 3.889 4096-bit DH（12 字节 Banner 实测竞速），Windows 走 `VelaHostService` 原生 `SendSAS` + Winlogon 硬件扫描码直输 |
| **中文语音输入、手势 2.0 与手柄** | 滚动哨兵 + 标准 `updateSelection` 选区回声兼容水杉/微信/搜狗/Jovi/Gboard（零退格双删、零剪贴板污染）；3 套无国产 ROM 冲突触控板手势；Xbox/PS5/Switch Pro 实体与屏幕虚拟手柄 + 双马达震动 |

---

## 六大核心能力

### 01 · 不黑屏虚拟副屏 & 旋转秒切（macOS + Windows）
- **macOS 15+（Apple Silicon）**：会话级懒回收 2x HiDPI `CGVirtualDisplay`（支持右侧/左侧无缝跨屏拼接或 1px 对角角点防物理鼠标误入），实体显示器全程保持亮屏可用；断开连接自动归位所有窗口。
- **Windows 11 / 10（x64）**：纯 Rust Win32 原生宿主，支持 `WGC → 零拷贝 DXGI Duplication → GDI` 三级自适应采集；搭配开源虚拟显示器驱动（**MTT Virtual Display Driver** / **SudoVDA** / Parsec VDD）可获得与 Mac 一致的动态分辨率、120Hz、CCD DPI 缩放与横竖屏瞬时切换体验。
- **跨平台窗口智能跟随**：远端刚操作过虚拟副屏时，主机新打开的应用窗口自动迁移到当前活跃副屏；内置多屏实时缩略图「窗口全览」，一键拉入或归还任意窗口。

### 02 · 真 120Hz 零拷贝硬解 & 色彩精准零闪烁
- **运动态极限丝滑**：macOS `ScreenCaptureKit + VideoToolbox`（`MaxFrameDelayCount=0`）、Windows `DXGI/WGC + NVENC / Media Foundation` 3 槽无锁 GPU 环与 HLSL `FP16 → 10-bit HDR PQ (BT.2020)`（RTX 4070 Ti SUPER 实测 230+ fps），Android 端基于 `dlopen` 零 GC NDK `AMediaCodec` 直出 `SurfaceView` 并搭配原生 `dlopen("libaaudio.so")` 低延迟音频与 `baseline.prof`，告别软件解码发烫。
- **高码率零闪烁 + 锁屏/兼容静态帧**：桌面流统一采用高码率硬件 HEVC 直出并校准 Windows BT.709 Studio-Range 色彩矩阵，彻底消除静/动态切层闪烁；在 Windows 锁屏安全桌面与非 NDK 兼容解码路径自动提供高清 4:4:4 静态帧（`BitmapOverlay`）。

### 03 · 全输入法中文/语音零误删、触控板手势 2.0 & 全平台手柄震动
- **全输入法兼容**：Android 端采用滚动零宽哨兵池 + 标准 `InputMethodManager.updateSelection(...)` 选区回声与 120Hz 本地拼音组字预览，原生兼容水杉（Metasequoia）、微信输入法、搜狗、vivo Jovi 与 Gboard，彻底根治中文吞字、空缓冲退格失效及语音上屏首次退格连删 2 字问题。
- **零剪贴板污染直注**：macOS 端采用 **Tier 1 `AXSelectedText` → Tier 2 `CGEventKeyboardSetUnicodeString` → Tier 3 `TransientType` 原子剪贴板**；Windows 端采用原生 `SendInput(KEYEVENTF_UNICODE)` 直注并自动检测 21 款终端/IDE，终端内支持安全语音预览胶囊（绝不自动补发回车）与 Bracketed Paste（`\x1b[200~...\x1b[201~`）。
- **Mac 级触控板手势 2.0、手柄直通与手写笔**：提供「苹果原生三指 / 修饰锚点（长按震动确认）/ 单手极简」三套手势方案且完整归还系统侧边返回；支持 Xbox / PlayStation DualSense & DS4 / Switch Pro 实体手柄、macOS 免驱 Xbox One USB GIP 透传、Android 屏幕虚拟手柄与双马达震动回传（Windows 经 `ViGEmBus` 注入）；同时配备独立快输入（`0x05`）、120Hz 增量光标（`0x06`）与手写笔压感倾角。

### 04 · 刷指纹一键远程解锁 Mac & Windows
- **macOS 远程解锁**：内置纯 Rust Apple RFB 3.8 / 3.889（Security Type 30 4096-bit DH 加密），自动唤醒睡眠屏幕并静默保活防系统回锁，解锁后无缝切回 120Hz 虚拟副屏。
- **Windows 远程解锁与 UAC 操控**：安装向导可选安装 `VelaHostService`（`LocalSystem` 系统服务），原生调用 `sas.dll` `SendSAS` 切入 `WinSta0\Winlogon` 安全桌面并以硬件扫描码输入 PIN/密码，彻底解决普通用户权限无法操作锁屏与 UAC 管理员窗口的痛点。
- **硬件级凭据保险库**：解锁密码可选存入 Android 硬件级 `AndroidKeyStore` AES-256-GCM 保险库并强绑定 `BiometricPrompt`，每次刷指纹/面容按需解密、发送后立即清零内存。

### 05 · 多路并发直连：LAN / USB / Tailscale / iroh P2P
- 基于共享 Rust `quinn` **QUIC Stream-per-Frame** + **不可靠数据报（`0x05 FastInput` / `0x06 CursorPosition`）** 传输核，启用 **ABR 2.0（滑动窗口 `min-RTT` + 直连/`iroh` P2P BBR3）** 与 `gop_id` 纪元围栏（绝不静默丢弃参考 P 帧），锁定 RFC 9000 `1200 B` 最小 UDP 载荷并关闭 PMTUD（避免在 1280B IPv6/VPN 隧道上探测大包黑洞；对可用载荷低于 1200 B 的双层隧道可通过 USB 或 `iroh` 中继绕行）。
- 支持同 Wi-Fi mDNS、USB-C `adb reverse`、Tailscale 与 `iroh` P2P 公网打洞自动 Happy Eyeballs 并发竞速，**绝不内嵌 VPN 抢占 Android 唯一的 `VpnService` 通道**。

### 06 · 多主机管理 & 桌面互控完整生产力闭环
- 首页 `VelaHostStore` 支持同时保存并秒切多台 Mac 与 Windows 主机（自动区分 OS 图标与锁屏策略）；**macOS 与 Windows 均已内置原生 Desktop-to-Desktop Viewer**（macOS 走 `VTDecompressionSession + IOSurface` + 串流防熄屏 + 免驱 Xbox USB GIP，Windows 走 Media Foundation `DXVA/D3D11` 零拷贝硬解 + `WASAPI` Opus/PCM16 + 1:1 `WindowsNative` 键位直通，均支持最多 4 台热待机秒切）以及按设备记忆布局的 `WorkspaceProfileStore`。
- 完整支持低延迟系统音频回传（macOS SCK / Windows WASAPI → Android 原生 AAudio）、按需双向虚拟麦克风（`0x08`）、防回环双向剪贴板同步、SHA-256 校验文件互传、三端 Ed25519 验签国内加速更新（直连 GitHub → jsDelivr CDN → 镜像代理，Stable / RC 双通道）、macOS 本地持久签名（更新免重授 TCC 权限）与 Vela Design Language 2.0 四端 Abyssal Teal 统一视觉。

---

## 4 条写进代码的隐私与系统工程底线

1. **零信任双向 Ed25519 mTLS 1.3**：握手校验双向 Ed25519 证书并在 Stream 0 通过 `AuthorizedClientsStore` 与一次性配对令牌轮换严格鉴权（未授权以 QUIC `401` 拒绝），所有音视频、输入、剪贴板与文件流端到端加密，无任何中转明文服务器。
2. **凭据硬件隔离、用后即焚**：锁屏解锁凭据仅存于 `AndroidKeyStore` AES-256-GCM 并强制绑定生物识别，零明文落盘，解密使用后立即清零内存。
3. **零遥测、零账号、绝不抢占 VPN**：无任何分析埋点与账号登录；透明复用系统已有代理与异地组网。
4. **单席位克制与 80ms 熔断**：锚定 OS HID 空闲遥测（`1.5s`）保护桌面实体操作不抢焦点；所有 AX / UIA 探测运行在独立串行后台队列并强设 `80ms` 熔断，绝不拖慢主机。

---

## 快速安装

前往 [GitHub Releases](https://github.com/Surfire/Vela/releases/latest) 或 [Vela 官网](https://surfire.github.io/Vela/) 下载对应平台产物（均提供 `SHA256SUMS.txt` 完整性校验）：

### 1. macOS 宿主（Apple Silicon · macOS 15.0+）
- **Homebrew 安装（推荐）**：
  ```sh
  brew install --cask --no-quarantine surfire/tap/vela
  ```
  升级可执行 `brew upgrade --cask --no-quarantine surfire/tap/vela`（完全卸载可加 `--zap` 清理本地配置）；仓库内模板 [`packaging/homebrew/Casks/vela.rb`](packaging/homebrew/Casks/vela.rb) 随发版与 [`Surfire/homebrew-tap`](https://github.com/Surfire/homebrew-tap) 自动同步。
- **手动 DMG 安装**：下载 **`Vela-macos-arm64.dmg`**（或 `Vela-macos-arm64.zip`），将 `VelaHost.app` 拖入 `/Applications`，社区 Ad-hoc 构建首次运行在终端执行一次放行：
  ```sh
  xattr -dr com.apple.quarantine /Applications/VelaHost.app
  ```
- **持久保留系统权限（可选）**：运行一次 `./scripts/setup-local-signing.sh` 创建本机持久代码签名证书，后续应用内一键更新将自动重签并保留「屏幕录制」与「辅助功能」授权。
- 点击菜单栏 Vela 帆船图标，按引导开启「屏幕录制」与「辅助功能」（如需锁屏远程解锁，按需开启系统「屏幕共享」）。

### 2. Windows 宿主与桌面客户端（Windows 11 / 10 2004+ · x64）
- **安装版（推荐）**：前往 [GitHub Releases](https://github.com/Surfire/Vela/releases/latest) 下载 **`Vela-0.7.4-win64-setup.exe`** —— 默认免管理员安装，安装向导支持勾选安装 **`VelaHostService` 系统服务**（用于远程锁屏解锁与 UAC 管理员窗口控制）以及一键打开虚拟显示器驱动下载页。
- **便携版**：下载 **`Vela-windows-x64-portable.zip`** —— 解压即用，零注册表残留。
- **桌面互控客户端（内置于正式版）**：安装后可在主界面侧边栏点击「控制其他电脑」或通过托盘菜单 / `--viewer` 启动 Windows 原生桌面客户端，直连其他 Windows 或 Mac 主机（最多 4 台热待机）。
- **启用自适应虚拟副屏与手柄（可选推荐）**：安装开源虚拟显示器驱动（如 [Virtual Display Driver / MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) 或 SudoVDA）即可获得 Mac 同款动态虚拟副屏；安装开源 `ViGEmBus` 驱动即可支持跨平台手柄与双马达震动。

### 3. Android 客户端（Android 10+ · `arm64-v8a`）
1. 下载安装 **`Vela-android-arm64.apk`**（支持手机、平板与折叠屏）。
2. 同 Wi-Fi 下直接点击「局域网发现的电脑」或扫描桌面端二维码即可配对；可同时配对多台 Mac 与 Windows 主机并在首页一键切换。
3. **USB-C 有线极速隧道**：手机默认开启「优先 USB」（支持插线自动切换与「仅 USB」模式）；当 Mac / Windows 已安装 `adb` 时，Vela 宿主会自动配置并周期自愈转发规则。如需手动执行：
   ```sh
   adb reverse tcp:47891 tcp:47891
   ```

---

## 从源码构建与验证

```sh
# 1. 共享 Rust 核心（协议 / QUIC / iroh / Apple RFB / FFI）
cargo fmt --manifest-path core/Cargo.toml --all --check
cargo clippy --manifest-path core/Cargo.toml --workspace --locked --all-targets -- -D warnings
cargo test --manifest-path core/Cargo.toml --locked --workspace

# 2. macOS 宿主（Apple Silicon）
./scripts/build-rust-macos.sh
(cd macos && swift test)

# 3. Windows 宿主（Windows 10/11 x64 PowerShell）
cargo fmt --manifest-path windows/Cargo.toml --check
cargo clippy --manifest-path windows/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path windows/Cargo.toml --locked

# 4. Android 客户端（JDK 17 + Android NDK）
./scripts/build-rust-android.sh
(cd android && ./gradlew :app:testDebugUnitTest :app:assembleRelease)

# 5. 版本一致性、设计 Token、官网/UI 静态门禁、性能探针自检与隐私扫描
python3 -B scripts/check-version-sync.py
python3 -B scripts/check-design-tokens.py
python3 -B scripts/check-site-and-ui.py --require-node
python3 -B scripts/collect-baseline.py --self-test
./scripts/privacy-scan.sh
```

## 仓库结构与文档

```text
Vela/
├── core/                  # 共享 Rust Workspace（协议 + QUIC/iroh + mTLS 1.3 + Apple RFB + C/JNI FFI）
├── macos/                 # macOS Host（Swift 6 + CGVirtualDisplay + ScreenCaptureKit + VideoToolbox + Updater）
├── windows/               # Windows Host（纯 Rust Win32 + DXGI/WGC/NVENC + VDD + SYSTEM Service + WebView2 + Inno Setup）
├── android/               # Android Client（Kotlin + Compose + NDK AMediaCodec + Multi-Host + Biometric Vault）
├── site/                  # Vela 官方网站静态源码（GitHub Pages 自动部署）
├── .github/workflows/     # CI、三平台 Release 与 GitHub Pages 自动化流水线
├── docs/                  # 架构设计（ARCHITECTURE.md）、发布指南（RELEASING.md）与品牌视觉资产
└── scripts/               # 跨平台 Rust 构建、打包、版本同步与隐私扫描脚本
```

- **更多文档**：[Vela 官网主页](https://surfire.github.io/Vela/) · [架构设计文档](docs/ARCHITECTURE.md) · [验收与性能验证矩阵](docs/VERIFICATION_MATRIX.md) · [发布与打包指南](docs/RELEASING.md) · [贡献指南](CONTRIBUTING.md) · [安全策略](SECURITY.md) · [第三方许可](THIRD_PARTY.md) · [更新日志](CHANGELOG.md)

## 开源协议、商业双许可与商标声明

自 **v0.8** 起，Vela 采用 **分层 Open-Core + 商业双许可（Dual-License）** 模式：

- **核心引擎与应用（`Surfire/Vela` v0.8+）**：采用 **GNU AGPL-3.0-or-later** 开源协议，并提供 **Commercial Dual-License（商业双许可，类 RustDesk 模式）**。
- **协议与生态胶水层**：`vela-protocol`、Agent `SKILL.md`、插件模板与文档保持 **MIT License**，方便第三方 MCP、Agent 与工具生态零门槛集成。
- **商业发行版（`Vela-Pro`）**：面向企业与商业增值场景的专有发行版（**Proprietary · All Rights Reserved**）。
- **名称与图标保留（Trademark Notice）**：开源协议仅授权源代码使用，不包含商标或品牌授权。**“Vela”** 名称及官方折纸翼帆图标/Logo 资产（包括 `docs/brand/`、`windows/assets/vela.ico`、`site/assets/brand/` 等）仅限本仓库（`Surfire/Vela`）的官方发行版使用。任何第三方分发、修改版或商业衍生版本均应使用独立的软件名称与图标，不得暗示由原作者官方出品或背书。
- ♥ 用爱和 **Gemini** 打造 ✨

### 为什么从 v0.8 开始切换为 AGPL-3.0？

1. **历史版本永久不变**：`v0.1–v0.7.x` 已发布版本永久保持 **MIT License**，绝不追溯撤销。
2. **个人与自托管用户零影响**：个人下载、编译、修改、自用与自建部署依然 **100% 免费且无任何限制**。
3. **保障开源生态可持续演进**：防止第三方闭源换皮打包，或将 `vela-rtc` 弱网媒体引擎、虚拟副屏等核心工程直接封装为闭源付费中继 SaaS 克隆却不回馈社区。
4. **清晰的商业双许可路径**：需要闭源集成、OEM 预装或商业分发的企业与厂商，可通过清晰的商业双许可获得授权（与 RustDesk / Grafana 相同的成熟模式）。
