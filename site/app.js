(function () {
  var COPY = {
    zh: {
      pageTitle: "Vela — 把手机和平板变成 Mac 与 Windows 的 120Hz 原生无线副屏",
      pageDescription: "Vela 是面向 Mac（Apple Silicon）与 Windows 11/10 打造的 MIT 开源非侵入式 Android 无线副屏与远程桌面：不黑屏、不锁屏、120Hz 硬解、静止 4:4:4 锐化、国产中文输入法直注、刷指纹远程解锁与多路低延迟直连。",
      skip: "跳到主要内容",
      navShowcase: "实机界面",
      navSharpness: "4:4:4 锐化",
      navPlatforms: "三端原生",
      navPillars: "核心体验",
      navSpecs: "工程指标",
      navPrivacy: "隐私底线",
      heroBadge: "v0.5.0 · macOS 15+ · Windows 11/10 · Android 10+ · MIT 开源",
      heroStack: "三端全原生架构 · 双向 Ed25519 mTLS 1.3 · 共享 Rust QUIC / iroh P2P 传输核",
      heroTitle: "把手机和平板，变成 Mac 与 Windows 的 120Hz 原生无线副屏。",
      heroSubtitle: "不黑屏、不锁屏、横竖屏旋转秒切。120Hz 硬件流畅推流叠加静止 250ms 4:4:4 无损锐化，原生兼容国产中文输入法、刷指纹远程解锁与多路低延迟直连。",
      ctaDownloadMac: "下载 macOS 版 (.dmg)",
      ctaDownloadWin: "下载 Windows 版 (Setup)",
      ctaDownloadAndroid: "下载 Android 版 (.apk)",
      ctaReleases: "全部版本 / 便携版",
      copyBtn: "复制命令",
      copyUrlBtn: "复制链接",
      copiedBtn: "已复制",
      cmdMac: "xattr -dr com.apple.quarantine /Applications/VelaHost.app",
      cmdWin: "https://github.com/Surfire/Vela/releases/latest",
      cmdAndroid: "adb reverse tcp:47891 tcp:47890",
      noteMac: "拖入 /Applications 后若社区无公证构建首次拦截，执行一次上方命令放行。按菜单栏引导授予「屏幕录制」与「辅助功能」即可开箱使用（如需锁屏指纹解锁，按需开启系统「屏幕共享」）。",
      noteWin: "支持 Windows 11 / 10 x64（提供安装包 setup.exe 与便携版 portable.zip）。安装向导可选安装 VelaHostService 系统服务以解锁锁屏与 UAC 管理员窗口；搭配虚拟显示器驱动（MTT VDD / SudoVDA）可获 Mac 同款自适应虚拟副屏。",
      noteAndroid: "安装 Vela-android-arm64.apk（Android 10+）即可同 Wi-Fi 一键发现或扫码配对多台 Mac / Windows；外网自动复用 Tailscale / FlClash TUN 或 iroh P2P；插上 USB 线后执行上方可选命令即可启用极速有线隧道。",
      filmBadge: "15s · 概念短片预览",
      filmTitle: "Vela — Fluid Remote Workspace",
      filmDesc: "15 秒折纸定格概念短片：一帆贯通桌面与移动屏幕。完整版实机宣传片与全功能深度演示视频即将上线。",
      showcaseTitle: "克制、温润、零臃肿的原生界面",
      showcaseLead: "遵循 Vela Design Language 2.0：浅色采用 Warm-Paper 暖纸底色，深色采用低疲劳炭灰，Android 远程会话采用纯黑 OLED 沉浸画布。点击右上角主题按钮可实时预览浅/深色切换。",
      shotMacPopoverTag: "macOS 菜单栏 · 浅/深色自适应",
      shotMacPopoverTitle: "常驻菜单栏，一扫即连",
      shotMacPopoverBody: "实时展示连接状态、二维码配对、虚拟副屏开关与一键归位窗口，平时静默驻留零打扰。",
      shotMacSettingsTag: "macOS 原生 SwiftUI 设置",
      shotMacSettingsTitle: "精细控制，不堆砌废话",
      shotMacSettingsBody: "涵盖虚拟屏拼接位置、开机自启、Tailscale / 局域网网络引导与 Stable / RC 双通道更新器。",
      slotAndroidTag: "Android OLED 会话 · 即将更新实拍图",
      slotAndroidTitle: "纯黑 OLED 沉浸桌面 + 底部折叠交互坞",
      slotAndroidBody: "100% 隐藏系统栏与挖孔避让，120Hz 本地独立光标与国产中文输入法胶囊随时呼出。",
      slotWinTag: "Windows 原生宿主 · 即将更新实拍图",
      slotWinTitle: "零拷贝硬件推流 + 系统级锁屏解锁",
      slotWinBody: "轻量托盘与 WebView2 设置面板，搭配 MTT VDD / SudoVDA 虚拟副屏与 VelaHostService 管理员通道。",
      sharpTitle: "看得见的清晰：4:2:0 动态视频流 vs 250ms 4:4:4 无损锐化",
      sharpLead: "常规远程桌面为保流畅被迫使用 4:2:0 色度抽样，细小代码与中文彩色字边缘发虚发糊。拖动滑块或开启 2× 微距，直观对比 Vela 静止 250ms 自动叠图后的视网膜锐度。",
      sharpLeftPill: "左侧 · HEVC 4:2:0 动态流",
      sharpRightPill: "右侧 · 250ms 4:4:4 无损静止帧",
      sharpZoomOff: "开启 2× 像素微距",
      sharpZoomOn: "退出 2× 像素微距",
      sharpHint: "左右拖动中间分隔线，注意观察深色背景下的红色关键字、青色类型名与细小中文注释边缘。",
      platformsTitle: "三端全原生协同：一台手机，随时接管你的 Mac 与 Windows",
      platformsLead: "共享同一套 Rust QUIC + mTLS 1.3 + iroh P2P 内核，各端坚持原生系统 API，告别 Electron 内存臃肿与软件解码发热。",
      platMacTag: "Apple Silicon · macOS 15+",
      platMacTitle: "macOS 原生宿主",
      platMacBody: "自动创建不打扰主屏的 2x HiDPI 虚拟副屏，支持横竖屏原位切换、120fps 零延迟硬编、不污染剪贴板的中文直输、内置 Desktop-to-Desktop 桌面互控 Viewer 与远程锁屏解锁。",
      platWinTag: "Windows 11 / 10 · x64",
      platWinTitle: "Windows 原生宿主",
      platWinBody: "3 槽无锁 GPU 采集与真 10-bit HDR PQ（BT.2020）硬编，搭配虚拟副屏旋转秒切、系统音频回传、原生深色标题栏，以及系统服务级锁屏解锁与 UAC 管理员操控。",
      platAndroidTag: "Android 10+ · 手机 / 平板 / 折叠屏",
      platAndroidTitle: "Android 沉浸式客户端",
      platAndroidBody: "覆盖 Android 10+，120Hz 零拷贝硬件解码 + 原生 AAudio 低延迟音频、MacBook 级触控板与硬件鼠标捕捉、手写笔压感倾角、多台主机一键切换与指纹解锁保险库。",
      pillarsTitle: "六大核心体验，直击移动远程办公每一处痛点",
      pillarsLead: "从主屏不黑屏、横竖屏自适应，到中文输入法与锁屏解锁，每一项体验都经过真实多设备闭环打磨。",
      pillar1Title: "不黑屏虚拟副屏 & 旋转秒切",
      pillar1Body: "Mac 与 Windows 均按你的手机或平板比例动态生成独立虚拟副屏，实体主屏始终亮屏可用；横竖屏切换原位刷新，新开窗口智能跟随当前屏幕。",
      pillar2Title: "120Hz 零拷贝硬解 & 4:4:4 静止锐化",
      pillar2Body: "滑动和交互走 120Hz 硬件 HEVC 低延迟推流；停手 250ms 自动进入 0fps 节能并补发 1 帧 4:4:4 无损静态图，代码和细小汉字字字锐利。",
      pillar3Title: "国产中文输入法 & 专业外设满血支持",
      pillar3Body: "原生兼容搜狗、微信输入法、Jovi 与 Gboard，中文与 Emoji 直输不污染剪贴板；终端语音安全预览防止误发回车，完整支持手写笔压感倾角。",
      pillar4Title: "刷指纹远程解锁 Mac & Windows",
      pillar4Body: "电脑锁屏或合盖休眠后，在手机上刷一下指纹或面容即可安全唤醒并解锁进入桌面；解锁凭据严格锁在手机硬件安全芯片，用后即焚。",
      pillar5Title: "多路并发直连：LAN / USB / Tailscale / iroh",
      pillar5Body: "同 Wi-Fi 自动发现秒连；插上 USB-C 线可跑极速有线直连；外网透明复用手机已有的 Tailscale / FlClash 代理，并内置 iroh P2P 自动打洞竞速。",
      pillar6Title: "多主机切换 & 完整生产力闭环",
      pillar6Body: "首页一键切换多台 Mac 与 Windows；实时缩略图「窗口全览」一键拉窗、断开自动归位、低延迟音频回传、双向剪贴板与校验文件互传一应俱全。",
      specsTitle: "真机验证的工程指标，不玩文字游戏",
      specsLead: "所有延迟与协议边界均来自真实 macOS / Windows 11 宿主与 Android 手机端到端实测及自动化回归套件。",
      stat1Label: "端到端真 120fps 采集、HEVC 硬编与 Android NDK 零 GC 解码（支持 60/90/120Hz 档位）",
      stat2Label: "局域网 QUIC 实测 RTT（Windows 11 RTX 4070 Ti SUPER ↔ Android，10-bit HEVC 推流）",
      stat3Label: "强制锁死安全 QUIC UDP Payload，稳定穿透 5G IPv6、Tailscale 与 FlClash 双层 TUN",
      stat4Label: "画面静止自动补发 4:4:4 无损静态帧，零帧节能同时消除 4:2:0 文字彩边",
      deepDivePill: "工程深度解析",
      deepDiveTitle: "展开查看 QUIC Stream-per-Frame、ABR 2.0、零拷贝管线与 mTLS 1.3 协议细节",
      dd1Title: "QUIC Stream-per-Frame + 不可靠数据报混合调度",
      dd1Body: "视频帧走独立单向流并配合 gop_id 纪元围栏（绝不静默丢弃参考 P 帧，仅丢弃非参考帧或整代无缝切新 IDR），彻底消除 5G/代理 TUN 下的大关键帧雪崩；高频指针/滚轮/手写笔（0x05 FastInput）与 120Hz 光标（0x06 CursorPosition）走 QUIC Unreliable Datagram 零队头阻塞直达，Opus 音频走独立单向流（0x03），ABR 2.0 结合滑动窗口 min-RTT 与 BBR3 在直连与 iroh P2P 下平滑降升码率。",
      dd2Title: "零 GC 解码、3 槽无锁采集环与 4:4:4 叠图",
      dd2Body: "Android 通过 dlopen 直接驱动 NDK AMediaCodec（16KB 页对齐 arm64 JNI），彻底绕过 JVM ByteBuffer GC 抖动并零拷贝渲染至 SurfaceView；Windows 采用 WGC → 零拷贝 DXGI Duplication → GDI 与 NVENC 3 槽环缓冲；静止 >250ms 自动叠加 4:4:4 无损 BitmapOverlay。",
      dd3Title: "双向 Ed25519 认证与加固级远程解锁",
      dd3Body: "TLS 1.3 握手校验双向 Ed25519 证书，并在 Stream 0 通过 AuthorizedClientsStore 白名单或一次性 Hello.pairing_token 执行准入控制（未授权以 QUIC 401 拒绝）；macOS 锁屏解锁通过纯 Rust vela-rfb 加固 Apple DH（128–4096-bit 模数上界），Windows 通过加固的 VelaHostService（LocalSystem）派生 --session-agent 并执行原生 SendSAS 与 Winlogon 硬件扫描码直输。",
      dd4Title: "诚实单席位仲裁与持久化工作区档案",
      dd4Body: "严格锚定 OS HID 空闲遥测（1.5s），主机键鼠活跃时不抢焦点；所有 AX / UIA 探测隔离在串行队列并强制 80ms 熔断，绝不强开 Electron AXManualAccessibility；macOS 端通过 WorkspaceProfileStore 与 SessionTelemetry 记忆设备分辨率偏好并输出端到端可观测指标。",
      privacyTitle: "4 条写进代码的隐私与系统工程底线",
      privacyLead: "不靠免责声明，每一条底线直接落到加密握手、硬件保险库与操作系统边界上。",
      priv1Title: "零信任端到端直连加密，无中转明文服务器",
      priv1Body: "配对时通过二维码或配对码固定双向自签 Ed25519 证书指纹，所有视频帧、音频流、键鼠输入、剪贴板与文件传输全部在 mTLS 1.3 加密隧道内直连完成。",
      priv2Title: "锁屏解锁凭据硬件级隔离，用后即焚",
      priv2Body: "可选保存的 Mac / Windows 解锁密码严格绑定硬件级 AndroidKeyStore 与 BiometricPrompt CryptoObject，每次必须通过指纹或面容验证才按需解密，发送后立即清零内存。",
      priv3Tag: "零遥测 · 零 VPN 抢占",
      priv3Title: "无账号无埋点，与 FlClash / Tailscale 和平共存",
      priv3Body: "不设账号体系、零分析埋点、绝不内嵌 VPN 抢占 Android 唯一的 VpnService 槽位；透明复用你手机上已有的代理或异地组网，同时原生支持 iroh P2P。",
      priv4Tag: "Single-Seat · 80ms 熔断",
      priv4Title: "诚实尊重主机单席位，后台零拖慢",
      priv4Body: "基于 OS HID 空闲遥测（1.5s）在主机有人操作时自动退让不抢焦点；所有 AX / UIA 探测运行在独立串行队列并强设 80ms 超时熔断，终端语音绝不自动补发回车。",
      footerBrand: "Vela v0.5.0 · MIT 开源 · 用 ♥ 与 Gemini 打造",
      footReleases: "下载 Releases",
      footArch: "架构设计",
      footContributing: "贡献指南",
      footSecurity: "安全策略",
      footChangelog: "更新日志",
      langToggleLabel: "EN",
      langToggleAria: "Switch to English",
      themeToggleAria: "切换浅色或深色外观"
    },
    en: {
      pageTitle: "Vela — 120Hz Native Wireless Display & Remote Desktop for Mac, Windows & Android",
      pageDescription: "MIT-licensed non-intrusive Android to macOS & Windows remote workspace: adaptive virtual displays without blacking out your main monitor, 120Hz HEVC + 250ms lossless 4:4:4 still frames, native CJK Unicode IME, biometric lock-screen unlock, and QUIC/iroh P2P.",
      skip: "Skip to main content",
      navShowcase: "Interface",
      navSharpness: "4:4:4 Sharpness",
      navPlatforms: "3 Platforms",
      navPillars: "Capabilities",
      navSpecs: "Specs",
      navPrivacy: "Privacy",
      heroBadge: "v0.5.0 · macOS 15+ · Windows 11/10 · Android 10+ · MIT Open Source",
      heroStack: "100% Native Across 3 Platforms · Mutual Ed25519 mTLS 1.3 · Shared Rust QUIC / iroh Core",
      heroTitle: "Turn your Android phone or tablet into a 120Hz native wireless display for Mac & Windows.",
      heroSubtitle: "No black screen, no lock-out, instant portrait-to-landscape adaptation. Smooth 120Hz hardware streaming paired with 250ms 4:4:4 lossless text sharpening, native CJK input, and biometric remote unlock.",
      ctaDownloadMac: "macOS (.dmg)",
      ctaDownloadWin: "Windows (Setup)",
      ctaDownloadAndroid: "Android (.apk)",
      ctaReleases: "All Releases / Portable",
      copyBtn: "Copy",
      copyUrlBtn: "Copy URL",
      copiedBtn: "Copied",
      cmdMac: "xattr -dr com.apple.quarantine /Applications/VelaHost.app",
      cmdWin: "https://github.com/Surfire/Vela/releases/latest",
      cmdAndroid: "adb reverse tcp:47891 tcp:47890",
      noteMac: "Drag VelaHost.app to /Applications. If Gatekeeper blocks first launch on a community ad-hoc build, run the command above once, then grant Screen Recording & Accessibility via the menu bar (enable Screen Sharing if you want biometric lock-screen unlock).",
      noteWin: "Supports Windows 11 / 10 x64 via Inno Setup installer (setup.exe) or zero-trace portable ZIP. Optionally installs VelaHostService (LocalSystem) for remote Winlogon unlock & UAC control; pairs with Virtual Display Driver (MTT VDD / SudoVDA) for adaptive Mac-like virtual screens.",
      noteAndroid: "Install Vela-android-arm64.apk (Android 10+) to discover LAN hosts via mDNS or scan QR codes across multiple Macs and PCs. Reuses existing Tailscale / FlClash TUN or iroh P2P off-LAN; optionally run the command above over USB-C for wired low-latency bridging.",
      filmBadge: "15s · Teaser Preview",
      filmTitle: "Vela — Fluid Remote Workspace",
      filmDesc: "A 15-second papercraft stop-motion teaser capturing seamless cross-screen flow. Full live-capture showcase and feature deep-dive films are coming soon.",
      showcaseTitle: "Calm, tactile, zero-bloat native interfaces",
      showcaseLead: "Built on Vela Design Language 2.0: Warm-Paper in light mode, low-glare graphite in dark mode, and true-black OLED for Android sessions. Toggle the theme button in the top-right to preview light/dark adaptation live.",
      shotMacPopoverTag: "macOS Menu Bar · Light / Dark Adaptive",
      shotMacPopoverTitle: "Lives in your menu bar, ready in one scan",
      shotMacPopoverBody: "Live session status, QR pairing, virtual display controls, and one-click window return—quietly out of your way until needed.",
      shotMacSettingsTag: "macOS Native SwiftUI Settings",
      shotMacSettingsTitle: "Precise controls, zero clutter",
      shotMacSettingsBody: "Configure virtual display placement, launch at login, Tailscale / LAN networking guidance, and Stable / RC updates.",
      slotAndroidTag: "Android OLED Session · Live Capture Slot",
      slotAndroidTitle: "True-black OLED canvas + collapsible bottom dock",
      slotAndroidBody: "Full edge-to-edge immersion with cutout protection, 120Hz local cursor, and instant CJK IME capsule.",
      slotWinTag: "Windows Native Host · Live Capture Slot",
      slotWinTitle: "Zero-copy GPU streaming + system-level unlock",
      slotWinBody: "Lightweight tray & WebView2 settings paired with MTT VDD / SudoVDA virtual displays and VelaHostService.",
      sharpTitle: "See the difference: 4:2:0 motion video vs. 250ms 4:4:4 lossless still frame",
      sharpLead: "Standard remote desktops rely on 4:2:0 chroma subsampling, leaving red/cyan syntax tokens and fine CJK characters soft and fringed. Drag the divider or enable 2× macro zoom to compare Vela's automatic 250ms 4:4:4 overlay.",
      sharpLeftPill: "Left · HEVC 4:2:0 Motion Stream",
      sharpRightPill: "Right · 250ms 4:4:4 Lossless StillFrame",
      sharpZoomOff: "Enable 2× Macro Zoom",
      sharpZoomOn: "Exit 2× Macro Zoom",
      sharpHint: "Drag the divider left or right and inspect the red keywords, cyan types, and fine CJK comments on dark code surfaces.",
      platformsTitle: "Three native platforms, one fluid wireless workspace",
      platformsLead: "Every platform shares the exact same Rust QUIC, mTLS 1.3, and iroh P2P engine—wrapped strictly in native OS APIs with zero Electron bloat.",
      platMacTag: "Apple Silicon · macOS 15+",
      platMacTitle: "Native macOS Host",
      platMacBody: "Creates a non-intrusive 2x HiDPI virtual display on demand, rotates in place without black-outs, encodes at 120fps zero-delay, injects CJK Unicode cleanly, and includes a built-in Desktop-to-Desktop Viewer.",
      platWinTag: "Windows 11 / 10 · x64",
      platWinTitle: "Native Windows Host",
      platWinBody: "3-slot zero-copy GPU capture with true 10-bit HDR PQ (BT.2020) hardware encoding, adaptive virtual display rotation, native dark titlebar, WASAPI audio, and service-level Winlogon & UAC control.",
      platAndroidTag: "Android 10+ · Phone / Tablet / Foldable",
      platAndroidTitle: "Immersive Android Client",
      platAndroidBody: "Supports Android 10+, 120Hz zero-copy hardware decode + native AAudio low-latency audio, MacBook-grade trackpad & hardware mouse capture, stylus pressure/tilt, multi-host switching, and biometric vault.",
      pillarsTitle: "Six flagship capabilities built for real mobile productivity",
      pillarsLead: "Engineered and live-verified across real Apple Silicon Macs, Windows 11 GPUs, and Android phones & tablets.",
      pillar1Title: "Non-Intrusive Virtual Display & Instant Rotation",
      pillar1Body: "Dynamic virtual monitors on both Mac and Windows keep your physical desktop bright and usable. Portrait/landscape switches resize in place, and newly opened windows follow your active screen.",
      pillar2Title: "120Hz Zero-Copy Decode & 4:4:4 Still Sharpness",
      pillar2Body: "Motion streams via 120Hz hardware HEVC for silky scrolling. After 250ms idle, Vela drops to 0fps power saving and overlays a crisp 4:4:4 lossless frame so code and fine text stay razor-sharp.",
      pillar3Title: "Zero-Garble CJK IME & Pro Peripherals",
      pillar3Body: "Works natively with Gboard, Sogou, WeChat, and Jovi IMEs—injecting Unicode directly without polluting your clipboard. Includes terminal-safe voice preview and full stylus tilt/pressure.",
      pillar4Title: "Biometric Remote Unlock (Mac & Windows)",
      pillar4Body: "Wake and unlock sleeping Macs or locked Windows PCs with a single fingerprint or face scan. Optional credentials live strictly in hardware-backed AndroidKeyStore and are zeroed after use.",
      pillar5Title: "Multi-Path Racing: LAN / USB / Tailscale / iroh",
      pillar5Body: "Zero-config LAN discovery via mDNS, wired USB-C bridging, transparent reuse of existing Tailscale / FlClash TUNs (zero VpnService conflict), and built-in iroh P2P NAT traversal.",
      pillar6Title: "Multi-Host Switching & Full Productivity Loop",
      pillar6Body: "Switch effortlessly between paired Macs and Windows PCs. Pull/return windows from live Mission Control thumbnails, stream audio, sync clipboards, and transfer verified files.",
      specsTitle: "Hardware-verified engineering numbers",
      specsLead: "Latency and transport invariants verified end-to-end on real macOS, Windows 11, and Android hardware alongside automated test suites.",
      stat1Label: "End-to-end 120fps capture, hardware HEVC encode, and zero-GC Android NDK decode (60/90/120Hz)",
      stat2Label: "Measured LAN QUIC RTT (Windows 11 RTX 4070 Ti SUPER ↔ Android phone, 10-bit HEVC)",
      stat3Label: "Locked safe QUIC UDP payload clearing 5G IPv6, Tailscale, and FlClash double-TUN MTUs",
      stat4Label: "Idle threshold for lossless 4:4:4 still-frame overlay—0fps idle power with crisp text",
      deepDivePill: "Engineering Deep-Dive",
      deepDiveTitle: "Expand QUIC Stream-per-Frame, ABR 2.0, zero-copy pipelines & mTLS 1.3 details",
      dd1Title: "QUIC Stream-per-Frame + Unreliable Datagrams",
      dd1Body: "Each video frame gets its own unidirectional QUIC stream with strict gop_id epoch fencing (never silently dropping reference P-frames—only disposable frames or clean IDR cuts), preventing keyframe collapse over 5G/VPN TUNs. High-rate pointer/scroll/stylus input (0x05 FastInput) and 120Hz cursor updates (0x06 CursorPosition) ride QUIC Unreliable Datagrams with zero head-of-line blocking, Opus audio streams on UniStreamKind::Audio (0x03), and ABR 2.0 pairs sliding-window min-RTT with BBR3 across direct and iroh P2P links.",
      dd2Title: "Zero-GC NDK Decode, 3-Slot Ring & 4:4:4 Overlay",
      dd2Body: "Android dlopens NDK AMediaCodec directly (16KB page-aligned arm64 JNI), eliminating JVM ByteBuffer GC pauses with zero-copy SurfaceView presentation. Windows combines WGC → zero-copy DXGI Duplication → GDI with a 3-slot NVENC ring buffer; idle >250ms overlays a lossless 4:4:4 BitmapOverlay.",
      dd3Title: "Mutual Ed25519 Auth & Hardened Remote Unlock",
      dd3Body: "mTLS 1.3 verifies mutual Ed25519 client certificates during handshake, and AuthorizedClientsStore / Hello.pairing_token gates session admission on Stream 0 (rejecting unauthorized peers with QUIC close 401). macOS unlock uses pure-Rust vela-rfb hardened Apple DH (128–4096-bit modulus bounds); Windows unlock runs via hardened VelaHostService (LocalSystem) spawning --session-agent with native SendSAS + Winlogon scancodes.",
      dd4Title: "Honest Single-Seat Arbitration & Workspace Profiles",
      dd4Body: "Anchored strictly to OS HID idle telemetry (1.5s) so active desktop users never lose focus. All AX / UIA probes run on a dedicated serial queue with an 80ms circuit breaker (never forcing Electron AXManualAccessibility). macOS persists per-device layouts in WorkspaceProfileStore with live SessionTelemetry.",
      privacyTitle: "Four hard privacy & OS boundaries enforced in code",
      privacyLead: "Anchored in cryptographic handshakes, hardware keystores, and kernel telemetry—not marketing promises.",
      priv1Title: "Zero-trust end-to-end encryption, zero plaintext relays",
      priv1Body: "QR / pairing code handshakes pin mutual Ed25519 certificates under mTLS 1.3. Every video frame, audio packet, input event, clipboard sync, and file transfer stays end-to-end encrypted.",
      priv2Title: "Hardware-backed unlock vault, zeroed immediately after use",
      priv2Body: "Optional Mac & Windows unlock credentials live strictly inside AndroidKeyStore AES-256-GCM bound to BiometricPrompt CryptoObject—decrypted only on live biometric auth and wiped from memory immediately.",
      priv3Tag: "Zero Telemetry · No VPN Hijack",
      priv3Title: "No accounts, no analytics, coexists with FlClash & Tailscale",
      priv3Body: "Zero tracking or account sign-in. Vela never embeds a conflicting VPN that steals Android's single VpnService slot—transparently reusing your existing Tailscale/proxy setup alongside iroh P2P.",
      priv4Tag: "Single-Seat · 80ms Circuit Breaker",
      priv4Title: "Respects host single-seat reality with zero background drag",
      priv4Body: "OS HID idle telemetry (1.5s) yields gracefully when you are actively typing at the desktop; all AX / UIA queries run on a dedicated background serial queue with an 80ms timeout, and terminal voice input never auto-sends Enter.",
      footerBrand: "Vela v0.5.0 · MIT License · Built with ♥ and Gemini",
      footReleases: "Releases",
      footArch: "Architecture",
      footContributing: "Contributing",
      footSecurity: "Security",
      footChangelog: "Changelog",
      langToggleLabel: "中文",
      langToggleAria: "切换到简体中文",
      themeToggleAria: "Toggle light or dark appearance"
    }
  };

  var root = document.documentElement;
  var langToggle = document.getElementById("lang-toggle");
  var langToggleLabel = document.getElementById("lang-toggle-label");
  var themeToggle = document.getElementById("theme-toggle");
  var copyBtn = document.getElementById("copy-cmd-btn");
  var copyLabel = document.getElementById("copy-cmd-label");
  var installCmd = document.getElementById("install-command");
  var installPrompt = document.getElementById("install-prompt");
  var installNote = document.getElementById("install-note");
  var platformTabs = document.querySelectorAll(".platform-tab");
  var copyTimer = null;

  var ua = (navigator.platform || "") + " " + (navigator.userAgent || "");
  var activePlatform = /Android/i.test(ua) ? "android" : (/Win/i.test(ua) ? "windows" : "macos");

  /* Interactive 4:2:0 vs 4:4:4 Sharpness Comparison state */
  var sharpCanvas = document.getElementById("sharpness-canvas");
  var sharpSlider = document.getElementById("sharpness-slider");
  var sharpDivider = document.getElementById("compare-divider");
  var sharpZoomBtn = document.getElementById("sharpness-zoom-btn");
  var sharpZoomLabel = document.getElementById("sharpness-zoom-label");
  var sharpState = {
    split: 0.5,
    zoom: false,
    crisp: null,
    sub420: null,
    builtLang: null
  };

  function resolveLang() {
    if (root.dataset.lang === "zh" || root.dataset.lang === "en") {
      return root.dataset.lang;
    }
    return /^zh\b/i.test(navigator.language || "") ? "zh" : "en";
  }

  function resolveTheme() {
    if (root.dataset.theme === "dark" || root.dataset.theme === "light") {
      return root.dataset.theme;
    }
    var dq = window.matchMedia ? window.matchMedia("(prefers-color-scheme: dark)") : null;
    return dq && dq.matches ? "dark" : "light";
  }

  function syncInstallBox() {
    var dict = COPY[resolveLang()] || COPY.zh;
    platformTabs.forEach(function (tab) {
      var selected = tab.dataset.platform === activePlatform;
      tab.classList.toggle("is-active", selected);
      tab.setAttribute("aria-selected", selected ? "true" : "false");
    });

    if (activePlatform === "windows") {
      if (installPrompt) installPrompt.textContent = ">";
      if (installCmd) installCmd.textContent = dict.cmdWin;
      if (installNote) installNote.textContent = dict.noteWin;
      if (copyLabel && (!copyBtn || !copyBtn.classList.contains("copied"))) {
        copyLabel.textContent = dict.copyUrlBtn;
      }
    } else if (activePlatform === "android") {
      if (installPrompt) installPrompt.textContent = "$";
      if (installCmd) installCmd.textContent = dict.cmdAndroid;
      if (installNote) installNote.textContent = dict.noteAndroid;
      if (copyLabel && (!copyBtn || !copyBtn.classList.contains("copied"))) {
        copyLabel.textContent = dict.copyBtn;
      }
    } else {
      if (installPrompt) installPrompt.textContent = "$";
      if (installCmd) installCmd.textContent = dict.cmdMac;
      if (installNote) installNote.textContent = dict.noteMac;
      if (copyLabel && (!copyBtn || !copyBtn.classList.contains("copied"))) {
        copyLabel.textContent = dict.copyBtn;
      }
    }
  }

  function syncZoomButtonLabel() {
    var dict = COPY[resolveLang()] || COPY.zh;
    if (sharpZoomLabel) {
      sharpZoomLabel.textContent = sharpState.zoom ? dict.sharpZoomOn : dict.sharpZoomOff;
    }
    if (sharpZoomBtn) {
      sharpZoomBtn.setAttribute("aria-pressed", sharpState.zoom ? "true" : "false");
    }
  }

  function buildSharpnessBuffers(lang) {
    if (!sharpCanvas || !sharpCanvas.getContext) return;
    var w = 960;
    var h = 440;
    var crisp = document.createElement("canvas");
    crisp.width = w;
    crisp.height = h;
    var ctx = crisp.getContext("2d");
    if (!ctx) return;

    // Dark IDE editor background
    ctx.fillStyle = "#121417";
    ctx.fillRect(0, 0, w, h);

    // Top tab bar
    ctx.fillStyle = "#1B1E23";
    ctx.fillRect(0, 0, w, 36);
    ctx.fillStyle = "#2A2E37";
    ctx.fillRect(0, 35, w, 1);

    // Window dots
    var dots = ["#FF5F57", "#FEBC2E", "#28C840"];
    for (var d = 0; d < dots.length; d++) {
      ctx.fillStyle = dots[d];
      ctx.beginPath();
      ctx.arc(22 + d * 18, 18, 5, 0, Math.PI * 2);
      ctx.fill();
    }

    // Active tab pill
    ctx.fillStyle = "#121417";
    ctx.fillRect(84, 6, 224, 30);
    ctx.fillStyle = "#2AD1E3";
    ctx.fillRect(84, 6, 224, 2);
    ctx.font = '600 12px "SF Mono", ui-monospace, Menlo, Consolas, monospace';
    ctx.fillStyle = "#F4F6F8";
    ctx.fillText("still_frame_overlay.rs", 102, 25);

    // Status pill in top-right
    ctx.fillStyle = "rgba(42, 209, 227, 0.16)";
    ctx.fillRect(w - 226, 8, 208, 20);
    ctx.fillStyle = "#2AD1E3";
    ctx.font = '600 11px "SF Mono", ui-monospace, Menlo, Consolas, monospace';
    ctx.fillText("120Hz HEVC  |  250ms 4:4:4", w - 216, 22);

    // Line numbers gutter
    ctx.fillStyle = "#16191E";
    ctx.fillRect(0, 36, 54, h - 36);
    ctx.fillStyle = "#232830";
    ctx.fillRect(54, 36, 1, h - 36);

    var monoFont = '500 14px "SF Mono", ui-monospace, Menlo, Consolas, "PingFang SC", sans-serif';
    var cjkFont = '500 13.5px "PingFang SC", "Hiragino Sans GB", -apple-system, sans-serif';

    var lines = lang === "en" ? [
      [{ t: "// Idle > 250ms: switch to 0fps power-save & overlay lossless 4:4:4 frame", c: "#68D391" }],
      [{ t: "pub fn ", c: "#FF6B6B" }, { t: "present_hybrid_frame", c: "#2AD1E3" }, { t: "(surface: &", c: "#E2E8F0" }, { t: "SurfaceView", c: "#F6AD55" }, { t: ", frame: ", c: "#E2E8F0" }, { t: "VelaFrame", c: "#F6AD55" }, { t: ") -> ", c: "#E2E8F0" }, { t: "Result", c: "#2AD1E3" }, { t: "<()> {", c: "#E2E8F0" }],
      [{ t: "    if ", c: "#FF6B6B" }, { t: "frame.idle_ms >= ", c: "#E2E8F0" }, { t: "250", c: "#FF7A7A" }, { t: " && frame.chroma == ", c: "#E2E8F0" }, { t: "Chroma::Yuv444Lossless", c: "#2AD1E3" }, { t: " {", c: "#E2E8F0" }],
      [{ t: "        // Crisp red/cyan subpixel edges & fine CJK glyphs: 清晰锐利无彩边", c: "#52C47B" }],
      [{ t: "        let ", c: "#FF6B6B" }, { t: "overlay", c: "#E2E8F0" }, { t: " = ", c: "#E2E8F0" }, { t: "BitmapOverlay::decode_lossless", c: "#2AD1E3" }, { t: "(&frame.payload)?;", c: "#E2E8F0" }],
      [{ t: "        surface.", c: "#E2E8F0" }, { t: "composite_444", c: "#F2B645" }, { t: "(overlay, ", c: "#E2E8F0" }, { t: "DisplayP3::Native", c: "#FF7A7A" }, { t: ")?;", c: "#E2E8F0" }],
      [{ t: "        telemetry.", c: "#E2E8F0" }, { t: "record_still_sharpness", c: "#2AD1E3" }, { t: "(frame.gop_id, ", c: "#E2E8F0" }, { t: "0.0", c: "#F2B645" }, { t: "); // 0fps idle", c: "#68D391" }],
      [{ t: "        return ", c: "#FF6B6B" }, { t: "Ok", c: "#2AD1E3" }, { t: "(());", c: "#E2E8F0" }],
      [{ t: "    }", c: "#E2E8F0" }],
      [{ t: "    // Motion path: zero-GC NDK AMediaCodec -> HWC SurfaceView @ 120Hz", c: "#68D391" }],
      [{ t: "    ndk_decoder.", c: "#E2E8F0" }, { t: "queue_hevc_stream", c: "#F2B645" }, { t: "(frame.gop_id, frame.pts_us, ", c: "#E2E8F0" }, { t: "1120", c: "#FF7A7A" }, { t: ")?;", c: "#E2E8F0" }],
      [{ t: "    Ok(())", c: "#2AD1E3" }],
      [{ t: "}", c: "#E2E8F0" }]
    ] : [
      [{ t: "// 画面静止 > 250ms：自动切入 0fps 节能并补发 4:4:4 无损静态帧", c: "#68D391" }],
      [{ t: "pub fn ", c: "#FF6B6B" }, { t: "present_hybrid_frame", c: "#2AD1E3" }, { t: "(surface: &", c: "#E2E8F0" }, { t: "SurfaceView", c: "#F6AD55" }, { t: ", frame: ", c: "#E2E8F0" }, { t: "VelaFrame", c: "#F6AD55" }, { t: ") -> ", c: "#E2E8F0" }, { t: "Result", c: "#2AD1E3" }, { t: "<()> {", c: "#E2E8F0" }],
      [{ t: "    if ", c: "#FF6B6B" }, { t: "frame.idle_ms >= ", c: "#E2E8F0" }, { t: "250", c: "#FF7A7A" }, { t: " && frame.chroma == ", c: "#E2E8F0" }, { t: "Chroma::Yuv444Lossless", c: "#2AD1E3" }, { t: " {", c: "#E2E8F0" }],
      [{ t: "        // 细小中文与红/青代码字字锐利，彻底消除 4:2:0 色度彩边与发虚", c: "#52C47B" }],
      [{ t: "        let ", c: "#FF6B6B" }, { t: "overlay", c: "#E2E8F0" }, { t: " = ", c: "#E2E8F0" }, { t: "BitmapOverlay::decode_lossless", c: "#2AD1E3" }, { t: "(&frame.payload)?;", c: "#E2E8F0" }],
      [{ t: "        surface.", c: "#E2E8F0" }, { t: "composite_444", c: "#F2B645" }, { t: "(overlay, ", c: "#E2E8F0" }, { t: "DisplayP3::Native", c: "#FF7A7A" }, { t: ")?;", c: "#E2E8F0" }],
      [{ t: "        telemetry.", c: "#E2E8F0" }, { t: "record_still_sharpness", c: "#2AD1E3" }, { t: "(frame.gop_id, ", c: "#E2E8F0" }, { t: "0.0", c: "#F2B645" }, { t: "); // 零帧节能", c: "#68D391" }],
      [{ t: "        return ", c: "#FF6B6B" }, { t: "Ok", c: "#2AD1E3" }, { t: "(());", c: "#E2E8F0" }],
      [{ t: "    }", c: "#E2E8F0" }],
      [{ t: "    // 运动态：Android NDK AMediaCodec 零拷贝直出 SurfaceView (120Hz)", c: "#68D391" }],
      [{ t: "    ndk_decoder.", c: "#E2E8F0" }, { t: "queue_hevc_stream", c: "#F2B645" }, { t: "(frame.gop_id, frame.pts_us, ", c: "#E2E8F0" }, { t: "1120", c: "#FF7A7A" }, { t: ")?;", c: "#E2E8F0" }],
      [{ t: "    Ok(())", c: "#2AD1E3" }],
      [{ t: "}", c: "#E2E8F0" }]
    ];

    for (var i = 0; i < lines.length; i++) {
      var y = 66 + i * 24;
      ctx.font = '500 12px "SF Mono", ui-monospace, Menlo, Consolas, monospace';
      ctx.fillStyle = "#626B78";
      ctx.fillText(String(i + 1).padStart(2, " "), 18, y);

      var x = 72;
      var segs = lines[i];
      for (var s = 0; s < segs.length; s++) {
        ctx.font = /[\u4e00-\u9fff]/.test(segs[s].t) ? cjkFont : monoFont;
        ctx.fillStyle = segs[s].c;
        ctx.fillText(segs[s].t, x, y);
        x += ctx.measureText(segs[s].t).width;
      }
    }

    // Bottom diagnostic micro-bar (high-contrast red/cyan/amber small badges that expose 4:2:0 fringing strongly)
    ctx.fillStyle = "#191C22";
    ctx.fillRect(0, h - 56, w, 56);
    ctx.fillStyle = "#262B34";
    ctx.fillRect(0, h - 56, w, 1);

    var badges = lang === "en" ? [
      { label: "RED TOKEN #FF4D4F", bg: "#2B1418", fg: "#FF4D4F" },
      { label: "CYAN TYPE #2AD1E3", bg: "#0D2429", fg: "#2AD1E3" },
      { label: "CJK 12px 微软雅黑 / 苹方锐度测试", bg: "#262014", fg: "#F2B645" },
      { label: "MTU 1120B · RTT 1.20ms", bg: "#14261C", fg: "#52C47B" }
    ] : [
      { label: "红字色度抽样测试 #FF4D4F", bg: "#2B1418", fg: "#FF4D4F" },
      { label: "青色高频笔画 #2AD1E3", bg: "#0D2429", fg: "#2AD1E3" },
      { label: "12px 细小汉字：零发虚、无彩边", bg: "#262014", fg: "#F2B645" },
      { label: "MTU 1120B · RTT 1.20ms", bg: "#14261C", fg: "#52C47B" }
    ];

    var bx = 24;
    for (var b = 0; b < badges.length; b++) {
      ctx.font = '600 12px "SF Mono", "PingFang SC", sans-serif';
      var tw = ctx.measureText(badges[b].label).width;
      var bw = tw + 20;
      ctx.fillStyle = badges[b].bg;
      ctx.fillRect(bx, h - 40, bw, 24);
      ctx.strokeStyle = badges[b].fg;
      ctx.lineWidth = 1;
      ctx.strokeRect(bx + 0.5, h - 39.5, bw - 1, 23);
      ctx.fillStyle = badges[b].fg;
      ctx.fillText(badges[b].label, bx + 10, h - 24);
      bx += bw + 12;
    }

    // Build realistic 4:2:0 chroma-subsampled + mild HEVC quantization version
    var sub420 = document.createElement("canvas");
    sub420.width = w;
    sub420.height = h;
    var sctx = sub420.getContext("2d");
    if (!sctx) return;

    sctx.drawImage(crisp, 0, 0);
    var imgData = sctx.getImageData(0, 0, w, h);
    var src = imgData.data;
    var out = new Uint8ClampedArray(src.length);

    // Block size 2x2 chroma subsampling (BT.709 YCbCr) + slight luma softening typical of 4:2:0 HEVC streaming
    var block = 2;
    for (var by = 0; by < h; by += block) {
      for (var bx2 = 0; bx2 < w; bx2 += block) {
        var sumCb = 0;
        var sumCr = 0;
        var count = 0;
        for (var dy = 0; dy < block && by + dy < h; dy++) {
          for (var dx = 0; dx < block && bx2 + dx < w; dx++) {
            var idx = ((by + dy) * w + (bx2 + dx)) * 4;
            var r = src[idx];
            var g = src[idx + 1];
            var bl = src[idx + 2];
            sumCb += -0.1146 * r - 0.3854 * g + 0.5 * bl;
            sumCr += 0.5 * r - 0.4542 * g - 0.0458 * bl;
            count++;
          }
        }
        var avgCb = sumCb / count;
        var avgCr = sumCr / count;

        for (var dy2 = 0; dy2 < block && by + dy2 < h; dy2++) {
          for (var dx2 = 0; dx2 < block && bx2 + dx2 < w; dx2++) {
            var py = by + dy2;
            var px = bx2 + dx2;
            var idx2 = (py * w + px) * 4;
            var r2 = src[idx2];
            var g2 = src[idx2 + 1];
            var b2 = src[idx2 + 2];
            // Horizontal neighbor blend to simulate subtle HEVC loop-filter softening
            var nIdx = (py * w + Math.min(w - 1, px + 1)) * 4;
            var yVal = (0.2126 * r2 + 0.7152 * g2 + 0.0722 * b2) * 0.78
              + (0.2126 * src[nIdx] + 0.7152 * src[nIdx + 1] + 0.0722 * src[nIdx + 2]) * 0.22;

            out[idx2] = Math.max(0, Math.min(255, yVal + 1.5748 * avgCr));
            out[idx2 + 1] = Math.max(0, Math.min(255, yVal - 0.1873 * avgCb - 0.4681 * avgCr));
            out[idx2 + 2] = Math.max(0, Math.min(255, yVal + 1.8556 * avgCb));
            out[idx2 + 3] = 255;
          }
        }
      }
    }

    imgData.data.set(out);
    sctx.putImageData(imgData, 0, 0);

    sharpState.crisp = crisp;
    sharpState.sub420 = sub420;
    sharpState.builtLang = lang;
  }

  function renderSharpnessComparison() {
    if (!sharpCanvas || !sharpCanvas.getContext) return;
    var lang = resolveLang();
    if (!sharpState.crisp || sharpState.builtLang !== lang) {
      buildSharpnessBuffers(lang);
    }
    if (!sharpState.crisp || !sharpState.sub420) return;

    var ctx = sharpCanvas.getContext("2d");
    var w = sharpCanvas.width;
    var h = sharpCanvas.height;
    var splitX = Math.round(w * sharpState.split);

    ctx.clearRect(0, 0, w, h);

    if (sharpState.zoom) {
      // 2x macro zoom focused on the rich red/cyan/CJK code region
      var sx = 56;
      var sy = 56;
      var sw = w / 2;
      var sh = h / 2;

      ctx.imageSmoothingEnabled = false;
      ctx.save();
      ctx.beginPath();
      ctx.rect(0, 0, splitX, h);
      ctx.clip();
      ctx.drawImage(sharpState.sub420, sx, sy, sw, sh, 0, 0, w, h);
      ctx.restore();

      ctx.save();
      ctx.beginPath();
      ctx.rect(splitX, 0, w - splitX, h);
      ctx.clip();
      ctx.drawImage(sharpState.crisp, sx, sy, sw, sh, 0, 0, w, h);
      ctx.restore();
    } else {
      ctx.imageSmoothingEnabled = true;
      ctx.save();
      ctx.beginPath();
      ctx.rect(0, 0, splitX, h);
      ctx.clip();
      ctx.drawImage(sharpState.sub420, 0, 0, w, h);
      ctx.restore();

      ctx.save();
      ctx.beginPath();
      ctx.rect(splitX, 0, w - splitX, h);
      ctx.clip();
      ctx.drawImage(sharpState.crisp, 0, 0, w, h);
      ctx.restore();
    }

    if (sharpDivider) {
      sharpDivider.style.left = (sharpState.split * 100).toFixed(2) + "%";
    }
  }

  function applyLang(lang) {
    var dict = COPY[lang] || COPY.zh;
    root.dataset.lang = lang;
    root.lang = lang === "zh" ? "zh-CN" : "en";
    document.title = dict.pageTitle;
    var metaDesc = document.querySelector('meta[name="description"]');
    if (metaDesc) metaDesc.setAttribute("content", dict.pageDescription);

    document.querySelectorAll("[data-i18n]").forEach(function (el) {
      var key = el.dataset.i18n;
      if (Object.prototype.hasOwnProperty.call(dict, key)) {
        el.textContent = dict[key];
      }
    });

    document.querySelectorAll("[data-alt-zh][data-alt-en]").forEach(function (el) {
      var altText = lang === "zh" ? el.dataset.altZh : el.dataset.altEn;
      if (el.tagName === "VIDEO") {
        el.setAttribute("aria-label", altText);
      } else {
        el.setAttribute("alt", altText);
      }
    });

    if (langToggleLabel) langToggleLabel.textContent = dict.langToggleLabel;
    if (langToggle) langToggle.setAttribute("aria-label", dict.langToggleAria);
    if (themeToggle) themeToggle.setAttribute("aria-label", dict.themeToggleAria);
    if (copyBtn && copyBtn.classList.contains("copied") && copyLabel) {
      copyLabel.textContent = dict.copiedBtn;
    }
    syncInstallBox();
    syncZoomButtonLabel();
    renderSharpnessComparison();
    try {
      localStorage.setItem("vela-lang", lang);
    } catch (e) {}
  }

  platformTabs.forEach(function (tab) {
    tab.addEventListener("click", function () {
      var next = tab.dataset.platform;
      activePlatform = (next === "windows" || next === "android") ? next : "macos";
      syncInstallBox();
    });
  });

  if (langToggle) {
    langToggle.addEventListener("click", function () {
      applyLang(resolveLang() === "zh" ? "en" : "zh");
    });
  }

  if (themeToggle) {
    themeToggle.addEventListener("click", function () {
      var next = resolveTheme() === "dark" ? "light" : "dark";
      root.dataset.theme = next;
      try {
        localStorage.setItem("vela-theme", next);
      } catch (e) {}
    });
  }

  if (sharpSlider) {
    sharpSlider.addEventListener("input", function () {
      var val = parseFloat(sharpSlider.value);
      if (!isNaN(val)) {
        sharpState.split = Math.max(0.08, Math.min(0.92, val / 100));
        renderSharpnessComparison();
      }
    });
  }

  if (sharpZoomBtn) {
    sharpZoomBtn.addEventListener("click", function () {
      sharpState.zoom = !sharpState.zoom;
      syncZoomButtonLabel();
      renderSharpnessComparison();
    });
  }

  if (copyBtn && installCmd && copyLabel) {
    copyBtn.addEventListener("click", function () {
      var text = installCmd.textContent.trim();
      var done = function () {
        var dict = COPY[resolveLang()] || COPY.zh;
        copyBtn.classList.add("copied");
        copyLabel.textContent = dict.copiedBtn;
        if (copyTimer) clearTimeout(copyTimer);
        copyTimer = setTimeout(function () {
          var current = COPY[resolveLang()] || COPY.zh;
          copyBtn.classList.remove("copied");
          copyLabel.textContent = activePlatform === "windows" ? current.copyUrlBtn : current.copyBtn;
        }, 1800);
      };

      if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
        navigator.clipboard.writeText(text).then(done).catch(function () {
          fallbackCopy(text);
          done();
        });
      } else {
        fallbackCopy(text);
        done();
      }
    });
  }

  function fallbackCopy(text) {
    var textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    try {
      document.execCommand("copy");
    } catch (e) {}
    document.body.removeChild(textarea);
  }

  applyLang(resolveLang());
})();
