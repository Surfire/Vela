# Vela 架构设计文档（v0.3 → v0.5 三端原生架构 · MIT 开源）

> 本文档描述 Vela 的实时线上架构（覆盖 **macOS 15+ Apple Silicon**、**Windows 11/10 x64** 与 **Android 10+ arm64** 三端原生实现及共享 Rust 内核）。所有核心决策遵循 **MIT Axiomatic Design（Independence Axiom + Information Axiom）**，坚持 **零臃肿原生系统 API**、**端到端 mTLS 1.3 零信任认证**、**120Hz 硬件零拷贝推流（含锁屏/兼容 4:4:4 无损静态叠层）** 与 **跨网透明直连**。

---

## 1. 功能需求（FR）与独立设计参数（DP）映射

| FR | 核心需求 | DP（对应独立设计参数） |
| :--- | :--- | :--- |
| **FR1** | 主机实体屏不黑屏、不锁屏、诚实尊重单席位 | macOS 会话级懒回收 HiDPI `CGVirtualDisplay` + `WorkspaceProfileStore`；Windows `MTT VDD` / `SudoVDA` 自适应虚拟屏；全平台 1.5s OS HID 空闲门控 + 80ms 熔断串行 AX/UIA 探测 |
| **FR2** | 手机/平板横竖屏原位无缝切换、无外设丝滑操作 | 同 `displayID` 原位 `apply(settings)` / VDD 旋转秒切（不销毁显示器）+ 窗口自动重排 + Android 单入口可折叠 OLED 底部交互坞（避让边缘返回与 ROM 三指手势） |
| **FR3** | 国产/中英文 Android 输入法 100% 兼容、语音安全直输 | Android 哨兵缓冲原生 `InputConnection` + 120Hz 本地组字预览 → 主机三级 Unicode 直注（`AXSelectedText` → `CGEventKeyboardSetUnicodeString` / `SendInput` UTF-16 → `TransientType` 原子剪贴板）+ 终端防自动回车语音预览胶囊 |
| **FR4** | 120Hz 超低延迟流畅 + 高清低闪烁画质 | 双层呈现器 `FrameSurfacePresenter`：常规解锁桌面走高码率硬件 `VideoToolbox` / `NVENC` (8/10-bit HEVC) → Android `dlopen` 零 GC NDK `AMediaCodec` 直出 `SurfaceView`（零切层闪烁）；Windows Winlogon 锁屏安全桌面、Apple RFB 与非 NDK 兼容路径自动叠加无损 4:4:4 `BitmapOverlay` |
| **FR5** | 弱网/跨网零花屏 + 多路低延迟直连 | 共享 Rust `quinn` 内核：`QUIC Stream-per-Frame`（`gop_id` 纪元围栏、RFC 9000 `1200B` 最小载荷地板 + 禁用 PMTUD）+ `QUIC Unreliable Datagrams (0x05 FastInput / 0x06 CursorPosition)` + 独立音频单向流 `UniStreamKind::Audio (0x03)` + **ABR 2.0**（滑动窗口 `min-RTT` + **BBR3** 覆盖直连与 `iroh` P2P）+ Happy Eyeballs 并发竞速 |
| **FR6** | 零信任端到端安全、加固级远程解锁与可观测性 | Direct QUIC 默认 ECDSA P-256 自签主机证书（客户端 SHA-256 指纹 TOFU / pinning）+ Ed25519 客户端证书、`iroh` P2P Ed25519 `EndpointId` 鉴权；启用主机认证（持久化宿主默认开启）时在 Stream 0 会话准入前校验 `AuthorizedClientsStore` 或一次性限时 `Hello.pairing_token`（未授权以 QUIC `401` 拒绝）；纯 Rust `vela-rfb` 加固 Apple DH（`128–4096-bit` 模数上界）、Windows 加固 `VelaHostService`（`LocalSystem` 派生 `--session-agent` + `SendSAS`）、`AndroidKeyStore` 生物识别保险库与 `SessionTelemetry` |

---

## 2. 系统拓扑

