(() => {
  "use strict";

  let currentState = null;
  let toastTimer = null;
  let hydrated = false;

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
      b.classList.toggle("active", b.getAttribute("data-tab") === target);
    });
    document.querySelectorAll(".panel").forEach((p) => {
      p.hidden = p.id !== `panel-${target}`;
    });
  }

  function humanizeDriverLabel(raw, zh) {
    if (!raw || raw === "None (Mirror Mode)") {
      return zh ? "未安装（镜像屏幕）" : "Not Installed (Mirror)";
    }
    if (raw === "Indirect Display (IddCx)") {
      return zh ? "虚拟显示器驱动" : "Virtual Display Driver";
    }
    return raw;
  }

  function isZh() {
    return !currentState || !currentState.config || currentState.config.language !== "en";
  }

  function applyLocale() {
    const zh = isZh();
    document.querySelectorAll("[data-zh]").forEach((el) => {
      const txt = zh ? el.getAttribute("data-zh") : el.getAttribute("data-en");
      if (txt !== null) {
        el.textContent = txt;
      }
    });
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

  function renderState(s) {
    currentState = s;
    applyLocale();
    markHydrated();
    const zh = isZh();

    const verMeta = document.getElementById("version-meta");
    if (verMeta) verMeta.textContent = `v${s.version} · MIT`;
    const verPill = document.getElementById("about-version-pill");
    if (verPill) verPill.textContent = `v${s.version}`;

    const hostBadge = document.getElementById("host-name-badge");
    if (hostBadge) hostBadge.textContent = s.host_name || "Windows PC";

    const qrBox = document.getElementById("qr-container");
    if (qrBox && s.qr_svg) {
      qrBox.innerHTML = s.qr_svg;
    }

    const kvLan = document.getElementById("kv-lan");
    if (kvLan) kvLan.textContent = s.lan_ip || (zh ? "未检测到" : "Not detected");
    const kvTs = document.getElementById("kv-ts");
    if (kvTs) kvTs.textContent = s.tailscale_ip || (zh ? "未启用" : "Unavailable");
    const kvPort = document.getElementById("kv-port");
    if (kvPort) kvPort.textContent = String(s.config.port);
    const kvFp = document.getElementById("kv-fp");
    if (kvFp) kvFp.textContent = s.fingerprint ? `${s.fingerprint.slice(0, 16)}…` : "--";
    const kvTokenRow = document.getElementById("kv-token-row");
    const kvToken = document.getElementById("kv-token");
    if (kvTokenRow && kvToken) {
      if (s.pairing_token) {
        kvTokenRow.hidden = false;
        kvToken.textContent = s.pairing_token;
      } else {
        kvTokenRow.hidden = true;
      }
    }
    const btnRotateToken = document.getElementById("btn-rotate-token");
    if (btnRotateToken) {
      btnRotateToken.hidden = !s.can_rotate_pairing_token;
    }

    const pill = document.getElementById("status-pill");
    const pillText = document.getElementById("status-pill-text");
    const rttBadge = document.getElementById("live-rtt-badge");
    const sessionActions = document.getElementById("session-actions");
    const isConnected = !!(s.session && s.session.connected);
    if (isConnected) {
      pill.className = "status-pill green";
      pillText.textContent = zh
        ? `已连接 · ${s.session.client_name || "Android"}`
        : `Connected · ${s.session.client_name || "Android"}`;
      if (rttBadge) rttBadge.textContent = `${s.session.rtt_ms || 1} ms`;
    } else {
      pill.className = "status-pill neutral";
      pillText.textContent = zh ? "等待连接" : "Ready to Pair";
      if (rttBadge) rttBadge.textContent = "-- ms";
    }
    if (sessionActions) {
      sessionActions.hidden = !(isConnected && s.session_controls_available);
    }

    const updatePill = document.getElementById("update-pill");
    const updatePillText = document.getElementById("update-pill-text");
    const navUpdateBadge = document.getElementById("nav-update-badge");
    const availVer = s.update_available_version || "";
    if (updatePill && updatePillText) {
      if (availVer) {
        updatePill.hidden = false;
        updatePillText.textContent = zh
          ? `发现新版本 v${availVer}`
          : `Update v${availVer} Available`;
      } else {
        updatePill.hidden = true;
      }
    }
    if (navUpdateBadge) {
      navUpdateBadge.hidden = !availVer;
      if (availVer) {
        navUpdateBadge.textContent = `v${availVer}`;
      }
    }

    const svcPill = document.getElementById("service-mode-pill");
    if (svcPill) {
      if (s.service_mode_active) {
        svcPill.className = "service-meta active";
        svcPill.textContent = zh
          ? "后台服务模式 · 支持锁屏与 UAC 解锁"
          : "Background Service · Lock & UAC Ready";
      } else {
        svcPill.className = "service-meta";
        svcPill.textContent = zh ? "桌面模式" : "Desktop Mode";
      }
    }

    const vddBadge = document.getElementById("vdd-badge");
    const dispName = document.getElementById("display-name");
    const dispRes = document.getElementById("display-res");
    const dispDriver = document.getElementById("display-driver");
    const vddHint = document.getElementById("vdd-hint");
    const rawDriverLabel = s.vdd_driver || "None (Mirror Mode)";
    const hasDriver = rawDriverLabel !== "None (Mirror Mode)";
    const driverLabel = humanizeDriverLabel(rawDriverLabel, zh);
    if (dispDriver) {
      dispDriver.textContent = driverLabel;
      dispDriver.className = hasDriver ? "badge green" : "badge subtle";
    }
    if (s.display) {
      if (dispName) dispName.textContent = s.display.active_monitor_name;
      if (dispRes) dispRes.textContent = `${s.display.width} × ${s.display.height} · ${s.display.scale}×`;
      if (s.display.has_virtual_display) {
        if (vddBadge) {
          vddBadge.className = "badge green";
          vddBadge.textContent = zh
            ? `虚拟显示器 · ${driverLabel}`
            : `Virtual Display · ${driverLabel}`;
        }
        if (vddHint) {
          vddHint.textContent = zh
            ? `已启用 ${driverLabel} 独立画布，Android 连接后会自动匹配分辨率并跟随横竖屏切换。`
            : `${driverLabel} isolated canvas is active; Android automatically matches resolution and orientation.`;
        }
      } else {
        const isRdpAdapter = /remote display|rdp/i.test(s.display.active_monitor_name || "");
        if (vddBadge) {
          vddBadge.className = hasDriver ? "badge green" : "badge amber";
          vddBadge.textContent = hasDriver
            ? (zh ? `已安装 · ${driverLabel}` : `Installed · ${driverLabel}`)
            : (zh ? "物理显示器" : "Physical Monitor");
        }
        if (vddHint) {
          vddHint.textContent = hasDriver
            ? (isRdpAdapter
              ? (zh
                ? `已检测到 ${driverLabel}。当前处于 Windows 远程桌面 (RDP) 会话，暂用镜像画面；退出 RDP 后将自动启用独立虚拟副屏。`
                : `${driverLabel} is installed. Windows RDP temporarily hides console virtual displays; disconnect RDP to enable the isolated virtual canvas.`)
              : (zh
                ? `已检测到 ${driverLabel}，连接 Android 后将按偏好自动启用独立虚拟副屏。`
                : `${driverLabel} is installed and ready to activate an isolated virtual display upon connection.`))
            : (zh
              ? "当前直接串流你的主物理显示器。安装虚拟显示器驱动后，可为手机和平板提供独立分辨率与横竖屏画布。"
              : "Streaming your active physical monitor. Install a virtual display driver for a dedicated phone/tablet canvas with automatic resolution and rotation.");
        }
      }
    }

    if (s.config) {
      document.getElementById("opt-launch").checked = !!s.config.launch_at_login;
      document.getElementById("opt-clipboard").checked = !!s.config.clipboard_sync;
      document.getElementById("opt-vdd").checked = !!s.config.prefer_virtual_display;
      document.getElementById("opt-audio").checked = !!s.config.audio_enabled;
      document.getElementById("opt-p2p").checked = !!s.config.p2p_enabled;
      document.getElementById("opt-relay").value = s.config.custom_relay_url || "";
      document.getElementById("opt-port").value = String(s.config.port || 47890);
      document.getElementById("opt-lang").value = s.config.language || "zh-Hans";
      document.getElementById("opt-channel").value = s.config.update_channel || "stable";
    }
  }

  function renderUpdateOutcome(outcome) {
    const el = document.getElementById("update-status");
    const btnInstall = document.getElementById("btn-install-update");
    if (!el || !outcome) return;
    const zh = isZh();
    if (outcome.kind === "available" && outcome.manifest) {
      el.textContent = zh
        ? `发现新版本 Vela v${outcome.manifest.version}（Ed25519 + SHA-256 校验就绪）`
        : `Vela v${outcome.manifest.version} is available (Ed25519 + SHA-256 ready)`;
      if (btnInstall) btnInstall.hidden = false;
    } else if (outcome.kind === "up_to_date") {
      el.textContent = zh
        ? `当前已是最新版本 (v${outcome.current})`
        : `Vela is up to date (v${outcome.current})`;
      if (btnInstall) btnInstall.hidden = true;
    } else {
      el.textContent = zh
        ? `检查更新失败：${outcome.message || "网络错误"}`
        : `Update check failed: ${outcome.message || "Network error"}`;
      if (btnInstall) btnInstall.hidden = true;
    }
  }

  function collectConfig() {
    const port = parseInt(document.getElementById("opt-port").value, 10) || 47890;
    return {
      port: Math.min(65535, Math.max(1024, port)),
      launch_at_login: document.getElementById("opt-launch").checked,
      clipboard_sync: document.getElementById("opt-clipboard").checked,
      p2p_enabled: document.getElementById("opt-p2p").checked,
      custom_relay_url: document.getElementById("opt-relay").value.trim(),
      prefer_virtual_display: document.getElementById("opt-vdd").checked,
      update_channel: document.getElementById("opt-channel").value || "stable",
      audio_enabled: document.getElementById("opt-audio").checked,
      language: document.getElementById("opt-lang").value || "zh-Hans",
    };
  }

  // Tab navigation
  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => {
      switchTab(btn.getAttribute("data-tab"));
    });
  });

  const updatePillBtn = document.getElementById("update-pill");
  if (updatePillBtn) {
    updatePillBtn.addEventListener("click", () => {
      switchTab("about");
      postToHost({ type: "check_updates" });
    });
  }

  document.getElementById("btn-copy-qr").addEventListener("click", () => {
    postToHost({ type: "copy_pairing_json" });
  });
  const btnRotateToken = document.getElementById("btn-rotate-token");
  if (btnRotateToken) {
    btnRotateToken.addEventListener("click", () => {
      postToHost({ type: "rotate_pairing_token" });
    });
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
    postToHost({ type: "refresh_displays" });
  });
  document.getElementById("btn-vdd-guide").addEventListener("click", () => {
    const url = (currentState && currentState.virtual_display_guide_url)
      || "https://github.com/VirtualDrivers/Virtual-Display-Driver";
    postToHost({ type: "open_external_url", url });
  });
  document.getElementById("btn-save-config").addEventListener("click", () => {
    postToHost({ type: "save_config", config: collectConfig() });
  });
  document.getElementById("btn-check-updates").addEventListener("click", () => {
    postToHost({ type: "save_config", config: collectConfig() });
    postToHost({ type: "check_updates" });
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
      } else if (msg.type === "update_result") {
        renderUpdateOutcome(msg.outcome);
      } else if (msg.type === "toast") {
        showToast(msg.message, msg.is_error);
      }
    });
  }

  postToHost({ type: "request_state" });
})();
