# Vela 项目工程交接与演进记录（历史快照 · M0–v0.3.0）

> [!NOTE]
> **历史演进快照说明**：本文档归档记录了 Vela 从 M0 到 v0.3.0 阶段的关键决策、真机排障与里程碑交接上下文。如需查阅最新的线上三端架构（含 Direct QUIC 默认 ECDSA P-256 自签主机证书与 SHA-256 TOFU/pinning + Ed25519 客户端身份、`iroh` P2P Ed25519 `EndpointId` 鉴权与启用认证时的 Stream 0 `AuthorizedClientsStore` 准入校验、QUIC Datagrams `0x05`/`0x06`、ABR 2.0 + BBR3、NDK Zero-GC、Windows 3 槽环与设计规范）以及版本变更，请以 **[docs/ARCHITECTURE.md](ARCHITECTURE.md)** 与 **[CHANGELOG.md](../CHANGELOG.md)** 为准。

> **快照归档时间**：2026-12-08（v0.3.0 三端正式版基线）
> **项目路径**：`<workspace>/Vela`（`main` 分支）
> **开源协议**：MIT License（Copyright 2026 Surfire）
> **官网主页**：<https://surfire.github.io/Vela/>
> **必读配套文档**：[AGENTS.md](../AGENTS.md) · [docs/ARCHITECTURE.md](ARCHITECTURE.md) · [docs/RELEASING.md](RELEASING.md) · [README.md](../README.md)

---

## 1. 项目愿景与产品北极星

**Vela** 是一款面向 **Mac 多屏重度用户** 的非侵入式 Android → macOS 远程桌面（MIT 开源），核心定位是**取长补短，超越现有 Mirra / Sunshine / RustDesk 的体验短板**：

1. **不黑屏、不锁屏、最小打扰**：告别 Apple Screen Sharing 高性能虚拟屏同账户强制黑屏/断连锁屏的限制；Mac 实体显示器全程正常亮屏使用。
2. **手机横屏 / 竖屏原生比例无缝适配**：同一块 HiDPI 虚拟副屏在同 `displayID` 上原位切换竖屏与横屏，无需销毁重建，并自动重排拉入窗口。
3. **国产/中文 Android 输入法 100% 兼容**：解决 Mirra 及传统 VNC 在微信输入法 / 搜狗 / 百度 / vivo Jovi / Gboard 下吞字、拼音组字失效、空缓冲退格失效及污染 Mac 剪贴板的痛点。
4. **脱离外接键鼠依然丝滑（移动端原生交互）**：窗口拉取/归位 + 单入口可折叠底部交互坞 + 惯性触控板 + 按需 AX 语义直读 + 终端安全语音预览胶囊。
5. **跨网透明直通**：基于共享 Rust QUIC 核，不依赖死板的 `100.64.0.0/10` VPN 网卡检测，原生兼容局域网、官方 Tailscale、**FlClash / mihomo 内置 Tailscale TUN**、WireGuard、IPv6。
6. **后续兼容免装上位端（M3）**：统一双层渲染呈现器 `FrameSurfacePresenter` 已预留 `BitmapOverlay` 层，M3 阶段可直接挂接 Apple RFB 3.889 标准加密后端救急使用。

---

## 2. 已定型的架构决策与红线（经 Gemini 4 Carbon + MIT Axiomatic Design 双审，严禁走回头路）

在进入 M0.5/M1 迭代前，以下 **8 条底线已由外部可行性评审（Gemini 4 Carbon）与 MIT Axiomatic Design 审核敲定**，切勿推翻重蹈覆辙：

1. **诚实遵守 macOS Single-Seat 模型**：macOS WindowServer 全局只有一个硬件光标、一个 Frontmost App、每个 App 一个 Key Window。**禁止虚标“任意 App 后台零焦点鼠标点击”**。控制面严格锚定内核 HID 空闲遥测（`CGEventSource.secondsSinceLastEventType(.hidSystemState, ...)`）：
   * Mac 物理键鼠空闲 `>= 1.5s` → 直接操控副屏目标窗口；
   * Mac 物理键鼠活跃 `< 1.5s` → 默认仅尝试 Mode A（80ms 熔断单点 `AXPress`），若控件不支持则向手机发 `FocusRequiredNotice`，经用户确认后执行 `<35ms` 借还焦点（且仅在物理鼠标未移动时归还）。
