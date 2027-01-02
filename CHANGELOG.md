# Changelog

All notable changes to Vela are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.9.1-rc.1] - 2027-01-02

> **Vela v0.9.1-rc.1 候选版：全链路 HDR10 完全体（HEVC Prefix SEI 137/144 + Windows 虚拟屏崩溃安全 Auto-HDR + 非 HDR 端实时白电平 Reinhard-Jodie GPU Tone Mapping + macOS Apple EDR + Android CTA-861.3）、macOS 屏幕录制重启死循环修复（#158），以及 Android TV Amlogic 低延迟解码与 2.4G 遥控器呼出菜单实机修复**

### Added

- **全链路 HDR10 完全体（Windows Host + macOS Desktop Viewer + Android OLED）**
  - **Windows Host HEVC Prefix SEI 137/144 静态元数据**：HDR10 IDR 关键帧自动注入合规 ITU-T H.265 Prefix SEI（`NAL 39`，Mastering Display Colour Volume 24B + MaxCLL/MaxFALL 4B，严格 RBSP `0x00 0x00 0x03` 转义，实时读取 `DXGI_OUTPUT_DESC1` 并在虚拟屏缺省时回退 Display P3 1000/0.005 nits）；SDR 与 P 帧零字节开销。
  - **Windows 虚拟屏（MTT VDD）崩溃安全 Auto-HDR**：写盘 `DisplayLease` 先于 Win32 CCD `SET_ADVANCED_COLOR_STATE` 变更，仅对虚拟显示器在 HEVC + 10-bit + HDR10 PQ 客户端连接时自动开启 HDR，断开、切换至非 HDR 客户端/SDR/4:4:4 或崩溃重启恢复时自动还原原状，绝不修改物理显示器。
  - **非 HDR 屏幕自动 Tone Mapping**：`effective_video_color_mode` 改为按 `client_supports_hdr_pq` 门控并将 `color_profile` 纳入 `ActiveCaptureSignature`（修复 10-bit SDR 屏幕误收 PQ 发灰及中途切换 HDR↔SDR 漏重启采集问题）；HLSL `scrgb_tonemap_srgb` 升级为按 Windows 实时 `GET_SDR_WHITE_LEVEL` 归一化的保亮度 Reinhard-Jodie 映射。
  - **macOS Desktop Viewer Apple EDR**：启用 `AVSampleBufferDisplayLayer.wantsExtendedDynamicRangeContent = true`、解析 HEVC Prefix SEI 137/144 并附加至 `CMVideoFormatDescription`（含完整缓存键防串用）、窗口在 EDR↔SDR 显示器间拖动时自动重协商，并在工具栏与全屏 HUD 显示克制 `HDR10` 徽标。
  - **Android & NDK CTA-861.3 静态元数据**：在 Rust NDK（`AMediaFormat_setBuffer`）与 Java `MediaFormat.KEY_HDR_STATIC_INFO` 解析并写入标准 25 字节 Type 1 `hdr-static-info`（严格仅在 ST.2084 PQ 流启用，SDR 严禁写入以保护 OLED 色彩），完善 API 28–36 HDR10 探测并补充遥测/控制中心 `HDR10` 徽标。

### Fixed

