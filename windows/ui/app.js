(() => {
  "use strict";

  let currentState = null;
  let toastTimer = null;
  let hydrated = false;
  let qrRevealed = false;
  let qrAutoShieldTimer = null;
  let tvCodeRevealed = false;
  let tvCodeAutoMaskTimer = null;
  let lastSeenPairingToken = "";
  let lastAuthorizedPeerCount = 0;
  let revokeArmTimer = null;
  let revokeArmed = false;
  let lastConnectedState = null;
  let editingSavedHostId = null;
  let lastVddGeneration = 0;
  let vddCheckInFlight = false;
  let vddGuidePendingRecheck = false;
  let updateCheckInFlight = false;
  let lastUpdateOutcome = null;
  let settingsStatusTimer = null;
  let settingsRevision = 0;
  let pendingSave = null;
  let lastAutoOpenedVddDegraded = false;
  let lastAutoOpenedSysDegraded = false;
  const editedSettings = new Map();

  const DEGRADED_SERVICE_STATES = new Set([
    "starting",
    "stopped",
    "access-denied",
    "stale",
    "session-mismatch",
    "upgrade-required",
  ]);

  const MTT_VDD_RELEASES_URL =
    "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases";
  const SUDOVDA_RELEASES_URL = "https://github.com/SudoMaker/SudoVDA/releases";
  const ADB_PLATFORM_TOOLS_URL =
    "https://developer.android.com/tools/releases/platform-tools";
  const ALLOWED_VDD_GUIDE_URLS = new Set([MTT_VDD_RELEASES_URL, SUDOVDA_RELEASES_URL]);

  function resolveSafeVddGuideUrl(candidate) {
    if (typeof candidate === "string") {
      const trimmed = candidate.trim();
      if (ALLOWED_VDD_GUIDE_URLS.has(trimmed)) {
        return trimmed;
      }
    }
    return MTT_VDD_RELEASES_URL;
  }

  function formatVddDriverKind(kind, zh) {
    if (kind === "sudo_vda") return "SudoVDA";
    if (kind === "mtt_vdd") return "MTT VDD";
    if (kind === "parsec_vdd") return "Parsec VDD";
    if (kind === "generic_idd") {
      return zh ? "虚拟显示器驱动" : "Virtual Display Driver";
    }
    return zh ? "虚拟副屏驱动：未安装 · 可选" : "Virtual Driver: Not Installed · Optional";
  }

  function setRefreshDisplayUi(checking, zh) {
    const btnRefresh = document.getElementById("btn-refresh-display");
    if (btnRefresh) {
      btnRefresh.disabled = !!checking;
      btnRefresh.textContent = checking
        ? (zh ? "检测中…" : "Checking…")
        : (zh ? "重新检测显示器" : "Re-scan Displays");
    }
  }

  function requestVddRefresh() {
    if (vddCheckInFlight) return false;
    vddCheckInFlight = true;
    setRefreshDisplayUi(true, isZh());
    postToHost({ type: "refresh_displays" });
    return true;
  }

  function renderVddHealth(s, zh) {
    const card = document.getElementById("vdd-health-card");
    const healthBadge = document.getElementById("vdd-health-state");
    const vddBadge = document.getElementById("vdd-badge");
    const dispName = document.getElementById("display-name");
    const dispRes = document.getElementById("display-res");
    const dispDriver = document.getElementById("display-driver");
    const vddHint = document.getElementById("vdd-hint");
    const remBox = document.getElementById("vdd-remediation");
    const remText = document.getElementById("vdd-remediation-text");
    const btnGuide = document.getElementById("btn-vdd-guide");
    const disc = document.getElementById("vdd-evidence-disclosure");
    const reasonEl = document.getElementById("vdd-reason-code");
    const evList = document.getElementById("vdd-evidence-list");

    const h = (s && typeof s.vdd_health === "object" && s.vdd_health) ? s.vdd_health : null;
    if (h) {
      const gen = Number(h.checked_generation || 0);
      if (gen > 0 && gen < lastVddGeneration) {
        return; // Drop stale out-of-order response.
      }
      if (gen > lastVddGeneration) {
        lastVddGeneration = gen;
      }

      const st = String(h.state || "unknown");
      const reason = String(h.reason_code || "probe_pending");
      const kind = String(h.driver_kind || "none");
      const hasKind = kind !== "none";
      const driverLabel = hasKind
        ? formatVddDriverKind(kind, zh)
        : humanizeDriverLabel(s.vdd_driver || "None (Mirror Mode)", zh);

      vddCheckInFlight = st === "checking";
      setRefreshDisplayUi(vddCheckInFlight, zh);
      if (card) card.setAttribute("data-vdd-state", st);

      if (dispDriver) {
        if (st === "active" || st === "installed") {
          dispDriver.hidden = false;
          dispDriver.textContent = driverLabel;
          dispDriver.className = "badge green";
        } else if (st === "need-reboot" || st === "admin-required") {
          dispDriver.hidden = false;
          dispDriver.textContent = hasKind
            ? driverLabel
            : (zh ? "虚拟副屏驱动：待处理" : "Virtual Driver: Action Needed");
          dispDriver.className = "badge amber";
        } else if (st === "checking") {
          dispDriver.hidden = false;
          dispDriver.textContent = zh ? "虚拟副屏驱动：检测中…" : "Virtual Driver: Checking…";
          dispDriver.className = "badge subtle";
        } else if (st === "unknown") {
          dispDriver.hidden = false;
          dispDriver.textContent = hasKind
            ? `${driverLabel} · ${zh ? "待确认" : "Unverified"}`
            : (zh ? "虚拟副屏驱动：状态未知" : "Virtual Driver: Unknown");
          dispDriver.className = "badge amber";
        } else {
          dispDriver.textContent = zh
            ? "虚拟副屏驱动：未安装 · 可选"
            : "Virtual Driver: Not Installed · Optional";
          dispDriver.className = "badge subtle";
          dispDriver.hidden = st === "missing";
        }
      }

      if (s.display) {
        if (dispName) dispName.textContent = s.display.active_monitor_name;
        if (dispRes) dispRes.textContent = `${s.display.width} × ${s.display.height} · ${s.display.scale}×`;
        if (vddBadge) {
          if (s.display.has_virtual_display) {
            vddBadge.className = "badge green";
            vddBadge.textContent = zh ? "虚拟副屏在线" : "Virtual Display Online";
          } else {
            vddBadge.className = "badge";
            vddBadge.textContent = zh ? "主显示器" : "Primary Display";
          }
        }
      }

      let stateLabel = zh ? "状态未知" : "Unknown";
      let stateClass = "badge subtle";
      let hintText = "";
      let remediation = "";
      let warn = false;

      if (st === "checking") {
        stateLabel = zh ? "检测中…" : "Checking…";
        stateClass = "badge";
        hintText = zh
          ? "正在后台只读检测虚拟副屏驱动与显示器拓扑，请稍候…"
          : "Running read-only background check for virtual display drivers and topology…";
      } else if (st === "active") {
        stateLabel = zh ? "已在线 · 几何就绪" : "Active · Geometry Ready";
        stateClass = "badge green";
        hintText = zh
          ? `虚拟副屏已在线且通过几何就绪检查（${driverLabel}）。此状态仅代表监视器拓扑就绪，不代表已捕获首帧或当前会话已使用虚拟屏。`
          : `Virtual display is online and passed geometry readiness (${driverLabel}). This indicates monitor topology readiness only — not that a first frame was captured or bound to the active session.`;
      } else if (st === "installed") {
        stateLabel = zh ? "已安装 · 未启用" : "Installed · Detached";
        stateClass = "badge green";
        if (reason === "driver_hidden_by_rdp") {
          hintText = zh
            ? `已检测到 ${driverLabel}，但当前为 Windows 远程桌面 (RDP) 会话，控制台虚拟副屏被暂时隐藏。`
            : `${driverLabel} is installed, but Windows RDP temporarily hides console virtual displays.`;
          remediation = zh
            ? "建议：退出 RDP 并在本机桌面重新检测，虚拟副屏将自动恢复。"
            : "Recommended: Disconnect RDP and re-scan on the local console session.";
          warn = true;
        } else if (reason === "virtual_monitor_not_ready") {
          hintText = zh
            ? `已检测到 ${driverLabel} 的虚拟监视器节点，但尚未通过几何或抓屏就绪检查。`
            : `${driverLabel} monitor node was detected, but geometry/capture readiness checks have not passed yet.`;
          remediation = zh
            ? "建议：等待数秒后点击「重新检测显示器」。"
            : "Recommended: Wait a few seconds and click Re-scan Displays.";
          warn = true;
        } else {
          hintText = zh
            ? `已检测到 ${driverLabel}，当前未挂载虚拟副屏；连接设备后将按偏好自动启用。`
            : `${driverLabel} is installed and currently detached; it will attach automatically when a client connects if preferred.`;
          remediation = zh
            ? "当前可直接镜像主显示器；如需立即测试独立画布，可连接客户端后查看。"
            : "Primary display mirroring works now; connect a client to attach the isolated canvas.";
        }
      } else if (st === "missing") {
        stateLabel = zh ? "未安装 · 可选" : "Missing · Optional";
        stateClass = "badge subtle";
        hintText = zh
          ? "未检测到虚拟副屏驱动。你仍可直接镜像并完整控制主显示器（无需安装驱动）。"
          : "No virtual display driver detected. You can still mirror and control your primary display without installing any driver.";
        remediation = zh
          ? "如需手机/平板独立分辨率与横竖屏画布，推荐安装 VirtualDrivers 维护的 MTT Virtual Display Driver（官方 Releases），安装后返回本窗口将自动重新检测。"
          : "For an isolated phone/tablet canvas, we recommend MTT Virtual Display Driver (official VirtualDrivers Releases). Returning here will re-scan automatically.";
      } else if (st === "need-reboot") {
        stateLabel = zh ? "需要重启" : "Restart Required";
        stateClass = "badge amber";
        hintText = zh
          ? "系统报告虚拟副屏驱动有待完成的安装或更新操作，需要重启 Windows 后生效。"
          : "Windows reports pending driver installation or update changes requiring a restart.";
        remediation = zh
          ? "建议：保存工作并重启 Windows，登录后点击「重新检测显示器」。"
          : "Recommended: Save your work, restart Windows, then click Re-scan Displays.";
        warn = true;
      } else if (st === "admin-required") {
        stateLabel = zh ? "需要管理员权限" : "Admin Required";
        stateClass = "badge amber";
        hintText = zh
          ? "只读检测被系统权限拒绝（ACCESS_DENIED），无法确认虚拟副屏驱动状态。Vela 不会自动提权。"
          : "Read-only driver inspection was denied by Windows permissions (ACCESS_DENIED). Vela will not auto-elevate.";
        remediation = zh
          ? "建议：如需排查驱动状态，请以管理员身份运行诊断或检查设备管理器。"
          : "Recommended: Inspect Device Manager or re-check with administrator privileges.";
        warn = true;
      } else {
        stateLabel = zh ? "状态未知" : "Unknown";
        stateClass = "badge amber";
        warn = true;
        if (reason === "probe_timeout") {
          hintText = zh
            ? "后台只读检测超时，当前未将状态误判为未安装或已就绪。"
            : "Read-only probe timed out; status is kept unknown rather than reported as missing or active.";
          remediation = zh
            ? "建议：点击「重新检测显示器」重试。"
            : "Recommended: Click Re-scan Displays to try again.";
        } else if (reason === "driver_registry_residue") {
          hintText = zh
            ? `仅检测到 ${driverLabel} 的注册表残留项，未找到对应的在线监视器或健康显示设备。`
            : `Only leftover ${driverLabel} registry entries were found without a healthy display device.`;
          remediation = zh
            ? "建议：如不需要请忽略；如需使用虚拟副屏，请安装官方 MTT Virtual Display Driver 后重新检测。"
            : "Recommended: Ignore if unused, or install the official MTT Virtual Display Driver and re-scan.";
        } else if (reason === "rdp_hides_topology") {
          hintText = zh
            ? "当前处于 Windows RDP 会话，部分显示拓扑被隐藏，无法确认虚拟副屏驱动是否已安装。"
            : "Windows RDP is hiding part of the display topology, so virtual driver status cannot be confirmed.";
          remediation = zh
            ? "建议：退出 RDP 后在本机桌面重新检测。"
            : "Recommended: Disconnect RDP and re-scan on the local desktop.";
        } else if (reason === "devnode_problem") {
          hintText = zh
            ? `检测到 ${driverLabel} 设备节点，但 Windows 报告设备异常（如已禁用或启动失败）。`
            : `${driverLabel} device node was found, but Windows reports a device problem (disabled or failed to start).`;
          remediation = zh
            ? "建议：打开设备管理器检查该显示适配器状态，或重启后再检测。"
            : "Recommended: Check the display adapter in Device Manager or restart and re-scan.";
        } else if (reason === "probe_unsupported_platform") {
          hintText = zh
            ? "当前平台不支持 Windows 虚拟副屏驱动探测。"
            : "Windows virtual display probing is not supported on this platform.";
        } else {
          hintText = zh
            ? "尚未完成虚拟副屏驱动只读检测，请勿将其视为未安装。"
            : "Read-only virtual display detection has not completed conclusively yet.";
          remediation = zh
            ? "建议：点击「重新检测显示器」重试。"
            : "Recommended: Click Re-scan Displays to retry.";
        }
      }

      if (healthBadge) {
        healthBadge.textContent = stateLabel;
        healthBadge.className = stateClass;
      }
      if (vddHint) vddHint.textContent = hintText;
      if (remBox && remText) {
        remBox.hidden = !remediation;
        remBox.classList.toggle("is-warn", warn);
        remText.textContent = remediation;
      }
      if (btnGuide) {
        const isExistingSudoVda = kind === "sudo_vda" && (st === "installed" || st === "active");
        btnGuide.textContent = isExistingSudoVda
          ? (zh ? "SudoVDA 发布页（已安装）" : "SudoVDA Releases (Installed)")
          : (zh ? "下载 MTT 虚拟副屏驱动（可选）" : "Get MTT Virtual Display Driver (Optional)");
      }
      if (disc && reasonEl && evList) {
        const lines = Array.isArray(h.evidence) ? h.evidence : [];
        const hasDiag = gen > 0 || lines.length > 0;
        disc.hidden = !hasDiag;
        reasonEl.textContent = reason;
        evList.replaceChildren();
        const meta = document.createElement("div");
        meta.textContent = `gen=${gen} · rdp=${h.is_rdp ? "true" : "false"} · capture_ready=${h.capture_ready ? "true" : "false"} · monitor=${h.active_monitor || "none"}`;
        evList.appendChild(meta);
        lines.forEach((line) => {
          const item = document.createElement("div");
          item.textContent = String(line);
          evList.appendChild(item);
        });
      }
      return;
    }

    // Legacy snapshot fallback (when `vdd_health` is absent): keep `#vdd-health-state` in sync with top readiness card.
    vddCheckInFlight = false;
    setRefreshDisplayUi(false, zh);
    const rawDriverLabel = s.vdd_driver || "None (Mirror Mode)";
    const hasDriver = rawDriverLabel !== "None (Mirror Mode)";
    const driverLabel = humanizeDriverLabel(rawDriverLabel, zh);
    const isVirtualOnline = (s && s.serving_display_mode === "virtual")
      || !!(s && s.display && s.display.has_virtual_display);
    if (card) {
      card.setAttribute("data-vdd-state", isVirtualOnline ? "active" : (hasDriver ? "installed" : "missing"));
    }
    if (healthBadge) {
      if (isVirtualOnline) {
        healthBadge.className = "badge green";
        healthBadge.textContent = zh ? "已在线" : "Active";
      } else if (hasDriver) {
        healthBadge.className = "badge green";
        healthBadge.textContent = zh ? "已安装 · 未启用" : "Installed · Detached";
      } else {
        healthBadge.className = "badge subtle";
        healthBadge.textContent = zh ? "未安装 · 可选" : "Not Installed · Optional";
      }
    }
    if (dispDriver) {
      dispDriver.hidden = !hasDriver;
      dispDriver.textContent = driverLabel;
      dispDriver.className = hasDriver ? "badge green" : "badge subtle";
    }
    if (remBox) remBox.hidden = true;
    if (disc) disc.hidden = true;
    if (s.display) {
      if (dispName) dispName.textContent = s.display.active_monitor_name;
      if (dispRes) dispRes.textContent = `${s.display.width} × ${s.display.height} · ${s.display.scale}×`;
      if (s.display.has_virtual_display) {
        if (vddBadge) {
          vddBadge.className = "badge green";
          vddBadge.textContent = zh ? "虚拟副屏在线" : "Virtual Display Online";
        }
        if (vddHint) {
          vddHint.textContent = zh
            ? `虚拟副屏已在线（${driverLabel}），拓扑已就绪。`
            : `Virtual display is online (${driverLabel}) and topology is ready.`;
        }
      } else {
        const isRdpAdapter = /remote display|rdp/i.test(s.display.active_monitor_name || "");
        if (vddBadge) {
          vddBadge.className = "badge";
          vddBadge.textContent = zh ? "主显示器" : "Primary Display";
        }
        if (vddHint) {
          vddHint.textContent = hasDriver
            ? (isRdpAdapter
              ? (zh
                ? `当前正在服务主显示器。已检测到 ${driverLabel}，但 Windows 远程桌面 (RDP) 会话会暂时隐藏虚拟副屏；退出 RDP 后将自动恢复虚拟副屏。`
                : `Serving your primary display. ${driverLabel} is installed, but Windows RDP temporarily hides console virtual displays; disconnect RDP to use the virtual display.`)
              : (zh
                ? `当前正在服务主显示器。已检测到 ${driverLabel}，连接设备后将按偏好自动启用独立虚拟副屏。`
                : `Serving your primary display. ${driverLabel} is installed and ready to activate an isolated virtual display when a client connects.`))
            : (zh
              ? "当前可用：已就绪，可直接镜像并完整控制你的主显示器（无需安装驱动）。虚拟副屏驱动为可选项，仅在需要手机/平板独立分辨率与横竖屏画布时安装。"
              : "Available now: ready to mirror and fully control your primary display — no extra driver required. A virtual display driver is optional if you want an isolated phone/tablet canvas.");
        }
      }
    }
  }

  function armQrAutoShield() {
    clearTimeout(qrAutoShieldTimer);
    qrAutoShieldTimer = setTimeout(() => {
      qrRevealed = false;
      if (currentState) renderState(currentState);
    }, 180000); // Re-shield QR after 3 minutes automatically
  }

  function formatHostOsBadge(os) {
    const low = String(os || "").trim().toLowerCase();
    if (low === "windows" || low === "win" || low === "win32") return "Windows";
    if (low === "macos" || low === "mac" || low === "darwin" || low === "osx") return "macOS";
    return "";
  }

  function formatHostEndpoint(lanIp, tsIp, ip, address, port) {
    const p = port || 47890;
    const directIp = String(lanIp || tsIp || ip || "").trim();
    if (directIp) {
      return directIp.includes(":") && !directIp.startsWith("[") ? directIp : `${directIp}:${p}`;
    }
    const rawAddr = String(address || "").trim();
    if (rawAddr) {
      return rawAddr.includes(":") ? rawAddr : `${rawAddr}:${p}`;
    }
    return "";
  }

  function formatSavedSubtitle(h, zh) {
    const parts = [];
    const ep = formatHostEndpoint(h.lan_ip, h.tailscale_ip, h.ip, h.address, h.port);
    if (ep) parts.push(ep);
    if (h.p2p_endpoint_id) parts.push("P2P");
    if (h.fingerprint) parts.push(String(h.fingerprint).slice(0, 8));
    if (parts.length > 0) return parts.join(" · ");
    return zh ? "已保存配对信息" : "Saved pairing info";
  }

  function formatDiscoveredSubtitle(d, zh) {
    const ep = formatHostEndpoint(d.lan_ip, d.tailscale_ip, d.ip || d.host, d.address, d.port);
    if (ep) return ep;
    return zh ? "局域网自动发现 · 地址解析中" : "LAN discovered · Resolving address";
  }

  function markHydrated() {
    if (hydrated) return;
    hydrated = true;
    document.body.classList.remove("vela-hydrating");
  }

  // Fallback timer so standalone HTML preview outside WebView2 never stays hidden.
  setTimeout(markHydrated, 350);

  function postToHost(payload) {
    if (window.chrome && window.chrome.webview) {
      window.chrome.webview.postMessage(payload);
    }
  }

  function switchTab(target) {
    document.querySelectorAll(".nav-item").forEach((b) => {
      const active = b.getAttribute("data-tab") === target;
      b.classList.toggle("active", active);
      b.setAttribute("aria-selected", active ? "true" : "false");
      b.setAttribute("tabindex", active ? "0" : "-1");
    });
    document.querySelectorAll(".panel").forEach((p) => {
      p.hidden = p.id !== `panel-${target}`;
    });
    const canvases = document.querySelectorAll(".vela-canvas");
    if (canvases && canvases[0]) {
      canvases[0].scrollTop = 0;
    }
  }

  function humanizeDriverLabel(raw, zh) {
    if (!raw || raw === "None (Mirror Mode)") {
      return zh ? "虚拟副屏驱动：未安装 · 可选" : "Virtual Driver: Not Installed · Optional";
    }
    const cleaned = String(raw)
      .replace(/\s*\((?:Installed|Active|Detached|Ready|未启用|已安装)\)\s*$/i, "")
      .trim();
    if (!cleaned || cleaned === "None (Mirror Mode)") {
      return zh ? "虚拟副屏驱动：未安装 · 可选" : "Virtual Driver: Not Installed · Optional";
    }
    if (cleaned === "Indirect Display (IddCx)") {
      return zh ? "虚拟显示器驱动" : "Virtual Display Driver";
    }
    if (/^MTT Virtual Display Driver$/i.test(cleaned)) {
      return "MTT VDD";
    }
    if (/^Parsec Virtual Display/i.test(cleaned)) {
      return "Parsec VDD";
    }
    return cleaned;
  }

  function disarmRevoke(zh) {
    revokeArmed = false;
    clearTimeout(revokeArmTimer);
    const btnRevokeAll = document.getElementById("btn-revoke-all");
    if (btnRevokeAll) {
      btnRevokeAll.textContent = zh ? "撤销全部授权" : "Revoke All";
    }
    const btnRevokeCancel = document.getElementById("btn-revoke-cancel");
    if (btnRevokeCancel) {
      btnRevokeCancel.hidden = true;
    }
  }

  function normalizeLanguageCode(lang) {
    const trimmed = String(lang || "").trim();
    if (/^en\b/i.test(trimmed)) return "en";
    return "zh-Hans";
  }

  function isZh() {
    return normalizeLanguageCode(currentState?.config?.language) !== "en";
  }

  function syncViewerManualTitle(zh) {
    const titleEl = document.getElementById("viewer-manual-title");
    if (!titleEl) return;
    if (editingSavedHostId !== null) {
      titleEl.textContent = zh ? "编辑已保存电脑" : "EDIT SAVED COMPUTER";
    } else {
      titleEl.textContent = zh ? "手动连接与保存" : "MANUAL CONNECTION";
    }
  }

  function openViewerManualCard(isEditing) {
    const card = document.getElementById("viewer-manual-card");
    if (!card) return;
    if (!isEditing) {
      editingSavedHostId = null;
    }
    syncViewerManualTitle(isZh());
    card.hidden = false;
    if (typeof card.scrollIntoView === "function") {
      card.scrollIntoView({ behavior: "smooth", block: "nearest" });
    }
    const nameEl = document.getElementById("v-name");
    if (nameEl && typeof nameEl.focus === "function") {
      nameEl.focus();
    }
  }

  function closeViewerManualCard() {
    const card = document.getElementById("viewer-manual-card");
    editingSavedHostId = null;
    if (card) card.hidden = true;
    syncViewerManualTitle(isZh());
  }

  function applyLocale() {
    const zh = isZh();
    if (document.documentElement && typeof document.documentElement.setAttribute === "function") {
      document.documentElement.setAttribute("lang", zh ? "zh-CN" : "en");
    }
    document.querySelectorAll("[data-zh]").forEach((el) => {
      const txt = zh ? el.getAttribute("data-zh") : el.getAttribute("data-en");
      if (txt !== null) {
        el.textContent = txt;
      }
    });
    document.querySelectorAll("[data-placeholder-zh]").forEach((el) => {
      const ph = zh ? el.getAttribute("data-placeholder-zh") : el.getAttribute("data-placeholder-en");
      if (ph !== null) {
        el.placeholder = ph;
        el.setAttribute("placeholder", ph);
      }
    });
    syncViewerManualTitle(zh);
    const suffix = document.getElementById("about-colophon-suffix");
    if (suffix) suffix.hidden = !zh;
    const colophon = document.getElementById("about-colophon");
    if (colophon) {
      colophon.setAttribute("aria-label", zh ? "用爱和 Gemini 打造" : "Built with love and Gemini");
    }
  }

  function showToast(message, isError) {
    const el = document.getElementById("toast");
    if (!el) return;
    el.textContent = message;
    el.classList.toggle("is-error", !!isError);
    el.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.hidden = true; }, 2600);
  }

  const SERVICE_HEALTH = {
    "service-ready": {
      cls: "badge green",
      zh: "后台服务就绪",
      en: "Service Ready",
      zhHint: "SCM 服务运行中，当前会话心跳、监听与版本均已核验。",
      enHint: "SCM running with verified session heartbeat, listener, and version match.",
    },
    "desktop-mode": {
      cls: "badge",
      zh: "桌面模式就绪",
      en: "Desktop Mode",
      zhHint: "正在交互桌面进程直接提供服务（非后台服务模式）。",
      enHint: "Hosted directly in the interactive desktop process.",
    },
    "starting": {
      cls: "badge amber",
      zh: "启动中",
      en: "Starting",
      zhHint: "后台服务正在启动或等待会话代理就绪。",
      enHint: "Background service is starting or awaiting session agent.",
      blocksPairing: true,
    },
    "stopped": {
      cls: "badge amber",
      zh: "服务已停止",
      en: "Stopped",
      zhHint: "后台服务停止，设备暂时无法连接。修复服务后再试。",
      enHint: "The background service stopped. Repair it to reconnect devices.",
      blocksPairing: true,
      canRepair: true,
    },
    "paused": {
      cls: "badge amber",
      zh: "服务已暂停",
      en: "Service Paused",
      zhHint: "后台服务暂停，设备暂时无法连接。修复服务后再试。",
      enHint: "The background service is paused. Repair it to reconnect devices.",
      blocksPairing: true,
      canRepair: true,
    },
    "stopping": {
      cls: "badge amber",
      zh: "服务正在停止",
      en: "Service Stopping",
      zhHint: "后台服务正在停止，请等待状态更新。",
      enHint: "The background service is stopping. Wait for its status to update.",
      blocksPairing: true,
    },
    "not-installed": {
      cls: "badge subtle",
      zh: "未安装服务",
      en: "Not Installed",
      zhHint: "未检测到 VelaHostService Windows 服务。",
      enHint: "VelaHostService is not installed.",
    },
    "access-denied": {
      cls: "badge amber",
      zh: "权限受限",
      en: "Access Denied",
      zhHint: "Windows 拒绝查询后台服务。修复需要管理员批准。",
      enHint: "Permission to check the background service was denied. Repair requires administrator approval.",
      blocksPairing: true,
      canRepair: true,
    },
    "stale": {
      cls: "badge amber",
      zh: "服务失联",
      en: "Stale",
      zhHint: "服务心跳缺失、超时或时间戳异常，旧配对信息已失效。",
      enHint: "Service heartbeat missing, expired, or invalid; stale pairing cleared.",
    },
    "session-mismatch": {
      cls: "badge amber",
      zh: "会话不匹配",
      en: "Session Mismatch",
      zhHint: "无法确认后台服务实例对应当前 Windows 会话。请修复服务后再配对。",
      enHint: "The background service instance could not be verified for your current Windows session. Repair it before pairing.",
      blocksPairing: true,
      canRepair: true,
    },
    "upgrade-required": {
      cls: "badge amber",
      zh: "需升级/重启",
      en: "Upgrade Required",
      zhHint: "无法确认后台服务与当前桌面版本兼容。请修复服务。",
      enHint: "The background service could not be verified as compatible with this desktop version. Repair it to sync the service.",
      hints: {
        build_mismatch: {
          zhHint: "桌面端与后台服务的构建号不一致。请修复服务以同步当前构建。",
          enHint: "The desktop and background service builds do not match. Repair it to sync the service.",
        },
        version_mismatch: {
          zhHint: "桌面端与后台服务的版本不一致。请修复服务以同步当前版本。",
          enHint: "The desktop and background service versions do not match. Repair it to sync the service.",
        },
        heartbeat_legacy_schema: {
          zhHint: "后台服务使用旧版状态格式。请修复服务以同步当前版本。",
          enHint: "The background service uses an older status format. Repair it to sync with this version.",
        },
      },
      blocksPairing: true,
      canRepair: true,
    },
    "unknown": {
      cls: "badge subtle",
      zh: "状态未知",
      en: "Unknown",
      zhHint: "尚未确认后台服务状态。",
      enHint: "Background service status is not yet confirmed.",
    },
  };

  function describeServiceHealth(service, fallbackServiceModeActive) {
    if (!service || !service.state) {
      return fallbackServiceModeActive
        ? SERVICE_HEALTH["service-ready"]
        : SERVICE_HEALTH["desktop-mode"];
    }
    if (service?.state === "stopped") {
      if (service.reason === "service_paused") return SERVICE_HEALTH.paused;
      if (service.reason === "service_stopping") return SERVICE_HEALTH.stopping;
    }
    const row = SERVICE_HEALTH[service?.state] || SERVICE_HEALTH.unknown;
    const hint = row.hints?.[service?.reason];
    return hint ? { ...row, ...hint } : row;
  }

  function renderSystemHealth(s, zh, serviceRow, pairingBlocked) {
    const card = document.getElementById("system-health-card");
    const svcBadge = document.getElementById("service-health-badge");
    const usbBadge = document.getElementById("usb-health-badge");
    const svcHint = document.getElementById("service-health-hint");
    const usbHint = document.getElementById("usb-health-hint");
    const btnAdbGuide = document.getElementById("btn-adb-guide");
    const h = (s && typeof s.health === "object" && s.health) ? s.health : null;
    const svc = (h && h.service) ? h.service : {};
    const usb = (h && h.usb) ? h.usb : {};
    const svcState = String(
      svc.state || (s && s.service_mode_active ? "service-ready" : "desktop-mode")
    );
    const inferredUsb = (s && s.session && s.session.connected && s.session.via_usb_bridge)
      ? "wired-streaming"
      : "no-device";
    const usbState = String(usb.state || inferredUsb);
    if (card) {
      card.setAttribute("data-service-state", svcState);
      card.setAttribute("data-usb-state", usbState);
    }

    if (svcBadge && svcHint) {
      svcBadge.className = serviceRow.cls;
      svcBadge.textContent = zh ? serviceRow.zh : serviceRow.en;
      svcHint.textContent = zh ? serviceRow.zhHint : serviceRow.enHint;
      svcHint.hidden = pairingBlocked;
    }

    if (usbBadge && usbHint) {
      const usbMap = {
        "wired-streaming": {
          cls: "badge green",
          zh: "USB-C 有线传输",
          en: "USB-C Wired Streaming",
          zhHint: "已确认桥接来源、Hello 握手与有效协议数据，当前为 USB-C 有线传输。",
          enHint: "Verified bridge provenance, Hello handshake, and active protocol data over USB-C.",
        },
        "path-unconfirmed": {
          cls: "badge amber",
          zh: "路径待确认",
          en: "Path Unconfirmed",
          zhHint: "会话已连接，但尚未同时确认桥接来源、Hello 完成与有效协议数据。",
          enHint: "Session connected, awaiting verified bridge provenance, Hello, and protocol data.",
        },
        "handshake": {
          cls: "badge",
          zh: "USB 握手中",
          en: "USB Handshake",
          zhHint: "已检测到桥接连接，正在等待 Hello 握手完成。",
          enHint: "Bridge connection detected; awaiting Hello handshake completion.",
        },
        "bridge-ready": {
          cls: "badge green",
          zh: "USB 桥接就绪",
          en: "USB Bridge Ready",
          zhHint: "reverse --list 映射与 TCP 桥接端口均已就绪，尚未开始有线会话。",
          enHint: "reverse --list mapping and TCP bridge port are ready; waiting for session.",
        },
        "mapping-verified": {
          cls: "badge",
          zh: "映射已核验",
          en: "Mapping Verified",
          zhHint: "已通过 reverse --list 核验端口映射，等待确认 TCP 桥接监听。",
          enHint: "reverse --list verified mapping; awaiting TCP bridge listener confirmation.",
        },
        "mapping-pending": {
          cls: "badge amber",
          zh: "等待端口映射",
          en: "Mapping Pending",
          zhHint: "已检测到 USB 设备，正在建立或复核 adb reverse 映射。",
          enHint: "USB device attached; establishing or verifying adb reverse mapping.",
        },
        "unauthorized": {
          cls: "badge amber",
          zh: "未授权调试",
          en: "Unauthorized",
          zhHint: "请在 Android 设备上允许 USB 调试授权。",
          enHint: "Accept the USB debugging authorization prompt on your Android device.",
        },
        "offline": {
          cls: "badge amber",
          zh: "设备离线",
          en: "Offline",
          zhHint: "USB 设备处于 offline 状态，请重插数据线或重新开关 USB 调试。",
          enHint: "USB device is offline; replug the cable or toggle USB debugging.",
        },
        "disconnected": {
          cls: "badge subtle",
          zh: "USB 已断开",
          en: "USB Disconnected",
          zhHint: "USB 设备已拔出，有线传输状态已立即撤销。",
          enHint: "USB device unplugged; wired status revoked immediately.",
        },
        "network": {
          cls: "badge",
          zh: "网络直连/中继",
          en: "Network Path",
          zhHint: "当前会话经由局域网、Tailscale 或 P2P 网络传输。",
          enHint: "Active session is flowing over LAN, Tailscale, or P2P network.",
        },
        "missing-tool": {
          cls: "badge amber",
          zh: "未检测到 ADB",
          en: "ADB Missing",
          zhHint: "未在交互用户环境中找到 adb.exe；可点击下方安装官方 Platform-Tools 后重检。",
          enHint: "adb.exe not found in interactive user environment; install Platform-Tools and re-check.",
        },
        "no-device": {
          cls: "badge subtle",
          zh: "未连接 USB",
          en: "No USB Device",
          zhHint: "未检测到已连接的物理 USB Android 设备。",
          enHint: "No physical USB Android device detected.",
        },
      };
      const row = usbMap[usbState] || usbMap["no-device"];
      usbBadge.className = row.cls;
      usbBadge.textContent = zh ? row.zh : row.en;
      usbHint.textContent = zh ? row.zhHint : row.enHint;
    }

    if (btnAdbGuide) {
      btnAdbGuide.hidden = usbState !== "missing-tool";
    }
  }

  function isServiceDegraded(s) {
    const svcState = s && s.health && s.health.service && s.health.service.state;
    return Boolean(svcState && DEGRADED_SERVICE_STATES.has(String(svcState)));
  }

  function isDisplayHealthDegraded(s) {
    const h = (s && typeof s.vdd_health === "object" && s.vdd_health) ? s.vdd_health : null;
    if (!h) return false;
    const st = String(h.state || "");
    const reason = String(h.reason_code || "");
    if (st === "need-reboot" || st === "admin-required") return true;
    if (st === "unknown" && reason !== "probe_pending") return true;
    if (st === "installed" && (reason === "driver_hidden_by_rdp" || reason === "virtual_monitor_not_ready")) {
      return true;
    }
    return false;
  }

  function renderReadinessSummary(s, zh) {
    const card = document.getElementById("readiness-summary-card");
    const navDriversBadge = document.getElementById("nav-drivers-badge");
    const warnBadge = document.getElementById("readiness-warning-badge");
    const svcPill = document.getElementById("readiness-service-pill");
    const dispPill = document.getElementById("readiness-display-pill");
    const usbPill = document.getElementById("readiness-usb-pill");

    const svcDegraded = isServiceDegraded(s);
    const vddDegraded = isDisplayHealthDegraded(s);
    const degraded = svcDegraded || vddDegraded;

    if (card) {
      card.classList.toggle("is-degraded", degraded);
      card.setAttribute("data-degraded", degraded ? "true" : "false");
    }
    if (navDriversBadge) {
      navDriversBadge.hidden = !degraded;
      navDriversBadge.textContent = zh ? "注意" : "Alert";
    }
    if (warnBadge) {
      warnBadge.hidden = !degraded;
      warnBadge.textContent = zh ? "需要关注" : "Attention Needed";
    }

    if (svcPill) {
      const svcHealthBadge = document.getElementById("service-health-badge");
      const svcState = s && s.health && s.health.service && s.health.service.state;
      if (svcState === "service-ready") {
        svcPill.className = "badge green";
        svcPill.textContent = zh ? "后台服务就绪" : "Background Service Healthy";
      } else if (svcState && svcHealthBadge && svcHealthBadge.textContent) {
        svcPill.className = svcHealthBadge.className;
        svcPill.textContent = svcHealthBadge.textContent;
      } else if (s && s.service_mode_active) {
        svcPill.className = "badge green";
        svcPill.textContent = zh ? "后台服务就绪" : "Background Service Healthy";
      } else {
        svcPill.className = "badge subtle";
        svcPill.textContent = zh ? "桌面模式" : "Desktop Mode";
      }
    }

    if (dispPill) {
      const isVirtual = (s && s.serving_display_mode === "virtual")
        || !!(s && s.display && s.display.has_virtual_display);
      const baseLabel = isVirtual
        ? (zh ? "虚拟副屏" : "Virtual Display")
        : (zh ? "主显示器" : "Primary Display");
      const resSuffix = (s && s.display && s.display.width && s.display.height)
        ? ` ${s.display.width} × ${s.display.height}`
        : "";
      if (vddDegraded) {
        const vddStateEl = document.getElementById("vdd-health-state");
        const stateText = (vddStateEl && vddStateEl.textContent)
          ? vddStateEl.textContent
          : (zh ? "状态异常" : "Degraded");
        dispPill.className = "badge amber";
        dispPill.textContent = `${baseLabel} · ${stateText}`;
      } else {
        dispPill.className = "badge green";
        dispPill.textContent = `${baseLabel}${resSuffix}`;
      }
    }

    if (usbPill) {
      const usbHealthBadge = document.getElementById("usb-health-badge");
      const usbState = s && s.health && s.health.usb && s.health.usb.state;
      if (usbState && usbHealthBadge && usbHealthBadge.textContent) {
        usbPill.className = usbHealthBadge.className;
        usbPill.textContent = usbHealthBadge.textContent;
      } else {
        usbPill.className = "badge subtle";
        usbPill.textContent = zh ? "未连接 USB" : "No USB Device";
      }
    }
  }

  function renderTaskReadiness(s, zh, serviceRow, pairingBlocked, canRepairService) {
    const overallBadge = document.getElementById("task-readiness-overall-badge");
    const remoteBadge = document.getElementById("task-remote-badge");
    const remoteDesc = document.getElementById("task-remote-desc");
    const btnTaskRepair = document.getElementById("btn-task-repair-service");

    const vddBadge = document.getElementById("task-vdd-badge");
    const vddDesc = document.getElementById("task-vdd-desc");
    const btnTaskVdd = document.getElementById("btn-task-vdd-install");

    const gpBadge = document.getElementById("task-gamepad-badge");
    const gpDesc = document.getElementById("task-gamepad-desc");
    const btnTaskGp = document.getElementById("btn-task-vigem-install");

    const usbBadge = document.getElementById("task-usb-badge");
    const usbDesc = document.getElementById("task-usb-desc");
    const btnTaskAdb = document.getElementById("btn-task-adb-install");

    const svcDegraded = isServiceDegraded(s);
    const vddDegraded = isDisplayHealthDegraded(s);
    const isConnected = !!(s && s.session && s.session.connected);
    const isServingVirtual = (s && s.serving_display_mode === "virtual")
      || !!(s && s.display && s.display.has_virtual_display);
    const resSuffix = (s && s.display && s.display.width && s.display.height)
      ? ` (${s.display.width} × ${s.display.height})`
      : "";

    // 1. Remote Control row
    if (btnTaskRepair) {
      btnTaskRepair.hidden = !canRepairService;
    }
    if (remoteBadge && remoteDesc) {
      if (pairingBlocked) {
        remoteBadge.className = "badge amber";
        remoteBadge.textContent = zh ? "需要修复" : "Repair Needed";
        remoteDesc.textContent = zh ? serviceRow.zhHint : serviceRow.enHint;
      } else if (svcDegraded) {
        remoteBadge.className = "badge amber";
        remoteBadge.textContent = zh ? serviceRow.zh : serviceRow.en;
        remoteDesc.textContent = zh ? serviceRow.zhHint : serviceRow.enHint;
      } else if (isConnected) {
        remoteBadge.className = "badge green";
        remoteBadge.textContent = zh ? "使用中" : "In Use";
        remoteDesc.textContent = isServingVirtual
          ? (zh ? "当前远程会话正在控制独立虚拟副屏。" : "Active session is controlling the isolated virtual display.")
          : (zh ? `当前远程会话正在镜像并控制主显示器${resSuffix}。` : `Active session is mirroring and controlling Primary Display${resSuffix}.`);
      } else {
        remoteBadge.className = "badge green";
        remoteBadge.textContent = zh ? "可用" : "Ready";
        remoteDesc.textContent = zh
          ? `可直接镜像并完整控制主显示器${resSuffix}，无需安装额外驱动。`
          : `Ready to mirror and control Primary Display${resSuffix} with zero extra drivers.`;
      }
    }

    // 2. Virtual Secondary Display row (strictly preserving "driver installed" != "serving virtual display")
    const vh = (s && typeof s.vdd_health === "object" && s.vdd_health) ? s.vdd_health : null;
    const vddState = vh ? String(vh.state || "unknown") : "";
    const vddKind = vh ? String(vh.driver_kind || "none") : "none";
    const hasLegacyDriver = !!(s && s.vdd_driver && s.vdd_driver !== "None (Mirror Mode)");
    const driverLabel = (vddKind !== "none")
      ? formatVddDriverKind(vddKind, zh)
      : (hasLegacyDriver ? humanizeDriverLabel(s.vdd_driver, zh) : "MTT VDD");

    if (vddBadge && vddDesc) {
      if (isConnected && isServingVirtual) {
        vddBadge.className = "badge green";
        vddBadge.textContent = zh ? "正在使用" : "In Use";
        vddDesc.textContent = zh
          ? `当前远程会话正在使用独立虚拟副屏（${driverLabel}）。`
          : `Active session is currently serving an isolated virtual display (${driverLabel}).`;
        if (btnTaskVdd) btnTaskVdd.hidden = true;
      } else if (vddState === "active" || isServingVirtual) {
        vddBadge.className = "badge green";
        vddBadge.textContent = zh ? "可用" : "Ready";
        vddDesc.textContent = zh
          ? `虚拟副屏拓扑已就绪（${driverLabel}），当前未绑定远程会话。`
          : `Virtual display topology is online (${driverLabel}); not yet bound to an active session.`;
        if (btnTaskVdd) btnTaskVdd.hidden = true;
      } else if ((vddState === "installed" || (!vh && hasLegacyDriver)) && !vddDegraded) {
        vddBadge.className = "badge green";
        vddBadge.textContent = zh ? "可用 · 按需启用" : "Available · On-Demand";
        vddDesc.textContent = zh
          ? `已安装 ${driverLabel}（当前服务主显示器，未启用虚拟屏；设备连接后按偏好自动挂载）。`
          : `${driverLabel} installed (currently detached while serving Primary Display; attaches on connect).`;
        if (btnTaskVdd) btnTaskVdd.hidden = true;
      } else if (vddDegraded) {
        const detailBadge = document.getElementById("vdd-health-state");
        vddBadge.className = "badge amber";
        vddBadge.textContent = (detailBadge && detailBadge.textContent)
          ? detailBadge.textContent
          : (zh ? "需要处理" : "Action Needed");
        const remEl = document.getElementById("vdd-remediation-text");
        const hintEl = document.getElementById("vdd-hint");
        vddDesc.textContent = (remEl && remEl.textContent)
          || (hintEl && hintEl.textContent)
          || (zh ? "虚拟副屏驱动状态需要关注，请查看下方详情。" : "Virtual display driver needs attention; inspect details below.");
        if (btnTaskVdd) btnTaskVdd.hidden = true;
      } else if (vddState === "checking") {
        vddBadge.className = "badge subtle";
        vddBadge.textContent = zh ? "检测中…" : "Checking…";
        vddDesc.textContent = zh
          ? "正在后台只读检测虚拟副屏驱动与显示器拓扑…"
          : "Running read-only check for virtual display drivers and topology…";
        if (btnTaskVdd) btnTaskVdd.hidden = true;
      } else {
        vddBadge.className = "badge subtle";
        vddBadge.textContent = zh ? "可选安装" : "Optional Install";
        vddDesc.textContent = zh
          ? "未安装可选驱动 · 需要手机/平板独立分辨率与横竖屏画布时再安装。"
          : "Optional driver not installed · Install only if you want an isolated phone/tablet canvas.";
        if (btnTaskVdd) btnTaskVdd.hidden = false;
      }
    }

    // 3. Gamepad Support row
    const vigemInstalled = !!(s && s.vigem_installed);
    const activeGamepads = (s && Array.isArray(s.active_gamepads)) ? s.active_gamepads : [];
    if (gpBadge && gpDesc) {
      if (vigemInstalled && activeGamepads.length > 0) {
        gpBadge.className = "badge green";
        gpBadge.textContent = zh ? `使用中 (${activeGamepads.length})` : `In Use (${activeGamepads.length})`;
        gpDesc.textContent = zh
          ? `已挂载 ${activeGamepads.length} 个虚拟手柄，双马达震动反馈运行中。`
          : `${activeGamepads.length} virtual controller(s) active with rumble feedback.`;
        if (btnTaskGp) btnTaskGp.hidden = true;
      } else if (vigemInstalled) {
        gpBadge.className = "badge green";
        gpBadge.textContent = zh ? "可用" : "Ready";
        gpDesc.textContent = zh
          ? "ViGEmBus 驱动已就绪，连接蓝牙/USB 或屏幕手柄即可游玩并支持震动。"
          : "ViGEmBus driver ready for Xbox 360 / DualShock 4 emulation with rumble.";
        if (btnTaskGp) btnTaskGp.hidden = true;
      } else {
        gpBadge.className = "badge subtle";
        gpBadge.textContent = zh ? "可选安装" : "Optional Install";
        gpDesc.textContent = zh
          ? "未安装可选驱动 · 需要远程手柄映射与双马达震动时安装 ViGEmBus。"
          : "Optional ViGEmBus driver not installed · Needed only for remote gamepad & rumble.";
        if (btnTaskGp) btnTaskGp.hidden = false;
      }
    }

    // 4. USB Wired Connection row
    const usbState = String(s?.health?.usb?.state || "no-device");
    if (usbBadge && usbDesc) {
      if (usbState === "wired-streaming") {
        usbBadge.className = "badge green";
        usbBadge.textContent = zh ? "已连接 · 传输中" : "Connected · Streaming";
        usbDesc.textContent = zh
          ? "正通过已核验的 USB-C 有线低延迟通道传输。"
          : "Streaming over verified low-latency USB-C wired transport.";
      } else if (usbState === "bridge-ready" || usbState === "mapping-verified") {
        usbBadge.className = "badge green";
        usbBadge.textContent = zh ? "已连接" : "Connected";
        usbDesc.textContent = zh
          ? "USB 有线桥接已就绪，连接此电脑时将自动启用有线传输。"
          : "USB wired bridge is ready for low-latency sessions.";
      } else if (usbState === "handshake" || usbState === "mapping-pending" || usbState === "path-unconfirmed") {
        usbBadge.className = "badge";
        usbBadge.textContent = zh ? "正在协商" : "Negotiating";
        usbDesc.textContent = zh
          ? "已检测到 USB 设备，正在完成端口映射与协议握手核验…"
          : "USB device attached; verifying port mapping and protocol handshake…";
      } else if (usbState === "unauthorized") {
        usbBadge.className = "badge amber";
        usbBadge.textContent = zh ? "等待手机授权" : "Authorize on Phone";
        usbDesc.textContent = zh
          ? "请在 Android 设备的系统弹窗中允许 USB 调试授权。"
          : "Allow the USB debugging authorization prompt on your Android device.";
      } else if (usbState === "offline") {
        usbBadge.className = "badge amber";
        usbBadge.textContent = zh ? "连接异常" : "Device Offline";
        usbDesc.textContent = zh
          ? "USB 设备处于离线状态，请重新插拔数据线或重开 USB 调试。"
          : "USB device is offline; replug the cable or toggle USB debugging.";
      } else if (usbState === "missing-tool") {
        usbBadge.className = "badge amber";
        usbBadge.textContent = zh ? "缺少 ADB 组件" : "ADB Missing";
        usbDesc.textContent = zh
          ? "安装 Android Platform-Tools 后即可启用 USB 有线直连（无线连接不受影响）。"
          : "Install Android Platform-Tools to enable USB wired streaming (wireless still works).";
      } else {
        usbBadge.className = "badge subtle";
        usbBadge.textContent = zh ? "等待接入" : "Waiting for Cable";
        usbDesc.textContent = zh
          ? "插入开启 USB 调试的 Android 设备即可自动建立有线通道（无线直连不受影响）。"
          : "Plug in an Android device with USB debugging enabled (wireless works without USB).";
      }
      if (btnTaskAdb) {
        btnTaskAdb.hidden = usbState !== "missing-tool";
      }
    }

    const usbNeedsAttention = usbState === "unauthorized" || usbState === "offline" || usbState === "missing-tool";
    const anyDegraded = pairingBlocked || svcDegraded || vddDegraded;
    if (overallBadge) {
      if (anyDegraded) {
        overallBadge.className = "badge amber";
        overallBadge.textContent = zh ? "需要关注" : "Attention Needed";
      } else {
        overallBadge.className = "badge green";
        overallBadge.textContent = zh ? "核心功能可用" : "Core Ready";
      }
    }

    // Auto-expand engineering detail drawers ONLY when transitioning into a degraded state.
    const vddDetailCard = document.getElementById("vdd-health-card");
    if (vddDetailCard) {
      if (vddDegraded && !lastAutoOpenedVddDegraded) {
        vddDetailCard.open = true;
      }
      lastAutoOpenedVddDegraded = vddDegraded;
    }
    const sysDetailCard = document.getElementById("system-health-card");
    const sysNeedsOpen = pairingBlocked || svcDegraded || usbNeedsAttention;
    if (sysDetailCard) {
      if (sysNeedsOpen && !lastAutoOpenedSysDegraded) {
        sysDetailCard.open = true;
      }
      lastAutoOpenedSysDegraded = sysNeedsOpen;
    }
  }

  function syncSettingsDisclosureBadges(s, zh) {
    const vddAdvMeta = document.getElementById("settings-vdd-advanced-meta");
    if (vddAdvMeta && s && s.config) {
      const autoDetach = s.config.auto_detach_virtual_display !== false;
      const asPrimary = !!s.config.virtual_display_as_primary;
      if (autoDetach && asPrimary) {
        vddAdvMeta.textContent = zh ? "自动回收 · 临时主屏" : "Auto-Detach · Temp Primary";
      } else if (autoDetach) {
        vddAdvMeta.textContent = zh ? "自动回收" : "Auto-Detach";
      } else if (asPrimary) {
        vddAdvMeta.textContent = zh ? "临时主屏" : "Temp Primary";
      } else {
        vddAdvMeta.textContent = zh ? "手动保持" : "Manual Keep";
      }
    }
    const netAdvMeta = document.getElementById("network-advanced-meta");
    if (netAdvMeta && s && s.config) {
      const port = s.config.port || 47890;
      const hasRelay = Boolean(s.config.custom_relay_url && String(s.config.custom_relay_url).trim());
      netAdvMeta.textContent = hasRelay
        ? (zh ? `UDP :${port} · 自定义中继` : `UDP :${port} · Custom Relay`)
        : `UDP :${port}`;
    }
  }

  function formatPathKind(kind, zh) {
    switch (kind) {
      case "usb_bridge": return zh ? "USB-C 桥接" : "USB-C Bridge";
      case "lan_direct": return zh ? "局域网直连" : "LAN Direct";
      case "wan_direct": return zh ? "公网直连" : "WAN Direct";
      case "relay": return zh ? "中继" : "Relay";
      case "unknown": return zh ? "待确认" : "Unconfirmed";
      default: return "—";
    }
  }

  function formatTransportMode(mode, zh) {
    switch (mode) {
      case "stream_per_frame": return "QUIC Stream";
      case "vela_rtc": return "Vela RTC";
      default: return "—";
    }
  }

  function formatAdaptationReason(reason, zh) {
    switch (reason) {
      case "cold_start": return zh ? "冷启动保守起步" : "Cold Start";
      case "healthy": return zh ? "链路稳定" : "Healthy";
      case "roam_reset": return zh ? "切换路径重置" : "Roam Reset";
      case "congestion_bitrate": return zh ? "拥塞降码率" : "Congestion Bitrate";
      case "congestion_resolution": return zh ? "拥塞降分辨率" : "Congestion Scale";
      case "recovery": return zh ? "逐步恢复" : "Recovering";
      default: return "—";
    }
  }

  function formatKbpsMbps(kbps) {
    if (typeof kbps !== "number" || !Number.isFinite(kbps) || kbps < 0) return null;
    if (kbps >= 1000) return `${(kbps / 1000).toFixed(1)} Mbps`;
    return `${Math.round(kbps)} kbps`;
  }

  function renderWeaknetTelemetry(session, isConnected, zh) {
    const row = document.getElementById("live-telemetry-row");
    const elPath = document.getElementById("tel-path-kind");
    const elMode = document.getElementById("tel-transport-mode");
    const elLoss = document.getElementById("tel-loss");
    const elBitrate = document.getElementById("tel-bitrate");
    const elRes = document.getElementById("tel-encode-res");
    const elAdapt = document.getElementById("tel-adaptation");

    if (!isConnected || !session) {
      if (row) row.hidden = true;
      for (const el of [elPath, elMode, elLoss, elBitrate, elRes, elAdapt]) {
        if (el) {
          el.textContent = "—";
          el.hidden = true;
        }
      }
      return;
    }

    const pathVal = formatPathKind(session.path_kind, zh);
    const modeVal = formatTransportMode(session.transport_mode, zh);
    const lp = session.loss_permille;
    const lossVal = (typeof lp === "number" && Number.isFinite(lp) && lp >= 0)
      ? (zh ? `丢包 ${(lp / 10).toFixed(1)}%` : `Loss ${(lp / 10).toFixed(1)}%`)
      : "—";

    const actual = formatKbpsMbps(session.actual_send_kbps);
    const target = (typeof session.bitrate_kbps === "number" && session.bitrate_kbps > 0)
      ? formatKbpsMbps(session.bitrate_kbps)
      : null;
    let bitrateVal = "—";
    if (actual && target) bitrateVal = `${actual} / ${target}`;
    else if (actual) bitrateVal = actual;
    else if (target) bitrateVal = target;

    const w = session.encode_width;
    const h = session.encode_height;
    const resVal = (typeof w === "number" && w > 0 && typeof h === "number" && h > 0)
      ? `${w}×${h}`
      : "—";
    const adaptVal = formatAdaptationReason(session.adaptation_reason, zh);

    const pairs = [
      [elPath, pathVal],
      [elMode, modeVal],
      [elLoss, lossVal],
      [elBitrate, bitrateVal],
      [elRes, resVal],
      [elAdapt, adaptVal],
    ];
    let hasAnyMetric = false;
    for (const [el, val] of pairs) {
      if (el) {
        el.textContent = val;
        const present = val !== "—";
        el.hidden = !present;
        if (present) hasAnyMetric = true;
      }
    }
    if (row) row.hidden = !hasAnyMetric;
  }

  function renderState(s) {
    currentState = s;
    applyLocale();
    markHydrated();
    const zh = isZh();

    const verLabel = s.build ? `v${s.version} (build ${s.build})` : `v${s.version}`;
    const verMeta = document.getElementById("version-meta");
    if (verMeta) verMeta.textContent = `${verLabel} · AGPL-3.0-or-later`;
    const verPill = document.getElementById("about-version-pill");
    if (verPill) verPill.textContent = verLabel;

    const hostBadge = document.getElementById("host-name-badge");
    if (hostBadge) hostBadge.textContent = s.host_name || "Windows PC";

    const service = s.health?.service;
    const serviceRow = describeServiceHealth(service, !!s.service_mode_active);
    const isConnected = !!s.session?.connected;
    const pairingBlocked = !isConnected && service?.identity_trusted !== true && serviceRow.blocksPairing === true;
    const canRepairService = pairingBlocked && serviceRow.canRepair === true
      && (service.state !== "stopped" || service.reason === "service_stopped" || service.reason === "service_paused");
    const repairAction = document.getElementById("btn-repair-service");
    if (repairAction) repairAction.hidden = !canRepairService;

    const hasValidPairing = !pairingBlocked && !!(s.pairing_token && s.qr_svg && s.can_copy_pairing !== false);
    const qrBox = document.getElementById("qr-container");
    if (qrBox) {
      qrBox.innerHTML = hasValidPairing ? s.qr_svg : "";
      qrBox.classList.toggle("is-inactive", !hasValidPairing);
      qrBox.hidden = !hasValidPairing;
    }
    const qrExpiredEl = document.getElementById("qr-expired-state");
    if (qrExpiredEl) {
      qrExpiredEl.hidden = pairingBlocked || hasValidPairing;
    }
    const btnRefreshExpiredQr = document.getElementById("btn-refresh-expired-qr");
    if (btnRefreshExpiredQr) {
      btnRefreshExpiredQr.hidden = s.can_rotate_pairing_token === false;
    }
    const btnCopyQr = document.getElementById("btn-copy-qr");
    if (btnCopyQr) {
      btnCopyQr.disabled = !hasValidPairing || !s.pairing_json;
    }

    // QR Privacy Shield: once >= 1 device has paired, auto-shield the QR & plaintext pairing_token
    // so casual screenshots shared to group chats never expose live credentials.
    const peerCount = Number(s.authorized_peer_count || 0);
    if (peerCount > lastAuthorizedPeerCount || !hasValidPairing) {
      qrRevealed = false;
      clearTimeout(qrAutoShieldTimer);
    }
    lastAuthorizedPeerCount = peerCount;
    const isShielded = hasValidPairing && peerCount > 0 && !qrRevealed;
    if (qrBox) qrBox.classList.toggle("is-shielded", isShielded);
    const shieldEl = document.getElementById("qr-privacy-shield");
    if (shieldEl) shieldEl.hidden = !isShielded;
    const shieldSub = document.getElementById("qr-shield-sub");
    if (shieldSub) {
      shieldSub.textContent = zh
        ? `已授权 ${peerCount} 台设备 · 防止截屏意外泄露`
        : `${peerCount} paired device(s) · Protected from screenshots`;
    }
    const btnHideQr = document.getElementById("btn-hide-qr");
    if (btnHideQr) btnHideQr.hidden = !(hasValidPairing && peerCount > 0 && qrRevealed);

    const kvPeerCount = document.getElementById("kv-peer-count");
    if (kvPeerCount) {
      kvPeerCount.textContent = zh ? `${peerCount} 台已授权` : `${peerCount} paired`;
      kvPeerCount.className = peerCount > 0 ? "badge green" : "badge subtle";
    }
    const dangerZoneCard = document.getElementById("danger-zone-card");
    const showDangerZone = !!(s.can_revoke_authorized_peers && peerCount > 0);
    if (dangerZoneCard) {
      dangerZoneCard.hidden = !showDangerZone;
    }
    const btnRevokeAll = document.getElementById("btn-revoke-all");
    const btnRevokeCancel = document.getElementById("btn-revoke-cancel");
    if (btnRevokeAll) {
      if (!showDangerZone) {
        disarmRevoke(zh);
      } else if (!revokeArmed) {
        btnRevokeAll.textContent = zh ? "撤销全部授权" : "Revoke All";
        if (btnRevokeCancel) btnRevokeCancel.hidden = true;
      }
    }

    const kvLan = document.getElementById("kv-lan");
    if (kvLan) kvLan.textContent = s.lan_ip || (zh ? "未检测到" : "Not detected");
    const kvTs = document.getElementById("kv-ts");
    if (kvTs) kvTs.textContent = s.tailscale_ip || (zh ? "未启用" : "Unavailable");
    const kvPort = document.getElementById("kv-port");
    const listeningPort = s.listening_port;
    const serviceManaged = s.service_mode_active || listeningPort === null;
    if (kvPort) kvPort.textContent = listeningPort ? String(listeningPort) : "—";
    const activation = document.getElementById("port-activation");
    activation.hidden = listeningPort === s.config.port && !serviceManaged;
    activation.textContent = serviceManaged
      ? (zh ? "仅用于独立运行，后台服务使用自己的端口" : "Standalone host only. The service uses its own port.")
      : (zh ? "重启主机后生效" : "Applies after the host restarts.");
    const connPreview = document.getElementById("conn-details-preview");
    if (connPreview) {
      const hostHint = s.lan_ip || s.tailscale_ip || "UDP";
      connPreview.textContent = listeningPort ? `${hostHint}:${listeningPort}` : "—";
    }
    const formatGroupedPairingToken = (raw) => {
      const cleaned = String(raw || "").replace(/[\s-]+/g, "");
      if (!cleaned) return "";
      return cleaned.replace(/(.{4})(?=.)/g, "$1 ");
    };
    const formatFingerprintTail8 = (fp) => {
      const hex = String(fp || "").replace(/[^0-9a-fA-F]/g, "");
      if (hex.length < 8) return "--";
      const tail = hex.slice(-8).toUpperCase();
      return `${tail.slice(0, 4)} ${tail.slice(4, 8)}`;
    };
    const kvFp = document.getElementById("kv-fp");
    if (kvFp) kvFp.textContent = s.fingerprint ? `${s.fingerprint.slice(0, 16)}…` : "--";
    const fpTail8 = formatFingerprintTail8(s.fingerprint);
    const kvFpTail = document.getElementById("kv-fp-tail");
    if (kvFpTail) kvFpTail.textContent = fpTail8;
    const groupedToken = hasValidPairing && s.pairing_token ? formatGroupedPairingToken(s.pairing_token) : "";
    if (!groupedToken || s.pairing_token !== lastSeenPairingToken) {
      tvCodeRevealed = false;
      clearTimeout(tvCodeAutoMaskTimer);
      lastSeenPairingToken = s.pairing_token || "";
    }
    const kvTokenRow = document.getElementById("kv-token-row");
    const kvToken = document.getElementById("kv-token");
    if (kvTokenRow && kvToken) {
      if (groupedToken) {
        kvTokenRow.hidden = false;
        kvToken.textContent = isShielded ? "•••• •••• •••• ••••" : groupedToken;
      } else {
        kvToken.textContent = "";
        kvTokenRow.hidden = true;
      }
    }
    const tvFpTailBadge = document.getElementById("tv-fp-tail-badge");
    if (tvFpTailBadge) {
      tvFpTailBadge.textContent = zh
        ? `安全指纹末 8 位：${fpTail8}`
        : `Fingerprint Tail 8: ${fpTail8}`;
    }
    const tvCodeVal = document.getElementById("tv-pair-code-value");
    const btnToggleTvCode = document.getElementById("btn-toggle-tv-code");
    if (tvCodeVal && btnToggleTvCode) {
      if (!groupedToken) {
        tvCodeVal.textContent = zh ? "一次性验证码已过期，请点击刷新" : "One-time code expired; click refresh";
        tvCodeVal.classList.add("is-masked");
        btnToggleTvCode.disabled = true;
        btnToggleTvCode.textContent = zh ? "显示一次性验证码" : "Reveal One-Time Code";
      } else if (tvCodeRevealed) {
        tvCodeVal.textContent = groupedToken;
        tvCodeVal.classList.remove("is-masked");
        btnToggleTvCode.disabled = false;
        btnToggleTvCode.textContent = zh ? "隐藏验证码" : "Hide Code";
      } else {
        tvCodeVal.textContent = zh ? "已隐藏（3 分钟后自动保护）" : "Hidden (auto-masks after 3 min)";
        tvCodeVal.classList.add("is-masked");
        btnToggleTvCode.disabled = false;
        btnToggleTvCode.textContent = zh ? "显示一次性验证码" : "Reveal One-Time Code";
      }
    }
    const btnRotateToken = document.getElementById("btn-rotate-token");
    if (btnRotateToken) {
      btnRotateToken.hidden = !s.can_rotate_pairing_token;
    }

    renderViewerHub(s, zh);

    const pill = document.getElementById("status-pill");
    const pillText = document.getElementById("status-pill-text");
    const rttBadge = document.getElementById("live-rtt-badge");
    const sessionHeroCard = document.getElementById("session-hero-card");
    const heroStateBadge = document.getElementById("hero-state-badge");
    const heroServingBadge = document.getElementById("hero-serving-badge");
    const heroPeerTitle = document.getElementById("hero-peer-title");
    const heroControlSentence = document.getElementById("hero-control-sentence");
    const sessionActions = document.getElementById("session-actions");
    const sessionStopNote = document.getElementById("session-stop-note");
    const btnReturnWindows = document.getElementById("btn-return-windows");
    const qrDisclosure = document.getElementById("qr-pairing-disclosure");
    const qrDisclosureTitle = document.getElementById("qr-disclosure-title");
    const qrDisclosureMeta = document.getElementById("qr-disclosure-meta");

    const isVirtualServing = s.serving_display_mode === "virtual"
      || !!(s.display && s.display.has_virtual_display);
    const servingLabel = isVirtualServing
      ? (zh ? "虚拟副屏" : "Virtual Secondary Display")
      : (zh ? "主显示器" : "Primary Display");
    const isViewOnly = s.control_mode === "view_only";
    const peerDisplayName = (s.session && s.session.client_name)
      || (zh ? "已连接设备" : "Connected Device");

    if (heroServingBadge) {
      heroServingBadge.hidden = pairingBlocked;
      heroServingBadge.className = isVirtualServing ? "badge green" : "badge";
      heroServingBadge.textContent = servingLabel;
    }

    if (rttBadge) rttBadge.hidden = !isConnected || pairingBlocked;
    if (sessionHeroCard) {
      sessionHeroCard.classList.toggle("is-connected", isConnected);
    }

    if (isConnected) {
      pill.className = "status-pill green";
      pillText.textContent = zh
        ? `已连接 · ${peerDisplayName}`
        : `Connected · ${peerDisplayName}`;
      if (rttBadge) {
        const rtt = s.session && s.session.rtt_ms;
        rttBadge.textContent = (typeof rtt === "number" && Number.isFinite(rtt) && rtt > 0)
          ? `${Math.round(rtt)} ms`
          : "—";
      }
      renderWeaknetTelemetry(s.session, true, zh);
      if (heroStateBadge) {
        heroStateBadge.className = "badge green";
        heroStateBadge.textContent = zh ? "远程会话进行中" : "Session Active";
      }
      if (heroPeerTitle) {
        heroPeerTitle.textContent = isViewOnly
          ? (zh ? `${peerDisplayName} 正在查看画面` : `${peerDisplayName} is viewing`)
          : (zh ? `${peerDisplayName} 正在控制此电脑` : `${peerDisplayName} is controlling this computer`);
      }
      if (heroControlSentence) {
        heroControlSentence.textContent = isViewOnly
          ? (zh
            ? `当前为仅查看模式（禁止远程键鼠输入） · 当前服务：${servingLabel}`
            : `View-only mode (remote input disabled) · Serving: ${servingLabel}`)
          : (zh
            ? `当前为完整控制模式（支持键鼠与剪贴板） · 当前服务：${servingLabel}`
            : `Full control active (mouse, keyboard & clipboard) · Serving: ${servingLabel}`);
      }
    } else if (pairingBlocked) {
      pill.className = "status-pill amber";
      pillText.textContent = zh ? "配对暂不可用" : "Pairing Unavailable";
      if (rttBadge) rttBadge.textContent = "—";
      renderWeaknetTelemetry(null, false, zh);
      if (heroStateBadge) {
        heroStateBadge.className = "badge amber";
        heroStateBadge.textContent = pillText.textContent;
      }
      if (heroPeerTitle) heroPeerTitle.textContent = zh ? serviceRow.zh : serviceRow.en;
      if (heroControlSentence) heroControlSentence.textContent = zh ? serviceRow.zhHint : serviceRow.enHint;
    } else {
      pill.className = "status-pill neutral";
      pillText.textContent = zh ? "等待连接" : "Ready to Pair";
      if (rttBadge) rttBadge.textContent = "—";
      renderWeaknetTelemetry(null, false, zh);
      if (heroStateBadge) {
        heroStateBadge.className = "badge subtle";
        heroStateBadge.textContent = zh ? "等待连接" : "Ready";
      }
      if (heroPeerTitle) {
        heroPeerTitle.textContent = zh ? "等待设备连接" : "Ready for Connection";
      }
      if (heroControlSentence) {
        if (peerCount > 0) {
          heroControlSentence.textContent = zh
            ? `此电脑已就绪 · 已授权 ${peerCount} 台设备可直接重连，连接后提供完整键鼠控制 · 当前服务：${servingLabel}`
            : `This computer is ready · ${peerCount} paired device(s) can reconnect directly with full control · Serving: ${servingLabel}`;
        } else {
          heroControlSentence.textContent = zh
            ? `此电脑已就绪 · 配对连接后将提供完整键鼠控制 · 当前服务：${servingLabel}`
            : `This computer is ready · Full mouse & keyboard control once connected · Serving: ${servingLabel}`;
        }
      }
    }

    const canStopSession = !!(isConnected && s.session_controls_available);
    if (pill && pillText) {
      pill.setAttribute("title", pillText.textContent || "");
    }
    if (sessionActions) {
      sessionActions.hidden = !canStopSession;
    }
    if (sessionStopNote) {
      sessionStopNote.hidden = !canStopSession;
    }
    if (btnReturnWindows) {
      btnReturnWindows.hidden = !(canStopSession && s.can_return_windows);
    }

    // Auto-collapse new-pairing QR while connected so the active session & Stop Control stay front-and-center.
    if (qrDisclosure) qrDisclosure.hidden = pairingBlocked;
    if (qrDisclosure && lastConnectedState !== isConnected) {
      qrDisclosure.open = !isConnected;
      lastConnectedState = isConnected;
    }
    if (qrDisclosureTitle) {
      qrDisclosureTitle.textContent = isConnected
        ? (zh ? "配对新设备（展开二维码）" : "Pair Another Device (Show QR)")
        : (zh ? "扫码配对新设备" : "Pair a New Device");
    }
    if (qrDisclosureMeta) {
      qrDisclosureMeta.textContent = isConnected
        ? (zh ? "连接中自动收起" : "Collapsed while connected")
        : !hasValidPairing
          ? (zh ? "验证码已过期 · 点击刷新" : "Code Expired · Refresh")
          : (zh ? "一次性二维码" : "One-Time QR");
    }

    const updatePill = document.getElementById("update-pill");
    const updatePillText = document.getElementById("update-pill-text");
    const navUpdateBadge = document.getElementById("nav-update-badge");
    const availVer = s.update_available_version || "";
    if (updatePill && updatePillText) {
      if (availVer) {
        updatePill.hidden = false;
        const label = zh
          ? `发现新版本 v${availVer}`
          : `Update v${availVer} Available`;
        updatePillText.textContent = label;
        updatePill.setAttribute("title", label);
      } else {
        updatePill.hidden = true;
        updatePill.setAttribute("title", "");
      }
    }
    if (navUpdateBadge) {
      navUpdateBadge.hidden = !availVer;
      if (availVer) {
        navUpdateBadge.textContent = "NEW";
        navUpdateBadge.setAttribute("title", `v${availVer}`);
      }
    }

    const svcPill = document.getElementById("service-mode-pill");
    if (svcPill) {
      if (s.service_mode_active) {
        svcPill.className = "service-meta active";
        svcPill.textContent = zh
          ? "后台服务 · 支持锁屏与 UAC"
          : "Background Service · Lock & UAC";
      } else {
        svcPill.className = "service-meta";
        if (pairingBlocked) {
          svcPill.textContent = zh ? serviceRow.zh : serviceRow.en;
        } else if (service?.state === "stale") {
          svcPill.textContent = zh ? "后台服务失联" : "Service Stale";
        } else {
          svcPill.textContent = zh ? "桌面模式" : "Desktop Mode";
        }
      }
    }

    renderSystemHealth(s, zh, serviceRow, pairingBlocked);
    renderVddHealth(s, zh);
    renderReadinessSummary(s, zh);
    renderTaskReadiness(s, zh, serviceRow, pairingBlocked, canRepairService);

    const vigemBadge = document.getElementById("vigem-badge");
    const vigemActiveRow = document.getElementById("vigem-active-row");
    const vigemActivePill = document.getElementById("vigem-active-pill");
    const vigemHint = document.getElementById("vigem-hint");
    const btnVigemDownload = document.getElementById("btn-vigem-download");
    const vigemInstalled = !!s.vigem_installed;
    const activeGamepads = Array.isArray(s.active_gamepads) ? s.active_gamepads : [];
    if (vigemBadge) {
      vigemBadge.className = vigemInstalled ? "badge green" : "badge subtle";
      vigemBadge.textContent = vigemInstalled
        ? (zh ? "已就绪" : "Installed")
        : (zh ? "未安装 · 可选" : "Not Installed · Optional");
    }
    if (vigemActiveRow) {
      vigemActiveRow.hidden = activeGamepads.length === 0;
    }
    if (vigemActivePill) {
      vigemActivePill.hidden = activeGamepads.length === 0;
      if (activeGamepads.length > 0) {
        const labels = activeGamepads.map((gp) => {
          const kindLabel = gp.kind === "dual_shock4" ? "DualShock 4" : "Xbox 360";
          const slotNum = Number(gp.slot || 0) + 1;
          return zh ? `槽位 ${slotNum} · ${kindLabel}` : `Slot ${slotNum} · ${kindLabel}`;
        });
        vigemActivePill.textContent = labels.join(" / ");
      }
    }
    if (vigemHint) {
      if (vigemInstalled && activeGamepads.length > 0) {
        vigemHint.textContent = zh
          ? `已挂载 ${activeGamepads.length} 个虚拟手柄，支持低延迟手柄输入与双马达震动回传；会话断开时将自动安全卸载。`
          : `${activeGamepads.length} virtual controller(s) active with low-latency input and rumble feedback; automatically detached on disconnect.`;
      } else if (vigemInstalled) {
        vigemHint.textContent = zh
          ? "ViGEmBus 虚拟手柄驱动已就绪。在 Android 端连接蓝牙/USB 手柄或开启虚拟手柄即可模拟 Xbox 360 / DualShock 4 手柄并接收震动反馈。"
          : "ViGEmBus is ready. Connect a Bluetooth/USB gamepad or enable the virtual controller on Android to emulate Xbox 360 / DualShock 4 with rumble.";
      } else {
        vigemHint.textContent = zh
          ? "未检测到 ViGEmBus 虚拟手柄驱动（可选）。如需使用 Android 外接蓝牙/USB 手柄或屏幕手柄游玩 Windows 游戏并体验双马达震动反馈，请点击下方按钮前往官方页面下载安装。"
          : "ViGEmBus driver not detected (optional). Click Download Driver to get the official installer for Xbox 360 / DualShock 4 emulation and rumble.";
      }
    }
    if (btnVigemDownload) {
      btnVigemDownload.className = vigemInstalled ? "btn ghost" : "btn secondary";
    }

    if (s.config) {
      const active = document.activeElement;
      const syncChecked = (id, val) => {
        const el = document.getElementById(id);
        if (el && el !== active && !editedSettings.has(id)) el.checked = val;
      };
      const syncValue = (id, val) => {
        const el = document.getElementById(id);
        if (el && el !== active && !editedSettings.has(id)) el.value = val;
      };
      syncChecked("opt-launch", !!s.config.launch_at_login);
      syncChecked("opt-clipboard", !!s.config.clipboard_sync);
      syncChecked("opt-vdd", !!s.config.prefer_virtual_display);
      syncChecked("opt-auto-detach-vdd", s.config.auto_detach_virtual_display !== false);
      syncChecked("opt-virtual-display-as-primary", !!s.config.virtual_display_as_primary);
      syncChecked("opt-auto-update", s.config.auto_update !== false);
      syncChecked("opt-audio", !!s.config.audio_enabled);
      syncChecked("opt-p2p", !!s.config.p2p_enabled);
      syncValue("opt-relay", s.config.custom_relay_url || "");
      syncValue("opt-port", String(s.config.port || 47890));
      syncValue("opt-lang", normalizeLanguageCode(s.config.language));
      syncValue("opt-channel", s.config.update_channel === "prerelease" ? "prerelease" : "stable");
      syncSettingsDisclosureBadges(s, zh);
    }

    renderLiveUpdateState(s, zh);
  }

  function renderViewerHub(s, zh) {
    const slots = Array.isArray(s.active_viewer_slots) ? s.active_viewer_slots : [];
    const saved = Array.isArray(s.saved_hosts) ? s.saved_hosts : [];
    const discovered = Array.isArray(s.discovered_hosts) ? s.discovered_hosts : [];

    const navBadge = document.getElementById("nav-viewer-badge");
    if (navBadge) {
      navBadge.hidden = slots.length === 0;
      navBadge.textContent = String(slots.length);
    }
    const openWinBtn = document.getElementById("btn-viewer-open-win");
    if (openWinBtn) openWinBtn.hidden = slots.length === 0;

    // Active multi-host sessions
    const activeCard = document.getElementById("viewer-active-card");
    const activeCount = document.getElementById("viewer-active-count");
    const activeList = document.getElementById("viewer-active-list");
    if (activeCard && activeList) {
      activeCard.hidden = slots.length === 0;
      if (activeCount) {
        const liveCount = slots.filter((x) => !x.is_disconnected).length;
        if (liveCount === slots.length) {
          activeCount.textContent = zh ? `${slots.length} 台活跃` : `${slots.length} Active`;
        } else {
          activeCount.textContent = zh
            ? `${liveCount}/${slots.length} 台在线`
            : `${liveCount}/${slots.length} Online`;
        }
      }
      activeList.replaceChildren();
      slots.forEach((slot) => {
        const row = document.createElement("div");
        row.className = "viewer-row";
        const left = document.createElement("div");
        left.className = "viewer-row-left";
        const titleRow = document.createElement("div");
        titleRow.className = "viewer-host-title-row";
        const nameEl = document.createElement("span");
        nameEl.className = "viewer-host-name";
        nameEl.textContent = slot.name || "Remote PC";
        const osLabel = formatHostOsBadge(slot.host_os);
        const stateBadge = document.createElement("span");
        if (slot.is_disconnected) {
          stateBadge.className = "badge amber";
          if (slot.disconnect_kind === "pairing_rejected") {
            stateBadge.textContent = zh ? "配对被拒" : "Pairing Rejected";
          } else if (slot.disconnect_kind === "remote_closed") {
            stateBadge.textContent = zh ? "对端已断开" : "Remote Closed";
          } else if (slot.disconnect_kind === "network_lost") {
            stateBadge.textContent = zh ? "网络中断" : "Network Lost";
          } else {
            stateBadge.textContent = zh ? "已断开" : "Disconnected";
          }
        } else if (slot.is_connecting) {
          stateBadge.className = "badge";
          stateBadge.textContent = zh ? "连接中" : "Connecting";
        } else if (slot.is_active) {
          stateBadge.className = "badge green";
          stateBadge.textContent = zh ? "当前前台" : "Active";
        } else {
          stateBadge.className = "badge subtle";
          stateBadge.textContent = zh ? "后台温备" : "Standby";
        }
        if (osLabel) {
          const osBadge = document.createElement("span");
          osBadge.className = "badge subtle";
          osBadge.textContent = osLabel;
          titleRow.append(nameEl, osBadge, stateBadge);
        } else {
          titleRow.append(nameEl, stateBadge);
        }

        const sub = document.createElement("div");
        sub.className = "viewer-host-sub";
        if (slot.is_disconnected) {
          sub.textContent = slot.status_text || (
            slot.disconnect_kind === "pairing_rejected"
              ? (zh ? "一次性验证码无效或已过期，请重新配对" : "One-time code rejected or expired; please re-pair")
              : (zh ? "连接已断开 · 点击「重新连接」恢复" : "Disconnected · Click Reconnect to resume")
          );
        } else if (slot.is_connecting) {
          sub.textContent = slot.status_text || (zh ? "正在建立 mTLS 1.3 QUIC 通道并等待确认…" : "Connecting & awaiting HelloAck…");
        } else {
          const tel = [];
          if (slot.live_fps > 0) tel.push(`${slot.live_fps} FPS`);
          if (slot.live_rtt_ms) tel.push(`${slot.live_rtt_ms} ms`);
          sub.textContent = tel.join(" · ") || (zh ? "已建立 mTLS 1.3 QUIC 加密隧道" : "Encrypted QUIC session");
        }
        left.append(titleRow, sub);

        const right = document.createElement("div");
        right.className = "inline-actions";
        const btnSwitch = document.createElement("button");
        btnSwitch.type = "button";
        if (slot.is_disconnected) {
          btnSwitch.className = "btn primary btn-xs";
          btnSwitch.textContent = zh ? "重新连接" : "Reconnect";
        } else {
          btnSwitch.className = "btn secondary btn-xs";
          btnSwitch.textContent = slot.is_active ? (zh ? "切回窗口" : "Focus") : (zh ? "切换到该电脑" : "Switch");
        }
        btnSwitch.addEventListener("click", () => {
          postToHost({ type: "viewer_switch_slot", slot_id: slot.id });
        });
        const btnDisc = document.createElement("button");
        btnDisc.type = "button";
        btnDisc.className = "btn danger btn-xs";
        btnDisc.textContent = slot.is_disconnected
          ? (zh ? "移除" : "Remove")
          : (slot.is_connecting ? (zh ? "取消" : "Cancel") : (zh ? "断开" : "End"));
        btnDisc.addEventListener("click", () => {
          postToHost({ type: "viewer_disconnect_slot", slot_id: slot.id });
        });
        right.append(btnSwitch, btnDisc);
        row.append(left, right);
        activeList.appendChild(row);
      });
    }

    // Saved hosts grid
    const savedCount = document.getElementById("viewer-saved-count");
    const savedEmpty = document.getElementById("viewer-saved-empty");
    const savedGrid = document.getElementById("viewer-saved-grid");
    if (savedCount) savedCount.textContent = zh ? `${saved.length} 台` : `${saved.length}`;
    if (savedEmpty) savedEmpty.hidden = saved.length > 0;
    if (savedGrid) {
      savedGrid.hidden = saved.length === 0;
      savedGrid.replaceChildren();
      saved.forEach((host) => {
        const card = document.createElement("div");
        card.className = "viewer-host-card";

        const top = document.createElement("div");
        top.className = "viewer-host-top";
        const info = document.createElement("div");
        const titleRow = document.createElement("div");
        titleRow.className = "viewer-host-title-row";
        const nameEl = document.createElement("span");
        nameEl.className = "viewer-host-name";
        nameEl.textContent = host.name || "Remote PC";
        const osLabel = formatHostOsBadge(host.host_os);
        if (osLabel) {
          const osEl = document.createElement("span");
          osEl.className = "badge subtle";
          osEl.textContent = osLabel;
          titleRow.append(nameEl, osEl);
        } else {
          titleRow.append(nameEl);
        }
        const subEl = document.createElement("div");
        subEl.className = "viewer-host-sub";
        subEl.textContent = formatSavedSubtitle(host, zh);
        info.append(titleRow, subEl);
        top.appendChild(info);

        const bottom = document.createElement("div");
        bottom.className = "viewer-host-bottom";
        const leftActions = document.createElement("div");
        leftActions.className = "inline-actions";
        const btnEdit = document.createElement("button");
        btnEdit.type = "button";
        btnEdit.className = "btn ghost btn-xs";
        btnEdit.textContent = zh ? "编辑" : "Edit";
        btnEdit.addEventListener("click", () => {
          editingSavedHostId = host.id;
          document.getElementById("v-name").value = host.name || "";
          const addrs = [];
          if (host.lan_ip) addrs.push(`${host.lan_ip}:${host.port || 47890}`);
          if (host.tailscale_ip) addrs.push(`${host.tailscale_ip}:${host.port || 47890}`);
          if (!addrs.length && host.address) addrs.push(String(host.address).trim());
          document.getElementById("v-addr").value = addrs.join(", ");
          document.getElementById("v-token").value = host.pairing_token || "";
          document.getElementById("v-p2p").value = host.p2p_endpoint_id || "";
          document.getElementById("v-mode").value = host.display_mode || "auto";
          openViewerManualCard(true);
        });
        const btnDel = document.createElement("button");
        btnDel.type = "button";
        btnDel.className = "btn danger btn-xs";
        btnDel.textContent = zh ? "删除" : "Delete";
        btnDel.addEventListener("click", () => {
          postToHost({ type: "viewer_delete_saved", id: host.id });
        });
        leftActions.append(btnEdit, btnDel);

        const btnConn = document.createElement("button");
        btnConn.type = "button";
        btnConn.className = "btn primary btn-xs";
        btnConn.textContent = zh ? "连接" : "Connect";
        btnConn.addEventListener("click", () => {
          postToHost({ type: "viewer_connect_saved", id: host.id });
        });
        bottom.append(leftActions, btnConn);
        card.append(top, bottom);
        savedGrid.appendChild(card);
      });
    }

    // mDNS LAN discovery list
    const mdnsBadge = document.getElementById("viewer-mdns-badge");
    const mdnsEmpty = document.getElementById("viewer-mdns-empty");
    const mdnsList = document.getElementById("viewer-mdns-list");
    if (mdnsBadge) {
      mdnsBadge.className = discovered.length > 0 ? "badge green" : "badge subtle";
      mdnsBadge.textContent = discovered.length > 0
        ? (zh ? `${discovered.length} 台在线` : `${discovered.length} Online`)
        : (zh ? "扫描中" : "Scanning");
    }
    if (mdnsEmpty) mdnsEmpty.hidden = discovered.length > 0;
    if (mdnsList) {
      mdnsList.hidden = discovered.length === 0;
      mdnsList.replaceChildren();
      discovered.forEach((d) => {
        const row = document.createElement("div");
        row.className = "viewer-row";
        const left = document.createElement("div");
        left.className = "viewer-row-left";
        const titleRow = document.createElement("div");
        titleRow.className = "viewer-host-title-row";
        const nameEl = document.createElement("span");
        nameEl.className = "viewer-host-name";
        nameEl.textContent = d.name || d.lan_ip || d.ip || d.address || "Vela Computer";
        const osLabel = formatHostOsBadge(d.host_os);
        if (osLabel) {
          const osEl = document.createElement("span");
          osEl.className = "badge subtle";
          osEl.textContent = osLabel;
          titleRow.append(nameEl, osEl);
        } else {
          titleRow.append(nameEl);
        }
        const subEl = document.createElement("div");
        subEl.className = "viewer-host-sub";
        subEl.textContent = formatDiscoveredSubtitle(d, zh);
        left.append(titleRow, subEl);

        const btnConn = document.createElement("button");
        btnConn.type = "button";
        btnConn.className = "btn secondary btn-xs";
        btnConn.textContent = zh ? "连接" : "Connect";
        btnConn.addEventListener("click", () => {
          postToHost({
            type: "viewer_connect_discovered",
            name: d.name || d.lan_ip || d.ip || "Remote PC",
            host_os: d.host_os || "unknown",
            lan_ip: d.lan_ip || d.ip || "",
            tailscale_ip: d.tailscale_ip || "",
            port: d.port || 47890,
            fingerprint: d.fingerprint || "",
          });
        });
        row.append(left, btnConn);
        mdnsList.appendChild(row);
      });
    }
  }

  function canUseSilentUpdateForCurrentOutcome() {
    if (!currentState || !currentState.silent_update_supported) {
      return false;
    }
    const us = currentState.update_status;
    if (
      us
      && (us.phase === "ready_pending_idle"
        || us.phase === "downloading"
        || us.phase === "applying")
    ) {
      return true;
    }
    if (lastUpdateOutcome && lastUpdateOutcome.kind === "available" && lastUpdateOutcome.manifest) {
      return Boolean(
        lastUpdateOutcome.manifest.portable_url
        && String(lastUpdateOutcome.manifest.portable_url).trim()
      );
    }
    if (!lastUpdateOutcome && String(currentState.update_available_version || "").trim()) {
      return true;
    }
    return false;
  }

  function syncInstallUpdateButtonCopy(zh) {
    const btnInstall = document.getElementById("btn-install-update");
    const btnCheck = document.getElementById("btn-check-updates");
    if (!btnInstall) return;
    const silent = canUseSilentUpdateForCurrentOutcome();
    btnInstall.textContent = silent
      ? (zh ? "立即无感升级 (免 UAC)" : "Silent Upgrade Now (No UAC)")
      : (zh ? "下载并安装" : "Download & Install");
    const installVisible = !btnInstall.hidden;
    btnInstall.className = installVisible ? "btn primary" : "btn secondary";
    if (btnCheck) {
      btnCheck.className = installVisible ? "btn secondary" : "btn primary";
    }
  }

  function setUpdateCheckingUi(checking) {
    updateCheckInFlight = !!checking;
    const btnCheck = document.getElementById("btn-check-updates");
    const el = document.getElementById("update-status");
    const zh = isZh();
    if (btnCheck) {
      btnCheck.disabled = !!checking;
      btnCheck.textContent = checking
        ? (zh ? "检查中…" : "Checking…")
        : (zh ? "立即检查更新" : "Check for Updates");
    }
    if (checking && el) {
      el.className = "update-status";
      el.textContent = zh
        ? "正在检查更新（优先 GitHub 直连 + 国内签名加速源）…"
        : "Checking for updates (GitHub Direct + signed CDN/mirror)…";
    }
  }

  function startUpdateCheck() {
    if (updateCheckInFlight) return;
    setUpdateCheckingUi(true);
    const channelEl = document.getElementById("opt-channel");
    const channel = (channelEl && channelEl.value) ? channelEl.value : "stable";
    postToHost({ type: "check_updates", channel });
  }

  function applyUpdateOutcomeToDom(outcome, zh) {
    const el = document.getElementById("update-status");
    const btnInstall = document.getElementById("btn-install-update");
    if (!el || !outcome) return;
    if (outcome.kind === "available" && outcome.manifest) {
      const mBuild = outcome.manifest.build ? ` (build ${outcome.manifest.build})` : "";
      const silent = canUseSilentUpdateForCurrentOutcome();
      el.className = "update-status is-ok";
      el.textContent = silent
        ? (zh
          ? `发现新版本 Vela v${outcome.manifest.version}${mBuild}（支持后台免 UAC 无感升级 · Ed25519 + SHA-256）`
          : `Vela v${outcome.manifest.version}${mBuild} is available (Zero-UAC silent upgrade ready · Ed25519 + SHA-256)`)
        : (zh
          ? `发现新版本 Vela v${outcome.manifest.version}${mBuild}（Ed25519 + SHA-256 校验就绪）`
          : `Vela v${outcome.manifest.version}${mBuild} is available (Ed25519 + SHA-256 ready)`);
      if (btnInstall) {
        btnInstall.hidden = false;
        btnInstall.disabled = false;
      }
      syncInstallUpdateButtonCopy(zh);
    } else if (outcome.kind === "up_to_date") {
      const curBuild = currentState && currentState.build ? ` · build ${currentState.build}` : "";
      el.className = "update-status";
      el.textContent = zh
        ? `当前已是最新版本 (v${outcome.current}${curBuild})`
        : `Vela is up to date (v${outcome.current}${curBuild})`;
      if (btnInstall) btnInstall.hidden = true;
      syncInstallUpdateButtonCopy(zh);
    } else {
      el.className = "update-status is-err";
      el.textContent = zh
        ? `检查更新失败：${outcome.message || "网络错误"}`
        : `Update check failed: ${outcome.message || "Network error"}`;
      if (btnInstall) btnInstall.hidden = true;
      syncInstallUpdateButtonCopy(zh);
    }
  }

  function renderUpdateOutcome(outcome) {
    lastUpdateOutcome = outcome || null;
    setUpdateCheckingUi(false);
    applyUpdateOutcomeToDom(outcome, isZh());
  }

  function renderLiveUpdateState(s, zh) {
    const phaseBadge = document.getElementById("update-phase-badge");
    const statusEl = document.getElementById("update-status");
    const btnInstall = document.getElementById("btn-install-update");
    const us = (s && typeof s.update_status === "object" && s.update_status) ? s.update_status : null;
    const phase = us && us.phase ? String(us.phase) : "idle";

    if (phaseBadge) {
      const badgeMap = {
        checking: { cls: "badge", zh: "检查中", en: "Checking" },
        downloading: { cls: "badge", zh: "后台下载中", en: "Downloading" },
        ready_pending_idle: { cls: "badge green", zh: "待空闲升级", en: "Pending Idle" },
        applying: { cls: "badge green", zh: "正在无感升级", en: "Upgrading" },
        succeeded: { cls: "badge green", zh: "已无感升级", en: "Upgraded" },
        rolled_back: { cls: "badge amber", zh: "已自动回滚", en: "Rolled Back" },
        error: { cls: "badge amber", zh: "升级异常", en: "Update Error" },
      };
      const row = badgeMap[phase] || null;
      if (row) {
        phaseBadge.hidden = false;
        phaseBadge.className = row.cls;
        phaseBadge.textContent = zh ? row.zh : row.en;
      } else {
        phaseBadge.hidden = true;
        phaseBadge.textContent = "";
      }
    }

    if (updateCheckInFlight) {
      setUpdateCheckingUi(true);
      return;
    }

    if (us && phase !== "idle" && statusEl) {
      const targetVer = us.target_version || us.current_version || s.version || "";
      const targetBuild = us.target_build ? ` (build ${us.target_build})` : "";
      if (phase === "rolled_back" || phase === "error") {
        statusEl.className = "update-status is-warn";
      } else if (phase === "succeeded" || phase === "ready_pending_idle") {
        statusEl.className = "update-status is-ok";
      } else {
        statusEl.className = "update-status";
      }
      if (phase === "checking") {
        statusEl.textContent = zh
          ? "后台服务正在检查官方签名更新…"
          : "Background service is checking for signed updates…";
      } else if (phase === "downloading") {
        statusEl.textContent = zh
          ? `正在后台下载并校验 Vela v${targetVer}${targetBuild}…`
          : `Downloading and verifying Vela v${targetVer}${targetBuild} in background…`;
      } else if (phase === "ready_pending_idle") {
        statusEl.textContent = zh
          ? `新版本 Vela v${targetVer}${targetBuild} 已校验就绪，将在无远程连接且此电脑空闲满 60 秒后自动免 UAC 升级。`
          : `Vela v${targetVer}${targetBuild} is verified and ready; will upgrade silently without UAC after 60s idle with zero active sessions.`;
        if (btnInstall && s.silent_update_supported) {
          btnInstall.hidden = false;
          btnInstall.disabled = false;
          syncInstallUpdateButtonCopy(zh);
        }
      } else if (phase === "applying") {
        statusEl.textContent = zh
          ? `正在后台无感升级至 Vela v${targetVer}${targetBuild} 并校验服务健康状态，约 2–3 秒自动重连…`
          : `Silently upgrading to Vela v${targetVer}${targetBuild} and verifying service health (~2–3s)…`;
        if (btnInstall) btnInstall.disabled = true;
      } else if (phase === "succeeded") {
        statusEl.textContent = zh
          ? `已无感升级至 Vela v${us.current_version || targetVer}（免 UAC，健康核验通过）。`
          : `Silently upgraded to Vela v${us.current_version || targetVer} (no UAC, health verified).`;
        if (btnInstall && (!lastUpdateOutcome || lastUpdateOutcome.kind !== "available")) {
          btnInstall.hidden = true;
        }
      } else if (phase === "rolled_back") {
        statusEl.textContent = zh
          ? (us.message || `v${targetVer} 启动健康核验未通过，已自动回滚至 v${us.current_version || s.version}。`)
          : `v${targetVer} failed startup health check; automatically rolled back to v${us.current_version || s.version}.`;
      } else if (phase === "error") {
        statusEl.textContent = zh
          ? (us.message || "后台更新失败，请稍后重试。")
          : `Background update failed: ${us.message || "Please try again later."}`;
      }
      if (phase !== "applying" && btnInstall) {
        btnInstall.disabled = false;
      }
      syncInstallUpdateButtonCopy(zh);
      return;
    }

    if (statusEl) {
      statusEl.className = "update-status";
    }
    if (lastUpdateOutcome) {
      applyUpdateOutcomeToDom(lastUpdateOutcome, zh);
      return;
    }
    const availVer = String((s && s.update_available_version) || "").trim();
    if (availVer && statusEl) {
      const silent = canUseSilentUpdateForCurrentOutcome();
      statusEl.className = "update-status is-ok";
      statusEl.textContent = silent
        ? (zh
          ? `发现新版本 Vela v${availVer}（支持后台免 UAC 无感升级 · Ed25519 + SHA-256）`
          : `Vela v${availVer} is available (Zero-UAC silent upgrade ready · Ed25519 + SHA-256)`)
        : (zh
          ? `发现新版本 Vela v${availVer}（Ed25519 + SHA-256 签名校验就绪）`
          : `Vela v${availVer} is available (Ed25519 + SHA-256 ready)`);
      if (btnInstall) {
        btnInstall.hidden = false;
        btnInstall.disabled = false;
      }
      syncInstallUpdateButtonCopy(zh);
      return;
    }
    if (btnInstall) {
      btnInstall.hidden = true;
    }
    syncInstallUpdateButtonCopy(zh);
  }

  function validateRelayUrl(raw) {
    const trimmed = String(raw || "").trim();
    if (!trimmed) {
      return { ok: true, value: "" };
    }
    if (/\s/.test(trimmed) || !/^https:\/\/[^\s/?#]+/i.test(trimmed)) {
      return { ok: false, value: trimmed };
    }
    if (typeof URL === "function") {
      try {
        const parsed = new URL(trimmed);
        if (parsed.protocol !== "https:" || !parsed.hostname) {
          return { ok: false, value: trimmed };
        }
      } catch (_err) {
        return { ok: false, value: trimmed };
      }
    }
    return { ok: true, value: trimmed.replace(/^https:/i, "https:").replace(/\/+$/, "") };
  }

  function validatePort(raw) {
    const trimmed = String(raw || "").trim();
    if (!/^\d+$/.test(trimmed)) {
      return { ok: false, value: null };
    }
    const num = Number(trimmed);
    if (!Number.isInteger(num) || num < 1024 || num > 65535) {
      return { ok: false, value: null };
    }
    return { ok: true, value: num };
  }

  function setFieldValidationError(inputId, errorId, message) {
    const inputEl = document.getElementById(inputId);
    const errorEl = document.getElementById(errorId);
    const hasErr = Boolean(message);
    if (inputEl) {
      inputEl.classList.toggle("is-invalid", hasErr);
      inputEl.setAttribute("aria-invalid", hasErr ? "true" : "false");
    }
    if (errorEl) {
      errorEl.textContent = message || "";
      errorEl.hidden = !hasErr;
    }
    if (hasErr && (inputId === "opt-relay" || inputId === "opt-port")) {
      const netAdv = document.getElementById("network-advanced-disclosure");
      if (netAdv) netAdv.open = true;
    }
  }

  function showSettingsSaveStatus(kind, message) {
    const statusEl = document.getElementById("settings-save-status");
    if (!statusEl) return;
    clearTimeout(settingsStatusTimer);
    document.getElementById("btn-retry-settings").hidden = kind !== "failed";
    if (kind === "clear") {
      statusEl.hidden = true;
      statusEl.textContent = "";
      statusEl.className = "settings-save-status";
      return;
    }
    statusEl.textContent = message || "";
    statusEl.className = "settings-save-status";
    if (kind === "failed" || kind === "error") statusEl.classList.add("is-error");
    if (kind === "saved") statusEl.classList.add("is-saved");
    statusEl.hidden = false;
    if (kind === "saved") {
      settingsStatusTimer = setTimeout(() => {
        statusEl.hidden = true;
      }, 2400);
    }
  }

  function collectConfig() {
    const portCheck = validatePort(document.getElementById("opt-port").value);
    const relayCheck = validateRelayUrl(document.getElementById("opt-relay").value);
    if (!portCheck.ok || !relayCheck.ok) return null;
    return {
      port: portCheck.value,
      launch_at_login: document.getElementById("opt-launch").checked,
      clipboard_sync: document.getElementById("opt-clipboard").checked,
      p2p_enabled: document.getElementById("opt-p2p").checked,
      custom_relay_url: relayCheck.value,
      prefer_virtual_display: document.getElementById("opt-vdd").checked,
      auto_detach_virtual_display: !!(
        document.getElementById("opt-auto-detach-vdd")
        && document.getElementById("opt-auto-detach-vdd").checked
      ),
      virtual_display_as_primary: !!(
        document.getElementById("opt-virtual-display-as-primary")
        && document.getElementById("opt-virtual-display-as-primary").checked
      ),
      auto_update: document.getElementById("opt-auto-update")
        ? document.getElementById("opt-auto-update").checked
        : true,
      update_channel: document.getElementById("opt-channel").value || "stable",
      audio_enabled: document.getElementById("opt-audio").checked,
      language: document.getElementById("opt-lang").value || "zh-Hans",
    };
  }

  function saveSettings() {
    if (!currentState?.config) {
      showSettingsSaveStatus("failed", isZh() ? "正在读取主机设置，请稍后重试" : "Waiting for host settings. Try again shortly.");
      return;
    }
    const config = collectConfig();
    if (!config) {
      showSettingsSaveStatus("error", isZh() ? "请检查端口和 Relay URL" : "Check the port and Relay URL");
      return;
    }
    const request_id = ++settingsRevision;
    if (pendingSave) clearTimeout(pendingSave.timer);
    // A lost WebView message must leave the draft retryable, never marked saved.
    const timer = setTimeout(() => {
      if (pendingSave?.request_id !== request_id) return;
      pendingSave = null;
      showSettingsSaveStatus("failed", isZh() ? "未收到保存确认" : "Save not confirmed");
    }, 10000);
    pendingSave = { request_id, config, timer };
    showSettingsSaveStatus("pending", isZh() ? "正在保存…" : "Saving…");
    postToHost({ type: "save_config", request_id, config });
  }

  function finishSettingsSave(result) {
    if (!pendingSave || result.request_id !== pendingSave.request_id) return;
    clearTimeout(pendingSave.timer);
    pendingSave = null;
    if (!result.config) {
      showSettingsSaveStatus("failed", isZh() ? "保存失败，已保留更改" : "Save failed. Changes retained.");
      return;
    }
    for (const [id, revision] of editedSettings) {
      if (revision <= result.request_id) editedSettings.delete(id);
    }
    renderState({ ...currentState, config: result.config });
    if (!editedSettings.size) showSettingsSaveStatus("saved", isZh() ? "已保存" : "Saved");
  }

  function commitTextSetting(id) {
    const el = document.getElementById(id);
    const relay = id === "opt-relay";
    const key = relay ? "custom_relay_url" : "port";
    const check = relay ? validateRelayUrl(el.value) : validatePort(el.value);
    if (!check.ok) {
      editedSettings.set(id, ++settingsRevision);
      const message = relay
        ? (isZh() ? "Relay URL 必须以 https:// 开头且包含有效主机名" : "Relay URL must be a valid https:// URL")
        : (isZh() ? "端口必须是 1024–65535 之间的整数" : "Port must be an integer between 1024 and 65535");
      setFieldValidationError(id, id + "-error", message);
      showSettingsSaveStatus("error", isZh() ? "输入无效，未保存" : "Invalid value. Changes not saved.");
      return;
    }
    setFieldValidationError(id, id + "-error", "");
    el.value = String(check.value);
    if (pendingSave?.config[key] === check.value) {
      editedSettings.set(id, pendingSave.request_id);
      return;
    }
    if (!pendingSave && currentState?.config[key] === check.value) {
      editedSettings.delete(id);
      if (!editedSettings.size) return;
    }
    editedSettings.set(id, ++settingsRevision);
    saveSettings();
  }

  document.getElementById("btn-retry-settings").addEventListener("click", saveSettings);

  // Tab navigation (click + ArrowUp/ArrowDown/Home/End keyboard support)
  const navItems = Array.from(document.querySelectorAll(".nav-item"));
  navItems.forEach((btn, idx) => {
    btn.addEventListener("click", () => {
      switchTab(btn.getAttribute("data-tab"));
    });
    btn.addEventListener("keydown", (ev) => {
      if (!ev || !navItems.length) return;
      let nextIdx = -1;
      if (ev.key === "ArrowDown") nextIdx = (idx + 1) % navItems.length;
      else if (ev.key === "ArrowUp") nextIdx = (idx - 1 + navItems.length) % navItems.length;
      else if (ev.key === "Home") nextIdx = 0;
      else if (ev.key === "End") nextIdx = navItems.length - 1;
      if (nextIdx >= 0) {
        if (typeof ev.preventDefault === "function") ev.preventDefault();
        const nextBtn = navItems[nextIdx];
        switchTab(nextBtn.getAttribute("data-tab"));
        if (typeof nextBtn.focus === "function") nextBtn.focus();
      }
    });
  });

  const btnOpenDrivers = document.getElementById("btn-open-drivers-health");
  if (btnOpenDrivers) {
    btnOpenDrivers.addEventListener("click", () => {
      switchTab("drivers");
    });
  }

  const updatePillBtn = document.getElementById("update-pill");
  if (updatePillBtn) {
    updatePillBtn.addEventListener("click", () => {
      switchTab("about");
      startUpdateCheck();
    });
  }

  document.getElementById("btn-copy-qr").addEventListener("click", () => {
    postToHost({ type: "copy_pairing_json" });
  });
  const btnRepairService = document.getElementById("btn-repair-service");
  if (btnRepairService) {
    btnRepairService.addEventListener("click", () => {
      if (!btnRepairService.hidden) postToHost({ type: "repair_service" });
    });
  }
  const btnTaskRepairService = document.getElementById("btn-task-repair-service");
  if (btnTaskRepairService) {
    btnTaskRepairService.addEventListener("click", () => {
      if (!btnTaskRepairService.hidden) postToHost({ type: "repair_service" });
    });
  }
  const btnRotateToken = document.getElementById("btn-rotate-token");
  if (btnRotateToken) {
    btnRotateToken.addEventListener("click", () => {
      postToHost({ type: "rotate_pairing_token" });
    });
  }
  const btnRefreshExpiredQr = document.getElementById("btn-refresh-expired-qr");
  if (btnRefreshExpiredQr) {
    btnRefreshExpiredQr.addEventListener("click", () => {
      postToHost({ type: "rotate_pairing_token" });
    });
  }
  const btnRevealQr = document.getElementById("btn-reveal-qr");
  if (btnRevealQr) {
    btnRevealQr.addEventListener("click", () => {
      qrRevealed = true;
      armQrAutoShield();
      if (currentState) renderState(currentState);
    });
  }
  const btnHideQr = document.getElementById("btn-hide-qr");
  if (btnHideQr) {
    btnHideQr.addEventListener("click", () => {
      qrRevealed = false;
      clearTimeout(qrAutoShieldTimer);
      if (currentState) renderState(currentState);
    });
  }
  const btnToggleTvCode = document.getElementById("btn-toggle-tv-code");
  if (btnToggleTvCode) {
    btnToggleTvCode.addEventListener("click", () => {
      if (btnToggleTvCode.disabled) return;
      tvCodeRevealed = !tvCodeRevealed;
      clearTimeout(tvCodeAutoMaskTimer);
      if (tvCodeRevealed) {
        tvCodeAutoMaskTimer = setTimeout(() => {
          tvCodeRevealed = false;
          if (currentState) renderState(currentState);
        }, 180000);
      }
      if (currentState) renderState(currentState);
    });
  }
  const btnRevokeAll = document.getElementById("btn-revoke-all");
  const btnRevokeCancel = document.getElementById("btn-revoke-cancel");
  if (btnRevokeCancel) {
    btnRevokeCancel.addEventListener("click", () => {
      disarmRevoke(isZh());
    });
  }
  if (btnRevokeAll) {
    btnRevokeAll.addEventListener("click", () => {
      const zh = isZh();
      if (!revokeArmed) {
        revokeArmed = true;
        btnRevokeAll.textContent = zh ? "再次点击确认撤销" : "Click again to confirm";
        if (btnRevokeCancel) btnRevokeCancel.hidden = false;
        clearTimeout(revokeArmTimer);
        revokeArmTimer = setTimeout(() => {
          disarmRevoke(isZh());
        }, 4000);
        return;
      }
      disarmRevoke(zh);
      postToHost({ type: "revoke_all_authorized_peers" });
    });
  }
  const btnViewerPaste = document.getElementById("btn-viewer-paste-connect");
  if (btnViewerPaste) {
    btnViewerPaste.addEventListener("click", () => {
      postToHost({ type: "viewer_paste_pairing_and_connect" });
    });
  }
  const btnViewerOpenWin = document.getElementById("btn-viewer-open-win");
  if (btnViewerOpenWin) {
    btnViewerOpenWin.addEventListener("click", () => {
      postToHost({ type: "viewer_open_window" });
    });
  }
  const btnViewerToggleManual = document.getElementById("btn-viewer-toggle-manual");
  if (btnViewerToggleManual) {
    btnViewerToggleManual.addEventListener("click", () => {
      const card = document.getElementById("viewer-manual-card");
      if (!card) return;
      if (!card.hidden && editingSavedHostId === null) {
        closeViewerManualCard();
        return;
      }
      editingSavedHostId = null;
      document.getElementById("v-name").value = "";
      document.getElementById("v-addr").value = "";
      document.getElementById("v-token").value = "";
      document.getElementById("v-p2p").value = "";
      document.getElementById("v-mode").value = "auto";
      openViewerManualCard(false);
    });
  }
  const btnViewerCancelManual = document.getElementById("btn-viewer-cancel-manual");
  if (btnViewerCancelManual) {
    btnViewerCancelManual.addEventListener("click", () => {
      closeViewerManualCard();
    });
  }
  function submitManualViewerForm(connectNow) {
    const address = document.getElementById("v-addr").value.trim();
    const p2pEndpointId = document.getElementById("v-p2p").value.trim();
    if (!address && !p2pEndpointId) {
      showToast(
        isZh()
          ? "请填写主机地址 (IP:端口) 或 P2P Endpoint ID"
          : "Enter a host address (IP:Port) or P2P Endpoint ID",
        true
      );
      const addrEl = document.getElementById("v-addr");
      if (addrEl && typeof addrEl.focus === "function") addrEl.focus();
      return;
    }
    const payload = {
      type: "viewer_save_manual",
      id: editingSavedHostId,
      name: document.getElementById("v-name").value.trim(),
      address,
      pairing_token: document.getElementById("v-token").value.trim(),
      p2p_endpoint_id: p2pEndpointId,
      display_mode: document.getElementById("v-mode").value || "auto",
      connect_now: connectNow,
    };
    closeViewerManualCard();
    postToHost(payload);
  }
  const btnViewerSaveOnly = document.getElementById("btn-viewer-save-only");
  if (btnViewerSaveOnly) {
    btnViewerSaveOnly.addEventListener("click", () => submitManualViewerForm(false));
  }
  const btnViewerSaveConnect = document.getElementById("btn-viewer-save-connect");
  if (btnViewerSaveConnect) {
    btnViewerSaveConnect.addEventListener("click", () => submitManualViewerForm(true));
  }
  const btnReturnWindows = document.getElementById("btn-return-windows");
  if (btnReturnWindows) {
    btnReturnWindows.addEventListener("click", () => {
      postToHost({ type: "return_all_windows" });
    });
  }
  const btnDisconnect = document.getElementById("btn-disconnect-session");
  if (btnDisconnect) {
    btnDisconnect.addEventListener("click", () => {
      postToHost({ type: "disconnect_session" });
    });
  }
  document.getElementById("btn-refresh-display").addEventListener("click", () => {
    requestVddRefresh();
  });
  const btnRefreshUsb = document.getElementById("btn-refresh-usb");
  if (btnRefreshUsb) {
    btnRefreshUsb.addEventListener("click", () => {
      postToHost({ type: "refresh_usb" });
    });
  }
  const btnAdbGuide = document.getElementById("btn-adb-guide");
  if (btnAdbGuide) {
    btnAdbGuide.addEventListener("click", () => {
      postToHost({ type: "open_external_url", url: ADB_PLATFORM_TOOLS_URL });
    });
  }
  const btnTaskAdbInstall = document.getElementById("btn-task-adb-install");
  if (btnTaskAdbInstall) {
    btnTaskAdbInstall.addEventListener("click", () => {
      postToHost({ type: "open_external_url", url: ADB_PLATFORM_TOOLS_URL });
    });
  }
  function openVddGuideAndArmRecheck() {
    const url = resolveSafeVddGuideUrl(currentState && currentState.virtual_display_guide_url);
    vddGuidePendingRecheck = true;
    postToHost({ type: "open_external_url", url });
  }
  document.getElementById("btn-vdd-guide").addEventListener("click", openVddGuideAndArmRecheck);
  const btnTaskVddInstall = document.getElementById("btn-task-vdd-install");
  if (btnTaskVddInstall) {
    btnTaskVddInstall.addEventListener("click", openVddGuideAndArmRecheck);
  }
  function handleGuideReturnFocus() {
    if (!vddGuidePendingRecheck) return;
    vddGuidePendingRecheck = false;
    requestVddRefresh();
  }
  if (typeof window.addEventListener === "function") {
    window.addEventListener("focus", handleGuideReturnFocus);
  }
  if (typeof document.addEventListener === "function") {
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) handleGuideReturnFocus();
    });
  }
  const btnRefreshVigem = document.getElementById("btn-refresh-vigem");
  if (btnRefreshVigem) {
    btnRefreshVigem.addEventListener("click", () => {
      postToHost({ type: "request_state" });
    });
  }
  function openVigemDownloadUrl() {
    const url = (currentState && currentState.vigem_download_url)
      || "https://github.com/nefarius/ViGEmBus/releases/latest";
    postToHost({ type: "open_external_url", url });
  }
  const btnVigemDownload = document.getElementById("btn-vigem-download");
  if (btnVigemDownload) {
    btnVigemDownload.addEventListener("click", openVigemDownloadUrl);
  }
  const btnTaskVigemInstall = document.getElementById("btn-task-vigem-install");
  if (btnTaskVigemInstall) {
    btnTaskVigemInstall.addEventListener("click", openVigemDownloadUrl);
  }
  // Auto-save toggle switches and selects immediately so preferences never silently reset (Issue #19).
  [
    "opt-launch",
    "opt-clipboard",
    "opt-vdd",
    "opt-auto-detach-vdd",
    "opt-virtual-display-as-primary",
    "opt-auto-update",
    "opt-audio",
    "opt-p2p",
    "opt-lang",
    "opt-channel",
  ].forEach((id) => {
    const el = document.getElementById(id);
    if (el) {
      el.addEventListener("change", () => {
        if (id === "opt-channel") {
          lastUpdateOutcome = null;
          const livePhase = currentState?.update_status?.phase || "idle";
          if (!updateCheckInFlight && livePhase === "idle") {
            const btnInstall = document.getElementById("btn-install-update");
            if (btnInstall) btnInstall.hidden = true;
            syncInstallUpdateButtonCopy(isZh());
            const statusEl = document.getElementById("update-status");
            if (statusEl) {
              statusEl.className = "update-status";
              statusEl.textContent = isZh()
                ? "更新通道已切换，点击「立即检查更新」获取该通道最新版本。"
                : "Update channel changed. Click Check for Updates to check this channel.";
            }
          }
        }
        editedSettings.set(id, ++settingsRevision);
        saveSettings();
      });
    }
  });

  // Validated auto-save on blur and Enter for custom relay URL and QUIC listen port.
  [
    { id: "opt-relay", errorId: "opt-relay-error" },
    { id: "opt-port", errorId: "opt-port-error" },
  ].forEach(({ id, errorId }) => {
    const el = document.getElementById(id);
    if (!el) return;
    el.addEventListener("input", () => {
      editedSettings.set(id, ++settingsRevision);
      showSettingsSaveStatus("clear");
      setFieldValidationError(id, errorId, "");
    });
    el.addEventListener("blur", () => {
      commitTextSetting(id);
    });
    el.addEventListener("keydown", (ev) => {
      if (ev && ev.key === "Enter") {
        if (typeof ev.preventDefault === "function") ev.preventDefault();
        commitTextSetting(id);
      }
    });
  });
  const btnExportDiagnostics = document.getElementById("btn-export-diagnostics");
  if (btnExportDiagnostics) {
    btnExportDiagnostics.addEventListener("click", () => {
      postToHost({ type: "export_diagnostics_log" });
    });
  }
  document.getElementById("btn-check-updates").addEventListener("click", () => {
    startUpdateCheck();
  });
  const btnInstallUpdate = document.getElementById("btn-install-update");
  if (btnInstallUpdate) {
    btnInstallUpdate.addEventListener("click", () => {
      postToHost({ type: "install_update" });
    });
  }

  if (window.chrome && window.chrome.webview) {
    window.chrome.webview.addEventListener("message", (ev) => {
      const msg = ev.data;
      if (!msg || typeof msg !== "object") return;
      if (msg.type === "state_snapshot") {
        renderState(msg);
      } else if (msg.type === "config_save_result") {
        finishSettingsSave(msg);
      } else if (msg.type === "switch_tab" && msg.tab) {
        switchTab(msg.tab);
      } else if (msg.type === "update_result") {
        renderUpdateOutcome(msg.outcome);
      } else if (msg.type === "toast") {
        showToast(msg.message, msg.is_error);
      }
    });
  }

  postToHost({ type: "request_state" });
})();