2. **严禁常驻全量 `AXObserver` 或强开 Electron `AXManualAccessibility`**：会导致 VS Code/Chrome 内存暴涨 200~500MB 与主屏掉帧。所有 AX 查询必须按需单点执行，放入独立串行队列 `app.vela.ax.serial` 并强制 `AXUIElementSetMessagingTimeout(..., 0.08)`（80ms 熔断），文本读取硬截断 16KB 防止拷贝多 MB 终端 scrollback。
3. **主工作区坚持「会话级懒回收 HiDPI `CGVirtualDisplay` + 整副屏 `ScreenCaptureKit` 采集」**：
   * 放弃 `SCContentFilter(desktopIndependentWindow:)` 作为默认交互路径（它会漏抓所有右键菜单、代码补全浮窗、Popover 与跨进程 `openAndSavePanelService`）。
   * 虚拟副屏在首次连接时创建，1px 对角线角点拼接主屏防物理鼠标误滑入，断开后保活 10 分钟懒回收并在回收前归位所有拉入窗口。
   * **本机 macOS 27.0.1 实测结论**：单个 `CGVirtualDisplay` 的初始 EDID 不会同时暴露旋转后的模式，切换横竖屏需保留 `VelaVirtualDisplayShim.m` 中的 `selectDisplayMode` → `applySettings:` 同 `displayID` 原位降级路径（已实测 `same=true` 成功切换 `1248×2800 @2x` ↔ `2800×1248 @2x`）。
4. **视频传输严禁改回 QUIC Unreliable Datagram**：1% 丢包下会引发 150 包 IDR 关键帧雪崩。必须坚持 **QUIC Stream-per-Frame** + **遵守 RFC 9000 `1200B` 最小 QUIC UDP 载荷下限并关闭 PMTU 探测**（早期草案曾尝试 1120B，后于 v0.6.1 严格对齐 RFC 9000 §14 与 `quinn-proto`/`noq-proto` 的 `>=1200B` 地板；若双层 TUN 有效内层载荷低于 1200B 请走 USB / 直连 IPv6 / `iroh` 中继，详见 `docs/ARCHITECTURE.md`）+ **`gop_id` 纪元护栏**（仅可 `reset` 标记为 `is_disposable` 的非参考帧；参考帧排队超时则触发新 `gop_id` IDR 并统一 reset 旧 GOP）。
5. **渲染层坚持「零拷贝硬解 + 锁屏/兼容 4:4:4 无损叠图」**：Android 硬件解码器普遍不支持 HEVC 4:4:4，软解必发烫。坚持 `VideoToolbox / NVENC HEVC → MediaCodec SurfaceView` 零拷贝直出（早期原型曾探索常规桌面静止 250ms 自动叠图，后于 v0.6.1 调整为解锁态统一高码率硬件 HEVC 零切层闪烁，而在 Winlogon 锁屏、Apple RFB 与非 NDK 兼容路径启用无损 4:4:4 `BitmapOverlay`），**绝不引入 FFmpeg 软解或手搓 YUV OpenGL Shader**。
6. **输入法坚持「哨兵缓冲 `InputConnection` + Mac 三级 Unicode 直注」**：Android 端绝不用 `TYPE_NULL`；Mac 端按 `AXSelectedText`（原生控件）→ `CGEventKeyboardSetUnicodeString`（每包 `<=20` UTF-16 码元，覆盖终端/Electron/Chrome 且零剪贴板污染）→ `org.nspasteboard.TransientType` 原子剪贴板（>100 字符大段粘贴）顺序执行。
7. **终端语音安全红线**：识别当前窗口为 Terminal / Ghostty / iTerm2 / IDE 时，物理级禁止自动追加 `\r`/`\n`，强制走 Android 语音预览胶囊由用户显式点 `[仅填入]` 或 `[填入并回车 ↵]`，多行粘贴包裹 Bracketed Paste `\x1b[200~...\x1b[201~`。
8. **移动端交互零冲突**：禁止左右屏幕边缘划入轮盘（撞 Android 返回手势）和三指滑动（撞 OriginOS/HyperOS/ColorOS 三指截屏）；坚持单一可折叠底部交互坞，不加多余悬浮球。

---

## 3. 当前代码结构与真实状态（严格区分 Verified / Built / Pending）