```mermaid
flowchart LR
    subgraph Android["Android 客户端 (Kotlin + Compose + libvela_ffi.so)"]
        UX["OLED 沉浸会话 & 可折叠底部交互坞\n多主机切换 / 窗口全览 / 120Hz 光标 / 生物识别保险库"]
        IME["VelaImeBridge\n哨兵缓冲 InputConnection + 语音安全胶囊"]
        Presenter["FrameSurfacePresenter\nNDK Zero-GC AMediaCodec → SurfaceView (120Hz HEVC)\nBitmapOverlay (锁屏 / RFB / 兼容 4:4:4 叠层)\nOpus 低延迟 AudioTrack / AAudio"]
        RustA["Rust vela-transport\nHappy Eyeballs / mTLS 1.3 / iroh P2P\nABR 2.0 + Datagram 0x05/0x06"]
        UX --> RustA
        IME --> RustA
        RustA --> Presenter
    end

    subgraph Net["透明传输层 (LAN mDNS / USB adb / Tailscale / FlClash TUN / iroh P2P)"]
        Q["QUIC over UDP (RFC 9000 1200B Floor · PMTUD Off · BBR3)\nUni-Stream per Video Frame (gop_id 纪元围栏) & Audio (0x03)\nUnreliable Datagrams (0x05 FastInput 28B · 0x06 CursorPosition 14B)\nBi-Stream: Control / IME / AX / Windows / Still 4:4:4 / File"]
    end

    subgraph Mac["macOS Host (Swift 6 + libvela_ffi.a)"]
        RustM["Rust vela-transport\nAuthorizedClientsStore / ABR 2.0 / vela-rfb (128-4096-bit DH)"]
        MacDisp["VirtualDisplayManager + WorkspaceProfileStore\n2x HiDPI CGVirtualDisplay 原位旋转"]
        MacCap["CapturePipeline + SessionTelemetry\nSCK 120fps + VideoToolbox 高码率 HEVC"]
        MacCtrl["InputAndAXEngine\n1.5s HID 仲裁 + 80ms AX + 三级 Unicode"]
        RustM <--> MacDisp
        RustM <--> MacCap
        RustM <--> MacCtrl
    end

    subgraph Win["Windows Host (Pure Rust Win32 + WebView2)"]
        RustW["Rust vela-transport\nAuthorizedClientsStore / ABR 2.0 / iroh P2P"]
        WinCap["WGC → DXGI Duplication → GDI\nNVENC / MF 3-Slot Ring (8/10-bit HEVC) + Winlogon 4:4:4"]
        WinDisp["MTT VDD / SudoVDA 虚拟屏 + WASAPI 音频"]
        WinSvc["Hardened VelaHostService (LocalSystem)\n--session-agent / SendSAS 锁屏解锁 / UAC"]
        RustW <--> WinCap
        RustW <--> WinDisp
        RustW <--> WinSvc
    end

    RustA <--> Q
    Q <--> RustM
    Q <--> RustW
```

---

## 3. 核心架构子系统

