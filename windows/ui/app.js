(() => {
  "use strict";

  let currentState = null;
  let toastTimer = null;
  let hydrated = false;
  let qrRevealed = false;
  let qrAutoShieldTimer = null;
  let lastAuthorizedPeerCount = 0;
  let revokeArmTimer = null;
  let revokeArmed = false;
  let editingSavedHostId = null;

  function armQrAutoShield() {
    clearTimeout(qrAutoShieldTimer);
    qrAutoShieldTimer = setTimeout(() => {
      qrRevealed = false;
      if (currentState) renderState(currentState);
    }, 180000); // Re-shield QR after 3 minutes automatically
  }

  function formatHostOsBadge(os) {
    const low = (os || "").toLowerCase();
    if (low === "windows") return "Windows";
    if (low === "macos") return "macOS";
    return "PC";
  }

  function formatSavedSubtitle(h) {
    const parts = [];
    if (h.lan_ip) parts.push(`${h.lan_ip}:${h.port || 47890}`);
    else if (h.tailscale_ip) parts.push(`${h.tailscale_ip}:${h.port || 47890}`);
    if (h.p2p_endpoint_id) parts.push("P2P");
    if (h.fingerprint) parts.push(h.fingerprint.slice(0, 8));
    return parts.join(" · ") || "--";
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

    // QR Privacy Shield: once >= 1 device has paired, auto-shield the QR & plaintext pairing_token
    // so casual screenshots shared to group chats never expose live credentials.
    const peerCount = Number(s.authorized_peer_count || 0);
    if (peerCount > lastAuthorizedPeerCount) {
      qrRevealed = false;
      clearTimeout(qrAutoShieldTimer);
    }
    lastAuthorizedPeerCount = peerCount;
    const isShielded = peerCount > 0 && !qrRevealed;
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
    if (btnHideQr) btnHideQr.hidden = !(peerCount > 0 && qrRevealed);

    const kvPeerCount = document.getElementById("kv-peer-count");
    if (kvPeerCount) {
      kvPeerCount.textContent = zh ? `${peerCount} 台` : `${peerCount}`;
      kvPeerCount.className = peerCount > 0 ? "badge green" : "badge subtle";
    }
    const btnRevokeAll = document.getElementById("btn-revoke-all");
    if (btnRevokeAll) {
      btnRevokeAll.hidden = !(s.can_revoke_authorized_peers && peerCount > 0);
      if (!revokeArmed) {
        btnRevokeAll.textContent = zh ? "撤销全部授权" : "Revoke All";
      }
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
        kvToken.textContent = isShielded ? "••••••••••••••••" : s.pairing_token;
      } else {
        kvTokenRow.hidden = true;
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
        const osBadge = document.createElement("span");
        osBadge.className = "badge subtle";
        osBadge.textContent = formatHostOsBadge(slot.host_os);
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
        titleRow.append(nameEl, osBadge, stateBadge);

        const sub = document.createElement("div");
        sub.className = "viewer-host-sub";
        if (slot.is_disconnected) {
          sub.textContent = slot.status_text || (
            slot.disconnect_kind === "pairing_rejected"
              ? (zh ? "配对码无效或已过期，请重新配对" : "Pairing token rejected or expired; please re-pair")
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
          btnSwitch.textContent = slot.is_active ? (zh ? "切回窗口" : "Focus") : (zh ? "切换到此主机" : "Switch");
        }
        btnSwitch.addEventListener("click", () => {
          postToHost({ type: "viewer_switch_slot", slot_id: slot.id });
        });
        const btnDisc = document.createElement("button");
        btnDisc.type = "button";
        btnDisc.className = "btn danger btn-xs";
        btnDisc.textContent = slot.is_disconnected
          ? (zh ? "移除" : "Remove")
          : (zh ? "断开" : "End");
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
        const osEl = document.createElement("span");
        osEl.className = "badge subtle";
        osEl.textContent = formatHostOsBadge(host.host_os);
        titleRow.append(nameEl, osEl);
        const subEl = document.createElement("div");
        subEl.className = "viewer-host-sub";
        subEl.textContent = formatSavedSubtitle(host);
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
          document.getElementById("v-addr").value = addrs.join(", ");
          document.getElementById("v-token").value = host.pairing_token || "";
          document.getElementById("v-p2p").value = host.p2p_endpoint_id || "";
          document.getElementById("v-mode").value = host.display_mode || "auto";
          const manualCard = document.getElementById("viewer-manual-card");
          if (manualCard) manualCard.hidden = false;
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
        nameEl.textContent = d.name || d.lan_ip;
        const osEl = document.createElement("span");
        osEl.className = "badge subtle";
        osEl.textContent = formatHostOsBadge(d.host_os);
        titleRow.append(nameEl, osEl);
        const subEl = document.createElement("div");
        subEl.className = "viewer-host-sub";
        subEl.textContent = `${d.lan_ip || d.tailscale_ip}:${d.port || 47890}`;
        left.append(titleRow, subEl);

        const btnConn = document.createElement("button");
        btnConn.type = "button";
        btnConn.className = "btn secondary btn-xs";
        btnConn.textContent = zh ? "连接" : "Connect";
        btnConn.addEventListener("click", () => {
          postToHost({
            type: "viewer_connect_discovered",
            name: d.name || d.lan_ip || "Remote PC",
            host_os: d.host_os || "unknown",
            lan_ip: d.lan_ip || "",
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
  const btnRevokeAll = document.getElementById("btn-revoke-all");
  if (btnRevokeAll) {
    btnRevokeAll.addEventListener("click", () => {
      const zh = isZh();
      if (!revokeArmed) {
        revokeArmed = true;
        btnRevokeAll.textContent = zh ? "再次点击确认撤销" : "Click again to confirm";
        clearTimeout(revokeArmTimer);
        revokeArmTimer = setTimeout(() => {
          revokeArmed = false;
          if (currentState) renderState(currentState);
        }, 4000);
        return;
      }
      revokeArmed = false;
      clearTimeout(revokeArmTimer);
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
      if (card) {
        card.hidden = !card.hidden;
        if (card.hidden) editingSavedHostId = null;
      }
    });
  }
  function submitManualViewerForm(connectNow) {
    const payload = {
      type: "viewer_save_manual",
      id: editingSavedHostId,
      name: document.getElementById("v-name").value.trim(),
      address: document.getElementById("v-addr").value.trim(),
      pairing_token: document.getElementById("v-token").value.trim(),
      p2p_endpoint_id: document.getElementById("v-p2p").value.trim(),
      display_mode: document.getElementById("v-mode").value || "auto",
      connect_now: connectNow,
    };
    editingSavedHostId = null;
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