### 3.1 代码清单
```text
Vela/
├── LICENSE / README.md / AGENTS.md
├── docs/
│   ├── ARCHITECTURE.md                                # v2.2 架构设计定稿
│   └── HANDOFF.md                                     # 本交接文档
├── core/                                              # Rust Workspace (Edition 2024)
│   ├── Cargo.toml
│   ├── vela-protocol/src/lib.rs                       # 二进制视频/静止帧头 + postcard ControlMessage
│   ├── vela-transport/src/
│   │   ├── lib.rs                                     # quinn QUIC Server/Client, Happy Eyeballs, GOP-fenced Stream-per-Frame
│   │   ├── tls.rs                                     # 自签持久化证书 + SHA-256 指纹固定 / TOFU
│   │   └── abr.rs                                     # RTT 梯度自适应码率控制器
│   └── vela-ffi/
│       ├── include/vela_ffi.h                         # macOS Swift C-ABI 头文件
│       └── src/{lib.rs, android_jni.rs}               # C-ABI + Android JNI 桥接
├── macos/                                             # Swift 6 Package (macOS 15+)
│   ├── Package.swift
│   └── Sources/
│       ├── CVelaCore/{include/, VelaVirtualDisplayShim.m, lib/libvela_ffi.a}
│       ├── VelaHostCore/
│       │   ├── ProtocolCodec.swift                    # Rust serde_json 精确映射
│       │   ├── VirtualDisplayManager.swift            # 会话懒回收 + 1px 角点 + 横竖屏逻辑尺寸对齐
│       │   ├── CapturePipeline.swift                  # ScreenCaptureKit + VideoToolbox + 250ms Still PNG
│       │   ├── InputAndAXEngine.swift                 # HID 空闲门控 + 80ms AX + 三级 Unicode + 窗口拉取/归位
│       │   └── HostSessionController.swift            # Rust FFI 回调总控
│       └── VelaHostApp/main.swift                     # `vela-host` CLI 入口与 `--self-test`
├── android/                                           # Kotlin + Jetpack Compose + Material 3 (minSdk 30, targetSdk 36)
│   ├── gradlew / build.gradle.kts / settings.gradle.kts / local.properties
│   └── app/
│       ├── build.gradle.kts                           # arm64-v8a, R8 Release 仅 5.0 MB
│       └── src/main/
│           ├── jniLibs/arm64-v8a/libvela_ffi.so       # 3.2 MB stripped, 16KB 页对齐
│           └── java/app/vela/android/
│               ├── MainActivity.kt                    # 首页连接配置（本地持久化 LAN & Tailscale IP）
│               ├── SessionActivity.kt                 # 全屏会话 + 500ms 防抖横竖屏 + 底部交互坞 + 语音胶囊 + 窗口/AX 抽屉
│               ├── transport/VelaNativeClient.kt      # JNI 封装 + 协议构造器
│               ├── video/FrameSurfacePresenter.kt     # MediaCodec->SurfaceView + BitmapOverlay
│               └── input/{VelaImeBridge.kt, TouchpadGestureEngine.kt}
└── scripts/
    ├── build-rust-macos.sh
    └── build-rust-android.sh
```

### 3.2 当前验证矩阵（2026-12-08 Phase R1 · v0.1.0-rc.1 就绪基线）

