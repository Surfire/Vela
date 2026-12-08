(function () {
  var COPY = {
    zh: {
      pageTitle: "Vela — 把手机和平板变成 Mac 与 Windows 的 120Hz 原生无线副屏",
      pageDescription: "Vela 是面向 Mac（Apple Silicon）与 Windows 11/10 打造的 MIT 开源非侵入式 Android 无线副屏与远程桌面：不黑屏、不锁屏、120Hz 硬解、静止 4:4:4 锐化、国产中文输入法直注、刷指纹远程解锁与多路低延迟直连。",
      skip: "跳到主要内容",
      navFilm: "概念短片",
      navPlatforms: "三端原生",
      navPillars: "核心能力",
      navSpecs: "工程指标",
      navPrivacy: "隐私底线",
      heroBadge: "v0.3.0 · macOS 15+ · Windows 11/10 · Android 11+ · MIT 开源",
      heroStack: "Rust QUIC/iroh 共享传输核 + macOS Swift 6 · Windows Win32/DXGI/NVENC · Android NDK 零拷贝",
      heroTitle: "把手机和平板，变成 Mac 与 Windows 的 120Hz 原生无线副屏。",
      heroSubtitle: "不黑屏、不锁屏、横竖屏原位自适应。一套共享 Rust QUIC 传输核原生打通 Apple Silicon Mac、Windows 11/10 与 Android 手机/平板：真 120Hz 硬件推流、静止 250ms 4:4:4 无损锐化、国产中文输入法零吞字、刷指纹远程解锁与多路无感直连。",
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
      noteAndroid: "安装 Vela-android-arm64.apk（Android 11+）即可同 Wi-Fi 一键发现或扫码配对多台 Mac / Windows；外网自动复用 Tailscale / FlClash TUN 或 iroh P2P；插上 USB 线后执行上方可选命令即可启用极速有线隧道。",
      filmBadge: "15s · 概念短片预览",
      filmTitle: "Vela — Fluid Remote Workspace",
      filmDesc: "15 秒折纸定格概念短片：一帆贯通桌面与移动屏幕。完整版实机宣传片与全功能深度演示视频即将上线。",
      platformsTitle: "三端全原生协同：一台手机，随时接管你的 Mac 与 Windows",
      platformsLead: "共享同一套 Rust QUIC Stream-per-Frame + mTLS 1.3 + iroh P2P 传输核，各端坚持零臃肿原生系统 API，告别 Electron 与软件解码发热。",
      platMacTag: "Apple Silicon · macOS 15+",
      platMacTitle: "macOS 原生宿主（Swift 6）",
      platMacBody: "会话级懒回收 2x HiDPI 虚拟副屏（支持右侧/左侧无缝跨屏或 1px 角点防误入）、ScreenCaptureKit 120fps + VideoToolbox HEVC 硬编、三级 Unicode 中文直注、纯 Rust Apple RFB 3.889 4096-bit DH 远程解锁与自动唤醒保活。",
      platWinTag: "Windows 11 / 10 · x64",
      platWinTitle: "Windows 原生宿主（纯 Rust Win32）",
      platWinBody: "WGC → 零拷贝 DXGI Duplication → GDI 三级自适应采集 + NVENC / Media Foundation 8/10-bit HEVC、MTT VDD / SudoVDA 动态分辨率与旋转秒切、WASAPI 音频回传，以及 VelaHostService（LocalSystem）原生 SendSAS 锁屏解锁与 UAC 窗口操控。",
      platAndroidTag: "Android 11+ · 手机 / 平板 / 折叠屏",
      platAndroidTitle: "Android 沉浸式客户端（Kotlin + Compose）",
      platAndroidBody: "基于 dlopen 的零 GC NDK 120Hz 硬件解码直出 SurfaceView + 250ms 静止无损叠图、多主机一键切换（同时管理多台 Mac & Windows）、120Hz 独立本地光标、手写笔压感倾角、防误触双击返回与硬件级指纹解锁保险库。",
      pillarsTitle: "六大核心体验，直击移动远程办公每一处痛点",
      pillarsLead: "从物理屏不黑屏、横竖屏原位自适应，到中文输入法与锁屏解锁，全部基于真实设备实测打磨。",
      pillar1Title: "不黑屏虚拟副屏 & 旋转秒切",
      pillar1Body: "Mac（CGVirtualDisplay）与 Windows（MTT VDD / SudoVDA）均按客户端尺寸动态配置独立虚拟屏，实体主屏始终亮屏可用；手机横竖屏切换原位刷新分辨率，新开窗口智能跟随当前操作屏幕。",
      pillar2Title: "120Hz 零拷贝硬解 & 4:4:4 静止锐化",
      pillar2Body: "运动态走硬件 HEVC（8/10-bit）经 Android NDK AMediaCodec 零拷贝直出 SurfaceView；画面静止超过 250ms 自动零帧节能并补发 1 帧 4:4:4 无损高清静止帧，代码和细小汉字字字锐利。",
      pillar3Title: "国产中文输入法 & 专业外设满血支持",
      pillar3Body: "Android 哨兵缓冲原生 InputConnection 彻底兼容搜狗/微信/Jovi/Gboard，双端原生 UTF-16 Unicode 直注不污染剪贴板；终端语音安全预览胶囊防止误发回车，完整支持 120Hz 独立光标与手写笔压感倾角。",
      pillar4Title: "刷指纹远程解锁 Mac & Windows",
      pillar4Body: "Mac 走纯 Rust Apple RFB 3.889 4096-bit DH 安全通道并自动唤醒防回锁；Windows 走 VelaHostService（LocalSystem）原生 SendSAS 与 Winlogon 硬件扫描码直输；凭据锁在 AndroidKeyStore 强生物识别保险库。",
      pillar5Title: "多路并发直连：LAN / USB / Tailscale / iroh",
      pillar5Body: "同 Wi-Fi 通过 mDNS 自动发现秒连；支持 USB-C adb reverse 极速有线直连；外网透明复用已安装的 Tailscale / FlClash TUN（绝不抢占 Android VpnService），并内置 iroh P2P 公网打洞自动竞速。",
      pillar6Title: "多主机切换 & 完整生产力闭环",
      pillar6Body: "首页多主机列表秒切不同 Mac 与 Windows；内置实时多屏「窗口全览」一键拉入/断开自动归位、低延迟系统音频回传、防回环双向剪贴板、SHA-256 校验文件互传与防误触双击返回保护。",
      specsTitle: "真机验证的工程指标，不玩文字游戏",
      specsLead: "所有延迟与协议边界均来自真实 macOS / Windows 11 宿主与 Android 手机端到端实测及自动化回归套件。",
      stat1Label: "端到端真 120fps 采集、HEVC 硬编与 Android NDK 零 GC 解码（支持 60/90/120Hz 档位）",
      stat2Label: "局域网 QUIC 实测 RTT（Windows 11 RTX 4070 Ti SUPER ↔ Android，10-bit HEVC 推流）",
      stat3Label: "强制锁死安全 QUIC UDP Payload，稳定穿透 5G IPv6、Tailscale 与 FlClash 双层 TUN",
      stat4Label: "画面静止自动补发 4:4:4 无损静态帧，零帧节能同时消除 4:2:0 文字彩边",
      archTitle: "为什么坚持 QUIC Stream-per-Frame 而不是传统 UDP / Datagram？",
      archPill: "GOP 纪元围栏 · BBR 拥塞控制",
      archBody: "在 5G 公网或双层代理 TUN 下，1% 丢包就足以让裸 UDP / QUIC Unreliable Datagram 的大关键帧雪崩花屏。Vela 基于共享 Rust quinn 内核为每一视频帧分配独立单向流，配合 BBR 拥塞控制、音频/光标/输入高优先级抢占与 gop_id 纪元围栏（绝不静默丢弃参考 P 帧，仅丢弃非参考帧或整代无缝切新 IDR），兼顾超低延迟与弱网零花屏。",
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
      footerBrand: "Vela v0.3.0 · MIT 开源 · 用 ♥ 与 Gemini 打造",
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
      navFilm: "Teaser Film",
      navPlatforms: "3 Platforms",
      navPillars: "Capabilities",
      navSpecs: "Specs",
      navPrivacy: "Privacy",
      heroBadge: "v0.3.0 · macOS 15+ · Windows 11/10 · Android 11+ · MIT Open Source",
      heroStack: "Shared Rust QUIC/iroh Core + Swift 6 macOS · Win32/DXGI/NVENC Windows · Zero-GC Android NDK",
      heroTitle: "Turn your Android phone or tablet into a 120Hz native wireless display for Mac & Windows.",
      heroSubtitle: "No black screen, no lock-out, instant portrait-to-landscape adaptation. One shared Rust QUIC core connects Apple Silicon Macs, Windows 11/10 PCs, and Android phones/tablets with true 120Hz hardware streaming, 250ms 4:4:4 lossless still-frame sharpness, zero-garble CJK input, and biometric remote unlock.",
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
      noteAndroid: "Install Vela-android-arm64.apk (Android 11+) to discover LAN hosts via mDNS or scan QR codes across multiple Macs and PCs. Reuses existing Tailscale / FlClash TUN or iroh P2P off-LAN; optionally run the command above over USB-C for wired low-latency bridging.",
      filmBadge: "15s · Teaser Preview",
      filmTitle: "Vela — Fluid Remote Workspace",
      filmDesc: "A 15-second papercraft stop-motion teaser capturing seamless cross-screen flow. Full live-capture showcase and feature deep-dive films are coming soon.",
      platformsTitle: "Three native platforms, one fluid wireless workspace",
      platformsLead: "Every platform shares the exact same Rust QUIC Stream-per-Frame, mTLS 1.3, and iroh P2P engine—wrapped strictly in native OS APIs with zero Electron bloat.",
      platMacTag: "Apple Silicon · macOS 15+",
      platMacTitle: "Native macOS Host (Swift 6)",
      platMacBody: "Session-scoped 2x HiDPI CGVirtualDisplay (side-by-side or 1px corner isolation), 120fps ScreenCaptureKit + VideoToolbox HEVC, 3-tier Unicode CJK injection, and pure-Rust Apple RFB 3.889 4096-bit DH lock-screen unlock with awake assertion.",
      platWinTag: "Windows 11 / 10 · x64",
      platWinTitle: "Native Windows Host (Pure Rust Win32)",
      platWinBody: "3-tier WGC → zero-copy DXGI Duplication → GDI capture with NVENC / Media Foundation 8/10-bit HEVC, MTT VDD / SudoVDA dynamic virtual displays & instant rotation, WASAPI audio, and VelaHostService (LocalSystem) SendSAS unlock & UAC control.",
      platAndroidTag: "Android 11+ · Phone / Tablet / Foldable",
      platAndroidTitle: "Immersive Android Client (Kotlin + Compose)",
      platAndroidBody: "Zero-GC dlopen NDK AMediaCodec 120Hz hardware decode onto SurfaceView + 250ms lossless StillFrame overlay, multi-host switching (Mac & Windows), 120Hz local cursor, stylus pressure/tilt, double-Back disconnect guard, and biometric unlock vault.",
      pillarsTitle: "Six flagship capabilities built for real mobile productivity",
      pillarsLead: "Engineered and live-verified across real Apple Silicon Macs, Windows 11 GPUs, and Android phones & tablets.",
      pillar1Title: "Non-Intrusive Virtual Display & Instant Rotation",
      pillar1Body: "Dynamic virtual monitors on both Mac (CGVirtualDisplay) and Windows (MTT VDD / SudoVDA) keep your physical desktop bright and usable. Portrait/landscape switches resize in place without black-screen storms, and newly opened windows follow your active screen.",
      pillar2Title: "120Hz Zero-Copy Decode & 4:4:4 Still Sharpness",
      pillar2Body: "Motion streams via hardware HEVC (8/10-bit) directly into Android NDK AMediaCodec SurfaceView. After 250ms idle, Vela drops to 0fps power saving and overlays a crisp 4:4:4 lossless frame so code and fine typography stay razor-sharp.",
      pillar3Title: "Zero-Garble CJK IME & Pro Peripherals",
      pillar3Body: "Sentinel-buffered native InputConnection works seamlessly with Gboard, Sogou, WeChat, and Jovi IMEs, injecting UTF-16 Unicode directly without polluting your clipboard. Includes terminal-safe voice preview capsules, 120Hz cursor, and full Stylus tilt/pressure.",
      pillar4Title: "Biometric Remote Unlock (Mac & Windows)",
      pillar4Body: "Unlocks sleeping Macs over pure-Rust Apple RFB 3.889 4096-bit DH and locked Windows PCs via VelaHostService SendSAS + hardware scancodes—backed by optional AndroidKeyStore AES-256-GCM biometric credentials.",
      pillar5Title: "Multi-Path Racing: LAN / USB / Tailscale / iroh",
      pillar5Body: "Zero-config LAN discovery via mDNS, wired USB-C adb reverse bridging, transparent reuse of existing Tailscale / FlClash TUN (zero VpnService conflict), and built-in iroh P2P NAT traversal raced automatically via Happy Eyeballs.",
      pillar6Title: "Multi-Host Switching & Full Productivity Loop",
      pillar6Body: "Switch effortlessly between paired Macs and Windows PCs. Pull/return windows from live multi-monitor Mission Control thumbnails, stream system audio, sync anti-loop clipboards, transfer SHA-256-verified files, and stay protected from accidental Back disconnects.",
      specsTitle: "Hardware-verified engineering numbers",
      specsLead: "Latency and transport invariants verified end-to-end on real macOS, Windows 11, and Android hardware alongside automated test suites.",
      stat1Label: "End-to-end 120fps capture, hardware HEVC encode, and zero-GC Android NDK decode (60/90/120Hz)",
      stat2Label: "Measured LAN QUIC RTT (Windows 11 RTX 4070 Ti SUPER ↔ Android phone, 10-bit HEVC)",
      stat3Label: "Locked safe QUIC UDP payload clearing 5G IPv6, Tailscale, and FlClash double-TUN MTUs",
      stat4Label: "Idle threshold for lossless 4:4:4 still-frame overlay—0fps idle power with crisp text",
      archTitle: "Why QUIC Stream-per-Frame instead of raw UDP or Datagrams?",
      archPill: "GOP Epoch Fence · BBR Congestion Control",
      archBody: "On 5G cellular or double-encapsulated VPN TUNs, even 1% packet loss shatters multi-packet keyframes over unreliable UDP datagrams. Vela's shared Rust quinn engine assigns each video frame its own unidirectional stream with BBR congestion control, highest priority for audio/cursor/input, and strict gop_id epoch fencing—never silently dropping reference P-frames.",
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
      footerBrand: "Vela v0.3.0 · MIT License · Built with ♥ and Gemini",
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
