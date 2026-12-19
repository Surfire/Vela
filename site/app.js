(function () {
  var COPY = {
    zh: {
      pageTitle: "Vela — 120Hz 不黑屏扩展副屏与免 VPN 远程桌面",
      pageDescription: "把安卓平板或手机变成 Mac 与 Windows 的 120Hz 不黑屏扩展副屏与免 VPN 远程桌面。纯 Rust vela-rtc（DelayBoundedBbr / P2pDelayBoundedCubic + UnifiedRateController + GCC + 0-RTT Reed-Solomon FEC + 1200 B 防卡死地板）、AdaptivePlayoutPacer 与开源 vela CLI/MCP。v0.8+ 核心采用 GNU AGPL-3.0-or-later（可商业双许可），协议、SKILL.md 与文档保持 MIT。",
      skip: "跳到主要内容",
      navDemos: "演示",
      navDownload: "下载",
      navArch: "架构",
      navBench: "实测榜单",
      navFaq: "常见问题",
      langSelectAria: "选择语言",
      heroBadge: "v0.8.0 · macOS 15+ · Windows 10/11 · Android 10+ · AGPL-3.0 + MIT 协议层",
      heroRcPill: "v0.8.0-rc.1 预发布已上线 ↗",
      heroBenchSlot: "同机 rd-bench 实测结果 →",
      heroTitle: "把你的安卓平板或手机，变成 120Hz 不黑屏扩展副屏与免 VPN 远程桌面。",
      heroSubtitle: "纯 Rust vela-rtc（0-RTT Reed-Solomon FEC + 1200 B 防卡死隧道地板）让跨洲弱网依然顺滑，局域网与 USB-C 原生 120Hz 零拷贝运行——零账号、零遥测。",
      ctaMac: "macOS 预览版 (.dmg)",
      ctaWin: "Windows 发行页",
      ctaAndroid: "Android 预览版 (.apk)",
      ctaAllChannels: "RC / 正式版指引",
      skillLabel: "让 AI 编程 Agent 自动安装并验证",
      skillPrompt: "Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.",
      copyBtn: "复制",
      copyBtnShort: "复制",
      copiedBtn: "已复制",
      demoSlotText: "20 秒真机两刀法演示槽位（第一刀：高丢包弱网分屏 · 第二刀：120Hz 不黑屏虚拟副屏与移动端触控）。",
      rolePhoneTab: "手机控电脑",
      roleTabletTab: "平板当副屏",
      roleDesktopTab: "电脑控电脑",
      rolePhoneTitle: "用 Android 手机遥控或延伸 Mac 与 Windows",
      rolePhonePair: "Android 10+ 手机 → macOS / Windows",
      rolePhoneDesc: "按手机比例动态生成独立虚拟副屏，实体主屏全程常亮不黑屏。内置触控板手势 2.0（不劫持系统边缘返回）、滚动哨兵全输入法中文/语音直注、实体与虚拟手柄双马达震动、USB-C 插线自动切有线以及硬件级刷指纹远程解锁。",
      rolePhoneCond: "边界条件：60/90/120Hz 取决于屏幕刷新率与链路带宽；Windows 虚拟副屏需免费开源驱动 MTT VDD / SudoVDA，手柄震动需 ViGEmBus；锁屏解锁需开启 macOS 屏幕共享或安装 Windows VelaHostService。",
      roleTabletTitle: "把 Android 平板 / 折叠屏变成 120Hz 无线扩展副屏",
      roleTabletPair: "Android 10+ 平板 → macOS / Windows",
      roleTabletDesc: "物理主屏保持亮屏可用，平板原位匹配分辨率与方向；搭配键鼠、触控板手势 2.0、Xbox/PS5/Switch Pro 手柄直通与手写笔压感倾角，插上 USB-C 自动优先有线低延迟隧道，弱网自动由 vela-rtc 与 AdaptivePlayoutPacer 平滑调度。",
      roleTabletCond: "边界条件：5GHz Wi-Fi 或 USB-C（电脑已装 adb 时宿主自动配置并自愈 adb reverse）可跑满高帧率低延迟；弱网由 DelayBoundedBbr / P2pDelayBoundedCubic + UnifiedRateController 闭环控码。",
      roleDesktopTitle: "Mac ↔ Windows / 同平台原生桌面互控（Desktop Viewer）",
      roleDesktopPair: "macOS / Windows → macOS / Windows",
      roleDesktopDesc: "一台电脑同时热待机连接最多 4 台 Mac / Windows 主机，硬解零拷贝渲染、原生低延迟音频、双向剪贴板，macOS 内置防熄屏与免驱 Xbox One 有线手柄 GIP 透传，Windows 内置 DXVA/D3D11 桌面互控。",
      roleDesktopCond: "边界条件：macOS 与 Windows 桌面 Viewer 均已内置于安装包中；Windows 虚拟手柄透传需在被控端安装免费开源 ViGEmBus 驱动。",
      shotPopoverTag: "macOS 菜单栏 · 实机截图",
      shotPopoverTitle: "静默常驻菜单栏，一扫即连",
      shotPopoverBody: "实时查看会话状态、隐私遮蔽一次性二维码、虚拟副屏开关与窗口幂等一键归位。",
      shotSettingsTag: "macOS 原生 SwiftUI 设置 · 实机截图",
      shotSettingsTitle: "精细可控，零冗余堆砌",
      shotSettingsBody: "管理虚拟副屏拼接位置、开机自启、LAN / Tailscale / iroh 网络指引、内置 Desktop Viewer 与 Stable / RC 双通道更新。",
      archTitle: "vela-rtc、零 VPN 传输与开源 Remote Computer Use",
      archLead: "共享纯 Rust 网络与媒体内核，三端严格封装于原生 SwiftUI、Win32/WebView2 与 Kotlin + NDK——零 Electron 臃肿、零账号、零遥测。",
      feat1Tag: "vela-rtc · RFC 9000 1200 B 地板",
      feat1Title: "弱网自适应实时媒体引擎",
      feat1Body: "融合 <code>DelayBoundedBbr</code>（Direct QUIC）与 <code>P2pDelayBoundedCubic</code>（<code>iroh</code> P2P）、<code>UnifiedRateController</code>、闭环 GCC、0-RTT Reed-Solomon FEC、平滑 <code>2.0 ms</code> Micro-Burst Pacer 与 IPv6 双栈。弱网丢包本地 0 ms 数学还原，局域网与 USB-C 保持零冗余 <code>StreamPerFrame</code>。",
      feat2Tag: "120Hz 零拷贝 · 不黑主屏",
      feat2Title: "原生虚拟副屏与弱网播放平滑",
      feat2Body: "macOS 采用 <code>CGVirtualDisplay</code> 与 <code>60s</code> 闭环 GOP 停滚文字锐化，Windows 采用稳态 VDD 与 10-bit HDR PQ，Android 采用零 GC NDK <code>AMediaCodec</code> 与 <code>AdaptivePlayoutPacer</code>。实体主屏全程常亮，断开连接窗口自动归位。",
      feat3Tag: "原生触控 · 硬件保险库",
      feat3Title: "触控手势、全输入法中文/语音与刷指纹解锁",
      feat3Body: "内置 Mac 级触控板手势 2.0（归还边缘返回）、滚动哨兵中文/语音直注（零剪贴板污染）、双马达实体/虚拟手柄，以及基于 <code>AndroidKeyStore</code> + <code>BiometricPrompt</code> 的硬件加密远程解锁（发送后立即清零内存）。",
      feat4Tag: "vela CLI · stdio vela mcp · SKILL.md",
      feat4Title: "开源 Remote Computer Use 底座",
      feat4Body: "包含只读青色引导层（<code>vela guide</code>）、<code>80ms</code> 熔断 AX/UIA 语义树（密码框零读取）、三级非侵入操作阶梯（L1 后台语义 / L2 虚拟显示沙盒 / L3 主屏）、默认 <code>dry-run</code> 安全门禁与全局双击 <code>Esc</code> 急停。",
      benchTitle: "同口径实测基准（rd-bench）",
      benchLead: "能力矩阵如实填列，所有跨竞品帧率、卡顿与延迟实测格严格留白，待同一台机器与同一网络实拍发布后回填。",
      benchPledge: "<strong>同口径铁律承诺：</strong>绝不将预编码传输仿真数字或伪造数值混入跨竞品对比表。基于未修改 <code>remote-desktop-benchmark</code> 的同硬件、同网络真机实拍（对比 Vela v0.8 与 TailRemote v2.1、Moonlight、Parsec、RustDesk、AnyDesk）正在录制中，完成后将随 40 Mbps 原始录屏、完整复现命令与 <code>SHA256SUMS.txt</code> 一并发布。",
      cmpColMetric: "维度 / 能力",
      cmpGroupCaps: "已核验能力对比",
      cmpRowWan: "弱网丢包恢复",
      cmpVelaWan: "DelayBoundedBbr / P2pDelayBoundedCubic + UnifiedRateController + vela-rtc (0-RTT RS FEC)",
      cmpRowVpn: "免 VPN 公网直连",
      cmpVelaVpn: "内置 iroh P2P + IPv6 双栈 + LAN",
      cmpRowVdd: "不黑主屏虚拟副屏",
      cmpVelaVdd: "macOS 原生 + Win VDD（自动归位）",
      cmpRowUsb: "USB-C 有线低延迟",
      cmpVelaUsb: "自动优先（adb reverse）",
      cmpRowMobile: "120Hz 移动端 + 平滑",
      cmpVelaMobile: "Android NDK + AdaptivePlayoutPacer + 输入法 + 震动",
      cmpRowAgent: "开源 Agent CLI / MCP",
      cmpVelaAgent: "vela CLI + mcp + vela guide + L1/L2/L3 + 双击 Esc",
      cmpRowLicense: "许可与遥测",
      cmpVelaLicense: "AGPL-3.0 + MIT 协议层 · 商业双许可 · 零遥测",
      cmpGroupBench: "同机同网 rd-bench 实测槽位",
      cmpRowLan: "LAN 120Hz / USB-C（0% 丢包）",
      cmpRow5g: "Mobile 5G WAN（60ms ± 20ms, 0.5%）",
      cmpRowReg: "Regional WAN（150ms, 1% 丢包）",
      cmpRowXcon: "Cross-Continent WAN（240ms, 2–3%）",
      cmpRowI2p: "Input-to-Photon 与 SSIM",
      tradeTitle: "坦诚局限：什么时候更适合选其他工具",
      trade1: "暂不支持 iOS / iPadOS 客户端 — 如当前需要 iPad 或 iPhone 观看端，建议选 TailRemote（浏览器）、Moonlight、RustDesk 或 AnyDesk。",
      trade2: "暂不支持 Linux 宿主 — 当前宿主端覆盖 macOS 15+（Apple Silicon）与 Windows 10 (2004+) / 11 (x64)。",
      trade3: "Windows 自适应虚拟副屏与手柄震动需配合免费开源驱动（<code>MTT VDD</code> / <code>SudoVDA</code> 与 <code>ViGEmBus</code>）。",
      trade4: "社区 macOS 构建当前采用 Ad-hoc 签名；手动 DMG 安装首次需执行一次解除隔离命令，运行 <code>./scripts/setup-local-signing.sh</code> 可在更新后保留 TCC 权限。",
      dlTitle: "下载与 Gatekeeper 首次启动指引",
      dlLead: "Pre-GA 防 404 分阶段路由：Stable 通道始终指向已上线的正式版发布页，v0.8.0-rc.1 预发布通道直链包含 vela-rtc 与 vela CLI/MCP 的实锤产物。",
      detectedPill: "当前系统",
      dlMacTitle: "macOS 宿主与桌面 Viewer",
      platMacBody: "Apple Silicon 原生宿主，支持 2x HiDPI CGVirtualDisplay 不黑屏虚拟副屏、60s 闭环 GOP 停滚锐化、内置 vela CLI/MCP 与桌面 Viewer（最多 4 台热待机）。",
      chanRcLabel: "v0.8.0-rc.1 预发布 · 已上线",
      chanStableLabel: "Stable GA · Homebrew（仅同步正式版）",
      dlStableDmg: "最新稳定版 (.dmg)",
      dlWinTitle: "Windows 宿主与桌面 Viewer",
      platWinBody: "事件驱动 DXGI 采集与 NVENC 10-bit HDR PQ 编码，搭配稳态 VDD 虚拟副屏、VelaHostService 锁屏/UAC 解锁与内置桌面互控 Viewer（Win ↔ Win / Mac）。",
      winRcFiles: "Vela-0.8.0-rc.1-win64-setup.exe · Vela-windows-x64-portable.zip",
      dlRcSetup: "RC 安装版 (.exe)",
      dlRcZip: "便携版 (.zip)",
      chanStableWinLabel: "Stable GA · Pre-GA 防 404 安全入口",
      winCardFiles: "GA 目标包：Vela-0.8.0-win64-setup.exe · 便携版：Vela-windows-x64-portable.zip",
      dlStablePage: "最新正式版发布页 ↗",
      dlStableZip: "稳定便携版 (.zip)",
      dlAndroidTitle: "Android 客户端",
      platAndroidBody: "零 GC NDK 120Hz 硬件解码与 AdaptivePlayoutPacer 弱网平滑、AAudio 低延迟音频、触控板手势 2.0、滚动哨兵中文/语音输入法、双马达手柄与硬件指纹解锁。",
      dlRcApk: "RC 安装包 (.apk)",
      chanStableAndroidLabel: "Stable GA · USB-C 极速有线",
      dlStableApk: "最新稳定版 (.apk)",
      cmdMac: "brew install --cask --no-quarantine surfire/tap/vela",
      cmdAndroid: "adb reverse tcp:47891 tcp:47891",
      gkTitle: "macOS Gatekeeper 首次打开提示",
      gkBody: "社区 macOS 构建目前为 Ad-hoc 签名，Homebrew Stable 仅同步正式版 GA。若手动从 DMG 将 <code>VelaHost.app</code> 拖入 <code>/Applications</code>，首次打开前请执行一次：",
      signTitle: "应用内更新保留「屏幕录制」与「辅助功能」权限",
      signBody: "在源码目录运行一次本地签名脚本建立持久签名证书，后续通过 Ed25519 校验的应用内更新将自动保留 macOS TCC 授权：",
      verifySummary: "校验 SHA256SUMS.txt 与 Ed25519 更新清单签名",
      verifyIntro: "每个版本均发布 <code>SHA256SUMS.txt</code> 及 Ed25519 签名的 <code>vela-update-*.json.sig</code> 清单。请先从 <a href=\"https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1\" target=\"_blank\" rel=\"noopener noreferrer\">v0.8.0-rc.1 发布页 ↗</a>（或 <a href=\"https://github.com/Surfire/Vela/releases/latest\" target=\"_blank\" rel=\"noopener noreferrer\">最新正式版 ↗</a>）下载校验文件，再运行以下命令。",
      faqTitle: "常见问题",
      faqLead: "关于 macOS 签名、分层开源协议、免 VPN 组网、实测榜单口径与 Windows 驱动前置条件的直接解答。",
      faq1Q: "为什么 macOS 首次打开会有安全提示？更新后如何不丢权限？",
      faq1A: "社区 macOS 构建当前采用 Ad-hoc 签名而非 Apple 公证。手动拖入 DMG 后执行一次 <code>xattr -dr com.apple.quarantine /Applications/VelaHost.app</code> 即可（Stable GA 也可用 Homebrew <code>--no-quarantine</code>）。运行一次 <code>./scripts/setup-local-signing.sh</code> 建立本机持久证书后，未来应用内更新将自动保留屏幕录制与辅助功能权限。",
      faq2Q: "为什么 v0.8+ 采用 GNU AGPL-3.0-or-later + MIT 而不是纯 MIT？",
      faq2A: "<code>v0.8+</code> 核心引擎与应用采用 <strong>GNU AGPL-3.0-or-later</strong>（另提供商业双许可供闭源 OEM 或企业集成），避免闭源换皮或封闭付费中继 SaaS 直接拿走 <code>vela-rtc</code> 却不回馈社区。<code>vela-protocol</code>、<code>SKILL.md</code> 与文档继续保持 <strong>MIT</strong>，<code>v0.1–v0.7.x</code> 历史版本永久维持 MIT（绝不追溯）。",
      faq3Q: "异地远程连接一定要安装 Tailscale 或其他 VPN 吗？",
      faq3A: "不需要。Vela 内置 <code>iroh</code> P2P 打洞、IPv6 双栈直连竞速与局域网 mDNS 发现（<code>_vela._udp</code>），插线自动优先走 <code>adb reverse tcp:47891 tcp:47891</code>。如果你已经在使用 Tailscale、WireGuard 或代理 TUN，Vela 会透明复用且绝不抢占 Android 唯一的 <code>VpnService</code> 槽位。",
      faq4Q: "为什么跨竞品 rd-bench 实测数据尚未公布？",
      faq4A: "我们拒绝将预编码传输仿真数据与竞品真机实拍混在同一张表里。基于未修改 <code>remote-desktop-benchmark</code> 的同硬件、同网络真机连续实拍（对比 Vela v0.8 与 TailRemote v2.1、Moonlight、Parsec、RustDesk、AnyDesk）正在录制中，完成后将随完整复现命令、40 Mbps 原始录屏与 <code>SHA256SUMS.txt</code> 一并发布。",
      faq5Q: "Windows 虚拟副屏、手柄震动与刷指纹锁屏解锁需要什么前置条件？",
      faq5A: "Windows 自适应不黑屏虚拟副屏依赖免费开源的 <code>MTT VDD</code> 或 <code>SudoVDA</code>，手柄双马达震动依赖 <code>ViGEmBus</code>。远程刷指纹解锁需按需开启 macOS 屏幕共享（Apple RFB）或在 Windows 安装向导中勾选 <code>VelaHostService</code>；可选保存的凭据严格锁在硬件级 <code>AndroidKeyStore</code> 并绑定 <code>BiometricPrompt</code>。",
      proPill: "可选商业伴侣 · 预告",
      proTitle: "Vela Pro Live",
      proBody1: "<code>Surfire/Vela</code> 已完整包含开源 120Hz 远程显示、纯 Rust <code>vela-rtc</code> 引擎、零 VPN 传输、不黑屏虚拟副屏、硬件外设支持与 <code>vela</code> CLI/MCP 底座。",
      proBody2: "基于 Vela 构建的可选商业伴侣（本地 Apple Silicon 或 BYOK 实时语音视觉桌面副驾与 macOS 刘海 HUD）计划后续独立预告，早鸟通道将随预览版在本页公布。",
      surfireEyebrow: "Also from Surfire · 同厂开源",
      surfireDesc: "毫秒级全盘文件搜索、打开/保存弹窗秒切、PDF 高亮与免费离线 AI（macOS & Windows，原生 Rust，MIT 开源）。",
      surfireCta: "前往 GitHub 查看 Lumen ↗",
      footerBrand: "Vela v0.8.0 · GNU AGPL-3.0-or-later（核心与应用）· MIT（协议、SKILL.md 与文档）· 商业双许可 · 零遥测",
      footReleases: "发行版",
      footArch: "架构文档",
      footVerify: "验证矩阵",
      footSecurity: "安全策略",
      footLicense: "许可协议",
      footI18nLabel: "多语言 README：",
      themeToggleAria: "切换浅色或深色外观"
    },
    en: {
      pageTitle: "Vela — 120Hz Non-Blackout Second Display & Zero-VPN Remote Desktop",
      pageDescription: "Turn your Android tablet or phone into a 120Hz non-blackout second display and zero-VPN remote desktop for macOS and Windows. Pure-Rust vela-rtc (DelayBoundedBbr / P2pDelayBoundedCubic + UnifiedRateController + GCC + 0-RTT Reed-Solomon FEC + 1200 B anti-stall floor), AdaptivePlayoutPacer, and open-source vela CLI/MCP. GNU AGPL-3.0-or-later core with Commercial Dual-License; MIT protocol, SKILL.md, and docs.",
      skip: "Skip to main content",
      navDemos: "Demos",
      navDownload: "Download",
      navArch: "Architecture",
      navBench: "Benchmarks",
      navFaq: "FAQ",
      langSelectAria: "Language",
      heroBadge: "v0.8.0 · macOS 15+ · Windows 10/11 · Android 10+ · AGPL-3.0 + MIT Protocol",
      heroRcPill: "v0.8.0-rc.1 Prerelease Live ↗",
      heroBenchSlot: "Same-machine rd-bench results →",
      heroTitle: "Turn your Android tablet or phone into a 120Hz non-blackout second display & zero-VPN remote desktop.",
      heroSubtitle: "Pure-Rust vela-rtc (0-RTT Reed-Solomon FEC + 1200 B anti-stall tunnel floor) keeps cross-continent WAN smooth, while LAN and USB-C run zero-copy at 120Hz — zero accounts, zero telemetry.",
      ctaMac: "macOS RC (.dmg)",
      ctaWin: "Windows Releases",
      ctaAndroid: "Android RC (.apk)",
      ctaAllChannels: "RC & Stable Guide",
      skillLabel: "Install with an AI coding agent",
      skillPrompt: "Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.",
      copyBtn: "Copy",
      copyBtnShort: "Copy",
      copiedBtn: "Copied",
      demoSlotText: "20s real-hardware two-cut demo slot (Cut 1: high-loss WAN split-screen · Cut 2: 120Hz non-blackout virtual display & mobile touch).",
      rolePhoneTab: "Phone → PC",
      roleTabletTab: "Tablet Display",
      roleDesktopTab: "Desktop ↔ PC",
      rolePhoneTitle: "Control or extend your Mac & Windows from an Android phone",
      rolePhonePair: "Android 10+ Phone → macOS / Windows",
      rolePhoneDesc: "Spawns an adaptive virtual display matching your phone aspect ratio without blacking out your physical monitor. Includes Touchpad Gestures 2.0 (edge-back safe), rolling-sentinel CJK/voice IME, hardware & virtual gamepads with rumble, USB-C auto-switch, and biometric lock-screen unlock.",
      rolePhoneCond: "Bounds: 60/90/120Hz depends on panel refresh rate and link bandwidth. Windows virtual displays use open-source MTT VDD / SudoVDA; gamepad rumble uses ViGEmBus; remote unlock uses macOS Screen Sharing or Windows VelaHostService.",
      roleTabletTitle: "Turn your Android tablet or foldable into a 120Hz wireless second display",
      roleTabletPair: "Android 10+ Tablet → macOS / Windows",
      roleTabletDesc: "Keeps your physical desktop lit while extending onto your tablet with matching aspect ratio and rotation. Supports keyboards/mice, Touchpad Gestures 2.0, Xbox/PS5/Switch Pro controllers, stylus tilt/pressure, USB-C auto-priority, and vela-rtc + AdaptivePlayoutPacer WAN smoothing.",
      roleTabletCond: "Bounds: 5GHz Wi-Fi or wired USB-C (auto-configured & self-healed when adb is installed on host) delivers full low-latency framerates; lossy WAN is governed by DelayBoundedBbr / P2pDelayBoundedCubic + UnifiedRateController.",
      roleDesktopTitle: "Native Desktop-to-Desktop Viewer (Mac ↔ Windows / Same OS)",
      roleDesktopPair: "macOS / Windows → macOS / Windows",
      roleDesktopDesc: "Keep up to 4 Mac or Windows hosts in hot standby with zero-copy hardware decode, native low-latency audio, bidirectional clipboard, macOS keep-awake + driverless Xbox One USB GIP passthrough, and built-in Windows DXVA/D3D11 viewing.",
      roleDesktopCond: "Bounds: Native Desktop Viewers are built into both macOS and Windows packages; Windows virtual controller injection requires the free open-source ViGEmBus driver on the host.",
      shotPopoverTag: "macOS Menu Bar · Real Capture",
      shotPopoverTitle: "Quiet menu bar control, ready in one scan",
      shotPopoverBody: "Live session status, privacy-masked one-time QR pairing, virtual display toggle, and idempotent window return.",
      shotSettingsTag: "macOS Native SwiftUI Settings · Real Capture",
      shotSettingsTitle: "Precise settings, zero clutter",
      shotSettingsBody: "Manage virtual display placement, login launch, LAN / Tailscale / iroh guidance, built-in Desktop Viewer, and Stable / RC updates.",
      archTitle: "vela-rtc, zero-VPN transport & open-source Remote Computer Use",
      archLead: "Shared pure-Rust networking and media core wrapped strictly in native SwiftUI, Win32/WebView2, and Kotlin + NDK clients — zero Electron overhead, zero accounts, zero telemetry.",
      feat1Tag: "vela-rtc · RFC 9000 1200 B Floor",
      feat1Title: "Lossy-WAN adaptive media engine",
      feat1Body: "Pairs <code>DelayBoundedBbr</code> (Direct QUIC) and <code>P2pDelayBoundedCubic</code> (<code>iroh</code> P2P) with <code>UnifiedRateController</code>, closed-loop GCC, 0-RTT Reed-Solomon FEC, a smooth <code>2.0 ms</code> Micro-Burst Pacer, and IPv6 dual-stack. Reconstructs dropped shards locally in 0 ms on lossy WAN while keeping LAN and USB-C on zero-overhead <code>StreamPerFrame</code>.",
      feat2Tag: "120Hz Zero-Copy · Non-Blackout",
      feat2Title: "Native virtual displays & playout smoothing",
      feat2Body: "Uses <code>CGVirtualDisplay</code> with <code>60s</code> closed-GOP post-scroll sharpness on macOS, stabilized VDD with 10-bit HDR PQ on Windows, and zero-GC NDK <code>AMediaCodec</code> plus <code>AdaptivePlayoutPacer</code> on Android. Physical monitors stay lit and windows return cleanly on disconnect.",
      feat3Tag: "Mobile Input · Hardware Vault",
      feat3Title: "Touch gestures, CJK/voice IME & biometric unlock",
      feat3Body: "Ships Mac-grade Touchpad Gestures 2.0 (edge-back safe), rolling-sentinel CJK/voice IME with zero clipboard pollution, dual-rumble hardware/virtual gamepads, and lock-screen unlock backed by <code>AndroidKeyStore</code> + <code>BiometricPrompt</code> (zeroed immediately after send).",
      feat4Tag: "vela CLI · stdio vela mcp · SKILL.md",
      feat4Title: "Open-source Remote Computer Use foundation",
      feat4Body: "Includes the read-only cyan guidance overlay (<code>vela guide</code>), an <code>80ms</code> circuit-breaker AX/UIA semantic tree (hard zero password reads), 3-level Action Ladder (L1 semantic background / L2 virtual display sandbox / L3 primary display), default <code>dry-run</code> Safety Gate, and global Double-<code>Esc</code> emergency kill switch.",
      benchTitle: "Same-methodology benchmarks (rd-bench)",
      benchLead: "Honest cross-app comparisons with verified capabilities filled in and every live throughput/freeze/latency measurement held strictly open until identical hardware runs are published.",
      benchPledge: "<strong>Same-Methodology Pledge:</strong> Zero fabricated or pre-encoded transport simulation numbers are mixed into cross-competitor tables. Same-hardware, same-network live screen-capture runs using unmodified <code>remote-desktop-benchmark</code> — comparing Vela v0.8 against TailRemote v2.1, Moonlight, Parsec, RustDesk, and AnyDesk — are currently being captured and will be published with raw 40 Mbps recordings, full reproduction commands, and <code>SHA256SUMS.txt</code>.",
      cmpColMetric: "Metric / Capability",
      cmpGroupCaps: "Verified Capabilities",
      cmpRowWan: "Lossy WAN recovery",
      cmpVelaWan: "DelayBoundedBbr / P2pDelayBoundedCubic + UnifiedRateController + vela-rtc (0-RTT RS FEC)",
      cmpRowVpn: "Zero-VPN remote access",
      cmpVelaVpn: "Built-in iroh P2P + IPv6 dual-stack + LAN",
      cmpRowVdd: "Non-blackout virtual display",
      cmpVelaVdd: "macOS native + Win VDD (auto return)",
      cmpRowUsb: "USB-C wired low-latency",
      cmpVelaUsb: "Auto-priority (adb reverse)",
      cmpRowMobile: "120Hz mobile + smoothing",
      cmpVelaMobile: "Android NDK + AdaptivePlayoutPacer + IME + Rumble",
      cmpRowAgent: "Open-source Agent CLI / MCP",
      cmpVelaAgent: "vela CLI + mcp + vela guide + L1/L2/L3 + Double-Esc",
      cmpRowLicense: "License & telemetry",
      cmpVelaLicense: "AGPL-3.0 + MIT Protocol · Dual-License · Zero telemetry",
      cmpGroupBench: "Live rd-bench Capture Slots (Same Machine & Network)",
      cmpRowLan: "LAN 120Hz / USB-C (0% loss)",
      cmpRow5g: "Mobile 5G WAN (60ms ± 20ms, 0.5%)",
      cmpRowReg: "Regional WAN (150ms, 1% loss)",
      cmpRowXcon: "Cross-Continent WAN (240ms, 2–3%)",
      cmpRowI2p: "Input-to-Photon & SSIM",
      tradeTitle: "Tradeoffs & when to pick something else",
      trade1: "No iOS / iPadOS viewer yet — pick TailRemote (browser), Moonlight, RustDesk, or AnyDesk if you need iPad or iPhone today.",
      trade2: "No Linux host yet — hosts currently support macOS 15+ (Apple Silicon) and Windows 10 (2004+) / 11 (x64).",
      trade3: "Windows adaptive virtual displays and gamepad rumble rely on free open-source third-party drivers (<code>MTT VDD</code> / <code>SudoVDA</code> and <code>ViGEmBus</code>).",
      trade4: "Community macOS builds are currently ad-hoc signed; clear quarantine once on manual DMG install and run <code>./scripts/setup-local-signing.sh</code> to preserve TCC permissions across updates.",
      dlTitle: "Download & Gatekeeper guide",
      dlLead: "Pre-GA anti-404 routing: Stable links always resolve to the live GA release page, while v0.8.0-rc.1 prerelease links point directly to verified assets containing vela-rtc and vela CLI/MCP.",
      detectedPill: "Your OS",
      dlMacTitle: "macOS Host & Viewer",
      platMacBody: "Apple Silicon host with non-intrusive 2x HiDPI CGVirtualDisplay, 60s closed-GOP sharpness boost, bundled vela CLI/MCP, and built-in Desktop Viewer (up to 4 hot-standby hosts).",
      chanRcLabel: "v0.8.0-rc.1 Prerelease · Live",
      chanStableLabel: "Stable GA · Homebrew (tracks GA)",
      dlStableDmg: "Latest Stable (.dmg)",
      dlWinTitle: "Windows Host & Viewer",
      platWinBody: "Event-driven DXGI capture with NVENC 10-bit HDR PQ, stabilized VDD virtual displays, VelaHostService Winlogon/UAC unlock, and built-in Desktop Viewer (Win ↔ Win / Mac).",
      winRcFiles: "Vela-0.8.0-rc.1-win64-setup.exe · Vela-windows-x64-portable.zip",
      dlRcSetup: "RC Setup (.exe)",
      dlRcZip: "Portable (.zip)",
      chanStableWinLabel: "Stable GA · Pre-GA Safe",
      winCardFiles: "GA target: Vela-0.8.0-win64-setup.exe · Portable: Vela-windows-x64-portable.zip",
      dlStablePage: "Latest Stable Page ↗",
      dlStableZip: "Stable Portable (.zip)",
      dlAndroidTitle: "Android Viewer",
      platAndroidBody: "Zero-GC NDK 120Hz hardware decode with AdaptivePlayoutPacer, AAudio low-latency sound, Touchpad Gestures 2.0, rolling-sentinel CJK/voice IME, dual-rumble gamepads, and biometric vault.",
      dlRcApk: "RC APK (.apk)",
      chanStableAndroidLabel: "Stable GA · USB-C Fast Path",
      dlStableApk: "Latest Stable (.apk)",
      cmdMac: "brew install --cask --no-quarantine surfire/tap/vela",
      cmdAndroid: "adb reverse tcp:47891 tcp:47891",
      gkTitle: "macOS Gatekeeper first-open notice",
      gkBody: "Community macOS builds are currently ad-hoc signed, and Homebrew stable tracks GA releases only. After dragging <code>VelaHost.app</code> from a manual DMG into <code>/Applications</code>, clear quarantine once:",
      signTitle: "Keep Screen Recording & Accessibility across updates",
      signBody: "Run the local signing helper once from a repo checkout to create a persistent local identity so macOS preserves TCC grants after future Ed25519-verified in-app updates:",
      verifySummary: "Verify SHA256SUMS.txt & Ed25519-signed update manifests",
      verifyIntro: "Every release publishes <code>SHA256SUMS.txt</code> alongside Ed25519-signed <code>vela-update-*.json.sig</code> manifests. Download checksums from the <a href=\"https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1\" target=\"_blank\" rel=\"noopener noreferrer\">v0.8.0-rc.1 release page ↗</a> (or <a href=\"https://github.com/Surfire/Vela/releases/latest\" target=\"_blank\" rel=\"noopener noreferrer\">Latest Stable ↗</a>) before running the commands below.",
      faqTitle: "Frequently asked questions",
      faqLead: "Direct answers on macOS signing, licensing, zero-VPN connectivity, benchmark status, and Windows prerequisites.",
      faq1Q: "Why does macOS show a warning on first launch, and how do I keep permissions after updates?",
      faq1A: "Community macOS builds are currently ad-hoc signed rather than Apple-notarized. Run <code>xattr -dr com.apple.quarantine /Applications/VelaHost.app</code> once after a manual DMG copy (or install Stable GA via Homebrew with <code>--no-quarantine</code>). Running <code>./scripts/setup-local-signing.sh</code> once creates a persistent local certificate so macOS preserves Screen Recording and Accessibility grants across Ed25519-verified in-app updates.",
      faq2Q: "Why does v0.8+ use GNU AGPL-3.0-or-later plus MIT instead of pure MIT?",
      faq2A: "Core engine and apps in <code>v0.8+</code> use <strong>GNU AGPL-3.0-or-later</strong> (with a Commercial Dual-License option for closed-source OEM or enterprise redistribution) to prevent proprietary rebrands or closed relay SaaS clones from taking <code>vela-rtc</code> without contributing back. <code>vela-protocol</code>, <code>SKILL.md</code>, and documentation stay <strong>MIT</strong>, and all historical <code>v0.1–v0.7.x</code> releases remain permanently MIT (non-retroactive).",
      faq3Q: "Do I need Tailscale or a separate VPN account to connect remotely?",
      faq3A: "No. Vela includes built-in <code>iroh</code> P2P hole-punching, IPv6 dual-stack direct racing, and mDNS LAN discovery (<code>_vela._udp</code>), plus USB-C wired priority via <code>adb reverse tcp:47891 tcp:47891</code>. If you already run Tailscale, WireGuard, or a proxy TUN, Vela reuses it transparently and never hijacks Android's single <code>VpnService</code> slot.",
      faq4Q: "Why are cross-competitor rd-bench numbers not published yet?",
      faq4A: "We refuse to mix pre-encoded transport simulation numbers with live screen-capture results from other apps. Back-to-back live runs on the same Mac, receiver, and network (Vela v0.8 vs TailRemote v2.1, Moonlight, Parsec, RustDesk, and AnyDesk) using unmodified <code>remote-desktop-benchmark</code> are currently being captured and will be published with full reproduction commands, raw 40 Mbps recordings, and <code>SHA256SUMS.txt</code>.",
      faq5Q: "What optional prerequisites are needed for Windows virtual displays, rumble, and biometric unlock?",
      faq5A: "Windows adaptive non-blackout virtual displays use free open-source <code>MTT VDD</code> or <code>SudoVDA</code>, and gamepad vibration uses <code>ViGEmBus</code>. Remote biometric lock-screen unlock requires enabling macOS Screen Sharing (Apple RFB) or opting into <code>VelaHostService</code> during Windows setup; optional unlock credentials stay strictly inside hardware-backed <code>AndroidKeyStore</code> bound to <code>BiometricPrompt</code>.",
      proPill: "Optional Commercial Companion · Preview",
      proTitle: "Vela Pro Live",
      proBody1: "<code>Surfire/Vela</code> includes the complete open-source 120Hz remote display, pure-Rust <code>vela-rtc</code> engine, zero-VPN transport, non-blackout virtual displays, hardware peripherals, and <code>vela</code> CLI/MCP base.",
      proBody2: "An optional commercial companion — featuring a real-time local Apple Silicon (or BYOK) voice + vision desktop copilot and macOS notch live HUD — is planned as a separate preview release; early-access announcements will be published here.",
      surfireEyebrow: "Also from Surfire",
      surfireDesc: "Millisecond whole-disk file search, Open/Save Quick Switch, PDF highlight & free offline AI for macOS & Windows — native Rust (MIT).",
      surfireCta: "Explore Lumen on GitHub ↗",
      footerBrand: "Vela v0.8.0 · GNU AGPL-3.0-or-later (Core & Apps) · MIT (Protocol, SKILL.md & Docs) · Commercial Dual-License · Zero Telemetry",
      footReleases: "Releases",
      footArch: "Architecture",
      footVerify: "Verification Matrix",
      footSecurity: "Security",
      footLicense: "License",
      footI18nLabel: "README Languages:",
      themeToggleAria: "Toggle light or dark appearance"
    }
  };

  var LOCALE_NOTICES = {
    "zh-TW": {
      text: "網站介面目前提供英文與簡體中文完整版本，完整繁體中文說明請見 README。",
      linkLabel: "閱讀繁體中文 README ↗",
      href: "https://github.com/Surfire/Vela/blob/main/docs/i18n/README.zh-TW.md"
    },
    ja: {
      text: "Web サイトは現在英語・簡体字中国語で提供しています。日本語ドキュメントは README をご覧ください。",
      linkLabel: "日本語 README を開く ↗",
      href: "https://github.com/Surfire/Vela/blob/main/docs/i18n/README.ja.md"
    },
    ko: {
      text: "웹사이트는 현재 영어와 중국어 간체를 제공합니다. 한국어 문서는 README에서 확인하세요.",
      linkLabel: "한국어 README 보기 ↗",
      href: "https://github.com/Surfire/Vela/blob/main/docs/i18n/README.ko.md"
    },
    de: {
      text: "Die Website ist derzeit auf Englisch und Chinesisch verfügbar. Die deutsche Dokumentation findest du in der README.",
      linkLabel: "Deutsche README öffnen ↗",
      href: "https://github.com/Surfire/Vela/blob/main/docs/i18n/README.de.md"
    },
    fr: {
      text: "Le site est actuellement proposé en anglais et en chinois simplifié. Consultez le README en français.",
      linkLabel: "Lire le README français ↗",
      href: "https://github.com/Surfire/Vela/blob/main/docs/i18n/README.fr.md"
    },
    es: {
      text: "El sitio está disponible actualmente en inglés y chino simplificado. Consulta el README en español.",
      linkLabel: "Abrir README en español ↗",
      href: "https://github.com/Surfire/Vela/blob/main/docs/i18n/README.es.md"
    },
    "pt-BR": {
      text: "O site está disponível atualmente em inglês e chinês simplificado. Consulte o README em português.",
      linkLabel: "Abrir README em português ↗",
      href: "https://github.com/Surfire/Vela/blob/main/docs/i18n/README.pt-BR.md"
    }
  };

  var root = document.documentElement;
  var langSelect = document.getElementById("lang-select");
  var localeNotice = document.getElementById("locale-notice");
  var localeNoticeText = document.getElementById("locale-notice-text");
  var localeNoticeLink = document.getElementById("locale-notice-link");
  var themeToggle = document.getElementById("theme-toggle");
  var roleTabs = document.querySelectorAll(".role-tab, .hero-tab");
  var rolePanel = document.getElementById("role-panel");
  var roleTitle = document.getElementById("role-title");
  var rolePair = document.getElementById("role-pair");
  var roleDesc = document.getElementById("role-desc");
  var roleCond = document.getElementById("role-cond");
  var copyButtons = document.querySelectorAll(".copy-btn[data-copy-target]");
  var copyTimers = {};

  var ua = (navigator.platform || "") + " " + (navigator.userAgent || "");
  var detectedOs = /Android/i.test(ua) ? "android" : (/Win/i.test(ua) ? "windows" : "macos");
  var activeRole = "phone";

  function resolveLocale() {
    var loc = root.dataset.locale || "en";
    if (loc === "zh") return "zh-CN";
    if (loc === "zh-CN" || loc === "en" || LOCALE_NOTICES[loc]) return loc;
    return "en";
  }

  function resolveLang() {
    return resolveLocale() === "zh-CN" ? "zh" : "en";
  }

  function resolveTheme() {
    if (root.dataset.theme === "dark" || root.dataset.theme === "light") {
      return root.dataset.theme;
    }
    var dq = window.matchMedia ? window.matchMedia("(prefers-color-scheme: dark)") : null;
    return dq && dq.matches ? "dark" : "light";
  }

  function syncRolePanel() {
    var dict = COPY[resolveLang()] || COPY.en;
    var i;
    for (i = 0; i < roleTabs.length; i++) {
      var tab = roleTabs[i];
      var selected = tab.dataset.role === activeRole;
      tab.classList.toggle("is-active", selected);
      tab.setAttribute("aria-selected", selected ? "true" : "false");
    }
    var prefix = activeRole === "tablet" ? "roleTablet" : (activeRole === "desktop" ? "roleDesktop" : "rolePhone");
    if (rolePanel) rolePanel.setAttribute("aria-labelledby", "role-tab-" + activeRole);
    if (roleTitle && dict[prefix + "Title"]) roleTitle.textContent = dict[prefix + "Title"];
    if (rolePair && dict[prefix + "Pair"]) rolePair.textContent = dict[prefix + "Pair"];
    if (roleDesc && dict[prefix + "Desc"]) roleDesc.textContent = dict[prefix + "Desc"];
    if (roleCond && dict[prefix + "Cond"]) roleCond.textContent = dict[prefix + "Cond"];
  }

  function syncLocaleNotice() {
    if (!localeNotice || !localeNoticeText || !localeNoticeLink) return;
    var info = LOCALE_NOTICES[resolveLocale()];
    if (!info) {
      localeNotice.hidden = true;
      return;
    }
    localeNoticeText.textContent = info.text;
    localeNoticeLink.textContent = info.linkLabel;
    localeNoticeLink.setAttribute("href", info.href);
    localeNotice.hidden = false;
  }

  function syncDetectedOs() {
    var ctaMap = {
      macos: document.getElementById("cta-mac-download"),
      windows: document.getElementById("cta-win-download"),
      android: document.getElementById("cta-android-download")
    };
    var keys = ["macos", "windows", "android"];
    var i;
    for (i = 0; i < keys.length; i++) {
      var key = keys[i];
      var cta = ctaMap[key];
      if (cta) {
        cta.classList.toggle("btn-primary", key === detectedOs);
        cta.classList.toggle("btn-secondary", key !== detectedOs);
      }
    }
    var cards = document.querySelectorAll("[data-platform-card]");
    for (i = 0; i < cards.length; i++) {
      var card = cards[i];
      var isMatch = card.getAttribute("data-platform-card") === detectedOs;
      card.classList.toggle("is-recommended", isMatch);
      var pill = card.querySelector(".detected-pill");
      if (pill) pill.hidden = !isMatch;
    }
  }

  function applyCopy() {
    var locale = resolveLocale();
    var dict = COPY[resolveLang()] || COPY.en;
    document.title = dict.pageTitle;
    var metaDesc = document.querySelector('meta[name="description"]');
    if (metaDesc) metaDesc.setAttribute("content", dict.pageDescription);
    if (themeToggle) themeToggle.setAttribute("aria-label", dict.themeToggleAria);
    if (langSelect && langSelect.value !== locale) langSelect.value = locale;

    var nodes = document.querySelectorAll("[data-i18n]");
    for (var i = 0; i < nodes.length; i++) {
      var el = nodes[i];
      var key = el.getAttribute("data-i18n");
      if (!key || !Object.prototype.hasOwnProperty.call(dict, key)) continue;
      var value = dict[key];
      if (value.indexOf("<") !== -1) {
        el.innerHTML = value;
      } else {
        el.textContent = value;
      }
    }

    syncRolePanel();
    syncLocaleNotice();
  }

  function copyText(text, onDone) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(onDone, function () {
        fallbackCopy(text, onDone);
      });
      return;
    }
    fallbackCopy(text, onDone);
  }

  function fallbackCopy(text, onDone) {
    try {
      var ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.left = "-9999px";
      document.body.appendChild(ta);
      ta.select();
      document.execCommand("copy");
      document.body.removeChild(ta);
      onDone();
    } catch (e) {}
  }

  if (langSelect) {
    langSelect.addEventListener("change", function () {
      var next = langSelect.value || "en";
      root.dataset.locale = next;
      root.dataset.lang = next === "zh-CN" ? "zh" : "en";
      root.lang = next;
      try {
        localStorage.setItem("vela-lang", next);
      } catch (e) {}
      applyCopy();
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

  for (var t = 0; t < roleTabs.length; t++) {
    (function (idx) {
      var tab = roleTabs[idx];
      tab.addEventListener("click", function () {
        activeRole = tab.dataset.role || "phone";
        syncRolePanel();
      });
      tab.addEventListener("keydown", function (ev) {
        if (ev.key !== "ArrowRight" && ev.key !== "ArrowLeft") return;
        ev.preventDefault();
        var dir = ev.key === "ArrowRight" ? 1 : -1;
        var nextIdx = (idx + dir + roleTabs.length) % roleTabs.length;
        var nextTab = roleTabs[nextIdx];
        activeRole = nextTab.dataset.role || "phone";
        syncRolePanel();
        nextTab.focus();
      });
    })(t);
  }

  for (var c = 0; c < copyButtons.length; c++) {
    (function (btn) {
      var targetId = btn.getAttribute("data-copy-target");
      btn.addEventListener("click", function () {
        var target = targetId ? document.getElementById(targetId) : null;
        if (!target) return;
        var text = (target.textContent || "").trim();
        if (!text) return;
        copyText(text, function () {
          var dict = COPY[resolveLang()] || COPY.en;
          var labelEl = btn.querySelector("[data-copy-label]");
          var origKey = labelEl ? labelEl.getAttribute("data-i18n") : null;
          btn.classList.add("copied");
          if (labelEl) labelEl.textContent = dict.copiedBtn;
          if (copyTimers[targetId]) clearTimeout(copyTimers[targetId]);
          copyTimers[targetId] = setTimeout(function () {
            btn.classList.remove("copied");
            if (labelEl && origKey && dict[origKey]) {
              labelEl.textContent = dict[origKey];
            }
          }, 1800);
        });
      });
    })(copyButtons[c]);
  }

  syncDetectedOs();
  applyCopy();
})();