| 模块 | 状态 | 实测证据 | 剩余验证缺口 |
| :--- | :---: | :--- | :--- |
| **Rust `core/`** | ✅ **Verified** | `cargo fmt --all --check` + `cargo clippy --workspace --locked --all-targets -- -D warnings` 全零告警；`cargo test --workspace` **11/11 通过**（含 `vela-protocol` 3、`vela-rfb` 3 含 4096-bit Apple DH 与 Zlib 解码、`vela-transport` 5 含真实 QUIC 回环/ABR/指纹校验） | — |
| **Rust 双端交叉产物** | ✅ **Built & Verified** | macOS `libvela_ffi.a`（`MACOSX_DEPLOYMENT_TARGET=15.0`）与 Android `arm64-v8a/libvela_ffi.so`（3.6 MB，16KB 页对齐） | — |
| **macOS `vela-host` / `VelaHost.app`** | ✅ **Verified（单测 + 渲染视觉验收 + 打包全绿）** | `swift test` **33/33 通过**、0 Swift 6 告警；全新 Editorial Warm-Paper/Warm-Dark 菜单栏 Popover + 3 栏独立设置/关于窗口（含 Lumen 爱心星星「用爱和 Gemini 打造」胶囊、`SMAppService` 开机自启、Bonjour `_vela._udp` 广播、`VelaUpdater` Stable/RC 更新器）已通过 `--render-ui-previews` 实拍 4 张 2x PNG 视觉复验；`VELA_ALLOW_UNSIGNED=1 scripts/package-macos-release.sh` 产出 `Vela-macos-arm64.dmg` (2.6 MB) + `.zip` (2.1 MB) + `vela-update-macos.json` 并通过 `SHA256SUMS.txt` 校验；此前 M1.5 + 微信 Qt6 首次丝滑拉取 + Apple RFB 远程解锁零回锁均已真机验证通过 | 全新 macOS 设置窗口与 `SMAppService` 开机自启待打包 `.app` 后在交互桌面实点确认 |
| **Android `Vela` APK** | ✅ **Built & Unit-Tested（R1 新特性待真机实测）** | `:app:testDebugUnitTest` **64/64 通过**（含 16 个新增 R1 测试：`VelaUpdateCheckerTest`、`VelaMdnsDiscoveryTest`、`VelaCredentialVaultTest`）；Release APK **6.7 MB**；`scripts/package-android-release.sh` 产出 `Vela-android-arm64.apk` + `vela-update-android.json` + `SHA256SUMS.txt`；此前 M1.5 + 窗口拖拽/长按右键 + 微信拉取 + Apple RFB 远程解锁零回锁均已真机验证通过 | ① 手机实机验证新 R1 特性（`BiometricPrompt` 硬件指纹/面容一键解锁、`NsdManager` 局域网发现 macOS Bonjour、`FileProvider` 更新安装、新爱心星星胶囊视觉）；② 接入真实 Android 平板完成 11"–13" 大屏实机验收 |
| **CI & Release 流水线** | ✅ **Built（待 Push 验证云端全绿）** | `.github/workflows/ci.yml`（Rust + macOS + Android 三并行任务）与 `.github/workflows/release.yml`（`v*` tag 自动构建 DMG/ZIP/APK + 更新清单 + 双语 Release Notes）+ `scripts/check-version-sync.py` + `scripts/privacy-scan.sh` 均已通过本机语法与干跑验证 | 推送 `main` 后验证 GitHub Actions 首次全绿；正式发版前可选配置 Android Release Keystore Secrets |

---

## 4. 本机开发环境与实测可用构建命令

当前开发机（Apple Silicon macOS 27.0.1 / Xcode 27.0 / Swift 6.4 / Rust 1.96.0）环境路径如下：
- **Rust**：`$HOME/.cargo/bin`（已装 `aarch64-apple-darwin`、`aarch64-linux-android`）
- **JDK**：`/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home`（系统默认 PATH 无 `java`，构建 Gradle 必须显式导出 `JAVA_HOME`）
- **Android SDK / NDK**：`$HOME/Library/Android/sdk`（`platforms/android-36`，`ndk/28.2.13676358`）
- **本机常用网络地址配置**（用于真机联调，按实际环境填写）：
  - Mac 局域网 IP：`<MAC_LAN_IP>`（如 `192.168.x.x`）
  - Mac Tailscale IP：`<MAC_TAILSCALE_IP>`（如 `100.x.y.z`）
  - 测试手机：Android 真机（OriginOS，支持 `FlClash` 内置 Tailscale TUN）

```bash
# 1. 运行 Rust 单元测试
PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path core/Cargo.toml --workspace

# 2. 重新编译 macOS + Android Rust 库
./scripts/build-rust-macos.sh
./scripts/build-rust-android.sh

# 3. 编译并自检 macOS Host（或直接启动监听 UDP 47890）
(cd macos && swift build && ./.build/debug/vela-host --self-test)
(cd macos && ./.build/debug/vela-host --port 47890)

# 4. 编译 Android Debug / Release APK
export JAVA_HOME="/opt/homebrew/opt/openjdk@17/libexec/openjdk.jdk/Contents/Home"
export ANDROID_HOME="$HOME/Library/Android/sdk"
(cd android && ./gradlew :app:assembleDebug)
(cd android && ./gradlew :app:assembleRelease)

# 5. 插上手机后一键安装
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
```

