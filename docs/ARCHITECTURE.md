# Vela 架构设计文档（v2.2 · MIT 开源基线）

> 本架构经 **Gemini 4 Carbon** 底层可行性评审与 **MIT Axiomatic Design（Independence + Information Axiom）** 双重审定，并合入 **Android 全输入法兼容（中英混输/国产 IME 零吞字）** 与 **横屏/竖屏原生比例无缝切换** 规范。

---

## 1. 功能需求（FR）与设计参数（DP）映射

| FR | 核心需求 | DP（对应独立设计参数） |
| :--- | :--- | :--- |
| **FR1** | Mac 实体屏不黑屏、不锁屏、最小化打扰主屏工作 | 会话级懒回收 HiDPI `CGVirtualDisplay`（1px 对角角点拼接）+ 内核 HID 空闲门控双模态控制（Mode A 80ms 熔断单点 AX / Mode B 焦点借还） |
| **FR2** | 手机端横/竖屏原生比例无缝适配、无外设丝滑交互 | 单块 `CGVirtualDisplay` 预注册横/竖屏成对 2x HiDPI 模式（500ms 防抖原位 `apply(settings)` 切换 + 窗口重排）+ 单一可折叠底部交互坞（避开系统返回与 ROM 三指手势） |
| **FR3** | 国产/中英文 Android 输入法 100% 兼容、语音安全直输 | Android 哨兵缓冲原生 `InputConnection` + 120Hz 本地组字预览 → Mac 三级 Unicode 注入（`AXSelectedText` → `CGEventKeyboardSetUnicodeString` → `TransientType` 原子剪贴板）+ 终端防自动回车语音预览胶囊 |
| **FR4** | 60fps 超低延迟流畅 + 视网膜级 4:4:4 静止文字锐度 | 统一双层呈现器 `FrameSurfacePresenter`：运动态 `VideoToolbox HEVC 4:2:0 → MediaCodec SurfaceView` 零拷贝直出 + 静止 `>250ms` 补发 1 帧无损 WebP 4:4:4 叠图（`BitmapOverlay`） |
| **FR5** | 透明穿透 LAN / Tailscale / FlClash TUN + M3 免宿主兼容 | 共享 Rust `quinn` 传输核（`QUIC Stream-per-Frame`、`1120B` 安全 MTU、`gop_id` 纪元护栏、RTT 梯度 ABR、Happy Eyeballs 并发连通）+ M3 `RfbBackend` 复用 `BitmapOverlay` |
| **FR6** | 硬件级端到端安全与零臃肿 | mTLS 1.3 Ed25519 证书固定配对（二维码 / 6 位确认码）、macOS Keychain / Android KeyStore 隔离、零三方埋点 |

---

## 2. 系统拓扑

```mermaid
flowchart LR
    subgraph Android["Android 客户端 (Kotlin + Compose + libvela_ffi.so)"]
        UX["单入口可折叠底部交互坞\n横滑切窗 / App感知键 / 语音预览胶囊 / 语义抽屉"]
        IME["VelaImeBridge\n哨兵缓冲 InputConnection + 120Hz 本地组字预览"]
        Presenter["FrameSurfacePresenter\nVideoStream: MediaCodec → SurfaceView (HWC/Display P3)\nBitmapOverlay: 静止无损WebP 4:4:4 & M3 RFB脏矩形\nAudio: Opus → 低延迟 AudioTrack"]
        RustA["Rust vela-transport (quinn)\nHappy Eyeballs / mTLS 1.3 / GOP重排"]
        UX --> RustA
        IME --> RustA
        RustA --> Presenter
    end

    subgraph Net["透明网络层 (LAN mDNS / Tailscale / FlClash TUN / IPv6)"]
        Q["QUIC over UDP (Max Payload 1120B)\nUni-Stream per Video Frame (gop_id 护栏)\nBi-Stream: Control / IME / On-Demand AX / Windows / Still WebP / Clipboard"]
    end

    subgraph Mac["macOS Host (单进程 Swift 6 + libvela_ffi.a)"]
        RustM["Rust vela-transport (quinn)\n流调度 / RTT梯度ABR / mTLS校验"]
        Disp["VirtualDisplayManager\n会话懒回收 CGVirtualDisplay (1px角点)\n预注册横/竖屏成对 HiDPI 模式原位切换"]
        Cap["CapturePipeline\nScreenCaptureKit 整副屏 → VideoToolbox HEVC 4:2:0\n静止 >250ms 0fps + 无损WebP静态帧 + SCK Opus音频"]
        Ctrl["InputAndAXEngine\nHID空闲门控 + 80ms熔断AX串行队列\n三级Unicode直注 (AX → CGEventUnicode → TransientClipboard)"]
        RustM <--> Disp
        RustM <--> Cap
        RustM <--> Ctrl
    end

    RustA <--> Q <--> RustM
```

---

## 3. 核心关键设计细节

### 3.1 横屏与竖屏原生比例无缝切换（无闪黑）
1. **单虚拟屏预注册双方向 HiDPI 模式**：
   - 客户端在握手消息 `ClientHello` 中上报手机真实安全区物理像素（如 `1260×2800`）、推荐逻辑 DPI 缩放（`2.0` 或 `1.5`）及当前方向。
   - Mac Host 创建**唯一一块 `CGVirtualDisplay`**（`maxPixelsWide = max(W, H)`、`maxPixelsHigh = max(W, H)`），一次性在 `modes` 中成对注册**横屏 HiDPI 模式**与**竖屏 HiDPI 模式**（物理像素 + 逻辑半分辨率，`hiDPI = 1`）。