### 3.1 零信任传输认证与准入控制（TLS 1.3 + `iroh` P2P + `AuthorizedClientsStore`）
- **Direct QUIC 传输身份与指纹固定（TOFU / Pinning）**：主机端默认通过 `rcgen` 生成持久化 **ECDSA P-256** 自签 X.509 证书（`host_cert.der` / `host_key.der`），客户端通过 SHA-256 证书指纹执行 **pinning**（已配对/扫码提供指纹时严格强校验）或首次连接 **TOFU** 观测；客户端侧生成持久化 **Ed25519** 自签客户端证书（`client_cert.der` / `client_key.der`）并在 TLS 1.3 握手中提交以供主机端密码学验签。
- **`iroh` P2P 端点鉴权**：跨网 P2P 通道使用 **Ed25519 `EndpointId`** 进行端到端双向身份鉴权（客户端复用其 Ed25519 身份种子，主机使用持久化 `p2p_secret.key`），客户端严格校验远端主机 `EndpointId` 匹配。
- **启用认证时的 Stream 0 会话准入（`AuthorizedClientsStore` + 限时一次性配对码）**：持久化主机默认启用认证强制模式（临时回环测试服务器按需显式开启）。TLS 握手阶段向客户端发出证书请求但不以不透明 TLS alert 中断未带证书的旧版客户端，随后在 **Stream 0 会话准入前**统一校验已授权设备白名单（`AuthorizedClientsStore`，按客户端证书指纹或统一 Ed25519 公钥/`EndpointId` 匹配）或有效期内的一次性 `Hello.pairing_token`（默认 120 秒 TTL、单次消费后立即失效并原子持久化）；未通过准入校验的连接在建立会话前直接以 QUIC 错误码 `401` 关闭，不回放 `Hello`，杜绝未授权局域网扫描或越权接入。
- **硬件级锁屏解锁保险库**：Android 端可选保存的主机解锁密码绑定 `AndroidKeyStore` AES-256-GCM 与 `BiometricPrompt CryptoObject`，仅在实时生物识别通过后解密并在发送完毕立即清零内存。

### 3.2 传输内核：QUIC Stream-per-Frame + Datagrams (`0x05`/`0x06`) + ABR 2.0
- **锁定 RFC 9000 `1200B` 最小载荷并关闭 PMTUD**：遵循 RFC 9000 §14（`quinn-proto`/`noq-proto` 强制 `initial_mtu` / `min_mtu >= 1200B`），关闭 PMTU 探测防止在 1280B IPv6/VPN 路径上探测大包黑洞；对实测可用内层 UDP 载荷低于 1200B 的双层隧道明确通过 USB / 直连 / `iroh` 中继绕行，不虚标小于 1200B 的标准 QUIC 上限。
- **视频帧独立单向流 + `gop_id` 纪元围栏**：每帧视频分配独立 QUIC Uni-Stream；绝不静默丢弃普通参考 P 帧，仅丢弃可抛弃非参考帧，或在拥塞超限时推进 `gop_id` 切发新 IDR 并统一 reset 旧 GOP，兼顾弱网零花屏与低延迟。
- **不可靠数据报通道（`0x05` / `0x06`）与独立音频流（`0x03`）**：高频指针/滚轮/手写笔事件走 `0x05`（`FastInputDatagram`，28B），120Hz 实时光标位置走 `0x06`（`CursorPositionDatagram`，14B），实现零队头阻塞直达且单包丢弃自动被最新状态覆盖；Opus 实时音频帧走独立单向流 `UniStreamKind::Audio = 0x03`。
- **ABR 2.0（滑动窗口 `min-RTT` + BBR3）**：在直连 QUIC 与 `iroh` P2P 链路均启用 BBR3 拥塞控制与滑动窗口 `min-RTT` 排队延迟估算，实现平滑的码率/帧率自适应调节。

### 3.3 渲染与采集管线（120Hz 零拷贝 + 锁屏/兼容 4:4:4 无损叠层）
- **Android NDK Zero-GC Feeder**：通过 `dlopen` 直接调用 NDK `AMediaCodec`（`arm64-v8a` 16KB 页对齐 JNI），视频帧在 Native 层零拷贝喂入硬件解码器并直出 `SurfaceView`（HWC / Display P3），彻底消除 JVM `ByteBuffer` 分配与 GC 抖动。
- **高码率零闪烁 + 锁屏/兼容 4:4:4 `BitmapOverlay`**：解锁态常规 120Hz 桌面流采用高码率硬件 HEVC 直出（避免静/动态切层闪烁与额外 GPU 同步拷贝）；在 Windows Winlogon 锁屏安全桌面、Apple RFB 与非 NDK Java 回退路径启用无损 4:4:4 静态图叠加至 `BitmapOverlay`。
- **macOS Host（Swift 6）**：会话级懒回收 2x HiDPI `CGVirtualDisplay`（支持左右无缝拼接或 1px 角点防误入、同 `displayID` 原位旋转），`ScreenCaptureKit` 120fps + `VideoToolbox` HEVC 硬件编码；新增 `WorkspaceProfileStore` 持久化按设备/场景保存分辨率与布局偏好，以及 `SessionTelemetry` 输出实时帧率、编码耗时与链路状态。
- **Windows Host（纯 Rust Win32）**：`WGC → 零拷贝 DXGI Desktop Duplication → GDI` 三级自适应采集，配合 **NVENC / Media Foundation 3 槽环形缓冲（3-Slot Ring）** 实现 8/10-bit HEVC 低延迟硬编；集成 `MTT VDD` / `SudoVDA` 动态虚拟屏、`WASAPI` 系统音频回传，以及加固的 `VelaHostService`（`LocalSystem`）支持原生 `SendSAS` 锁屏解锁与 UAC 管理员窗口操控。