---

## 5. 已知技术细节与待打磨项（接手立刻注意）

1. **首次真机连入时的 `SurfaceView` 宽高比适配（高优先视觉打磨）**：
   * 当前 `SessionActivity.kt` 中 `SurfaceView` 使用 `MATCH_PARENT`，若手机实际安全区比例与 Mac 对齐到 8pt 后的虚拟屏比例有微小差异，需根据 `HelloAck` / `DisplayChanged` 下发的 `(display_width, display_height)` 动态计算精确 AspectRatio 容器（居中 FIT，杜绝画面轻微拉伸，并把触控归一化坐标严格映射到视频显示矩形而非整屏黑边！）。
2. **`build-rust-macos.sh` 链接版本警告**：
   * 当前 Rust 默认按 macOS 27.0 编译 `libvela_ffi.a`，SwiftPM 链接目标为 macOS 15.0 会打印 `ld: warning: object file was built for newer 'macOS' version (27.0)`。在 `build-rust-macos.sh` 加上 `export MACOSX_DEPLOYMENT_TARGET=15.0` 即可彻底消除。
3. **macOS `CapturePipeline` 静止图格式升级**：
   * 当前 M0 静止图使用系统原生 `ImageIO` PNG（超过 2MB 降级 Q96 JPEG），免除了额外依赖；后续可评测 `WebP` 编码（`kUTTypeWebP` / libwebp）以进一步将跨公网静止高清图体积压缩 60%+。
4. **macOS Host 形态演进**：
   * M0 为便于快速验证采用 CLI 进程 `vela-host`；M1 应打包成标准 `.app` Bundle（含菜单栏常驻图标、二维码配对弹窗、清晰的「屏幕录制 + 辅助功能」TCC 引导，方便 macOS TCC 持久化授权）。
5. **Android 侧权限与生命周期补齐**：
   * `RECORD_AUDIO` 运行时动态申请（点击语音按钮前如未授权应弹窗申请，否则 `SpeechRecognizer` 静默报错）；
   * 添加 `ForegroundService` 后台保活与断线自动重连状态机；
   * 补充 `VelaNativeClient` 回调里的 `DisplayChanged` / `ActiveAppChanged` 处理（驱动底部交互坞动态切换 Terminal / IDE / Browser 快捷键！）。
6. **Git 首次提交**：
   * 仓库目前仅 `git init -b main`，所有 M0 代码为未追踪状态，建议接手 PM 在完成一次全量检查或 M0.5 首次真机通车后做干净的初始提交。

---

## 6. 接手 PM 优先执行路线图（Action Queue）

### Phase M0.5 · 真机端到端通车（✅ 已于 2026-12-07 真机全绿通关）
- ✅ **双链路真机出图**：纯 LAN 与纯 FlClash Tailscale (`:47890`) 均实测 `1248×2560 @ 57fps` 硬解出图 + 250ms 静止无损叠图零跳变；Happy Eyeballs 固定 SHA-256 指纹竞速秒连。
- ✅ **精确比例与 0.0pt 直触对齐**：`VideoViewportRect` 单一真源同步 `SurfaceView` / `stillOverlay` / `TouchpadGestureEngine`，连续 3 点直触坐标误差实测 `0.0pt`。
- ✅ **竖屏 ↔ 横屏原位切换**：同 `displayID` 原位完成 `1248×2560 → 2768×1104 → 1248×2560` 无黑屏切换，双方向静止帧防串帧生效。
- ✅ **水杉输入法 + 三级 Unicode 注入**：实测 Tier 1 `AXSelectedText`（TextEdit）、Tier 2 `CGEventKeyboardSetUnicodeString`（Terminal 中英 + 跨 20 码元边界 Emoji + 多行）、Tier 3 `TransientType` 原子剪贴板（444 UTF-16 码元长文），剪贴板前后 SHA-256 完全一致（零污染）。
- ✅ **联调顺手根治的 4 个关键并发/内核缺陷**：
  1. `VelaServer::accept` 单次坏握手/竞速败者不再返回 `None` 杀死服务端监听；
  2. `vela-ffi` accept 循环改为每连接 `tokio::spawn`，死会话不再阻塞重连 20 秒且被顶替时不误触发 `CLIENT_DISCONNECTED`；
  3. `VelaNativeClient` 消除 `handle == 0L` 与 `onConnected -> sendHello` 的跨线程竞态；
  4. `InputAndAXEngine` 合成事件改用 `CGEventSource(stateID: .privateState)` + `.cgSessionEventTap`，彻底消除 Vela 点击重置 `.hidSystemState` 导致的 1.5s 连点自锁。

