<p align="left">
  <img src="docs/brand/vela-favicon.svg" alt="Vela" width="56" height="56" />
</p>

# Vela

**非侵入式 Android → Mac 原生远程桌面：不黑屏、不锁屏、横竖屏自适应、国产输入法零吞字、无外设依然丝滑。**

> MIT License · 面向 Mac 多屏重度用户打造的移动端原生跨屏工作台。

## 核心亮点

- **不黑屏、不锁屏、最小打扰**：Mac 端基于会话级懒回收 HiDPI `CGVirtualDisplay`（1px 对角角点拼接防物理鼠标滑入）+ `ScreenCaptureKit` 整副屏采集，Mac 实体显示器全程保持亮屏可用；控制面按内核 HID 空闲遥测自动切换「按需单点 AX 语义动作（零焦点抢占）」与「毫秒级借还焦点」。
- **横屏 & 竖屏原生比例无缝切换**：同一块 `CGVirtualDisplay` 预注册横屏与竖屏成对 2x HiDPI 模式，手机旋转时做 500ms 防抖并在同 `displayID` 原位切换模式 + 自动重排已拉入窗口尺寸，避免热插拔闪黑风暴。
- **国产/中文输入法零兼容性痛点**：Android 端采用带哨兵缓冲区的原生 `InputConnection` + 120Hz 本地拼音预览；Mac 端采用 **Tier 1 `AXSelectedText` → Tier 2 `CGEventKeyboardSetUnicodeString`（原生 UTF-16 键盘事件直注中文/Emoji，零剪贴板污染）→ Tier 3 `TransientType` 原子剪贴板** 三级写入管线。
- **零拷贝 60fps 硬解 + 静止 4:4:4 视网膜锐度**：运动态 `VideoToolbox HEVC 4:2:0 → Android MediaCodec SurfaceView`（HWC 零拷贝直出 + Display P3）；静止 `>250ms` 零帧节能并补发 1 帧无损 WebP 4:4:4 静态高清图，兼顾极致清晰度与超低功耗。
- **透明穿透 LAN / Tailscale / FlClash TUN**：双端共享 Rust `quinn` QUIC 传输核（`QUIC Stream-per-Frame` + `1120B` 双层 TUN 安全 MTU + `gop_id` 纪元防花屏 + Happy Eyeballs 并发连通），不做脆弱 VPN 网卡检测。
- **免装上位端应急兼容（M3）**：统一 `FrameSurfacePresenter` 预留 Apple Screen Sharing（RFB 3.889 标准加密模式）插件后端，复用同一位图叠层零重复渲染栈。

## 仓库结构

```text
Vela/
├── core/                  # 共享 Rust Workspace（协议 + QUIC Stream-per-Frame + mTLS 1.3 + C/JNI FFI）
├── macos/                 # macOS Host（Swift 6 + ScreenCaptureKit + VideoToolbox + CGVirtualDisplay + AX）
├── android/               # Android 客户端（Kotlin + Jetpack Compose + Material 3 + MediaCodec SurfaceView）
├── docs/ARCHITECTURE.md   # 经 Gemini 4 Carbon + MIT Axiomatic Design 双审的完整架构设计
└── scripts/               # 跨平台 Rust 构建与联调脚本
```

## 开源协议

本项目基于 [MIT License](LICENSE) 开源 · 用爱和 Gemini 打造。
