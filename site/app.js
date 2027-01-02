(function () {
  var COPY = {
    zh: {
      pageTitle: "Vela — 不黑屏、免 VPN、跨国弱网也丝滑的开源副屏与远程桌面",
      pageDescription: "把手机、平板或另一台电脑变成 120Hz 高清扩展屏。免账号、零订阅、不黑主屏，高铁 5G 与跨国高丢包下不卡成 PPT，自带开源 AI 远程控机底座。v0.8+ 核心采用 GNU AGPL-3.0-or-later，协议与文档保持 MIT。",
      skip: "跳到主要内容",
      navFeatures: "核心优势",
      navBench: "实测数据",
      navDownload: "下载",
      navArch: "底层原理",
      navFaq: "常见问题",
      langSelectAria: "选择语言",
      heroBadge: "v0.9.1-rc.1 · macOS 15+ · Windows 10/11 · Android 10+ · AGPL-3.0 + MIT 协议层",
      heroRcPill: "v0.9.1-rc.1 候选版已上线 ↗",
      heroBenchPill: "240ms/2% 丢包 56.3 fps · 中美跨洋 IPv6 47.8 fps · 120Hz 有线/局域网 →",
      heroTitle: "不黑屏、免 VPN、跨国弱网也丝滑的开源副屏与远程桌面",
      heroSubtitle: "把手机、平板或另一台电脑变成 120Hz 高清扩展屏。免账号、零订阅、不经过第三方云中转；高铁 5G 与跨国高丢包下不卡成 PPT，还自带开源 AI 远程控机底座，让 AI 在虚拟副屏里干活、不抢你鼠标。",
      ctaMac: "macOS 下载 (.dmg)",
      ctaWin: "Windows 下载 (.exe)",
      ctaAndroid: "Android 下载 (.apk)",
      ctaBenchmarks: "查看实测数据",
      skillLabel: "让 AI 编程 Agent 自动安装并验证",
      skillPrompt: "Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.",
      copyBtn: "复制",
      copyBtnShort: "复制",
      copiedBtn: "已复制",
      rolePhoneTab: "手机控电脑",
      roleTabletTab: "平板当副屏",
      roleDesktopTab: "电脑控电脑",
      rolePhoneTitle: "用 Android 手机遥控或延伸 Mac 与 Windows",
      rolePhonePair: "Android 10+ 手机 → macOS / Windows",
      rolePhoneDesc: "自动按手机比例生成高清虚拟副屏，电脑实体主屏全程常亮不黑屏。内置 Mac 级多指触控板手势（不抢系统边缘返回）、直接打中文与语音输入不串剪贴板、实体/虚拟手柄双马达震动、USB-C 插线自动切有线以及刷指纹一键解锁电脑。",
      rolePhoneCond: "小贴士：60/90/120Hz 取决于屏幕刷新率与网络状况；Windows 虚拟副屏需免费开源驱动 MTT VDD / SudoVDA，手柄震动需 ViGEmBus；锁屏解锁需开启 macOS 屏幕共享或安装 Windows VelaHostService。",
      roleTabletTitle: "把 Android 平板 / 折叠屏变成 120Hz 无线扩展副屏",
      roleTabletPair: "Android 10+ 平板 → macOS / Windows",
      roleTabletDesc: "物理主屏保持亮屏可用，平板原位匹配分辨率与横竖屏旋转；搭配键鼠、Mac 级触控板手势、Xbox/PS5/Switch Pro 手柄直通与手写笔压感倾角，插上 USB-C 自动优先有线低延迟通道，弱网下自动平滑抗抖动。",
      roleTabletCond: "小贴士：5GHz Wi-Fi 或插 USB-C（电脑已装 adb 时自动配置并自愈）可跑满高帧率低延迟；出门在外跨网弱网也自动稳帧跟手。",
      roleDesktopTitle: "Mac ↔ Windows / 同平台原生桌面互控（Desktop Viewer）",
      roleDesktopPair: "macOS / Windows → macOS / Windows",
      roleDesktopDesc: "一台电脑同时热待机连接最多 4 台 Mac / Windows 主机，硬解流畅画面、低延迟声音、双向剪贴板，macOS 内置防熄屏与免驱 Xbox One 有线手柄直通，Windows 内置桌面互控查看器。",
      roleDesktopCond: "小贴士：macOS 与 Windows 桌面 Viewer 均已内置于安装包中；Windows 虚拟手柄透传需在被控端安装免费开源 ViGEmBus 驱动。",
      shotPopoverTag: "macOS 菜单栏 · 实机截图",
      shotPopoverTitle: "静默常驻菜单栏，一扫即连",
      shotPopoverBody: "实时查看连接状态、隐私遮蔽一次性二维码、虚拟副屏开关与窗口一键归位。",
      shotSettingsTag: "macOS 原生设置 · 实机截图",
      shotSettingsTitle: "精细可控，零冗余堆砌",
      shotSettingsBody: "调整虚拟副屏拼接位置、开机自启、Wi-Fi / USB-C / 公网直连方式，打开内置桌面 Viewer 与管理 Stable / RC 更新。",
      whyTitle: "离开工位、插上平板、掏出手机——一样丝滑",
      whyLead: "传统远控和游戏串流往往只顾办公室局域网，一出门就卡成 PPT，一连平板就黑屏或比例畸形。Vela 把这些痛点一次性解决。",
      feat1Tag: "Zero-Wait Packet Recovery",
      feat1Title: "跨国弱网不卡 PPT",
      feat1Body: "别人丢包就停下来苦等重传、画面冻成 PPT；Vela 本地 0 毫秒瞬时补回丢包（0-RTT 纠错），跨洲高延迟下依然丝滑跟手，停滚文字瞬间锐利。",
      feat2Tag: "120Hz Non-Blackout Second Display",
      feat2Title: "120Hz 原生副屏，主屏不黑屏",
      feat2Body: "插 USB-C 或连 Wi-Fi 跑满原生 120Hz 零感延迟；自动按手机/平板比例生成高清虚拟副屏，横竖屏旋转不黑屏，断开窗口自动归位。",
      feat3Tag: "Built for Phones & Tablets",
      feat3Title: "为手机和平板量身打磨",
      feat3Body: "Mac 级多指触控板手势、直接打中文和语音输入不串剪贴板、实体/虚拟手柄双马达震动、手机指纹/面容一键远程解锁电脑。",
      feat4Tag: "Open-Source AI Remote Control",
      feat4Title: "开源 AI 远程控机，不抢鼠标",
      feat4Body: "一句话接入 Antigravity / Claude Code / Codex；AI 优先在独立虚拟副屏里干活不抢主屏键鼠，支持只读画圈指路，密码框硬件级零读取，双击 Esc 随时一键急停。",
      benchTitle: "真实、透明的实测数据，不玩虚的",
      benchLead: "展示 Vela v0.8 可复现开源脚本实测与真实中美跨洋 IPv6 链路数据，并清晰标注行业公开 rd-bench 参考值。",
      kpi1Label: "USB-C 与局域网 120Hz",
      kpi1Meta: "LAN 119.77 fps（0 丢帧）· 47.3 Mbps · 最大帧间隔 11.8 ms · RTT 0.69–0.81 ms",
      kpi2Label: "跨洲高丢包弱网",
      kpi2Meta: "240ms + 2% 丢包（0 未恢复帧）· 3% 丢包 54.45 fps · 150ms/1% 57.18 fps",
      kpi3Label: "真实中美跨洋 IPv6",
      kpi3Meta: "~300ms 电信含限速 · 较旧版 6.33 fps 提升 7.6× · 传输中位延迟 157.8 ms（降 203×）",
      kpi4Label: "云端 5.11% 丢包压测",
      kpi4Meta: "60 秒 5.11% 丢包 + 40–80ms 抖动 · 3,272 帧 · 最大帧间隔 303.1 ms",
      chartTitle: "跨洲高丢包对比（240ms 延迟 + 2% 丢包）",
      chartSub: "60 fps 目标刻度下的实际输出帧率——越长越流畅。",
      chartCallout1: "USB-C / 局域网 120.0 fps",
      chartCallout2: "真实中美跨洋 IPv6 47.81 fps",
      barVelaName: "Vela v0.8 (vela-rtc)*",
      barVelaNote: "0 未恢复帧",
      barTailName: "TailRemote v2.1†",
      barTailNote: "LAN 56.1 fps（6.5% 丢帧）",
      barMoonName: "Moonlight + Sunshine†",
      barRefNote: "公开 rd-bench 参考",
      barParsecName: "Parsec†",
      barParsecNote: "11 次严重卡顿冻结",
      barRustName: "RustDesk†",
      barRdpName: "Windows RDP†",
      barLegacyName: "AnyDesk / TeamViewer / Chrome RD†",
      barLegacyNote: "弱网下卡成 PPT",
      profIpv6: "<strong>中美跨洋 IPv6（~300ms）：</strong>47.81 fps · p50 157.8 ms",
      profSoak: "<strong>60s 5.11% 丢包 + 抖动：</strong>3,272 帧 · 最大间隔 303.1 ms",
      benchLinkScript: "用 scripts/run-vela-rtc-rdbench.py 一键复现 ↗",
      benchLinkSoak: "查看云端 L4 压测 Run #50453302776 ↗",
      benchLinkSvg: "打开可分享矢量图 SVG ↗",
      benchFootnote: "<p><strong>*</strong> Vela 的 <code>56.27 fps</code>（240ms / 2% 丢包）与 <code>119.77 fps</code>（LAN 120Hz）使用真实加密 QUIC + H.264 通过开源 Chaos Proxy（<code>scripts/run-vela-rtc-rdbench.py</code>）实测；<code>47.81 fps</code> 为真实 ~300ms 中国↔洛杉矶电信 IPv6 链路实测（3.5 Mbps 720p60，含运营商 QUIC 限速）。</p><p><strong>†</strong> 竞品数据引用自 TailRemote 公开的 <code>rd-bench</code> 真实录屏测试结果，仅供透明参考。开源同机同网横评工具链位于 <code>benchmarks/vela-bench/</code>，现在即可使用 <code>v0.9.0</code> 自行复现传输层基准。</p>",
      cmpHeading: "日常体验正面对比",
      cmpSub: "用大白话看清 Vela 与传统远控、游戏串流和 TailRemote v2.1 的差距。",
      cmpColMetric: "你在意什么",
      cmpColGame: "Parsec / Moonlight",
      cmpColTrad: "RustDesk / AnyDesk / TeamViewer / RDP",
      cmpRowLoss: "跨国弱网丢包",
      cmpVelaLoss: "0 ms 本地瞬时纠错（240ms/2% 实测 56.27 fps，0 未恢复帧）",
      cmpTailLoss: "53.2 fps，无 0-RTT FEC 纠错",
      cmpGameLoss: "45.8–49.3 fps，Parsec 出现 11 次严重冻结",
      cmpTradLoss: "11–33 fps，丢包即卡成 PPT",
      cmpRowVpn: "出门免 VPN 直连",
      cmpVelaVpn: "免 VPN · 内置直连 P2P 与 IPv6，免注册账号",
      cmpTailVpn: "需要自己搭 Tailscale / VPN",
      cmpGameVpn: "Moonlight 需 VPN/开端口，Parsec 依赖云端",
      cmpTradVpn: "依赖云中转、账号或自建服务器",
      cmpRowDisplay: "副屏不黑屏",
      cmpVelaDisplay: "自动匹配手机/平板比例，主屏常亮，断开窗口自动归位",
      cmpTailDisplay: "仅支持无头 macOS",
      cmpGameDisplay: "常黑屏或平板比例错位；Parsec 需付费 Warp",
      cmpTradDisplay: "无原生自适应虚拟副屏",
      cmpRowUsb: "USB-C 120Hz 有线模式",
      cmpVelaUsb: "插线自动优先，跑满 120.0 fps",
      cmpTailUsb: "无 USB-C 模式",
      cmpGameUsb: "无自动 USB-C 优先通道",
      cmpTradUsb: "无 USB-C 副屏模式",
      cmpRowMobile: "手机与平板打字 / 触控",
      cmpVelaMobile: "Mac 级手势、中文/语音直打不串剪贴板、手柄震动、指纹解锁",
      cmpTailMobile: "仅浏览器观看",
      cmpGameMobile: "移动端打字与触控体验较生硬",
      cmpTradMobile: "缩小版桌面 UI，无手柄震动",
      cmpRowAi: "开源 AI 远程控机",
      cmpVelaAi: "内置 CLI + MCP，虚拟副屏沙盒、画圈指路、双击 Esc 急停",
      cmpTailAi: "仅提供安装脚本，无 AI 操作底座",
      cmpGameAi: "无",
      cmpTradAi: "无",
      cmpRowPrice: "费用、隐私与协议",
      cmpVelaPrice: "免费 · AGPL-3.0 + MIT 协议层 · 零遥测",
      cmpTailPrice: "免费 · AGPL-3.0",
      cmpGamePrice: "Moonlight GPL · Parsec 免费增值/订阅",
      cmpTradPrice: "账号限制、订阅付费或商业授权",
      tradeTitle: "坦诚局限：什么时候更适合选其他工具",
      trade1: "暂不支持 iOS / iPadOS 客户端 — 如当前需要 iPad 或 iPhone 观看端，建议选 TailRemote（浏览器）、Moonlight、RustDesk 或 AnyDesk。",
      trade2: "暂不支持 Linux 宿主 — 当前宿主端覆盖 macOS 15+（Apple Silicon）与 Windows 10 (2004+) / 11 (x64)。",
      trade3: "Windows 自适应虚拟副屏与手柄震动需配合免费开源驱动（<code>MTT VDD</code> / <code>SudoVDA</code> 与 <code>ViGEmBus</code>）。",
      trade4: "社区 macOS 构建当前采用 Ad-hoc 签名；手动 DMG 安装首次需执行一次解除隔离命令，运行 <code>./scripts/setup-local-signing.sh</code> 可在更新后保留权限。",
      dlTitle: "下载与首次打开指引",
      dlLead: "Vela v0.9.1-rc.1 候选版直链下载与滚动稳定通道。每个发行版均随包提供 SHA256SUMS.txt、完整协议文本、对应源码归档及 Ed25519 签名更新清单。",
      detectedPill: "当前系统",
      dlMacTitle: "macOS 宿主与桌面 Viewer",
      platMacBody: "Apple Silicon 原生宿主，支持不黑主屏的高清虚拟副屏、停滚文字锐化、内置 AI 控机 CLI/MCP 与桌面 Viewer（最多 4 台热待机）。",
      chanRcLabel: "v0.9.1-rc.1 · 直链下载",
      chanStableLabel: "Stable GA · Homebrew（仅同步正式版）",
      dlStableDmg: "最新稳定版 (.dmg)",
      dlWinTitle: "Windows 宿主与桌面 Viewer",
      platWinBody: "低延迟 DXGI 采集与 10-bit HDR 支持，稳态虚拟副屏、可选锁屏/UAC 远程解锁服务与内置桌面互控 Viewer（Win ↔ Win / Mac）。",
      winRcFiles: "Vela-0.9.1-rc.1-win64-setup.exe · Vela-windows-x64-portable.zip",
      dlRcSetup: "安装版 (.exe)",
      dlRcZip: "便携版 (.zip)",
      chanStableWinLabel: "Stable GA · 官方发行页",
      winCardFiles: "Vela-0.9.1-rc.1-win64-setup.exe · 便携版：Vela-windows-x64-portable.zip",
      dlStablePage: "最新正式版发布页 ↗",
      dlStableZip: "稳定便携版 (.zip)",
      dlAndroidTitle: "Android 客户端",
      platAndroidBody: "原生 120Hz 硬解与弱网平滑、低延迟音频、Mac 级触控板手势、中文/语音直打、双马达手柄震动与刷指纹解锁。",
      dlRcApk: "安装包 (.apk)",
      chanStableAndroidLabel: "Stable GA · USB-C 极速有线",
      dlStableApk: "最新稳定版 (.apk)",
      cmdMac: "brew install --cask --no-quarantine surfire/tap/vela",
      cmdAndroid: "adb reverse tcp:47891 tcp:47891",
      gkTitle: "macOS Gatekeeper 首次打开提示",
      gkBody: "社区 macOS 构建目前为 Ad-hoc 签名，Homebrew Stable 仅同步正式版 GA。若手动从 DMG 将 <code>VelaHost.app</code> 拖入 <code>/Applications</code>，首次打开前请执行一次：",
      signTitle: "应用内更新保留「屏幕录制」与「辅助功能」权限",
      signBody: "在源码目录运行一次本地签名脚本建立持久签名证书，后续通过 Ed25519 校验的应用内更新将自动保留 macOS 授权：",
      verifySummary: "校验 SHA256SUMS.txt 与 Ed25519 更新清单签名",
      verifyIntro: "每个版本均发布 <code>SHA256SUMS.txt</code> 及 Ed25519 签名的 <code>vela-update-*.json.sig</code> 清单。请先从 <a href=\"https://github.com/Surfire/Vela/releases/tag/v0.9.0\" target=\"_blank\" rel=\"noopener noreferrer\">v0.9.0 发布页 ↗</a>（或 <a href=\"https://github.com/Surfire/Vela/releases/latest\" target=\"_blank\" rel=\"noopener noreferrer\">最新正式版 ↗</a>）下载校验文件，再运行以下命令。",
      archTitle: "底层技术原理：给工程师看的完整技术清单",
      archLead: "给 Rust 开发者与协议极客：支撑上述丝滑体验的纯 Rust 拥塞控制、纠错封包、原生虚拟副屏与安全门禁全细节。",
      tech1Tag: "vela-rtc · RFC 9000 1200 B 地板",
      tech1Title: "传输层、拥塞控制与 0-RTT 纠错",
      tech1Body: "融合 <code>DelayBoundedBbr</code>（Direct QUIC <code>quinn</code>）与 <code>P2pDelayBoundedCubic</code>（<code>iroh</code> P2P）、<code>UnifiedRateController</code>、闭环 GCC、0-RTT Reed-Solomon FEC、<code>2.0 ms</code> Micro-Burst Pacer、IPv6 双栈以及关闭 PMTUD 的 RFC 9000 <code>1200 B</code> 隧道地板。局域网与 USB-C 保持零冗余 <code>StreamPerFrame</code>。",
      tech2Tag: "零拷贝管线 · 不黑主屏",
      tech2Title: "原生虚拟副屏与播放平滑调度",
      tech2Body: "macOS 采用 <code>CGVirtualDisplay</code> 与 <code>60s</code> closed-GOP 停滚文字锐化，Windows 采用稳态 VDD 与 10-bit HDR PQ（BT.2020），Android 采用零 GC NDK <code>AMediaCodec</code>、<code>AdaptivePlayoutPacer</code> 与 <code>libaaudio.so</code>，断开连接窗口幂等自动归位。",
      tech3Tag: "输入引擎 · 硬件保险库",
      tech3Title: "输入法桥接、外设透传与指纹解锁",
      tech3Body: "内置 Mac 级触控板手势 2.0（不劫持边缘返回）、<code>rolling-sentinel</code> 中文/语音直注（零剪贴板污染）、双马达 Xbox/PS5/Switch Pro 手柄（Windows 走 ViGEmBus），以及基于 <code>AndroidKeyStore</code> + <code>BiometricPrompt</code> 的硬件加密锁屏解锁（发送后立即清零内存）。",
      tech4Tag: "vela CLI · stdio vela mcp · SKILL.md",
      tech4Title: "非侵入 Remote Computer Use 底座",
      tech4Body: "包含只读青色引导层（<code>vela guide</code>）、<code>80ms</code> 熔断 AX/UIA 语义树（密码框硬件级零读取）、三级操作阶梯（L1 后台语义 / L2 虚拟显示沙盒 / L3 主屏）、默认 <code>dry-run</code> + <code>--confirm</code> token 安全门禁与全局双击 <code>Esc</code> 急停。",
      faqTitle: "常见问题",
      faqLead: "关于 macOS 签名、分层开源协议、免 VPN 组网、实测方法与 Windows 驱动前置条件的直接解答。",
      faq1Q: "为什么 macOS 首次打开会有安全提示？更新后如何不丢权限？",
      faq1A: "社区 macOS 构建当前采用 Ad-hoc 签名而非 Apple 公证。手动拖入 DMG 后执行一次 <code>xattr -dr com.apple.quarantine /Applications/VelaHost.app</code> 即可（Stable GA 也可用 Homebrew <code>--no-quarantine</code>）。运行一次 <code>./scripts/setup-local-signing.sh</code> 建立本机持久证书后，未来应用内更新将自动保留屏幕录制与辅助功能权限。",
      faq2Q: "为什么 v0.8+ 采用 GNU AGPL-3.0-or-later + MIT 而不是纯 MIT？",
      faq2A: "<code>v0.8+</code> 核心引擎与应用采用 <strong>GNU AGPL-3.0-or-later</strong>（另提供商业双许可供闭源 OEM 或企业集成），避免闭源换皮或封闭付费中继 SaaS 直接拿走 <code>vela-rtc</code> 却不回馈社区。<code>vela-protocol</code>、<code>SKILL.md</code> 与文档继续保持 <strong>MIT</strong>，<code>v0.1–v0.7.x</code> 历史版本永久维持 MIT（绝不追溯）。",
      faq3Q: "异地远程连接一定要安装 Tailscale 或其他 VPN 吗？",
      faq3A: "不需要。Vela 内置 <code>iroh</code> P2P 打洞、IPv6 双栈直连竞速与局域网 mDNS 发现（<code>_vela._udp</code>），插线自动优先走 <code>adb reverse tcp:47891 tcp:47891</code>。如果你已经在使用 Tailscale、WireGuard 或代理 TUN，Vela 会透明复用且绝不抢占 Android 唯一的 <code>VpnService</code> 槽位。",
      faq4Q: "这些实测数据是怎么测的？我自己能复现吗？",
      faq4A: "Vela 的 <code>56.27 fps</code>（240ms + 2% 丢包）与 <code>119.77 fps</code>（LAN 120Hz）使用真实加密 QUIC + H.264 通过开源 Chaos Proxy（<code>scripts/run-vela-rtc-rdbench.py</code>）实测；<code>47.81 fps</code> 为真实 ~300ms 中国↔洛杉矶电信 IPv6 链路实测。云端 L4 压测记录公开在 GitHub Actions Run <code>50453302776</code>。竞品数值均以 <code>†</code> 标明引用自 TailRemote 公开 <code>rd-bench</code> 报告，开源同机同网横评工具链位于 <code>benchmarks/vela-bench/</code>。",
      faq5Q: "Windows 虚拟副屏、手柄震动与刷指纹锁屏解锁需要什么前置条件？",
      faq5A: "Windows 自适应不黑屏虚拟副屏依赖免费开源的 <code>MTT VDD</code> 或 <code>SudoVDA</code>，手柄双马达震动依赖 <code>ViGEmBus</code>。远程刷指纹解锁需按需开启 macOS 屏幕共享（Apple RFB）或在 Windows 安装向导中勾选 <code>VelaHostService</code>；可选保存的凭据严格锁在硬件级 <code>AndroidKeyStore</code> 并绑定 <code>BiometricPrompt</code>。",
      proPill: "可选商业伴侣 · 预告",
      proTitle: "Vela Pro Live",
      proBody1: "<code>Surfire/Vela</code> 已完整包含开源 120Hz 远程显示、纯 Rust <code>vela-rtc</code> 引擎、零 VPN 传输、不黑屏虚拟副屏、硬件外设支持与 <code>vela</code> CLI/MCP 底座。",
      proBody2: "基于 Vela 构建的可选商业伴侣（本地 Apple Silicon 或 BYOK 实时语音视觉桌面副驾与 macOS 刘海 HUD）计划后续独立预告，早鸟通道将随预览版在本页公布。",
      surfireEyebrow: "Also from Surfire · 同厂开源",
      surfireDesc: "毫秒级全盘文件搜索、打开/保存弹窗秒切、PDF 高亮与免费离线 AI（macOS & Windows，原生 Rust，MIT 开源）。",
      surfireCta: "前往 GitHub 查看 Lumen ↗",
      footerBrand: "Vela v0.9.1-rc.1 · GNU AGPL-3.0-or-later（核心与应用）· MIT（协议、SKILL.md 与文档）· 商业双许可 · 零遥测",
      footReleases: "发行版",
      footArch: "架构文档",
      footVerify: "验证矩阵",
      footSecurity: "安全策略",
      footLicense: "许可协议",
      footI18nLabel: "多语言 README：",
      themeToggleAria: "切换浅色或深色外观",
      mobileMenuOpenAria: "打开导航菜单",
      mobileMenuCloseAria: "关闭导航菜单",
      mobileDrawerOtherLangs: "其他语言：",
      mobileDrawerReadmes: "多语言 README",
      noticeDismissAria: "关闭语言提示"
    },
    en: {
      pageTitle: "Vela — 120Hz Zero-VPN Second Display & Remote Desktop",
      pageDescription: "The 120Hz zero-VPN second display and remote desktop that stays smooth even on bad networks. No accounts, no subscriptions, no black screens — with built-in open-source AI remote control. AGPL-3.0-or-later core with MIT protocol and docs.",
      skip: "Skip to main content",
      navFeatures: "Why Vela",
      navBench: "Benchmarks",
      navDownload: "Download",
      navArch: "Under the Hood",
      navFaq: "FAQ",
      langSelectAria: "Language",
      heroBadge: "v0.9.1-rc.1 · macOS 15+ · Windows 10/11 · Android 10+ · AGPL-3.0 + MIT Protocol",
      heroRcPill: "v0.9.1-rc.1 Preview ↗",
      heroBenchPill: "56.3 fps @ 240ms/2% loss · 47.8 fps China↔LA IPv6 · 120Hz LAN/USB →",
      heroTitle: "The 120Hz zero-VPN second display & remote desktop that stays smooth even on bad networks.",
      heroSubtitle: "No accounts, no subscriptions, no black screens. Turn any phone, tablet, or laptop into a crisp native display over USB-C, Wi-Fi, or the open internet — with built-in open-source AI remote control that runs in a virtual screen without stealing your mouse.",
      ctaMac: "macOS (.dmg)",
      ctaWin: "Windows (.exe)",
      ctaAndroid: "Android (.apk)",
      ctaBenchmarks: "See Benchmarks",
      skillLabel: "Install with an AI coding agent",
      skillPrompt: "Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.",
      copyBtn: "Copy",
      copyBtnShort: "Copy",
      copiedBtn: "Copied",
      rolePhoneTab: "Phone → PC",
      roleTabletTab: "Tablet Display",
      roleDesktopTab: "Desktop ↔ PC",
      rolePhoneTitle: "Control or extend your Mac & Windows from an Android phone",
      rolePhonePair: "Android 10+ Phone → macOS / Windows",
      rolePhoneDesc: "Automatically opens a crisp virtual screen matched to your phone ratio without turning off your main monitor. Includes Mac-grade touchpad gestures (edge-back safe), direct Chinese/voice typing without messing up your clipboard, dual-motor rumble gamepads, USB-C auto-switch, and one-tap fingerprint unlock.",
      rolePhoneCond: "Good to know: 60/90/120Hz depends on your screen and connection. Windows virtual screens use free open-source MTT VDD / SudoVDA; gamepad rumble uses ViGEmBus; remote unlock uses macOS Screen Sharing or Windows VelaHostService.",
      roleTabletTitle: "Turn your Android tablet or foldable into a 120Hz wireless second display",
      roleTabletPair: "Android 10+ Tablet → macOS / Windows",
      roleTabletDesc: "Keeps your physical desktop lit while extending onto your tablet with matching aspect ratio and smooth rotation. Supports keyboards/mice, Mac-grade touchpad gestures, Xbox/PS5/Switch Pro controllers, stylus tilt/pressure, USB-C auto-priority, and smooth jitter-free playback on weak networks.",
      roleTabletCond: "Good to know: 5GHz Wi-Fi or wired USB-C (auto-configured and self-healed when adb is installed on host) delivers full low-latency framerates; remote links adapt automatically to packet loss.",
      roleDesktopTitle: "Native Desktop-to-Desktop Viewer (Mac ↔ Windows / Same OS)",
      roleDesktopPair: "macOS / Windows → macOS / Windows",
      roleDesktopDesc: "Keep up to 4 Mac or Windows hosts in hot standby with smooth hardware decoding, low-latency audio, bidirectional clipboard, macOS keep-awake + driverless Xbox One USB controller passthrough, and built-in Windows Desktop Viewer.",
      roleDesktopCond: "Good to know: Native Desktop Viewers are built into both macOS and Windows packages; Windows virtual controller injection requires the free open-source ViGEmBus driver on the host.",
      shotPopoverTag: "macOS Menu Bar · Real Capture",
      shotPopoverTitle: "Quiet menu bar control, ready in one scan",
      shotPopoverBody: "Live session status, privacy-masked one-time QR pairing, virtual display toggle, and one-click window return.",
      shotSettingsTag: "macOS Native Settings · Real Capture",
      shotSettingsTitle: "Precise settings, zero clutter",
      shotSettingsBody: "Place virtual displays, toggle login launch, switch between Wi-Fi, USB-C, and direct internet access, open the Desktop Viewer, and manage Stable / RC updates.",
      whyTitle: "Built to feel instant in real life — not just on office Wi-Fi",
      whyLead: "Every competitor breaks down the moment you leave your desk, plug in a tablet, or try typing on a phone. Here is what changes with Vela.",
      feat1Tag: "Zero-Wait Packet Recovery",
      feat1Title: "Smooth on bad networks, never a slideshow",
      feat1Body: "Other tools freeze the moment a packet drops and wait a full round-trip to re-send it. Vela rebuilds lost packets locally in 0 ms (0-RTT error correction) — keeping cross-continent links fluid and snapping text razor-sharp the instant you stop scrolling.",
      feat2Tag: "120Hz Non-Blackout Second Display",
      feat2Title: "Native 120Hz screen that keeps your main monitor lit",
      feat2Body: "Plug in USB-C or connect over Wi-Fi for silky, near-zero-latency 120Hz. Vela creates a crisp virtual display matching your phone or tablet aspect ratio, rotates cleanly without going black, and moves all windows back when you disconnect.",
      feat3Tag: "Built for Phones & Tablets",
      feat3Title: "Real mobile ergonomics, not a shrunk desktop",
      feat3Body: "Mac-grade multi-finger touchpad gestures, direct Chinese and voice typing without overwriting your clipboard, hardware and virtual gamepads with dual-motor rumble, and one-tap fingerprint or face unlock for your computer.",
      feat4Tag: "Open-Source AI Remote Control",
      feat4Title: "AI works in a virtual screen without stealing your mouse",
      feat4Body: "Connect Antigravity, Claude Code, or Codex in one sentence. AI runs inside an isolated virtual display first so your main mouse and keyboard stay yours, supports read-only visual guidance rings, hardware-blocks password reads, and stops instantly on Double-Esc.",
      benchTitle: "Real, transparent benchmarks — no hand-waving",
      benchLead: "Verified Vela v0.8 numbers from reproducible open-source runs and a live China–Los Angeles IPv6 link, shown beside published competitor rd-bench baselines with clear source footnotes.",
      kpi1Label: "USB-C & LAN 120Hz",
      kpi1Meta: "119.77 fps LAN (0% drop) · 47.3 Mbps · 11.8 ms worst gap · 0.69–0.81 ms RTT",
      kpi2Label: "Cross-Continent WAN",
      kpi2Meta: "240ms + 2% loss (0 unrecovered) · 54.45 fps @ 3% · 57.18 fps @ 150ms / 1%",
      kpi3Label: "Real China↔LA IPv6",
      kpi3Meta: "~300ms Telecom + throttle · 7.6× vs legacy 6.33 fps · 157.8 ms p50 (203× lower)",
      kpi4Label: "Cloud 5.11% Loss Soak",
      kpi4Meta: "60s @ 5.11% loss + 40–80ms jitter · 3,272 frames · 303.1 ms worst gap",
      chartTitle: "Cross-continent WAN (240ms RTT + 2% packet loss)",
      chartSub: "Delivered frame rate on a 60 fps scale — higher is smoother.",
      chartCallout1: "120.0 fps USB-C / LAN",
      chartCallout2: "47.81 fps real China↔LA IPv6",
      barVelaName: "Vela v0.8 (vela-rtc)*",
      barVelaNote: "0 unrecovered frames",
      barTailName: "TailRemote v2.1†",
      barTailNote: "56.1 fps LAN (6.5% drop)",
      barMoonName: "Moonlight + Sunshine†",
      barRefNote: "Published rd-bench",
      barParsecName: "Parsec†",
      barParsecNote: "11 major freezes",
      barRustName: "RustDesk†",
      barRdpName: "Windows RDP†",
      barLegacyName: "AnyDesk / TeamViewer / Chrome RD†",
      barLegacyNote: "Slideshow under loss",
      profIpv6: "<strong>China↔LA IPv6 (~300ms):</strong> 47.81 fps · 157.8 ms p50",
      profSoak: "<strong>60s 5.11% loss + jitter:</strong> 3,272 frames · 303.1 ms gap",
      benchLinkScript: "Reproduce with scripts/run-vela-rtc-rdbench.py ↗",
      benchLinkSoak: "Cloud L4 Soak Run #50453302776 ↗",
      benchLinkSvg: "Shareable SVG chart ↗",
      benchFootnote: "<p><strong>*</strong> Vela <code>56.27 fps</code> (240ms / 2% loss) and <code>119.77 fps</code> (LAN 120Hz) are measured with real encrypted QUIC + H.264 through our open-source Chaos Proxy (<code>scripts/run-vela-rtc-rdbench.py</code>); <code>47.81 fps</code> is measured over a real ~300ms China↔Los Angeles Telecom IPv6 link (3.5 Mbps 720p60, with carrier QUIC throttling).</p><p><strong>†</strong> Competitor figures are cited from TailRemote's published <code>rd-bench</code> live screen-capture results for transparent reference. The open-source same-machine shootout harness lives in <code>benchmarks/vela-bench/</code>, and anyone can reproduce our transport benchmarks today with <code>v0.9.0</code>.</p>",
      cmpHeading: "How Vela compares in everyday use",
      cmpSub: "Plain-language comparison across remote desktops, game streamers, and TailRemote v2.1.",
      cmpColMetric: "What matters",
      cmpColGame: "Parsec / Moonlight",
      cmpColTrad: "RustDesk / AnyDesk / TeamViewer / RDP",
      cmpRowLoss: "Bad networks & packet loss",
      cmpVelaLoss: "0 ms local packet repair (56.27 fps @ 240ms/2%, 0 unrecovered)",
      cmpTailLoss: "53.2 fps — no 0-RTT FEC recovery",
      cmpGameLoss: "45.8–49.3 fps — Parsec saw 11 major freezes",
      cmpTradLoss: "11–33 fps — stalls into a slideshow on loss",
      cmpRowVpn: "Connecting from anywhere",
      cmpVelaVpn: "Zero VPN required · direct P2P & IPv6, no accounts",
      cmpTailVpn: "Requires Tailscale / VPN setup",
      cmpGameVpn: "Moonlight needs VPN / ports; Parsec uses cloud broker",
      cmpTradVpn: "Cloud relays, accounts, or self-hosted servers",
      cmpRowDisplay: "Second display without black screen",
      cmpVelaDisplay: "Matches phone/tablet ratio, main screen stays on, windows auto-return",
      cmpTailDisplay: "Headless macOS only",
      cmpGameDisplay: "Often blacks out or wrong aspect ratio; paid Warp on Parsec",
      cmpTradDisplay: "No native adaptive virtual display",
      cmpRowUsb: "120Hz wired USB-C mode",
      cmpVelaUsb: "Automatic priority at 120.0 fps",
      cmpTailUsb: "No USB-C mode",
      cmpGameUsb: "No automatic USB-C priority",
      cmpTradUsb: "No USB-C display mode",
      cmpRowMobile: "Phone & tablet typing / touch",
      cmpVelaMobile: "Mac gestures, direct CJK/voice typing, dual-rumble gamepads, fingerprint unlock",
      cmpTailMobile: "Browser viewer only",
      cmpGameMobile: "Clunky mobile typing & touch ergonomics",
      cmpTradMobile: "Shrunk desktop UI, no gamepad rumble",
      cmpRowAi: "Open-source AI remote control",
      cmpVelaAi: "Built-in CLI + MCP, virtual screen sandbox, visual guide, Double-Esc stop",
      cmpTailAi: "Install script only (no agent action ladder)",
      cmpGameAi: "None",
      cmpTradAi: "None",
      cmpRowPrice: "Price, privacy & license",
      cmpVelaPrice: "Free · AGPL-3.0 + MIT Protocol · zero telemetry",
      cmpTailPrice: "Free · AGPL-3.0",
      cmpGamePrice: "Moonlight GPL · Parsec freemium / paid",
      cmpTradPrice: "Accounts, subscriptions, or commercial paywalls",
      tradeTitle: "Honest tradeoffs — when to pick something else",
      trade1: "No iOS / iPadOS viewer yet — pick TailRemote (browser), Moonlight, RustDesk, or AnyDesk if you need iPad or iPhone today.",
      trade2: "No Linux host yet — hosts currently support macOS 15+ (Apple Silicon) and Windows 10 (2004+) / 11 (x64).",
      trade3: "Windows adaptive virtual displays and gamepad rumble rely on free open-source third-party drivers (<code>MTT VDD</code> / <code>SudoVDA</code> and <code>ViGEmBus</code>).",
      trade4: "Community macOS builds are currently ad-hoc signed; clear quarantine once on manual DMG install and run <code>./scripts/setup-local-signing.sh</code> to keep permissions across updates.",
      dlTitle: "Download & first-open guide",
      dlLead: "Direct downloads for Vela v0.9.1-rc.1 alongside rolling latest stable links. Every release ships with SHA256SUMS.txt, full license notices, exact corresponding source archive, and Ed25519-signed update manifests.",
      detectedPill: "Your OS",
      dlMacTitle: "macOS Host & Viewer",
      platMacBody: "Apple Silicon host with sharp Retina virtual second displays that keep your main monitor lit, crisp text on scroll stop, bundled AI control CLI/MCP, and built-in Desktop Viewer (up to 4 hot-standby hosts).",
      chanRcLabel: "v0.9.1-rc.1 · Direct Download",
      chanStableLabel: "Stable GA · Homebrew (tracks GA)",
      dlStableDmg: "Latest Stable (.dmg)",
      dlWinTitle: "Windows Host & Viewer",
      platWinBody: "Low-latency DXGI capture with 10-bit HDR support, stabilized virtual displays, optional Lock Screen & UAC remote unlock service, and built-in Desktop Viewer (Win ↔ Win / Mac).",
      winRcFiles: "Vela-0.9.1-rc.1-win64-setup.exe · Vela-windows-x64-portable.zip",
      dlRcSetup: "Setup (.exe)",
      dlRcZip: "Portable (.zip)",
      chanStableWinLabel: "Stable GA · Release Page",
      winCardFiles: "Vela-0.9.1-rc.1-win64-setup.exe · Portable: Vela-windows-x64-portable.zip",
      dlStablePage: "Latest Stable Page ↗",
      dlStableZip: "Stable Portable (.zip)",
      dlAndroidTitle: "Android Viewer",
      platAndroidBody: "Native 120Hz hardware video decoding with smooth weak-network pacing, low-latency sound, Mac-grade touchpad gestures, direct CJK/voice typing, dual-rumble gamepads, and fingerprint unlock.",
      dlRcApk: "Android APK (.apk)",
      chanStableAndroidLabel: "Stable GA · USB-C Fast Path",
      dlStableApk: "Latest Stable (.apk)",
      cmdMac: "brew install --cask --no-quarantine surfire/tap/vela",
      cmdAndroid: "adb reverse tcp:47891 tcp:47891",
      gkTitle: "macOS Gatekeeper first-open notice",
      gkBody: "Community macOS builds are currently ad-hoc signed, and Homebrew stable tracks GA releases only. After dragging <code>VelaHost.app</code> from a manual DMG into <code>/Applications</code>, clear quarantine once:",
      signTitle: "Keep Screen Recording & Accessibility across updates",
      signBody: "Run the local signing helper once from a repo checkout to create a persistent local identity so macOS preserves permissions after future Ed25519-verified in-app updates:",
      verifySummary: "Verify SHA256SUMS.txt & Ed25519-signed update manifests",
      verifyIntro: "Every release publishes <code>SHA256SUMS.txt</code> alongside Ed25519-signed <code>vela-update-*.json.sig</code> manifests. Download checksums from the <a href=\"https://github.com/Surfire/Vela/releases/tag/v0.9.0\" target=\"_blank\" rel=\"noopener noreferrer\">v0.9.0 release page ↗</a> (or <a href=\"https://github.com/Surfire/Vela/releases/latest\" target=\"_blank\" rel=\"noopener noreferrer\">Latest Stable ↗</a>) before running the commands below.",
      archTitle: "Under the Hood: engineering receipts & architecture",
      archLead: "For Rust engineers and protocol nerds: the exact pure-Rust congestion controllers, FEC framing, native virtual display pipelines, and safety guardrails behind the smooth experience above.",
      tech1Tag: "vela-rtc · RFC 9000 1200 B Floor",
      tech1Title: "Transport, congestion control & 0-RTT FEC",
      tech1Body: "Pairs <code>DelayBoundedBbr</code> (Direct QUIC <code>quinn</code>) and <code>P2pDelayBoundedCubic</code> (<code>iroh</code> P2P) with <code>UnifiedRateController</code>, closed-loop GCC, 0-RTT Reed-Solomon FEC, a <code>2.0 ms</code> Micro-Burst Pacer, IPv6 dual-stack, and PMTUD-off RFC 9000 <code>1200 B</code> tunnel floor. LAN and USB-C stay on zero-overhead <code>StreamPerFrame</code>.",
      tech2Tag: "Zero-Copy Pipeline · Non-Blackout",
      tech2Title: "Native virtual displays & playout pacer",
      tech2Body: "Uses <code>CGVirtualDisplay</code> with <code>60s</code> closed-GOP post-scroll sharpness on macOS, stabilized VDD with 10-bit HDR PQ (BT.2020) on Windows, and zero-GC NDK <code>AMediaCodec</code> + <code>AdaptivePlayoutPacer</code> + <code>libaaudio.so</code> on Android with idempotent window return on disconnect.",
      tech3Tag: "Input Engine · Hardware Vault",
      tech3Title: "IME bridge, peripherals & biometric unlock",
      tech3Body: "Implements Mac-grade Touchpad Gestures 2.0 (edge-back safe), <code>rolling-sentinel</code> CJK/voice IME with zero clipboard pollution, dual-rumble Xbox/PS5/Switch Pro controllers (ViGEmBus on Windows), and lock-screen unlock using <code>AndroidKeyStore</code> + <code>BiometricPrompt</code> (zeroed immediately after send).",
      tech4Tag: "vela CLI · stdio vela mcp · SKILL.md",
      tech4Title: "Non-intrusive Remote Computer Use stack",
      tech4Body: "Ships the read-only cyan guidance overlay (<code>vela guide</code>), an <code>80ms</code> circuit-breaker AX/UIA semantic tree (hard zero password reads), 3-level Action Ladder (L1 semantic background / L2 virtual display sandbox / L3 primary display), default <code>dry-run</code> Safety Gate with <code>--confirm</code> token, and global Double-<code>Esc</code> emergency kill switch.",
      faqTitle: "Frequently asked questions",
      faqLead: "Direct answers on macOS signing, licensing, zero-VPN connectivity, benchmark methodology, and Windows prerequisites.",
      faq1Q: "Why does macOS show a warning on first launch, and how do I keep permissions after updates?",
      faq1A: "Community macOS builds are currently ad-hoc signed rather than Apple-notarized. Run <code>xattr -dr com.apple.quarantine /Applications/VelaHost.app</code> once after a manual DMG copy (or install Stable GA via Homebrew with <code>--no-quarantine</code>). Running <code>./scripts/setup-local-signing.sh</code> once creates a persistent local certificate so macOS preserves Screen Recording and Accessibility grants across Ed25519-verified in-app updates.",
      faq2Q: "Why does v0.8+ use GNU AGPL-3.0-or-later plus MIT instead of pure MIT?",
      faq2A: "Core engine and apps in <code>v0.8+</code> use <strong>GNU AGPL-3.0-or-later</strong> (with a Commercial Dual-License option for closed-source OEM or enterprise redistribution) to prevent proprietary rebrands or closed relay SaaS clones from taking <code>vela-rtc</code> without contributing back. <code>vela-protocol</code>, <code>SKILL.md</code>, and documentation stay <strong>MIT</strong>, and all historical <code>v0.1–v0.7.x</code> releases remain permanently MIT (non-retroactive).",
      faq3Q: "Do I need Tailscale or a separate VPN account to connect remotely?",
      faq3A: "No. Vela includes built-in <code>iroh</code> P2P hole-punching, IPv6 dual-stack direct racing, and mDNS LAN discovery (<code>_vela._udp</code>), plus USB-C wired priority via <code>adb reverse tcp:47891 tcp:47891</code>. If you already run Tailscale, WireGuard, or a proxy TUN, Vela reuses it transparently and never hijacks Android's single <code>VpnService</code> slot.",
      faq4Q: "How were the benchmark numbers measured, and how can I reproduce them?",
      faq4A: "Vela's <code>56.27 fps</code> (240ms + 2% loss) and <code>119.77 fps</code> (LAN 120Hz) runs use real encrypted QUIC + H.264 through our open-source Chaos Proxy (<code>scripts/run-vela-rtc-rdbench.py</code>), and <code>47.81 fps</code> is measured over a real ~300ms China↔Los Angeles Telecom IPv6 link. Cloud L4 soak metrics are publicly logged in GitHub Actions Run <code>50453302776</code>. Competitor numbers are clearly marked with <code>†</code> from TailRemote's published <code>rd-bench</code> results; the open-source same-machine shootout harness lives in <code>benchmarks/vela-bench/</code>.",
      faq5Q: "What optional prerequisites are needed for Windows virtual displays, rumble, and biometric unlock?",
      faq5A: "Windows adaptive non-blackout virtual displays use free open-source <code>MTT VDD</code> or <code>SudoVDA</code>, and gamepad vibration uses <code>ViGEmBus</code>. Remote fingerprint unlock requires enabling macOS Screen Sharing (Apple RFB) or opting into <code>VelaHostService</code> during Windows setup; optional unlock credentials stay strictly inside hardware-backed <code>AndroidKeyStore</code> bound to <code>BiometricPrompt</code>.",
      proPill: "Optional Commercial Companion · Preview",
      proTitle: "Vela Pro Live",
      proBody1: "<code>Surfire/Vela</code> includes the complete open-source 120Hz remote display, pure-Rust <code>vela-rtc</code> engine, zero-VPN transport, non-blackout virtual displays, hardware peripherals, and <code>vela</code> CLI/MCP base.",
      proBody2: "An optional commercial companion — featuring a real-time local Apple Silicon (or BYOK) voice + vision desktop copilot and macOS notch live HUD — is planned as a separate preview release; early-access announcements will be published here.",
      surfireEyebrow: "Also from Surfire",
      surfireDesc: "Millisecond whole-disk file search, Open/Save Quick Switch, PDF highlight & free offline AI for macOS & Windows — native Rust (MIT).",
      surfireCta: "Explore Lumen on GitHub ↗",
      footerBrand: "Vela v0.9.1-rc.1 · GNU AGPL-3.0-or-later (Core & Apps) · MIT (Protocol, SKILL.md & Docs) · Commercial Dual-License · Zero Telemetry",
      footReleases: "Releases",
      footArch: "Architecture",
      footVerify: "Verification Matrix",
      footSecurity: "Security",
      footLicense: "License",
      footI18nLabel: "README Languages:",
      themeToggleAria: "Toggle light or dark appearance",
      mobileMenuOpenAria: "Open navigation menu",
      mobileMenuCloseAria: "Close navigation menu",
      mobileDrawerOtherLangs: "Other languages:",
      mobileDrawerReadmes: "README translations",
      noticeDismissAria: "Dismiss language notice"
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
  var siteHeader = document.querySelector(".site-header");
  var langSelect = document.getElementById("lang-select");
  var localeNotice = document.getElementById("locale-notice");
  var localeNoticeText = document.getElementById("locale-notice-text");
  var localeNoticeLink = document.getElementById("locale-notice-link");
  var localeNoticeDismiss = document.getElementById("locale-notice-dismiss");
  var themeToggle = document.getElementById("theme-toggle");
  var mobileMenuToggle = document.getElementById("mobile-menu-toggle");
  var mobileNavDrawer = document.getElementById("mobile-nav-drawer");
  var mobileNavBackdrop = document.getElementById("mobile-nav-backdrop");
  var roleTabs = document.querySelectorAll(".role-tab, .hero-tab");
  var rolePanel = document.getElementById("role-panel");
  var roleTitle = document.getElementById("role-title");
  var rolePair = document.getElementById("role-pair");
  var roleDesc = document.getElementById("role-desc");
  var roleCond = document.getElementById("role-cond");
  var copyButtons = document.querySelectorAll(".copy-btn[data-copy-target]");
  var copyTimers = {};
  var desktopNavQuery = window.matchMedia ? window.matchMedia("(min-width: 961px)") : null;
  var noticeDismissed = false;

  var ua = (navigator.platform || "") + " " + (navigator.userAgent || "");
  var detectedOs = /Android/i.test(ua) ? "android" : (/Win/i.test(ua) ? "windows" : "macos");
  var activeRole = "phone";

  function resolveLocale() {
    var loc = root.dataset.locale || "en";
    if (loc === "zh" || loc === "zh-Hans" || loc === "zh-CN") return "zh-CN";
    return "en";
  }

  function resolveLang() {
    return resolveLocale() === "zh-CN" ? "zh" : "en";
  }

  function resolveNoticeLocale() {
    var loc = root.dataset.noticeLocale || "";
    if (loc === "zh-Hant") loc = "zh-TW";
    return LOCALE_NOTICES[loc] ? loc : null;
  }

  function isMobileMenuOpen() {
    return Boolean(mobileNavDrawer && !mobileNavDrawer.hidden);
  }

  function syncMobileMenuLabel() {
    if (!mobileMenuToggle) return;
    var dict = COPY[resolveLang()] || COPY.en;
    mobileMenuToggle.setAttribute("aria-label", isMobileMenuOpen() ? dict.mobileMenuCloseAria : dict.mobileMenuOpenAria);
  }

  function syncMobileDrawerPosition() {
    if (!siteHeader || !mobileNavDrawer) return;
    var top = Math.max(0, Math.round(siteHeader.getBoundingClientRect().bottom));
    mobileNavDrawer.style.top = top + "px";
  }

  function setMobileMenuOpen(open, restoreFocus) {
    if (!mobileMenuToggle || !mobileNavDrawer || !mobileNavBackdrop) return;
    if (open) {
      syncMobileDrawerPosition();
    }
    mobileNavDrawer.hidden = !open;
    mobileNavBackdrop.hidden = !open;
    mobileMenuToggle.setAttribute("aria-expanded", open ? "true" : "false");
    syncMobileMenuLabel();
    if (!open && restoreFocus) {
      mobileMenuToggle.focus();
    }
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
    var noticeLocale = resolveNoticeLocale();
    var info = noticeLocale ? LOCALE_NOTICES[noticeLocale] : null;
    if (!info || noticeDismissed) {
      localeNotice.hidden = true;
      localeNoticeText.removeAttribute("lang");
      localeNoticeLink.removeAttribute("lang");
      return;
    }
    var dict = COPY[resolveLang()] || COPY.en;
    localeNoticeText.textContent = info.text;
    localeNoticeText.setAttribute("lang", noticeLocale);
    localeNoticeLink.textContent = info.linkLabel;
    localeNoticeLink.setAttribute("lang", noticeLocale);
    localeNoticeLink.setAttribute("href", info.href);
    if (localeNoticeDismiss) localeNoticeDismiss.setAttribute("aria-label", dict.noticeDismissAria);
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
    root.dataset.locale = locale;
    root.dataset.lang = locale === "zh-CN" ? "zh" : "en";
    root.lang = locale;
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

    syncMobileMenuLabel();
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
      var next = langSelect.value === "zh-CN" ? "zh-CN" : "en";
      noticeDismissed = false;
      root.dataset.locale = next;
      root.dataset.lang = next === "zh-CN" ? "zh" : "en";
      root.lang = next;
      delete root.dataset.noticeLocale;
      try {
        localStorage.setItem("vela-lang", next);
      } catch (e) {}
      applyCopy();
    });
  }

  if (localeNoticeDismiss && localeNotice) {
    localeNoticeDismiss.addEventListener("click", function () {
      noticeDismissed = true;
      localeNotice.hidden = true;
      if (localeNoticeText) localeNoticeText.removeAttribute("lang");
      if (localeNoticeLink) localeNoticeLink.removeAttribute("lang");
    });
  }

  if (mobileMenuToggle && mobileNavDrawer && mobileNavBackdrop) {
    mobileMenuToggle.addEventListener("click", function () {
      setMobileMenuOpen(!isMobileMenuOpen(), false);
    });

    mobileNavBackdrop.addEventListener("click", function () {
      setMobileMenuOpen(false, true);
    });

    var drawerLinks = mobileNavDrawer.querySelectorAll("a");
    for (var d = 0; d < drawerLinks.length; d++) {
      drawerLinks[d].addEventListener("click", function () {
        setMobileMenuOpen(false, false);
      });
    }

    document.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape" && isMobileMenuOpen()) {
        ev.preventDefault();
        setMobileMenuOpen(false, true);
      }
    });

    window.addEventListener("resize", function () {
      if (isMobileMenuOpen()) {
        if (desktopNavQuery && desktopNavQuery.matches) {
          setMobileMenuOpen(false, false);
        } else {
          syncMobileDrawerPosition();
        }
      }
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