### 3.4 加固远程解锁（`vela-rfb` & `VelaHostService`）
- **macOS (`core/vela-rfb`)**：纯 Rust 实现加固的 Apple RFB 3.889 Security Type 30（安全约束 `128–4096-bit` 模数上界的 Apple DH 密钥交换 + AES 加密认证 + Zlib 解码），配合 30s 自动唤醒保活防止 `screensharingd` 自动回锁。
- **Windows (`VelaHostService`)**：以受限权限边界运行的 `LocalSystem` 系统服务，通过 `WTSQueryUserToken` / `CreateEnvironmentBlock` 将加固的 `--session-agent` 直接派生至当前活动交互会话中执行采集与输入，并在锁屏场景调用原生 `SendSAS` 与 Winlogon 硬件扫描码安全解锁。

### 3.5 统一视觉设计体系（Vela Design Language 2.0）
- 单一规范文件位于 [docs/brand/design-tokens.json](brand/design-tokens.json)，由 `scripts/check-design-tokens.py` 自动校验所有主题文字与表面对比度均满足 **WCAG AA ≥ 4.5:1**（次要/弱化文字 ≥ 4.6:1）：
  - **Light Editorial Warm-Paper**：`#FAF8F5` 画布 / `#FFFFFF` 卡片 / `#F1EEE8` 凹槽 / `#0C7C94` 深海青；
  - **Dark Editorial**：`#1C1C1F` 画布 / `#232327` 卡片 / `#2B2B31` 凹槽 / `#2AD1E3` 极光青；
  - **Session OLED**：`#000000` 纯黑画布 / `#121417` 浮层卡片（Android 远程会话专用）。

---

## 4. 协议分层总览（`vela-protocol`）

- **控制双向流（Stream 0）**：大端二进制帧头 + `postcard` 紧凑序列化，承载 `Hello / HelloAck`、`OrientationRequest`、`InputEvent`（Pointer / Scroll / Key / TextCommit / SemanticAction）、`WindowList / PullWindow / ReturnWindow`、`AxHitTestRequest / Response`、`ClipboardSync`、`FileTransfer`、`Heartbeat / Stats`。
- **视频单向流（Uni-Stream per Frame）**：`VideoFrameHeader { gop_id, frame_id, pts_us, width, height, codec, flags (KEYFRAME | DISPOSABLE) } + Annex-B NAL`。
- **静止高清图单向流**：`StillFrameHeader { gop_id, frame_id, width, height, format (WebP | PNG) } + encoded bytes`。
- **音频单向流（`UniStreamKind::Audio = 0x03`）**：`AudioPacket { seq, pts_us, sample_rate, channels, opus_bytes }`。
- **低延迟不可靠数据报（QUIC Datagrams）**：`0x05`（`FastInputDatagram`，28B 高频指针/滚轮/手写笔事件）、`0x06`（`CursorPositionDatagram`，14B 120Hz 光标位置）。

---

## 5. 验证与验收基线

- 端到端单变量性能基线规程与 M5 6 场景真机验收矩阵详见 [`docs/VERIFICATION_MATRIX.md`](VERIFICATION_MATRIX.md)，配套可复现本地环境与脱敏遥测汇总脚本为 [`scripts/collect-baseline.py`](../scripts/collect-baseline.py)。
