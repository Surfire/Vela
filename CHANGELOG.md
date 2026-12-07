# Changelog

All notable changes to Vela are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0-rc.1] - Unreleased

### Added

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