### Phase M1 · 沉浸式 OLED 体验、多屏生产力闭环与 macOS 菜单栏 App（✅ 已于 2026-12-07 完成主体落地与真机闭环）
- ✅ **沉浸式 OLED UI 重构**：纯黑 `#000000` 画布、100% 隐藏 Android 系统状态栏与导航栏（挖孔安全区保护 macOS 菜单栏）、14dp 圆角桌面画面、首页主机 Hero 预览卡（15s 节流自动保存桌面缩略图）、Liquid Glass 底部胶囊 + 独立圆形 `>` 收起键 + 窗口内 `ImmersiveOledSheet`（杜绝弹出系统栏）。
- ✅ **多屏真图标应用切换与可靠拉窗/归位**：`_AXUIElementGetWindow` 精准匹配同应用多窗口（如双 Antigravity 窗口）、shrink→move→re-size→raise 跨屏拉取、48×48 真 Mac 应用图标缓存推送、空副屏引导条、以及 **显式断开 0ms 立即归位（跨竖横屏防截断还原）+ 意外掉线 15s 宽限自动归位**。
- ✅ **自定义快捷键 + App-Aware 智能感知**：`ActiveAppChanged` 实时推送，`⌘Space`（适配 Lumen/Spotlight）置顶首位、固定右侧 `+ 自定义` 编辑器（65 键目录 + 修饰键持久化）+ 按应用自动附带终端/IDE/浏览器智能快捷键。
- ✅ **断线自动重连与后台保活**：`VelaSessionService` (`dataSync` ForegroundService) + `ReconnectBackoff`（1s/2s/4s/8s/12s 退避），真机实测重启主机 4s 内自动恢复连接与推流。
- ✅ **智能点击弹键盘 + 底部输入框防遮挡上推**：80ms 熔断 AX + WindowServer I-Beam 光标探测（覆盖原生 App、终端及 Electron/Antigravity/Chrome/微信且零 `AXManualAccessibility` 开销）→ `TextInputFocus` 同步焦点 Y 轴，Compose `WindowInsets.ime` 120Hz 驱动 `VideoViewportRect.computeImeShiftYPx` 平滑上推视口并同步补偿触控坐标，同时自动隐藏底部胶囊防冲突。
- ✅ **macOS 菜单栏 `.app` 与扫码配对**：`VelaMenuBarApp`（CoreImage 二维码弹窗、实时 TCC 权限引导、一键归位/释放副屏）+ `scripts/build-macos-app.sh` 签名包；Android 原生 Camera2 + ZXing 扫码配对与剪贴板粘贴配对，动态 `RECORD_AUDIO` 麦克风权限。

### Phase M1.5 · 极致跟手性能、窗口全览预览、品牌同步与平板/折叠屏适配（✅ 已于 2026-12-07 手机真机闭环）
- ✅ **性能与延迟根治**：Android `FrameSurfacePresenter` 升级异步 `MediaCodec.Callback`（消除静止点击后末帧滞留 ~1s）并将静止图解码/首页缩略图存盘隔离至独立低优后台线程；Mac 端直触点击前即时发光标移动事件、静止图改紧凑 JPEG Q93（`~400KB`）+ `380ms` 节流 + `MaxFrameDelayCount=1`。
- ✅ **Lumen 等悬浮窗打字 & 空桌面防误弹**：文字注入按 `AXUIElementGetPid` 定位真实光标进程（解决 `LSUIElement=1` 悬浮面板如 Lumen / Spotlight / Raycast 打不进字，真机已验证实打 `vela` 触发实时搜索）；空副屏点击先做 `CGWindowListCopyWindowInfo` 窗口命中校验与显示区/PID 归属校验，触控板与直触模式均零误弹键盘。
- ✅ **2x HiDPI 锁死 & 手机/折叠屏/平板自适应**：修复 `VelaVirtualDisplayShim.m` 切换回退掉 1x 问题（最高支持 13" 平板 `1920×1200 @2x`）；新增 `VelaDisplayProfile`（手机 / 折叠屏展开 / 平板自动分型 × `舒适大字 / 标准 / 精细` 3 档 16px 对齐预设）、折叠屏无旋转展开/分屏动态重排、平板双栏首页与限宽抽屉。
- ✅ **可视化「窗口全览」与去废话 UI + 折纸风帆 Logo**：新增 `WindowThumbnailsRequest/Response` + 并发 `SCScreenshotManager` 实时缩略图（2/3/4 列网格 + 按屏幕筛选胶囊）；清理全部技术黑话与无效文案，首页设置改为 3 项真实开关，折纸风帆新 Logo 同步至双端图标、Mac 菜单栏与 App 内页。