2. **500ms 防抖原位切模式**：
   - 手机旋转超过 `500ms` 且未锁定方向时，发送 `DisplayOrientationRequest(Portrait | Landscape, targetW, targetH, scale)`。
   - Mac Host 对同一 `displayID` 调用 `CGVirtualDisplay.apply(settings)` 切换模式（**绝不销毁重建显示器**），随后将已拉入副屏的窗口按新宽高比自动调用 `AXSize`/`AXPosition` 重排。
   - 切换窗口期（~150ms）Android 端保持上一帧平滑过渡缩放，收到新分辨率首帧 IDR 后无闪黑切入 1:1 清晰画面。

### 3.2 Android 全输入法兼容与 Mac 三级 Unicode 注入（彻底解决 Mirra 痛点）
1. **Android 端 `VelaImeBridge`**：
   - 绝不使用破坏国产输入法的 `TYPE_NULL` 隐藏输入框；使用标准 `TYPE_CLASS_TEXT | TYPE_TEXT_FLAG_NO_SUGGESTIONS`（或允许联想的原生编辑代理）配合 **不可见哨兵缓冲（Sentinel Buffer）**，确保搜狗、微信输入法、vivo Jovi、Gboard 的 `setComposingText` / `commitText` / `deleteSurroundingText` 在任意空状态都能精准触发退格与组字，零吞字、零重复上屏。
   - 拼音组字过程 100% 在 Android 键盘上方轻量胶囊以 120Hz 本地渲染，选词上屏瞬间发送 `InputEvent::TextCommit(utf8)`；物理/软键盘退格、回车、方向键发送明确语义事件 `InputEvent::KeyTap`。
2. **Mac 端三级 Unicode 注入管线**：
   - **Level 1 (`AXSelectedText`)**：原生 AppKit/SwiftUI 文本控件且目标非 Electron/Web 受控框时，通过 80ms 熔断串行队列直接写入 `kAXSelectedTextAttribute`（后台免焦点生效）。
   - **Level 2 (`CGEventKeyboardSetUnicodeString`)**：直接构造 macOS CoreGraphics 原生 UTF-16 Unicode 键盘事件（按 macOS 限制每包 `<= 20` UTF-16 码元切分），**不触碰 Mac 剪贴板即可向终端、VS Code、Chrome、微信直输任意中文与 Emoji**！
   - **Level 3 (`TransientType` 原子剪贴板兜底)**：仅对超过 100 字符的长段粘贴或拒绝 Unicode 键盘事件的特殊软件，写入带 `org.nspasteboard.TransientType` 标记的临时剪贴板（避免污染 Lumen/Paste 剪贴板历史）→ 触发 `⌘V` → 延迟恢复原剪贴板。

### 3.3 Wire Protocol（`vela-protocol`）
- 帧头采用极简大端二进制头 + `postcard` 紧凑序列化（零 JSON 解析开销）。
- **控制双向流（Stream 0）**：`Hello / HelloAck`、`OrientationRequest`、`InputEvent`（Pointer / Scroll / Key / TextCommit / SemanticAction）、`WindowList / PullWindow / ReturnWindow`、`AxHitTestRequest / Response`、`ClipboardSync`、`Heartbeat / Stats`。
- **视频单向流（每帧 1 条 Uni-Stream）**：`VideoFrameHeader { gop_id: u32, frame_id: u32, pts_us: u64, width: u16, height: u16, codec: Codec, flags: u8 (KEYFRAME | DISPOSABLE) } + raw Annex-B NAL payload`。
- **静止高清图单向流**：`StillFrameHeader { gop_id: u32, frame_id: u32, width: u16, height: u16, format: WebP | PNG } + encoded bytes`。
- **音频单向流/Datagram**：`AudioPacket { seq: u32, pts_us: u64, sample_rate: u32, channels: u8, opus_bytes }`。

---

## 4. 里程碑与验证门禁

- **M0（当前执行）**：
  - `core/`：`vela-protocol` + `vela-transport`（`quinn` QUIC Stream-per-Frame + `1120B` MTU + mTLS 自签配对）+ `vela-ffi`（C-ABI + JNI），`cargo test` 全绿并双平台交叉编译成功（`aarch64-apple-darwin` + `aarch64-linux-android`）。
  - `macos/`：`VelaHost` Swift 6 可运行二进制（含 `CGVirtualDisplay` 横竖屏成对 HiDPI 实测、`ScreenCaptureKit` 整副屏采集、`VideoToolbox` HEVC 硬件编码 + 静止 WebP 4:4:4 截帧、三级 Unicode 注入 + HID 门控鼠标/滚动输入、Rust QUIC Server）。
  - `android/`：`Vela` Kotlin Compose APK（加载 `libvela_ffi.so`、Happy Eyeballs LAN/Tailscale 连通、`MediaCodec → SurfaceView` + `BitmapOverlay` 静止高清叠图、横竖屏自适应防抖切换、哨兵缓冲中文输入法直通栏、丝滑惯性触控板 + 可折叠底部交互坞）。
- **M1**：多屏窗口拉取/归位管理、80ms 熔断按需单点 AX 语义动作与语义直读抽屉、App 感知动态快捷键、语音预览胶囊。
- **M2**：Opus 48kHz 低延迟音频、双向富媒体剪贴板、文件断点续传、Mac 本地 `type4me`/`Mira` ASR 桥接。
- **M3**：免装宿主 `RfbBackend`（Apple RFB 3.889 标准加密模式复用 `BitmapOverlay`）、PiP 画中画、Baseline Profile。
