(function () {
  var COPY = {
    zh: {
      pageTitle: "Vela — 把手机和平板变成 Mac 与 Windows 的 120Hz 原生无线副屏与桌面互控工具",
      pageDescription: "Vela 是面向 Mac（Apple Silicon）、Windows 11/10 与 Android 10+ 打造的 AGPL-3.0 开源（协议与插件层 MIT，支持商业双许可）原生无线副屏与跨平台桌面互控：不黑屏、不锁屏、高码率 120Hz 硬件 HEVC（解锁态零切层闪烁）+ 锁屏/兼容 4:4:4 无损静态叠层、触控板手势 2.0、全平台手柄与虚拟手柄震动直通、全输入法中文/语音零误删、刷指纹远程解锁与 USB-C / LAN / Tailscale / iroh 多路直连。",
      skip: "跳到主要内容",
      navStart: "场景上手",
      navShowcase: "界面一览",
      navSharpness: "画质与叠层",
      navPlatforms: "三端原生",
      navPillars: "核心体验",
      navSpecs: "工程指标",
      navPrivacy: "隐私底线",
      navLicense: "开源协议",
      heroBadge: "v0.8.0 · macOS 15+ · Windows 11/10 · Android 10+ · AGPL-3.0 + MIT 协议层",
      heroStack: "三端全原生架构 · 双向 Ed25519 mTLS 1.3 · 共享 Rust QUIC / iroh P2P 传输核",
      heroTitle: "手机控电脑、平板当副屏、电脑控电脑——三端原生的 120Hz 无线工作空间。",
      heroSubtitle: "不黑屏、不锁屏、横竖屏原位自适应。解锁会话采用高码率硬件 HEVC 120Hz 零切层闪烁推流，锁屏与兼容路径自动叠加 4:4:4 无损静态帧；内置 Mac 级触控板手势 2.0、全平台实体/虚拟手柄双马达震动、全输入法中文与语音直注、刷指纹远程解锁与 USB-C 自动优先低延迟直连。",
      ctaDownloadMac: "下载 macOS 版 (.dmg)",
      ctaDownloadWin: "下载 Windows 版 (Setup / ZIP)",
      ctaDownloadAndroid: "下载 Android 版 (.apk)",
      ctaReleases: "Stable / RC 全部版本",
      step1Label: "第 1 步 · 先选你的使用场景",
      step2Label: "第 2 步 · 按平台安装对应端",
      rolePhoneTab: "手机控电脑",
      roleTabletTab: "平板当副屏",
      roleDesktopTab: "电脑控电脑",
      rolePhoneTitle: "Android 手机遥控 / 延伸 Mac 与 Windows",
      rolePhonePair: "控制端：Android 10+ 手机 → 被控端：macOS / Windows",
      rolePhoneDesc: "默认按手机比例生成不打扰主屏的独立虚拟副屏，随时旋转切换竖屏/横屏；支持 Mac 级触控板手势 2.0（不劫持系统侧边返回）、全输入法中文与语音直注、屏幕虚拟手柄与蓝牙/USB 手柄双马达震动、USB-C 插线自动切有线以及刷指纹远程解锁。",
      rolePhoneCond: "边界条件：60/90/120Hz 取决于屏幕刷新率与网络带宽；Windows 虚拟副屏需搭配开源驱动（MTT VDD / SudoVDA），手柄注入需安装 ViGEmBus；远程锁屏解锁需按需开启 macOS 屏幕共享或 Windows VelaHostService。",
      roleTabletTitle: "Android 平板 / 折叠屏变身 120Hz 无线扩展副屏",
      roleTabletPair: "副屏端：Android 10+ 平板 → 主机端：macOS / Windows",
      roleTabletDesc: "物理主屏保持亮屏可用，平板原位动态匹配分辨率与方向；搭配蓝牙键鼠、MacBook 级触控板手势 2.0、Xbox/PS5/Switch Pro 手柄直通与手写笔压感倾角，开窗智能跟随活跃副屏，插上 USB-C 线自动优先极速有线隧道。",
      roleTabletCond: "边界条件：5GHz Wi-Fi 或 USB-C（宿主已装 adb 时自动配置并自愈 adb reverse）下可跑满高帧率低延迟；广域网/5G 下 ABR 2.0 自动按链路 RTT 降升码率；Windows 虚拟屏需安装 MTT VDD / SudoVDA。",
      roleDesktopTitle: "Mac ↔ Windows / 同平台原生桌面互控（Desktop Viewer）",
      roleDesktopPair: "控制端：macOS / Windows → 被控端：macOS / Windows",
      roleDesktopDesc: "一台电脑直接操控最多 4 台热待机 Mac / Windows 主机，硬件解码零拷贝渲染、原生低延迟音频、双向剪贴板，macOS 观看器内置串流防熄屏与免驱 Xbox One 有线手柄 GIP 透传，桌面默认直控主屏并可热切虚拟屏或其他物理屏。",
      roleDesktopCond: "边界条件：macOS 与 Windows 原生桌面客户端（Mac ↔ Win / 同平台互控）均已完整内置于 Stable 正式版；Windows 手柄模拟需在被控端安装开源 ViGEmBus 驱动。",
      chanStableTag: "Stable 正式版 · v0.7.4 GA",
      chanStableDesc: "最新稳定发行版（releases/latest）：完整覆盖 macOS/Windows 宿主与桌面互控 Viewer、Android 客户端、触控板手势 2.0、全平台实体/虚拟手柄震动、USB-C ADB 自动优先与自愈、统一 Ed25519 跨网身份及全输入法语音零误删。",
      chanRcTag: "Prerelease 预览通道 · v0.8.0-rc.1",
      chanRcDesc: "提前体验下一阶段新特性与修复的候选构建（应用内可一键切换 Stable / RC 双通道，所有更新包均经 Ed25519 离线签名强校验）。",
      winCardTitle: "Vela Windows 11/10 (x64) 安装包与便携版",
      winCardFiles: "Vela-0.8.0-win64-setup.exe（推荐） · Vela-windows-x64-portable.zip（零残留便携版）",
      winCardCtaStable: "下载 Stable 安装包 (v0.7.4 .exe)",
      winCardCtaRc: "v0.8.0-rc.1 预览版 / 全部版本",
      copyBtn: "复制命令",
      copiedBtn: "已复制",
      cmdMac: "brew install --cask --no-quarantine surfire/tap/vela",
      cmdAndroid: "adb reverse tcp:47891 tcp:47891",
      noteMac: "推荐使用 Homebrew Cask 安装或升级；若手动下载 DMG 拖入 /Applications 且社区无公证构建首次拦截，在终端执行一次 xattr -dr com.apple.quarantine /Applications/VelaHost.app 放行。按菜单栏引导授予「屏幕录制」与「辅助功能」即可开箱使用（锁屏指纹解锁按需开启「屏幕共享」）。",
      noteWin: "支持 Windows 11 / 10 x64（提供安装版 Vela-0.8.0-win64-setup.exe 与零残留便携版 Vela-windows-x64-portable.zip），已内置原生桌面互控客户端（Win ↔ Win / Mac）。安装向导可选安装 VelaHostService 系统服务以解锁锁屏与 UAC；搭配 MTT VDD / SudoVDA 获得自适应虚拟副屏，搭配 ViGEmBus 获得虚拟手柄与震动。",
      noteAndroid: "安装 Vela-android-arm64.apk（Android 10+）即可同 Wi-Fi 一键发现或扫码配对多台 Mac / Windows；外网自动复用 Tailscale / FlClash TUN 或 iroh P2P。支持「优先 USB（默认）/ 仅 USB / 优先无线」三模式；当电脑已装 adb 时宿主会自动下发并周期自愈 adb reverse 规则，仅在手动环境才需执行上方命令。",
      filmBadge: "15s · 概念短片预览",
      filmTitle: "Vela — Fluid Remote Workspace",
      filmDesc: "15 秒折纸定格概念短片：一帆贯通桌面与移动屏幕。完整版实机宣传片与全功能深度演示视频即将上线。",
      showcaseTitle: "克制、温润、零臃肿的原生界面",
      showcaseLead: "遵循 Vela Design Language 2.0（全端通过 WCAG AA ≥ 4.5:1 对比度校验）：浅色采用 Warm-Paper 暖纸底色，深色采用低疲劳炭灰，Android 远程会话采用纯黑 OLED 沉浸画布。点击右上角主题按钮可实时预览浅/深色切换。",
      shotMacPopoverTag: "macOS 菜单栏 · 实机截图",
      shotMacPopoverTitle: "常驻菜单栏，一扫即连",
      shotMacPopoverBody: "实时展示连接状态、隐私遮蔽一次性二维码、虚拟副屏开关与一键归位窗口，平时静默驻留零打扰。",
      shotMacSettingsTag: "macOS 原生 SwiftUI 设置 · 实机截图",
      shotMacSettingsTitle: "精细控制，不堆砌废话",
      shotMacSettingsBody: "涵盖虚拟屏拼接位置、开机自启、Tailscale / 局域网网络引导、内置 Desktop Viewer 与 Stable / RC 双通道更新器。",
      slotAndroidTag: "Android OLED 会话 · 界面示意",
      slotAndroidTitle: "纯黑 OLED 沉浸桌面 + 可折叠底部交互坞",
      slotAndroidBody: "100% 隐藏系统栏与挖孔避让，120Hz NDK 零 GC 硬件解码、独立本地光标、上滑 CoverFlow 多主机速切与国产中文输入法胶囊随时呼出。",
      slotWinTag: "Windows 原生宿主 + 桌面客户端 · 界面示意",
      slotWinTitle: "零拷贝硬件推流 + 系统级锁屏解锁 + 桌面互控",
      slotWinBody: "轻量托盘与 WebView2 设置面板，集成 DXVA/D3D11 桌面客户端、一次性配对码隐私遮罩、MTT VDD / SudoVDA 虚拟副屏与 VelaHostService 管理员通道。",
      sharpTitle: "实事求是的双路径画质：高码率硬件 HEVC 实时流 + 4:4:4 无损静态叠层",
      sharpLead: "解锁态常规桌面统一走高码率硬件 HEVC（8/10-bit）零拷贝直出 SurfaceView，确保 60/90/120Hz 流畅且彻底消除静/动态切层闪烁；在 Windows Winlogon 锁屏、Apple RFB 与非 NDK 兼容解码路径，Vela 通过 BitmapOverlay 呈现 4:4:4 无损静态叠层。拖动下方滑块对比传统低码率 4:2:0 色度抽样与 4:4:4 无损静态叠层的边缘清晰度。",
      sharpLeftPill: "左侧 · 传统低码率 4:2:0 色度抽样",
      sharpRightPill: "右侧 · 4:4:4 无损叠层（锁屏 / RFB / 兼容路径）",
      sharpZoomOff: "开启 2× 像素微距",
      sharpZoomOn: "退出 2× 像素微距",
      sharpHint: "左右拖动中间分隔线，观察深色背景下的红色关键字、青色类型名与细小中文注释；常规解锁桌面运行零切层闪烁的高码率硬件 HEVC 流，锁屏与兼容路径按需启用 4:4:4 无损 BitmapOverlay。",
      platformsTitle: "三端全原生协同：手机、平板与电脑互为工作台",
      platformsLead: "共享同一套 Rust QUIC + mTLS 1.3 + iroh P2P 内核，各端坚持原生系统 API，告别 Electron 内存臃肿与软件解码发热。",
      platMacTag: "Apple Silicon · macOS 15+",
      platMacTitle: "macOS 原生宿主 + 桌面客户端",
      platMacBody: "自动创建不打扰主屏的 2x HiDPI 虚拟副屏，支持横竖屏原位切换、120fps 零延迟硬编、幂等窗口拉取/断开精确归位、不污染剪贴板的中文直输、ADB 隧道自动自愈，以及内置 Desktop Viewer（最多 4 台热待机、串流防熄屏、GameController 与免驱 Xbox One 有线 GIP 手柄透传）。",
      platWinTag: "Windows 11 / 10 · x64",
      platWinTitle: "Windows 原生宿主 + 桌面客户端",
      platWinBody: "事件驱动 DXGI 3 槽无锁 GPU 采集与同拍出帧 NVENC 真 10-bit HDR PQ（BT.2020）硬编，内置 Desktop-to-Desktop 桌面互控 Viewer（支持 Win ↔ Win / Mac，DXVA/D3D11 零拷贝硬解、WASAPI Opus/PCM16 音频、1:1 原生键位与最多 4 台热待机），搭配虚拟副屏旋转秒切、ViGEmBus 手柄与双马达震动、托盘托管 ADB 自愈及 VelaHostService 锁屏与 UAC 操控。",
      platAndroidTag: "Android 10+ · 手机 / 平板 / 折叠屏",
      platAndroidTitle: "Android 沉浸式客户端",
      platAndroidBody: "覆盖 Android 10+，120Hz 零拷贝硬件解码 + 原生 AAudio 低延迟音频、三套可切 MacBook 级触控板手势 2.0（完整归还边缘返回）、Xbox/PS5/Switch Pro 实体与屏幕虚拟手柄及震动回传、滚动哨兵全输入法中文/语音直注、USB-C 插线自动切有线、多主机 CoverFlow 秒切与指纹解锁保险库。",
      pillarsTitle: "六大核心体验，直击跨设备远程办公每一处痛点",
      pillarsLead: "从主屏不黑屏、横竖屏自适应，到中文输入法、桌面互控与锁屏解锁，每一项能力均明确标注适用条件与工程边界。",
      pillar1Title: "不黑屏虚拟副屏 & 旋转秒切",
      pillar1Body: "Mac（原生 CGVirtualDisplay）与 Windows（搭配 MTT VDD / SudoVDA）均可按手机或平板比例动态生成独立虚拟副屏，实体主屏始终亮屏可用；支持虚拟屏与实体屏自由热切，断开自动归位窗口。",
      pillar2Title: "高码率硬件 HEVC 120Hz & 4:4:4 无损叠层",
      pillar2Body: "解锁态常规会话采用高码率硬件 HEVC（8/10-bit）零拷贝直出 SurfaceView，支持 60/90/120Hz 档位且零切层闪烁；Windows 锁屏安全桌面、Apple RFB 与非 NDK 兼容路径自动提供 4:4:4 无损静态叠层。",
      pillar3Title: "全输入法中文直注、手势 2.0 与手柄外设满血",
      pillar3Body: "滚动哨兵 + 标准选区回声原生兼容水杉、微信、搜狗、Jovi 与 Gboard（中文与语音上屏退格零误删、不污染剪贴板）；提供 3 套无国产 ROM 冲突的 Mac 触控板手势 2.0，以及 Xbox/PS5/Switch Pro 实体与屏幕虚拟手柄双马达震动、手写笔压感倾角。",
      pillar4Title: "刷指纹远程解锁 Mac & Windows",
      pillar4Body: "电脑锁屏或合盖休眠后，在手机上刷一下指纹或面容即可安全唤醒并解锁进入桌面（Mac 需开启屏幕共享、Windows 需安装 VelaHostService）；解锁凭据严格锁在手机硬件安全芯片，用后即焚。",
      pillar5Title: "多路并发直连：USB-C / LAN / Tailscale / iroh",
      pillar5Body: "默认 USB-C ADB 优先（支持插线自动切换与「仅 USB」模式、4 MiB 桥接缓冲、毫秒级 EOF 快速失败与宿主 adb reverse 自动自愈）；同 Wi-Fi 自动发现秒连；外网透明复用 Tailscale / FlClash TUN 与 iroh P2P 打洞竞速（RFC 9000 1200 B 下限、关闭 PMTUD）。",
      pillar6Title: "多主机热待机 & 桌面互控闭环",
      pillar6Body: "Android、macOS 与 Windows 均支持最多 4 台主机同时在线热待机秒切（后台零 GPU/零带宽占用）；配套实时缩略图窗口全览、低延迟音频回传、双向剪贴板与 SHA-256 校验文件互传。",
      specsTitle: "真机验证的工程指标与诚实边界",
      specsLead: "所有延迟与协议边界均区分自动单元测试与真实硬件条件，详见仓库验证矩阵（VERIFICATION_MATRIX.md）。",
      stat1Label: "端到端硬件采集、HEVC 硬编与 Android NDK 零 GC 解码（支持 60/90/120Hz 档位，实际帧率视设备与链路而定）",
      stat2Label: "局域网 QUIC 实测 RTT（Windows 11 RTX 4070 Ti SUPER ↔ Android，10-bit HEVC；WAN/5G 取决于链路 RTT）",
      stat3Label: "遵循 RFC 9000 最小 QUIC UDP 载荷下限并关闭 PMTUD（避开 1280B IPv6/VPN 大包黑洞；双层隧道内层不足 1200 B 时建议切 USB / 直连 IPv6 / iroh 中继）",
      stat4Label: "锁屏安全桌面、Apple RFB 与兼容路径提供 4:4:4 无损静态叠层；解锁态走高码率硬件 HEVC 直出，零切层闪烁",
      deepDivePill: "工程深度解析",
      deepDiveTitle: "展开查看 QUIC Stream-per-Frame、RFC 9000 1200B 边界、零拷贝管线与 mTLS 1.3 协议细节",
      dd1Title: "QUIC Stream-per-Frame + 不可靠数据报混合调度",
      dd1Body: "视频帧走独立单向流并配合 gop_id 纪元围栏（绝不静默丢弃参考 P 帧，仅丢弃非参考帧或整代无缝切新 IDR）；严格遵守 RFC 9000 §14 1200 B QUIC UDP 载荷地板并禁用 PMTUD 防止 1280B IPv6/VPN 黑洞（对内层有效载荷不足 1200 B 的双层隧道诚实回退至 USB / 直连 IPv6 / iroh 中继）。USB-C 桥接配备 4 MiB 缓冲、TCP Keepalive、4s 写超时与 <5ms EOF 快速失败；高频指针/滚轮/手写笔/手柄（0x05 FastInput）与 120Hz 光标（0x06）走 QUIC Unreliable Datagram，Opus 音频走独立单向流（0x03），ABR 2.0 结合滑动窗口 min-RTT 与 BBR3 平滑调档。",
      dd2Title: "零 GC 解码、事件驱动 GPU 管线与锁屏/兼容 4:4:4 叠图",
      dd2Body: "Android 通过 dlopen 直接驱动 NDK AMediaCodec（16KB 页对齐 arm64 JNI）零拷贝直出 SurfaceView；Windows 宿主机采用事件驱动 DXGI Duplication（<0.2ms 交帧唤醒、静止 0% CPU）与同拍即时出帧 NVENC 3 槽环缓冲，Windows 桌面客户端采用 Media Foundation DXVA/D3D11 零拷贝硬件解码。解锁态常规会话采用高码率硬件 HEVC 消除切层闪烁；Winlogon 锁屏、Apple RFB 与非 NDK 兼容路径自动叠加 4:4:4 无损 BitmapOverlay。",
      dd3Title: "跨通道统一 Ed25519 身份、原子撤销与加固远程解锁",
      dd3Body: "局域网 mTLS 1.3 与 iroh P2P 严格复用同一 32 字节 Ed25519 身份密钥（跨网切换不再误报失效），Stream 0 通过 AuthorizedClientsStore 或用后即焚的一次性 Hello.pairing_token（新设备入网即 CSPRNG 自动轮换 + 隐私遮罩 + 服务端原子撤销实时 401 踢出）执行准入控制；macOS 锁屏解锁通过纯 Rust vela-rfb 加固 Apple DH（128–4096-bit 模数上界 + 12 字节 Banner 实测竞速），Windows 通过加固的 VelaHostService（LocalSystem）派生 --session-agent 执行原生 SendSAS 与 Winlogon 硬件扫描码直输。",
      dd4Title: "诚实单席位仲裁与零分配可观测遥测",
      dd4Body: "严格锚定 OS HID 空闲遥测（1.5s），主机键鼠活跃时连同远端 TextCommit 均退让不抢焦点、不污染剪贴板；所有 AX / UIA 探测隔离在串行队列并强制 80ms 熔断，绝不强开 Electron AXManualAccessibility；macOS 与 Windows 均提供默认关闭、开启零堆分配的 SessionTelemetry 环形缓冲（单窗口 p50/p95/p99）与 WorkspaceProfileStore。",
      privacyTitle: "4 条写进代码的隐私与系统工程底线",
      privacyLead: "不靠免责声明，每一条底线直接落到加密握手、硬件保险库与操作系统边界上。",
      priv1Title: "零信任端到端直连加密，无中转明文服务器",
      priv1Body: "配对时通过带隐私遮罩的一次性二维码或配对码固定双向自签 Ed25519 证书指纹，所有视频帧、音频流、键鼠输入、剪贴板与文件传输全部在 mTLS 1.3 加密隧道内直连完成。",
      priv2Title: "锁屏解锁凭据硬件级隔离，用后即焚",
      priv2Body: "可选保存的 Mac / Windows 解锁密码严格绑定硬件级 AndroidKeyStore 与 BiometricPrompt CryptoObject，每次必须通过指纹或面容验证才按需解密，发送后立即清零内存。",
      priv3Tag: "零遥测 · 零 VPN 抢占",
      priv3Title: "无账号无埋点，与 FlClash / Tailscale 和平共存",
      priv3Body: "不设账号体系、零分析埋点、绝不内嵌 VPN 抢占 Android 唯一的 VpnService 槽位；透明复用你手机上已有的代理或异地组网，同时原生支持 iroh P2P。",
      priv4Tag: "Single-Seat · 80ms 熔断",
      priv4Title: "诚实尊重主机单席位，后台零拖慢",
      priv4Body: "基于 OS HID 空闲遥测（1.5s）在主机有人操作时自动退让不抢焦点；所有 AX / UIA 探测运行在独立串行队列并强设 80ms 超时熔断，终端语音绝不自动补发回车。",
      licenseTitle: "v0.8+ 分层开源协议：AGPL-3.0 核心 + MIT 协议/插件层 + 商业双许可",
      licenseLead: "核心引擎与应用（Surfire/Vela v0.8+）采用 AGPL-3.0-or-later 并提供商业双许可；vela-protocol、SKILL.md、插件模板与文档保持 MIT 零门槛集成；Vela-Pro 商业版为专有发行版。为什么从 v0.8 开始切换为 AGPL-3.0？",
      lic1Tag: "v0.1–v0.7.x · 永久 MIT",
      lic1Title: "历史版本永久保持 MIT，绝不追溯",
      lic1Body: "v0.1 至 v0.7.x 所有已发布版本永久维持 MIT License，已基于历史版本构建、使用或分发的项目不受任何影响。",
      lic2Tag: "个人 · 自托管零影响",
      lic2Title: "个人与自托管用户 100% 免费无限制",
      lic2Body: "个人下载、从源码编译、二次修改与自建部署完全免费且没有任何限制，与以往体验完全一致。",
      lic3Tag: "AGPL-3.0 · 可持续开源",
      lic3Title: "守护开源可持续演进，拒绝闭源换皮收割",
      lic3Body: "防止第三方闭源换皮打包，或将 vela-rtc 弱网引擎与虚拟副屏直接封装为闭源付费中继 SaaS 克隆却不回馈社区；协议与插件胶水层仍为 MIT。",
      lic4Tag: "Commercial Dual-License",
      lic4Title: "清晰的商业双许可路径（类 RustDesk / Grafana）",
      lic4Body: "需要闭源集成、OEM 预装或商业分发的企业与厂商，可直接获取商业双许可授权；Vela-Pro 商业版面向企业增值场景独立发行。",
      footerBrand: "Vela v0.8.0 · AGPL-3.0 + MIT 协议层 · 商业双许可 · 用 ♥ 与 Gemini 打造",
      footReleases: "下载 Releases",
      footArch: "架构设计",
      footVerify: "验证矩阵",
      footContributing: "贡献指南",
      footSecurity: "安全策略",
      footChangelog: "更新日志",
      footLicense: "AGPL-3.0 / MIT 许可",
      langToggleLabel: "EN",
      langToggleAria: "Switch to English",
      themeToggleAria: "切换浅色或深色外观"
    },
    en: {
      pageTitle: "Vela — 120Hz Native Wireless Display & Cross-Platform Remote Desktop for Mac, Windows & Android",
      pageDescription: "Tiered open-source (AGPL-3.0 core + MIT protocol/plugin glue + Commercial Dual-License) native wireless display and desktop-to-desktop remote workspace for Apple Silicon macOS, Windows 11/10, and Android 10+: flicker-free 120Hz hardware HEVC + lossless 4:4:4 lock/fallback overlays, Touchpad Gestures 2.0, cross-platform hardware & virtual gamepads with rumble, universal CJK/voice IME, biometric unlock, and auto-prioritized USB-C / LAN / Tailscale / iroh transport.",
      skip: "Skip to main content",
      navStart: "Quick Start",
      navShowcase: "Interface",
      navSharpness: "Video & 4:4:4",
      navPlatforms: "3 Platforms",
      navPillars: "Capabilities",
      navSpecs: "Specs",
      navPrivacy: "Privacy",
      navLicense: "License",
      heroBadge: "v0.8.0 · macOS 15+ · Windows 11/10 · Android 10+ · AGPL-3.0 + MIT Glue",
      heroStack: "100% Native Across 3 Platforms · Mutual Ed25519 mTLS 1.3 · Shared Rust QUIC / iroh Core",
      heroTitle: "Phone to PC, Tablet as Wireless Display, Desktop to Desktop—one 120Hz native workspace.",
      heroSubtitle: "No black screen, no lock-out, instant portrait-to-landscape adaptation. Unlocked sessions stream flicker-free high-bitrate 120Hz hardware HEVC while lock-screen and fallback paths present crisp lossless 4:4:4 overlays—paired with Mac-grade Touchpad Gestures 2.0, cross-platform hardware & virtual gamepads with rumble, universal CJK/voice IME, biometric unlock, and USB-C auto-priority transport.",
      ctaDownloadMac: "macOS (.dmg)",
      ctaDownloadWin: "Windows (Setup / ZIP)",
      ctaDownloadAndroid: "Android (.apk)",
      ctaReleases: "Stable / RC Releases",
      step1Label: "Step 1 · Choose Your Scenario First",
      step2Label: "Step 2 · Install for Each Platform",
      rolePhoneTab: "Phone → PC",
      roleTabletTab: "Tablet as Display",
      roleDesktopTab: "Desktop → Desktop",
      rolePhoneTitle: "Control or Extend Your Mac & Windows from an Android Phone",
      rolePhonePair: "Controller: Android 10+ Phone → Host: macOS / Windows",
      rolePhoneDesc: "Spawns an adaptive virtual display matching your phone without blacking out your main monitor, with Mac-grade Touchpad Gestures 2.0 (preserving Android edge-back), universal CJK/voice IME, hardware & on-screen virtual gamepads with rumble, USB-C plug-in auto-switch, and biometric lock-screen unlock.",
      rolePhoneCond: "Conditions: 60/90/120Hz depends on display refresh rate and network bandwidth; Windows virtual displays use MTT VDD / SudoVDA and gamepads use ViGEmBus; remote unlock requires macOS Screen Sharing or Windows VelaHostService.",
      roleTabletTitle: "Turn Your Android Tablet or Foldable into a 120Hz Wireless Monitor",
      roleTabletPair: "Display: Android 10+ Tablet → Host: macOS / Windows",
      roleTabletDesc: "Keep your physical desktop bright while extending onto your tablet with hardware mouse/trackpad capture, Touchpad Gestures 2.0, Xbox/PS5/Switch Pro gamepad passthrough, stylus pressure & tilt, active-screen window following, and USB-C auto-priority wired streaming.",
      roleTabletCond: "Conditions: 5GHz Wi-Fi or wired USB-C (auto-configured & self-healed whenever adb is installed on host) delivers full high-framerate latency; off-LAN/5G links rely on ABR 2.0; Windows virtual displays use MTT VDD / SudoVDA.",
      roleDesktopTitle: "Native Desktop-to-Desktop Viewer (Mac ↔ Windows / Same OS)",
      roleDesktopPair: "Viewer: macOS / Windows → Host: macOS / Windows",
      roleDesktopDesc: "Control up to 4 hot-standby Macs or Windows PCs with zero-copy hardware decode, low-latency audio, bidirectional clipboard, automatic macOS keep-awake, driverless macOS Xbox One USB GIP gamepad passthrough, and live physical ↔ virtual display switching.",
      roleDesktopCond: "Conditions: Both macOS and Windows native Desktop Viewers (Mac ↔ Win / same OS) are built directly into Stable GA; Windows virtual controller injection requires the open-source ViGEmBus driver on the host.",
      chanStableTag: "Stable Release · v0.7.4 GA",
      chanStableDesc: "Latest GA release (releases/latest): macOS & Windows Hosts + Desktop Viewers, Android Client, Touchpad Gestures 2.0, cross-platform hardware & virtual gamepads with rumble, USB-C ADB auto-priority & self-heal, unified Ed25519 identity, and universal CJK/voice IME.",
      chanRcTag: "Prerelease Channel · v0.8.0-rc.1",
      chanRcDesc: "Early-access release candidates for upcoming features and fixes (switch Stable / RC channels inside the app; every release manifest is strictly Ed25519-verified).",
      winCardTitle: "Vela for Windows 11/10 (x64) Installer & Portable ZIP",
      winCardFiles: "Vela-0.8.0-win64-setup.exe (Recommended) · Vela-windows-x64-portable.zip (Zero-Trace Portable)",
      winCardCtaStable: "Download Stable Installer (v0.7.4 .exe)",
      winCardCtaRc: "v0.8.0-rc.1 RC / All Releases",
      copyBtn: "Copy",
      copiedBtn: "Copied",
      cmdMac: "brew install --cask --no-quarantine surfire/tap/vela",
      cmdAndroid: "adb reverse tcp:47891 tcp:47891",
      noteMac: "Install or upgrade cleanly via Homebrew Cask. If downloading the DMG manually for a community ad-hoc build, drag VelaHost.app to /Applications and clear quarantine once with: xattr -dr com.apple.quarantine /Applications/VelaHost.app. Grant Screen Recording & Accessibility via the menu bar (enable Screen Sharing for biometric unlock).",
      noteWin: "Supports Windows 11 / 10 x64 via Inno Setup installer (Vela-0.8.0-win64-setup.exe) or zero-trace portable ZIP (Vela-windows-x64-portable.zip), with the native Windows Desktop Viewer (Win ↔ Win / Mac) built in. Optionally installs VelaHostService for Winlogon unlock & UAC; pair with MTT VDD / SudoVDA for virtual screens and ViGEmBus for gamepads.",
      noteAndroid: "Install Vela-android-arm64.apk (Android 10+) for LAN mDNS discovery, QR pairing across Macs & PCs, and Tailscale / FlClash / iroh P2P off-LAN. Supports Prefer USB (default), USB Only, and Wireless First modes—hosts with adb installed automatically configure and self-heal adb reverse tcp:47891 tcp:47891.",
      filmBadge: "15s · Teaser Preview",
      filmTitle: "Vela — Fluid Remote Workspace",
      filmDesc: "A 15-second papercraft stop-motion teaser capturing seamless cross-screen flow. Full live-capture showcase and feature deep-dive films are coming soon.",
      showcaseTitle: "Calm, tactile, zero-bloat native interfaces",
      showcaseLead: "Built on Vela Design Language 2.0 (WCAG AA ≥ 4.5:1 verified across all platforms): Warm-Paper in light mode, low-glare graphite in dark mode, and true-black OLED for Android sessions. Toggle the theme button in the top-right to preview light/dark adaptation live.",
      shotMacPopoverTag: "macOS Menu Bar · Real Capture",
      shotMacPopoverTitle: "Lives in your menu bar, ready in one scan",
      shotMacPopoverBody: "Live session status, privacy-masked one-time QR pairing, virtual display controls, and one-click window return—quietly out of your way until needed.",
      shotMacSettingsTag: "macOS Native SwiftUI Settings · Real Capture",
      shotMacSettingsTitle: "Precise controls, zero clutter",
      shotMacSettingsBody: "Configure virtual display placement, launch at login, Tailscale / LAN guidance, built-in Desktop Viewer, and Stable / RC updates.",
      slotAndroidTag: "Android OLED Session · UI Blueprint",
      slotAndroidTitle: "True-black OLED canvas + collapsible bottom dock",
      slotAndroidBody: "Edge-to-edge immersion with cutout protection, 120Hz zero-GC NDK hardware decode, local cursor, swipe-up CoverFlow host switching, and instant CJK IME capsule.",
      slotWinTag: "Windows Native Host & Viewer · UI Blueprint",
      slotWinTitle: "Zero-copy GPU streaming + system unlock + Desktop Viewer",
      slotWinBody: "Lightweight tray & WebView2 settings paired with DXVA/D3D11 Desktop Viewer, one-time QR privacy mask, MTT VDD / SudoVDA virtual displays, and VelaHostService.",
      sharpTitle: "Honest dual-path clarity: 120Hz high-bitrate hardware HEVC + lossless 4:4:4 overlay",
      sharpLead: "Unlocked desktop sessions stream continuously over high-bitrate hardware HEVC (8/10-bit) directly onto SurfaceView for 60/90/120Hz motion with zero layer-swap flicker. For Windows Winlogon lock screens, Apple RFB, and Java fallback decode paths, Vela presents lossless 4:4:4 BitmapOverlay frames. Drag the divider below to compare low-bitrate 4:2:0 subsampling against lossless 4:4:4.",
      sharpLeftPill: "Left · Typical Low-Bitrate 4:2:0 Stream",
      sharpRightPill: "Right · Lossless 4:4:4 Overlay (Lock / RFB / Fallback)",
      sharpZoomOff: "Enable 2× Macro Zoom",
      sharpZoomOn: "Exit 2× Macro Zoom",
      sharpHint: "Drag the divider to inspect red keywords, cyan types, and fine CJK comments. Active unlocked desktops use flicker-free high-bitrate hardware HEVC; lock-screen and fallback paths use lossless 4:4:4 BitmapOverlay.",
      platformsTitle: "Three native platforms, one fluid wireless workspace",
      platformsLead: "Every platform shares the exact same Rust QUIC, mTLS 1.3, and iroh P2P engine—wrapped strictly in native OS APIs with zero Electron bloat.",
      platMacTag: "Apple Silicon · macOS 15+",
      platMacTitle: "Native macOS Host & Desktop Viewer",
      platMacBody: "Creates a non-intrusive 2x HiDPI virtual display on demand, rotates in place with idempotent window pull & return, encodes at 120fps zero-delay, self-heals USB ADB tunnels, and includes a native Desktop-to-Desktop Viewer (up to 4 hot-standby hosts, automatic display keep-awake, and driverless Xbox One USB GIP + GameController rumble passthrough).",
      platWinTag: "Windows 11 / 10 · x64",
      platWinTitle: "Native Windows Host & Desktop Viewer",
      platWinBody: "Event-driven 3-slot zero-copy DXGI capture with same-tick NVENC 10-bit HDR PQ (BT.2020) encoding plus a built-in Desktop-to-Desktop Viewer (Win ↔ Win / Mac with DXVA/D3D11 zero-copy decode, WASAPI Opus/PCM16 audio, 1:1 native keymap, and up to 4 hot-standby hosts), adaptive virtual display rotation, ViGEmBus virtual gamepad & rumble, user-session ADB self-heal, and VelaHostService Winlogon & UAC control.",
      platAndroidTag: "Android 10+ · Phone / Tablet / Foldable",
      platAndroidTitle: "Immersive Android Client",
      platAndroidBody: "Supports Android 10+, 120Hz zero-copy hardware decode + native AAudio low-latency audio, 3 switchable Mac-grade Touchpad Gestures 2.0 presets (zero edge-back conflict), Xbox/PS5/Switch Pro & on-screen virtual gamepads with rumble, rolling-sentinel CJK/voice IME, USB-C auto-switch, CoverFlow multi-host switching, and biometric vault.",
      pillarsTitle: "Six flagship capabilities built for real cross-device productivity",
      pillarsLead: "Engineered with explicit operating conditions and honest OS boundaries across Apple Silicon Macs, Windows 11 GPUs, and Android phones & tablets.",
      pillar1Title: "Non-Intrusive Virtual Display & Instant Rotation",
      pillar1Body: "Dynamic virtual monitors on Mac (CGVirtualDisplay) and Windows (with MTT VDD / SudoVDA) keep physical screens bright and usable. Switch freely between virtual and physical monitors with automatic window return on disconnect.",
      pillar2Title: "High-Bitrate 120Hz HEVC & Lossless 4:4:4 Overlay",
      pillar2Body: "Unlocked desktop sessions stream high-bitrate hardware HEVC (8/10-bit, 60/90/120Hz) zero-copy onto SurfaceView with zero layer-swap flicker; Windows Winlogon lock screens, Apple RFB, and non-NDK fallback paths deliver lossless 4:4:4 BitmapOverlay frames.",
      pillar3Title: "Universal CJK/Voice IME, Gestures 2.0 & Gamepads",
      pillar3Body: "Rolling-sentinel + standard selection-echo IME works cleanly across Metasequoia, WeType, Sogou, Jovi, and Gboard with zero voice double-backspace or clipboard pollution—paired with 3 Mac-grade Touchpad Gestures 2.0 presets, Xbox/PS5/Switch Pro & virtual gamepads with dual-motor rumble, and full stylus tilt/pressure.",
      pillar4Title: "Biometric Remote Unlock (Mac & Windows)",
      pillar4Body: "Wake and unlock sleeping Macs (via Screen Sharing) or locked Windows PCs (via VelaHostService) with a single fingerprint or face scan. Optional credentials live strictly in hardware-backed AndroidKeyStore and are zeroed after use.",
      pillar5Title: "Multi-Path Racing: USB-C / LAN / Tailscale / iroh",
      pillar5Body: "Defaults to USB-C ADB priority (plug-in auto-switch, USB Only mode, 4 MiB bridge buffers, <5ms EOF fail-fast, and automatic host adb reverse self-heal), alongside zero-config mDNS LAN, existing Tailscale / FlClash TUN reuse, and built-in iroh P2P over RFC 9000 1200B QUIC with PMTUD disabled.",
      pillar6Title: "Hot-Standby Multi-Host & Desktop-to-Desktop Loop",
      pillar6Body: "Keep up to 4 paired Macs and Windows PCs connected on Android, macOS, and Windows with instant switching and zero idle GPU/bandwidth cost—plus live Mission Control thumbnails, low-latency audio, clipboard sync, and SHA-256 verified file transfer.",
      specsTitle: "Hardware-verified numbers & honest transport boundaries",
      specsLead: "Every metric separates automated unit/CI gates from real-hardware conditions—see docs/VERIFICATION_MATRIX.md.",
      stat1Label: "End-to-end hardware capture, HEVC encode, and zero-GC Android NDK decode (60/90/120Hz depending on display, GPU & link)",
      stat2Label: "Measured LAN QUIC RTT (Windows 11 RTX 4070 Ti SUPER ↔ Android on LAN, 10-bit HEVC; WAN/5G varies with link RTT)",
      stat3Label: "RFC 9000 minimum QUIC UDP payload floor with PMTUD disabled (avoids 1280B IPv6/VPN blackholes; double-TUN paths below 1200B should use USB / direct IPv6 / iroh relay)",
      stat4Label: "Lossless 4:4:4 BitmapOverlay for Winlogon lock screen, Apple RFB & fallback paths; unlocked desktops stream flicker-free high-bitrate hardware HEVC",
      deepDivePill: "Engineering Deep-Dive",
      deepDiveTitle: "Expand QUIC Stream-per-Frame, RFC 9000 1200B floor, zero-copy pipelines & mTLS 1.3 details",
      dd1Title: "QUIC Stream-per-Frame + Unreliable Datagrams",
      dd1Body: "Each video frame gets its own unidirectional QUIC stream with strict gop_id epoch fencing (never silently dropping reference P-frames—only disposable frames or clean IDR cuts). Transport pins RFC 9000 §14's 1200 B minimum UDP payload with PMTUD disabled to prevent 1280B IPv6/VPN blackholes (paths whose double-encapsulated inner budget drops below 1200 B fall back honestly to USB, direct IPv6, or iroh relay). USB-C bridging uses 4 MiB buffers, TCP keepalive, 4s write timeouts, and <5ms EOF fail-fast. High-rate input/stylus/gamepad (0x05) and 120Hz cursor (0x06) ride Unreliable Datagrams, audio rides UniStreamKind::Audio (0x03), and ABR 2.0 pairs min-RTT with BBR3.",
      dd2Title: "Zero-GC Decode, Event-Driven GPU Capture & 4:4:4 Overlay",
      dd2Body: "Android dlopens NDK AMediaCodec directly (16KB page-aligned arm64 JNI) for zero-copy SurfaceView presentation; Windows Host uses kernel-event DXGI Duplication (<0.2ms frame wake, 0% idle CPU) with a same-tick draining 3-slot NVENC ring, and Windows Desktop Viewer decodes zero-copy via Media Foundation DXVA/D3D11. Unlocked desktops stream flicker-free high-bitrate HEVC; Winlogon lock screens, Apple RFB, and Java fallback paths present lossless 4:4:4 BitmapOverlay frames.",
      dd3Title: "Unified Ed25519 Auth, Atomic Revocation & Hardened Unlock",
      dd3Body: "LAN mTLS 1.3 and iroh P2P share the exact same 32-byte Ed25519 identity keypair so roaming across networks never invalidates pairing. Stream 0 enforces AuthorizedClientsStore or single-use CSPRNG Hello.pairing_token (auto-rotated on enrollment, privacy-masked in UI, with atomic server-side 401: revoked active-session eviction). macOS unlock uses pure-Rust vela-rfb hardened Apple DH (128–4096-bit bounds + 12-byte banner race); Windows unlock uses hardened VelaHostService (LocalSystem) spawning --session-agent with native SendSAS + Winlogon scancodes.",
      dd4Title: "Honest Single-Seat Arbitration & Zero-Alloc Telemetry",
      dd4Body: "Anchored strictly to OS HID idle telemetry (1.5s) so active desktop users never lose focus or clipboard content (even on remote TextCommit). All AX / UIA probes run on a dedicated serial queue with an 80ms circuit breaker (never forcing Electron AXManualAccessibility). Both macOS and Windows ship opt-in, zero-alloc SessionTelemetry ring buffers (per-window p50/p95/p99) and WorkspaceProfileStore.",
      privacyTitle: "Four hard privacy & OS boundaries enforced in code",
      privacyLead: "Anchored in cryptographic handshakes, hardware keystores, and kernel telemetry—not marketing promises.",
      priv1Title: "Zero-trust end-to-end encryption, zero plaintext relays",
      priv1Body: "Privacy-masked one-time QR / pairing handshakes pin mutual Ed25519 certificates under mTLS 1.3. Every video frame, audio packet, input event, clipboard sync, and file transfer stays end-to-end encrypted.",
      priv2Title: "Hardware-backed unlock vault, zeroed immediately after use",
      priv2Body: "Optional Mac & Windows unlock credentials live strictly inside AndroidKeyStore AES-256-GCM bound to BiometricPrompt CryptoObject—decrypted only on live biometric auth and wiped from memory immediately.",
      priv3Tag: "Zero Telemetry · No VPN Hijack",
      priv3Title: "No accounts, no analytics, coexists with FlClash & Tailscale",
      priv3Body: "Zero tracking or account sign-in. Vela never embeds a conflicting VPN that steals Android's single VpnService slot—transparently reusing your existing Tailscale/proxy setup alongside iroh P2P.",
      priv4Tag: "Single-Seat · 80ms Circuit Breaker",
      priv4Title: "Respects host single-seat reality with zero background drag",
      priv4Body: "OS HID idle telemetry (1.5s) yields gracefully when you are actively typing at the desktop; all AX / UIA queries run on a dedicated background serial queue with an 80ms timeout, and terminal voice input never auto-sends Enter.",
      licenseTitle: "v0.8+ Tiered Open Source: AGPL-3.0 Core + MIT Glue + Commercial Dual-License",
      licenseLead: "Core engine & apps (Surfire/Vela v0.8+) are licensed under AGPL-3.0-or-later with a Commercial Dual-License option; vela-protocol, SKILL.md, plugin templates, and docs remain MIT for frictionless integration; Vela-Pro is proprietary. Why AGPL-3.0 starting in v0.8?",
      lic1Tag: "v0.1–v0.7.x · Permanent MIT",
      lic1Title: "Historical versions stay MIT forever",
      lic1Body: "All v0.1–v0.7.x releases remain permanently under the MIT License and are never retroactively revoked.",
      lic2Tag: "Personal · Self-Hosted",
      lic2Title: "Zero impact on personal & self-hosted users",
      lic2Body: "Downloading, compiling, modifying, and running Vela for personal or self-hosted use remains 100% free with zero restrictions.",
      lic3Tag: "AGPL-3.0 · Sustainable OSS",
      lic3Title: "Sustainable open-source engineering",
      lic3Body: "Prevents closed-source rebranding/repackaging or proprietary paid relay SaaS clones from monetizing vela-rtc and virtual display work without contributing back—while keeping protocol & plugin glue MIT.",
      lic4Tag: "Commercial Dual-License",
      lic4Title: "Clear Commercial Dual-Licensing (RustDesk / Grafana model)",
      lic4Body: "Enterprises and OEMs needing closed-source integration or commercial redistribution have a straightforward commercial license path; Vela-Pro is distributed separately as a proprietary commercial edition.",
      footerBrand: "Vela v0.8.0 · AGPL-3.0 + MIT Glue · Dual-License · Built with ♥ and Gemini",
      footReleases: "Releases",
      footArch: "Architecture",
      footVerify: "Verification Matrix",
      footContributing: "Contributing",
      footSecurity: "Security",
      footChangelog: "Changelog",
      footLicense: "AGPL-3.0 / MIT License",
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
  var installCmdRow = document.getElementById("install-cmd-row");
  var installWinRow = document.getElementById("install-win-row");
  var installCmd = document.getElementById("install-command");
  var installPrompt = document.getElementById("install-prompt");
  var installNote = document.getElementById("install-note");
  var platformTabs = document.querySelectorAll(".platform-tab");
  var roleTabs = document.querySelectorAll(".role-tab");
  var rolePanel = document.getElementById("role-panel");
  var roleTitle = document.getElementById("role-title");
  var rolePair = document.getElementById("role-pair");
  var roleDesc = document.getElementById("role-desc");
  var roleCond = document.getElementById("role-cond");
  var copyTimer = null;

  var ua = (navigator.platform || "") + " " + (navigator.userAgent || "");
  var activePlatform = /Android/i.test(ua) ? "android" : (/Win/i.test(ua) ? "windows" : "macos");
  var activeRole = "phone";

  /* Interactive 4:2:0 vs Lossless 4:4:4 Overlay Comparison state */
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

  function syncRoleBox() {
    var dict = COPY[resolveLang()] || COPY.zh;
    roleTabs.forEach(function (tab) {
      var selected = tab.dataset.role === activeRole;
      tab.classList.toggle("is-active", selected);
      tab.setAttribute("aria-selected", selected ? "true" : "false");
    });

    var prefix = activeRole === "tablet" ? "roleTablet" : (activeRole === "desktop" ? "roleDesktop" : "rolePhone");
    if (rolePanel) {
      rolePanel.setAttribute("aria-labelledby", "role-tab-" + activeRole);
    }
    if (roleTitle) roleTitle.textContent = dict[prefix + "Title"];
    if (rolePair) rolePair.textContent = dict[prefix + "Pair"];
    if (roleDesc) roleDesc.textContent = dict[prefix + "Desc"];
    if (roleCond) roleCond.textContent = dict[prefix + "Cond"];
  }

  function syncInstallBox() {
    var dict = COPY[resolveLang()] || COPY.zh;
    platformTabs.forEach(function (tab) {
      var selected = tab.dataset.platform === activePlatform;
      tab.classList.toggle("is-active", selected);
      tab.setAttribute("aria-selected", selected ? "true" : "false");
    });

    if (activePlatform === "windows") {
      if (installCmdRow) installCmdRow.hidden = true;
      if (installWinRow) installWinRow.hidden = false;
      if (installNote) installNote.textContent = dict.noteWin;
    } else if (activePlatform === "android") {
      if (installCmdRow) installCmdRow.hidden = false;
      if (installWinRow) installWinRow.hidden = true;
      if (installPrompt) installPrompt.textContent = "$";
      if (installCmd) installCmd.textContent = dict.cmdAndroid;
      if (installNote) installNote.textContent = dict.noteAndroid;
      if (copyLabel && (!copyBtn || !copyBtn.classList.contains("copied"))) {
        copyLabel.textContent = dict.copyBtn;
      }
    } else {
      if (installCmdRow) installCmdRow.hidden = false;
      if (installWinRow) installWinRow.hidden = true;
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
    ctx.fillRect(84, 6, 250, 30);
    ctx.fillStyle = "#2AD1E3";
    ctx.fillRect(84, 6, 250, 2);
    ctx.font = '600 12px "SF Mono", ui-monospace, Menlo, Consolas, monospace';
    ctx.fillStyle = "#F4F6F8";
    ctx.fillText("frame_surface_presenter.rs", 102, 25);

    // Status pill in top-right
    ctx.fillStyle = "rgba(42, 209, 227, 0.16)";
    ctx.fillRect(w - 252, 8, 234, 20);
    ctx.fillStyle = "#2AD1E3";
    ctx.font = '600 11px "SF Mono", ui-monospace, Menlo, Consolas, monospace';
    ctx.fillText("120Hz HEVC  |  4:4:4 Overlay", w - 242, 22);

    // Line numbers gutter
    ctx.fillStyle = "#16191E";
    ctx.fillRect(0, 36, 54, h - 36);
    ctx.fillStyle = "#232830";
    ctx.fillRect(54, 36, 1, h - 36);

    var monoFont = '500 14px "SF Mono", ui-monospace, Menlo, Consolas, "PingFang SC", sans-serif';
    var cjkFont = '500 13.5px "PingFang SC", "Hiragino Sans GB", -apple-system, sans-serif';

    var lines = lang === "en" ? [
      [{ t: "// Dual-path presentation: high-bitrate HEVC (unlocked) + 4:4:4 overlay (lock/RFB/fallback)", c: "#68D391" }],
      [{ t: "pub fn ", c: "#FF6B6B" }, { t: "present_frame", c: "#2AD1E3" }, { t: "(surface: &", c: "#E2E8F0" }, { t: "SurfaceView", c: "#F6AD55" }, { t: ", frame: ", c: "#E2E8F0" }, { t: "VelaFrame", c: "#F6AD55" }, { t: ") -> ", c: "#E2E8F0" }, { t: "Result", c: "#2AD1E3" }, { t: "<()> {", c: "#E2E8F0" }],
      [{ t: "    match ", c: "#FF6B6B" }, { t: "frame.path ", c: "#E2E8F0" }, { t: "{", c: "#E2E8F0" }],
      [{ t: "        // Lock screen, Apple RFB & fallback: crisp lossless 4:4:4 BitmapOverlay", c: "#52C47B" }],
      [{ t: "        FramePath::LockScreen | FramePath::AppleRfb | FramePath::Fallback => {", c: "#2AD1E3" }],
      [{ t: "            let ", c: "#FF6B6B" }, { t: "overlay", c: "#E2E8F0" }, { t: " = ", c: "#E2E8F0" }, { t: "BitmapOverlay::decode_lossless_444", c: "#2AD1E3" }, { t: "(&frame.payload)?;", c: "#E2E8F0" }],
      [{ t: "            surface.", c: "#E2E8F0" }, { t: "composite_overlay", c: "#F2B645" }, { t: "(overlay, ", c: "#E2E8F0" }, { t: "DisplayP3::Native", c: "#FF7A7A" }, { t: ")?;", c: "#E2E8F0" }],
      [{ t: "        }", c: "#E2E8F0" }],
      [{ t: "        // Unlocked desktop: flicker-free high-bitrate hardware HEVC @ 60/90/120Hz", c: "#68D391" }],
      [{ t: "        FramePath::UnlockedDesktop => {", c: "#2AD1E3" }],
      [{ t: "            ndk_decoder.", c: "#E2E8F0" }, { t: "queue_hevc_stream", c: "#F2B645" }, { t: "(frame.gop_id, frame.pts_us, ", c: "#E2E8F0" }, { t: "1200", c: "#FF7A7A" }, { t: ")?; // RFC 9000", c: "#68D391" }],
      [{ t: "        }", c: "#E2E8F0" }],
      [{ t: "    } Ok(()) }", c: "#E2E8F0" }]
    ] : [
      [{ t: "// 双路径呈现：解锁态走高码率硬件 HEVC 零切层闪烁；锁屏/RFB/兼容路径启用 4:4:4 叠层", c: "#68D391" }],
      [{ t: "pub fn ", c: "#FF6B6B" }, { t: "present_frame", c: "#2AD1E3" }, { t: "(surface: &", c: "#E2E8F0" }, { t: "SurfaceView", c: "#F6AD55" }, { t: ", frame: ", c: "#E2E8F0" }, { t: "VelaFrame", c: "#F6AD55" }, { t: ") -> ", c: "#E2E8F0" }, { t: "Result", c: "#2AD1E3" }, { t: "<()> {", c: "#E2E8F0" }],
      [{ t: "    match ", c: "#FF6B6B" }, { t: "frame.path ", c: "#E2E8F0" }, { t: "{", c: "#E2E8F0" }],
      [{ t: "        // Winlogon 锁屏、Apple RFB 与非 NDK 兼容路径：4:4:4 无损 BitmapOverlay", c: "#52C47B" }],
      [{ t: "        FramePath::LockScreen | FramePath::AppleRfb | FramePath::Fallback => {", c: "#2AD1E3" }],
      [{ t: "            let ", c: "#FF6B6B" }, { t: "overlay", c: "#E2E8F0" }, { t: " = ", c: "#E2E8F0" }, { t: "BitmapOverlay::decode_lossless_444", c: "#2AD1E3" }, { t: "(&frame.payload)?;", c: "#E2E8F0" }],
      [{ t: "            surface.", c: "#E2E8F0" }, { t: "composite_overlay", c: "#F2B645" }, { t: "(overlay, ", c: "#E2E8F0" }, { t: "DisplayP3::Native", c: "#FF7A7A" }, { t: ")?;", c: "#E2E8F0" }],
      [{ t: "        }", c: "#E2E8F0" }],
      [{ t: "        // 解锁常规桌面：Android NDK AMediaCodec 高码率 HEVC 零拷贝直出 (120Hz)", c: "#68D391" }],
      [{ t: "        FramePath::UnlockedDesktop => {", c: "#2AD1E3" }],
      [{ t: "            ndk_decoder.", c: "#E2E8F0" }, { t: "queue_hevc_stream", c: "#F2B645" }, { t: "(frame.gop_id, frame.pts_us, ", c: "#E2E8F0" }, { t: "1200", c: "#FF7A7A" }, { t: ")?; // RFC 9000", c: "#68D391" }],
      [{ t: "        }", c: "#E2E8F0" }],
      [{ t: "    } Ok(()) }", c: "#E2E8F0" }]
    ];

    for (var i = 0; i < lines.length; i++) {
      var y = 66 + i * 24;
      ctx.font = '500 12px "SF Mono", ui-monospace, Menlo, Consolas, monospace';
      ctx.fillStyle = "#8F96A0";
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

    // Bottom diagnostic micro-bar
    ctx.fillStyle = "#191C22";
    ctx.fillRect(0, h - 56, w, 56);
    ctx.fillStyle = "#262B34";
    ctx.fillRect(0, h - 56, w, 1);

    var badges = lang === "en" ? [
      { label: "RED TOKEN #FF4D4F", bg: "#2B1418", fg: "#FF7575" },
      { label: "CYAN TYPE #2AD1E3", bg: "#0D2429", fg: "#2AD1E3" },
      { label: "CJK 12px 微软雅黑 / 苹方锐度对比", bg: "#262014", fg: "#F2B645" },
      { label: "RFC 9000 1200B · PMTUD Off · LAN 1.20ms", bg: "#14261C", fg: "#52C47B" }
    ] : [
      { label: "红字色度抽样对比 #FF7575", bg: "#2B1418", fg: "#FF7575" },
      { label: "青色高频笔画 #2AD1E3", bg: "#0D2429", fg: "#2AD1E3" },
      { label: "12px 细小汉字边缘对比", bg: "#262014", fg: "#F2B645" },
      { label: "RFC 9000 1200B · PMTUD Off · LAN 1.20ms", bg: "#14261C", fg: "#52C47B" }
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
    syncRoleBox();
    syncInstallBox();
    syncZoomButtonLabel();
    renderSharpnessComparison();
    try {
      localStorage.setItem("vela-lang", lang);
    } catch (e) {}
  }

  roleTabs.forEach(function (tab) {
    tab.addEventListener("click", function () {
      var next = tab.dataset.role;
      activeRole = (next === "tablet" || next === "desktop") ? next : "phone";
      syncRoleBox();
    });
  });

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
          copyLabel.textContent = current.copyBtn;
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
