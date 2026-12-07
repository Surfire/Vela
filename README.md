<p align="left">
  <img src="docs/brand/vela-favicon.svg" alt="Vela" width="56" height="56" />
</p>

# Vela

<p align="left">
  <a href="https://github.com/Surfire/Vela/actions/workflows/ci.yml"><img src="https://github.com/Surfire/Vela/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/Surfire/Vela/releases"><img src="https://img.shields.io/github/v/release/Surfire/Vela?include_prereleases&style=flat-square&color=0f91ab&label=Release" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-2d8a4e?style=flat-square" alt="MIT License"></a>
</p>

**非侵入式 Android → Mac 原生远程桌面：不黑屏、不锁屏、横竖屏自适应、国产输入法零吞字、无外设依然丝滑。**

> MIT License · 面向 Mac 多屏重度用户打造的移动端原生跨屏工作台（支持 Android 手机 / 平板 / 折叠屏；Windows 原生宿主将在 v0.2 接入）。

## 核心亮点

- **不黑屏、不锁屏、最小打扰**：Mac 端基于会话级懒回收 HiDPI `CGVirtualDisplay`（1px 对角角点拼接防物理鼠标滑入）+ `ScreenCaptureKit` 整副屏采集，Mac 实体显示器全程保持亮屏可用；控制面按内核 HID 空闲遥测自动切换「按需单点 AX 语义动作（零焦点抢占）」与「毫秒级借还焦点」。
- **横屏 & 竖屏原生比例无缝切换（支持平板与折叠屏）**：同一块 `CGVirtualDisplay` 锁死真 `2x` HiDPI（最高支持 13" 平板 `1920×1200 @2x`），旋转与折叠屏展开自动 500ms 防抖原位切换分辨率并重排已拉入窗口，避免热插拔闪黑风暴。
- **国产/中文输入法零兼容性痛点**：Android 端采用带哨兵缓冲区的原生 `InputConnection` + 120Hz 本地拼音预览；Mac 端采用 **Tier 1 `AXSelectedText` → Tier 2 `CGEventKeyboardSetUnicodeString`（原生 UTF-16 键盘事件直注中文/Emoji，零剪贴板污染）→ Tier 3 `TransientType` 原子剪贴板** 三级写入管线；自动聚焦弹键盘并 120Hz 智能上推底部输入框防遮挡。
- **零拷贝 60fps 硬解 + 静止 4:4:4 锐度 + 窗口全览**：异步 `MediaCodec.Callback → SurfaceView` 零拷贝直出 + 静止 `>250ms` 零帧节能补发高清静止帧；内置多屏实时缩略图「窗口全览」，一键把其他屏幕上的微信/IDE/浏览器拉入虚拟副屏，断开连接自动归位。
- **零配置局域网发现 + 已有 Tailscale 透明复用**：同 Wi-Fi 通过 Bonjour / mDNS（`_vela._udp`）自动发现并一键配对（或扫码配对）；跨网自动复用系统已安装的 Tailscale / FlClash TUN（绝不内置 VPN 抢占 Android `VpnService` 通道），基于共享 Rust `quinn` QUIC 传输核（`1120B` 双层 TUN 安全 MTU + Happy Eyeballs 并发竞速）。
- **远程安全解锁锁屏 Mac（支持手机指纹 / 面容）**：内置纯 Rust Apple RFB 3.8/3.889（Security Type 30 4096-bit DH 加密）远程解锁通道，解锁后自动切回 60fps 虚拟副屏并静默保活防系统自动回锁；支持通过 Android 硬件级 `AndroidKeyStore` AES-256-GCM + `BiometricPrompt` 可选保存密码，刷指纹/面容一键解锁。
- **双端自动检查更新与优雅原生界面**：macOS 端采用暖纸/暖炭 Editorial 原生菜单栏与独立设置窗口（支持开机自启、Stable/RC 双更新渠道、SHA-256 校验）；Android 端内置 APK SHA-256 校验与原生安装器升级。

## 快速上手

1. **安装 macOS 宿主端**：从 [GitHub Releases](https://github.com/Surfire/Vela/releases) 下载 `Vela-macos-arm64.dmg`，将 `VelaHost.app` 拖入 `/Applications`（社区无证书构建首次运行执行一次 `xattr -dr com.apple.quarantine /Applications/VelaHost.app`）。
2. **授权必要权限**：点击菜单栏 Vela 帆船图标，按提示开启「屏幕录制」与「辅助功能」（如需锁屏远程解锁，可按需开启系统「屏幕共享」）。
3. **安装 Android 客户端并配对**：下载安装 `Vela-android-arm64.apk`，同 Wi-Fi 下直接点击「局域网发现的电脑」或扫描 Mac 菜单栏二维码即可 10 秒连上；如需外网远程连回家，电脑与手机均登录官方 Tailscale 即可自动透明接管。

## 仓库结构

```text
Vela/
├── core/                  # 共享 Rust Workspace（协议 + QUIC Stream-per-Frame + mTLS 1.3 + Apple RFB + C/JNI FFI）
├── macos/                 # macOS Host（Swift 6 + Editorial 原生菜单栏/设置 UI + CGVirtualDisplay + Bonjour + Updater）
├── android/               # Android 客户端（Kotlin + Jetpack Compose + MediaCodec + Biometric Vault + mDNS + Updater）
├── .github/workflows/     # GitHub Actions 自动化 CI 与多平台 Release 流水线
├── docs/ARCHITECTURE.md   # 经 Gemini 4 Carbon + MIT Axiomatic Design 双审的完整架构设计
└── scripts/               # 跨平台 Rust 构建、DMG/ZIP/APK 打包、版本同步与隐私扫描脚本
```

## 开源协议

本项目基于 [MIT License](LICENSE) 开源 · ♥ 用爱和 **Gemini** 打造 ✨