- **macOS 屏幕录制「需重启 Vela」死循环与重启可靠性修复（[#158](https://github.com/Surfire/Vela/issues/158)）**
  - 抽离启动基线锚定的纯状态机 `VelaMacPermissionState`，修复 `VelaMenuBarViewModel.init` 在采样 `initialScreenRecordingGranted` 前先调 `refreshStatus() -> pollPermissionsOnce()` 导致已授权机器每次重启都被锁死在「需重启 Vela」的问题。
  - 修复点击「前往开启屏幕录制」后未实际授权即谎称「已授权需重启」与卡片标题矛盾问题，并提供诚实的次级重启兜底入口；停止核心权限已 2/2 就绪时的无意义 1 秒后台轮询。
  - 加固 `VelaUpdater.relaunchBundle(at:)`（等待旧 PID 退出 + 250ms LaunchServices 缓冲 + `/usr/bin/open -n` 拉起新实例 + 失败日志反馈 + 1.5s 退出兜底），并在诊断导出头新增 `Permissions: screenRecording=... accessibility=...`。
- **Android TV 盒子实机解码延迟与 2.4G 遥控器控制栏修复**
  - 为 Amlogic 硬件解码器开启 `vendor.low-latency.enable = 1`（实机 S905X3 `dec_p95` 从 26–43ms 降至 21.3ms）。
  - 放行 `KeyCharacterMap.ALPHA` 类型 2.4G 飞鼠遥控器（如 `0c45:8101`）的菜单键/返回键/长按 Esc 呼出 `VelaTvSessionControlOverlay`，确保遥控器可稳定唤出控制栏与断开连接。

### Highlights (English)

- **Complete End-to-End HDR10 Pipeline**: Injects ITU-T H.265 Prefix SEI 137/144 metadata on Windows HDR10 IDRs, adds crash-safe write-before-mutate `DisplayLease` Auto-HDR for Windows virtual displays (MTT VDD), upgrades non-HDR client negotiation & luminance-preserving Reinhard-Jodie GPU tone mapping using live Windows `GET_SDR_WHITE_LEVEL`, enables Apple EDR + SEI 137/144 `CMVideoFormatDescription` on macOS Desktop Viewer, and wires CTA-861.3 25-byte `hdr-static-info` strictly on ST.2084 PQ streams on Android NDK/Java.
- **macOS Screen Recording Relaunch Loop Fix (#158)**: Anchors `VelaMacPermissionState` to the launch-time `CGPreflightScreenCaptureAccess()` baseline before initial polling, hardens `VelaUpdater.relaunchBundle` (`/usr/bin/open -n` after PID exit + settle + exit failsafe), and adds live permission status to macOS diagnostics.
- **Android TV Real-Hardware Polish**: Enables Amlogic `vendor.low-latency.enable = 1` and fixes 2.4G TV remote (`KeyCharacterMap.ALPHA`) Menu/Back/long-press-Esc session control overlay invocation.

---

## [0.9.0] - 2027-01-02

> **Vela v0.9.0 正式版：全端（Android / Android TV / macOS / Windows）UI 与交互架构深度重构、一等 Android TV 与 32 位 Android（`armeabi-v7a`）原生支持、低延迟局域网/Wi-Fi 拥塞控制与播放稳定性全面升级，并包含 Android 9 TV 实机验证修复**

### Fixed

- **Android 9（API 28）实机建连闪退、TV 焦点与 TV 手柄 Player 1 抢占修复**
  - 将 API 29 才引入的 `PowerManager.OnThermalStatusChangedListener` 隔离到 `@RequiresApi(Build.VERSION_CODES.Q)` 的 `ThermalStatusApi29` 辅助对象，根治 Android 9 手机与电视盒子（如 S905X3）打开 `SessionActivity` 时抛 `NoClassDefFoundError` 闪退的问题，并补充 API 28 Robolectric 实例化回归测试。
  - 修复 Android TV 盒子上 `virtual-search` 虚拟语音遥控器及 2.4G 飞鼠接收器（如 `USB USB Device 0c45:8101`）按 `deviceId` 顺序抢占 XInput Player 1（Slot 0）导致真 Xbox/PS/Switch 手柄被挤到 Slot 2 无法游玩单机游戏（如 GTA）的 P0 缺陷：过滤系统幽灵遥控器并对实体手柄实行按可信度分级排序与热插拔 Slot 0 优先抢占，确保真手柄在冷启动与热插拔下始终稳占 Player 1。
  - 修复 Android TV 冷启动未切换至 `InputMode.Keyboard` 且青色主操作按钮焦点环对比度不足的问题，冷启动首帧即以高对比白色外环高亮主按钮，遥控器按一次确认键即可直连；同时修复 TV 附近局域网卡片硬编码「需要扫码配对」角标与 IP 副标题截断问题。

### Highlights (v0.9.0 正式版核心汇总)

- **全端 UI 与交互重构（Android / macOS / Windows）**：Android 真宽度预算底部 Dock + 单真相源两级控制中心 + 贴合键盘单行快捷键栏（双向黏滞 `Ctrl`/`Alt`）+ 安全防误触三指预设；macOS 精简三层菜单栏与统一 Viewer 浮动 HUD；Windows 任务导向健康清单与统一跨端术语。
- **一等 Android TV & 32 位 Android（`armeabi-v7a`）支持**：Leanback 横幅与启动入口、10 英尺防过扫布局与遥控器/手柄焦点导航、免摄像头 mDNS 验证码配对、零遮挡 TV 串流与无冲突 `VelaTvSessionControlOverlay`，以及 `arm64-v8a` + `armeabi-v7a` 双 APK 与 ABI 安全自动更新。
- **低延迟高帧率串流与多端稳定性**：低 RTT LAN/Wi-Fi BDP 对齐 `cwnd` 封顶 + `4 MiB` UDP 缓冲 + IDR/P 帧微突发铺平、反锯齿 ABR 天花板记忆、Windows 硬件 MFT 缓存与可选崩溃自愈虚拟主屏、双端固定游戏分辨率与自定义 `W×H` 锁定、Android OLED SDR 色彩对齐与方向稳定防抖。

### Highlights (English)

- **Android 9 (API 28) TV Crash, Focus & Gamepad P1 Slot-Hijack Hotfix**: Isolates API 29 `PowerManager.OnThermalStatusChangedListener` inside an `@RequiresApi(Build.VERSION_CODES.Q)` helper (fixing `NoClassDefFoundError` on Android 9 TV boxes), filters phantom Android TV remotes (`virtual-search`) and priority-ranks / preempts Slot 0 so real Xbox/PlayStation/Switch controllers always claim XInput Player 1 ahead of 2.4G air-mouse dongles (fixing GTA and single-player games on TV boxes), switches TV launch to `InputMode.Keyboard` with a high-contrast white focus ring on the primary CTA, and fixes the camera-free nearby-host badge label & IP subtitle truncation on TV.
- **v0.9.0 General Availability**: Ships the complete cross-platform UI/UX redesign (Android, macOS, Windows), first-class Android TV & 32-bit `armeabi-v7a` dual-APK support with ABI-safe updates, low-RTT LAN/Wi-Fi congestion control & host MFT/MMCSS streaming upgrades, fixed/custom virtual display gaming resolutions, and Android SDR color fidelity.

---

## [0.9.0-rc.11] - 2027-01-02

> **Vela v0.9.0-rc.11 候选版：全端（Android / macOS / Windows）UI 与交互架构深度重构、一等 Android TV（Leanback 横幅 / 遥控器与手柄 D-pad 焦点导航 / 免摄像头局域网配对 / 零冲突 TV 控制栏）支持、低延迟局域网/Wi-Fi 串流抗抖动与编码性能全面升级，并首次原生支持 32 位 Android（`armeabi-v7a`）双 APK 发布与 ABI 安全自动更新**

### Added

- **一等 Android TV 体验（Leanback 横幅、遥控器/手柄焦点导航、免摄像头配对与 TV 会话控制栏）**
  - 补齐 `LEANBACK_LAUNCHER` 入口与 `320×180dp` 矢量品牌横幅（`tv_banner.xml`），电视桌面开箱即见清晰 Vela 图标；基于 `UiModeManager` / `FEATURE_LEANBACK` / `FEATURE_TOUCHSCREEN` / `FEATURE_CAMERA_ANY` 自动识别 TV 与无摄像头设备，触控设备零视觉干扰。
  - 首页在 TV 模式下自动启用 `48dp / 27dp` 防过扫留白与高对比青色 D-pad 焦点环，启动自动聚焦主操作按钮（按一次确认键即直连）；无摄像头/TV 设备自动隐藏扫码入口，首屏优先呈现「附近局域网电脑（mDNS 自动发现）」，点击即可在预填地址与指纹的弹窗中仅输入「一次性验证码」或粘贴配对信息完成加密配对；无触屏设备自动折叠触控板专属设置。
  - TV 串流会话默认隐藏触控底部 Dock 与折叠手柄保持画面 100% 无遮挡，首次连入底部静默提示 3 秒后自动淡出；新增 10 英尺横排 `VelaTvSessionControlOverlay`（继续 / 切换屏幕 / 声音 / 性能遥测 / 更多设置 / 断开连接），支持遥控器菜单键/返回键或手柄 `Select+Start` 长按 `600ms` 呼出（单按手柄 `Back/View` 继续 0ms 透传给游戏，触发组合键或打开浮层时自动归零手柄与修饰键防止卡键）。
- **32 位 Android（`armeabi-v7a`）一等原生构建、双 APK 打包与 ABI 安全自动更新**
  - 新增 `armeabi-v7a` Rust/NDK 原生编译目标与双 ABI 打包流程（同时产出 `Vela-android-arm64.apk` 与 `Vela-android-armv7.apk`），老款 32 位手机与电视盒子（如 S905X3）可直接安装使用。
  - `VelaUpdateChecker` 支持按设备 ABI 列表精准匹配更新清单（64 位优先 `arm64-v8a`，纯 32 位设备仅选 `armeabi-v7a`，绝不误下不兼容的 64 位安装包）。
- **Android 键盘单行快捷键工具栏与双向黏滞修饰键**
  - 软键盘上方新增贴合无死区的单行 IME 快捷键栏，按被控主机系统（macOS / Windows）自动切换键帽标签，支持 `Ctrl` / `Alt` 双向黏滞修饰键与自定义快捷键，并自动在收起键盘、切换输入所有权或切机/断连时清零。
- **Android 跨端共享组件与控制中心两级导航**
  - 新增两级任务导向控制中心（`电脑与屏幕` / `显示与声音` / `输入与手势` / `连接与诊断`）、4 格高频快捷操作区与防误触下拉关闭手势；`SessionInputOwner` 与 `SessionBackGuard` 统一管理画布、弹窗与返回键所有权栈。

### Changed

- **Android 首页、底部 Dock 与手势设置全面重构**
  - 底部 Dock 采用基于真实可用宽度的布局预算，并将实际溢出项（`dockOverflowSlots`）作为唯一真相源直传控制中心，彻底消除重复按钮与小屏拥挤；折叠手柄支持边缘吸附持久化，并在手势速查卡中实时同步当前方向吸附边缘。
  - 长按键盘键暂停自动弹键盘严格限定为当前会话范围，不再静默覆写全局设置；新装设备默认启用防 ROM 三指手势冲突的安全触控板预设，直触模式下打开手势设置直接提供一键切回触控板横幅；自定义快捷键编辑器与锁屏界面完整适配 `hostOs`（macOS / Windows）。
- **macOS 菜单栏精简与设置/Viewer 交互统一**
  - 菜单栏弹窗重构为精简三层结构，设置窗口收口为单一权威更新入口，并统一内置 Desktop Viewer 工具栏与全屏浮动 HUD 体验与扩展注册点（`VelaMenuBarExtensionRegistry`）。
- **Windows 宿主控制面板与 Win32 Viewer 工具栏升级**
  - 「驱动与健康」改为 4 行任务就绪清单并折叠底层驱动细节；「设置」重排为「基础偏好 / 网络与安全 / 诊断」三组；全面统一跨端术语（`此电脑` / `其他电脑` / `配对信息` / `粘贴并连接` / `一次性验证码`），提升深浅色 WCAG AA 对比度；Win32 Desktop Viewer 工具栏升级为响应式溢出菜单布局。

### Fixed

- **低延迟局域网 / Wi-Fi 串流拥塞控制与播放稳定性全面加固**
  - 传输层对低 RTT 局域网/Wi-Fi 实施 BDP 对齐的 QUIC 拥塞窗口（`cwnd`）封顶、扩大 UDP 收发缓冲至 `4 MiB` 并增加 P 帧微突发铺平，消除高码率局域网排队膨胀与突发抖动。
  - 新增反锯齿 ABR 码率天花板记忆，避免弱网与无线环境下的周期性码率拉锯；持续丢包 Wi-Fi 链路自动升级至受 FEC/NACK 保护的 `vela-rtc` 通道。
  - 强化 Android `AAudio` 音频流异常恢复机制；Windows 宿主启用 `HIGH_PRIORITY_CLASS` + MMCSS 实时调度并复用硬件 MFT 激活缓存以消除切换卡顿。
  - Android 建连后前 `1500ms` 启用 `400ms` 方向稳定防抖窗口，防止刚连接时的握持姿态微晃触发多次宿主机虚拟屏与 MFT 编码器重建。
- **Android 刷新率反馈诚实化与 Windows 过期二维码提示**
  - 刷新率切换提示严格区分「主机已收到请求」与超时未响应状态，不再在收到 Pong 时误报已确认目标刷新率；修复新装机首次启动误判为升级导致安全手势预设未生效的问题。
  - Windows 空闲配对页在验证码过期时展示明确的过期卡片与「刷新一次性验证码」主按钮（替代空白白框），并隐藏未连接状态下的占位延迟胶囊。

### Highlights (English)

- **Full-Platform UI/UX Redesign (Android, macOS & Windows)**:
  - **Android**: Real width-budget bottom Dock propagating single-source `dockOverflowSlots` to the redesigned 2-level Control Center, zero-dead-gap IME shortcut accessory bar with two-way sticky `Ctrl`/`Alt` modifiers and session-scoped auto-IME pause, safe fresh-install touchpad defaults with live `collapsedHandleEdge` cheat-sheet and direct-touch notice banner, host-OS-aware shortcut editor/lock UI, honest refresh-rate request feedback, and unified `SessionInputOwner` + `SessionBackGuard` ownership.
  - **macOS**: Lean 3-layer menu bar popover, single canonical Settings updater source, unified Desktop Viewer toolbar/HUD parity, and `VelaMenuBarExtensionRegistry`.
  - **Windows**: Task-oriented 4-row Drivers & Health checklist, grouped Settings, unified cross-platform terminology, explicit expired-QR state with WCAG AA contrast fixes, and responsive Win32 Desktop Viewer toolbar.
- **Low-RTT LAN/Wi-Fi Streaming & Host Performance**: BDP-aligned QUIC `cwnd` bounding + `4 MiB` UDP socket buffers + P-frame burst spreading, anti-sawtooth ABR ceiling memory, chronic-loss Wi-Fi automatic `vela-rtc` escalation, AAudio recovery, Windows `HIGH_PRIORITY_CLASS`/MMCSS + hardware MFT activation cache, and a 1.5s post-connect Android orientation settle window (400ms debounce) preventing repeated host VDD/MFT rebuilds.
- **First-Class Android TV Experience**: Adds `LEANBACK_LAUNCHER` + crisp `320×180dp` vector `tv_banner.xml`, automatic TV/camera/touch capability detection, overscan-safe 10-foot Home with zero-touch-noise D-pad focus rings & auto-focus primary CTA, camera-free mDNS pairing (requiring only the one-time verification code or pasted pairing info), unobstructed TV sessions (hiding touch Dock & handle), and a conflict-free `VelaTvSessionControlOverlay` triggered via TV Menu/Back or gamepad `Select+Start` 600ms hold (leaving single-press Xbox Back/View 100% intact for games while resetting inputs to neutral on open).
- **First-Class 32-Bit Android (`armeabi-v7a`) Support**: Adds `armeabi-v7a` Rust/NDK builds, dual-APK (`Vela-android-arm64.apk` + `Vela-android-armv7.apk`) packaging/CI/release pipelines, and ABI-safe auto-updater matching in `VelaUpdateChecker`.

---

## [0.9.0-rc.10] - 2027-01-01

> **Vela v0.9.0-rc.10 候选版（build 68）：彻底修复 macOS 全屏浮动条浅色模式下拉菜单不可读问题、双端（macOS + Android）新增虚拟屏固定游戏分辨率预设与自定义 `W×H` 分辨率锁定、Windows 宿主新增可选且崩溃自愈的「串流时临时将虚拟屏设为主屏」以根除低刷物理主屏劫持游戏 V-Sync（同时覆盖 Mac 与手机）、修复 Windows `VelaHostService` 自动静默更新遇临时网络异常死等 6 小时的退避与 Prerelease 轮询机制，并彻底修复安卓 OLED 端因硬编码宽色域窗口导致的 SDR 画面发暗发灰问题**

### 核心更新（简体中文）

- **macOS Viewer 全屏浮动条浅色/深色可读性根治（#153）**
  - 为 `fullScreenFloatingHud` 固定 `.environment(\.colorScheme, .dark)`，并将全屏紧凑态下拉菜单（目标显示器 / 分辨率模式 / 刷新率）从受 AppKit 浅色主题覆写的 `.menuStyle(.borderlessButton)` 替换为高对比亮白描边胶囊按钮 + `chevron.down` 标识，浅色与深色系统主题下清晰可读；新增 `testExamRc10FullScreenHudDarkColorSchemeAndReadableMenus` 静态契约门禁。
- **macOS & Android 双端虚拟屏固定分辨率预设与自定义 `W×H` 锁定（#153）**
  - **macOS**：扩展 `VelaViewerDisplayMode` 新增 `1920×1200`、`2560×1600`、`3440×1440`、`3840×2160 @ 100%` 预设及可按主机持久化的 `custom` 自定义分辨率（支持 `1280–3840 × 720–2400` 偶数像素与 `100% / 200%` 缩放）；所有固定预设与自定义模式均强制 `adaptsToWindowResize == false`，进入全屏、拖拽窗口或 UAC 返回均不再漂移升格。
  - **Android**：在高级显示设置中新增「虚拟屏分辨率」（`自动` / `1080p` / `1200p` / `2K 1440p` / `2.5K 1600p` / `自定义 W×H`）并持久化，手机串流 PC 游戏可直接锁定 1:1 标准 16:9 / 16:10 分辨率与 100% DPI，消除双重非整数缩放与高刷码率稀释。
- **Windows 宿主可选「串流时临时将虚拟屏设为主屏」与崩溃自愈（#153）**
  - 新增默认关闭的 `virtual_display_as_primary` 宿主选项与设置开关；串流切入虚拟屏时先通过 `DisplayLease` 原子落盘原主屏与全屏坐标（Write-Before-Mutate），再经 Win32 `CDS_SET_PRIMARY` 原子切换坐标原点，解决实体低刷显示器（如 4K@30Hz 电视）劫持 DX12/游戏 V-Sync 帧节奏的问题（同时覆盖 Mac 与手机串流）；断开连接、切回实体屏或异常崩溃重启时严格在卸载虚拟屏前恢复原主屏并做实机拓扑验收。
- **Windows 自动静默更新失败快速重试与 Prerelease 轮询提速（#153）**
  - 将 `drive_service_auto_updater_loop` 的准备结果拆分为强类型 `ServiceUpdatePrepareOutcome`（`Prepared` / `UpToDate` / `TransientError`），遇到临时网络或下载失败不再与“已是最新”混为一谈而死等 6 小时，改为 `5m → 15m → 30m → 60m` 有界指数重试并在恢复后清零；同时按通道动态读取轮询周期（`Prerelease` 每 60 分钟、`Stable` 每 6 小时，切换通道即时生效无需重启服务）。
- **Android SDR 画面发暗/发灰根治与色彩空间对齐（#153）**
  - 移除 `SessionActivity.onCreate()` 无条件硬编码的 `COLOR_MODE_WIDE_COLOR_GAMUT`，改为按协商色域动态决策（默认 SDR BT.709 使用 `COLOR_MODE_DEFAULT`，Display P3 使用 `WIDE_COLOR_GAMUT`，HDR10 PQ/HLG 使用 `COLOR_MODE_HDR`），消除 OLED 手机上 SurfaceFlinger 对 BT.709 SDR 流的色域钳位与亮度压低；同时为 Java `MediaCodec` 回退路径的 `VideoCodecConfigKey` 补齐 `colorRange` 键对齐。

### Highlights (English)

- **macOS Fullscreen Floating HUD Contrast Fix (#153)**: Pins `.environment(\.colorScheme, .dark)` on `fullScreenFloatingHud` and replaces `.menuStyle(.borderlessButton)` on compact HUD dropdowns with high-contrast bordered white pills + `chevron.down`, backed by `testExamRc10FullScreenHudDarkColorSchemeAndReadableMenus`.
- **Virtual Display Fixed Gaming Presets & Custom `W×H` on macOS & Android (#153)**: Adds `1920×1200`, `2560×1600`, `3440×1440`, `3840×2160 @ 100%`, and per-host persistent `custom` resolution (`1280–3840 × 720–2400`, `100%/200%` scale) on macOS (all locked against fullscreen/window/UAC drift), plus `auto` / `1080p` / `1200p` / `1440p` / `1600p` / `custom` presets in Android's Advanced Display settings to eliminate double fractional resampling in mobile PC gaming.
- **Windows Opt-In Crash-Safe Temporary Primary Virtual Display (#153)**: Adds opt-in `virtual_display_as_primary` (default `false`) with write-before-mutate `DisplayLease` persistence, atomic Win32 `CDS_SET_PRIMARY` origin shifting, and verified primary restoration before VDD detach on disconnect, switch-to-physical, or crash recovery (benefiting both macOS and Android clients).
- **Windows Silent Auto-Updater Retry Backoff & Channel Cadence (#153)**: Introduces typed `ServiceUpdatePrepareOutcome` (`Prepared` / `UpToDate` / `TransientError`), dynamic channel polling (`Prerelease = 60m`, `Stable = 6h`), and bounded exponential failure retry (`5m -> 15m -> 30m -> 60m`) so transient network errors no longer stall background updates for 6 hours.
- **Android SDR Color/Brightness Fidelity (#153)**: Replaces unconditional `COLOR_MODE_WIDE_COLOR_GAMUT` in `SessionActivity.onCreate()` with dynamic `VideoColorSpaceSpec.resolveDesiredWindowColorMode` (`COLOR_MODE_DEFAULT` for SDR BT.709, `COLOR_MODE_WIDE_COLOR_GAMUT` for Display P3, `COLOR_MODE_HDR` for HDR10 PQ/HLG) and adds `colorRange` to Java `VideoCodecConfigKey`.

---

## [0.9.0-rc.9] - 2027-01-01

> **Vela v0.9.0-rc.9 候选版（build 67）：彻底根治 macOS Viewer 全屏模式下顶部悬浮状态栏常驻无法自动收起与系统顶部菜单栏自动隐藏问题（抽离纯核心无饥饿状态机 `VelaFullScreenHudStateMachine`、消除连续 `mouseMoved` 重置定时器的饥饿环路、移除覆盖全屏的 `VStack + Spacer()` 错位 `.onHover` 陷阱、补齐原生 `willUseFullScreenPresentationOptions([.fullScreen, .autoHideMenuBar, .autoHideDock])`），并新增高频仿真单测与 SwiftUI 布局静态契约门禁防止同类回归**

### 核心更新（简体中文）

- **macOS Viewer 全屏顶部状态栏与系统菜单栏自动隐藏根治（#152）**
  - 在 `VelaHostCore` 抽离纯值类型状态机 `VelaFullScreenHudStateMachine`，将画布顶边触碰（`isTopEdgeHovered`）与胶囊悬停（`isHudHovered`）解耦为独立状态；对 `VelaViewerCanvasNSView.updateFullScreenTopEdgeHover` 增加边沿去重并在 FPS Raw Mouse 捕获期间抑制顶边唤醒；非悬停态已排期的自动隐藏定时器绝不再被高频 `mouseMoved` 取消重置（彻底根除定时器饥饿）。
  - 将 `VelaDesktopViewerWindow` 的 `fullScreenFloatingHud` 由全屏高度 `VStack { ...; Spacer() }.onHover` 重构为 `.overlay(alignment: .top)`，使 `.onHover` 严格限定在顶部胶囊区域，不再被胶囊下方画布区域反复拉回悬停态。
  - `VelaDesktopViewerWindowController` 补齐 `window(_:willUseFullScreenPresentationOptions:)` 显式返回 `[.fullScreen, .autoHideMenuBar, .autoHideDock]`，确保 `LSUIElement` 动态切换 `.regular` 后原生全屏稳定自动隐藏系统顶部菜单栏与程序坞。
  - 新增永久错题回归测试 `testExamRc9FullScreenHudStateMachineNeverStarvesAutoHideOnContinuousMouseMoves`（连续 1,000 次非顶边 `mouseMoved` 零饥饿压测）与 `testExamRc9FullScreenHudLayoutAndPresentationOptionsStaticContract`（静态校验禁止 `VStack + Spacer()` `.onHover` 反模式与强制保留全屏菜单栏委托）。

### Highlights (English)

- **macOS Viewer Full-Screen Floating HUD & Menu Bar Auto-Hide Fix (#152)**:
  - Extracts a pure deterministic `VelaFullScreenHudStateMachine` in `VelaHostCore` decoupling top-edge hover (`isTopEdgeHovered`) from capsule hover (`isHudHovered`), edge-deduplicates `VelaViewerCanvasNSView.updateFullScreenTopEdgeHover`, suppresses top-edge reveal during Raw FPS Mouse capture, and makes hide timer arming idempotent so continuous remote `mouseMoved` events (60–1000 Hz) can never cancel or starve auto-hide.
  - Replaces the full-screen `VStack { fullScreenFloatingHud; Spacer() }.onHover` trap in `VelaDesktopViewerWindow` with `.overlay(alignment: .top)` so `.onHover` binds strictly to the capsule.
  - Implements `window(_:willUseFullScreenPresentationOptions:)` returning `[.fullScreen, .autoHideMenuBar, .autoHideDock]` on `VelaDesktopViewerWindowController` for reliable native menu bar and dock auto-hiding.
  - Adds permanent `testExamRc9*` unit (1,000 continuous `mouseMoved` simulation) and static layout/presentation-options contract exams in `VelaDesktopClientTests`.

---

## [0.9.0-rc.8] - 2027-01-01

> **Vela v0.9.0-rc.8 候选版（build 66）：全面根治 `rc.7` 24 小时实机日志暴露的 5 项流媒体与宿主性能问题（LAN 超大 IDR 码流微突发封顶 + Windows NVENC VBV 768 KiB → 256 KiB、纯局域网 AAudio 环形缓冲延迟漂移收紧、WAN `ProbeUp` 硬丢包墙零分配记忆退避、Windows 硬件 MFT CLSID 缓存消除 400ms DRS 切分辨率停顿、以及宿主日志降噪与 LAN/WAN 分桶实机冒烟审计），同步合并 Android 9（API 28）兼容与 TV Manifest 清理、本地 Pre-commit 门禁及开源发布 SLSA 构建溯源**

### 核心更新（简体中文）

- **LAN 超大 IDR 微突发平滑与 Windows VBV 封顶（根治高码率关键帧突发抖动）**
  - `core/vela-transport/src/video_order.rs` 对 LAN/USB `StreamPerFrame` 超过 120 KiB 的超大 IDR 帧封顶发送速率 `<= 120 Mbps`（动态铺平至最多 `45ms`，按 `16 KiB` 分片交错让路高优音频与输入包），普通小 P 帧保持 `0.0ms` 零税直通，并补齐 `stream_burst_pacer.rs` 回归测试。
  - Windows `windows/src/capture/mf_encoder.rs` 将高码率局域网 `MF_MAX_VBV_BUFFER_BYTES` 由 `768 KiB` 收紧至 `256 KiB`（不触碰 WAN 低码率 VBV），直接削峰 NVENC 超大关键帧尖刺。
- **纯局域网 AAudio 播放延迟漂移收紧（零牺牲 5G 抗抖动）**
  - `core/vela-transport/src/playout_pacer.rs` 与 `core/vela-ffi/src/android_aaudio.rs` 区分孤立单次抖动与持续抖动事件，并将干净局域网软追赶裕度收紧至原生包周期（`12ms`/`20ms`），使 Mac 20ms LAN 稳态压至 `<= 28.9ms`、Win 10ms LAN 压至 `<= 21.0ms`，同时 5G `E21b` 210 秒压测保持 **0 欠载**。
- **WAN `ProbeUp` 硬丢包墙零分配记忆与指数退避**
  - `core/vela-transport/src/rtc/gcc.rs` 新增 4 标量零堆分配丢包墙记忆（150 秒 TTL 到期自动重置探速间隔 `<= 10s`；首次撞墙封顶 `8s`，连续撞墙退避 `16s..60s`），彻底终结广域网反复顶墙探速抖动；全部 `29/29` 拥塞考题、`6/6` `hot_path_zero_alloc` 与连续 `5/5` `mobile_5g_60ms_spikes_perf_gate` 全绿。
- **Windows 硬件 MFT CLSID 缓存（消除 DRS/横竖屏切换 400ms 枚举停顿）**
  - `windows/src/capture/mf_encoder.rs` 新增按 `(adapter_luid, codec, is_ten_bit)` 索引的 `HwMftClsidCache`，通过 `CoCreateInstance` 直接激活硬件编码器绕过重复 `MFTEnum2` 400ms 阻塞；遇到不兼容 CLSID 自动拉黑失效并完整回退既有分层枚举。
- **日志降噪、实机冒烟分桶审计与 Android 9（API 28）兼容**
  - Windows `windows/src/main.rs` 接入 `DEFAULT_TRACING_ENV_FILTER` 静音 `iroh` `pkarr` / `net_report` 背景刷屏日志（仍完全尊重 `RUST_LOG` 覆写）；macOS `CapturePipeline.swift` 在 `AllowFrameReordering == false` 时将 Apple Silicon HEVC 不支持 `AllowOpenGOP`（`-12900`）降级为 `INFO` 日志。
  - `scripts/e2e-live-smoke-audit.py` 升级为按 `StreamPerFrame`（LAN）与 `VelaRtc`（WAN）分桶审计，避免跨模式误报。
  - 合并 Android `minSdk 29 → 28`（支持 Android 9+ 旧设备与电视盒子 Manifest 清理，#149）、`.githooks/pre-commit` 本地钩子安装脚本（#75）及开源版发布制品 SLSA 构建溯源鉴证（#76）。

### Highlights (English)

- **LAN Oversized IDR Burst Cap & Windows 256 KiB VBV Ceiling**: Caps oversized `>120 KiB` LAN/USB `StreamPerFrame` IDR bursts to `<= 120 Mbps` (dynamic spread up to `45ms` in `16 KiB` audio-interleaving chunks while keeping normal P-frames at `0.0ms` zero-tax; covered by `stream_burst_pacer.rs`) and tightens Windows `MF_MAX_VBV_BUFFER_BYTES` from `768 KiB` to `256 KiB` (preserving WAN VBV).
- **Clean-LAN AAudio Ring Latency Tightening (Zero 5G Regression)**: Differentiates isolated jitter episodes from recurring spikes and tightens clean-LAN soft-catchup headroom to native packet cadence (`12ms`/`20ms`), settling Mac LAN `<= 28.9ms` and Windows LAN `<= 21.0ms` while keeping 210s 5G `E21b` at **0 underruns**.
- **Zero-Alloc WAN `ProbeUp` Loss-Wall Memory & Backoff**: Adds 4-scalar zero-allocation loss-wall memory in `GccController` (150s TTL resetting `probe_interval <= 10s`, first hit capped at `8s`, repeated hits backing off `16s..60s`), passing 29/29 congestion exams, 6/6 `hot_path_zero_alloc`, and 5/5 consecutive `mobile_5g_60ms_spikes_perf_gate`.
- **Windows Hardware MFT CLSID Cache**: Caches verified hardware MFT CLSIDs per `(adapter_luid, codec, is_ten_bit)` and activates via `CoCreateInstance`, eliminating ~400ms `MFTEnum2` stalls on DRS/orientation switches with automatic invalidation/blocklisting fallback.
- **Log/Audit Hygiene, Android 9 (API 28) Support & Supply-Chain Hardening**: Quiets `iroh` `pkarr`/`net_report` spam in Windows default tracing filter (honoring `RUST_LOG`), downgrades expected Apple Silicon HEVC `AllowOpenGOP` `-12900` notices to `INFO`, upgrades `e2e-live-smoke-audit.py` to mode-aware LAN vs WAN bucketing, lowers Android `minSdk` to 28 with TV manifest hygiene (#149), adds tracked `.githooks/pre-commit` tooling (#75), and enables SLSA build provenance for public releases (#76).

---

## [0.9.0-rc.7] - 2026-12-31

> **Vela v0.9.0-rc.7 候选版（build 65）：合并落地本轮 4 项架构与性能彻底升级——单流内容感知码率与两阶段非关键帧渐进精修引擎 `VisionEngine`（彻底移除解锁态空闲 `StillOverlay` PNG 旁路，Windows 侧净删 1,200+ 行，100% 保留锁屏与 Agent 按需快照）、根治 macOS 低频动态画面 3 秒强制 IDR 与帧间抖动、LAN `StreamPerFrame` 微突发平滑与音频保护、三端统一 `AdaptivePlayoutPacer` C-ABI POD 与热路径零分配架构守护（同步修复 GCC 窗口 `O(N)` 扫描/重分配）、以及发布前实机黑盒冒烟审计门禁**

### 核心更新（简体中文）

- **单流内容感知与两阶段渐进精修引擎 `VisionEngine`（彻底移除解锁态空闲 PNG 旁路）**
  - 在 `core/vela-transport/src/vision.rs` 与 `vela-ffi` 中实现跨平台统一、零堆分配的 296 字节 `#[repr(C)]` `VisionEngine` C-ABI POD 与共享契约测试向量（`vision_contract_vectors.json`），区分画面平移与真实新内容（`changed * (1 - moved)^2`）、免疫闪烁光标（`< 1.5%` 判定局部编辑），并基于 `pacer_queue_delay_ms` 在拥塞时自动退让。
  - **macOS 宿主**：`CapturePipeline` 采用 `<= 15Hz` Plane-0 16×16 稀疏亮度采样 + 40ms 延迟单次温拷贝（60–120fps 运动期 `0.0ms` 拷贝税），停动后 +120ms（`MaxQP=24`）与 +320ms（`MaxQP=18`）发射两阶段非关键帧 P 帧精修；彻底删除解锁态空闲 `SCScreenshotManager` PNG 旁路。
  - **Windows 宿主**：复用 DXGI `GetFrameDirtyRects` / `GetFrameMoveRects` 零回读运动统计 + 复用 GPU YUV 显存面与 MFT 实时 `CODECAPI_AVEncVideoMaxQP` 提示实现零 PCIe 回读两阶段 P 帧精修；彻底删除解锁态空闲 `StillFrameDebouncer` / `StillFrameWorker` PNG 旁路（净删 1,200+ 行），100% 保留 Winlogon 锁屏与 Agent 按需 `SnapshotRequest`。
- **macOS 低频画面 3 秒强制 IDR 与编码流畅度根治**
  - 根治低频更新场景（如海钓/缓慢 UI 变化）误触发 3 秒硬关键帧与帧率/码率振荡，将关键帧密度压回健康基线并保护连续 P 帧解码平顺度。
- **LAN 微突发平滑与音频绝对优先保护**
  - 为默认 LAN/USB `QUIC Stream-per-Frame` 视频路径引入发送端微突发 Pacer（`video_order.rs`），在不增加平均延迟的前提下打散大帧发送脉冲、消除音频包队头阻塞，并新增真实 QUIC 环回回归测试（`stream_burst_pacer.rs`）。
- **三端统一 `AdaptivePlayoutPacer` POD 与热路径零分配架构门禁**
  - 抽离 112 字节 `#[repr(C)]` `vela_playout_pacer_*` C-ABI POD 作为 Rust / Swift / Kotlin 唯一真相源并锁定跨端黄金向量（`playout_pacer_contract_vectors.json`），删除 Swift 重复算法实现。
  - 新增 `hot_path_zero_alloc.rs` 零堆分配断言测试覆盖 `VisionEngine`、`AdaptivePlayoutPacer` 与 GCC 拥塞控制器，顺带根除 `GccController` 20 秒窗口（1,000 样本）的 `O(N)` 扫描与 4 次堆重分配（替换为 200ms 分桶单调队列 `O(1)` 查表）。
- **发布前实机黑盒冒烟审计门禁**
  - 新增 `scripts/e2e-live-smoke-audit.py` 及单测（兼容新日志 `refines=N` 与旧版 `stills=N`），自动检测 macOS/Windows 宿主服务存活、关键帧频率异常、拥塞/丢帧与重连健康指标。

### Highlights (English)

- **Single-Stream Content-Aware `VisionEngine` & 2-Pass Progressive Refinement (Unlocked Idle PNG Removed)**: Introduces a shared zero-allocation 296-byte `#[repr(C)]` `VisionEngine` C-ABI POD (`core/vela-transport/src/vision.rs`, `vision_contract_vectors.json`) with pan-vs-redraw novelty scoring, blinking-cursor immunity, and `pacer_queue_delay_ms` congestion backoff. Both macOS (16×16 Plane-0 sparse luma + 40ms-deferred warm copy with 0.0ms active-motion copy tax) and Windows (zero-readback DXGI dirty/move rect stats + cached GPU YUV re-encode with live MFT `MaxQP` hints) emit 2-pass non-keyframe P-frame refinements (+120ms / +320ms) and completely remove the unlocked idle `StillOverlay` PNG side-channel (-1,200+ net lines on Windows) while 100% preserving Lock-Screen (Winlogon / RFB) and on-demand Agent `SnapshotRequest`.
- **macOS Low-Motion 3s Forced-IDR & Pacing Fix**: Eliminates unnecessary periodic 3-second keyframes during low-update scenes and stabilizes hardware encoder frame pacing.
- **LAN `StreamPerFrame` Micro-Burst Pacing & Audio Protection**: Adds sender-side micro-burst pacing to zero-tax LAN/USB `QUIC Stream-per-Frame` video delivery with loopback QUIC regression coverage (`stream_burst_pacer.rs`) so large video frames cannot induce audio jitter.
- **Single-Source-of-Truth `AdaptivePlayoutPacer` POD & Zero-Allocation Hot-Path Gate**: Exports a 112-byte `#[repr(C)]` `vela_playout_pacer_*` C-ABI POD shared across Rust/Swift/Kotlin (deleting duplicate Swift math, locked by `playout_pacer_contract_vectors.json`) and adds `hot_path_zero_alloc.rs`, which also eliminated `O(N)` window scanning and heap reallocations in `GccController` via 200ms-bucketed monotonic deques.
- **Pre-Release Live Smoke Audit Gate**: Adds `scripts/e2e-live-smoke-audit.py` + unit tests (supporting both `refines=N` and legacy `stills=N`) to audit live macOS/Windows host health, IDR rate, and telemetry regressions before release.

---

## [0.9.0-rc.6] - 2026-12-30

> **Vela v0.9.0-rc.6 候选版（build 64）：根治 `rc.5` 实测暴露的 4 类核心缺陷（macOS 远程解锁后 `kCGAnyInputEventType` 被合成输入污染导致误释 Curtain 保活并 0.36s 瞬间重锁、Windows `FocusArbitrator` 合成输入误判 `focus_drops` 与静默丢弃 `PointerDelta` 导致鼠标回跳、Android 端 5G RTT 尖峰 500ms 过早回跳 / DRS 同方向缩放清预测 / Direct-Touch 点击假序号污染、以及 Windows MFT 编码器全量软件枚举引发的 `21–35s` 卡死与断连后 4 线程僵尸管线级联），新增 11 项 `exam_rc5_*` / `ExamRc6` 永久错题本回归测试全绿**

### 核心更新（简体中文）

- **macOS 远程解锁防瞬间重锁与物理 HID 空闲度根治**
  - 修复 `InputAndAXEngine.localPhysicalHidIdleSeconds()` 误用 `kCGAnyInputEventType`（`UInt32.max`）导致 macOS WindowServer 将远程合成事件计入 `.hidSystemState` 的内核回归，恢复严格按 8 类显式物理键鼠事件（`physicalHidEventTypes`，复用 5ms TTL 缓存）采样，彻底消除远程操作后误判“本机有人操作”→ 断开 `screensharingd` 幕布保活 → 0.36 秒后 Mac 被系统强制重新锁屏的问题，同时恢复 macOS 单座焦点仲裁与自动跟随准确性。
- **Windows 焦点仲裁彻底告别误判 `focus_drops` 与鼠标回跳**
  - 新增会话级 Win32 **Raw Input 物理 HID 监听器**（`RawInputHidMonitor`，`RIDEV_INPUTSINK` + 内核 `hDevice != NULL` 鉴权，并过滤 `|dx|+|dy| < 4` 的鼠标光学桌面微振），彻底隔离 `SendInput` / `SetCursorPos` / 显示切换与真实物理键鼠，空载 0 线程。
  - 加固 `GetLastInputInfo()` 回退路径：为 `Win32InputWorker` 全部 `SendInput` 路径和 `ClipboardWorker::send_transient_paste` 增加 RAII `RemoteSendGuard`（`in_flight_remote_sends`），并将回退宽限窗口从 `80ms` 提至 `250ms`，免疫 `>140ms` 编码/系统抖动自毒化。
  - 真实物理键鼠触发 `RequireBorrow` 拦截 `FastInput` 指针时，不再静默丢弃，改为发送限流 `FocusRequiredNotice` 并立刻通过 `echo_suppressed_cursor_seq` 因果回显真实 OS 光标坐标。
- **Android 光标预测 5G 抗抖动与同方向 DRS 无缝保持**
  - `RemoteCursorOverlayView` 解耦「主机物理鼠标独立移动（`500ms` 快收敛）」与「5G RTT 尖峰回显在途（`2500ms..5000ms` 保护，因果回显抵达仍 `0ms` 即时对齐）」，并新增 `onFocusRequiredNotice()` 实现真实焦点借用场景 `0ms` 瞬时对齐。
  - `SessionActivity` 同屏同方向 DRS 缩放（`2600x1200 → 1920x886 → 1280x590`）不再误清光标预测保持；3 处 `PointerButton` 点击改用 `expectCausalSeq = false`，避免未随线上发送的假序号污染 `lastLocalInputSeq`。
- **Windows MFT 编码器懒加载分层枚举与防僵尸管线级联**
  - `mf_encoder.rs` 改为 `SameAdapterHardware → AnyAdapterHardware → Software` 懒加载分层枚举，硬件编码器成功时不再调用易在 Windows 11 AppX/DCOM 下阻塞 `20–35s` 的 `MFTEnumEx(sw_all)`，并对 `>=500ms` 的慢开启输出 `yuv/enum/activate/cfg` 阶段耗时拆解。
  - `capture/mod.rs` 引入 `run_with_lifecycle_lock_if_not_stopped`，抢到 `PIPELINE_LIFECYCLE_LOCK` 后与 MFT 激活前均复检 `CaptureControl::is_stopped()`，彻底阻断断连重连后的僵尸管线排队创建；10 秒采样日志升级为 `kf=N(req=M)` 区分主动请求与编码器内部关键帧。
- **永久错题本回归测试（11 项全绿）**
  - 新增 6 项 Windows Rust `exam_rc5_*`、4 项 Android JVM `exam_rc5_*` 与 1 项 macOS Swift `testExamRc6LocalPhysicalHidIdleExcludesAnyEventAndNullEventTypes` 回归考题，跨端全部通过。

### Highlights (English)

- **macOS Remote Unlock Re-Lock & Physical HID Fix**: Replaces `kCGAnyInputEventType` (`UInt32.max`) in `InputAndAXEngine.localPhysicalHidIdleSeconds()` with explicit iteration over `physicalHidEventTypes` (amortized by the existing 5ms TTL cache), preventing synthetic remote input from resetting `.hidSystemState` to `0s`, falsely tearing down paused Loopback RFB Curtain Mode, and causing macOS to re-lock 0.36s after remote activity.
- **Windows FocusArbitrator Raw Input HID & Zero Silent Pointer Drops**: Adds a session-scoped Win32 Raw Input HID monitor (`RIDEV_INPUTSINK`, kernel `hDevice != NULL`, filtering `<4`-count optical desk vibration) so synthetic `SendInput` / display mode stalls can never false-trigger `focus_drops`; hardens the `GetLastInputInfo()` fallback with RAII `RemoteSendGuard` across `Win32InputWorker` & `ClipboardWorker` (`250ms` grace); emits rate-limited `FocusRequiredNotice` + causal `echo_suppressed_cursor_seq` on genuine `RequireBorrow`.
- **Android 5G Cursor Stability & DRS Prediction Invariance**: Decouples independent post-prediction host mouse movement (`500ms` fallback) from in-flight delayed causal echoes during 5G RTT spikes (`2500ms..5000ms` hold, still `0ms` on causal arrival); adds `onFocusRequiredNotice()` for immediate snap on genuine local HID lock; preserves prediction hold across same-orientation DRS scaling and stops `PointerButton` calls from polluting `lastLocalInputSeq`.
- **Windows Lazy Tiered MFT Enumeration & Zombie-Cascade Prevention**: Lazily enumerates `SameAdapterHardware -> AnyAdapterHardware -> Software` so hardware opens never trigger Windows 11 AppX/DCOM `20–35s` software-MFT stalls (plus `>=500ms` stage-timing logs); re-checks `CaptureControl::is_stopped()` right after acquiring `PIPELINE_LIFECYCLE_LOCK` and logs `kf=N(req=M)` forced-vs-internal keyframe telemetry.
- **Permanent Regression Exams**: Adds 10 `exam_rc5_*` automated regression exams (6 Windows Rust + 4 Android JVM) verified green locally and on real Windows MSVC + Android CI.

---

## [0.9.0-rc.5] - 2026-12-30

> **Vela v0.9.0-rc.5 候选版（build 63）：彻底根除 `rc.4` 47 分钟户外 5G 实测暴露的 6 项核心缺陷（采集端单帧排空误跳帧与硬件 MFT GOP 级联回退、AAudio 100Hz 墙钟慢衰减峰值抖动包络与 WAN `Cruise` 1x 主动音频 RED、Android 熄屏/切后台自动暂停宿主音视频并严防后台重连错挂手柄与黑屏唤醒竞态、`ProbeUp` 2s 震荡与 `fec_ratio` 滞后 1 拍砸穿 -26%、`1600x738` 天花板-DRS 自锁脱困与低 RTT 抖动/深队列坍塌隔离、以及移动网持续 3s 稳态 `120fps` 准入门槛），新增 `E21a`–`E21f` 实景与对抗仿真考题（27/27 全绿）**

### 核心更新（简体中文）

- **采集入口反压分离与 Windows MFT 大 GOP 级联兼容（根除 12% 利用率每秒误丢 1 帧与游戏掉帧）**
  - `FramePacer::ingress_backlog_delay_ms()` 将队头单帧 `<=60ms` 正常序列化排空与真实多帧排队积压解耦，仅在持续积压或低码率超大 IDR（`>98ms`）时触发入口跳帧（同步生效于 Windows 与 macOS 宿主）。
  - Windows `mf_encoder.rs` 将 `CODECAPI_AVEncMPVGOPSize` 提前至 LTR/GIR 之前下发，遇硬件驱动上限沿 `[1200, 600, 300, 255, 250, 240, 180, 120]` 级联回退而非静默跌回 1 秒硬 IDR，并补齐完整 `9/9` `ICodecAPI` 掩码及每 10 秒 `kf=`/`max_kb=` 诊断遥测。
- **移动网 AAudio 墙钟慢衰减抖动包络与 WAN `Cruise` 轻度音频 RED（根除 3.5 分钟 121 次欠载）**
  - 抽离共享 `AdaptiveAudioJitterTracker`（20s 墙钟半衰期峰值晚到包络 + 15s 欠载保护保持 + `soft_extra <= 55ms` 保留 `>=20ms` 平滑 3% 抽帧缓冲带），彻底解决 100Hz 10ms 包频下 1/16 EWMA 160ms 失忆循环；LAN/USB 保持 0 税 `8..=12ms`，漫游/切机 `flush()` 立即归零恢复 10ms。
  - WAN 部分欠载自动重新 `re-prime` 蓄满缓冲；WAN `Cruise`（`RTT>=25ms` 或高抖动且 `wire>=2.5M`）开启 `1x` 主动音频 RED（LAN 0 开销）。
- **Android 熄屏/切后台全双工休眠与零竞态唤醒恢复（根除 38 分钟后台空转与重连错挂手柄）**
  - `onStop()` 同步下发 `VideoStreamControl(paused=true)` 与 `AudioControl(enabled=false)` 停止宿主 GPU 编码与 WASAPI 音频推流，并停掉 4Hz NDK 遥测轮询；分屏/画中画（仅 `onPause`）不受影响。
  - 后台重连严格禁止附着 `Surface`、申请 Wi-Fi 锁、挂载 ViGEmBus 虚拟手柄或开启 `ull=true`；引入锁内 TOCTOU 状态补偿与 `retryActiveForegroundMediaResume`，并在保活 `Surface` 亮屏唤醒时以 `preResumeDecodedCount` 播种防伪唤醒，确保零黑屏恢复。
- **`ProbeUp` 稳态化、后置 `fec_ratio` 与受限 DRS 脱困及 WAN 120fps 准入收紧**
  - `is_app_limited` 提前中止 `ProbeUp` 时正确退避 `probe_interval` 与 `next_probe_at`，且探针期采用 `<35%` 基准静默阈值；先推进 GCC 状态再取新阶段 `fec_ratio` 划分码率，并将 `enc_gain` 1.03–1.15 保护权重改为 $C^0$ 连续渐变。
  - 新增有界无冲突探测抬升（`+15%`、封顶 `<=1.75x probe_peak_acked`、撞墙记录 `last_failed_nudge_ceiling_kbps` 退避至 120s），打破 `1600x738` 自锁同时严防有限限速墙爆冲；给 `Cruise` 低 RTT 900ms 尖峰加 `1.8s / 1250ms` 上界，兼顾无线闪断抗性与深队列坍塌快锚定。
  - WAN 升 `120fps` 改为需连续 `>=3.0s` 活跃发送（`send>=8M`、`!app_limited`、`!ProbeUp`）、低抖动与 `wire>=11M` / `acked>=10M` 实证，干净 LAN 保持即时升档。
- **回归考场与跨端验证**
  - 新增 `E21a`–`E21f` 6 组 `rc.4` 实景与对抗仿真考题（27/27 全绿，`E21b` 欠载 `121 -> 0`、`E21d` 完整恢复 `2600x1200`、`E21f` 4 项对抗 0 PLI），Android JVM 547/547、NDK ARM64 交叉编译、macOS Swift 全量单测及隐私扫描全部通过。

### Highlights (English)

- **Ingress Backlog Decoupling & Windows MFT GOP Cascade**: `FramePacer::ingress_backlog_delay_ms()` subtracts up to `60ms` of single head-frame serialization from capture-ingress backpressure (eliminating 10/10s false drops at 12% utilization on Windows and macOS); Windows `mf_encoder.rs` configures `CODECAPI_AVEncMPVGOPSize` before optional LTR/GIR with a `[1200..120]` descending driver-compatibility ladder plus full `9/9` `ICodecAPI` and `kf=`/`max_kb=` telemetry.
- **Wall-Clock AAudio Jitter Envelope & Proactive WAN Cruise 1x Audio RED**: Replaces 100Hz packet-count `1/16` EWMA (`160ms` decay) with shared `AdaptiveAudioJitterTracker` (`20s` wall-clock half-life, `15s` underrun hold, `<=55ms` soft-catchup band), WAN partial-underrun re-priming, instant `reset_all_tracking()` on `flush()`, and zero-LAN-tax proactive `1x` audio RED on WAN `Cruise` (`>=2.5 Mbps`).
- **Android Background Full-Media Pause & Race-Free Wake Recovery**: `onStop()` pauses both host video (`VideoStreamControl`) and audio (`AudioControl`) while preserving split-screen/PiP; background reconnects suppress surface attach, Wi-Fi lock, ViGEmBus gamepad sync, and `ull=true`; adds lock-protected TOCTOU reconciliation, `retryActiveForegroundMediaResume`, and pre-resume `stats[0]` seeding for preserved-Surface wakes.
- **Phase-Consistent FEC, Smooth `enc_gain` Ramp, Bounded DRS Escape & WAN 120fps Gate**: Fixes `ProbeUp` app-limited 2s ping-pong and 1-tick stale `-26%` FEC cliff, makes `enc_gain` `1.03..1.15` $C^0$-continuous, adds bounded (`<=1.75x`) uncontested DRS-escape nudges with failure backoff, bounds `Cruise` RTT-glitch protection (`1.8s`/`1250ms`), and requires sustained `>=3.0s` active high-bandwidth confirmation for WAN `120fps`.
- **Verification**: 27/27 `congestion_exam_suite` (`E01`–`E21f`), 14/14 chaos profiles, 470/470 `windows` unit tests, Android NDK ARM64 build + 547/547 JVM tests + strict native freshness APK, macOS Swift tests (`-warnings-as-errors`), and privacy scan all pass.

---

## [0.9.0-rc.4] - 2026-12-30

> **Vela v0.9.0-rc.4 候选版（build 62）：彻底根除 `rc.3` 实测 WAN 零缓冲限速（6.8 Mbps）与 120Hz VDD + 60fps 游戏串流卡顿的 7 项核心根因（发送端因果丢包剥离 + 单调 ProbeUp 天花板推进 + 滞后包络墙钟编码器超发伺服 + 全端统一 800 kbps 下限 + Windows 120Hz VDD 60fps 相位锁 / NVENC `MF_MAX_QP_WAN=48` / VBV 25% 门控 / 旋转重启 FPS 继承 + ULL 播放端防单向棘轮 + Android AAudio 20ms WASAPI 节拍保护与 WAN 探测期主动 RED + macOS SmoothMotion 与真实像素预算 DRS 对齐），新增 E20 实景 85s 闭环考题与 5 项必现回归测试全绿**

### 核心更新（简体中文）

- **BBR-Media 因果丢包与单调天花板推进（根除 10–15 秒周期性撞墙爆冲）**
  - 发送端按 `last_backoff_cut_seq` 剥离接收端 1s 粘性 `LossTracker` 的历史丢包（并以实时 `feedback_loss_rate` 封顶避免 >9 Mbps 48 样本 TWCC 截断伪造丢包），根除单次限速撞墙引发的连续三连砍。
  - `ProbeUp` 突破不再清空 `ceiling_kbps` 退回无保护 `Startup` 爆冲 `11M/120fps`，改为单调推进天花板并保留低估天花板的实测峰值；WAN 路径 `< 9.5 Mbps` 禁止切入 `120fps`；修复 5G `Startup` 抖动误停与 `Cruise` 零排队微降棘轮。
- **滞后包络墙钟编码器超发伺服与全端统一 800 kbps 下限**
  - 以 500ms 墙钟 + `[win_start-300ms, win_end]` 命令滞后包络取代按 `target_fps` 除帧长的估算，彻底免疫 60/35fps 游戏在 120fps 上限下及 250–400ms VBV 滞后导致的伪 2.25x 锁定；仅在非 `Drain` 连续 2 拍积压时启动防卡死微调。
  - 统一 Rust `UnifiedRateController`、Windows `CaptureControl` / `session` 与 macOS `CapturePipeline` 的最低码率下限为 `800 kbps`（消除 `600k` vs `2000k` 死锁）。
- **Windows 120Hz VDD 60fps 采集节拍、NVENC CBR/VBV 与旋转重启修复**
  - 修复 `advance_deadline_after_frame_emit` 等待后的相位锁为 `72% * frame_budget`（60fps 约 `12ms`），既过滤 120Hz 8.33ms 倍帧又不再睡过 60fps 补帧 VSync（避免掉至 35–50fps）。
  - `MF_MAX_QP_WAN` 放宽至 `48` 使 NVENC 在复杂 3D 运动下严格遵守 CBR；`CODECAPI_AVEncCommonBufferSize` 仅在码率变动 ≥25% 时更新、上调限频 ≥500ms、`drops=disp` 改为按帧周期计数；`SetOrientation` 等重启路径继承当前 ABR FPS（不再硬灌 `120fps`）。
- **ULL 播放端防棘轮、Android AAudio 20ms WASAPI 节拍保护与 macOS 对齐**
  - 修复 `AdaptivePlayoutPacer` 的 `anchor_arrival_ns` 单向棘轮（允许早到帧即时回调并限幅晚帧上拉 ≤1.5ms），单次 40ms 抖动不再将 ULL 永久钉死在 `24.0ms`。
  - Android AAudio 过滤 `< max(0.5*expected, 4ms)` 组内间隔，防止双 10ms WASAPI 跨 1ms 时钟沿拉垮 `burst_cadence_ms`；WAN `Startup`/`ProbeUp` 主动开启 `1x` 音频 RED。
  - macOS `VELA_EVENT_ABR_UPDATE` 下发真实 `wire_budget_kbps` / `audio_bitrate_kbps` / `enc_gain_ewma` 供 DRS 独立决策，并补齐 `VelaBppDrsPriority.smoothMotion` 与 Xcode 16.4 / 26+ Swift 6 兼容。
- **回归测试与仿真考场**
  - 新增 `E20`（85s 6.8 Mbps 零缓冲限速 + 120Hz VDD 60fps 游戏，`pli` `12 -> 0`、`util` `41% -> 79%`、`p95_playout` `24.0ms -> 3.0ms`、`aud_under` `40 -> 0`）及 5 项定向单测，全量 21/21 考题（含 `E18` 24/24 随机盲测与 `E14` 真实 QUIC `0/5153` 尾丢包）与 14/14 Chaos Gate 全部通过。

### Highlights (English)

- **Causal Post-Cut Loss & Monotonic `ProbeUp` Ceiling**: Eliminates triple-cut spirals caused by the receiver's 1.0s sticky `LossTracker` (capped by live `feedback_loss_rate` against 48-sample TWCC truncation), advances `ceiling_kbps` monotonically instead of wiping into blind `11M/120fps` `Startup`, blocks WAN `< 9.5 Mbps` `120fps` flips, and fixes 5G `Startup` `Underusing` stalls and `Cruise` zero-queue ratchets.
- **Lag-Bracketed Wall-Clock `enc_gain` Servo & Unified `800 kbps` Floor**: Replaces `target_fps`-divided per-frame gain estimation with lag-bracketed 500ms wall-clock identification (immune to 60/35fps games under a 120fps cap and 250–400ms VBV lag) and unifies the `800 kbps` floor across Rust, Windows, and macOS.
- **Windows Capture Pacing, MFT CBR Compliance & Orientation Restart FPS**: Updates post-wait pacing to `72% * frame_budget` for 120Hz VDD + 60fps games, relaxes `MF_MAX_QP_WAN` (`38 -> 48`), gates `AVEncCommonBufferSize` updates to `>= 25%` deltas, rate-limits upward bitrate raises (`>= 500ms`), fixes `drops=disp` accounting, and preserves active ABR FPS across `SetOrientation` and pipeline restarts.
- **ULL Playout Anti-Ratchet, AAudio 20ms WASAPI Cadence & macOS Parity**: Fixes `AdaptivePlayoutPacer`'s one-way anchor ratchet (`24.0ms` peg), filters intra-burst `< 4ms` dual-10ms WASAPI spacing in `android_aaudio.rs` with proactive WAN `Startup`/`ProbeUp` 1x audio RED, and aligns macOS with `800 kbps` floor, decoupled wire-budget DRS, and `SmoothMotion` priority.
- **Regression Coverage**: Added `E20` (85s live `rc.3` 6.8 Mbps zero-buffer clone: `pli` `12 -> 0`, `util` `41% -> 79%`, `p95_playout` `24.0ms -> 3.0ms`, `aud_under` `40 -> 0`) plus 5 targeted unit tests; full 21/21 exam suite (`E18` 24/24 holdout) and 14/14 chaos gates pass.

---

## [0.9.0-rc.3] - 2026-12-29

> **Vela v0.9.0-rc.3 候选版（build 61）：弱网拥塞控制四层正交重构（4 状态 BBR-Media 线速预算 + 严格字节守恒与免跳帧污染编码器超发伺服 + 零 PLI 探测轻盾 + 单一权威 QUIC CWND + Windows Host SmoothMotion BPP DRS 接线 + WAN 有界 ULL 播放平滑 & 20ms WASAPI 节拍感知自适应音频环 + 20 项历史错题仿真考场与 24 场景随机 Holdout 验证）以及 Windows Host UI 对齐与交互体验修复**

### 核心更新（简体中文）

- **四层正交弱网拥塞控制与画质/音画稳态重构**
  - **Layer 1（BBR-Media 线速预算与单一权威 QUIC CWND）**：以 4 状态机（`Startup / Cruise / ProbeUp / Drain`）替换原多布尔补丁 AIMD，跨静屏记忆已证实链路天花板（杜绝静屏盲目飙升至 16 Mbps 撞墙），以投递率缺口（`acked < 0.85 * send`）区分 policer 饱和与随机/突发无线丢包，加速 512 KiB 深缓冲 DERP 排空（`p95` 排队压至 `< 5ms`），并将 QUIC `DelayBoundedBbr` CWND 底线与 Layer-1 连续对齐。
  - **Layer 2（严格字节守恒与免跳帧污染编码器超发伺服）**：逐帧追踪真实 P 帧体积对比编码器命令码率（`enc_gain_ewma`），根除 Windows NVENC MFT +45%~+65% 超发撑爆 `FramePacer` 导致的 25%~41% 采集丢帧；移除丢包期将 FEC 归零的上限截断并在 `ProbeUp` 配备 1.8% 轻盾（Cruise/LAN 零开销）；放宽紧急 NACK 突发配额（`6` MTU）与 Fast-PLI 等待窗（`1.85 RTT`）。
  - **Layer 3（Windows Host `SmoothMotion` BPP DRS 接线）**：暴露 `wire_budget_kbps` 与 `enc_gain_ewma` 至 `RtcSenderTelemetry`、`VelaSession` 及 `[abr]` 日志；Windows Host 在 `VelaRtc` 模式下按真实媒体预算（`wire_budget - audio`）一步降档并采用 `52 mBPP / 15s` 升档死区与 `12s` 重启冷却，静屏文字零降分辨率。
  - **Layer 4（WAN 有界 ULL 播放平滑 & 节拍感知自适应 AAudio 水位）**：WAN 开启手柄 ULL 时启用有界平滑（目标上限 `20ms` / 排程上限 `24ms`，LAN 维持 `0.0ms` 零税）；AAudio 感知 Windows 20ms WASAPI 突发节拍并将 WAN 自适应目标扩展至 `70ms`（LAN 保持 `8~12ms`），彻底消除 20ms 突发导致的音频欠载。
  - **历史错题全量仿真考场（`E01..E19b` + 24 场景随机 Holdout）**：新增 20 项闭环考题（含真实 `quinn` Socket 4.5M policer 端到端与 24 场景随机盲测），全量通过（原 `rc.2` 基线 `0/19`）。
- **Windows Host WebView2 UI 对齐与交互修复**
  - 修复状态栏/更新区「检查更新」按钮垂直对齐、设置项卡片排版、按钮反馈态与相关 IPC 交互合约回归测试。

### Highlights (English)

- **4-Layer Uncoupled Congestion Control & Weak-Network Stability Overhaul**:
  - Replaced legacy patch-heavy AIMD with a 4-state BBR-Media controller (`Startup / Cruise / ProbeUp / Drain`) preserving proven ceilings across static idle, separating policer delivery deficits (`acked < 0.85 * send`) from wireless random/burst loss, draining deep-buffer DERP queues to `< 5ms` p95, and aligning QUIC `DelayBoundedBbr` CWND continuously with Layer-1 pacing.
  - Added skip-immune per-frame encoder overshoot servo (`enc_gain_ewma`) and strict wire byte conservation (eliminating 25–41% MFT overshoot pacer skips and never zeroing FEC under active loss), lightweight `1.8%` `ProbeUp` FEC shield (zero Cruise/LAN tax), expanded urgent NACK burst allowance (`6` MTUs), and `1.85 RTT` Fast-PLI grace.
  - Wired `SmoothMotion` `BppDrsController` (`wire_budget - audio`, one-step downscale, `52 mBPP / 15s` upscale deadband, `12s` restart cooldown, static-text native guard) into Windows Host `VelaRtc` sessions with `wire_budget_kbps` / `enc_gain_ewma` telemetry.
  - Bounded WAN ULL playout smoothing (`<= 20ms` target / `<= 24ms` schedule-ahead; strict `0.0ms` on LAN) and cadence-aware adaptive AAudio ring (`8..=70ms` WAN / `8..12ms` LAN) eliminating 20ms WASAPI burst underruns.
  - Added `congestion_exam_suite` (20 closed-loop historical-incident exams including real `quinn` socket 4.5 Mbps policer E2E and 24-regime randomized Holdout sweep: `20/20` pass vs `0/19` baseline on `rc.2`).
- **Windows Host WebView2 UI Polish**: Fixed check-for-updates button alignment and interactive layout/state polish with expanded IPC contract tests.

---

## [0.9.0-rc.2] - 2026-12-29

> **Vela v0.9.0-rc.2 候选版：全栈架构与性能跃迁大版本（13.6×–15.4× NEON/AVX2 SIMD GF(2^8) FEC、46× O(1) TWCC 环、Gilbert-Elliott 突发丢包 + ULP + Fast-PLI + 5G 切网重锚、0x19/0x1A 音频 RED 与 0x1B/0x1C 聚合输入数据报、零 JNI rusty-opus AAudio、BinaryAsset Stream-0 分流、TLS 1.3 0-RTT PSK 与 Android MBB <200ms 漫游、BPP DRS + 时间衰减播放节拍器 + V5 MediaCapabilitiesV2、Windows/macOS 零拷贝管线提速、vela-domain 统一更新引擎与 PR #134 局域网/音画/升级稳定性修复）**

### 核心更新（简体中文）

- **纯 Rust 传输与纠错内核大幅提速（Wave 0–1）**
  - **SIMD GF(2^8) FEC 与 O(1) TWCC**：Reed-Solomon 前向纠错接入 ARM64 NEON / x86_64 AVX2 向量化查表（实测吞吐提升 `13.6×–15.4×`）；TWCC 丢包与延迟追踪重构为 `O(1)` 定长环形结构（提升 `46×`）；关键热路径 crate（`vela-transport`、`vela-rfb`、`vela-ffi`、`zlib-rs` 等）启用 `opt-level=3` 优化。
  - **突发丢包防护与快速恢复**：引入 Gilbert-Elliott 突发丢包感知、ULP 分级保护与 5G 切网重锚，修复 PLI 锁定与 NACK 捎带竞争（Fast-PLI），在跨国弱网与蜂窝切站场景下显著减少冻结时间。
  - **`0x19/0x1A` 音频 RED、`0x1B/0x1C` 聚合输入与 Stream-0 分流**：全面打通冗余音频 RED 数据报与多事件合并 `InputBundle` 数据报；大体积二进制文件与剪贴板资产分流至独立 `BinaryAsset` Stream-0 并拆分无锁热路径，彻底消除大载荷阻塞实时音视频与操控。
  - **零 JNI 纯 Rust 音频直通**：Android 端升级零 JNI 拷贝 `rusty-opus` 直喂 AAudio 通路，进一步压低端到端音频延迟与 GC 抖动。
- **跨网极速漫游、BPP 智能画质与 V5 协议升级（Wave 2）**
  - **TLS 1.3 0-RTT PSK 与 Android MBB `<200ms` 漫游**：启用 TLS 1.3 0-RTT 会话票据重连；Android 客户端支持先建后断（Make-Before-Break）Wi-Fi / 蜂窝 / USB 无缝切换，网络切换中断收敛至 `<200ms`；同步上线 MediaCodec Adaptive Playback 无缝切分辨率、LTPO 动态刷新率协同与全链路 `requestUnbufferedDispatch` 非缓冲触控。
  - **BPP 动态分辨率缩放（DRS）与共享时间衰减节拍器**：新增基于每像素比特率（BPP）的动态分辨率缩放与跨端共享时间衰减播放节拍器（Playout Pacer），在高抖动链路下兼顾清晰度与帧间距平稳；新增 `V5` 扩展能力 `MediaCapabilitiesV2`（discriminant `67`），同时严格保持 `0..=66` 与 `v0.8.7` GA 对端字节级向下兼容。
- **Windows / macOS 原生管线提速与统一架构（Wave 2–3）**
  - **Windows Host & Viewer**：DXGI 采集新增 `DirtyRects` 增量捕获、HDR SRV 与 VideoProcessorInputView 缓存，发布构建启用 Thin LTO 与 `zlib-rs` 高速 RGB24 PNG 压缩；Windows Viewer 接入 `WM_INPUT` 原始低延迟输入与纯 Rust `rusty-opus` 音频解码。
  - **macOS Host & Viewer**：支持可丢弃非参考帧与预热 `IOSurface` 池，macOS Viewer 升级硬件 `420f` 零拷贝管线与独立快速输入队列。
  - **统一更新核心与 CLI 守护池化**：三端更新 URL 规划、Ed25519 验签与下载看门狗统一沉淀至 `core/vela-domain`；抽离 `vela-client-core` 与 `HandleTable` 拆分原传输/FFI 单体，并新增 `vela` CLI 守护连接池与 PTS 端到端基准套件。
- **局域网稳态、色彩收敛与 Windows 静默升级修复（#134）**
  - 修复局域网 ABR 微丢包波动、私网路由滞后、NVENC 码率死区与 `VelaRtc` 切换 IDR 栅栏，避免 Wi-Fi 短暂抖动触发误切或掉帧。
  - 对齐 SDR 视频与静帧 sRGB 色彩空间并加入 `StillOverlayStabilityGate` 抗频闪防抖门禁；修复 macOS Viewer 解码 `10ms` `ext_v4` Opus 音频。
  - 完善 Windows Session-0 连续静默自升级、活跃会话期延迟托盘交接与可恢复更新循环。

### Highlights (English)

- **Core Rust Transport & FEC Acceleration (Wave 0–1)**: Vectorized NEON/AVX2 SIMD GF(2^8) Reed-Solomon FEC (`13.6x–15.4x` speedup), `46x` `O(1)` ring-buffer TWCC tracking, Gilbert-Elliott burst-loss modeling + ULP + Fast-PLI (fixing PLI lock / NACK piggyback) + 5G handover re-anchoring, `opt-level=3` hot crates, `0x19/0x1A` Audio RED & `0x1B/0x1C` `InputBundle` datagrams, `BinaryAsset` Stream-0 offload with lock-free hot-path split, and zero-JNI `rusty-opus` direct AAudio playback on Android.
- **Sub-200ms Roaming, BPP DRS & V5 Protocol Synergy (Wave 2)**: TLS 1.3 0-RTT PSK resumption, Android Make-Before-Break (`<200ms`) network roaming, MediaCodec Adaptive Playback, LTPO refresh alignment, `requestUnbufferedDispatch`, BPP-driven Dynamic Resolution Scaling (DRS), shared time-decay playout pacer, and `V5` `MediaCapabilitiesV2` (discriminant `67`) while strictly preserving `0..=66` wire compatibility with `v0.8.7` GA peers.
- **Native Windows / macOS Pipelines & Unified Architecture (Wave 2–3)**: Windows DXGI `DirtyRects`, HDR SRV / VPIV caching, Thin LTO, `zlib-rs` RGB24 PNG, `WM_INPUT` raw input, and `rusty-opus` Viewer audio; macOS disposable non-reference frames, warm `IOSurface` pool, `420f` hardware Viewer path, and fast input queue; unified `vela-domain` updater core across platforms, extracted `vela-client-core` & `HandleTable`, `vela` CLI daemon pooling, and PTS benchmark harness.
- **LAN, Audio, sRGB & Windows Updater Hardening (#134)**: Stabilized LAN ABR micro-drops, private-LAN route hysteresis, NVENC deadband, and `VelaRtc` handoff IDR fencing; aligned SDR video/still sRGB color space with `StillOverlayStabilityGate` anti-strobe debouncing; fixed macOS Viewer `10ms` `ext_v4` Opus audio decode; hardened consecutive Windows silent service upgrades and active-session tray handoff deferral.

---

## [0.8.7] - 2026-12-27

> **Vela v0.8.7 正式版（build 58）：第一性原理全链路超低延迟音视频与游戏串流大版本（`ext_v3`/`ext_v4` 协议升级：双端 10ms `RestrictedLowDelay` Opus + `0x19` 冗余音频与 5G AAudio 自适应抗抖动/受控 Opus PLC、华为/荣耀与老版 Android AAudio 静默坑与直连卡静音根治、虚拟手柄 `0x15 + 0x05` 双通道零 HOL 边沿 + Android 零重组绘制与非缓冲触控 + Windows ViGEmBus 独立非阻塞工作线程、公网突发丢包保护 + Global IPv6 直连 + 蜂窝高帧率稳态 + 全屏游戏切出防错位、手机 `NATIVE` 原生 1:1 点对点显示与 12 项免 ADB 端侧媒体遥测）**

### 核心更新（简体中文）

- **端到端超低延迟音频与 5G 抗抖动闭环（#126 / #130 / #131）**
  - **10ms 纯 Rust Opus + `0x19` 冗余音频与受控 PLC**：Windows 与 macOS 统一切换纯 Rust `rusty-opus`（`RestrictedLowDelay`、`10ms` 帧长、深度 3 丢旧发送环），对 `ext_v3+` 对端启用 `0x19` 冗余音频数据报（覆盖单包与 `2..=64` 突发丢包的前帧恢复），剩余 `1–3` 帧缺口由已 `primed` 连续流的原生 Opus PLC 平滑补帧。
  - **Android AAudio 原子自适应水位与全机型兼容**：将 `preroll / trim / max` 水位打包进单一 `AtomicU64` 供实时回调无锁读取，局域网保持 `8 / 14 / 26 ms` 零税基线，5G 蜂窝抖动时平滑扩充至最高 `36 / 48 / 72 ms` 并免疫 WASAPI 静音停顿与 20ms 自裁剪；新增 `shouldAllowExclusiveAaudio` + `nativeOpenEx` 为华为/荣耀及 `Android < 12` 跳过 MMAP `EXCLUSIVE` 静默坑改走低延迟 `SHARED`（`USAGE_MEDIA`）；新增 `prepareDirectAaudioHandle()` 与 Rust `nativeBindDirectAaudioSink` 解静音兜底，彻底根治重连/切后台/开关静音后直连 AAudio 永久静音。
- **虚拟手柄全链路低延迟重构（`ext_v4` · #130）**
  - **双通道零 HOL 按键/扳机边沿**：`ProtocolExtensionCapabilities` 升至 `v4`，按键按下/抬起、扳机与摇杆归零先以 `0x15` 不可靠数据报零队头阻塞即时投递并辅以 `0x05` 可靠流兜底，接收端采用无回绕 `u64` 代际状态机去重（防吞极速轻点且防旧流覆盖新摇杆），稳态摇杆不再溢出污染 `0x05`。
  - **全栈消除输入滞后**：Rust `FastInputSender` 就地合并同槽位稳态摇杆；Android 虚拟手柄激活时启用 `requestUnbufferedDispatch` 非缓冲触控分发、先发帧再触发状态更新与触感、高频摇杆下沉至 `Canvas` Draw 阶段实现零根布局重组；Windows `VigemGamepadBackend` 增加 Xbox 360 / DS4 量化报告去重并将阻塞型 `GetOverlappedResult` 驱动调用卸载至独立 OS 工作线程。
- **公网 / 5G 蜂窝高帧率稳态与游戏画质重构（#126 / #128 / #129）**
  - **网络层全面加固**：`AdaptiveVideoRouter` 引入 `lan_proven` 锁态终结局域网 `stream <-> rtc` 横跳；`DelayBoundState` 补齐浅队列灾难突发丢包保护同时保留 `<=3%` 随机丢包免疫；`GccController` 与 `FramePacer` 消除零丢包蜂窝抖动单拍腰斩锯齿与 `800 kbps` 死锁；Windows/macOS 采集反压按帧率自适应并保底 `>=15 fps`；WAN / `<15 Mbps` 自动抑制未限速 4K 空闲静帧爆灌；全端打通 Windows/macOS 公网 Global IPv6 `HostDirectEndpoints` 直连。
  - **高帧超清与体验细节**：Windows 启用会话级 `timeBeginPeriod(1)`、MFT `QualityVsSpeed=58` 及 4K 低带宽自动 GPU 下采样；Android 修复 NDK 硬解 `0ms` 低延迟直出 Split-Brain、新增 1:1 点对点 `NATIVE` 显示档位、限制 `SetOrientation` 仅在前台且持有焦点时同步以杜绝切出竖屏应用导致全屏游戏错位；新增 12 项 `ClientMediaTelemetry` 端侧遥测与 Windows `config.json` UTF-8 BOM 兼容及 Session-0 静默升级闭环。

### Highlights (English)

- **End-to-End Ultra-Low-Latency Audio & 5G Anti-Jitter (#126, #130, #131)**: Unified 10ms `RestrictedLowDelay` pure-Rust Opus + `0x19` redundant audio datagrams (with burst `prev_opus` recovery and guarded Opus PLC), tear-free `AtomicU64` adaptive AAudio watermarks (`8/14/26ms` zero-tax LAN expanding up to `36/48/72ms` on 5G jitter while immune to WASAPI silence pauses and 20ms self-trimming), Huawei/Honor & pre-Android 12 `SHARED`/`USAGE_MEDIA` quirk bypass via `nativeOpenEx`, and permanent fix for direct-bound AAudio staying muted after `pauseAndFlush()` / `resetStream()` / mute toggles.
- **Full-Stack Virtual Gamepad Latency Optimization (`ext_v4`, #130)**: Dual-path speculative `0x15` + reliable `0x05` gamepad edge delivery with unwrapped `u64` generation deduplication, eager FFI analog coalescing, Android `requestUnbufferedDispatch` + send-before-haptics + draw-phase-only zero-recompose stick rendering, and Windows `ViGEmBus` quantized report deduplication on a dedicated non-Tokio OS worker thread.
- **WAN / Cellular High-FPS Stability, Global IPv6 & Visual Quality (#126, #128, #129)**: `lan_proven` router latch, `DelayBoundState` burst-loss hardening, app-limited cellular GCC & live-loss `FramePacer` stability, FPS-adaptive capture backpressure (`>=15 fps` floor), WAN unpaced 4K `StillFrame` suppression, cross-platform Global IPv6 `HostDirectEndpoints` direct bypass, Android Rust NDK `0ms` interactive playout, `NATIVE` 1:1 display preset, foreground/focus-gated `SetOrientation` preventing fullscreen game displacement, and 12-field `ClientMediaTelemetry`.

---

## [0.8.7-rc.5] - 2026-12-26

> **Vela v0.8.7-rc.5 候选版（build 57）：修复华为平板 / 安卓端直连 AAudio 无声问题（华为/荣耀及 Android <12 跳过 MMAP `EXCLUSIVE` 静默硬件坑改走低延迟 `SHARED` `USAGE_MEDIA`，修复断线重连/切后台/开关静音后直连 Rust AAudio 永久卡静音的缺陷与异步 flush 竞态）**

### 核心更新（简体中文）

- **华为 / 荣耀与老版 Android AAudio 静默输出修复**
  - 新增设备策略 `shouldAllowExclusiveAaudio` + JNI `nativeOpenEx`：对 `HUAWEI` / `HONOR`（鸿蒙/EMUI Histen 多扬声器链路在 MMAP `EXCLUSIVE` 模式下可静默无声）以及 `Android < 12 (API < 31)` 设备跳过 `AAUDIO_SHARING_MODE_EXCLUSIVE`，直接以 `AAUDIO_SHARING_MODE_SHARED` + `LOW_LATENCY`（`AAUDIO_USAGE_MEDIA`）打开 AudioFlinger FAST 低延迟通路；现代非华为 Android 12+ 机型继续保留 `EXCLUSIVE`。
- **直连 Rust AAudio 重连/静音后永久卡静音修复**
  - 修复 `pauseAndFlush()` 将 Rust `AaudioSharedState.muted` 置为 `true` 后，重连/切后台恢复/取消静音时 `syncDirectAaudioSinkBinding()` 直接绑定句柄绕过 Kotlin `ensurePlaying()` 导致整段会话静音的问题；新增 `VelaAudioPlayer.prepareDirectAaudioHandle()` 同步消费待处理 flush 并显式解静音，同时在 `setMuted(false)`、`handlePendingPauseAndFlushLocked()` 与 Rust `nativeBindDirectAaudioSink()` 三层兜底，彻底消除静音锁死与异步 worker 竞态。

### Highlights (English)

- **Fix Android / Huawei Tablet Silent AAudio Playback**: Added `shouldAllowExclusiveAaudio` + `nativeOpenEx` to skip `AAUDIO_SHARING_MODE_EXCLUSIVE` (known silent MMAP quirk on Huawei/Honor Histen DSP and Android < 12 / API < 31) and open low-latency `SHARED` (`USAGE_MEDIA`) directly while keeping `EXCLUSIVE` on modern Android 12+ non-Huawei devices; fixed direct Rust AAudio bind staying permanently muted after `pauseAndFlush()` / `resetStream()` / mute toggles via `VelaAudioPlayer.prepareDirectAaudioHandle()`, `setMuted(false)` unmute sync, worker flush guard, and Rust `nativeBindDirectAaudioSink` defense-in-depth `set_muted(false)`.

---

## [0.8.7-rc.4] - 2026-12-26

> **Vela v0.8.7-rc.4 候选版（build 56）：5G 蜂窝音频抗抖动与虚拟手柄端到端低延迟优化（Android AAudio 自适应抗抖动水位 + 受控 Opus PLC + `0x19` 突发丢包前帧恢复消除 5G 音频卡顿/断续；协议 `ext_v4` 虚拟手柄边沿 `0x15 + 0x05` 双通道零队头阻塞、FFI 摇杆实时合并、Android 零根重组绘制与非缓冲触控分发、Windows ViGEmBus 独立非阻塞工作线程与量化去重）**

### 核心更新（简体中文）

- **5G 蜂窝音频抗抖动与连贯性优化**
  - **AAudio 原子打包自适应水位（LAN 零延迟开销）**：将 `preroll / trim / max` 水位打包进单一 `AtomicU64` 由回调无锁一次性读取；局域网继续保持 `8 / 14 / 26 ms` 极速基线，仅在连续音频流实测出现 RFC 3550 传输抖动或连续欠载时自动平滑扩充至最高 `36 / 48 / 72 ms` 并于稳定后缓慢回落，同时彻底免疫 WASAPI 静音停顿误判，并修复 `20 ms` 音频流的自裁剪陷阱。
  - **突发丢包恢复与受控 Opus PLC**：`0x19` 冗余音频数据报在 `gap ∈ [2, 64]` 连续丢包时仍恢复 `prev_opus`（`seq - 1`），剩余未恢复的 `1–3` 帧在已 primed 且缓冲未超限时自动由原生 Opus PLC 补帧，彻底消除 5G 蜂窝每秒十余次欠载导致的卡顿与杂音。
- **虚拟手柄全链路端到端延迟压缩**
  - **协议 `ext_v4` 双通道零 HOL 按键/扳机边沿**：按键按下/抬起、扳机与摇杆归零在协商 `ext_v4` 后先以 `0x15` 不可靠数据报零队头阻塞投递、同时保留 `0x05` 可靠流兜底，接收端采用无回绕 `u64` 代际状态机去重并严格要求 `0x15` 连续步进，既杜绝 5G `0x05` 丢包卡死按键，又保证极速轻点（`Down` 丢包后 `Up` 先到）绝不被吞键，且稳态摇杆在数据报缓冲瞬满时不再溢出污染 `0x05`。
  - **Android 零延迟触控与零重组渲染**：`SessionActivity.dispatchTouchEvent` 在虚拟手柄激活且非编辑态时对 `ACTION_DOWN` 请求 `requestUnbufferedDispatch`（消除 60Hz VSYNC 触控批处理延迟）；`VirtualGamepadOverlay` 改为先发送原生帧再更新状态/触发触感，并将摇杆高频绘制下沉至 `Canvas` Draw 阶段与叶节点 `derivedStateOf`，拖动摇杆时根布局重组降为 `0`。
  - **FFI 实时合并与 Windows ViGEmBus 异步化**：`FastInputSender` 对同槽位同按键稳态摇杆帧就地合并（零 FIFO 积压）；Windows `VigemGamepadBackend` 对 Xbox 360 / DualShock 4 量化报告去重，并将阻塞型 `GetOverlappedResult` 驱动调用卸载到独立 OS 工作线程（保留全部按键/归零边沿顺序、合并同槽位稳态摇杆），不再阻塞 Tokio 输入循环。

### Highlights (English)

- **5G Cellular Audio Anti-Jitter & PLC Continuity**: Packed AAudio watermarks into a single tear-free `AtomicU64` with RFC 3550 transit-jitter and continuous-stream-only underrun adaptation (zero-tax `8/14/26ms` LAN baseline expanding up to `36/48/72ms` on 5G jitter while immune to WASAPI silence pauses and 20ms self-trimming), extended `0x19` `prev_opus` recovery to multi-packet burst gaps (`2..=64`), and added guarded Opus PLC (`1..=3` frames) on primed continuous streams.
- **End-to-End Virtual Gamepad Latency Optimization (`ext_v4`)**: Added dual-path speculative `0x15` + reliable `0x05` gamepad edge delivery gated on `ProtocolExtensionCapabilities.version >= 4` with unwrapped `u64` generation deduplication (zero 4-bit wraparound aliasing, quick-tap preservation, and no steady-analog spillover onto `0x05`), eager in-place FFI analog coalescing, Android `requestUnbufferedDispatch` + send-before-haptics + draw-phase-only stick rendering (zero root recomposition), and Windows `ViGEmBus` quantized report deduplication offloaded to a dedicated non-Tokio OS worker thread.

---

## [0.8.7-rc.3] - 2026-12-26

> **Vela v0.8.7-rc.3 候选版（build 55）：移动蜂窝高帧率稳态与全屏游戏切出防错位修复（消除零丢包蜂窝 RTT 抖动下 GCC `4.7–7.8 Mbps -> 2 Mbps` 单拍腰斩锯齿、解除突发丢包恢复后旧 EWMA 对 `FramePacer` 的 `800 kbps` 死锁并加速 FEC 回落、Windows/macOS 采集反压阈值按帧率自适应并保底 `>=15 fps`、修复 Android 切出至竖屏应用在后台触发 `SetOrientation(Portrait)` 导致 Windows 虚拟屏全屏游戏窗口错位的问题）**

### 核心更新（简体中文）

- **移动网络 / 蜂窝热点高帧率稳态修复（#129）**
  - **消除零丢包 `60 ↔ 30fps` 码率锯齿**：`GccController` 在 `loss <= 0.5%`、延迟平稳且无持续排队时对低发包率（`< 45%` 目标码率）应用受限流免疫单拍 `1.5×acked` 斩杀，并在 `<= 8 Mbps` 低码率段允许单帧排空（`<= 25ms`）下正常爬坡恢复。
  - **解除突发丢包后 Pacer `800 kbps` 锁死**：`RtcSenderEngine::sync_pacer_rate_with_acked` 改由实时反馈丢包率（`recent_feedback_loss_rate`）控制 `pacer_drain_cap`，`0%` 丢包立即解除限速；`observed_loss_rate > 2.2%` 时衰减系数提升至 `0.35`，避免短暂切站丢包后持续粘着 `19% FEC`。
  - **Win / Mac 采集反压按帧率自适应**：`30fps` 低码率段将 Pacer 反压跳过阈值从固定 `38ms` 自适应放宽至 `75ms`（不误杀 2 Mbps 单帧正常排空），并将最长跳过间隔由 `120ms`（`8.3 fps`）收紧至 `67ms`（保底 `>= 15 fps`）。
- **Android 虚拟屏全屏游戏切出防错位（#129）**
  - `SessionActivity` 仅在前台且持有窗口焦点（`OrientationLayoutReconciler.canSyncHostGeometry`）时同步 `SetOrientation`，切后台/失焦立刻取消待发重算，恢复焦点后采用 `250ms` 稳定防抖，彻底杜绝切去竖屏应用时后台翻转 Windows 虚拟屏（`2600×1200 -> 1200×2600 -> 2600×1200`）导致的 GTA 等全屏游戏画面错位。

### Highlights (English)

- **Cellular High-FPS Stability & Fullscreen Virtual-Display App-Switch Guard (#129)**: Prevented zero-loss cellular RTT jitter from guillotining app-limited GCC targets (`4.7–7.8 Mbps -> 2 Mbps`), switched `FramePacer`'s `pacer_drain_cap` to live receiver feedback loss so 0%-loss recovery immediately lifts the 800 kbps cap while decaying burst-spiked FEC EWMA faster, made Windows & macOS capture ingress backpressure thresholds FPS-adaptive (`38ms @ 60fps`, `75ms @ 30fps`, `67ms` max skip / `>= 15 fps` floor), and gated Android `SetOrientation` strictly on foreground + window focus with a 250ms resume-settle window so switching to portrait apps never flips Windows virtual displays underneath fullscreen games.

---

## [0.8.7-rc.2] - 2026-12-26

> **Vela v0.8.7-rc.2 候选版（build 54）：网络层与公网直连彻底加固（修复 `DelayBoundedBbr` 在 Tailscale/DERP 浅队列突发丢包下被 `1 MiB` 窗口锁死的问题、在 WAN/`<15 Mbps` 路径关闭未限速 4K 静帧爆灌、全端打通 Windows/macOS 公网 Global IPv6 直连 `HostDirectEndpoints` 绕过 VPN 双重封装与裸 IPv6 括号解析、修复 Windows `config.json` UTF-8 BOM 兼容、GUI 测试版通道直通 Session-0 服务静默升级及旧版用户态托盘自动切换）**

### 核心更新（简体中文）

- **公网 QUIC 突发丢包防护与 WAN 静帧防爆灌（#128）**
  - **拥塞窗口突发丢包保护**：`DelayBoundState` 对连续突发丢包（如浅队列 `lost=283/328, cong=28`）新增累计统计与灾难级 `rtc_cwnd_floor` 退避覆盖（按 `0.70×` 收紧并采用温和拥塞避免恢复），同时保持 `<=3%` 蜂窝随机丢包零降速。
  - **WAN / 低码率禁用自动 4K 静帧爆灌**：Windows 采集端在 `wan=true` 或 `<15 Mbps` 路径自动抑制 250ms 空闲 4K `0x04` 静帧叠加（保留锁屏/UAC 静帧与 LAN 高带宽清晰静帧），彻底消除公网 300–400KB 无节拍 UDP 突发导致的 `0.1–0.4 fps` 卡死。
- **跨端公网 Global IPv6 直连闭环（#128）**
  - **Windows Host 广播公网 IPv6**：新增 Win32 `GetAdaptersAddresses(AF_INET6)` 探测（自动过滤隧道/代理/虚拟网卡与回环/链路本地/ULA），向对端推送 `ControlMessage::HostDirectEndpoints`。
  - **macOS / Windows Viewer 与域解析统一修复**：支持解码持久化 `HostDirectEndpoints` 与 QR `"ipv6"` 字段并纳入并行拨号竞速；统一按 `[ipv6]:port` 格式化并修正裸 IPv6 冒号拆分及 Tailscale IPv6 (`fd7a:115c:a1e0::`) 分类。
- **Windows 配置与无感升级体验闭环（#128）**
  - `config.json` 读取自动剥离 UTF-8 BOM（兼容 PowerShell 5.1 写入）；新增零数据 ACL 事件 `Global\VelaServiceTriggerPrereleaseUpdate` 使 GUI 测试版通道一键直通 Session-0 静默升级；旧版 `%LOCALAPPDATA%\Programs\Vela` 用户态托盘检测到更新版 `Program Files` 服务时自动拉起新版并退出。

### Highlights (English)

- **WAN Burst-Loss Hardening, Global IPv6 Direct Bypass & Windows Updater Hygiene (#128)**: Added incremental catastrophic burst-loss protection with congestion-avoidance recovery to `DelayBoundState` (preserving 3% cellular random-loss immunity), suppressed unpaced automatic 4K idle `StillFrame` bursts on WAN/`<15 Mbps` links, wired Global IPv6 discovery & `HostDirectEndpoints` across Windows Host and macOS/Windows Viewers with proper `[ipv6]:port` formatting and Tailscale IPv6 classification, stripped UTF-8 BOMs in Windows config parsing, added `Global\VelaServiceTriggerPrereleaseUpdate` for GUI prerelease silent updates, and added automatic stale per-user tray handoff to the upgraded `Program Files` companion binary.

---

## [0.8.7-rc.1] - 2026-12-26

> **Vela v0.8.7-rc.1 候选版（build 53）：第一性原理全链路低延迟音频/控制与游戏画质重构（`ext_v3` 10ms `RestrictedLowDelay` Opus + `0x19` 冗余音频 Datagram、Android Rust 直喂 `AAUDIO_USAGE_GAME` 单层环、修复 Rust NDK 硬解 `0ms` 低延迟直出 Split-Brain 与天玑/三星/麒麟扩展键、根治 LAN `stream <-> rtc` 横跳与 Windows `15.625ms` 定时器截断、新增手机 `NATIVE` 原生 1:1 点对点超清档位与 Windows 4K 低带宽自动 GPU 下采样、新增免 ADB 12 项端侧媒体遥测回传）**

### 核心更新（简体中文）

- **游戏画质与高码率稳态重构（#126）**
  - **终结局域网无故横跳与零丢包断崖掉码率**：`AdaptiveVideoRouter` 引入 `lan_proven` 锁态消除 `6–9ms` Wi-Fi 单包抖动误切 `VelaRtc`；`GccController` 新增 `max(600ms, 2×RTT)` 突发预热窗口保护零丢包起播与 `Overusing` 平滑退避，退出 `VelaRtc` 彻底清空滑窗且禁止静止低流量污染 `StreamPerFrame` 120s 上限与空闲 `ewma_rtt_ms` 膨胀。
  - **解除 Windows Tailscale 令牌截断并升级编码画质**：Windows 新增会话级 RAII `timeBeginPeriod(1)` 消除 `15.625ms` 唤醒丢令牌；`FramePacer` 保留 `2×1080 B` 弱网下限并将上限放宽至 `16×1080 B`（`max_batch=16`）；Windows MFT 硬编提升 `QualityVsSpeed` 至 `58`、放宽 `>=10 Mbps` VBV 裕度至 `1.35×`、修正升/降码率更新顺序，并新增与 `EncodeResolutionLadder` 协同冷却的 4K 低带宽自动 GPU 下采样保护。
  - **手机 `NATIVE` 原生 1:1 点对点显示档位**：Android 新增 2px 偶数对齐的 `DisplayZoomPreset.NATIVE`（如 `2800×1260` 精确对齐 Windows `MttVdd` 与 macOS `CGVirtualDisplay` 1:1 像素，横屏/游戏模式自动启用，竖屏保留清晰默认字号）。
- **控制跟手度与输入零阻塞（#126）**
  - **修复 Android NDK 硬解 `0ms` 直出 Split-Brain**：将超低延迟开关、交互活跃期感知（`FeederQueue=2` + `0ms` 立即送显）及联发科天玑/三星/麒麟低延迟扩展键直接下沉至 Rust `NdkVideoDecoder`。
  - **零 HOL 相对鼠标与 `ext_v3` 点击/按键快车道**：在 Rust `FastInputSender` 单点维护累计 `0x02`（走 `0x15` Datagram）与 `>32768` 可靠 `0x05` 归零，修复 `diff==1` 长时 `f32` 准星漂移；`ext_v3` 下点击与按键走持久 `0x05` 专用流并与 `SessionInputState` 保持 IME 焦点、自动跟随、权限分级与锁屏回车防重 1:1 一致；macOS `.key` 迁入 `inputFastQueue`。
- **端到端极速音频与免 ADB 遥测闭环（#126）**
  - **双端统一 `rusty-opus` `RestrictedLowDelay` + `10ms` `0x19` 冗余 Datagram**：macOS 经 `vela-ffi` 直接以纯 Rust `rusty-opus` 替代滞留 20–26.5ms 首块的 `AudioToolbox`；Windows 全路径统一 Opus + `10ms` WASAPI 直出；双端改深度 `3` 丢旧发送环，对 `ext_v3` 对端启用 `0x19` 单包冗余音频 Datagram（旧版 `v0.8.6` 自动回退 `20ms` `0x03`）。
  - **Android 前台槽位 Rust 直喂 `AAudio`**：切换 `AAUDIO_USAGE_GAME (14)` + 水位 `8/14/26ms` + 真正 `nativeFlush`，前台活跃非 TTS 槽位零 JNI 折返直通单层环，遇蓝牙/USB 断连（`-1`/`-2`）自动解绑回退重建。
  - **`ext_v3` 端侧媒体遥测与日志降噪**：`ProtocolExtensionCapabilities` 升至 `v3`，每 5s 回传 12 项 `ClientMediaTelemetry`（NDK/AAudio/Datagram 实时指标）落盘主机日志；`iroh` 非 QUIC 杂散 UDP Initial AEAD 失败按 IP 聚合降为 `debug!`。

### Highlights (English)

- **First-Principles Low-Latency Audio, Control & Game Visual Quality (#126)**: Added `ext_v3` (`ProtocolExtensionCapabilities.version = 3`, 100% backward-compatible with `v0.8.6` `v2` peers) with 12-field `ClientMediaTelemetry`, `10ms` `RestrictedLowDelay` Opus + `0x19` redundant audio datagrams, `FastInputOp` `PointerButton`/`Key` on persistent `0x05`, `lan_proven` router latch & GCC burst warmup, Windows session-scoped `timeBeginPeriod(1)` + `16x1080` max pacer burst + `QualityVsSpeed=58` + 4K low-bitrate auto-downscale, Android Rust NDK `0ms` interactive playout + direct foreground `AAUDIO_USAGE_GAME` sink + even-aligned `NATIVE` 1:1 phone display profile, macOS pure-Rust Opus PCM capture & fast-queue keyboard routing, and per-IP `iroh` stray-UDP noise downgrade.

---

## [0.8.6] - 2026-12-25

> **Vela v0.8.6（build 52）：端到端超低延迟音频与 GTA 游戏模式（纯 Rust Opus 同步解码直通 AAudio、`12–35ms` 单点抖动缓冲与主动追帧、Windows 20ms 事件驱动 WASAPI 环回、手柄活动自动触发 0ms 播放节拍直通与 GCC 零丢包快速恢复 60fps）· macOS 远程锁屏解锁与黑屏幕帘彻底根治（修复 `SCStream 1003` 自动唤醒与虚拟屏回退、本地硬件键盘/触控板即刻解除 `screensharingd` 幕帘、移除 `universalAccessAuthWarn` 误判“UAC 安全输入模式”常驻、尊重 `-3817` 手动停止共享并完善唤醒切屏热刷新）**

### 核心更新（简体中文）

- **超低延迟音频管线与游戏模式（#121）**
  - **音频端到端延迟大幅压缩**：`core/vela-ffi` 在 `AaudioPcmSink` 内置纯 Rust `rusty-opus` 同步解码（含原生 Opus PLC）并通过 `nativeAaudioWriteOpus` JNI 直通，消除 Android `MediaCodec` 异步 IPC 与双层环形缓冲叠加；AAudio 水位收紧至 `12ms / 45ms / 20ms`（HAL `burst × 2`）；桌面音频 `AudioJitterBuffer` 收紧至 `12–35ms` 单点控制并增加头部主动追帧（24kHz Live TTS 免受影响）。
  - **Windows 20ms 事件驱动 WASAPI 音频**：`windows/src/audio.rs` 启用 `AUDCLNT_STREAMFLAGS_EVENTCALLBACK` + `20ms` 缓冲与 `RestrictedLowDelay` Opus 编码（不支持事件驱动的设备平滑回退 20ms 轮询）。
  - **游戏模式与传输层去堆积**：`core/vela-transport` 引入 `BoundedAudioRxQueue`（稳态 8 包 / 突发 12 包，满时丢旧保新）并加快零丢包 RTT 抖动后 `30 -> 60fps` 恢复；Android 检测到手柄输入自动开启 `ultraLowLatencyMode`（`AdaptivePlayoutPacer` 0ms 直通 + `BoundedVideoFrameQueue(maxFrames=2)`），常态播放节拍上限同步收紧至 `32/45ms`。
- **Windows 横竖屏切换鼠标指针几何同步修复**
  - 修复 Windows `SetOrientation` 与 `DisplayTargetControl` 切换虚拟屏方向（如竖屏 `1200×2600` 切横屏 `2600×1200`）时未同步刷新并推送 `DisplayGeometryV2` 与 `HostDisplaysUpdate` 的问题，并在 Android `DisplayChanged` 方向翻转时主动失效旧方向逻辑尺寸缓存，彻底消除横屏左右 2.1× 过快、上下 0.46× 迟钝及指针回弹乱跳。
- **macOS 远程锁屏解锁、`SCStream 1003` 与本地黑屏幕帘根治（#122, #123）**
  - **修复休眠/代理屏解锁 `CoreGraphicsErrorDomain 1003`**：`wakeDisplayNatively()` 保持 `2.0s` 活跃断言并在解锁入口主动唤醒屏幕；`startCapture()` 与运行期自愈统一覆盖 `.transitioning` 过渡态，第 1 次（`0.25s`）唤醒重解析重试，第 2 次（`+0.50s`，总计 `0.75s < 1.5s` 看门狗）自动回退创建 `CGVirtualDisplay`。
  - **根治回到 Mac 旁黑屏与切屏列表缺失**：检测到本地物理硬件 HID（`CGEventSource.secondsSinceLastEventType(.hidSystemState, ...) < 1.0s`）或再次锁屏/合盖时，自动释放暂停的 `screensharingd` Loopback RFB 幕帘、唤醒实体屏并刷新 `HostDisplaysUpdate`；`screensDidWake` / `didWake` 同步刷新屏幕列表。
  - **消除「UAC 安全输入模式」常驻误报与尊重手动停止共享**：从 `securityPromptOwnerNames` 移除普通层（`layer=0`）`universalAccessAuthWarn` 弹窗，并排除 `SCStreamError.userStopped (-3817)` 不再自动重拉采集流。

### Highlights (English)

- **Ultra-Low-Latency Audio & Game Mode (#121)**: Added pure-Rust `rusty-opus` synchronous decode with native PLC directly inside `AaudioPcmSink` (`nativeAaudioWriteOpus` JNI fast-path), tightened AAudio watermarks (`12/45/20ms`, HAL `burst * 2`), tightened desktop `AudioJitterBuffer` to `12–35ms` with active head-trim catch-up, switched Windows WASAPI loopback to 20ms `EVENTCALLBACK` + `RestrictedLowDelay` Opus, added bounded drop-oldest `BoundedAudioRxQueue` + faster zero-loss RTT-spike `30 -> 60fps` GCC recovery, and wired automatic gamepad `ultraLowLatencyMode` (`0ms` playout bypass + `BoundedVideoFrameQueue(maxFrames=2)`).
- **macOS Post-Unlock `SCStream 1003` Recovery & Local-HID Curtain Release (#122, #123)**: Held `IOPMAssertionDeclareUserActivity` for `2.0s` in `wakeDisplayNatively()`, unified `SCStream` start/runtime self-heal across `.transitioning` with automatic `0.75s` `CGVirtualDisplay` fallback on `CoreGraphicsErrorDomain 1003` / `-3815`, automatically released paused `screensharingd` keep-alive on local physical Mac HID or re-lock so physical displays never stay trapped black, excluded `universalAccessAuthWarn` from `.securePrompt` and `SCStreamError.userStopped (-3817)` from auto-restart, and refreshed `HostDisplaysUpdate` on display/system wake.

---

## [0.8.5] - 2026-12-25

> **Vela v0.8.5 正式版（build 51）：Vela Retina Engine 全面落地（局域网 Happy Eyeballs 150ms 宽限与 Bonjour 实时合并、实测 RTT 路径分级、MacBook 16:10 虚拟屏 200% Retina DPI 离散档位、WAN 首帧直入 Paced VelaRtc 消除 45Mbps 炸包与 GCC 静止 2Mbps 码率死锁、Windows 桌面端 SDR 250ms 4:4:4/高画质 JPEG 零停顿静止锐化与 macOS 单事务防闪清图）· Windows 20× 极速快照（GDI Halftone + WIC JPEG Q82）与 LocalSystem 零 UAC 静默自更新通道修复（RC 自动跟测 + `--trigger-update`）· 完整包含 v0.8.5-rc.1 锁屏/Win+L/UAC/物理屏拉取窗口修复**

### 核心更新（简体中文）

- **Vela Retina Engine：清晰度、DPI 自适应与跨网链路统一重构（#118）**
  - **实测 RTT 路径仲裁与 LAN 优先**：`core/vela-transport` 新增 150ms `LAN_WINNER_GRACE`（LAN 全败 `<1ms` 早醒）与 `<10ms` 实测 RTT 直连局域网分级（坚守 RFC 9000 `1200B` MTU 下限）；macOS `connectToSavedHost` 按 64 位十六进制指纹安全合并实时 Bonjour 局域网 IP 并由实测 `Pong` RTT 滞回驱动 `isLikelyWanRoute`。
  - **16:10 Retina 虚拟屏与 200% DPI 1:1 收敛**：修复 macOS 未设置 `preferredDisplayTarget` 时覆盖 Windows 默认 `"virtual"` 虚拟屏的问题；为 MacBook 16:10 屏幕新增离散 HiDPI 虚拟屏档位（`2560×1600@2x`、`2880×1800@2x`、`3200×2000@2x`、`3840×2400@2x`）并按档位量化窗口缩放，消除 `DISP_CHANGE_BADMODE` 黑屏闪烁。
  - **双态编码与 250ms 零停顿静止锐化**：WAN（`rtt >= 15ms`）首帧直接进入 Paced `VelaRtc` 彻底消除 45Mbps 冷启动炸包；修复 GCC 静止桌面 `idle_cap` 将码率永久锁死在 `2000–2526 kbps / 30fps` 的死锁；重开仅面向桌面端 SDR 的 250ms 静止锐化（LAN 1:1 3840px 无损 PNG、WAN `q=0.92` WIC JPEG，D3D11 `CopyResource + Flush` 与 `D3D11_MAP_FLAG_DO_NOT_WAIT` 两步零停顿回读），macOS 端将首帧视频与清图合并至同一 `CATransaction` 消除闪烁。
- **Windows 极速快照与零 UAC 静默自更新修复（#117, #119）**
  - **20× 快照提速**：Windows 按需快照改用 GDI `StretchBlt(HALFTONE)` GPU/内核预缩放 + WIC JPEG Q82 编码，`vela` CLI 默认 JPEG 并支持本地 `zune-jpeg` `--grid` 叠加。
  - **Windows 服务静默自更新通道根治**：`VelaHostService`（`LocalSystem`）在无 `%ProgramData%\Vela\config.json` 显式锁定时自动为 RC 预发布二进制匹配 `prerelease` 签名源，并新增 `vela-win.exe --trigger-update` 安全唤醒 `Global\VelaServiceTriggerUpdate` 立即静默升级。
- **完整集成 `v0.8.5-rc.1` 全部锁屏/解锁/UAC/物理屏修复（#84–#115）**
  - 包含 Windows 锁屏 10 秒重连根治、Win11 `Win+L` `LockApp.exe` 揭幕与亚秒级解锁、Windows UAC 安全桌面直控、以及全端物理屏拉取/归还窗口体验统一。

### Highlights (English)

- **Vela Retina Engine (#118)**: Added 150ms `LAN_WINNER_GRACE` + measured-RTT `<10ms` direct LAN classification (preserving the RFC 9000 `1200B` MTU floor), fingerprint-pinned Bonjour LAN merge on macOS Saved Host reconnects, `preferredDisplayTarget == nil` honoring Windows's default `"virtual"` display, `16:10` MacBook Retina discrete VDD rungs (`2560x1600@2x`..`3840x2400@2x`) with quantized resize, frame-#1 paced `VelaRtc` startup on WAN (`rtt >= 15ms`), GCC idle recovery fix escaping the `2000kbps/30fps` deadlock, and desktop-only SDR 250ms still sharpening (3840px 1:1 LAN PNG / WAN `q=0.92` WIC JPEG, 2-phase non-blocking `CopyResource + Flush` / `D3D11_MAP_FLAG_DO_NOT_WAIT` readback, and atomic macOS `CATransaction` clear).
- **20x Faster Windows Snapshots & Silent Service Auto-Update Fix (#117, #119)**: Downscaled on-demand Windows snapshots with GDI `StretchBlt(HALFTONE)` + WIC JPEG Q82, defaulted `VelaHostService` RC binaries to the signed `prerelease` feed when no `%ProgramData%\Vela\config.json` pins `stable`, and added `vela-win.exe --trigger-update` to signal `Global\VelaServiceTriggerUpdate`.
- **Includes All `v0.8.5-rc.1` Lock-Screen, UAC & Physical Display Fixes (#84–#115)**.

---

## [0.8.5-rc.1] - 2026-12-25

> **Vela v0.8.5-rc.1 候选版（build 50）：彻底根治 Windows 锁屏 10 秒重连死循环与 6 FPS 静态 PNG 洪峰（1080p JPEG Q80 + 像素哈希去重 + WAN 背压限速 + `force_refresh`、Android 按连接隔离登录静帧与全通道探活）、Windows 11 `Win+L` `LockApp.exe` 自动唤醒与 Session-0 `SendSAS` 中继、大幅压缩解锁及解锁后首帧恢复耗时、新增 Windows UAC 安全桌面（`SecurePrompt`）实时画面与免中断直接点击控制，并全面打通 Windows / macOS / Android 物理屏「拉取窗口 / 归还窗口」体验**

### 核心更新（简体中文）

- **Windows 锁屏稳定性、Windows 11 `Win+L` 与解锁提速（#108–#112, #115）**
  - **彻底消除锁屏静态 PNG 洪峰与 10 秒重连循环**：Windows `LockGdiPump` 改为 1080p 封顶 WIC JPEG (Q80，自动回退 PNG) 并引入 FNV-1a 内容哈希去重（静止锁屏仅发 1 帧、闲置退避至 350ms、WAN 单帧 `in_flight` 背压与 `<1ms` Condvar 停止），彻底保护 QUIC Stream 0（`Ping`/`Pong` 与 `UnlockSessionRequest`）；`RequestKeyframe` 与后台恢复自动触发 `force_refresh()` 防止黑屏。
  - **Windows 11 `Win+L` `LockApp.exe` 锁屏幕布自动唤醒与 Session-0 `SendSAS` 中继**：Session-0 `VelaHostService` 通过 `LocalSystem`+`Admins` 专属事件（`Global\VelaHostSasRequest`）在 Session 0 可靠执行 `SendSAS(FALSE)`；在严格三重核验（`WTS_SESSIONSTATE_LOCK == true` + 输入桌面为 `Default` + 前台进程为 `LockApp.exe`）下发送非凭据唤醒键揭开锁屏幕布切入 `WinSta0\Winlogon`，绝不向 `Default` 注入任何凭据。
  - **解锁序列与解锁后首帧恢复提速**：`run_winlogon_unlock_sequence_with_readiness` 接入 Win32 `GetGUIThreadInfo` 凭据就绪探测并压缩固定等待（最坏 `955ms + 22ms/字` 降至 `450ms + 8ms/字`，就绪态仅 `100ms`），保留逐操作 `Winlogon` 桌面校验与即时取消；`WM_WTSSESSION_CHANGE` 直接唤醒 `LockStateMonitor`（`40ms` 爆发轮询）消除 0–350ms 盲等。
  - **Android 登录静帧隔离与探活修复**：按连接隔离 `StillFrameGuard` 并增加 `PendingLockedStillBuffer` 消除 NDK 模式下首帧登录静帧与 `DesktopStateV2` 到达顺序竞态；在 `onSlotStillFrame` / `onSlotCursorUpdate` / `onSlotAudioFrame` 统一刷新 `lastInboundTrafficAtMs`，并打通静默断路与会话交接重拨链路。
- **Windows UAC 安全桌面（`SecurePrompt`）无缝查看与直接点击控制（#114）**
  - **服务模式直控 UAC**：Windows `LocalSystem` 服务模式下进入 `DesktopState::SecurePrompt` 时绕过 `FocusArbitrator` 误拦截、以 `100ms` 响应周期与输入即时唤醒推送去重 UAC 画面（保留 `250ms` 精确安全防误触窗与 `WinlogonOnly` 围栏），点击「是(Y)」/「否(N)」或键入快捷键后秒级恢复 4K HEVC 桌面流；普通用户模式如实提示需系统服务运行。
  - **Android NDK 模式 UAC 渲染与状态保护**：扩展 `shouldAcceptStillOverlay` 与 `StillFrameGuard.onSecureDesktopStillModeEntered()` 支持 4K 桌面切入 1080p UAC 静帧，防止遗留 `ScreenLockState(locked=false)` 覆盖权威 `DesktopStateV2(SECURE_PROMPT)`，顶部展示非遮挡安全桌面提示胶囊且保持解锁栏隐藏。
- **物理屏「拉取窗口 / 归还窗口」全端一致性修复（#113）**
  - **Windows Host**：新增 `bring_window_to_front_win32`（`AttachThreadInput` + `SW_RESTORE` + `HWND_TOP` + `SetForegroundWindow`）突破 `ForegroundLockTimeout` 限制，支持单屏还原置顶与多屏跨物理屏拉取/归位原屏。
  - **macOS Host & Android 客户端**：解除 macOS `HostSessionController` `.pullWindow`/`.focusWindow` 对 `"virtual"` 的硬限制并同步目标屏列表；Android 窗口全览按物理/虚拟屏自适应文案（「当前屏幕」「当前屏」「点击拉入当前屏」「归位原屏」）并隐藏物理屏下的误导性「副屏为空」横幅。
- **跨端连接、采集与传输可靠性加固（#84–#107）**
  - 加固 Windows RDP 标记 ACL、会话交接、服务身份与原位升级，优化 ABR 冷启动与关键帧恢复、Android 生命周期/文件接收校验与 macOS 权限/更新提示。

### Highlights (English)

- **Windows Lock-Screen Stability, Win11 `Win+L` & Fast Unlock (#108–#112, #115)**: Eliminated the 6 FPS static lock-screen PNG flood and 10s reconnect loop by encoding 1080p-capped WIC JPEG (Q80, PNG fallback) with FNV-1a content-hash deduplication, idle backoff, WAN single-frame `in_flight` backpressure, and `force_refresh()` on `RequestKeyframe`/resume; added Session-0 `Global\VelaHostSasRequest` relay for `SendSAS(FALSE)` and a strict triple-verified (`WTS locked` + `Default` + `LockApp.exe`) non-credential curtain dismiss so manual `Win+L` immediately reveals `WinSta0\Winlogon`; compressed Winlogon unlock fixed waits (`955ms + 22ms/char` -> `450ms + 8ms/char`, `100ms` when caret ready) with `WM_WTSSESSION_CHANGE` Condvar wakeups while preserving all Winlogon security boundaries; and scoped Android `StillFrameGuard` per connection with `PendingLockedStillBuffer` and multi-channel `recordInboundTraffic` liveness updates.
- **Seamless Windows UAC Secure Desktop (`SecurePrompt`) Viewing & Control (#114)**: Enabled live `SecurePrompt` still rendering and direct mouse/keyboard control in `LocalSystem` service mode (`100ms` active cadence + input wakeup, `FocusArbitrator` bypass during `SecurePrompt`, exact `250ms` guard unfreeze, honest non-service fallback) and fixed Android NDK mode to render 1080p UAC stills after 4K video without legacy `ScreenLockState` clobbering `DesktopStateV2`.
- **Consistent Physical-Display Window Pull / Focus / Return (#113)**: Fixed `PullWindow`/`FocusWindow`/`ReturnWindow`/`ReturnAllWindows` on physical monitors across Windows (`AttachThreadInput` foreground raise + true physical display tracking), macOS (`activeWindowTargetBoundsAndId()` removing the `"virtual"`-only guard), and Android (display-adaptive Window Overview labels and virtual-only empty banner gating).

---

## [0.8.4] - 2026-12-21

> **Vela v0.8.4 正式版（build 45）：跨版本鼠标不跟手/回跳与四角死区彻底根治（协议能力门控向后兼容 `<=0.8.2`、单调 `input_echo_seq` 防旧回声拉回、向上取整虚拟桌面量化、PerMonitorV2 2D `SetCursorPos` 与真实 `WM_DISPLAYCHANGE` 订阅）· Windows 与 macOS 统一锁屏/登出/登录全生命周期架构（6 态无死锁 `DesktopState`、`PreLogon` 与 `UnlockSessionRequest/Response`、Windows 服务 `SendSAS` 修复与 `tscon` 合并、macOS Host 本机回环 RFB 解锁桥与锁屏 `CGVirtualDisplay` 自动回收、四端跨平台解锁栏与无闪烁 `SoftReconnect`）**

### 核心更新（简体中文）

- **跨版本鼠标回跳、边缘截断与多屏漂移彻底根治（#66）**
  - **协议能力门控与跨版本兼容**：Windows 端按 `peer_supports_display_geometry_v2` 动态切换 `PointerDelta` 逻辑/物理坐标缩放（`dpi_percent / 100.0` vs 旧客户端 `capture_rect_px / encoded_size`），Android 端对旧版 Windows `<=0.8.2` 自动保持物理像素基准，彻底消除跨版本混用时的 `1.7x` 比例错配与漂移；新增 `android/app/build.gradle.kts` `checkNativeLibFreshness` 构建守卫防止打包陈旧 JNI `.so`。
  - **单调 `input_echo_seq` 光标回声围栏**：Rust `vela-transport` 新增 `reconcile_reliable_cursor_with_datagram` 在 `0x06`/`0x16` 双通道上强制 `is_newer_u16_seq` 单调校验（`<45ms` 窗口与 `1500ms` 封顶）；Android `RemoteCursorOverlayView` 与 `InputCoalescer` 在滑动/点击全链路强制单调序列号围栏，旧回声仅缓存图标、绝不将光标拉回旧坐标。
  - **Windows 指针坐标与显示事件根治**：将 `[0..=65535]` 虚拟桌面坐标量化修正为向上取整映射（消除 `3840 -> 3839` 右下角死区），2D 非拖拽移动采用 `PerMonitorV2` 精确 `SetCursorPos`、拖拽保留 `SendInput(ABSOLUTE|VIRTUALDESK)`，点击前执行 `>1px` 坐标锚定并统一出界重入策略；为 `--session-agent` 补齐隐藏顶层 `WS_POPUP` 窗口以可靠接收真实 `WM_DISPLAYCHANGE`。
- **Windows 与 macOS 统一锁屏 / 登出 / 登录全生命周期架构（#66）**
  - **协议 v2 契约与跨平台 `vela-rfb` C FFI**：向后兼容新增 `DesktopStateKind::PreLogon (5)`、`UnlockSessionRequest (64)` 与 `UnlockSessionResponse (65)`（所有密码缓冲均以 `Zeroizing` 擦除且严禁日志落盘）；将 `vela-rfb` 提升为跨平台 FFI 能力，供 macOS Host 直接复用于本机回环解锁。
  - **Windows 6 态无死锁 Winlogon / RDP 切换**：引入 `PreLogon` 态、移除 `CredentialUIBroker.exe` 误判 UAC 与新增 `1.5s` `Transitioning` 看门狗；非交互态坚持 Primary-Only 采集并在解锁后自动恢复 VDD；修复 `GetDIBits` `HBITMAP` 解绑与鼠标合成、修复 `main.rs` 丢弃 `SendSAS (Ctrl+Alt+Del)` 请求、隔离 `WinlogonOnly` / `DefaultOnly` 输入围栏、在 `PreLogon` 下为唯一断开用户保留 `service-state.json` 读 ACE、新增 `280ms` `tscon` 抖动合并器并在退场前先释放 UDP `:47890`。
  - **macOS Host 本机回环 RFB 解锁与睡眠/合盖自愈**：新增 `MacLoopbackRfbBridge`（Host 本机连 `127.0.0.1:5900` 经既有 QUIC 通道推送 `StillFrame (0x02)` 与 `UnlockSessionRequest/Response`，且解锁后保持暂停态回环保活避免漫游误重锁）与 `MacDesktopStateMachine`（6 态 + `IsSecureEventInputEnabled()` + `SecurityAgent`/`CoreAuthUI`）；锁屏瞬间硬冻结远程输入/剪贴板并销毁 `CGVirtualDisplay`（根治 L 型黑边死区），解锁后保持 `.transitioning` 直至首帧真实 IDR，补齐 `Hello` 主动唤醒、会话级锁屏防休眠、`NSWorkspace` 休眠/唤醒监听与 `SCStream` 有界自愈。
  - **全端统一解锁栏与无闪烁 `SoftReconnect`**：Windows Viewer、macOS Viewer 与 Android 客户端全部升级至协议 v2，提供跨 Windows/macOS 统一内嵌解锁栏（支持 Windows `Ctrl+Alt+Del`、macOS 屏幕共享引导与 `SecurePrompt` 徽章），并在收到 `"session handoff"` / `"server shutdown (code 0)"` 时执行保留末帧与全屏态的快速指数退避重连（`200ms–6000ms`）。

### Highlights (English)

- **Root-Cause Cure for Cross-Version Mouse Jumping, Corner Dead-Zones & Display Drift (#66)**: Added capability-gated `PointerDelta` scaling on Windows (`peer_supports_display_geometry_v2`: `dpi_percent / 100.0` vs legacy `capture_rect_px / encoded_size`) and legacy `<=0.8.2` compatibility on Android (`checkNativeLibFreshness` Gradle guard prevents stale JNI `.so` packaging); enforced monotonic `input_echo_seq` fencing in both `vela-transport` (`0x06`/`0x16` cursor reconciliation) and Android `RemoteCursorOverlayView`/`InputCoalescer` so stale echoes never pull the cursor backward; fixed `[0..=65535]` virtual-desktop ceiling quantization (eliminating the `3840 -> 3839` corner undercut), switched 2D non-drag moves to `PerMonitorV2` `SetCursorPos` with `>1px` pre-click anchoring and unified off-display re-entry, and added a hidden top-level `WS_POPUP` window in `--session-agent` for real `WM_DISPLAYCHANGE` delivery.
- **Unified Windows & macOS Lock / Pre-Logon / Unlock Lifecycle (#66)**: Added backward-compatible v2 protocol messages (`DesktopStateKind::PreLogon`, `UnlockSessionRequest`/`Response` with `Zeroizing` buffers and redacted logging) and promoted `vela-rfb` to cross-platform C FFI; hardened Windows into a 6-state deadlock-free Winlogon/RDP lifecycle (removing `CredentialUIBroker.exe` UAC false positives, `1.5s` `Transitioning` watchdog, Primary-Only non-interactive capture with VDD auto-restore, fixed `GetDIBits` `HBITMAP` deselection + cursor compositing, restored `SendSAS` `Ctrl+Alt+Del` handling, `WinlogonOnly`/`DefaultOnly` policy fencing, `PreLogon` sole-user `service-state.json` ACE, `280ms` WTS `tscon` coalescer, and early UDP `:47890` release); added macOS host-side `MacLoopbackRfbBridge` (`127.0.0.1:5900` -> QUIC `StillFrame` + unlock over single QUIC port with post-unlock paused keepalive), `MacDesktopStateMachine`, locked input/clipboard freeze, mid-session `CGVirtualDisplay` teardown, post-unlock IDR fencing, `wakeDisplayNatively()` on `Hello`, and `NSWorkspace`/`SCStream` recovery; and unified the Windows, macOS, and Android viewers with cross-OS inline unlock bars (`Ctrl+Alt+Del`, `SecurePrompt`) and frame-preserving fast `SoftReconnect` (`200ms–6000ms`) on session handoff.

---

## [0.8.3] - 2026-12-21

> **Vela v0.8.3 正式版（build 44）：根治 Windows P0 鼠标跳动与失灵并全面优化公网游戏串流（双模式相对/桌面指针、零队头阻塞 `0x15` 累计 `PointerDelta`、Android 逻辑坐标几何协商 `DisplayGeometryV2`、纯 Rust 公网 Opus 音频省 94% 带宽、抖动免疫 GCC/Pacer/IDR 保护与 NDK `AdaptivePlayoutPacer`）· Windows 免 UAC 自治系统服务与便携版无感自升级 · macOS 空闲自动原位更新策略与设置开关**

### 核心更新（简体中文）

- **Windows P0 鼠标跳动根治与公网游戏串流优化（#63）**
  - **Windows 双模式 `PointerDelta` 与光标/焦点修复**：通过实时 `!CURSOR_SHOWING` 或 `GetClipCursor` 窗口内限位自动识别 3D/游戏相对鼠标模式（并支持客户端显式 `POINTER_DELTA_FLAG_RAW_RELATIVE = 0x01` 覆写），发射纯相对 `SendInput(MOUSEEVENTF_MOVE)` 并做 `f64` 亚像素累计，消除 Raw Input / 回中视角失控与边缘锁死；2D 桌面继续走 `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`（按 `dpi_percent / 100.0` 缩放，规避 Windows 指针精度二次加速）；解耦 `cursor.rs` 8ms `GetCursorInfo()` 轮询与 `pending_notify`，修复 `Win32InputWorker` `FocusArbitrator` 异步打标竞态与 `desktop_epoch` 输入桌面缓存，并抑制相对/隐藏状态下的幽灵光标回显。
  - **Android 逻辑几何协商与外接鼠标零丢增量**：协商 `DisplayGeometryV2`（兼容回退 `HostDisplaysUpdate`）让 `RemotePointerDeltaSpace` 在独立于 ABR 编码尺寸的逻辑显示坐标下运行，根治 1.16×–1.63× 过冲与回跳；`handleCapturedPointerEvent` 完整累加 `getHistoricalX/Y` 历史事件；新增渐进式手动「相对鼠标 (FPS)」开关并移除连续指针移动的 Stream-0 乱序 JSON 回退。
  - **零队头阻塞 `0x15` 累计 `PointerDelta` 数据报**：保持 24 字节线协议兼容，以 `flags` bit 1（`POINTER_DELTA_FLAG_CUMULATIVE`）在 `f2, f3` 携带单调累计 `(cum_dx, cum_dy)`，在不可靠 QUIC Datagram `0x15` 上实现丢包无损恢复且零 HOL 阻塞。
  - **公网游戏低延迟与抗卡顿（Opus / GCC / Pacer / 捕获背压 / NDK）**：Windows 引入零 C 依赖纯 Rust `rusty-opus 1.2.1`（BSD-3-Clause），公网启用 48 kHz 立体声 `96 kbps` Opus（DTX 静音 `<=3 B`），较 PCM16 节省约 **94%**（~1.5 Mbps）音频带宽并向码控实时上报真实音频码率（LAN/USB 保持无损 PCM16）；抬升 0% 丢包下蜂窝队列退避阈值与 `30 <-> 60fps` 迟滞、下调 `PACER_MIN_BITRATE_KBPS` 至 `800 kbps`、对 NACK 配额限流（`<=35%`）并保护 draining IDR 与同 IP 端口漫游；Windows 采集接入 `rtc_pacer_queue_delay_ms() > 38ms` 入口跳帧、`v_tx` 通道缩至 `3`、公网 MFT GOP 设为 `30s` 并修复竖屏 `EncodeResolutionLadder` 基底重置；Android 主 NDK `AMediaCodec` 路径接入零 GC `AdaptivePlayoutPacer`。
- **Windows 免 UAC 自治系统服务与便携版无感自升级（#62）**
  - **签名便携清单与权限隔离自升级流水线**：在 `vela-update-windows.json` 中向后兼容新增 `portable_url`、`portable_sha256`、`portable_size` 与 `exe_sha256`（由独立 Ed25519 `.sig` 签名覆盖）；Session 0 `LocalSystem` 服务通过 ACL 加固的 1-bit 唤醒事件 `Global\VelaServiceTriggerUpdate` 触发，在 SYSTEM 专属 `%ProgramData%\Vela\update-staging\` 内以纯 Rust 安全 ZIP 解压（CRC-32、SHA-256、Authenticode、防炸弹与路径穿越），支持空闲门控自动升级（`active_clients == 0 && idle_secs >= 60`）与用户主动免 UAC 立即应用；采用 NTFS 运行中 exe 原子重命名替换、`--complete-service-update` 15s 健康探针与失败自动 `.old` 回滚；交互托盘与便携单机版同步支持免 UAC 自同步并更新 `HKCU` `DisplayVersion`。
  - **UI 与安装器联动**：新增 `auto_update` 开关、实时 `update_status` 阶段展示、免 UAC 升级按钮文案以及 `vela.iss` 中的 `IsAdmin()` 守卫。
- **macOS 空闲自动原位更新策略与设置开关（#64）**
  - **纯函数空闲门控状态机**：新增 `VelaUpdater.decideAutoUpdateAction` 与 `VelaAutoUpdateDecision`，仅在 `autoInstallEnabled && installableInPlace && isParentDirectoryWritable && !hasActiveSession && userIdleSeconds >= 60` 时静默原位更新；对 ad-hoc 构建或不可写父目录 fail-closed（零密码/提权弹窗），绝不打断活跃远程桌面或 Agent 会话，并内置失败版本防重试死循环守卫。
  - **周期检查与 UI 接线**：`VelaUpdateStore.scheduleBackgroundCheck` 升级为可取消周期检查循环（启动延迟 25s、6h 轮询并遵守 24h 节流、待装状态 30s 复评），复用 Ed25519 + SHA-256 + 本地签名 TCC 保留重签 + `renamex_np` 原子替换与自动回滚；在 `VelaSettingsWindow` 新增「空闲时自动更新」开关（默认开启）。

### Highlights (English)

- **Windows P0 Mouse Jumping Fix & WAN Game Streaming Optimization (#63)**: Added dual-mode `PointerDelta` on Windows (auto-detecting 3D/game relative mode via `!CURSOR_SHOWING` or window-confined `GetClipCursor` plus explicit `POINTER_DELTA_FLAG_RAW_RELATIVE = 0x01`, pure relative `SendInput` with `f64` remainder, DPI-scaled desktop `ABSOLUTE | VIRTUALDESK`, decoupled 8ms `cursor.rs` poll, post-`SendInput` `FocusArbitrator` stamping, and `desktop_epoch`-cached input desktop attachment); negotiated `DisplayGeometryV2` on Android with full `getHistoricalX/Y` delta summing, manual FPS relative mouse toggle, and removal of out-of-order Stream-0 pointer fallback; extended the 24-byte `0x15` `FastInputPacket` wire format with cumulative `POINTER_DELTA_FLAG_CUMULATIVE` deltas for lossless zero-HOL recovery; added pure-Rust `rusty-opus 1.2.1` (`96 kbps` WAN Opus, ~94% bandwidth savings vs PCM16 while keeping LAN/USB lossless PCM16) with live bitrate accounting; hardened cellular GCC/pacer/NACK/IDR/CGNAT governance (`PACER_MIN_BITRATE_KBPS` `2000 -> 800`, `<=35%` NACK share, port-only rebind immunity); added `38ms` Windows capture ingress backpressure, `v_tx` depth `3`, `30s` WAN MFT GOP, and portrait resolution-ladder reset; and ported zero-GC `AdaptivePlayoutPacer` into the primary Android NDK `AMediaCodec` loop.
- **Windows Zero-UAC Autonomous Service & Portable Silent Self-Upgrade (#62)**: Added backwards-compatible Ed25519-signed `portable_url`/`portable_sha256`/`portable_size`/`exe_sha256` manifest fields; implemented ACL-hardened `Global\VelaServiceTriggerUpdate` Session 0 `LocalSystem` staging with pure-Rust safe ZIP extraction (CRC-32, SHA-256, Authenticode, traversal/zip-bomb checks), idle-gated auto-apply (`active_clients == 0 && idle_secs >= 60`) and immediate no-UAC apply, atomic NTFS exe rename swap with 15s health probe and automatic `.old` rollback, zero-UAC user-companion/standalone self-sync with `HKCU` `DisplayVersion` updates, UI `auto_update` toggle and `update_status` phases, and `IsAdmin()` guard in `vela.iss`.
- **macOS Autonomous Idle Auto-Upgrade Policy & Toggle (#64)**: Added pure `VelaUpdater.decideAutoUpdateAction` / `VelaAutoUpdateDecision` triggering silent in-place updates only when enabled, installable in-place with writable parent dir, no active session, and `userIdleSeconds >= 60` (fail-closed on ad-hoc/read-only installs with zero prompts and anti-loop guard); upgraded `VelaUpdateStore.scheduleBackgroundCheck` to a cancellable periodic loop reusing Ed25519 + SHA-256 + TCC-preserving re-sign + `renamex_np` atomic swap with rollback; and added the default-ON **空闲时自动更新** toggle in `VelaSettingsWindow`.

---

## [0.8.2] - 2026-12-20

> **Vela v0.8.2 正式版（build 43）：根治蜂窝公网下虚拟/实体手柄摇杆与扳机松手卡死问题（自动升级 `0x05` 可靠回中交付、向后兼容 4-bit 槽位代际围栏、Android `VirtualGamepadOverlay` 指针生命周期兜底清理、FFI `fast_input_tx` 可靠边沿预留槽位与双端回中免限流）**

### 核心更新（简体中文）

- **手柄摇杆/扳机松手可靠回中修复（#60）**
  - **可靠 `0x05` 回中交付与 4-bit 代际围栏**：将摇杆与扳机从非零回到零的释放边沿自动提升为可靠 `0x05` 通道交付，并在每槽位引入向后兼容的 4-bit 代际围栏，防止蜂窝网络下延迟到达的不可靠 `0x15` 数据报覆盖已松手回中的状态。
  - **Android Compose 指针与重置清理加固**：在 `VirtualGamepadOverlay` 中补齐 `try/finally`、指针消失/已被消费时的清理逻辑以及 `resetToken` 键绑定，避免多指并发或切模式时残留按住状态。
  - **FFI `fast_input_tx` 预留槽位与双端回中免限流**：在 FFI `fast_input_tx` 发送泵中为可靠边沿预留 32 个专属槽位，避免高频轴数据挤占释放帧；在 Android `HardwareGamepadBridge` 与 macOS `MacGamepadSlotRouter` 中对回中释放帧绕过节流限制，确保松手瞬间即刻归零。

### Highlights (English)

- **Reliable Gamepad Stick/Trigger Neutral Release (#60)**: Auto-promoted stick/trigger non-zero-to-zero release transitions to reliable `0x05` delivery with backward-compatible 4-bit per-slot generation fencing so delayed unreliable `0x15` datagrams can never overwrite a released stick; added `try/finally` + disappearing/consumed pointer cleanup and `resetToken` keys in Android Compose `VirtualGamepadOverlay`; reserved 32 slots for reliable edges in the FFI `fast_input_tx` pump; and bypassed neutral-release throttling in Android `HardwareGamepadBridge` and macOS `MacGamepadSlotRouter`.

---

## [0.8.1] - 2026-12-20

> **Vela v0.8.1 正式版（build 42）：公网游戏流畅度与 Windows 捕获防卡顿修复（根治蜂窝乱序 ACK 欠计、2 Mbps / 30 fps 锁定、0% 丢包假 NACK 风暴与 MFT 多秒重启黑屏）· Android 虚拟手柄 UX 全面重塑（默认双摇杆、1:1 浮动锚点、死区与灵敏度曲线接线、10%–100% 实时透明度预览与 21dp 自动折叠顶栏）**

### 核心更新（简体中文）

- **公网游戏流畅度与 Windows 捕获防卡顿（#58）**
  - **传输层 GCC / NACK 死螺旋修复**：修复蜂窝网络乱序 ACK 欠计与干净公网下 `VelaRtc` 锁定 2 Mbps / 30 fps 的问题；消除 0% 丢包场景下的误触发 NACK 重传风暴；新增冷启动 `cwnd` 宽限期，防止进入游戏瞬间拥塞窗口骤降。
  - **Windows MFT 编码器防黑屏与低延迟优化**：引入 15 秒 MFT 重启冷却窗口，消除进入游戏时的多秒级黑屏卡顿；启用 NVENC `CODECAPI_AVLowLatencyMode` 回退与 8% 码率死区减少无谓重配置；对 30Hz 物理显示输出新增提醒，建议切换至 120Hz VDD 以获得更佳帧率体验。
- **Android 虚拟手柄 UX 全面重塑（#57）**
  - **默认双摇杆与 1:1 浮动锚点**：默认右摇杆交互模式由 `SWIPE_LOOK` 切换为对称的 `TWIN_STICK`（持续推杆旋转视角，并在设置面板与编辑条中保留一键切回 `SWIPE_LOOK`）；修正视觉与物理浮动锚点偏移不一致（`0.35f -> 1.0f`），右摇杆尺寸与左摇杆对齐为 `132dp` 并优化横屏默认避让布局。
  - **死区、灵敏度与精度响应曲线接线**：将用户设置的 `gamepadStickDeadzone` 实时接入 `VirtualGamepadStateEngine`；新增右摇杆平滑精度响应曲线（默认指数 `1.35f`）与 `0.50x–2.00x` 灵敏度调节。
  - **10%–100% 实时透明度预览与设置可发现性**：移除编辑模式 `0.82f` 透明度下限钳制，支持 `10%–100%`（默认 `50%`）实时拖动预览（编辑选框/标签维持高对比度）；在 `GamepadSettingsSheet` 新增独立「虚拟手柄外观与操控」分区（右摇杆模式、透明度、缩放、灵敏度、十字键开关）。
  - **极简可折叠顶栏与视口释放**：将常驻 `44dp` 顶条替换为 `21dp` 自动暗化（闲置 `2.5s` 降至 `0.25f`）折叠手柄，点击展开快捷透明度步进/编辑/设置/关闭（`4s` 自动收起，编辑模式常开）；虚拟手柄开启时自动将顶部状态胶囊下移至 `44dp` 避让；肩键簇高度由 `76dp` 精简至 `60dp`。

### Highlights (English)

- **WAN Gaming Smoothness & Windows Capture (#58)**: Fixed out-of-order cellular ACK undercounting and `VelaRtc` 2 Mbps / 30 fps lock-in on clean WAN, eliminated false NACK retransmit storms at 0% loss, added cold-start `cwnd` grace and a 15s MFT restart cooldown to eliminate multi-second blackouts on game entry, enabled NVENC `CODECAPI_AVLowLatencyMode` fallback with an 8% bitrate deadband, and added a 30Hz physical display warning recommending a 120Hz VDD.
- **Android Virtual Gamepad Overhaul (#57)**: Switched default right stick mode to symmetric `TWIN_STICK` (keeping `SWIPE_LOOK` selectable in both `GamepadSettingsSheet` and `GamepadEditModeBar`), aligned visual/physics floating anchor `1:1` (`132dp` right stick with non-overlapping default landscape placement), wired `gamepadStickDeadzone` live into `VirtualGamepadStateEngine` with a precision response curve (`1.35f` default) and `0.50x–2.00x` look sensitivity, unlocked live `10%–100%` opacity preview in edit mode (default `50%`) alongside a dedicated Virtual Gamepad section in `GamepadSettingsSheet`, and replaced the `44dp` top bar with a `21dp` auto-dimming collapsible handle, `44dp` status pill clearance, and slimmed `60dp` shoulders.

---

## [0.8.0] - 2026-12-20

> **Vela v0.8.0 正式版（build 41）：`vela-rtc` 弱网自适应媒体引擎与跨洋公网验证 · Windows 5 态虚拟屏引导、真实健康托盘、安全桌面/混合 DPI/`DisplayLease` 自愈、鼠标回声锚点与 4–6 Mbps 弱网保守起步 · macOS Orca/Electron 输入/语音与自动弹键盘修复 · 四端 AGPL-3.0-or-later / MIT 包内合规、Direct QUIC P-256/Ed25519 如实披露与 120s 配对码 TTL 加固 · 同机横评套件**

### 核心更新（简体中文）

- **`vela-rtc` 弱网自适应媒体引擎、漫游重置与跨端基准（#40, #42, #50, #53）**
  - **传输与码控底座（#40, #42）**：落地 `DelayBoundedBbr`（Direct QUIC `quinn`）与 `P2pDelayBoundedCubic`（`iroh` P2P）、`UnifiedRateController`、O(1) min-RTT 桶队列、闭环 GCC、0-RTT 自适应 Reed-Solomon FEC（含参考 P 帧低开销底线）、`2.0 ms / 2–6` 数据报微突发平滑 Pacer 与按 `gop_id` 围栏的 wire-delivery GOP 保护，严格锁定 RFC 9000 `1200 B` UDP 载荷地板并保持局域网/USB-C 零开销 `StreamPerFrame`。Android 端同步内置零分配 `AdaptivePlayoutPacer` 平滑播放调度。
  - **弱网首帧保守起步与漫游 BWE 重置（#50）**：新增纯函数 `initial_video_policy`（已确认 USB `45 Mbps`、已确认本地 LAN `35 Mbps`、WAN 直连默认 `6 Mbps` / 优质 `<=60ms` 最高 `8 Mbps`、Relay/高 RTT/未知 `4 Mbps`，在 `4–8 Mbps` 区间预留 `96 kbps` 音频与 FEC 预算）；新增 `PathIdentity` 与单调 `path_epoch`，切路径不强制重绑 UDP socket 即可完整重置 BWE/RTT/cwnd/GCC/NACK 并建立新 GOP IDR（屏蔽旧 epoch 反馈）；新增仅作用编码器的 `EncodeResolutionLadder`（`2s` 降档 / `8s` 恢复迟滞，不改物理屏或 VDD 模式）。
  - **实时弱网遥测与同机横评工具链（#50, #53）**：`SessionStatusSnapshot` 与 `ServiceRuntimeState` 通过 `send_modify` 发布真实弱网遥测字段（无数据时显示 `—`，修复 `rtt_ms || 1` 假显示）；新增零闭源依赖 `benchmarks/vela-bench/` 同网同机横评套件（诚实口径 schema、SHA256 存证、双主题 SVG 渲染器与 Windows 零垃圾清场脚本）。
  - **已验证基准数据**：Chaos Proxy 下 `lan_60` `59.95 fps`、`lan_120` `119.77 fps`、`wan_150ms_1pct` `57.18 fps`、`eu240_2pct` `56.27 fps`、`eu240_3pct` `54.45 fps`（均 0 未恢复帧）；真实中美电信 IPv6（~298–310ms RTT、3.5 Mbps 720p60）**47.81 fps**（较旧版 `6.33 fps` 提升 **7.6×**，p50 延迟 `157.8 ms`）；GitHub Actions `soak.yml` Run `50453302776` 通过 60s 5.11% 丢包 + 40–80ms 抖动压测。
- **Windows 虚拟屏引导、健康托盘、安全桌面与鼠标跟手度全面升级（#45, #47, #48, #49, #50）**
  - **5 态虚拟屏健康探针与 MTT 一键引导（#45）**：新增结构化 `VddHealthSnapshot` 5 态探针与 MTT 虚拟副屏一键引导，修正安装器驱动引用错配。
  - **服务 + USB 真实健康托盘（#47）**：移除硬编码服务就绪状态，基于实时心跳与 `UsbBridgePeerTracker` 同源校验并在托盘与设置 UI 统一展示。
  - **安全桌面/UAC、混合 DPI 1px 映射与 `DisplayLease` 自愈（#48）**：引入 `DesktopCoordinator`（安全桌面/UAC 确定性控制与捕获隔离）、`DisplayGeometrySnapshot`（混合 DPI 精确 1px 坐标映射）及 `DisplayLease` 断连/崩溃 VDD 自愈。
  - **鼠标回声锚点与有界无损输入队列（#49, #50）**：实现因果光标回声、`40ms` 宽限、`0x06` 停手落定锚点与 `f64` 浮点亚像素增量缓存，消除滑动末尾回跳；`Win32InputWorker` 升级为有界可观测队列（上限 `512`），相对移动与滚轮 `f64` 等价累加零丢失、按键/点击边沿严格保序不跨边沿合并。
- **macOS 与 Android 交互、输入与开源控机底座（#40, #46, #54）**
  - **Orca / Electron 输入、语音与自动弹键盘修复（#46, #54）**：将 Orca/Electron `TextCommit` 路由至安全瞬态剪贴板以防丢字，加固 Android 语音胶囊状态保护（#46）；修复 macOS Orca/Electron 自动弹出软键盘焦点检测，补齐 `AXEditableAncestor` 向上回溯、应用级回退与有界重试（#54）。
  - **触控板/后台恢复/旋屏与 `vela` CLI/MCP（#40）**：修复弹键盘鼠标跳动、非输入框误弹 IME、后台回前台黑屏恢复及旋屏平滑过渡；内置 `vela` CLI 与 stdio `vela mcp`（`ControlMessage` `47..=53`、1-RTT 混合观测、80ms 熔断稀疏 AX/UIA 树、密码框硬件零读取、只读青色 `GuideOverlay`、默认 `dry-run` + 一次性 `--confirm` 与全局双击 `Esc` 急停）。
- **AGPL-3.0-or-later / MIT 四端包内合规、TLS 如实披露与配对安全加固（#40, #43, #44, #52）**
  - **分层开源协议与四端包内合规交付（#40, #52）**：自 `v0.8` 起核心引擎与应用采用 **GNU AGPL-3.0-or-later**（另提供商业双许可），`core/vela-protocol`、`SKILL.md` 与文档保持 **MIT**，历史 `v0.1–v0.7.x` 永久保持 MIT 不追溯；四端发布包与 Release 资产内置 `LICENSE`、`LICENSE-MIT`、`THIRD_PARTY.md`、`SOURCE.md` 及精确对应源码归档 `Vela-<TAG>-src.tar.gz`，并由 `check-version-sync.py` 与 `verify-artifact-metadata.py` 强制门禁校验。
  - **Direct QUIC 加密身份如实披露与 120s 配对码 TTL（#52）**：统一文档与代码披露口径——Direct QUIC TLS 1.3 默认采用 ECDSA P-256 自签宿主证书 + SHA-256 TOFU/Pinning 及 Ed25519 客户端身份认证，`iroh` P2P 采用 Ed25519 `EndpointId` 认证（并在启用宿主鉴权时执行 Stream 0 会话准入）；配对令牌收紧为 **120 秒 TTL** 加固防重放与过期窗口。
  - **官网与 8 国语言文档升级（#43, #44）**：统一面向用户的大白话产品定位、8 语言 README 与双语官网，全站及文档平滑切换至 `v0.8.0`。
- **说明**：`benchmarks/vela-bench/` 已就绪，同网同机竞品一镜到底录屏横评将在后续发布实测记录；本版 GA 所有已发布数字均严格标注来源与实测条件。

### Highlights (English)

- **`vela-rtc` Adaptive Media Engine, Roam Reset & Benchmarks (#40, #42, #50, #53)**: Added `DelayBoundedBbr` (Direct QUIC `quinn`), `P2pDelayBoundedCubic` (`iroh` P2P), `UnifiedRateController`, O(1) min-RTT bucket queue, closed-loop GCC, 0-RTT Reed-Solomon FEC (with reference P-frame floor), `2.0 ms / 2–6` datagram micro-burst pacer, wire-delivery GOP fencing, RFC 9000 `1200 B` UDP payload pinning alongside zero-tax LAN/USB `StreamPerFrame`, and Android `AdaptivePlayoutPacer`. Added pure `initial_video_policy` (`45 Mbps` confirmed USB, `35 Mbps` confirmed LAN, `6 Mbps` default WAN / `8 Mbps` good `<=60ms`, `4 Mbps` Relay/high-RTT/unknown with `96 kbps` audio+FEC headroom), `PathIdentity` + `path_epoch` full BWE reset without forced socket rebind, encoder-only `EncodeResolutionLadder` (`2s`/`8s` hysteresis), live weak-network telemetry (`send_modify`, honest `—` placeholders), and the `benchmarks/vela-bench/` shootout harness with dual-theme SVG rendering and zero-garbage Windows cleanup.
- **Verified Metrics**: Chaos Proxy: `lan_60` `59.95 fps`, `lan_120` `119.77 fps`, `wan_150ms_1pct` `57.18 fps`, `eu240_2pct` `56.27 fps`, `eu240_3pct` `54.45 fps` (`0` unrecovered frames); real China↔LA Telecom IPv6 (~298–310ms RTT, 3.5 Mbps 720p60): **47.81 fps** (**7.6×** vs legacy `6.33 fps`, `157.8 ms` p50 latency); GitHub Actions `soak.yml` Run `50453302776`: 60s 5.11% loss + 40–80ms jitter PASS.
- **Windows Virtual Display, Live Health Tray, Secure Desktop & Input Feel (#45, #47, #48, #49, #50)**: Shipped 5-state `VddHealthSnapshot` probe + MTT guided setup (#45); unified live service & USB health in tray and UI (#47); `DesktopCoordinator` (secure desktop/UAC), `DisplayGeometrySnapshot` (mixed-DPI 1px mapping), and `DisplayLease` VDD self-healing (#48); causal cursor echo, `40ms` grace, `0x06` settle anchor, and `f64` subpixel delta caching (#49); plus bounded lossless `Win32InputWorker` queue (`512` cap) with strict edge barriers (#50).
- **macOS & Android Input, Ergonomics & Open-Source Remote Computer Use (#40, #46, #54)**: Routed Orca/Electron `TextCommit` via safe transient clipboard and hardened Android voice capsule guards (#46); fixed macOS Orca/Electron auto-keyboard focus detection with `AXEditableAncestor`, app fallback, and bounded retries (#54); shipped keyboard/cursor/background-resume/rotation polish and bundled `vela` CLI + stdio `vela mcp` (`ControlMessage` `47..=53`, `80ms` AX/UIA circuit breaker, zero password reads, `GuideOverlay`, default `dry-run` + `--confirm`, and global Double-`Esc` stop) (#40).
- **Tiered AGPL-3.0-or-later / MIT Compliance, TLS Disclosure & 120s Pairing TTL (#40, #43, #44, #52)**: Enforced `AGPL-3.0-or-later` core/apps + `MIT` protocol/docs (`v0.1–v0.7.x` permanently MIT), bundled `LICENSE`/`LICENSE-MIT`/`THIRD_PARTY.md`/`SOURCE.md` across all 4 platforms plus `Vela-<TAG>-src.tar.gz` enforced by CI gates, accurately disclosed Direct QUIC TLS 1.3 (ECDSA P-256 self-signed host cert with SHA-256 TOFU/pinning + Ed25519 client identity, `iroh` Ed25519 `EndpointId`), tightened pairing token TTL to **120 seconds**, and refreshed the website & 8-language READMEs for `v0.8.0`.

---

## [0.8.0-rc.2] - 2026-12-20

> **Windows 弱网首帧与交互优先改造（4/6 Mbps 保守起步、漫游真正重置 BWE、有界零丢失输入队列与实时弱网遥测）· Windows 鼠标回声/40ms 宽限/停手锚点与亚像素累加 · 安全桌面/混合 DPI/`DisplayLease` 自愈 · 统一服务/USB/VDD 健康状态与 MTT 一键引导 · macOS 通用 Electron/Orca 文本与语音输入防丢字修复（预发布候选版，build 40）**

### 核心更新（简体中文）

- **Windows 弱网首帧稳定性、漫游重置与实时弱网遥测（#50）**
  - **保守起步与预算预留**：新增纯函数 `initial_video_policy(path, observed_rtt, capabilities)`，基于实时传输来源与 RTT 分类起步码率（已确认 USB `45 Mbps`、已确认本地 LAN `35 Mbps`、WAN 直连默认 `6 Mbps` / 优质 WAN `<=60ms` 最高 `8 Mbps`、Relay/高 RTT/未知 `4 Mbps`），并在 `4–8 Mbps` 区间保留 `96 kbps` 音频与 FEC 预算。
  - **漫游真正重置 BWE 与纪元围栏**：新增结构化 `PathIdentity` 与递增 `path_epoch`，无需强制重绑 UDP socket 即可完整清空 Stream RTT 窗口/EWMA/cwnd/ceiling 记忆、`rtc_media_action`、GCC 状态与 NACK ring，屏蔽旧 epoch 反馈并在切路径后建立新 GOP IDR；单次 RTT 抖动不误判为漫游。
  - **有界零丢失输入队列与编码分辨率迟滞**：`Win32InputWorker` 升级为有界可观测队列（上限 `512`），绝对移动保留最新、相对 `PointerDelta` 与 `Scroll(Changed)` 在 `f64` 下等价累加零丢失，按键/鼠标/触控笔/手柄边沿与 `ReleaseAllKeys` 严格保序不跨边沿合并；持续拥塞 `>=2s` 且码率已降时编码长边按当前→`1920`→`1600`→`1280` 逐档下降、连续健康 `>=8s` 逐档恢复（不修改物理屏或 VDD 模式）。
  - **实时遥测贯通**：`SessionStatusSnapshot` 与 `ServiceRuntimeState` 新增 `#[serde(default)]` 字段（`path_kind` / `transport_mode` / `loss_permille` / `actual_send_kbps` / `adaptation_reason` / `encode_width` / `encode_height`），250ms 采样、约 1s 聚合通过 `send_modify` 发布，UI 无数据时展示 `—`（修复 `rtt_ms || 1` 伪造显示）。
- **Windows 鼠标跟手度、安全桌面、混合 DPI 与健康状态全面加固（#45, #47, #48, #49）**
  - **鼠标回声与亚像素累加（#49）**：对齐 macOS 实现因果光标回声、`40ms` 宽限、`0x06` 停手落定锚点与 `f64` 浮点亚像素增量缓存，消除滑动末尾跳动。
  - **安全桌面与混合 DPI 自愈（#48）**：引入 `DesktopCoordinator`（安全桌面/UAC 确定性控制与捕获隔离）、`DisplayGeometrySnapshot` 混合 DPI 映射及 `DisplayLease` 断连/崩溃 VDD 自愈。
  - **统一服务与 USB 健康（#47）**：移除硬编码服务就绪假象，基于实时心跳与 `UsbBridgePeerTracker` 同源校验服务/USB 状态并统一呈现在托盘与 UI。
  - **虚拟屏健康探针与安装器修正（#45）**：新增结构化 `VddHealthSnapshot` 5 态探针与 MTT 虚拟副屏一键引导，并修正安装器驱动引用错配。
- **macOS 与 Android 文本/语音输入修复（#46）**
  - 针对 Orca/Electron 等桌面应用将 `TextCommit` 路由至安全瞬态剪贴板以防丢字，并加固 Android 语音胶囊状态保护。
- **待实机验证说明**：本 RC 已通过全部自动化单元测试、混沌模拟基准与跨平台 CI 门禁；Win11 + Android `5 Mbps / 100ms / 3%` 丢包实机弱网端到端复测与正式版宣发素材将在合入后补齐。

### Highlights (English)

- **Windows Weak-Network First-Frame, Roam BWE Reset & Live Telemetry (#50)**: Added pure `initial_video_policy(path, observed_rtt, capabilities)` using live transport provenance (`45 Mbps` confirmed USB, `35 Mbps` confirmed LAN, `6 Mbps` default WAN / `8 Mbps` good WAN `<=60ms`, `4 Mbps` Relay/high-RTT/unknown) with `96 kbps` audio + FEC headroom in `4–8 Mbps`; added `PathIdentity` + monotonic `path_epoch` full BWE reset without forced socket rebind (stale-epoch feedback ignored, new GOP IDR on path switch); upgraded `Win32InputWorker` to a bounded observable queue (`512` cap) with lossless `f64` `PointerDelta`/`Scroll` coalescing and strict edge barriers; added encoder-only `EncodeResolutionLadder` (`base -> 1920 -> 1600 -> 1280`, `2s` downscale / `8s` upscale hysteresis without touching physical/VDD modes); and wired privacy-safe weak-network telemetry through `ServiceRuntimeState` / `SessionStatusSnapshot` / UI using `send_modify` and honest `—` placeholders (fixing `rtt_ms || 1`).
- **Windows Cursor Feel, Secure Desktop, Mixed-DPI & Health Reliability (#45, #47, #48, #49)**: Added causal cursor echo, `40ms` grace, `0x06` settle anchor, and `f64` subpixel delta caching (#49); added `DesktopCoordinator`, `DisplayGeometrySnapshot` mixed-DPI mapping, and `DisplayLease` VDD self-healing (#48); replaced hardcoded service-ready status with unified live service/USB health across tray and UI (#47); and added structured 5-state `VddHealthSnapshot` probing with MTT installer guidance (#45).
- **macOS & Android Input Reliability (#46)**: Routed Orca/Electron `TextCommit` via safe transient clipboard to prevent dropped characters and hardened Android voice capsule guards.
- **Pending Live Hardware Validation**: All automated unit tests, chaos profiles, and cross-platform CI gates pass; live Win11 + Android `5 Mbps / 100ms / 3%` loss field verification remains pending prior to GA.

---

## [0.8.0-rc.1] - 2026-12-19

> **`vela-rtc` 弱网自适应实时媒体引擎与跨洲公网实测验证 · 软键盘鼠标防跳动、非输入框防误弹、切后台瞬时恢复与丝滑旋屏过渡 · 开源 Remote Computer Use 底座（`vela` CLI + stdio `vela mcp` + `SKILL.md`）· v0.8 分层开源协议升级（GNU AGPL-3.0-or-later 核心 + MIT 协议/插件层 + 商业双许可）**

### 核心更新（简体中文）

- **`vela-rtc` 弱网自适应实时媒体引擎与防退化基准门禁**
  - **0-RTT 自适应 FEC + 微突发平滑 Pacer + 闭环码控 GCC / `UnifiedRateController`**：面向高延迟与丢包公网链路，引入分片级选择性 NACK/PLI 与参考 P 帧低开销 FEC 底线保护；Pacer 采用平滑线性速率倍率（消除 12 Mbps 阶跃悬崖）与 `2.0ms / 2–6` 数据报自适应突发窗口（消除 OS 定时器粒度导致的 ~18.7 Mbps 吞吐上限），健康非 PLI 关键帧保留上一 GOP 尾帧 FIFO 排空；GCC 补齐双速丢包衰减、发送纪元围栏与 `acked` 锚定冷却窗口，根治高 RTT 丢包场景下的连降螺旋；新增 IPv6 双栈与 `HostDirectEndpoints` 并发竞速，严格锁定 RFC 9000 `1200 B` UDP 载荷地板并保持局域网零开销 `StreamPerFrame`。
  - **可复现性能防退化门禁与实测数据**：新增 `rtc_quic_e2e_perf_gate` CI 端到端门禁与 `scripts/run-vela-rtc-rdbench.py`。受控 Chaos Proxy 基准下：`lan_60` `59.95 fps`、`lan_120` `119.77 fps`、`wan_150ms_1pct` `57.18 fps`、`eu240_2pct` `56.27 fps`、`eu240_3pct` `54.45 fps`（均零未恢复帧）；跨太平洋真实物理 IPv6 公网（~298–310ms RTT、ABR 匹配 3.5 Mbps 720p60）对比旧 `StreamPerFrame`，帧率提升 **7.6×**（`6.33 -> 47.81 fps`）、传输 p50 延迟降低 **203×**（`32,044 -> 157.8 ms`）。
- **交互手感、移动端流畅度与跨平台稳态全面打磨**
  - **Android 自适应播放平滑器（`AdaptivePlayoutPacer`）**：零分配、局域网零开销直通（抖动 `<4ms` 立即渲染），5G/跨洲弱网下平滑调度 `MediaCodec.releaseOutputBuffer`（有界 `<=65ms` 目标缓冲与 `<=80ms` 前瞻），显著降低卡顿抖动观感。
  - **键鼠、后台恢复与旋屏体验修复**：根治弹出软键盘时鼠标指针跳动不跟手、修复点击非输入框区域误弹输入法、加速切手机后台回前台的黑屏恢复流程、优化手机与平板旋转屏幕时的平滑缩放过渡动画与竖屏布局自愈。
  - **macOS 与 Windows 宿主稳态优化**：macOS 升级 `60s` 闭环 GOP 与滚屏停稳瞬时清晰度提升（零 `SCScreenshotManager` / `replayd` 额外开销）；Windows 修复 VDD 卸载/重连生命周期与显示模式切换稳定性。
- **开源 Remote Computer Use 底座（`vela` CLI + stdio `vela mcp` + `SKILL.md`）**
  - **1-RTT 混合观测与 `norm1000` 归一化坐标**：新增 `ControlMessage` 尾部扩展（`47..=53`，四端 Golden Vector 全量同步），支持按需截屏 `SnapshotRequest`、有界稀疏 AX/UIA 辅助功能树（80ms 熔断 / 密码框硬零读取）、`element_token` 语义动作执行与只读青色引导标注层 `GuideOverlay`。
  - **安全门禁与宿主机主权**：内置默认 `dry-run` 安全保护、高危操作一次性 `--confirm <token>` 确认令牌、macOS 菜单栏三级权限实时切换（`仅观察` / `仅虚拟副屏` / `完全控制`）与激活期全局**双击 `Esc` 急停**；Windows 阶段性对齐 Phase 1.5 COM MTA `WinAxTreeEngine` 与 `PrintWindow(PW_RENDERFULLCONTENT)` 按需截屏（注：Windows 真机实测将在 `v0.8.0` 正式版前补全）。
  - **开源边界说明**：`vela` CLI 随 `VelaHost.app/Contents/MacOS/vela` 内置打包并暴露开源观测/控制/MCP 原语；高阶自主视觉/语音闭环能力（`vela agent` / `vela talk` / `vela live` / `vela_delegate*`）归属商业版 `Vela-Pro`，在开源构建中返回 `FEATURE_UNAVAILABLE`。
- **v0.8 分层开源协议升级**
  - 自 `v0.8` 起，`Surfire/Vela` 核心引擎与应用切换为 **GNU AGPL-3.0-or-later** 并提供 **Commercial Dual-License（商业双许可）**；`v0.1–v0.7.x` 历史版本永久保持 MIT 不追溯撤销；`vela-protocol`、Agent `SKILL.md` 与文档继续保持 **MIT License**。

### Highlights (English)

- **`vela-rtc` Adaptive Real-Time Media Engine & Non-Regression Gates**: Added 0-RTT adaptive FEC (including a tiny non-disposable reference P-frame floor on lossy links), a smooth linear-ramp micro-burst Pacer (`2.0ms / 2–6` datagrams, removing both the 12 Mbps cliff and the OS timer-slack ceiling while preserving prior-GOP tail drain on healthy non-PLI keyframes), dual-speed GCC/`UnifiedRateController` closed-loop rate control with acked-anchor loss cooldowns, shard-level selective NACK/PLI, IPv6 dual-stack & `HostDirectEndpoints` racing, and RFC 9000 `1200 B` UDP payload pinning alongside zero-tax LAN `StreamPerFrame`. Added `rtc_quic_e2e_perf_gate` and `scripts/run-vela-rtc-rdbench.py`. Under controlled Chaos Proxy runs: `lan_60` `59.95 fps`, `lan_120` `119.77 fps`, `wan_150ms_1pct` `57.18 fps`, `eu240_2pct` `56.27 fps`, and `eu240_3pct` `54.45 fps` (`0` unrecovered frames). Over a real trans-Pacific IPv6 hairpin (`~298–310ms` RTT, ABR-matched `3.5 Mbps` 720p60), `VelaRtc` improved frame rate **7.6×** (`6.33 -> 47.81 fps`) and cut transport p50 latency **203×** (`32,044 -> 157.8 ms`) vs legacy `StreamPerFrame`.
- **Interaction Polish, Receiver Playout Smoothing & Host Stability**: Added zero-allocation `AdaptivePlayoutPacer` on Android (zero-tax passthrough on LAN `<4ms` jitter, smooth causal scheduling on lossy WAN); fixed cursor jitter when opening the soft keyboard, false IME popups on non-text clicks, slow background-to-foreground black-screen recovery, and jerky phone/tablet rotation transitions. Upgraded macOS capture to `60s` closed-GOP with post-scroll settle bitrate boost (zero `SCScreenshotManager` overhead), and stabilized Windows VDD detach/reconnect and display-mode switching.
- **Open-Source Remote Computer Use Foundation (`vela` CLI, `vela mcp` & `SKILL.md`)**: Extended `ControlMessage` (`47..=53`, cross-platform golden vectors synced) with on-demand `SnapshotRequest`, bounded sparse AX/UIA trees (`80ms` timeout, zero password read), click-through read-only cyan `GuideOverlay`, default `dry-run` + `--confirm <token>` Safety Gate, macOS MenuBar live 3-tier permission switcher, Double-`Esc` emergency kill switch, and Windows Phase 1.5 COM MTA `WinAxTreeEngine` + `PrintWindow`. Bundled `vela` inside `VelaHost.app/Contents/MacOS/vela`. Autonomous brain commands (`agent` / `talk` / `live` / `vela_delegate*`) remain exclusive to commercial `Vela-Pro` and return `FEATURE_UNAVAILABLE` in open-source builds.
- **Tiered Open-Core License Transition (`v0.8+`)**: Switched core engine & apps in `Surfire/Vela` to **GNU AGPL-3.0-or-later** with a **Commercial Dual-License** option (`v0.1–v0.7.x` remain permanently MIT); `vela-protocol`, `SKILL.md`, and docs remain **MIT License**.

---

## [0.7.4] - 2026-12-16

> **根治 USB 有线（ADB）60–90 秒假死断连与规则自愈 · 修复 Android 语音输入首次退格误删 2 字符 · 根治 macOS 断连归还窗口 `stateLock` 自死锁 · 全端四层 L1–L4 抗回归质量门禁与 `v0.7.4` 官网焕新（正式版）**

### 核心更新（简体中文）

- **USB 有线（ADB）稳态、规则自愈与 Windows 服务模式零密钥冲突**
  - **4 MiB 桥接缓冲 + TCP Keepalive + 4 秒写超时 + `<5ms` EOF 快速失败**：为服务端/客户端 USB 桥接内部 Socket 升级 4 MiB 收发缓冲、跨平台 Keepalive（`5s / 2s`）及 `4s` 写超时，并在握手期监听 `eof_notify()`，根治高码率 60–90 秒假死与死隧道干等 5 秒超时的问题。
  - **跨平台 `adb reverse --list` 周期自愈 + Windows 托盘用户态托管 ADB**：macOS 与 Windows `UsbAdbBridgeWatcher` 每次轮询校验真实 `reverse --list` 规则，掉线秒级重建；Windows 服务模式改由交互桌面伴生进程统一托管 `adb.exe`，彻底杜绝 `LocalSystem` 抢占 `adb server` 与 `adbkey` 冲突。
  - **Android 真实 EOF 探活与清晰排障**：`probeBridgeSocketAlive` 过滤「`adbd` 秒接但 PC 端已死」的半开假活端口，明确区分 `Connection refused` 与桥接 EOF/超时提示并防手动连点重连抖动。
- **Android Client（`VelaImeBridge`）：彻底根治语音输入上屏后首次退格误删 2 个字符**
  - 将静态 2 字符哨兵升级为**滚动零宽哨兵池（默认 16 / 下限 1 / 上限 256，自动换长重填）**，补齐标准 `InputMethodManager.updateSelection(...)` 选区回声与嵌套 `beginBatchEdit`/`endBatchEdit` 同步，彻底解决水杉输入法（Metasequoia IME）等编辑器委托退格类输入法在 500ms 后二次补删的问题，同时保留 Emoji `\u200D` 与失焦丢弃未上屏拼音。
- **macOS Host（`InputAndAXEngine`）：根治断连归还窗口 `stateLock` 自死锁与多屏归位加固**
  - **根因修复**：修复 `returnAllPulledWindowsOnAxQueue`（以及无辅助功能权限分支的 `restoreWindowOnAxQueue`）在持有非递归 `stateLock` 期间调用 `windowInfoSnapshot` 引发自身线程永久死锁的问题——此前只要会话内拉取过窗口（如 Antigravity），手机断连时 `axQueue` 与 `workQueue` 会直接卡死，导致窗口无法归还且虚拟副屏滞留不销毁；现改为先释放锁再统一执行 CoreGraphics 窗口快照查询。
  - **跨屏同步归位加固**：同步归还（`synchronous: true`）复用已解析 `AXUIElement` 句柄并在调整窗口尺寸前校验 `originFarBeforeSize`（防止跨至负坐标副屏前在中间屏被系统夹紧高度），同时补齐防死锁并发回归测试。
  - **销毁虚拟副屏前安全回收光标（防误触触发角 / 调度中心）**：修复对角拼接（`.corner`）虚拟副屏销毁时，滞留在虚拟屏内的系统光标被 macOS 强行夹回主屏右下角 `(maxX-1, maxY-1)` 误触「触发角（Hot Corners，如调度中心 / 锁屏 / 息屏）」的问题——销毁前若光标仍在虚拟副屏内，自动平滑迁回连前物理屏安全坐标或主屏正中央（已在物理屏则零干扰）。
- **核心传输加固与全端四层 L1–L4 抗回归工程体系**
  - **服务端原子撤销实时断连 + `iroh` 优雅关停**：`VelaServer` 撤销授权时立即以 `401: revoked` 切断活跃会话（消除握手 TOCTOU）；修复非 Tokio 停服线程丢弃 `iroh::Endpoint` 报错（`<=800ms` 有界优雅关闭）。
  - **L2 故障注入 + L3 真 OS 边界 + L4 90 秒耐力压测 + 产物元数据门禁**：落地真实回环网络故障注入（`chaos_and_soak.rs`、`chaos_rfb.rs`）、跨平台真子进程 Fake-`adb` 与陈旧 CDN 抢跑测试、macOS 真实 `CGEvent` / 自进程 AX 守卫、Windows 真实 GDI `DrawTextW` 多 DPI 测宽与 Node VM UI IPC 路由测试、Android API 34 Robolectric 真实 `MotionEvent` / 边缘返回 / 前台服务测试、每晚 90s USB + 60s 5% 丢包 `.github/workflows/soak.yml`、实包 `scripts/verify-artifact-metadata.py` 门禁及 `AGENTS.md` 六条抗回归铁律。
- **官网与文档全面同步完善（`site/`、`README.md`、`README.en.md`、`docs/RELEASING.md`）**
  - 将 `v0.7.0–v0.7.4` 全系核心能力（Windows Desktop Viewer 正式版内置、触控板手势 2.0、全平台手柄与虚拟手柄震动、USB-C ADB 默认优先与自愈、全输入法语音零误删）同步上墙，修正历史 `adb reverse tcp:47891 tcp:47891` 端口与清理过期 `v0.6.1-rc.2` 文案，并在 `docs/RELEASING.md` 固化正式版官网同步强门禁；Android Gradle 新增 Google Maven Central 镜像缓解 CI 限流。

### Highlights (English)

- **USB ADB Stability, Self-Healing & Zero-Conflict Windows Service Ownership**: Upgraded USB bridge sockets to 4 MiB buffers with TCP keepalive (`5s/2s`), bounded `4s` write timeouts, and `<5ms` handshake EOF fail-fast; upgraded macOS & Windows `UsbAdbBridgeWatcher` to reconcile `adb reverse --list` and moved Windows ADB watching to interactive user desktop processes; added EOF-aware Android bridge probing and manual retry debounce.
- **Android IME Voice-Input First-Backspace Fix (`VelaImeBridge`)**: Replaced the static 2-char sentinel with a rolling zero-width sentinel pool (16 default, 1–256 bounds) plus standard `InputMethodManager.updateSelection(...)` echoes and nested batch-edit deferral, fixing 500ms double-backspace deletes in editor-delegating IMEs such as Metasequoia IME while preserving Emoji ZWJ (`\u200D`) and focus-loss Pinyin discard.
- **macOS Window-Return Self-Deadlock Fix, Multi-Monitor Sync Hardening & Hot-Corner-Safe Teardown (`InputAndAXEngine`)**: Fixed a P0 non-reentrant `stateLock` self-deadlock where `returnAllPulledWindowsOnAxQueue` invoked `windowInfoSnapshot` (which re-acquired `stateLock` and ran CoreGraphics IPC) while holding `stateLock`, freezing `axQueue`/`workQueue` on disconnect and stranding pulled windows and the virtual display. Hardened synchronous cross-display return with cached `AXUIElement` handles and `originFarBeforeSize` resizing guards, and added pre-teardown cursor reclamation off vanishing virtual displays so macOS never clamps an orphaned cursor onto `(maxX-1, maxY-1)` and misfires Hot Corners (e.g., Mission Control).
- **Transport Hardening & 4-Layer L1–L4 Anti-Regression Suite**: Added atomic `VelaServer` active-session eviction (`401: revoked`), bounded `<=800ms` graceful `iroh::Endpoint` shutdown on non-Tokio threads, L2 TCP/UDP chaos & fake-`adb` / stale-CDN suites, L3 real OS-boundary tests on macOS (`CGEvent`/AX), Windows (GDI `DrawTextW`/Node VM UI IPC), and Android (API 34 Robolectric), nightly L4 90s USB + 60s 5%-loss soak CI (`.github/workflows/soak.yml`), and real-package `scripts/verify-artifact-metadata.py` gates.
- **Website, README & Release Gate Refresh**: Updated `site/index.html`, `site/app.js` (zh/en), `README.md`, and `README.en.md` for `v0.7.4` GA (clearing stale `v0.6.1-rc.2` copy, fixing `adb reverse tcp:47891 tcp:47891`, and showcasing `v0.7.x` capabilities), codified mandatory GA website sync in `docs/RELEASING.md`, and added Google's Maven Central mirror to `android/settings.gradle.kts`.

---

## [0.7.4-rc.3] - 2026-12-16

> **根治 Android 输入法语音输入后首次退格误删 2 字符问题（水杉输入法 / 编辑器委托退格类 IME）· 升级滚动哨兵与 `updateSelection` 选区回声协议 · 补充 GA 正式版官网同步规范 · 完整包含 `v0.7.4-rc.1` / `rc.2` 全部更新**

### 核心更新（简体中文）

- **Android Client（`VelaImeBridge`）：彻底根治语音输入上屏后首次退格误删 2 个字符**
  - **问题根因**：部分现代开源及第三方输入法（如水杉输入法 Metasequoia IME v0.9.0、Gboard/Fcitx5 编辑器委托路径）默认发送 `KEYCODE_DEL` 让编辑器自行退格，并等待 `InputMethodManager.updateSelection(...)` 回报及光标前文本变化校验；此前 `VelaImeProxyView` 未调用 `updateSelection` 且 `KEYCODE_DEL` 后本地 2 字符哨兵 `"\u200B\u200B"` 原封不动，导致输入法在 500ms 后误判编辑器“忽略了按键”并补发一次 `deleteSurroundingText(1, 0)`，造成语音上屏后的第 1 下退格连删 2 字。
  - **标准 Android 选区回声 + 滚动哨兵缓冲**：将固定 2 字符哨兵升级为**滚动零宽哨兵池（默认 16 字符、下限 1、上限 256，触底/触顶自动换长重填确保选区必变化）**，并补齐标准 `InputMethodManager.updateSelection(...)` 通知与嵌套 `beginBatchEdit`/`endBatchEdit` 批量同步：语音/候选 `commitText` 按上屏 UTF-16 长度推进哨兵并回报精确选区；`KEYCODE_DEL`（含 `ACTION_UP` 返回 `true`）与 `deleteSurroundingText*` 真实扣减哨兵并在 ~2ms 内回报确认，既彻底消除 500ms 二次补删，又消除输入法 100ms 退格等待，同时过滤纯 `\u200B` 误回写（完整保留 Emoji `\u200D` 与失焦丢弃未上屏拼音）。
  - **自动化回归保护**：在 `SentinelImeStateTest` 与 API 34 Robolectric `AndroidOsBoundaryRobolectricTest` 新增完整水杉 `KEYCODE_DEL` 500ms 兜底复现、连续 40 次跨重填边界退格、嵌套 `beginBatchEdit` 与失焦取消回归测试。
- **发布工程（`docs/RELEASING.md`）：补充 GA 正式版官网内容同步与完善强门禁**
  - 明确每次正式版发布前必须同步更新并完善官网（`site/index.html`、`site/app.js` 中英双语）及中英文 README 的核心亮点、场景卡片、渠道文案与边界说明，清理历史过期 RC 残留并在发版后复核线上 GitHub Pages。
- **完整包含 `v0.7.4-rc.1` 与 `v0.7.4-rc.2` 全部修复**：USB 有线（ADB）4 MiB 缓冲 / 4s 写超时 / `<5ms` EOF 快速失败 / `adb reverse --list` 自愈 / Windows 交互托盘托管 ADB、`VelaServer` 原子撤销实时踢出与 `iroh` 优雅关停，以及全端四层 L1–L4 抗回归测试与产物元数据门禁。

### Highlights (English)

- **Android Client (`VelaImeBridge`): Fix Voice-Input First Backspace Deleting 2 Characters**: Upgraded `VelaImeProxyView` / `SentinelInputConnection` from a static 2-char sentinel with no selection notifications to a rolling zero-width sentinel pool (default 16, min 1, max 256, collision-avoiding refill) emitting standard `InputMethodManager.updateSelection(...)` echoes and proper nested `beginBatchEdit`/`endBatchEdit` deferral. `commitText` advances sentinel length by the committed UTF-16 length, and `KEYCODE_DEL` / `deleteSurroundingText*` genuinely decrement the sentinel and emit immediate selection confirmation — eliminating the 500ms fallback second delete in editor-delegating IMEs such as Metasequoia IME (MSIME v0.9.0) while preserving OEM empty-state backspace, Emoji ZWJ (`\u200D`), and focus-loss Pinyin discard. Added unit + API 34 Robolectric regression suites (`SentinelImeStateTest`, `AndroidOsBoundaryRobolectricTest`).
- **Release Engineering (`docs/RELEASING.md`)**: Codified mandatory website (`site/index.html`, `site/app.js` zh/en) & README content synchronization and stale-RC copy cleanup on every GA release.
- **Includes all `v0.7.4-rc.1` & `v0.7.4-rc.2` fixes**: USB ADB stability/self-heal/EOF fail-fast, interactive-user Windows ADB ownership, atomic `VelaServer` revocation, graceful `iroh` P2P shutdown, and the 4-layer L1–L4 anti-regression CI & artifact verification suite.

---

## [0.7.4-rc.2] - 2026-12-16

> **全端四层抗回归质量体系落地（L2 故障注入 / L3 真系统边界 / L4 90 秒耐力压测 / 产物版本门禁）· `VelaServer` 原子撤销实时踢出与 `iroh` P2P 优雅关停 · 完整包含 `v0.7.4-rc.1` USB ADB 稳态与自愈修复**

### 核心更新（简体中文）

- **核心传输加固（`vela-transport`）：原子撤销实时断连 + `iroh` P2P 优雅关停**
  - **服务端撤销授权实时踢出活跃会话**：在 `VelaServer` 内部维护零热路径开销的活跃连接注册表（带握手期 TOCTOU 二次鉴权重检），调用 `revoke_authorized_peer` / `revoke_all_authorized_peers_and_rotate` 时立即以 `401: revoked` 切断匹配的活跃会话，不再依赖外部宿主各自补断。
  - **消除 Windows/macOS 退出时 `iroh` 非优雅丢弃报错**：修复宿主在非 Tokio 线程执行停服关闭（如 Windows `shutdown_host_cleanly` / macOS `vela_server_stop`）时跳过 `iroh::Endpoint::close()` 导致日志记录 `ERROR iroh::socket: Endpoint dropped without calling Endpoint::close` 的问题，现可在 `<=800ms` 有界时间内优雅收尾。
- **L2 故障注入 + L4 耐力压测 + 产物元数据强门禁（全端 CI 永久生效）**
  - **真实网络故障注入套件**：新增 `core/vela-transport/tests/chaos_and_soak.rs` 与 `core/vela-rfb/tests/chaos_rfb.rs`，覆盖 FlClash TUN 伪造 `SYN-ACK`/秒断 FIN/黑洞代理、`adbd` 瞬时 EOF/RST 快速回落、4 秒半开写阻塞熔断及 LAN↔USB 统一 Ed25519 身份漫游与原子撤销。
  - **跨平台 Fake-`adb` 子进程与陈旧 CDN 抢跑集成测试**：Windows（`.cmd`）与 macOS（`.sh` + 256 KiB 并发 stdout/stderr `PipeDrain` 防死锁）落地真实子进程假 `adb` 状态机与 `reverse --list` 掉线自愈测试；三端补齐真实本地回环 TCP/HTTP 陈旧 CDN 抢跑测试。
  - **90 秒高码率 USB + 60 秒 5% 丢包弱网 Soak 压测**：新增每晚自动与手动可触发的 `.github/workflows/soak.yml`（实测 90s 47.3 Mbps / 120fps 零断连、最大帧间隔 13.3ms；60s 5.08% 实丢包 + 抖动零死锁）。
  - **发布产物元数据校验门禁**：新增 `scripts/verify-artifact-metadata.py` 并强制接入 `ci.yml` 与 `release.yml`，直接检验打包产出的 macOS `Info.plist`、Windows `vela-win.exe` PE `VS_VERSION_INFO`（精确 `-rc.x`）及 Android APK `versionName`/`versionCode`/`libvela_ffi.so`。
- **L3 真实 OS 边界测试与实机冒烟体系**
  - **macOS 真实 `CGEvent` 与后台自进程 AX 保护**：新增 `OsBoundaryIntegrationTests.swift` 直接回读 CoreGraphics 离散滚轮（`.line` 单位 `DeltaAxis` + `PointDeltaAxis`）、连续触控板相位、零修饰键粘滞与后台队列 `selfPid` AX 拦截。
  - **Windows 真实 Win32 GDI 测宽、持久化回读与 UI IPC 契约**：新增 `#[cfg(windows)]` 96/144/192 DPI 下 36 组中英文悬浮胶囊 `DrawTextW(DT_CALCRECT)` 实测、`p2p:` 67 字符脏指纹重启自愈回读，以及 `scripts/test-windows-ui-ipc.mjs`（在 Node 沙箱直接执行真实 `windows/ui/app.js` 锁定检查更新仅发 `check_updates` 不误发 `save_config`）。
  - **Android Robolectric 真框架测试**：引入 API 34 Robolectric 测试真实 `MotionEvent` 多指手势 2.0、关闭虚拟手柄时左右边缘 `systemGestureExclusionRects` 恒空、`VelaSessionService` 前台服务与 `VelaHostStore` 冷重启自愈。
  - **两档可执行真机门禁、实机冒烟脚本与 6 条抗回归铁律**：新增零 PII `scripts/e2e-android-adb.sh` 与 `scripts/e2e-windows-remote-smoke.sh`（含 CI `--self-test`），升级 `docs/VERIFICATION_MATRIX.md`（5 分钟 Pre-RC / 15 分钟 Pre-GA 野生矩阵）并在 `AGENTS.md` 固化 6 条抗回归工程铁律。
- **完整包含 `v0.7.4-rc.1` 全部 USB ADB 修复**：4 MiB 桥接缓冲 + TCP Keepalive + 4s 有界写超时、握手期 `<5ms` EOF 快速失败、Windows/macOS `adb reverse --list` 周期自愈、Windows 服务模式交互托盘托管 `adb` 与 Android EOF 感知探活。

### Highlights (English)

- **Core Transport Hardening (`vela-transport`)**: Added zero-hot-path atomic active-session revocation inside `VelaServer` (closing matching active sessions immediately with `401: revoked` and closing the handshake TOCTOU race), and fixed ungraceful `iroh::Endpoint` drops when `VelaServer::close()` / `OwnedP2pEndpoint::drop()` runs on synchronous non-Tokio shutdown threads (Windows `shutdown_host_cleanly` & macOS `vela_server_stop`, caught live by the new Windows hardware smoke script).
- **L2 Chaos Proxy, Cross-Platform Fake-ADB/Stale-CDN Tests, L4 90s Soak & Artifact Metadata Gates**: Added real loopback TCP/UDP chaos integration suites (`chaos_and_soak.rs`, `chaos_rfb.rs`), cross-platform real-subprocess fake-`adb` self-heal tests (Windows `.cmd` & macOS `.sh` with 256 KiB concurrent `PipeDrain`), real loopback stale-CDN update races on all 3 platforms, nightly `.github/workflows/soak.yml` (90s 47.3 Mbps/120fps USB soak + 60s 5%-loss WAN soak), and `scripts/verify-artifact-metadata.py` enforcing exact `-rc.x`/GA versions & builds on real `.app`/`.exe`/`.apk` artifacts in `ci.yml` and `release.yml`.
- **L3 Real OS-Boundary Suites, Hardware Smoke Tooling & Engineering Laws**: Added macOS real `CGEvent` & background `selfPid` AX integration tests (`OsBoundaryIntegrationTests.swift`), Windows real Win32 GDI `DrawTextW(DT_CALCRECT)` CJK pill tests across 96/144/192 DPI + Node VM UI IPC contract tests (`scripts/test-windows-ui-ipc.mjs`) + persistence round-trip tests, Android API 34 Robolectric tests (`AndroidOsBoundaryRobolectricTest.kt` for real `MotionEvent`, empty edge-back `systemGestureExclusionRects`, `VelaSessionService`, and `VelaHostStore` cold-restart self-heal), zero-PII `scripts/e2e-{android-adb,windows-remote-smoke}.sh` (CI self-tested), two-tier `docs/VERIFICATION_MATRIX.md` (5-min Pre-RC / 15-min Pre-GA), and 6 Anti-Regression Laws in `AGENTS.md`.
- **Includes all `v0.7.4-rc.1` USB ADB fixes**: 4 MiB bridge buffers, TCP keepalive + 4s write timeout, `<5ms` EOF fail-fast, `adb reverse --list` auto-heal, interactive-user Windows ADB ownership, and EOF-aware Android USB bridge probing.

---

## [0.7.4-rc.1] - 2026-12-15

> **彻底根治 USB 有线（ADB）60–90 秒假死断连与断后永不重连 · Windows 服务模式零 `adb` 密钥冲突与规则自愈 · 假死隧道毫秒快速失败与智能探活**

### 核心更新（简体中文）

- **核心传输（`vela-transport`）：根治 USB ADB 有线高码率 60–90 秒假死断连与握手干等 5 秒问题**
  - **4 MiB 桥接缓冲 + TCP Keepalive + 4 秒写超时**：为服务端 `UsbBridgeServer` 与客户端 `UsbBridgeClient` 内部的本地 `UdpSocket` 与 `TcpStream` 统一配置最高 `4 MiB` 收发缓冲（自动分级降级）、跨平台 TCP Keepalive（`5s / 2s`）以及 `4s` 有界写超时，避免 Windows 默认 `64KB` 本地 UDP 缓冲在 45 Mbps / 120fps 下丢包或 `adb` 隧道半开卡死 20 秒。
  - **握手期毫秒级检测桥接 EOF**：`connect_single_usb` 与 `VelaSession::attach_usb_bridge` 提前注册并 `tokio::select!` 监听 `UsbBridgeClient::eof_notify()`——当 `adbd` 先秒接本地 TCP 但 PC 侧桥接断开/未响应发送 `FIN` 时，不再干等 5 秒才报 `TLS error: QUIC handshake timed out`，而是 `<5ms` 快速失败并立刻唤醒回落或给出精准报错。
- **Windows & macOS Host：USB ADB `reverse` 规则自动自愈，彻底消除 Windows 服务模式 `LocalSystem` 抢占 `adb`**
  - **周期校验 `adb reverse --list` 自愈掉线规则**：Windows 与 macOS 两侧 `UsbAdbBridgeWatcher` 不再只依赖 `active_serials` 盲缓存；每次轮询都会对已连物理 USB 设备校验 `adb -s <serial> reverse --list`，一旦 `tcp:47891` 规则丢失立即自动重建，彻底解决 USB 瞬断或 `adbd` 重启后持续报 `Connection refused` 且永不恢复的问题。
  - **Windows 服务模式改由交互用户托盘进程托管 ADB**：`VelaHostService`（`LocalSystem`）不再以隔离的 `systemprofile` 环境私自拉起用户目录 `adb.exe`（避免与用户态 `adb server` 互杀或触发设备 `unauthorized`），改为由交互桌面伴生进程统一托管，天然继承用户真实 `PATH` 与已授权 `.android\adbkey`；同时补充 `unauthorized` / `offline` / 缺 `adb` 的防刷屏诊断日志。
- **Android 端：真实 USB 桥接探活、区分化排障提示与防连点重连**
  - **防假活探测**：`UsbAutoSwitchPolicy.probeBridgeSocketAlive` 在 `connect()` 后追加短超时 `read()` EOF 校验，过滤掉「`adbd` 本地秒接但 PC 端已死」的半开端口，避免误切有线导致断流。
  - **精准报错与重试防抖**：在「仅 USB」模式下明确区分「PC 端 `adb reverse` 未就绪（`Connection refused`）」与「有线隧道已中断/PC 无响应（`EOF` / 超时）」，并对手动点击重连增加 `600ms` 防抖（模式切换与插线自动切换不受防抖限制）。

### Highlights (English)

- **Core Transport (`vela-transport`): Eliminate 60–90s USB ADB Half-Open Stalls & 5s Dead-Tunnel Handshake Hangs**: Configured best-effort `4 MiB` socket send/receive buffers on both `UsbBridgeServer` and `UsbBridgeClient` local UDP/TCP sockets, enabled cross-platform TCP Keepalive (`5s / 2s`), and added a bounded `4s` TCP write timeout so stalled `adb reverse` tunnels tear down cleanly instead of hanging until QUIC's 20s idle timeout. Updated `connect_single_usb` and `attach_usb_bridge` to race handshake against pre-registered `eof_notify()`, failing fast in `<5ms` on immediate `adbd` EOF instead of waiting 5s for `TLS error: QUIC handshake timed out`.
- **Windows & macOS Host: Self-Healing `adb reverse --list` Reconciliation & Clean Interactive-User ADB Ownership**: Upgraded both Windows and macOS `UsbAdbBridgeWatcher` to verify `adb -s <serial> reverse --list` on each poll and automatically re-apply dropped `tcp:47891` mappings while emitting state-change-throttled diagnostics for `unauthorized`/`offline`/missing `adb`. Delegated Windows USB ADB watching to interactive desktop processes (standalone + `run_service_companion_ui`) instead of `LocalSystem --session-agent`, eliminating `systemprofile` `adbkey` conflicts, `adb server` wars, and running user-writable `adb.exe` as `SYSTEM`.
- **Android Client: Real EOF-Aware USB Bridge Liveness Probe, Specific `USB_ONLY` Errors & Manual Retry Debounce**: Upgraded `probeBridgeSocketAlive` to reject immediate `adbd` FIN/EOF sockets before triggering mid-session auto-switch, differentiated `USB_ONLY` failure guidance between `Connection refused` and bridge EOF/timeout, and added a `600ms` debounce on manual retry taps without throttling mode-change or plug-in auto-switch reconnects.

## [0.7.3] - 2026-12-15

> **USB 有线（ADB）默认优先、插线自动切换与手动「仅 USB」模式 · 根治 macOS 27 后台 AX 闪退 · 串流/手柄畅玩自动防 Mac 熄屏 · Windows DXGI 事件驱动采集与 NVENC 同拍出帧**

### 核心更新（简体中文）

- **全端（Core / Android / macOS）：USB 有线（ADB）自动优先、插线无感切换与手动三模式选择**
  - **解决插 USB 开 ADB 仍走 Wi-Fi 问题**：`vela-transport` 新增 `UsbTransportPriority` 策略，将默认策略调整为 **`PreferUsb`（`t = 0ms` 优先拨 USB 有线通道 `127.0.0.1:47891`）**；插线开启 ADB 时毫秒级优先走有线直连，拔线或未开 ADB 时 `<1ms` 收到 `ECONNREFUSED` 立即唤醒 Wi-Fi / Tailscale / P2P，无线用户零额外耗时。
  - **三种连接策略自由切换（首页「高级网络」与会话内「更多」状态卡一键直达）**：
    - **`优先 USB`（默认）**：有 USB ADB 自动优先有线，拔线无缝回落无线；
    - **`仅 USB`（纯 ADB 有线）**：完全不走 Wi-Fi / 流量 / P2P（适合无 Wi-Fi、校园/公司隔离网或干扰严重的无线环境），连不上时直接给出清晰的数据线 / USB 调试 / `adb` 排查提示；
    - **`优先无线`**：保持 5GHz Wi-Fi / 局域网直连优先，无线不可用时再由 USB 兜底。
  - **会话中插线自动切有线**：Android 会话监听系统 `USB_STATE` 广播（零常驻轮询开销），无线串流中插上 USB 数据线并就绪 ADB 桥接后自动重连切换至 **USB 有线直连**（自带单次插拔去重防跨机死循环）。
  - **宿主与桌面观看器加固**：macOS `UsbAdbBridgeWatcher` 新增 `PATH` 与 `~/platform-tools/adb` 自动查找；修复 macOS/Windows 桌面观看器误拨本机 `127.0.0.1:47891` 回环口的隐患。
- **macOS Host：根治 macOS 27 `app.vela.ax.serial` 后台线程主线程断言崩溃（`EXC_BREAKPOINT`）**
  - **根因修复**：当 `VelaHost` 同进程身兼 Host 与桌面观看器时，后台 AX 队列对本进程自身全屏窗口调用 `AXUIElementSetAttributeValue` 会触发 `HIServices` 进程内短路，直接在后台线程执行 AppKit 退出全屏，从而触发 macOS 27 `NSWMWindowCoordinator: Must only be used from the main thread` 闪退。
  - **全入口本进程拦截**：全面审计 `InputAndAXEngine` 与 `WindowOrchestrator` 所有窗口枚举、拉取、自适应重排、归位、焦点切换与全局 AX 查询入口，严格排除并拦截本进程（`selfPid`）窗口与后台进程内 AX 调用，同时保持 80ms 熔断超时与单座位专注仲裁纪律不变。
- **macOS Desktop Viewer：串流与手柄游玩自动防止 Mac 熄屏及 App Nap 降频**
  - 新增 `VelaViewerDisplaySleepAssertion` 生命周期协调器：只要存在已连接的远程串流会话且观看器窗口处于可见（未最小化、未关闭）状态，即持有系统原生 `ProcessInfo.beginActivity([.idleDisplaySleepDisabled, .latencyCritical])`——既彻底解决纯 Xbox/PS5 手柄畅玩 10 分钟后 Mac 自动黑屏的问题，又禁用 App Nap 定时器合并以保障 250Hz 手柄与解码低抖动；断连、最小化或关窗后立即释放，零省电负担。
- **Windows Host：游戏串流大幅降低采集/编码延迟并消除帧节奏抖动**
  - **DXGI 内核事件驱动唤醒**：将 `IDXGIOutputDuplication::AcquireNextFrame` 从 `0ms` 非阻塞轮询 + `8ms` 盲睡升级为有界内核事件等待（稳态 `8ms`、首帧 `16ms`、编码器有待取帧时 `0ms`），游戏交帧 `<0.2ms` 瞬间唤醒采集且桌面静止 `0% CPU`；超时无新帧时不再叠加二次 8ms 盲睡，消除 30–60fps 游戏与 8ms 轮询的拍频抖动，同时保持 144Hz→60fps 零漂移精确限帧。
  - **NVENC 异步硬件编码同拍即时出帧**：修复 `mf_encoder.rs` 在 NVENC 流水线 `pending_need_input >= 1` 时跳过提交后等待导致编码完成帧多憋半帧到一帧的问题，改为有界事件循环（`<= 4ms`）跨越中间 `NeedInput` 事件第一时间取出 `HaveOutput` 发走，将编码滞留压至最低。
  - **局域网起播即高码率 + 服务心跳抗冲突重试**：私网局域网非 USB 会话初始码率由 `20 Mbps` 提升至 `35 Mbps`（USB 环回保持 `45 Mbps`、公网/Tailscale 保持 `20 Mbps`），刚连上虚拟副屏即刻高清；`service-state.json` 的 `MoveFileExW` 原子替换增加对短暂 `0x80070005`/`0x80070020` 读锁冲突的 5×10ms 有界重试。

### Highlights (English)

- **Cross-Platform USB ADB Auto-Priority, Plug-In Auto-Switch & Manual Mode Selector**: Added `UsbTransportPriority` (`PreferUsb` default at `t=0ms` with `<1ms` ECONNREFUSED fast-fail wake to Wi-Fi/LAN, `UsbOnly` dialing strictly USB ADB with zero wireless fallback, and `PreferLan` wireless-first) via additive JNI `nativeConnectWithMode`; added Android mid-session `USB_STATE` plug-in auto-switch with attach-epoch deduplication and 1-tap `Prefer USB / USB Only / Wireless First` selectors in Home Settings and the in-session More sheet; stopped Desktop Viewer (`vela_client_connect`) from dialing its own local loopback bridge; and extended macOS `UsbAdbBridgeWatcher` to search `PATH` and `~/platform-tools/adb`.
- **macOS Host: Fix macOS 27 Background AX Main-Thread Crash (`EXC_BREAKPOINT`)**: Audited all `AXUIElement` and window-management entry points across `InputAndAXEngine` and `WindowOrchestrator` to strictly exclude and short-circuit self-PID (`VelaHost`) windows and in-process background AX calls on `app.vela.ax.serial`, eliminating the macOS 27 `NSWMWindowCoordinator: Must only be used from the main thread` crash while preserving 80ms timeouts.
- **macOS Desktop Viewer: Automatic Display Keep-Awake & Latency-Critical Activity**: Added `VelaViewerDisplaySleepAssertion` holding `ProcessInfo.beginActivity([.idleDisplaySleepDisabled, .latencyCritical])` whenever a connected streaming session has a visible (non-minimized, non-closed) viewer window — preventing macOS display sleep during pure USB/Bluetooth gamepad play and disabling App Nap timer coalescing, while releasing cleanly on disconnect, minimize, or close.
- **Windows Host: Event-Driven DXGI Capture, Same-Tick NVENC Drain & Fast LAN Start**: Upgraded DXGI Desktop Duplication from `0ms` polling + `8ms` blind sleep to kernel-event `AcquireNextFrame(wait_ms = 8)` (skipping redundant pacer sleeps on timeout while keeping drift-free `target_fps` pacing); fixed `AsyncMftPipeline` skipping post-submit `HaveOutput` waits when NVENC has `pending_need_input >= 1`; raised private-LAN initial bitrate to `35 Mbps` (keeping `45 Mbps` USB loopback and `20 Mbps` WAN/Tailscale); and added bounded transient `0x80070005`/`0x80070020` retries on `service-state.json` atomic replacement.

---

## [0.7.2] - 2026-12-15

> **彻底修复 macOS 初版 Xbox One 有线手柄（`045e:02d1`）重新插拔或休眠唤醒后处于未配置状态、无法被 Vela 识别的问题**

### 核心更新（简体中文）

- **macOS Desktop Viewer：自动激活未配置的 Xbox USB GIP 手柄（免驱动即插即用）**
  - **根因修复**：初版 Xbox One（`045e:02d1`）及部分微软/授权有线 GIP 手柄把 USB 设备类别声明为厂商私有（`bDeviceClass = 0xFF / 0x47 / 0xD0`），在没有第三方内核驱动的 macOS 上重新插拔、换口或休眠唤醒后，系统内核默认不会发送 USB `SET_CONFIGURATION(1)`，导致手柄停留在「未配置」状态且不会生成任何 `IOUSBHostInterface` 子接口，Vela 无法检测到手柄也不弹占用提示。
  - **自动配置与即插即用**：`MacXboxUsbGipTransport` 现同时监听 `IOUSBHostDevice` 与 `IOUSBHostInterface`；发现受支持的未配置 Xbox GIP 设备（直接读取设备自身 `kUSBCurrentConfiguration`，避免误读上级 USB Hub 属性）时，由 Vela 主动发送 `SET_CONFIGURATION(1)` 并立即释放设备句柄，促使内核立刻创建 `IOUSBHostInterface` 并无缝走通 GIP 唤醒亮灯、低延迟按键/摇杆直通与双马达震动回传。
  - **冲突提示与自动接管**：若设备级打开被其他程序独占，同样清晰提示占用进程名称并在后台每 2 秒自动重试接管；已配置手柄或非 GIP USB 外设完全零干扰。

### Highlights (English)

- **macOS Desktop Viewer: Auto-Configure Unconfigured Xbox USB GIP Controllers (`045e:02d1` & Licensed GIP)**: Fixed wired vendor-specific Xbox GIP controllers (`bDeviceClass = 0xFF / 0x47 / 0xD0`) failing to appear in Vela after a fresh plug-in, port change, or Mac sleep/wake. Because macOS does not attach `AppleUSBHostCompositeDevice` to driverless `0xFF` devices, they remain unconfigured (`kUSBCurrentConfiguration` absent/0) with zero `IOUSBHostInterface` children. `MacXboxUsbGipTransport` now watches `IOUSBHostDevice` alongside `IOUSBHostInterface`, sends `SET_CONFIGURATION(1)` (`matchInterfaces: true`) to unconfigured GIP controllers (using direct registry reads so parent hubs are never misread), immediately releases the device handle so `IOUSBHostInterface@0` materializes and powers on the controller, and surfaces exclusive-access conflicts with automatic 2s retry.

---

## [0.7.1] - 2026-12-15

> **修复 Windows 检查更新误弹“设置已保存”与 RC 升级漏检 · 统一 Windows/macOS 完整 RC 版本与 Build 号显示 · 升级双语直出 Release Notes 流水线**

### 核心更新（简体中文）

- **Windows Host：彻底修复「立即检查更新」交互与版本比对（#28）**
  - **不再误弹「设置已保存」**：点击「立即检查更新」不再附带发送 `save_config`，改为直接在 `check_updates` 中携带当前更新通道（通道有变动时静默保存）；点击后立即切换按钮为「检查中…」并显示拉取进度，修复后台自动检查在途时吞掉手动点击结果提示的竞态，完成后清晰弹出「发现新版本 / 当前已是最新版本 / 失败原因」。
  - **支持精确 `-rc.x` 版本与 Build 号比对**：通过 `windows/build.rs` 与发布流水线在编译期注入带 `-rc.x` 的精确 `VELA_APP_VERSION`（同步写入 Win32 `ProductVersion`）及单调递增的 `VELA_APP_BUILD`，`updater.rs` 全三层路线（GitHub 直连 / 签名 CDN / 签名镜像）全面升级为与 macOS / Android 一致的 `(SemVer, build)` 双重比较，彻底解决 RC 版本误判自己已是正式版而检不到更新的问题。
  - **界面清晰显示完整版本与构建号**：侧栏与关于页徽章统一显示 `vX.Y.Z (build N)`（如 `v0.7.1 (build 30)` / `v0.7.2-rc.1 (build 31)`）。
- **macOS Host：全界面清晰显示完整 `-rc.x` 版本与 Build 号（#28）**
  - 菜单栏顶部版本胶囊禁止截断 `-rc.x` 后缀并补充完整 `build` 悬停提示；设置侧栏、关于页徽章与检查更新结果状态统一展示 `vX.Y.Z (build N)`，本地脚本在精确 `v*` 标签上构建时自动继承完整 tag 版本号。
- **发布工程：GitHub Release 直出完整双语更新说明（对齐 Lumen 标准）**
  - 新增 `scripts/render-release-notes.py` 并接入 CI 与 `release.yml` 强制门禁：每次发版自动将 `CHANGELOG.md` 对应版本节完整内嵌至 GitHub Release 正文，并将主题概要同步写入三端 `vela-update-*.json` 的 `notes` 字段，无需再跳转外部文件查阅更新内容；同时更新 `docs/RELEASING.md` 五阶段发版清单并给 `publish` 作业加上串行并发锁。

### Highlights (English)

- **Windows Updater & RC Version Tracking (#28)**: Fixed clicking *Check for Updates* spuriously firing `save_config` (toasting "Settings saved") with no loading state; the button now disables with *Checking…* feedback, passes the selected channel directly on `check_updates`, fixes an in-flight background-check notification drop, and shows an explicit outcome toast. Embedded exact `VELA_RELEASE_VERSION` (preserving `-rc.x`, also written to Win32 `ProductVersion`) and monotonic `VELA_BUILD_NUMBER` at build time, upgrading all three update tiers to `(SemVer, build)` comparison matching macOS and Android.
- **macOS Full RC & Build Visibility (#28)**: Exposed `CFBundleVersion` (`build`) across Settings sidebar, About badge, and updater status messages, prevented `-rc.x` truncation in the menu bar pill, and made `scripts/build-macos-app.sh` auto-adopt exact `v*` git tags on local builds.
- **Automated Bilingual Release Notes Pipeline**: Added `scripts/render-release-notes.py` (enforced by CI and `release.yml`) so every GitHub Release body and per-platform `vela-update-*.json` manifest automatically embeds structured bilingual highlights straight from `CHANGELOG.md`, aligned with Lumen's 5-stage releasing workflow.

---

## [0.7.0] - 2026-12-15

> **触控板手势 2.0 · 全平台手柄直通与虚拟手柄震动反馈 · 跨通道统一 Ed25519 身份 · 全端稳定性与更新可靠性大升级（正式版）**

### Added

- **全平台游戏手柄直通 + 虚拟手柄 + 双马达震动回传**：
  - **Android Client**：原生支持蓝牙/USB Xbox、PlayStation（DualSense / DualShock 4）、Switch Pro（含 A/B/X/Y 键位智能映射）等实体手柄低延迟 QUIC Datagram 直通，以及手机/平板屏幕可自定义布局的透明虚拟手柄（支持摇杆/视角模式、油门锁定、按键触感）；双马达震动反馈支持实体手柄与手机马达回退。
  - **macOS Desktop Viewer（#26）**：支持在 macOS 桌面客户端接入游戏手柄并透传至 Windows/macOS 远端主机，同时内置 `GameController` + `CoreHaptics` 双马达震动与纯用户态 `IOUSBHost` Xbox One USB GIP 协议支持（免第三方驱动，兼容初版 Xbox One 有线手柄 `045e:02d1`）。
  - **Windows Host**：通过 `ViGEmBus` 虚拟 Xbox 360 / DualShock 4 手柄注入与震动回调回传，锁屏或断连自动归零/卸载防卡键。
- **Android 触控板手势 2.0 与会话交互升级**：
  - 提供「苹果原生三指 / 修饰锚点（长按震动确认）/ 单手极简」三套手势方案自由切换，支持双指滚动惯性、双指前进/后退、三指拖拽与调度中心，彻底归还 Android 10+ 及国产 ROM 左右边缘返回手势。
  - 底部悬浮控制栏优化窄屏入口排布（切窗口高频直达）、键盘按钮支持长按锁定禁止自动弹起、新增前台保活服务与锁屏指纹一键解锁可靠性修复。

### Fixed

- **Core（`vela-transport`）：统一局域网 mTLS 与 `iroh` P2P 的 Ed25519 身份，根治跨通道切换突然提示“配对失效 / 需重新绑定”**：
  - 从 `client_key.der`（PKCS#8）与 `client_cert.der`（X.509 SPKI）严格解析并复用同一 32 字节 Ed25519 密钥对驱动直连 mTLS 与 `iroh` P2P，主机端 `AuthorizedClientRecord` 记录统一 `ed25519_pubkey`（单设备单记录、原子撤销、自动为旧版 `tls:` 授权记录回填），并补齐 `AcceptPipeline` 握手/401 拒绝日志。
- **macOS Host：修复物理鼠标离散滚轮在 Chrome / Chromium / Electron 无法滚动（#23）**：
  - 离散滚轮改用 `CGEvent(..., units: .line)` 同时填充 `DeltaAxis` 与 `PointDeltaAxis`，连续触控板手势保留 `units: .pixel` 与惯性相位。
- **Windows Host & Viewer：根治 P2P 断连后无法重连（`got 67`）、自启动重置、Win↔Win 光标缺失及 UI 错位（#19）**：
  - 四端禁止将 `p2p:<64位hex>` 写入 TLS 指纹字段并内置 v0.6.2 67 字符脏数据自动自愈；公网 P2P 空闲超时由 20s 放宽至 30s。
  - 设置页开关变更即自动保存并保护焦点控件不被周期快照覆写，启动时与 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Vela` 注册表真实状态对齐。
  - 系统服务模式光标轮询线程自动切换至交互输入桌面修复光标采集，接收端 `CreateBitmap` 显式提供清零 1bpp 遮罩；工具栏中文胶囊与重连按钮改用 GDI `DrawTextW(DT_CALCRECT)` 实测字宽；暗色 WebView2 定制 6px 细滚动条。
- **macOS Host（HEVC 编码）：关闭 Open-GOP 与节能折衷以抑制 Tailscale / 公网偶发闪屏花屏（#16）**：
  - 显式设置 `AllowOpenGOP = false`、`MaximizePowerEfficiency = false`，并收紧关键帧判定为 `!notSync && !dependsOnOthers`。
- **完整包含 `v0.7.0-rc.1` ~ `v0.7.0-rc.6` 全部重要修复**：
  - 根治 macOS 修饰键粘滞导致点击全变右键（#18）及原生 Dock 调度中心/App Exposé 触发；
  - 根治 macOS 虚拟副屏窗口归位失效与重连抢占窗口、Android 侧边返回手势劫持（#20）；
  - 根治外网 5G + FlClash/Clash TUN 代理下远程锁屏解锁 `RFB early eof`（#21）；
  - 根治国内更新检查被 `gcore.jsdelivr.net` 旧缓存抢跑导致检测不到新版本（#24）。

### Highlights (English)

- **Cross-Platform Gamepad & Virtual Controller with Dual-Motor Rumble**: Added low-latency QUIC Datagram hardware gamepad passthrough (Xbox, PlayStation DualSense/DualShock 4, Switch Pro) and customizable on-screen virtual gamepad with rumble fallback on Android; native macOS Desktop Viewer gamepad passthrough with `GameController` + `CoreHaptics` and driverless userspace `IOUSBHost` Xbox One USB GIP support (#26); and Windows `ViGEmBus` virtual Xbox 360 / DS4 injection with lock/disconnect safety zeroing.
- **Android Touchpad Gestures 2.0 & Session UX**: Added 3 switchable gesture presets (Apple Native, Chorded Anchor with haptic confirmation, One-Handed Minimal), restored Android 10+ / Chinese ROM edge back gestures (#20), improved narrow-screen dock window switcher, added long-press auto-IME lock, and hardened foreground keepalive + biometric unlock.
- **Unified Ed25519 Dual-Transport Auth**: Unified client `client_key.der` across LAN/Tailscale/USB mTLS and `iroh` P2P with single-record atomic revocation and automatic legacy backfill, eliminating unexpected 401 re-pairing prompts when roaming across transports.
- **Key Cross-Platform Fixes**: Fixed macOS discrete mouse-wheel scrolling in Chrome/Chromium/Electron (#23); fixed Windows P2P 67-char fingerprint reconnect corruption (with v0.6.2 auto-healing), auto-start toggle reset, Win-to-Win Service cursor capture, CJK toolbar pill width measurement, and dark WebView2 scrollbars (#19); disabled macOS HEVC Open-GOP CRA frames on Tailscale/WAN (#16); plus all `v0.7.0-rc.1`–`rc.6` fixes (#18 stuck modifiers, #20 virtual display window return, #21 5G+TUN RFB early eof, #24 stale CDN updater race).

---

## [0.7.0-rc.6] - 2026-12-14

> **根治国内更新检查被 jsDelivr 旧缓存抢跑导致检测不到新版本（预发布候选版）**——完整包含 `v0.7.0-rc.1` 触控板手势 2.0 / 后台保活、`v0.7.0-rc.2` 全手柄 + 虚拟手柄 + 震动、`v0.7.0-rc.3` 修饰键粘滞修复、`v0.7.0-rc.4` Android 边缘返回归还 + macOS 虚拟副屏窗口归位/防抢占修复，以及 `v0.7.0-rc.5` 外网 5G + TUN 远程锁屏解锁 `early eof` 根治。

### Fixed

- **Core / Android / macOS / Windows：根治 jsDelivr 陈旧缓存抢跑导致无法检测到新版本（#24）**：
  - 从 `core/vela-domain`、Android、macOS 与 Windows 主动轮询的 CDN 列表（`UPDATE_FEED_CDN_BASES` / `updateFeedCDNBases`）中移除 `purge.jsdelivr.net` 无法清除的 `gcore.jsdelivr.net`（此前长期滞留在 5+ 小时前的旧版本 `0.7.0-rc.2`），仅主动轮询可刷新节点（`fastly.jsdelivr.net`、`cdn.jsdelivr.net`），同时保留安全白名单兼容。
  - 三端更新竞速从「先到先赢、立即取消其余请求」升级为「**权威直连优先 + 最高 SemVer 胜出**」：GitHub 直连成功直接作为权威源收尾；CDN 返回旧版本（`<= 当前版本`）时绝不提前取消直连和其它节点；CDN 返回新版本时给予 `1.5s` 聚合宽限窗，让更新鲜的直连或兄弟节点按 `(SemVer, versionCode/build)` 胜出。
  - 当直连不可达且所有 CDN 节点均疑似返回陈旧版本（`<= 当前版本`）时，自动补探 Tier-3 Ed25519 签名镜像（直连 `raw.githubusercontent.com/Surfire/Vela/update-feed/`）并取最高已验签版本。
  - 更新清单与签名 HTTP 请求统一禁缓存（Android `useCaches = false` + `Cache-Control: no-cache`、macOS `.reloadIgnoringLocalCacheData` + `Cache-Control: no-cache`、Windows `WINHTTP_FLAG_REFRESH`）；所有 Ed25519 / 源站白名单安全错误继续严格 fail-closed。

---

## [0.7.0-rc.5] - 2026-12-14

> **根治外网 5G + FlClash/Clash TUN 远程锁屏解锁 `RFB 通信中断: early eof`（预发布候选版）**——完整包含 `v0.7.0-rc.1` 触控板手势 2.0 / 后台保活、`v0.7.0-rc.2` 全手柄 + 虚拟手柄 + 震动、`v0.7.0-rc.3` 修饰键粘滞修复与 `v0.7.0-rc.4` Android 边缘返回归还 + macOS 虚拟副屏窗口归位/防抢占修复。

### Fixed

- **Core / Android / macOS：根治外网 TUN 代理下远程锁屏解锁 `RFB 通信中断: early eof`（#21）**：
  - 在 `vela-rfb` 中新增 `connect_rfb_banner_race` 替换原仅校验 TCP `SYN-ACK` 的 `connect_tcp_race`：每个候选地址必须完成 TCP 建连**并真正读到 12 字节 `"RFB xxx.yyy\n"` 协议头**才算胜出，彻底杜绝 FlClash / Clash / Mihomo / Sing-box 等 Android TUN 代理对不可达家用局域网 IP（`192.168.x.x:5900`）在 `<1ms` 内伪造本地 `SYN-ACK` 抢跑并掐断真实 Tailscale（`100.x.y.z:5900`）通道的问题。
  - 采用 RFC 8305 错峰 Happy Eyeballs（首候选享有 150ms 领先窗口且早败立即唤醒备选）并支持 `UnexpectedEof` 单次 250ms 自动重试（兜底 macOS `screensharingd` 15s 空闲退出竞态）；全部地址均不可达时返回明确排障提示替代晦涩的 `early eof`。
  - `VelaRfbClient.buildRfbEndpoints` 在 P2P / 中继通道（`p2p:` / `iroh:`）连接时优先尝试 Tailscale / 远端 IP，再回退局域网 IP；Android JNI RFB 握手总超时从 `6s` 放宽至 `10s` 以适配 5G + Tailscale DERP 高延迟链路。
  - macOS `HostSessionController.isScreenSharingAvailable()` 完整读取 12 字节 RFB 版本头后再优雅关闭探针连接，消除 `screensharingd` 日志中的 `errno 54 Connection reset by peer`。

---

## [0.7.0-rc.4] - 2026-12-14

> **根除 Android 侧边返回手势劫持 · 彻底修复 macOS 虚拟副屏窗口归位失效与重连抢占窗口（预发布候选版）**——完整包含 `v0.7.0-rc.1` 触控板手势 2.0 / 后台保活解锁、`v0.7.0-rc.2` 全手柄 + 虚拟手柄 + 震动反馈与 `v0.7.0-rc.3` 远端修饰键粘滞修复。

### Fixed

- **Android Client：彻底停止劫持系统左右边缘返回手势（#20）**：
  - 移除 `SessionActivity.updateCanvasSystemGestureExclusion()` 在连接后向画布左右边缘无条件注册的 `28dp × 200dp` `systemGestureExclusionRects`，跨全部 3 套手势方案（苹果原生 / 修饰锚点 / 单手极简）完整归还 Android 10+ 与国产 ROM 系统侧滑返回区域（仅在用户主动开启屏幕虚拟手柄时，由 `VirtualGamepadOverlay` 局部保护肩键边缘）。
  - 移除收起态底部把手 `CollapsedDockHandle` 在左右侧边停靠时的 `Modifier.systemGestureExclusion()`，并将 `CollapsedHandleGestureStateMachine` 的「向内滑出切屏/调度中心」手势限定为仅上下边（`BOTTOM`/`TOP`）生效，左右边停靠保留轻点展开、长按换边与上下滑切桌面，彻底杜绝边缘返回误触发调度中心。
- **macOS Host：彻底修复虚拟副屏窗口归位失效与重连自动抢占窗口（#20）**：
  - 根治断开/回收竞态：`returnAllPulledWindows(virtualBounds:, synchronous: true)` 升级为带预缩防驳回与 `POS -> 80ms -> SIZE -> 80ms -> POS` 节拍的同步归位，并在 `displayManager.teardownNow()` 销毁虚拟屏之前通过 `CGWindowList` 轮询验证所有窗口已真正离开虚拟副屏（含一次自动重试）；同时修复 `disconnectActiveClient()` 原先异步归位后立即销毁虚拟屏的竞态，彻底阻止 macOS WindowServer 记录滞留窗口并在下次连接时自动抢占。
  - 根除无记录窗口归位静默失效：`returnWindow` 与 `returnAllPulledWindows` 不再在 `pulledWindowOriginalFrames[wid] == nil` 时直接丢弃，而是通过 `InputAndAXEngine.resolveReturnFrame` 优先恢复预连物理屏坐标（完整保留多屏负 X/Y 坐标），缺失或原显示器已拔出时安全居中归位到主物理屏；同步修复菜单栏「一键归位窗口」、`focusWindow` 宽窗口判定及 `pullWindowOnAxQueue` 误将虚拟屏坐标写入原始位置的问题。
  - 新增建连防抢占护栏：在新建 `CGVirtualDisplay` 前快照物理屏窗口坐标，建连后 `+250ms` / `+800ms` 自动检测并归还被 macOS WindowServer 历史显示器记忆偷偷迁入虚拟副屏的未拉入窗口（尊重物理鼠标拖拽，零干扰），并在单窗/全部归位后补发 `+450ms` 窗口列表刷新保持移动端状态实时同步。

---

## [0.7.0-rc.3] - 2026-12-14

> **根治 macOS 远端修饰键粘滞导致「点击全部变右键」问题 · 原生 Dock 调度中心与 App Exposé（预发布候选版）**——完整包含 `v0.7.0-rc.1` 触控板手势 2.0 / 后台保活解锁与 `v0.7.0-rc.2` 全手柄 + 虚拟手柄 + 震动反馈。

### Fixed

- **macOS Host：根除私有事件源 `Control`/`Command` 修饰键残留导致点击全部变右键（#18）**：
  - 在 `InputAndAXEngine` 中为全部鼠标移动/拖拽/点击、滚轮与触控笔 `CGEvent` 显式写入当前远端真实按住的修饰键掩码（无修饰键按下时恒为 `[]`），彻底杜绝从常驻 `.privateState` 事件源继承残留 `.maskControl`/`.maskCommand`。
  - 修饰键（`54–56, 58–62`）改发标准 `.flagsChanged` 事件；所有单次带修饰的快捷键（`handleKey`、`pinchZoom`、`pasteWithTransientClipboard`）释放后立即补发 `.flagsChanged` 同步给 WindowServer 与 Electron/Chromium（如 Antigravity）。
  - 断连 `resetPressedButtons()` 无条件补发空 `.flagsChanged(0)` 并重建 `syntheticEventSource`，彻底消除断开重连后仍卡死的问题。
  - 将单次 `Ctrl+↑`（Mission Control）与 `Ctrl+↓`（App Exposé）手势改为动态调用 macOS 原生 `CoreDockSendNotification`（`com.apple.expose.awake` / `com.apple.expose.front.awake`），在 macOS 27+ 原生生效且完全不再向应用注入合成 `Control` 键盘事件。

---

## [0.7.0-rc.2] - 2026-12-14

> **全手柄透传（PS5 DualSense / Xbox / Switch Pro）· 屏幕多指虚拟手柄 · 双向震动反馈 · Windows ViGEmBus 双模式后端（预发布候选版）**——复用 24B 二进制 `FastInput` 零冗余通道，严格向后兼容 `v0.1–v0.6` 线协议。

### Added & Upgraded

- **零冗余游戏手柄协议与 QUIC 混合传输（Core / Protocol / Transport / FFI）**：
  - 新增 `FastInputOp::GamepadState = 5`（复用固定 24B 大端 `FastInputPacket`：4 槽位 + 可靠边沿标志 + 16 位标准键位掩码含 PS 触控板点击 + 四轴模拟摇杆 + 无损压包双线性扳机）：高刷模拟摇杆/扳机走顺序编号的 QUIC 不可靠 Datagram 零队头阻塞，按键边沿与回中归零强制走可靠 `0x05` 单向流杜绝丢键/卡键。
  - 在 `ControlMessage` 尾部严格追加 4 条手柄控制消息（`#43 GamepadConnect`、`#44 GamepadDisconnect`、`#45 GamepadStatus`、`#46 GamepadRumble`，支持 `xbox360` 与 `dual_shock4` 双模式），四端黄金向量升级至 `0.7.0`（61 条向量覆盖全 47/47 判别值，冻结历史 `0..42` 与 `legacy_postcard_hex` 零破坏）；新增增量 `vela_client_send_fast_input_ex` C ABI 并保持 `vela_ffi.h` 字节一致。
  - macOS 主机诚实响应 `GamepadConnect` 返回 `driver_ready: false` 提示，不伪造系统未开放的原生虚拟手柄。
- **Windows Host：ViGEmBus `Xbox360` + `DualShock4` 双模式虚拟手柄与震动回传**：
  - 基于 `vigem-client 0.1.4` 落地最多 4 路虚拟手柄，支持 **Xbox 360**（全 PC 游戏即插即用 + 完整双马达震动通知回传）与 **PlayStation DualShock 4**（Steam/索尼 PC 移植版原生 `× ○ □ △` 键标与触控板点击）。
  - 实现 `RumbleThrottle`（抑制闲置 60–120Hz 重复零帧刷屏、非零更新 30Hz 限频去重、首次停震 0ms 直通）、`Win+L` 锁屏即时归零不断连以及会话断开/异常退出自动归零拔出，并在 Windows Host UI 提供 ViGEmBus 驱动检测与官方一键下载入口。
- **Android Client：PS5 DualSense / Xbox / Switch Pro 外设透传、多指虚拟手柄与震动引擎**：
  - 按 USB/蓝牙 VID/PID 自动识别 **PS5 DualSense**（`0x054C` 线性扳机、触控板点击、Android 12+ `VibratorManager` 双马达蓝牙震动）、**Xbox One/Series**、**Nintendo Switch Pro**（数字 ZL/ZR + Nintendo/Xbox `A/B` `X/Y` 一键互换），内置可调摇杆径向死区（`5%–15%`）、热插拔预注册、冲突槽位自动迁移、手机线性马达加权回退（`0.75*large + 0.35*small`）与 350ms 震动看门狗急停。
  - 新增 **屏幕多指虚拟手柄（`VirtualGamepadOverlay`）**：3–4 指独立 `pointerId` 并发操作、浮动左摇杆、右半屏滑动转视角（16ms 速度平滑衰减）与经典双摇杆双模式、顶部 `LB/LT/RB/RT` 与 GTA 驾车专用一键 `RT` 油门锁、Xbox/PlayStation 图标风格、防边缘侧滑误退（`systemGestureExclusion`）及拖拽/缩放/透明度布局编辑器，开启时自动暂停桌面多指手势防误触，切后台/切主机/断连同步清零 `RT LOCK`。
  - 新增 OLED 玻璃质感「手柄设置」面板（会话「更多」直达，完整保留 `v0.7.0-rc.1` 窄屏底栏「切窗口」优先与键盘长按防误弹锁定）。

---

## [0.7.0-rc.1] - 2026-12-14

> **类 Mac 极致触控板与 3 套可切换手势引擎 · 移动端会话底栏与键盘防误弹升级 · Android 后台保活与锁屏首次解锁根治（预发布候选版）**——零线协议破坏，直接兼容现有 macOS 与 Windows 主机。

### Added & Upgraded

- **类 Mac 触控板与手势引擎 2.0（Android Client）**：
  - 新增 **3 套一键可切换手势预设**（配合全新「触控板与手势」设置页与动态交互式手势速查卡，会话「更多」与首页设置均可切换）：
    - 🍎 **Mac 原生多指**：完整 1/2/3 指复刻 MacBook（三指左右切桌面、上滑调度中心/`Win+Tab`、下滑 Exposé/`Win+D`、三指轻点中键，或开启互斥的「三指拖移」），内置 **国产 ROM 三指劫持检测器**（连续系统 `ACTION_CANCEL` 主动弹窗引导一键切换）。
    - 🛡️ **双手修饰锚点（零 ROM 冲突）**：两指同落（`<200ms`）照常滚轮/缩放/右键；任意位置单指按住 ~220ms 轻震「哒」并亮起极简瞬态锚点光环后，拖动自己即可精准拖移（带续拖），保持不动 + 另一指即可触发切桌面 / 调度中心 / 显示桌面 / 鼠标中键（支持互换第二指归属，全程 `<=2` 指 100% 免疫国产 ROM 截屏/分屏拦截）。
    - 📱 **单手极简 + 胶囊快扫**：关闭画布三指，在悬浮胶囊/底栏轻扫直达切桌面与调度中心。
  - 统一升级苹果质感底座：开放**指针灵敏度 / 滚轮速度 / 自然滚动 / 滚轮惯性**独立调节，新增 **250ms 抬手续拖（Drag Lock）**、**双指横扫前进/后退**（macOS `⌘[`/`⌘]`、Windows `Alt+←`/`→`）、Taptic 风格分级触感反馈与 API 29+ `systemGestureExclusionRects` 边缘侧滑防误退。
- **移动端会话底栏与键盘交互优化（Android Client）**：
  - 窄屏竖屏（`<380dp`）底栏**永远优先保留「切窗口（Windows）」按钮**，横向宽度紧张时自动将「切屏幕」移入「更多」面板与上滑快捷切屏区。
  - 底栏键盘按钮新增**长按锁定禁止自动弹出**（短震 + 琥珀色锁形角标）：锁定后忽略远端 `TextInputFocus` 误触发自动弹起，短按仍可随时手动打开/收起键盘，并与首页「自动弹出键盘」共享单一状态源。
- **Android 后台保活加固与锁屏首次解锁 100% 可靠修复（Android Client）**：
  - Android 13–16 首次建连合规申请运行时 `POST_NOTIFICATIONS`、`VelaSessionService` 启用 `FOREGROUND_SERVICE_IMMEDIATE` 即刻展示前台保活通知，并在首页与会话「更多」面板提供「后台保活状态」自检与电池无限制一键跳转。
  - 新增 `BackgroundResumeProbeTracker`（回前台 1.8s QUIC 快速探活瞬时重连）、`RfbSocketLivenessTracker`（切后台后无论 RFB 处于暂停态或锁屏直播态均标记可疑，首次指纹/手动解锁串行断开死句柄并直接建立全新 RFB 连接自动输密 + 5s watchdog 透明兜底）及 `BiometricAutoUnlockCoordinator`（等待异步 Vault、窗口焦点与通道就绪后再拉起指纹弹窗），根治后台切回后首次锁屏解锁必失败的问题。

---

## [0.6.2] - 2026-12-13

> **全栈安全与实时性能深度升级 · Windows 双屏虚拟副屏与无损竖屏旋转 · Android 16 平板适配 · macOS 原生鼠标滚轮修复（正式版）**——汇总 `0.6.2-rc.1` 至 `0.6.2-rc.6` 全部迭代、三轮全方位多维度审查与社区贡献（PR #9、PR #12），并经真机实测验证。

### Highlights

- **Windows Host：无损 GPU 竖屏旋转、多物理屏虚拟屏放置与秒级重连**：
  - 在 DXGI 桌面采集边界新增单次无损 GPU 整数着色器旋转通道（`GpuRotationBlitter`），彻底解决 LocalSystem 服务模式下平板竖屏侧向任务栏与黑屏异常（横屏零开销）；修复 WGC 切换分辨率/方向卡死、2160 超长竖屏兜底缩放与外部被动旋转自动补发 `DisplayChanged`。
  - 修复双/多物理显示器环境下虚拟副屏按主屏边界放置与第二块物理屏重叠导致 GDI 重挂 `DISP_CHANGE_BADMODE (-2)`、竖屏窗口滞留黑屏与物理副屏缩略图变黑的问题（改为全物理显示器联合边界盒 `compute_physical_desktop_bounds`）。
  - 升级虚拟屏重挂为 GDI + Windows CCD `SetDisplayConfig` 双层兜底（最长 1500ms IddCx 就绪轮询）、中途切屏不误断虚拟屏、重连立即让出僵尸会话实现秒连，并在启动恢复时 fail-closed 清理已永久消失的旧 `\\.\DISPLAYxx` 幽灵快照。
  - 根除 `LocalSystem` 热路径 `HDESK` 句柄泄漏、收紧服务 DACL/环境变量边界、支持可取消的 Winlogon 解锁与 WASAPI 蓝牙音频热插拔恢复，窗口缩略图升级原生 WIC JPEG（体积缩减 5–15x）。
- **Android Client：Android 16（API 36）大屏旋转兼容、诚实切屏与静态画面健康度**：
  - 全面适配国产平板与 Android 16（API 36）大屏设备（`PROPERTY_COMPAT_ALLOW_RESTRICTED_RESIZABILITY` + 应用内一键「转竖屏 / 转横屏」与方向锁定 + `OrientationChangeVerifier` 真实回检防假成功提示）。
  - 引入 `PendingDisplaySwitchTracker` 等待主机 `HostDisplaysUpdate` 确认后再提示切屏成功、虚拟屏失败回退时明确给出原因提示，并消除 `Hello` 回退物理屏后的自动切屏风暴。
  - 接入真实 3s 保活心跳与远端输入静默判定（`computeStaticIdleSignal`），彻底消除静态浏览 Excel/文档时误报红色「`0fps 停滞恢复中`」横幅，同时在真实断流或卡顿时照常告警。
  - 根除 `VelaNativeClient.disconnect()` 死锁与 `VelaAudioPlayer.release()` 锁序 ANR，加固锁屏重连/生物识别防重放、AAudio 削峰淡变与多主机文件传输预检。
- **macOS Host：Chrome / Chromium / Electron 原生鼠标滚轮修复（#8、#10，致谢 `@yichao2022`）**：
  - 合并社区 PR #9 与 PR #12 并在 `InputAndAXEngine` 实现原生 CoreGraphics 离散/连续滚轮阶段状态机：普通鼠标滚轮发送标准离散滚动事件修复 Chrome/Electron 无法滚轮滚动问题，同时完整保留触控板平滑惯性滚动与 `Ctrl+滚轮` 缩放。
  - 同步加固 `HostSessionController` 生命周期、`VirtualDisplayManager` 单调代际保护、`CapturePipeline` 热暂停/零额外拷贝、双代际蓝牙音频切换与全端防卡键释放。
- **内核传输、跨端协议契约与零信任供应链防线**：
  - 修复弱网下大 IDR 误超时导致 `RESET_STREAM` 与 ABR 崩塌、未来 GOP 隔离、24 许可并发预认证、统一无死锁 `CallbackBarrier` / JNI 防泄漏 / Android NDK `AMediaCodec` 串行生命周期与 `vela-rfb` 解锁加固。
  - 冻结全 43 个 `ControlMessage` + 8 个 `InputEvent` 黄金契约与四端域名向量；三端自动更新器全面落地 fail-closed Ed25519 验签（Windows 追加 Authenticode 叶子证书指纹校验）并固化跨端 CI/发布门禁。

---

## [0.6.2-rc.6] - 2026-12-13

> **双物理屏 Windows 虚拟屏坐标冲突根治 + Android 16 大屏平板旋转兼容 + 诚实切屏与静态画面健康度修复（预发布候选版）**——基于双物理屏 Windows 11 + 三星 Tab S9 Ultra（Android 16 / API 36）真实诊断日志与录屏回放，一次性根治 6 项真机问题。

### Fixed & Upgraded

- **Windows 双物理屏虚拟屏放置、被动尺寸同步与幽灵快照清理（Windows Host）**：
  - 修复双/多物理显示器环境下 `compute_virtual_placement_origin` 仅以主屏边界计算虚拟副屏坐标，导致虚拟副屏落在第二块物理屏 `(2560, 0)` 重叠引发 GDI 重挂 `DISP_CHANGE_BADMODE (-2)`、竖屏旋转窗口滞留黑屏与副屏缩略图变黑的问题；改为先计算全部物理显示器联合边界盒 `compute_physical_desktop_bounds` 再按 `Right`/`Left`/`Corner` 放置与重挂。
  - 在 `video_pump` 采集推流边界追踪 `last_sent_dims` 与原子缩放/色彩元数据，当 Windows 外部显示设置被动旋转或改变分辨率引起捕获尺寸变化时，自动向客户端补发 `ControlMessage::DisplayChanged` 同步画布比例与方向。
  - 在启动期孤立虚拟屏快照恢复流程中新增 fail-closed `EnumDisplayDevicesW` 存在性校验：安全清理因 MTT 虚拟屏驱动重启后设备名递增而永久消失的旧 `\\.\DISPLAYxx` 幽灵快照，同时严格保留仍存在但未挂载的设备与排除设备快照。
- **Android 切屏诚实状态、Android 16 大屏旋转兼容与静态画面健康度修复（Android Client）**：
  - 引入 `PendingDisplaySwitchTracker`：点击切换显示目标时先展示「正在切换」，仅在主机通过 `HostDisplaysUpdate` 确认生效后才提示成功；若虚拟副屏未能启用并回退物理屏，立即清理切屏过渡态并明确提示检查电脑端虚拟屏驱动。同步修复 `MultiHostSessionHub` 在 `Hello` 阶段回退物理屏后立即自动重发 `DisplayTargetControl("virtual")` 引发的切屏风暴。
  - 在 `AndroidManifest.xml` 为 `SessionActivity` 声明 Android 16（API 36）大屏方向兼容属性 `android.window.PROPERTY_COMPAT_ALLOW_RESTRICTED_RESIZABILITY="true"`，并新增 `OrientationChangeVerifier`（`onConfigurationChanged` 即时确认 + 400ms 超时回检）：若系统或磁吸键盘模式仍拦截方向切换，自动回滚按钮状态并提示直接旋转平板机身，消除“假成功提示”。
  - 在 `SessionStreamHealthClassifier` 新增 `computeStaticIdleSignal` 并在遥测 HUD 与「更多」面板同步接入真实心跳（3s 轻量保活 `Pong <= 8s`）与远端输入静默（`>= 1.5s`）信号，消除 Excel/桌面完全静止时误报红色「`0fps 停滞恢复中`」横幅，同时在操作中或心跳超时断流时照常告警。

---

## [0.6.2-rc.5] - 2026-12-13

> **Windows 竖屏旋转/虚拟屏自动重连/切屏防卡死 + macOS Chrome/Electron 原生鼠标滚轮修复（预发布候选版）**——合并社区 PR #9、PR #12 并落地底层 CoreGraphics 滚轮阶段状态机精修（解决 #8、#10），同时针对 Windows Host + Android 大屏平板真机反馈根治竖屏黑屏侧向任务栏、断开后重连需手动重启虚拟屏/偶发连不上以及切屏误断虚拟屏卡死问题。

### Fixed & Upgraded

- **Windows 竖屏采集、缩放与分辨率切换防卡死（Windows Host）**：
  - 在 `CaptureSource::DxgiDupl` 采集边界新增单次无损 GPU 旋转通道（`GpuRotationBlitter` 整数 `Texture2D::Load` HLSL 像素着色器），按 `DXGI_OUTDUPL_DESC.Rotation` / `DXGI_OUTPUT_DESC.Rotation` 自动校正 `DMDO_90` / `180` / `270` 扫描输出，彻底修复 LocalSystem 服务模式下 Android 平板竖屏显示 90° 侧向任务栏/黑屏异常，同时自动覆盖 NV12、10-bit P010 HDR、StillFrame PNG 与 CPU 回退链路（横屏 `Identity` 零开销）。
  - 修复 WGC 发生 `ContentSize changed`（切换分辨率/横竖屏）后被后续空帧 `Ok(None)` 清零错误计数导致长期卡死的问题，立即锁存并重建采集流水线；为超过硬件/软编 2160/2304 高度限制的超长竖屏分辨率（如 `1848×2960`）补充等比 2160 兜底编码。
  - 移除 `apply_devmode_win32` 非法单独 `CDS_NORESET` 调用，改用直接动态切换优先 + 注册表提交兜底，并补充 300ms 模式生效等待避免读取旧几何尺寸。
- **Windows 虚拟屏（VDD）断开后自动恢复、切屏不误断与重连提速（Windows Host）**：
  - 升级 `reattach_virtual_display_win32` 以有效色深/刷新率与安全横屏模式重挂，并新增 Windows CCD `SetDisplayConfig` 双层兜底（`QueryDisplayConfig(QDC_ALL_PATHS)` 精准激活虚拟屏路径 + `SDC_TOPOLOGY_EXTEND`）及最长 1500ms 轮询等待 IddCx 交换链就绪，修复断连自动卸载虚拟屏后重连需手动重启虚拟屏的问题；断开自动卸载时跳过冗余双次 DWM 拓扑重置。
  - 会话中途切换显示目标（`虚拟副屏 ↔ 主屏幕`）不再中途卸载虚拟屏（仅在真正断开会话时按配置自动卸载），切屏后主动唤醒目标屏首帧并延长首帧 `AcquireNextFrame` 等待至 16ms，消除切屏后平板画面卡死。
  - 升级 `run_server_loop_with_control` 为并发监听新认证连接：重连时立即让出旧半开僵尸会话（无需苦等 20s QUIC 空闲超时），并在接力交接期间保持虚拟屏在线实现秒连。
- **macOS 原生鼠标滚轮修复（#8、#10，基于社区 PR #9 与 PR #12 精修）**：
  - 感谢 `@yichao2022` 提交 PR #9 与 PR #12；在其基础上清理误提交补丁文件并移除 `PageUp`/`PageDown` 按键模拟与热路径 `NSWorkspace` IPC，在 `InputAndAXEngine` 中实现真正的 CoreGraphics 离散/连续滚轮状态机（`isScrollGestureActive` + `isScrollInMomentum`）：普通鼠标滚轮发送标准离散事件（`isContinuous = 0, scrollPhase = 0, momentumPhase = 0`），彻底修复 Chrome / Chromium / Electron 无法滚轮滚动的问题，同时完整保留触控板/双指平滑惯性滚动、悬停容器滚动与 `Ctrl+滚轮` 缩放。

---

## [0.6.2-rc.4] - 2026-12-13

> **三轮全方位多维度安全、实时性能、跨端协议一致性与供应链深度升级（预发布候选版）**——整合 PR #11 全栈三轮红队审计与 MIT Axiomatic 收敛成果：根治内核/FFI/JNI/Windows/Android 高危并发与内存隐患，显著提升弱网视频稳帧、全端蓝牙热插拔音频、全端防卡键/防误执行与多主机体验，补齐全 43 个控制消息黄金契约与 fail-closed 发布门禁。

### Fixed & Upgraded

- **内核传输、零信任安全与 FFI/JNI 边界加固（Core · FFI · RFB）**：
  - 修复弱网下大 IDR 误触发 200ms 超时引发 `RESET_STREAM(1)` 与 ABR 崩塌死循环（改用尺寸/RTT 自适应 `[600ms, 1800ms]` 预算）；修复 `VideoReorderBuffer` 未来 GOP 隔离、`VelaServer::accept` 24 许可并发预认证防 25s DoS、`<1 KiB` 热路径单向流解复用、iroh 切换单调拥塞计数与 60Hz USB 45 Mbps 上限保留。
  - 引入统一无死锁 `CallbackBarrier`、按 Runtime ID 停机的 `SafeRuntime::shutdown`、可空 C 回调 `Option<extern "C" fn>`、守护线程附着 + `with_local_frame(16)` 消除 JNI 本地引用泄漏，以及 `surface_op_lock` + `shutdown_and_join()` 串行化 Android NDK `AMediaCodec` 生命周期与致命 HAL 故障自动回落 Java。
  - 加固 `vela-rfb`（`>=1024-bit` 奇模数、64 KiB 流式 Zlib 解压、握手总超时、可即时中止解锁与 `CloseOnDrop`）；三端自动更新器在保留国内 CDN 竞速与镜像测速的同时全面落实 Tier-1/2/3 fail-closed Ed25519 验签与严格路径/镜像钉扎（Windows 追加 Authenticode 叶子证书指纹常量时间校验）。
- **实时音视频、防卡键与多主机体验升级（macOS · Windows · Android）**：
  - **Windows Host & Viewer**：根除 60–120Hz `LocalSystem` 输入循环内核 `HDESK` 句柄泄漏；收紧 LocalSystem 环境变量、ProgramData Owner-SID 与 `service-state.json` DACL 边界；`Winlogon` 解锁可随时取消并逐键校验安全桌面与前台 HKL 键盘布局；采集错误恢复单调保持 GOP/StillFrame、升级异步 MFT FIFO 与 COM 排他缓冲池、缩略图切换原生 WIC JPEG（体积缩减 5–15x）；桌面端新增 WASAPI 蓝牙/设备热插拔自动恢复与切机 flush、切槽前向原主机释放键鼠、打通真 HDR10 PQ 与锁屏 StillFrame 可见性、HiDPI 动态缩放远程光标。
  - **macOS Host & Viewer**：`HostSessionController` 强引用 `CallbackBox` 与安全 `deinit`、`VirtualDisplayManager` 单调 `teardownGeneration`、`CapturePipeline` 热暂停/ABR 保留与零额外拷贝发送、`InputAndAXEngine` 补发 key-up / 多鼠标键 / 边界修正 / IDE 终端安全粘贴 / 异步 Mode-A AX；桌面端 `VelaViewerAudioPlayer` 双代际蓝牙路由变更恢复、`SlotRouteHandle` 防串槽与切槽释放原主机键鼠、离主线程剪贴板 PNG 编码。
  - **Android Client**：根除 `VelaNativeClient.disconnect()` ABBA 死锁与 `onDestroy` 建连泄漏；锁屏态断连/401 自动让出重连入口、可取消 `BiometricPrompt` 绑定 `(targetHostId, locked)` 防密码重放、未认证 mDNS 仅作临时拨号提示（mTLS 后持久化）；消除 `VelaAudioPlayer.release()` 锁序 UI ANR 与 `AaudioPcmSink` 永久静音竞态、AAudio 32 帧削峰淡变与整帧满环保护、离 UI 停机 `VelaMicCapture`（含安全 AEC 且保持蓝牙 `USAGE_MEDIA` A2DP 高音质）；补齐严格 IPPP 连续性、32 槽剪贴板环、多主机文件传输预检 512 MiB 与分片实时进度。
- **全 43 变体协议冻结、单源域名契约与 CI/发布防线**：
  - `decode_control` 恢复非破坏性旧版 Postcard 回退解码，`golden_control_vectors.json` 升级 `0.6.0`（54 条向量覆盖 43/43 `ControlMessage` + 8/8 `InputEvent`），新增跨四端 `golden_domain_vectors.json` 并统一 macOS/Android 原生文件名净化、双格式配对码与 `--print-pairing-once` 脱敏。
  - 发布流水线强制校验 `VELA_UPDATE_SIGNING_KEY_PEM`、支持 `--platforms` 部分平台签名源发布、清除废弃 `.cms` 路径并固化四端 Design Tokens / `vela_ffi.h` / Swift `-warnings-as-errors` / Android NDK clippy / Windows `ISCC.exe` 门禁。

---

## [0.6.2-rc.1] - 2026-12-12

> **Android 平板竖屏适配与方向控制增强（预发布候选版）**——解决国产安卓平板在系统关闭自动旋转、连接磁吸键盘或强制横屏/平行视界模式下无法切换竖屏的问题，补齐应用内一键「转竖屏 / 转横屏」、真正的 Android 方向锁定联动与握手期旋转补同步。

### Fixed & Added

- **Android 平板一键转竖屏 / 转横屏与国产平板 ROM 兼容**：
  - `AndroidManifest.xml` 为 `MainActivity` 补齐 `resizeableActivity="true"`、`screenOrientation="fullUser"` 与完整 `configChanges`，避免华为 HarmonyOS / 小米 HyperOS / 联想 / OPPO / vivo 平板触发强制横屏或平行视界拦截。
  - 会话「更多」面板新增「**转竖屏 / 转横屏**」快捷按钮（通过 `SCREEN_ORIENTATION_SENSOR_PORTRAIT` / `SCREEN_ORIENTATION_SENSOR_LANDSCAPE` 突破系统横屏锁定与键盘套限制），切换后自动通知 Mac / Windows 虚拟副屏同步旋转至原生竖屏；若当前处于实体屏模式则明确提示切回虚拟副屏。
  - 修复「**锁定方向**」此前未真正锁定 Android 窗口方向（`SCREEN_ORIENTATION_LOCKED`）的问题，并在手动旋转后提供「**跟随系统**」一键恢复自动旋转。
  - 修复在建连/握手期间（`HelloAck` 之前）旋转平板导致方向变更被丢弃的问题，握手完成后自动校验并补发 `SetOrientation`。

---

## [0.6.1] - 2026-12-12

> **全平台正式版 GA：Windows 原生桌面客户端、配对安全体系、全端稳定性/性能大加固、多主机跨屏一步直达与键入/切屏体验精修**——整合 `v0.6.1-rc.1` 至 `rc.3` 及最终真机实测收口改动，正式面向 macOS / Windows / Android 全端及 Homebrew 稳定通道发布。

### Highlights（相对 `v0.6.0` 核心升级）

- **Windows 原生桌面客户端与互控齐平**：新增 `windows/src/viewer/`（D3D11 + Media Foundation DXVA 零拷贝硬件解码渲染、系统自带 `MSOpusDecoder.dll` + WASAPI 低延迟音频、4 主机热待机秒切、建连即时取消与 `F11`/`Ctrl+Alt+F` 键盘退全屏），补齐 `WindowsNative` 独立 `Win` 键与热键直通，并扩展 `OrayIddDriver` / `MTT Virtual` 虚拟屏识别与多屏关机还屏恢复。
- **全端配对二维码安全加固**：上线一次性配对码自动轮换、已配设备默认 QR 模糊防截屏遮罩、一键刷新配对码与二次确认「撤销全部授权」熔断机制（Windows Service 伴随界面零 UAC 安全触发）。
- **根治多端死锁、失步与假状态**：消除 macOS / Windows 桌面客户端主线程锁重入死锁；Rust `vela-transport` 引入取消安全 `ControlFrameReader`；macOS/Windows 解锁态 `TextCommit` 接入 1.5s 本机 HID 单席位护栏与终端多行安全；Android 严控 `HelloAck` 建连态与真实解码首帧门控，引入 `vela_server_send_video_ex` 满队防抖 IDR 恢复，并如实对齐 RFC 9000 `1200 B` QUIC 载荷地板。
- **热路径性能与无感切屏/输入体验升级**：
  - macOS `VideoEncoder` 单拷贝 Annex-B 封装（Release 基准 `2.31x` 提速）、会话期暖保留 `CGVirtualDisplay` 与 `SCStream` 原地热切屏（不中断音频）、修复键入文本后光标隐身/零增量漂移及 Android 逻辑点缩放偏差。
  - **macOS 自动弹出键盘精准兼容 Electron/Chromium**：新增 `shouldAllowIBeamFallbackForOpaqueAX` 精准门控，在不开启 `AXManualAccessibility`（零渲染卡顿）且零误弹原生只读文本/旧焦点/标题栏的前提下，恢复 Antigravity / VS Code / Chrome / Codex 等透明 WebView 输入框点击自动弹出手机输入法。
  - **Android 多主机跨屏一步直达**：后台重控制 JSON 卸载与有界 LRU 缩略图缓存、首页一键续接、全端 WCAG AA 对比度与 `>=48dp` 触控热区、快切器与更多面板完整展开所有在线/暖待机 `v0.6` 主机的全部实体屏与虚拟屏并支持一步直切（`SetOrientation → DisplayTargetControl → VideoStreamControl(false)` 零旧屏闪帧）。
- **可选脱敏遥测、真实能力官网与 CI 门禁**：macOS / Windows 新增 `VELA_DIAGNOSTICS=1` 脱敏导出与 `scripts/collect-baseline.py`；官网与 README 升级角色分流与如实架构说明，并将设计令牌、双份 `vela_ffi.h` 零差异与官网检查接入 CI。

---

## [0.6.1-rc.3] - 2026-12-12

> **M3–M5 全端性能、信息层级重构、多主机跨屏秒切与输入/切屏手感全面打磨（预发布候选版）**——落地 macOS 单拷贝 Annex-B 硬件编码与无感热切屏、Android 主线程卸载/一键续接/全主机跨屏一步直达、Windows 虚拟屏驱动（MTT VDD / SudoVDA / OrayIddDriver）识别与主界面分层重构、桌面客户端取消建连与键盘退出全屏，以及真实能力官网与端到端基线遥测采集工具。

### Added & Changed

- **全端性能热路径优化与可选脱敏遥测导出（macOS · Android · Windows）**：
  - macOS `VideoEncoder` 切换为单拷贝 Annex-B 封装（Release 基准 `6.37ms → 2.76ms`，提升 `2.31x`），新增可选脱敏 JSON 遥测导出（`VELA_DIAGNOSTICS=1`）。
  - Android 抽离 `HeavyControlMessageRouter` 与 `ThumbnailBudgetAndCache`，将大体积控制 JSON（窗口/缩略图/图标）卸载出主线程并施加有界 LRU 预算；首页存储/预览/偏好加载全面移入 `Dispatchers.IO`。
  - Windows Host 新增 `VELA_DIAGNOSTICS=1` 脱敏遥测导出，配套跨平台采集脚本 `scripts/collect-baseline.py` 与 `docs/VERIFICATION_MATRIX.md`。
- **切屏速度、多主机跨屏直达与键入后光标手感修复（macOS · Android · Windows）**：
  - **macOS 无感热切屏**：活跃会话期间保持 `CGVirtualDisplay` 暖待命（断连与手动销毁仍完整还窗销毁），`CapturePipeline.enqueueSwitchDisplay` 通过 `SCStream` 原地热更新 `ContentFilter` / `Configuration` 且不中断音频；Android 切屏保持即时输入冻结但将遮罩转圈延后 `280ms` 并推迟 `DisplayChanged` 重排至首帧落地，消除闪黑与重排抖动。
  - **修复键入后鼠标漂移与减速**：修复 macOS 键入文本后 `NSCursor` 自动隐身未恢复、`CGEvent(.mouseMoved)` 零增量导致 `CursorOverlayTracker` 停更，以及 Android 触控板增量错误按像素而非 macOS 逻辑点缩放的问题。
  - **Android 多主机跨屏一步直达**：`SessionHostSummary` 与 `buildQuickSwitcherItems` 展开所有在线/暖待机 `v0.6` 主机的全部实体屏与虚拟屏卡片（含更多面板快捷药丸），从 Windows 可直接一步跳至 Mac 任意虚拟屏或实体屏（按 `SetOrientation → DisplayTargetControl → VideoStreamControl(false)` 严序下发，零旧屏闪帧）。
  - **Windows VDD 识别与桌面端一致提示**：`windows/src/{display,vdd}.rs` 新增对 `OrayIddDriver` / `MTT Virtual` 虚拟屏设备的识别，macOS Viewer 与 Android 更多面板对无 VDD 主机展示明确的不可用提示。
- **四端信息层级与交互体验升级**：
  - **Android**：首页新增已配对主机一键续接卡片，底部工具栏与快切面板全面满足 `>=48dp` 触控热区，状态栏如实区分「静态省电」与低帧率异常。
  - **macOS & Windows Host / Viewer**：macOS 菜单栏二维码优先、合并已连/缺权限主 CTA、优化设置窗口排版防截断；Windows Host 重构主界面层级并将「断开连接」与二次确认「撤销全部授权」彻底分离；macOS / Windows Viewer 补齐建连中即时取消、原位重试焦点恢复与纯键盘退出全屏（`⌃⌘F` / `F11` / `Ctrl+Alt+F`）。
- **官网与 CI 诚实门禁**：
  - 重构 `docs/` 官网与 `README.md` 角色分流引导与如实架构文案（HEVC + 锁屏/兜底 4:4:4 与 RFC 9000 `1200 B` 载荷地板），接入 `scripts/check-site-and-ui.py` 至 `.github/workflows/{ci,pages}.yml`。

---

## [0.6.1-rc.2] - 2026-12-12

> **全端稳定性、单席位输入安全、真首帧呈现门控与 WCAG AA 视觉对比度全面加固（预发布候选版）**——修复 macOS / Windows 桌面客户端首连与心跳死锁、QUIC 控制流取消失步、远端文字输入越权写入本机焦点、Android 待机重连越序与假首帧/IME 偏移、视频发送背压静默丢参考帧、Windows VDD 关机与多屏恢复缺口，厘清 RFC 9000 `1200 B` QUIC 载荷地板并上线全端 WCAG AA 对比度与 CI 自动门禁。

### Fixed & Hardened

- **macOS & Windows 桌面客户端零死锁与真实握手门控（PR #1 / #5 / #6）**：
  - 根治 macOS `VelaDesktopViewerWindow` 在 `.connected`（`isSlotActive`）与自动刷新率 `.pong`（`sessionPool.activeSlot`）上的两处主线程 `NSLock` 重入死锁，以及 Windows `ViewerSessionPool` 同类互斥锁重入问题。
  - 引入单调连接代次（macOS `connectionEpoch` / Windows `slot_generations` + 原子 `active_conn_gen`），解决 `reconcilePersistedHost` 改键后回调失效与旧连接晚到媒体帧串流；将「已连接」状态与主机持久化严格门控至 `HelloAck` 之后，错误配对码（401）不再假报成功或落盘；Windows Hub UI 正确渲染断线徽章与重连动作。
- **QUIC 控制流原生取消安全（Rust Core + Windows）**：
  - 在 `core/vela-transport` 的 `VelaSession` 内引入增量帧读取器 `ControlFrameReader`，使 `recv_control()` 在 `tokio::select!` / 超时取消时不再丢失半包字节或破坏 Stream 0 帧边界，并同步 pin 住 Windows Viewer/Host 三处并发 `select!` 循环。
- **单席位 `TextCommit` 本地 HID 门控与终端多行安全（macOS + Windows）**：
  - macOS `InputAndAXEngine.injectUnicodeText` 与 Windows `input_worker` 解锁态 `TextCommit`/`Key` 统一接入 1.5s 本地 HID 空闲裁决（macOS 并在 AX 等待后二次校验焦点归属），本机活跃时不写入本机窗口、不污染剪贴板并回传 `FocusRequiredNotice` 保留远端草稿；Windows `input.rs` 正式按终端进程安全处理 `bracketed_paste_if_multiline`，绝不向普通编辑器泄漏转义符或自动补回车。
- **Android 会话真相、真首帧呈现与 IME 几何同步（PR #4 / #6）**：
  - 待机主机断线时重置协商能力态，确保重连首包严格为 `Hello`；新增 `HANDSHAKING` 态分离「预绑 Surface」与 `HelloAck` 门控的 `isConnected`。
  - Kotlin `MediaCodec` 首帧通知移至 `releaseOutputBuffer(_, true)` 真实输出之后，`clearStillOverlay()` 同步递增 `currentVideoGeneration` 消除静态图竞态；切屏绑定单调 `switchTransitionToken` 并在过渡期冻结输入，取消 2.5s/1.2s 假成功兜底（超时转明确等待/重试态）。
  - 合入 PR #4 解决国产 ROM 重叠 IME 动画与收起后 BLAST `SurfaceControl` 几何失步导致的触控偏移。
- **视频背压 IDR 恢复、Windows VDD 多屏/关机还屏与 RFC 9000 `1200 B` 对齐**：
  - 新增非破坏 FFI 接口 `vela_server_send_video_ex`（`try_reserve` 满队零拷贝并返回 `OK/QUEUE_FULL/DISCONNECTED/INVALID_ARG`），macOS 满队丢参考帧触发 250ms 防抖 IDR；Windows 采集线程去除 `blocking_send` 阻塞并置位 `resume_force_kf`；修复 `SendVideoState` `gop_id == 0` 围栏盲区与过期 `12ms` 注释。
  - Windows VDD 升级为按 `device_name` 索引多屏恢复快照（兼容旧单条快照），补齐 `WM_QUERYENDSESSION`/`WM_ENDSESSION`/`WM_DISPLAYCHANGE` 与 `--headless` `SetConsoleCtrlHandler` 关机还屏。
  - 将 `QUIC_RFC9000_MIN_UDP_PAYLOAD = 1200`（禁用 PMTUD）与渲染/传输文档如实对齐 RFC 9000 §14 与 `quinn-proto`/`noq-proto` 实现边界。
- **四端 WCAG AA 对比度统一与 CI 门禁补齐**：
  - 统一深色主按钮为 `#04161B / #149EB8`（`5.82:1`）、浅色警告 `#945600`、Android 绿底按钮 `#04140A` 并清除 macOS 预览旧 `v0.5.1` 徽章；升级 `scripts/check-design-tokens.py`（98 组 AA 含 RGBA 胶囊 + 31 项四端源码色值一致性）并与双份 `vela_ffi.h` 零差异校验一起接入 `.github/workflows/ci.yml`。

---

## [0.6.1-rc.1] - 2026-12-11

> **Windows 原生桌面客户端（支持 Windows ↔ Windows / Windows ↔ macOS 互控）与全端配对码防泄露安全体系升级（预发布候选版）**——补齐 Windows 端缺失的远程控制桌面客户端能力（硬件加速 Media Foundation HEVC/H.264 解码、D3D11 VideoProcessor 零拷贝渲染、系统自带 Opus/PCM16 低延迟音频与最多 4 台多主机热待机秒切），修复 Windows ↔ Windows 键位映射缺陷，并为 macOS / Windows 全端上线一次性配对码自动轮换、防截屏隐私遮罩、一键刷新配对码与紧急撤销全部授权能力。

### Added & Changed

#### Windows 原生桌面客户端（Windows → Windows & Windows → macOS 互控）
- **原生 Win32 + Direct3D 11 硬件解码渲染管线（零 FFmpeg、零额外 WebView2 渲染进程）**：新增 `windows/src/viewer/` 完整桌面客户端模块，直连共享 Rust `vela-transport`（mTLS 1.3 QUIC Stream-per-Frame + `iroh` P2P 并发竞速）。采用 Media Foundation DXVA/D3D11 硬件解码（8/10-bit HEVC / H.264，建连前自动探测本机 HEVC 解码能力并无缝回退 H.264；修复 DXVA 宏块对齐表面尺寸导致的周期性关键帧重建解码器问题）+ `ID3D11VideoProcessor` 零拷贝色域转换上屏（`DXGI_SWAP_EFFECT_FLIP_DISCARD` + Tearing）、原生 WIC 静态清晰帧叠加与 64 槽 LRU 远程硬件 `HCURSOR`。
- **跨平台低延迟 WASAPI 音频（兼容 Windows PCM16 与 macOS Opus）**：内置受控 `<=140ms` 延迟上限的 WASAPI 共享模式播放器；接入 Windows 10/11 系统自带 `MSOpusDecoder.dll`（遵循 `GetOutputStreamInfo().cbSize` 动态缓冲区要求），零外部 C 依赖原生解码 macOS AudioToolbox 48kHz Opus 音频与 Windows PCM16 音频。
- **与 macOS 齐平的多主机与桌面交互体验**：支持最多 4 台主机同时在线热待机秒切（标签栏 + `Ctrl+Alt+1..4` / `Ctrl+Alt+Tab`）、无边框全屏（`F11` / `Ctrl+Alt+F` + 顶部自动隐藏悬浮控制条）、虚拟副屏 ↔ 实体主屏/多物理屏自由切换（桌面默认主屏）、`_vela._udp.` 局域网 mDNS 自动发现、已保存主机持久化、粘贴配对 JSON/扫描导入、8ms 指针合并与双向 Win32 剪贴板同步；主窗口新增「控制其他电脑」侧边栏视图、系统托盘「连接其他电脑…」快捷入口与 `--viewer` 启动参数。

#### Windows Host 电脑互控键位修复
- **修复 Windows → Windows 组合键与独立 Win 键映射**：`windows/src/keymap.rs` 修复独立按下 `LWin`/`RWin`（`mac_keycode 55/54`）被误映射为 `Ctrl` 的缺陷；新增 `KeyTranslationMode::WindowsNative`，当远端 `ClientCapabilities.form_factor == "desktop-windows"` 时启用 1:1 Windows 原生键位直通（`Win+D/E/R/Tab`、`Ctrl+C/V`、`Alt+F4` 原样生效），同时保留 macOS / Android 端 `⌘ → Ctrl` 智能映射。

#### 全端配对二维码防泄露安全升级（Core · macOS · Windows）
- **一次性配对码用后即焚（自动轮换）**：`core/vela-transport` 在每次新设备通过 `pairing_token` 完成 mTLS 证书签入后立即通过 CSPRNG 自动轮换配对码；已授权设备后续凭 mTLS 客户端证书重连不受影响，即便配对码截图外泄，只要已配过一次即刻失效（新设备重放旧码直接返回 `401: unauthorized`）。
- **防误截图 QR 隐私遮罩 + 一键刷新配对码**：macOS（菜单栏扫码抽屉 & 设置窗口）与 Windows（主界面扫码页，含桌面模式与系统服务伴随模式）在已存在授权设备时默认对配对二维码启用模糊隐私遮罩（点击才临时显露，并在新设备入网或 3 分钟后自动重新遮蔽）；提供显眼「刷新配对码」按钮与防分享群聊安全提醒。
- **紧急「撤销全部授权」熔断开关 & Windows Service 零 UAC 安全控制**：新增 `vela_server_revoke_all_peers` / `vela_server_authorized_peer_count` FFI 与跨端一键「撤销全部授权」二次确认操作（清空全部已授权客户端证书、立即断开活跃会话并轮换新配对码）；Windows 系统服务模式新增 DACL 严格隔离（仅允许 SYSTEM/Administrators/当前交互用户 SID，拒绝普通 Users）的具名安全事件，无需 UAC 即可在服务伴随界面实时刷新配对码或撤销全部授权。

---

## [0.6.0] - 2026-12-11

> **多主机热待机秒切、全端虚拟屏 ↔ 实体屏自由切换、全屏 960px 高清 CoverFlow 切屏预览、macOS 原生动画手势切桌面与桌面互控全面升级（正式版 GA）**——打通 Mac / Windows / Android 多设备无缝协同工作流：同时连接多台电脑并支持 20ms 级热待机秒切，全端自由切换虚拟副屏与物理显示器，手机端展开/收起态工具栏均可直接上滑呼出高清预览卡片松手秒切，并全面修复 macOS 14–27+ 原生平滑切桌面、实体屏转横屏切回虚拟屏自动适配以及精简控制中心风格「更多」菜单。

### Added & Changed

#### Core Protocol（向后兼容 v0.5 的 v0.6 协议扩展）
- **新增 5 个尾部控制消息（Discriminants `38`–`42`）**：`HostDisplaysUpdate`、`DisplayTargetControl`（`"virtual"` / `"primary"` / `"physical:<id>"`）、`VideoStreamControl { paused }`（多主机零功耗热待机）以及按需缩略图协议 `DisplayThumbnailsRequest` / `DisplayThumbnailsResponse`，同步补齐跨 Rust / Swift / Kotlin / Windows 黄金测试向量。

#### 全屏高清 CoverFlow 切屏预览 & 毫秒级热切换（Android · macOS · Windows）
- **960px 高清实时屏幕预览 + 横竖屏比例区分**：三端按需生成 `960×960` 等比高清缩略图（macOS JPEG Q85 / Windows PNG / Android `PixelCopy` 0ms 当前屏截图），渲染采用 `FilterQuality.High` + `ContentScale.Fit` 不裁切；卡片自动按目标显示器真实长宽比区分竖屏修长框与横屏宽屏框并标注 `竖屏 / 横屏`，同步适配手机竖屏与横屏视口。
- **全屏跟手 CoverFlow 滑动交互（展开态 & 收起态双入口）**：收起态微胶囊（3s 自动隐身、长按 450ms 任意边缘吸附、侧边防系统返回冲突）与**展开态底部工具栏**均支持直接**上滑呼出全屏预览**、1:1 跟手左右选屏（动态边距可达性保证单手一次滑遍全部屏幕）、松手无黑屏过渡切换，滑回底部取消区安全取消且不误触按键。
- **20ms 级热待机秒切与零黑屏过渡**：macOS `CapturePipeline` 与 Windows `CaptureControl` 新增 30s 热暂停宽限窗口与单调 `(gop_id, frame_id)` 保护；Android 切换时先绑定 Surface 再恢复推流并叠加静态预览过渡帧，彻底消除切换黑屏与多余关键帧爆发。
- **多主机同时在线（最多 4 台）**：macOS `VelaViewerSessionPool`（顶部主机标签栏、`+` 并行建连、`⌘1..⌘4` / `⌃Tab`）与 Android `MultiHostSessionHub` 支持同时保持多台 Mac/Windows 在线，后台主机零 GPU/零带宽/零音频冲突。

#### 全端显示模式自由切换 & 跨屏方向自动适配
- **虚拟副屏 ↔ 实体主屏 / 多物理屏自由热切**：PC/Mac 默认直控主屏、手机/平板默认虚拟副屏，按主机持久化记忆；切离虚拟屏自动还窗并销毁虚拟屏（零幽灵副屏残留），切换实体屏绝不篡改物理分辨率/DPI。
- **实体屏旋转后切回虚拟屏自动适配**：Android 按主机独立追踪 `VirtualDisplayOrientationSpec`，在实体屏或另一台主机旋转手机后切回 `"virtual"` 时，先序发送 `SetOrientation` 再发 `DisplayTargetControl("virtual")`，虚拟屏一步以当前横竖屏分辨率成型（同时覆盖取消方向锁定与多主机切回场景）。

#### macOS 原生平滑切桌面（兼容 macOS 14–27+）& 桌面互控升级
- **原生 DockSwipe 手势切桌面（含流畅过渡动画）**：新增 `MacOSSpaceSwitcher`，放弃会被新版 macOS 忽略且污染 `.hidSystemState` 的合成键盘 `⌃←/⌃→`，改用 `.cgSessionEventTap` 原生 WindowServer DockSwipe 手势（macOS 27+ 自动附加 IOHID fluid-touch 队列属性 `tag 4205` 与伴随事件、读取自然滚动方向，macOS 14–26 走经典路径），内置 `SLSCopyManagedDisplaySpaces` 首尾桌面防越界护栏并保留原生平滑滑动动画；同步加固 Windows `Ctrl+Win+←/→` 分段时序与 Android 发送前指针刷写。
- **macOS Desktop Viewer 全面升级**：零拷贝 `VTDecompressionSession` + `IOSurface` 硬件解码、32 帧视频重排窗口、`VelaViewerDisplayPlanner` Retina HiDPI 自适应、原生全屏与悬浮控制栏、已保存主机、Bonjour 自动发现、AudioToolbox 音频与远程硬件光标。
- **Windows 虚拟屏任务栏自动拉窗 & 跨 DPI 精准还窗**：虚拟屏下点击底部任务栏或 `Alt+Tab` 自动拉取主屏窗口，断开时完整恢复原显示器位置、最大化状态与跨 DPI 尺寸。

#### Android 精简「更多」菜单
- **控制中心风格分层重构**：首屏聚焦连接状态卡（单主机合并 `+ 多主机` 入口）、显示目标胶囊、单行高频快捷磁贴（声音 / 方向锁 / 发文件 / 窗口归位）与断开按钮，单屏免滚动操作；将刷新率、色彩画质、副屏位置（实体屏自动隐藏）、本地光标、键位互换、性能遥测与 AX 焦点检查折叠进默认收起的「高级设置」并提供实时单行摘要。

---

## [0.6.0-rc.1] - 2026-12-11

> **多主机同时在线热切换、全端显示模式自由切换（虚拟副屏 ↔ 实体主屏/多物理屏）与手机端隐形微胶囊手势中枢（预发布候选版）**——全面打通 PC/Mac 与手机/平板的多设备工作流：同时保持 Mac 与 Windows 在线并毫秒级热切换，全端支持虚拟副屏与实体显示器热切换且不篡改物理屏分辨率，手机端收起工具栏升级为自动隐身、任意边缘可拖动、支持按住上滑预览松手秒切的微胶囊中枢。

### Added & Changed

#### Core Protocol（向后兼容 v0.5 的 v0.6 扩展）
- **新增 3 个尾部控制消息（Discriminants `38` / `39` / `40`）**：`HostDisplaysUpdate`（宿主机上报可用虚拟屏与实体显示器列表）、`DisplayTargetControl`（`"virtual"` / `"primary"` / `"physical:<id>"` 实时切换）、`VideoStreamControl { paused }`（多主机后台热待机零功耗暂停/恢复），并补齐跨 Rust / Swift / Kotlin / Windows 37 条黄金测试向量。

#### 全端显示模式自由切换（虚拟副屏 ↔ 实体主屏 / 多物理屏）
- **智能默认 + 按主机记忆**：PC/Mac 桌面端首次连接默认「直控主屏」、手机/平板默认「虚拟副屏」，任意端切过后按主机永久记忆（`WorkspaceProfileStore` / `VelaSavedHostsStore` / `VelaHostStore`），重连零闪屏直入目标显示器。
- **macOS & Windows 宿主机热切换安全边界**：支持会话内不断线切换虚拟副屏、物理主屏或副屏 2；离开虚拟副屏时先停止采集、自动还窗再销毁虚拟屏（零幽灵副屏残留），切换至实体显示器时绝不篡改物理屏分辨率或 DPI。

#### 多主机同时在线 + 热待机毫秒级切换（Mac 桌面端 & Android 手机/平板）
- **热待机零功耗架构**：macOS 桌面端新增 `VelaViewerSessionPool`、Android 端新增 `MultiHostSessionHub`（最多同时在线 4 台主机，单活跃渲染面/单音频播放独占隔离）。后台主机保持 mTLS 1.3 QUIC 连接与心跳并自动暂停编码（`0` GPU / `0` 带宽 / `0` 音频冲突），切换时即时绑定渲染面并触发新鲜 IDR 关键帧（兼容 `v0.5` 旧宿主机不发新消息）。
- **双端快捷切机入口**：macOS 桌面端新增顶部已连主机标签栏、`+` 并行连新主机面板与 `⌘1..⌘4` / `⌃Tab` 快捷键；Android 端新增「更多」抽屉多机管理、`+ 连接其他主机` 以及微胶囊上滑速切预览条，前台通知实时显示当前主机与待机台数。

#### Android 手机端工具栏微胶囊重构
- **自动隐身休眠 & 任意边缘拖动停靠**：收起后 3 秒自动淡化为 `26%` 透明度极细条；长按 `450ms` 进入拖动模式并自动吸附至底/顶/左/右安全区（侧边自动启用 `systemGestureExclusion` 避免与 Android 10+ 侧滑返回冲突，横竖屏分别记忆停靠位置），与 `VelaVideoSurfaceSlot` 严格隔离零视频层重组。
- **纯正四态无冲突手势**：轻点展开工具栏；沿边左右轻扫保持切换远端虚拟桌面（Spaces）；**按住微胶囊向屏幕内侧上滑弹出「主机 + 屏幕」悬浮预览条，不松手左右滑选并伴随触觉反馈，松手瞬间完成切换**（滑回边缘松手取消）。

---

## [0.5.1-rc.1] - 2026-12-11

> **macOS 桌面客户端全面升级 & Windows 虚拟屏任务栏自动拉窗（预发布候选版）**——重构 macOS 桌面互控视频解码与 HiDPI 显示规划管线，补齐原生全屏、已保存主机、Bonjour 发现、低延迟音频与硬件光标；Windows 虚拟屏新增点击底部任务栏自动拉取主屏窗口并在断开时精准还原。

### Added & Changed

#### macOS Desktop Viewer（Mac ↔ Windows / Mac 互控全面升级）
- **零拷贝 `VTDecompressionSession` + `IOSurface` 硬件解码管线**：新增 `VelaAnnexBParser`、`VelaHardwareVideoDecoder` 与 `VelaViewerMediaPipeline`，以直接 `VTDecompressionSession` 硬解替代压缩层缓冲，加入严格 `(gopId, frameId)` 连续性保护、同步解码错误自动关键帧恢复与 `32BGRA`/`P010` 零拷贝 `IOSurface` 上屏，彻底消除跨 Tailscale/广域网高延迟链路下的 `-12909` 掉帧卡顿；同时在 `core/vela-transport` 将视频重排窗口提升至 `32` 帧。
- **Mac 匹配 Retina HiDPI 规划 & 刷新率自适应**：新增 `VelaViewerDisplayPlanner`，自动按本机屏幕逻辑点数与 Retina 缩放请求匹配分辨率（如 Windows 虚拟屏 `3840×2160 @ 200%`），内置 `1x ↔ 2x` 陈旧工作区缩放档案自纠与 WAN 60Hz / LAN 120Hz 刷新率推荐。
- **原生全屏、已保存主机、音频与桌面级交互**：新增原生 macOS 全屏与悬浮控制栏、`.regular`/`.accessory` 激活策略生命周期、`VelaSavedHostsStore`（`0600` 持久化保存常用主机）、`VelaBonjourBrowser` 局域网 `_vela._udp.` 自动发现、`VelaViewerAudioPlayer`（AudioToolbox Opus/PCM16 低延迟播放）、双向剪贴板同步、硬件平面远程 `NSCursor` 以及 8ms 指针合并与 Command 快捷键转发。

#### Windows Host（虚拟屏多窗体验升级）
- **点击任务栏自动拉取主屏窗口**：在虚拟屏模式下点击底部任务栏（或 `Alt+Tab` 切换）激活物理主屏上原本打开的应用窗口时，自动拉取至当前虚拟屏（基于 `GetForegroundWindow` + `GA_ROOTOWNER`，仅在远程输入活跃且物理键鼠空闲时生效，自动排除托盘/开始菜单/Vela 自身窗口）；支持超过 `8px` 拖拽防误拉回与手动「送回主屏」抑制。
- **断开自动精准还原（修复最大化与跨 DPI 缩水）**：断开会话时自动将所有拉取窗口还原回原物理显示器、原始位置与最大化状态；修复 Win32 最大化窗口未先 `SW_RESTORE` 无法跨屏移动的问题，并通过两次 `SetWindowPos` 解决跨 DPI（如 `200% → 100%/125%`）`WM_DPICHANGED` 导致的窗口尺寸缩小。

---

## [0.5.0] - 2026-12-10

> **全栈安全、性能与体验大跃升（macOS 15+ Apple Silicon · Windows 11/10 x64 · Android 10+ arm64）**——落地真正双向 Ed25519 mTLS 1.3 认证、三端 Ed25519 签名国内加速更新源（直连 GitHub → jsDelivr CDN → 镜像代理三层回退）、macOS 本地持久签名与免重授 TCC 权限、QUIC 数据报 + ABR 2.0 + BBR3、Windows NVENC Studio-Range 零闪烁与 10-bit HDR PQ 230+ fps 零拷贝编码、Android 原生 AAudio 低延迟无卡顿音频 + `baseline.prof` + 丝滑双指滚屏/键盘智能上推、macOS 桌面互控 Viewer 与 Vela Design Language 2.0 四端视觉统一。

### Added & Changed

#### Security & Trust / 安全与零信任边界
- **双向 Ed25519 mTLS 1.3 与配对码轮换**：TLS 1.3 握手校验客户端 Ed25519 证书，Stream 0 通过 `AuthorizedClientsStore` 白名单与 CSPRNG 一次性 `Hello.pairing_token` 执行准入控制（未授权连接以 QUIC `401` 拒绝），支持一键轮换配对令牌；文件传输授权默认 fail-closed，全端强制核验 `FileOffer` 与 SHA-256。
- **加固远程解锁与系统服务隔离**：`core/vela-rfb` 约束 Apple DH 模数上界（`128–4096-bit`）并支持多屏 5K/6K HiDPI 锁屏流式降采样解码（消除 >64 MiB 矩形解码报错）；Windows `VelaHostService` 落地 `%ProgramFiles%\Vela` `LocalSystem` 隔离、`service-state.json` 按当前交互用户 SID 精确受保护 DACL、服务启动后动态刷新 LAN/Tailscale IP 与配置、`LoadLibraryExW` 安全加载与 `v0.3 -> v0.5` 服务平滑升级。
- **三端 Ed25519 签名国内加速更新 & macOS 本地持久签名**：新增离线 Ed25519 签名的 `update-feed` 源与三层回退（直连 GitHub → jsDelivr CDN → 签名 `mirrors.json` 代理），CDN/镜像强制 fail-closed Ed25519 + SHA-256 校验与逐跳重定向域名锁定；macOS 新增 `scripts/setup-local-signing.sh` 本地持久证书签名并在原位更新后自动重签以保留辅助功能/录屏 TCC 权限；Android ProGuard/R8 严格保留 `VelaRfbCallback` 与原生 `VelaNativeAudio` 回调符号。

#### Performance / 极致低延迟与高帧率管线
- **QUIC Datagrams + ABR 2.0 + BBR3**：高频指针/滚轮/手写笔（`0x05 FastInputDatagram`）与 120Hz 光标（`0x06 CursorPositionDatagram`）走 QUIC 不可靠数据报零队头阻塞直达；三端 ABR 2.0 融合 250ms 丢包/拥塞反馈、滑动窗口 `min-RTT` 与直连/`iroh` P2P BBR3，配合 `0ms` 可抛弃帧跳过 + 动态 RTT 缩放重排缓冲、严格流优先级隔离（文件传输不饿死实时画面）与 macOS `MaxFrameDelayCount=0` + `DataRateLimits`。
- **Windows 3 槽 GPU 环、零闪烁色彩校准与真 10-bit HDR PQ**：DXGI/WGC + NVENC/MF 升级 3 槽无锁 GPU 环形缓冲与同卡 LUID 编码器匹配（双显卡/会话满载自动回退），统一 BT.709 Studio-Range (`16-235`) 色彩矩阵彻底消除静/动态亮暗闪烁，新增 HLSL `FP16 scRGB → 10-bit HDR PQ (BT.2020)` 硬件转换（实测 **230+ fps**）与真实色彩空间协商、WASAPI 音频热插拔自动恢复及高精度 120Hz `HighResPacer`。
- **Android 原生 AAudio、NDK 零闪烁解渲染与体积瘦身**：新增 `dlopen("libaaudio.so")` 原生低延迟音频输出（支持 `PCM_FLOAT`、40ms 预缓冲、120ms 延迟封顶与蓝牙热切换重连）、20ms 精准抖动缓冲、CURATED `baseline.prof` 启动/解码预编译、`VelaVideoSurfaceSlot` 零重组隔离、NDK Surface 同步切换防 `-EBUSY` 降级与 `thin-LTO` + `opt-level = "s"` FFI 动态库瘦身。

#### Experience & Aesthetics / 视觉与交互质感
- **Vela Design Language 2.0 四端视觉统一**：确立唯一规范 [docs/brand/design-tokens.json](docs/brand/design-tokens.json)（Abyssal Teal 深海青、Light Warm-Paper / Dark Editorial `#1C1C1F` / Session OLED `#000000`），所有文字/表面对比度满足 WCAG AA ≥ 4.6:1（自动脚本校验），Windows 新增原生深色标题栏与高 DPI/小屏自适应窗口尺寸。
- **Android 10 (API 29) 支持与旗舰触控/输入体验**：`minSdk` 下探至 API 29（Android 10+）并同步 NDK `android29-clang`；重构双指滚屏分类器消除手势死区、补齐 `Began`/`Ended` 惯性阶段并避免触控板模式下滚屏瞬移光标；重构顶层窗口 IME Inset 监听与触控板焦点追踪，实现键盘弹出时平滑智能上推画面；支持 `requestPointerCapture()` 硬件鼠标与 150ms 防误触掌托抑制。
- **按设备工作区档案与端到端遥测 HUD**：新增 `WorkspaceProfileStore` 记住每台设备的分辨率/缩放/拼屏偏好，以及默认零开销、按需开启的 Glass-to-Glass `SessionTelemetry` 遥测浮窗；官网新增浅/深色实机界面展厅与 `<canvas>` 4:2:0 vs 250ms 4:4:4 交互式锐度对比。

#### Architecture & Ecosystem / 架构与跨端生态
- **共享领域核与模块化重构**：抽取跨平台共享 `core/vela-domain`（SemVer、更新清单验签、文件名净化、剪贴板去重环）；Windows `capture/` / `session/` 与 Android `SessionStateStore` / `SessionDockBar` / `SessionOverlays` 彻底解耦。
- **macOS 桌面互控 Viewer & 预留音频上行协议**：macOS 新增 Desktop-to-Desktop Viewer 与面向 iPadOS 的 `VelaClientBridge`，并在协议层预留低延迟客户端音频上行通道（`0x08`）。
- **跨语言黄金向量与混沌测试**：新增 34 条跨 Rust / Swift / Kotlin 共享 `golden_control_vectors.json` 协议一致性测试及传输层混沌/模糊回归套件。

---

## [0.3.0] - 2026-12-08

> **首个三端全原生正式版（macOS 15+ Apple Silicon · Windows 11/10 x64 · Android 11+ arm64）**——Windows 原生宿主正式 GA，与 macOS 实现虚拟副屏、120Hz、10-bit HEVC、静止 4:4:4 锐化、系统服务锁屏解锁体验对齐，并同步上线 Vela 官网与开源治理规范。

### Added

#### Windows 11/10 原生宿主正式发布（Pure Rust Win32 Host GA）
- **三级自适应硬件采集与 10-bit HEVC 编码**：新增 `WGC → 零拷贝 DXGI Desktop Duplication (IDXGIOutput1) → GDI` 三级自适应采集管线，搭配 `NVENC` / Media Foundation 8-bit & 10-bit (`P010`) HEVC 硬件编码（支持安全回落 NV12）、WASAPI 系统音频回传与 `250ms` 静止无损 4:4:4 PNG 静态帧（`StillFrame`），局域网实测 **1.20 ms RTT / 120 FPS**。
- **动态虚拟副屏与横竖屏秒切**：自动探测并驱动 **Virtual Display Driver (`MTT VDD`)** / **SudoVDA** / **Parsec VDD**，支持按客户端分辨率/方向/120Hz 动态模式切换、CCD DPI 缩放、左右/角点排布、主屏防误改保护与 RAII `Drop` 自动恢复；旋转切换时先释放 DXGI 句柄再执行动态模式切换并 80ms 快速重连，告别卡顿延迟。
- **`VelaHostService`（`LocalSystem` 系统服务）与远程锁屏解锁**：新增 `--service` / `--install-service` / `--uninstall-service` / `--session-agent` 及共享 `%ProgramData%\Vela` 证书状态目录；原生配置 `SoftwareSASGeneration=3`、动态调用 `sas.dll` `SendSAS` 切入 `WinSta0\Winlogon` 安全桌面，并以硬件扫描码（`VkKeyScanW` + `MapVirtualKeyW`）可靠输入 PIN/密码解锁及操控 UAC 管理员窗口。
- **Windows 桌面生产力细节与品牌图标**：新增 `ActiveAppWatcher`（识别 21 款 Windows 终端/IDE）、80ms 熔断 UIA `EditableFocusProber`、1.5s `GetLastInputInfo` 焦点仲裁、32×32 真应用图标与 `PrintWindow` 实时窗口缩略图；生成 7 尺寸官方 `windows/assets/vela.ico` 并通过 `windows/build.rs` 嵌入主程序、系统托盘、窗口标题栏与 Inno Setup 安装向导。

#### 跨平台体验打磨与 Android 多主机升级
- **Android 多主机管理与 OS 感知配对**：新增 `VelaHostStore` 支持同时保存并秒切多台 Mac 与 Windows 主机，二维码新增 `"os"` 标识并在锁屏界面自动路由至 Mac Apple RFB 或 Windows `VelaHostService` 原生解锁条（支持硬件级 `AndroidKeyStore` + `BiometricPrompt` 刷指纹自动填充解锁）。
- **Mac & Windows 锁屏解锁高可靠增强**：macOS 端新增 30s `PreventUserIdleDisplaySleep` 唤醒保活与 `vela-rfb` 非黑屏首帧等待、`Shift_L` 唤醒、修饰键释放及 `Cmd+A`+`Backspace` 残余清理；Windows 端新增锁屏幕布自动唤醒与硬件扫描码逐键直输；Android 端新增 5.5s 超时重试与一键自触发指纹验证。
- **跨 OS 新窗口智能跟随 & 精准光标缩放**：远端最近 4s 有操作且物理 HID 空闲 `>= 1.5s` 时，Mac 与 Windows 新打开窗口自动迁移至当前活跃虚拟副屏；修复 Windows 虚拟屏登录初期光标卡在主屏与 64–96px 过大问题（首连接自动归位虚拟屏 + Android 端统一 ~20dp 逻辑缩放）。
- **Android 防误触返回与抽屉关闭优化**：新增 `SessionBackGuard` 接入系统 `onBackPressedDispatcher`，在会话内按返回键优先收起「更多 (`...`)」抽屉、窗口全览抽屉与弹窗，无浮层时需 2 秒内连续按两次返回才断开连接。

#### 官网上线、CI/Release 升级与开源治理
- **Vela 官方网站与 15 秒概念短片**：新增双语（中/英）+ 浅深色自适应静态官网（`site/`）与 `.github/workflows/pages.yml` 自动部署至 `https://surfire.github.io/Vela/`，首页嵌入 15 秒折纸定格概念短片预览与三端直链下载。
- **三平台自动化发版与社区规范**：开启 `.github/workflows/release.yml` 在 `v*` 标签推送时默认并发构建 **macOS + Windows + Android** 三端全套安装包与合并 `SHA256SUMS.txt`；新增 `README.en.md`、`SECURITY.md`、`CONTRIBUTING.md`、`THIRD_PARTY.md`、`docs/RELEASING.md`、Issue/PR 模板与 `CODEOWNERS`。

---

## [0.3.0-rc.1] - 2026-12-08

> 首个可公开下载与实机验证的预发布版本（macOS 15+ Apple Silicon Host + Android 11+ arm64 Client；Windows 原生 Host 正在推进硬件推流与实机验证，将于后续版本正式随包发布）。

### Added

#### v0.3 极致流畅与专业输入升级 / Ultra-Fluid 120Hz & Pro Input
- **真 120Hz 虚拟副屏与全链路低延迟 / True 120Hz Virtual Display & End-to-End Low Latency**：macOS `CGVirtualDisplay` 以 `120Hz + refreshDeadline=1/120` 创建，打通 `ScreenCaptureKit` 120fps（`8.33ms`）采集；Android 侧新增基于 `dlopen` 的零 GC NDK `AMediaCodec` 硬件解码器（开启 Qualcomm OMX 低延迟属性并基于单调时钟 `releaseOutputBufferAtTime` 零抖动上屏，异常自动无感回落至 Kotlin 解码路径）。
- **QUIC BBR 与严格帧序调度 / QUIC BBR & Frame-Priority Transport**：启用 `quinn` BBR 拥塞控制，单帧视频流按递减优先级调度（音频/光标/快输入最高优先级），配合 16 帧重排缓冲与参考帧保护队列，支持最高 50 Mbps / 120fps；原生局域网 UDP 直连优先（`t=0ms`），自动补位 `adb reverse` USB 有线直连隧道（`127.0.0.1:47891`）。
- **平板 1:1 点对点锐利渲染与自由拼屏 / 1:1 Native Tablet Sharpness & Side-by-Side Placement**：平板默认匹配物理屏幕像素并支持左右无缝跨屏拼接（右侧默认、左侧或 1px 角点隔离可随时切换），断开会话即刻回收虚拟屏，空闲零幽灵副屏残留。
- **120Hz 独立本地光标与手写笔支持 / Local Cursor Overlay & Stylus Input**：新增二进制低延迟输入通道（`0x05`）与 120Hz 增量光标通道（`0x06`，FNV-1a 形状去重 + 32 槽 LRU 缓存）；支持 Android `TOOL_TYPE_STYLUS` 压感、倾角、悬停、侧键与橡皮擦映射为 macOS 原生 `.tabletPoint` 事件。
- **渐进式画质与控制面板 / Progressive Display Controls**：支持 60Hz/90Hz/120Hz 刷新率档位、HEVC 8-bit/10-bit/4:4:4 色彩模式选择（120Hz 自动均衡 8-bit 保稳帧）、本地光标开关与副屏位置实时切换。

#### v0.2 全链路互联与体验闭环 / P2P, Audio, Files & Clipboard
- **iroh P2P 公网打洞与自动竞速 / iroh P2P NAT Traversal**：支持局域网 UDP、Tailscale、USB 桥接与 iroh P2P 多路 Happy Eyeballs 竞速建连。
- **实时音频、双向剪贴板与文件互传 / Audio, Clipboard & File Transfer**：macOS 系统音频低延迟回传、SHA-256 防回环双向文本/图片剪贴板同步，以及基于 QUIC 流的 SHA-256 校验文件传输。

#### Core Protocol & Transport (Rust Workspace)
- **QUIC Stream-per-Frame 传输核 / Transport Core (`vela-transport`, `vela-protocol`)**: 基于 `quinn` 实现单帧独立流传输，强制 `max_udp_payload_size <= 1120` 字节以穿透 5G IPv6、FlClash TUN 与 Tailscale 1280B MTU；内置 `gop_id` 纪元围栏、ABR 自适应码率与 Happy Eyeballs 并发连通。
- **零信任 mTLS 1.3 配对 / Zero-Trust mTLS 1.3 Pairing**: 基于 `rcgen` / `rustls` 的双向证书认证与二维码/配对码握手，统一 C/JNI FFI (`vela-ffi`)，Android 端支持 16KB 页对齐 `arm64-v8a` 动态库。
- **Apple Screen Sharing 应急解锁后端 / RFB Remote Unlock (`vela-rfb`)**: 支持 RFB 3.8 / 3.889 Type 30 Diffie-Hellman 加密认证，可在 Mac 锁屏时远程解锁并在解锁后以零 CPU 暂停保活避免 `screensharingd` 复锁。

#### macOS Host (`macos/`)
- **无打扰 HiDPI 虚拟副屏 / Non-Intrusive HiDPI Virtual Display**: 会话级懒回收 2x HiDPI `CGVirtualDisplay`（1px 对角角点拼接防物理鼠标误入）+ `ScreenCaptureKit` 整副屏采集 + `VideoToolbox` HEVC 硬件编码；支持横竖屏同 `displayID` 原位切换与自动重排窗口。
- **单席位焦点仲裁与窗口调度 / Single-Seat Arbitration & Window Management**: 基于内核 HID 空闲遥测自动切换语义控制与直接控制；支持单次精准窗口拉入/归还（兼容 Qt/微信等 1x/2x 跨屏与平铺窗口）、断开自动归还与 Mission Control 窗口缩略图。
- **中文/国产输入法三级直注管线 / 3-Tier CJK IME Pipeline**: `AXSelectedText` → `CGEventKeyboardSetUnicodeString` → `TransientType` 原子剪贴板，零剪贴板污染、支持 Emoji 与终端 Bracketed Paste。

#### Android Client (`android/`)
- **零拷贝硬解与 4:4:4 静止锐化 / Zero-Copy Decode & Crisp Still Overlay**: 异步 `MediaCodec -> SurfaceView` 零拷贝渲染 + 静止 250ms 无损 WebP 4:4:4 高清叠层；内置自适应显示档位与 Mission Control 网格切换器。
- **原生手势、快捷栏与输入法桥接 / Native Gestures, Dock & IME Bridge**: 支持 120Hz 触摸板/直触模式、原生拖拽/选词、长按右键、自定义快捷键编辑器、哨兵缓冲 IME 桥接与折叠底部工具栏。
- **品牌视觉与锁屏引导 / Brand Identity & Lock-Screen Unlock UI**: 新增 Vela 折纸翼帆 Logo（macOS `.icns` / 菜单栏图标与 Android 自适应图标）以及锁屏远程解锁覆盖层。

#### Packaging, CI & Release Engineering
- **跨平台发布打包脚本 / Release Packaging Scripts**: 新增 `scripts/package-macos-release.sh`（DMG、确定性 ZIP、更新清单 JSON、可选 Developer ID 签名/公证/CMS 与 `SHA256SUMS.txt`）与 `scripts/package-android-release.sh`（APK、可选 `apksigner` 签名、更新清单 JSON 与 `SHA256SUMS.txt`）。
- **自动化验证与发布流水线 / CI & Release Workflows**: 新增 `.github/workflows/ci.yml`（Rust、macOS、Android 三路并行验证）、`.github/workflows/release.yml`（双端构建、合并校验和、GitHub Release 自动发布与可选 Homebrew Tap 同步）、`scripts/check-version-sync.py` 与 `scripts/privacy-scan.sh`。
