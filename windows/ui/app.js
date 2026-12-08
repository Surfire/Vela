(() => {
  "use strict";

  let currentState = null;
  let toastTimer = null;

  function postToHost(payload) {
    if (window.chrome && window.chrome.webview) {
      window.chrome.webview.postMessage(payload);
    }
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

    const pill = document.getElementById("status-pill");
    const pillText = document.getElementById("status-pill-text");
    const rttBadge = document.getElementById("live-rtt-badge");
    if (s.session && s.session.connected) {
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

    const svcPill = document.getElementById("service-mode-pill");
    if (svcPill) {
      if (s.service_mode_active) {
        svcPill.className = "service-meta active";
        svcPill.textContent = zh ? "SYSTEM 服务模式 · 支持锁屏/UAC" : "SYSTEM Service · Lock & UAC Ready";
      } else {
        svcPill.className = "service-meta";
        svcPill.textContent = zh ? "用户模式" : "User Mode";
      }
    }

    const vddBadge = document.getElementById("vdd-badge");
    const dispName = document.getElementById("display-name");
    const dispRes = document.getElementById("display-res");
    const dispDriver = document.getElementById("display-driver");
    const vddHint = document.getElementById("vdd-hint");
    const driverLabel = s.vdd_driver || "None (Mirror Mode)";
    const hasDriver = driverLabel !== "None (Mirror Mode)";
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
            ? `已检测到 ${driverLabel} 虚拟显示器驱动，Android 端将使用独立手机/平板画布并自动同步分辨率与横竖屏。`
            : `${driverLabel} virtual display detected; Android streams an isolated canvas with dynamic resolution and orientation.`;
        }
      } else {
        if (vddBadge) {
          vddBadge.className = "badge amber";
          vddBadge.textContent = zh ? "物理显示器" : "Physical Monitor";
        }
        if (vddHint) {
          vddHint.textContent = hasDriver
            ? (zh
              ? `已检测到 ${driverLabel} 驱动，但当前未附加虚拟屏幕；将无缝镜像主物理显示器。`
              : `${driverLabel} driver detected, but no virtual display is currently attached; mirroring active physical monitor.`)
            : (zh
              ? "未检测到虚拟显示器驱动，当前将无缝串流主物理显示器。安装开源 IddCx 虚拟显示器驱动即可获得独立手机画布。"
              : "No virtual display driver detected; streaming your active physical monitor seamlessly. Install an open-source IddCx virtual display driver for a dedicated phone canvas.");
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
    if (!el || !outcome) return;
    const zh = isZh();
    if (outcome.kind === "available" && outcome.manifest) {
      el.textContent = zh
        ? `发现新版本 Vela v${outcome.manifest.version}（SHA-256 已校验）`
        : `Vela v${outcome.manifest.version} is available (SHA-256 verified)`;
    } else if (outcome.kind === "up_to_date") {
      el.textContent = zh
        ? `当前已是最新版本 (v${outcome.current})`
        : `Vela is up to date (v${outcome.current})`;
    } else {
      el.textContent = zh
        ? `检查更新失败：${outcome.message || "网络错误"}`
        : `Update check failed: ${outcome.message || "Network error"}`;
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
      const target = btn.getAttribute("data-tab");
      document.querySelectorAll(".nav-item").forEach((b) => b.classList.toggle("active", b === btn));
      document.querySelectorAll(".panel").forEach((p) => {
        p.hidden = p.id !== `panel-${target}`;
      });
    });
  });

  document.getElementById("btn-copy-qr").addEventListener("click", () => {
    postToHost({ type: "copy_pairing_json" });
  });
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