### Phase R1 · v0.1.0-rc.1 工程化、质感重塑与无感安全解锁（✅ 已于 2026-12-08 完成编码、单测、渲染视觉验收与打包干跑）
- ✅ **Apple RFB 远程锁屏解锁 + 零回锁保活**：新增纯 Rust `core/vela-rfb`（Security Type 30 4096-bit Apple DH + Zlib + 零开销暂停保活防 `screensharingd` 自动回锁），已完成真机实测验证。
- ✅ **Android 硬件级生物识别自动解锁**：新增 `VelaCredentialVault`（`AndroidKeyStore` 256-bit AES-GCM + `BiometricPrompt CryptoObject` 强生物识别绑定、零明文存储、内存即时清零），锁屏后可一键刷指纹/面容自动解锁 Mac。
- ✅ **macOS 端界面重塑（Lumen / Mira 家族美学）**：新建 `VelaDesignSystem.swift`（Warm-Paper / Warm-Dark + Vela 深海青帆色 + 13 切面矢量 `VelaEmblemView`）与 3 栏独立设置/关于窗口（含 `SMAppService` 开机自启、Tailscale 零冲突引导），并在 macOS 与 Android 同步复刻 Lumen 玫瑰红爱心 + 暖琥珀星星「用爱和 Gemini 打造」渐变胶囊。
- ✅ **零配置局域网发现（mDNS `_vela._udp`）**：macOS Bonjour 广播 + Android `NsdManager` 顺序队列发现、一键配对与按证书指纹自动修正变更后的局域网 IP。
- ✅ **macOS & Android 双端更新系统 + CI/Release 流水线**：移植 Lumen SemVer + Stable/RC 双通道 + SHA-256 校验更新器（macOS 原子替换/跳转 + Android `FileProvider` 原生安装器）；新增 `.github/workflows/{ci,release}.yml`、`scripts/package-{macos,android}-release.sh`、`scripts/check-version-sync.py`、`scripts/privacy-scan.sh` 与 `CHANGELOG.md`。

### Phase v0.3.0 · 三端全原生正式版与官网发布（✅ 已于 2026-12-08 全部真机验收闭环）
- ✅ **Windows 11/10 原生宿主 GA（`windows/`）**：`WGC → 零拷贝 DXGI Duplication → GDI` 三级采集 + `NVENC`/MF 8/10-bit HEVC + `MTT VDD`/`SudoVDA` 动态虚拟副屏与旋转秒切 + Winlogon/兼容路径 4:4:4 无损静态帧（早期原型曾含静止 250ms 叠图，后于 v0.6.1 统一解锁态高码率 HEVC 零切层闪烁）+ WASAPI 音频 + `VelaHostService`（`LocalSystem` `SendSAS` + Winlogon 硬件扫描码解锁）+ 官方 7 尺寸 `vela.ico` + Inno Setup 6 安装包与便携版。
- ✅ **三端真机体验对齐**：Android 多主机库（`VelaHostStore`）、Mac 30s 防休眠唤醒 + RFB 可靠解锁、Windows 自动唤醒与生物识别指纹解锁、跨 OS 新开窗口智能跟随活跃副屏、精准本地光标缩放、以及 `SessionBackGuard` 抽屉优先关闭与双击返回防误触。
- ✅ **官网与开源治理**：上线双语/浅深色官网（`site/` + `.github/workflows/pages.yml`，内嵌 15 秒折纸概念短片），完善 `README.md` / `README.en.md` / `SECURITY.md` / `CONTRIBUTING.md` / `THIRD_PARTY.md` / `docs/RELEASING.md` 与全平台自动发版流水线。
