# Changelog

All notable changes to Vela are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
