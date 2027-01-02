#!/usr/bin/env node
/**
 * Zero-dependency Node ESM contract test for Windows WebView2 UI (`windows/ui/app.js` + `windows/ui/index.html`).
 *
 * Parses real elements/attributes from `windows/ui/index.html`, runs the real `windows/ui/app.js`
 * inside `node:vm` with a minimal DOM + `window.chrome.webview` bridge, and locks down:
 *   1. Clicking "Check for Updates" posts EXACTLY ONE `{ type: "check_updates", channel }` and
 *      ZERO `save_config` messages (#28), immediately disabling the button with checking feedback.
 *   2. Delivering `update_result` (`available`, `up_to_date`, `error`) re-enables the button and
 *      renders the final outcome cleanly without leaving stale checking state.
 *   3. Changing a settings checkbox/select posts `{ type: "save_config", config }`, and incoming
 *      periodic `state_snapshot` updates NEVER clobber the active `document.activeElement` (#19).
 *   4. Rendering host status with RC version + build (`0.7.4-rc.2`, build `35`) preserves the
 *      FULL `-rc.2` suffix and build number in both `#version-meta` and `#about-version-pill` (#28).
 */

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const repoRoot = path.resolve(__dirname, "..");

const indexHtmlPath = path.join(repoRoot, "windows", "ui", "index.html");
const appJsPath = path.join(repoRoot, "windows", "ui", "app.js");

const indexHtml = fs.readFileSync(indexHtmlPath, "utf8");
const appJsSource = fs.readFileSync(appJsPath, "utf8");

class ClassList {
  constructor(owner) {
    this._owner = owner;
    this._set = new Set();
  }

  _syncFromString(str) {
    this._set.clear();
    for (const token of String(str || "").trim().split(/\s+/)) {
      if (token) this._set.add(token);
    }
  }

  add(...tokens) {
    for (const t of tokens) {
      if (t) this._set.add(t);
    }
  }

  remove(...tokens) {
    for (const t of tokens) {
      this._set.delete(t);
    }
  }

  toggle(token, force) {
    if (force === undefined) {
      if (this._set.has(token)) {
        this._set.delete(token);
        return false;
      }
      this._set.add(token);
      return true;
    }
    if (force) {
      this._set.add(token);
      return true;
    }
    this._set.delete(token);
    return false;
  }

  contains(token) {
    return this._set.has(token);
  }

  toString() {
    return Array.from(this._set).join(" ");
  }
}

class MockElement {
  constructor(tagName, attrs = {}) {
    this.tagName = tagName.toUpperCase();
    this._attrs = new Map();
    this._listeners = new Map();
    this.children = [];
    this.classList = new ClassList(this);
    this.textContent = "";
    this.innerHTML = "";
    this.hidden = false;
    this.disabled = false;
    this.checked = false;
    this.open = false;
    this.value = "";
    this.type = "";
    this.id = "";

    for (const [k, v] of Object.entries(attrs)) {
      const key = k.toLowerCase();
      this._attrs.set(key, v);
      if (key === "id") this.id = v;
      else if (key === "class") this.classList._syncFromString(v);
      else if (key === "hidden") this.hidden = true;
      else if (key === "disabled") this.disabled = true;
      else if (key === "checked") this.checked = true;
      else if (key === "open") this.open = true;
      else if (key === "value") this.value = v;
      else if (key === "type") this.type = v;
    }
  }

  get className() {
    return this.classList.toString();
  }

  set className(val) {
    this.classList._syncFromString(val);
    this._attrs.set("class", this.classList.toString());
  }

  getAttribute(name) {
    const key = String(name).toLowerCase();
    if (key === "class") return this.className;
    return this._attrs.has(key) ? this._attrs.get(key) : null;
  }

  setAttribute(name, value) {
    const key = String(name).toLowerCase();
    const str = String(value);
    this._attrs.set(key, str);
    if (key === "id") this.id = str;
    else if (key === "class") this.classList._syncFromString(str);
  }

  addEventListener(eventName, handler) {
    if (!this._listeners.has(eventName)) {
      this._listeners.set(eventName, []);
    }
    this._listeners.get(eventName).push(handler);
  }

  dispatchEvent(eventName, eventObj = {}) {
    const handlers = this._listeners.get(eventName) || [];
    for (const fn of handlers) {
      fn({ type: eventName, target: this, ...eventObj });
    }
  }

  click() {
    if (this.disabled) return;
    this.dispatchEvent("click");
  }

  replaceChildren(...nodes) {
    this.children = [...nodes];
  }

  append(...nodes) {
    this.children.push(...nodes);
  }

  appendChild(node) {
    this.children.push(node);
    return node;
  }
}

function decodeHtmlEntities(str) {
  return String(str)
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");
}

function parseAttributes(attrText) {
  const attrs = {};
  const attrRe = /([A-Za-z_:][A-Za-z0-9_.:-]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
  let match;
  while ((match = attrRe.exec(attrText)) !== null) {
    const name = match[1];
    const value = match[2] ?? match[3] ?? match[4] ?? "";
    attrs[name] = decodeHtmlEntities(value);
  }
  return attrs;
}

function parseHtmlElements(html) {
  const withoutComments = html.replace(/<!--[\s\S]*?-->/g, "");
  const elements = [];
  const byId = new Map();
  let bodyEl = new MockElement("body");
  let activeSelect = null;

  const tagRe = /<(\/?)([A-Za-z][A-Za-z0-9-]*)((?:\s+[^<>]*?)?)\s*(\/?)>/g;
  let match;
  while ((match = tagRe.exec(withoutComments)) !== null) {
    const isClosing = match[1] === "/";
    const tag = match[2].toLowerCase();
    const attrText = match[3] || "";

    if (isClosing) {
      if (tag === "select") activeSelect = null;
      continue;
    }

    const attrs = parseAttributes(attrText);
    const el = new MockElement(tag, attrs);

    if (tag === "body") {
      bodyEl = el;
    }
    if (tag === "select") {
      activeSelect = el;
    } else if (tag === "option" && activeSelect && activeSelect.value === "") {
      activeSelect.value = el.value;
    }

    elements.push(el);
    if (el.id) {
      byId.set(el.id, el);
    }
  }

  return { bodyEl, elements, byId };
}

function createUiHarness() {
  const { bodyEl, elements, byId } = parseHtmlElements(indexHtml);
  const postedMessages = [];
  const webviewListeners = new Map();
  let nextTimerId = 1;
  const timers = new Map();

  const windowListeners = new Map();
  const documentListeners = new Map();
  const document = {
    body: bodyEl,
    documentElement: elements.find((el) => el.tagName === "HTML"),
    activeElement: null,
    hidden: false,
    getElementById(id) {
      return byId.get(id) || null;
    },
    addEventListener(eventName, handler) {
      if (!documentListeners.has(eventName)) {
        documentListeners.set(eventName, []);
      }
      documentListeners.get(eventName).push(handler);
    },
    querySelectorAll(selector) {
      if (selector.startsWith(".")) {
        const cls = selector.slice(1);
        return elements.filter((el) => el.classList.contains(cls));
      }
      const attrMatch = /^\[([A-Za-z0-9_-]+)\]$/.exec(selector);
      if (attrMatch) {
        const attr = attrMatch[1];
        return elements.filter((el) => el.getAttribute(attr) !== null);
      }
      throw new Error(`Unsupported querySelectorAll selector in harness: ${selector}`);
    },
    createElement(tag) {
      return new MockElement(tag);
    },
  };

  const webview = {
    postMessage(payload) {
      postedMessages.push(JSON.parse(JSON.stringify(payload)));
    },
    addEventListener(eventName, handler) {
      if (!webviewListeners.has(eventName)) {
        webviewListeners.set(eventName, []);
      }
      webviewListeners.get(eventName).push(handler);
    },
  };

  const windowObj = {
    document,
    chrome: { webview },
    addEventListener(eventName, handler) {
      if (!windowListeners.has(eventName)) {
        windowListeners.set(eventName, []);
      }
      windowListeners.get(eventName).push(handler);
    },
  };

  const sandbox = {
    window: windowObj,
    document,
    console,
    setTimeout(fn, ms) {
      const id = nextTimerId++;
      timers.set(id, { fn, ms });
      return id;
    },
    clearTimeout(id) {
      timers.delete(id);
    },
  };
  windowObj.setTimeout = sandbox.setTimeout;
  windowObj.clearTimeout = sandbox.clearTimeout;

  vm.runInNewContext(appJsSource, sandbox, { filename: "windows/ui/app.js" });

  function emitFromHost(msg) {
    const handlers = webviewListeners.get("message") || [];
    for (const fn of handlers) {
      fn({ data: msg });
    }
  }

  function emitWindowEvent(eventName) {
    const handlers = windowListeners.get(eventName) || [];
    for (const fn of handlers) {
      fn({ type: eventName });
    }
  }

  function clearPosted() {
    postedMessages.length = 0;
  }

  return {
    document,
    byId,
    postedMessages,
    clearPosted,
    emitFromHost,
    runTimer(ms) {
      for (const [id, timer] of timers) {
        if (timer.ms === ms) {
          timers.delete(id);
          timer.fn();
        }
      }
    },
    emitWindowEvent,
  };
}

function makeSnapshot(overrides = {}) {
  const baseConfig = {
    port: 47890,
    launch_at_login: false,
    clipboard_sync: true,
    p2p_enabled: true,
    custom_relay_url: "",
    prefer_virtual_display: true,
    auto_detach_virtual_display: true,
    virtual_display_as_primary: false,
    auto_update: true,
    update_channel: "stable",
    audio_enabled: true,
    language: "zh-Hans",
  };
  return {
    type: "state_snapshot",
    version: "0.7.4-rc.2",
    build: "35",
    host_name: "WORKSTATION-WIN",
    lan_ip: "192.168.1.50",
    tailscale_ip: "100.64.0.12",
    fingerprint: "ab".repeat(32),
    pairing_token: "one-time-tok",
    qr_svg: "<svg></svg>",
    authorized_peer_count: 0,
    can_rotate_pairing_token: true,
    can_revoke_authorized_peers: true,
    session_controls_available: true,
    can_return_windows: false,
    service_mode_active: false,
    listening_port: 47890,
    silent_update_supported: false,
    update_status: null,
    serving_display_mode: "primary",
    control_mode: "full",
    vdd_driver: "None (Mirror Mode)",
    vigem_installed: false,
    active_gamepads: [],
    update_available_version: "",
    display: {
      active_monitor_name: "Primary Display",
      width: 1920,
      height: 1080,
      scale: 1,
      has_virtual_display: false,
    },
    session: {
      connected: false,
      client_name: "",
      rtt_ms: 0,
    },
    active_viewer_slots: [],
    saved_hosts: [],
    discovered_hosts: [],
    ...overrides,
    config: {
      ...baseConfig,
      ...(overrides.config || {}),
    },
  };
}

function saveResult(ui, request, config = request.config) {
  ui.emitFromHost({ type: "config_save_result", request_id: request.request_id, config });
}

let assertionsRun = 0;
function check(label, fn) {
  fn();
  assertionsRun += 1;
}

// 1. Initial boot posts `request_state` and exposes required HTML elements.
check("boot requests initial state and binds required DOM IDs", () => {
  const ui = createUiHarness();
  assert.deepEqual(ui.postedMessages, [{ type: "request_state" }]);
  for (const id of [
    "version-meta",
    "about-version-pill",
    "btn-check-updates",
    "btn-install-update",
    "update-status",
    "update-phase-badge",
    "update-pill",
    "opt-auto-update",
    "opt-virtual-display-as-primary",
    "opt-channel",
    "opt-launch",
    "opt-clipboard",
    "opt-relay",
    "opt-port",
    "opt-lang",
  ]) {
    assert.ok(ui.byId.has(id), `windows/ui/index.html missing required element #${id}`);
  }
});

// 2. Clicking "Check for Updates" posts EXACTLY ONE `check_updates` and ZERO `save_config` (#28).
check("check for updates posts single check_updates with zero save_config and enters checking UI", () => {
  const ui = createUiHarness();
  ui.emitFromHost(makeSnapshot({ config: { update_channel: "prerelease" } }));
  ui.clearPosted();

  const btnCheck = ui.byId.get("btn-check-updates");
  const statusEl = ui.byId.get("update-status");
  assert.equal(btnCheck.disabled, false);

  btnCheck.click();

  assert.equal(ui.postedMessages.length, 1, "must post exactly one IPC message");
  assert.deepEqual(ui.postedMessages[0], {
    type: "check_updates",
    channel: "prerelease",
  });
  assert.equal(
    ui.postedMessages.filter((m) => m.type === "save_config").length,
    0,
    "clicking Check for Updates must NEVER post save_config (#28)"
  );
  assert.equal(btnCheck.disabled, true, "button must be disabled while check is in flight");
  assert.match(btnCheck.textContent, /检查中|Checking/);
  assert.match(statusEl.textContent, /正在检查更新|Checking for updates/);

  // Clicking the sidebar update pill must also route via check_updates with zero save_config.
  ui.emitFromHost({ type: "update_result", outcome: { kind: "up_to_date", current: "0.7.4-rc.2" } });
  ui.clearPosted();
  ui.byId.get("update-pill").click();
  assert.equal(ui.byId.get("panel-about").hidden, false);
  assert.deepEqual(ui.postedMessages, [{ type: "check_updates", channel: "prerelease" }]);
});

// 3. Delivering `update_result` re-enables the button and renders every outcome cleanly.
check("update_result re-enables button and renders available / up_to_date / error cleanly", () => {
  const ui = createUiHarness();
  ui.emitFromHost(makeSnapshot({ version: "0.7.4-rc.2", build: "35" }));
  const btnCheck = ui.byId.get("btn-check-updates");
  const btnInstall = ui.byId.get("btn-install-update");
  const statusEl = ui.byId.get("update-status");

  // 3a. Available update
  btnCheck.click();
  assert.equal(btnCheck.disabled, true);
  ui.emitFromHost({
    type: "update_result",
    outcome: {
      kind: "available",
      manifest: { version: "0.7.5-rc.1", build: "42" },
    },
  });
  assert.equal(btnCheck.disabled, false);
  assert.equal(btnCheck.textContent, "立即检查更新");
  assert.equal(btnInstall.hidden, false);
  assert.ok(statusEl.textContent.includes("0.7.5-rc.1"));
  assert.ok(statusEl.textContent.includes("build 42"));

  // 3b. Up to date
  btnCheck.click();
  assert.equal(btnCheck.disabled, true);
  ui.emitFromHost({
    type: "update_result",
    outcome: { kind: "up_to_date", current: "0.7.4-rc.2" },
  });
  assert.equal(btnCheck.disabled, false);
  assert.equal(btnCheck.textContent, "立即检查更新");
  assert.equal(btnInstall.hidden, true);
  assert.ok(statusEl.textContent.includes("0.7.4-rc.2"));
  assert.ok(statusEl.textContent.includes("build 35"));

  // 3c. Error outcome
  btnCheck.click();
  assert.equal(btnCheck.disabled, true);
  ui.emitFromHost({
    type: "update_result",
    outcome: { kind: "error", message: "HTTP 503 mirror unavailable" },
  });
  assert.equal(btnCheck.disabled, false);
  assert.equal(btnCheck.textContent, "立即检查更新");
  assert.equal(btnInstall.hidden, true);
  assert.ok(statusEl.textContent.includes("HTTP 503 mirror unavailable"));
});

// 4. Settings change posts `save_config` and periodic status snapshots never clobber `activeElement` (#19).
check("settings changes post save_config and snapshots never clobber document.activeElement", () => {
  const ui = createUiHarness();
  ui.emitFromHost(
    makeSnapshot({
      config: {
        launch_at_login: false,
        custom_relay_url: "https://saved.relay.example",
        update_channel: "stable",
        port: 47890,
      },
    })
  );
  ui.clearPosted();

  // 4a. Toggling checkbox auto-saves immediately via save_config.
  const optLaunch = ui.byId.get("opt-launch");
  optLaunch.checked = true;
  optLaunch.dispatchEvent("change");
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "save_config");
  assert.equal(ui.postedMessages[0].config.launch_at_login, true);

  // 4b. Changing select auto-saves immediately via save_config.
  ui.clearPosted();
  const optChannel = ui.byId.get("opt-channel");
  optChannel.value = "prerelease";
  optChannel.dispatchEvent("change");
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "save_config");
  assert.equal(ui.postedMessages[0].config.update_channel, "prerelease");

  saveResult(ui, ui.postedMessages[0]);

  // 4c. Active text input must NOT be clobbered by a periodic host status snapshot.
  const optRelay = ui.byId.get("opt-relay");
  optRelay.value = "https://editing-in-progress.example";
  ui.document.activeElement = optRelay;
  ui.emitFromHost(
    makeSnapshot({
      config: {
        custom_relay_url: "https://saved.relay.example",
        port: 47999,
      },
    })
  );
  assert.equal(
    optRelay.value,
    "https://editing-in-progress.example",
    "active text input must not be overwritten by periodic state_snapshot"
  );
  assert.equal(
    ui.byId.get("opt-port").value,
    "47999",
    "non-focused fields must continue syncing cleanly"
  );

  // 4d. Active select must NOT be clobbered by a periodic host status snapshot.
  optChannel.value = "prerelease";
  ui.document.activeElement = optChannel;
  ui.emitFromHost(makeSnapshot({ config: { update_channel: "stable" } }));
  assert.equal(
    optChannel.value,
    "prerelease",
    "active select must not be overwritten by periodic state_snapshot"
  );

  // 4e. Active checkbox must NOT be clobbered by a periodic host status snapshot.
  optLaunch.checked = true;
  ui.document.activeElement = optLaunch;
  ui.emitFromHost(makeSnapshot({ config: { launch_at_login: false } }));
  assert.equal(
    optLaunch.checked,
    true,
    "active checkbox must not be overwritten by periodic state_snapshot"
  );

  // 4f. Once unfocused, subsequent snapshots synchronize cleanly again.
  ui.document.activeElement = null;
  ui.emitFromHost(
    makeSnapshot({
      config: {
        launch_at_login: false,
        custom_relay_url: "https://synced-after-blur.example",
        update_channel: "stable",
      },
    })
  );
  assert.equal(optLaunch.checked, false);
  assert.equal(optRelay.value, "https://synced-after-blur.example");
  assert.equal(optChannel.value, "stable");
});

// 5. v0.8 GA & prerelease version + build render completely with AGPL-3.0-or-later in sidebar & About badge.
check("v0.8 GA and prerelease versions render completely with AGPL-3.0-or-later in sidebar and About badge", () => {
  const ui = createUiHarness();
  ui.emitFromHost(
    makeSnapshot({
      version: "0.8.5",
      build: "50",
      config: { language: "zh-Hans" },
    })
  );

  assert.equal(ui.byId.get("version-meta").textContent, "v0.8.5 (build 50) · AGPL-3.0-or-later");
  assert.equal(ui.byId.get("about-version-pill").textContent, "v0.8.5 (build 50)");

  // Verify English locale & GA version preserve license label and EN button copy.
  ui.emitFromHost(
    makeSnapshot({
      version: "0.8.5",
      build: "50",
      config: { language: "en" },
    })
  );
  assert.equal(ui.byId.get("version-meta").textContent, "v0.8.5 (build 50) · AGPL-3.0-or-later");
  assert.equal(ui.byId.get("about-version-pill").textContent, "v0.8.5 (build 50)");
  assert.equal(ui.byId.get("btn-check-updates").textContent, "Check for Updates");

  // Verify empty build omits parenthesized build suffix without dropping prerelease or AGPL suffix.
  ui.emitFromHost(
    makeSnapshot({
      version: "0.9.0-rc.1",
      build: "",
      config: { language: "en" },
    })
  );
  assert.equal(ui.byId.get("version-meta").textContent, "v0.9.0-rc.1 · AGPL-3.0-or-later");
  assert.equal(ui.byId.get("about-version-pill").textContent, "v0.9.0-rc.1");
});

// 6. VDD health states render accurately in zh-Hans & en, coalesce duplicate clicks, drop stale
//    generations, keep active copy honest, and trigger re-scan on post-guide focus return.
check("VDD health states render bilingually with honest copy, coalescing, stale-drop, and focus recheck", () => {
  const MTT_URL = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases";
  const SUDOVDA_URL = "https://github.com/SudoMaker/SudoVDA/releases";
  const ui = createUiHarness();

  const card = ui.byId.get("vdd-health-card");
  const badge = ui.byId.get("vdd-health-state");
  const hint = ui.byId.get("vdd-hint");
  const remBox = ui.byId.get("vdd-remediation");
  const remText = ui.byId.get("vdd-remediation-text");
  const btnRefresh = ui.byId.get("btn-refresh-display");
  const btnGuide = ui.byId.get("btn-vdd-guide");
  const disc = ui.byId.get("vdd-evidence-disclosure");
  const reasonCode = ui.byId.get("vdd-reason-code");

  // 6a. Duplicate clicks coalesce while checking.
  ui.clearPosted();
  btnRefresh.click();
  btnRefresh.click();
  assert.equal(btnRefresh.disabled, true);
  assert.deepEqual(ui.postedMessages, [{ type: "refresh_displays" }]);

  // 6b. Host emits checking gen=2; stale missing gen=1 must be dropped.
  ui.emitFromHost(makeSnapshot({
    vdd_health: {
      driver_kind: "none",
      state: "checking",
      reason_code: "probe_pending",
      evidence: ["probe_started:gen=2"],
      is_rdp: false,
      capture_ready: false,
      checked_generation: 2,
      recommended_action: "none",
    },
  }));
  assert.equal(card.getAttribute("data-vdd-state"), "checking");
  assert.equal(btnRefresh.disabled, true);

  ui.emitFromHost(makeSnapshot({
    vdd_health: {
      driver_kind: "none",
      state: "missing",
      reason_code: "no_driver_found",
      evidence: ["scan_complete:no_vdd_found"],
      is_rdp: false,
      capture_ready: false,
      checked_generation: 1,
      recommended_action: "install_driver",
    },
  }));
  assert.equal(card.getAttribute("data-vdd-state"), "checking", "stale gen=1 must be dropped");

  // 6c. All states render clearly in Chinese and English.
  const matrix = [
    {
      state: "active",
      driver_kind: "mtt_vdd",
      reason_code: "virtual_monitor_ready",
      capture_ready: true,
      zhBadge: /已在线/,
      enBadge: /Active/,
      expectRemHidden: true,
    },
    {
      state: "installed",
      driver_kind: "mtt_vdd",
      reason_code: "driver_hidden_by_rdp",
      is_rdp: true,
      zhBadge: /已安装/,
      enBadge: /Installed/,
      expectRemHidden: false,
    },
    {
      state: "installed",
      driver_kind: "mtt_vdd",
      reason_code: "driver_installed_detached",
      zhBadge: /已安装/,
      enBadge: /Installed/,
      expectRemHidden: false,
    },
    {
      state: "missing",
      driver_kind: "none",
      reason_code: "no_driver_found",
      zhBadge: /未安装/,
      enBadge: /Missing/,
      expectRemHidden: false,
    },
    {
      state: "need-reboot",
      driver_kind: "mtt_vdd",
      reason_code: "devnode_need_restart",
      zhBadge: /需要重启/,
      enBadge: /Restart Required/,
      expectRemHidden: false,
    },
    {
      state: "admin-required",
      driver_kind: "none",
      reason_code: "access_denied",
      zhBadge: /管理员权限/,
      enBadge: /Admin Required/,
      expectRemHidden: false,
    },
    {
      state: "unknown",
      driver_kind: "sudo_vda",
      reason_code: "driver_registry_residue",
      zhBadge: /状态未知/,
      enBadge: /Unknown/,
      expectRemHidden: false,
    },
    {
      state: "unknown",
      driver_kind: "none",
      reason_code: "probe_timeout",
      zhBadge: /状态未知/,
      enBadge: /Unknown/,
      expectRemHidden: false,
    },
  ];

  let nextGen = 3;
  for (const row of matrix) {
    ui.emitFromHost(makeSnapshot({
      config: { language: "zh-Hans" },
      vdd_health: {
        driver_kind: row.driver_kind,
        state: row.state,
        reason_code: row.reason_code,
        evidence: [`test:${row.reason_code}`],
        active_monitor: row.state === "active" ? "\\\\.\\DISPLAY3" : null,
        is_rdp: !!row.is_rdp,
        capture_ready: !!row.capture_ready,
        checked_generation: nextGen++,
        recommended_action: "none",
      },
    }));
    assert.equal(card.getAttribute("data-vdd-state"), row.state);
    assert.match(badge.textContent, row.zhBadge);
    assert.equal(remBox.hidden, row.expectRemHidden);
    assert.equal(btnRefresh.disabled, false);
    assert.equal(disc.hidden, false);
    assert.equal(reasonCode.textContent, row.reason_code);
    if (row.state === "active") {
      assert.match(hint.textContent, /不代表已捕获首帧或当前会话已使用虚拟屏/);
    }
    if (row.state === "missing") {
      assert.match(remText.textContent, /MTT Virtual Display Driver/);
    }

    ui.emitFromHost(makeSnapshot({
      config: { language: "en" },
      vdd_health: {
        driver_kind: row.driver_kind,
        state: row.state,
        reason_code: row.reason_code,
        evidence: [`test:${row.reason_code}`],
        active_monitor: row.state === "active" ? "\\\\.\\DISPLAY3" : null,
        is_rdp: !!row.is_rdp,
        capture_ready: !!row.capture_ready,
        checked_generation: nextGen++,
        recommended_action: "none",
      },
    }));
    assert.match(badge.textContent, row.enBadge);
    if (row.state === "active") {
      assert.match(hint.textContent, /not that a first frame was captured or bound/i);
    }
  }

  // 6d. Guide button enforces trusted official URLs and re-scans on window focus return.
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    virtual_display_guide_url: "https://evil.example/fake-vdd",
    vdd_health: {
      driver_kind: "none",
      state: "missing",
      reason_code: "no_driver_found",
      evidence: ["scan_complete:no_vdd_found"],
      is_rdp: false,
      capture_ready: false,
      checked_generation: nextGen++,
      recommended_action: "install_driver",
    },
  }));
  ui.clearPosted();
  btnGuide.click();
  assert.deepEqual(ui.postedMessages, [{ type: "open_external_url", url: MTT_URL }]);

  // Returning focus triggers one refresh_displays re-probe.
  ui.clearPosted();
  ui.emitWindowEvent("focus");
  assert.deepEqual(ui.postedMessages, [{ type: "refresh_displays" }]);

  // Existing SudoVDA installed keeps SudoVDA Releases link without forced migration.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    virtual_display_guide_url: SUDOVDA_URL,
    vdd_health: {
      driver_kind: "sudo_vda",
      state: "installed",
      reason_code: "driver_installed_detached",
      evidence: ["adapter:SudoVDA"],
      is_rdp: false,
      capture_ready: false,
      checked_generation: nextGen++,
      recommended_action: "attach_or_connect",
    },
  }));
  assert.match(btnGuide.textContent, /SudoVDA/);
  ui.clearPosted();
  btnGuide.click();
  assert.deepEqual(ui.postedMessages, [{ type: "open_external_url", url: SUDOVDA_URL }]);
});

// 6b. Unified service & USB health card + stale QR clearing + Copy Pairing disabling.
check("System health card renders service/USB states, clears stale QR, and wires ADB re-check", () => {
  const ADB_URL = "https://developer.android.com/tools/releases/platform-tools";
  const ui = createUiHarness();

  const qrBox = ui.byId.get("qr-container");
  const btnCopyQr = ui.byId.get("btn-copy-qr");
  const healthCard = ui.byId.get("system-health-card");
  const svcBadge = ui.byId.get("service-health-badge");
  const usbBadge = ui.byId.get("usb-health-badge");
  const svcPill = ui.byId.get("service-mode-pill");
  const btnRefreshUsb = ui.byId.get("btn-refresh-usb");
  const btnAdbGuide = ui.byId.get("btn-adb-guide");

  // First render valid pairing QR + ServiceReady + WiredStreaming.
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    qr_svg: "<svg id='live-qr'></svg>",
    pairing_json: "{\"host\":\"PC\"}",
    can_copy_pairing: true,
    service_mode_active: true,
    health: {
      service: { state: "service-ready", reason: "ready", service_mode_active: true, identity_trusted: true },
      usb: { state: "wired-streaming", reason_code: "usb_wired_verified", tool_available: true, mapping_verified: true, bridge_listener_ready: true },
    },
  }));
  assert.equal(qrBox.innerHTML, "<svg id='live-qr'></svg>");
  assert.equal(btnCopyQr.disabled, false);
  assert.equal(healthCard.getAttribute("data-service-state"), "service-ready");
  assert.equal(healthCard.getAttribute("data-usb-state"), "wired-streaming");
  assert.match(svcBadge.textContent, /后台服务就绪/);
  assert.match(usbBadge.textContent, /USB-C 有线传输/);
  assert.equal(btnAdbGuide.hidden, true);

  // Degraded service clears stale QR immediately (empty qr_svg MUST wipe previous SVG) and disables Copy Pairing.
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    qr_svg: "",
    pairing_json: "",
    can_copy_pairing: false,
    service_mode_active: false,
    health: {
      service: { state: "stopped", reason: "service_stopped", service_mode_active: false, identity_trusted: false },
      usb: { state: "missing-tool", reason_code: "adb_not_found", tool_available: false, mapping_verified: false, bridge_listener_ready: false },
    },
  }));
  assert.equal(qrBox.innerHTML, "", "empty qr_svg must clear previous QR SVG");
  assert.equal(btnCopyQr.disabled, true, "Copy Pairing must be disabled when identity is invalid");
  assert.match(svcBadge.textContent, /服务已停止/);
  assert.match(svcPill.textContent, /服务已停止/);
  assert.match(usbBadge.textContent, /未检测到 ADB/);
  assert.equal(btnAdbGuide.hidden, false);

  ui.clearPosted();
  btnRefreshUsb.click();
  btnAdbGuide.click();
  assert.deepEqual(ui.postedMessages, [
    { type: "refresh_usb" },
    { type: "open_external_url", url: ADB_URL },
  ]);

  // English path-unconfirmed and upgrade-required states render honestly.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    qr_svg: "",
    pairing_json: "",
    can_copy_pairing: false,
    service_mode_active: false,
    health: {
      service: { state: "upgrade-required", reason: "heartbeat_legacy_schema", service_mode_active: false, identity_trusted: false },
      usb: { state: "path-unconfirmed", reason_code: "awaiting_protocol_data", tool_available: true, mapping_verified: true, bridge_listener_ready: true },
    },
  }));
  assert.match(svcBadge.textContent, /Upgrade Required/);
  assert.match(usbBadge.textContent, /Path Unconfirmed/);
  assert.equal(btnAdbGuide.hidden, true);
});

check("Unavailable background service explains why pairing is blocked and routes repair", () => {
  const cases = [
    ["upgrade-required", "build_mismatch", "en", /Upgrade Required/, /builds do not match/],
    ["upgrade-required", "version_mismatch", "en", /Upgrade Required/, /versions do not match/],
    ["upgrade-required", "heartbeat_legacy_schema", "en", /Upgrade Required/, /older status format/],
    ["session-mismatch", "service_instance_mismatch", "en", /Session Mismatch/, /current Windows session/],
    ["stopped", "service_stopped", "zh-Hans", /服务已停止/, /后台服务停止/],
    ["stopped", "service_paused", "zh-Hans", /服务已暂停/, /后台服务暂停/],
    ["access-denied", "scm_access_denied", "en", /Access Denied/, /Permission to check the background service/],
  ];

  for (const [state, reason, language, title, hint] of cases) {
    const ui = createUiHarness();
    ui.emitFromHost(makeSnapshot({
      config: { language },
      pairing_json: '{"host":"PC"}',
      health: { service: { state: "service-ready", reason: "ready", identity_trusted: true } },
    }));

    ui.emitFromHost(makeSnapshot({
      config: { language },
      pairing_token: null,
      qr_svg: "",
      pairing_json: "",
      can_copy_pairing: false,
      health: { service: { state, reason, identity_trusted: false } },
    }));
    assert.match(ui.byId.get("hero-peer-title").textContent, title, reason);
    assert.match(ui.byId.get("hero-control-sentence").textContent, hint, reason);
    assert.equal(ui.byId.get("qr-pairing-disclosure").hidden, true, reason);
    assert.equal(ui.byId.get("qr-container").innerHTML, "", reason);
    assert.equal(ui.byId.get("btn-copy-qr").disabled, true, reason);

    const repair = ui.byId.get("btn-repair-service");
    assert.equal(repair.hidden, false, reason);
    assert.match(repair.textContent, language === "en" ? /Repair Background Service/ : /修复后台服务/);
    ui.clearPosted();
    repair.click();
    assert.deepEqual(ui.postedMessages, [{ type: "repair_service" }]);
    assert.equal(ui.byId.get("qr-pairing-disclosure").hidden, true, "requesting repair cannot restore pairing");
    assert.match(ui.byId.get("hero-peer-title").textContent, title);

    ui.emitFromHost(makeSnapshot({
      config: { language },
      pairing_json: '{"host":"PC"}',
      health: { service: { state: "service-ready", reason: "ready", identity_trusted: true } },
    }));
    assert.equal(repair.hidden, true);
    assert.equal(ui.byId.get("qr-pairing-disclosure").hidden, false);
    assert.equal(ui.byId.get("btn-copy-qr").disabled, false);
  }
});

check("Repair action is hidden while the service is stopping and for a standalone host", () => {
  const ui = createUiHarness();
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    pairing_token: null,
    qr_svg: "",
    pairing_json: "",
    can_copy_pairing: false,
    health: { service: { state: "stopped", reason: "service_stopping", identity_trusted: false } },
  }));
  assert.match(ui.byId.get("hero-peer-title").textContent, /Stopping/);
  const repair = ui.byId.get("btn-repair-service");
  assert.equal(repair.hidden, true);
  assert.equal(ui.byId.get("qr-pairing-disclosure").hidden, true);

  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    pairing_json: '{"host":"PC"}',
    health: { service: { state: "desktop-mode", reason: "desktop_host_running", identity_trusted: true } },
  }));
  assert.equal(repair.hidden, true);
  assert.equal(ui.byId.get("qr-pairing-disclosure").hidden, false);
  assert.equal(ui.byId.get("btn-copy-qr").disabled, false);
});

// 6c. Weak-network real-time telemetry never fabricates `1 ms` RTT and clears cleanly on disconnect.
check("Weak-network telemetry renders honest em-dash placeholders and live metrics", () => {
  const ui = createUiHarness();
  const rttBadge = ui.byId.get("live-rtt-badge");
  const telRow = ui.byId.get("live-telemetry-row");
  const telPath = ui.byId.get("tel-path-kind");
  const telMode = ui.byId.get("tel-transport-mode");
  const telLoss = ui.byId.get("tel-loss");
  const telBitrate = ui.byId.get("tel-bitrate");
  const telRes = ui.byId.get("tel-encode-res");
  const telAdapt = ui.byId.get("tel-adaptation");

  // Connected with unmeasured RTT (0) and missing telemetry must show em-dash, never "1 ms".
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    session: {
      connected: true,
      client_name: "Pixel Tablet",
      rtt_ms: 0,
      bitrate_kbps: 0,
      audio_streaming: false,
      active_gamepads: [],
      via_usb_bridge: false,
      hello_completed: true,
      protocol_data_seen: false,
      transport_kind: "p2p",
    },
  }));
  assert.equal(rttBadge.textContent, "—", "unmeasured RTT must render '—', never '1 ms'");
  assert.equal(telRow.hidden, true, "telemetry row hides until at least one real metric arrives");
  assert.equal(telPath.textContent, "—");
  assert.equal(telMode.textContent, "—");
  assert.equal(telLoss.textContent, "—");
  assert.equal(telBitrate.textContent, "—");
  assert.equal(telRes.textContent, "—");
  assert.equal(telAdapt.textContent, "—");

  // Full live weak-network metrics render honestly in English.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    session: {
      connected: true,
      client_name: "Pixel Tablet",
      rtt_ms: 102,
      bitrate_kbps: 4800,
      audio_streaming: false,
      active_gamepads: [],
      via_usb_bridge: false,
      hello_completed: true,
      protocol_data_seen: true,
      transport_kind: "p2p",
      path_kind: "wan_direct",
      transport_mode: "vela_rtc",
      loss_permille: 28,
      actual_send_kbps: 4100,
      adaptation_reason: "congestion_resolution",
      encode_width: 1920,
      encode_height: 1080,
    },
  }));
  assert.equal(rttBadge.textContent, "102 ms");
  assert.equal(telPath.textContent, "WAN Direct");
  assert.equal(telMode.textContent, "Vela RTC");
  assert.equal(telLoss.textContent, "Loss 2.8%");
  assert.equal(telBitrate.textContent, "4.1 Mbps / 4.8 Mbps");
  assert.equal(telRes.textContent, "1920×1080");
  assert.equal(telAdapt.textContent, "Congestion Scale");

  // Disconnect hides telemetry row and resets RTT to em-dash.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    session: { connected: false, rtt_ms: 0, bitrate_kbps: 0 },
  }));
  assert.equal(rttBadge.textContent, "—");
  assert.equal(rttBadge.hidden, true, "idle hero card hides latency pill");
  assert.equal(telRow.hidden, true);
  assert.equal(telPath.textContent, "—");
});

// 6d. Expired/disabled pairing token clears stale QR SVG & token text while preserving Refresh Code.
check("Expired pairing token clears stale QR SVG and token text while keeping Refresh Code usable", () => {
  const ui = createUiHarness();
  const qrBox = ui.byId.get("qr-container");
  const btnCopyQr = ui.byId.get("btn-copy-qr");
  const btnRotate = ui.byId.get("btn-rotate-token");
  const kvTokenRow = ui.byId.get("kv-token-row");
  const kvToken = ui.byId.get("kv-token");
  const qrMeta = ui.byId.get("qr-disclosure-meta");

  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    pairing_token: "a1b2c3d4e5f60718293a4b5c6d7e8f90",
    qr_svg: "<svg id='active-qr'></svg>",
    pairing_json: "{\"pairing_token\":\"a1b2c3d4e5f60718293a4b5c6d7e8f90\"}",
    can_copy_pairing: true,
    can_rotate_pairing_token: true,
  }));
  assert.equal(qrBox.innerHTML, "<svg id='active-qr'></svg>");
  assert.equal(qrBox.hidden, false, "valid QR box stays visible");
  assert.equal(ui.byId.get("qr-expired-state").hidden, true, "valid QR hides expired state card");
  assert.equal(kvTokenRow.hidden, false);
  assert.equal(kvToken.textContent, "a1b2 c3d4 e5f6 0718 293a 4b5c 6d7e 8f90");
  assert.equal(ui.byId.get("kv-fp-tail").textContent, "ABAB ABAB");
  assert.equal(ui.byId.get("tv-fp-tail-badge").textContent, "安全指纹末 8 位：ABAB ABAB");
  assert.match(ui.byId.get("tv-pair-code-value").textContent, /已隐藏/);
  assert.equal(ui.byId.get("btn-toggle-tv-code").disabled, false);
  ui.byId.get("btn-toggle-tv-code").click();
  assert.equal(ui.byId.get("tv-pair-code-value").textContent, "a1b2 c3d4 e5f6 0718 293a 4b5c 6d7e 8f90");
  assert.equal(ui.byId.get("btn-toggle-tv-code").textContent, "隐藏验证码");
  ui.byId.get("btn-toggle-tv-code").click();
  assert.match(ui.byId.get("tv-pair-code-value").textContent, /已隐藏/);
  assert.equal(btnCopyQr.disabled, false);

  // Token expires after 120s TTL -> snapshot arrives with null token and empty qr_svg.
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    pairing_token: null,
    qr_svg: "",
    pairing_json: "",
    can_copy_pairing: false,
    can_rotate_pairing_token: true,
  }));
  assert.equal(qrBox.innerHTML, "", "expired token must wipe stale QR SVG");
  assert.equal(qrBox.hidden, true, "expired token hides empty white QR frame");
  assert.ok(qrBox.classList.contains("is-inactive"), "expired QR box dims inactive container");
  assert.equal(ui.byId.get("qr-expired-state").hidden, false, "expired QR renders explicit expired state overlay");
  assert.match(ui.byId.get("qr-expired-title").textContent, /一次性验证码已过期/);
  assert.equal(kvToken.textContent, "", "expired token must clear stale token text");
  assert.equal(kvTokenRow.hidden, true, "expired token must hide token row");
  assert.equal(btnCopyQr.disabled, true, "expired token must disable Copy Pairing Info");
  assert.equal(btnRotate.hidden, false, "Refresh Code button must remain visible");
  assert.match(qrMeta.textContent, /已过期/);

  ui.clearPosted();
  ui.byId.get("btn-refresh-expired-qr").click();
  btnRotate.click();
  assert.deepEqual(ui.postedMessages, [
    { type: "rotate_pairing_token" },
    { type: "rotate_pairing_token" },
  ]);
});

// 7. Windows Inno Setup installer copy, URL, default-unchecked task, skipifsilent, and bundled Licenses stay aligned.
check("windows/installer/vela.iss aligns MTT Virtual Display Driver copy and bundles Licenses", () => {
  const issPath = path.join(repoRoot, "windows", "installer", "vela.iss");
  const iss = fs.readFileSync(issPath, "utf8");
  assert.match(
    iss,
    /en\.VddGuideTask=.*MTT Virtual Display Driver/
  );
  assert.match(
    iss,
    /zh_Hans\.VddGuideTask=.*MTT 虚拟显示器驱动/
  );
  assert.doesNotMatch(iss, /VddGuideTask=.*SudoVDA/);
  assert.match(
    iss,
    /Name:\s*"vddguide";[^\r\n]*Flags:\s*unchecked/
  );
  assert.match(
    iss,
    /Filename:\s*"https:\/\/github\.com\/VirtualDrivers\/Virtual-Display-Driver\/releases";[^\r\n]*skipifsilent;\s*Tasks:\s*vddguide/
  );
  for (const lic of ["LICENSE", "LICENSE-MIT", "THIRD_PARTY.md", "SOURCE.md"]) {
    assert.ok(
      iss.includes(`Source: "..\\..\\${lic}"; DestDir: "{app}\\Licenses"`),
      `vela.iss must install ${lic} into {app}\\Licenses`
    );
  }
  assert.match(
    iss,
    /Parameters:\s*"--install-service";[^\r\n]*Flags:\s*runhidden\s+waituntilterminated;\s*Check:\s*ShouldInstallOrUpgradeServiceDirect/
  );
  assert.match(
    iss,
    /Parameters:\s*"--install-service";[^\r\n]*Verb:\s*runas;\s*Check:\s*ShouldInstallOrUpgradeServiceRunAs/
  );
  assert.match(iss, /ShouldInstallOrUpgradeService\(\)\s+and\s+IsAdmin\(\)/);
  assert.match(iss, /ShouldInstallOrUpgradeService\(\)\s+and\s+\(not\s+IsAdmin\(\)\)/);
});

// 8. Zero-UAC automatic & silent upgrade UI: `opt-auto-update` persistence, live `update_status`
//    phases, and honest "立即无感升级 (免 UAC)" vs legacy "下载并安装" button copy.
check("Zero-UAC auto_update toggle, live update_status phases, and silent vs legacy install CTA", () => {
  const ui = createUiHarness();
  const optAutoUpdate = ui.byId.get("opt-auto-update");
  const btnInstall = ui.byId.get("btn-install-update");
  const statusEl = ui.byId.get("update-status");
  const phaseBadge = ui.byId.get("update-phase-badge");

  ui.emitFromHost(makeSnapshot({
    version: "0.8.2",
    build: "43",
    silent_update_supported: true,
    config: { language: "zh-Hans", auto_update: true },
  }));
  assert.equal(optAutoUpdate.checked, true);
  assert.equal(phaseBadge.hidden, true);

  // 8a. Toggling `opt-auto-update` auto-saves via `save_config` and respects `activeElement`.
  ui.clearPosted();
  optAutoUpdate.checked = false;
  optAutoUpdate.dispatchEvent("change");
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "save_config");
  assert.equal(ui.postedMessages[0].config.auto_update, false);

  ui.document.activeElement = optAutoUpdate;
  ui.emitFromHost(makeSnapshot({
    silent_update_supported: true,
    config: { language: "zh-Hans", auto_update: true },
  }));
  assert.equal(optAutoUpdate.checked, false, "focused opt-auto-update must not be clobbered");
  ui.document.activeElement = null;

  // 8b. Silent update supported + portable_url present -> "立即无感升级 (免 UAC)" / "Silent Upgrade Now (No UAC)".
  ui.emitFromHost({
    type: "update_result",
    outcome: {
      kind: "available",
      manifest: {
        version: "0.8.3",
        build: "44",
        portable_url: "https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela-windows-x64-portable.zip",
      },
    },
  });
  assert.equal(btnInstall.hidden, false);
  assert.equal(btnInstall.textContent, "立即无感升级 (免 UAC)");
  assert.match(statusEl.textContent, /免 UAC 无感升级/);

  // Periodic state_snapshot must NOT clobber the silent CTA back to static data-zh "下载并安装".
  ui.emitFromHost(makeSnapshot({
    silent_update_supported: true,
    update_available_version: "0.8.3",
    config: { language: "en" },
  }));
  assert.equal(btnInstall.textContent, "Silent Upgrade Now (No UAC)");

  ui.clearPosted();
  btnInstall.click();
  assert.deepEqual(ui.postedMessages, [{ type: "install_update" }]);

  // 8c. Legacy <= v0.8.2 service (`silent_update_supported: false`) or legacy manifest lacking
  //     `portable_url` honestly falls back to "下载并安装" / "Download & Install".
  ui.emitFromHost(makeSnapshot({
    silent_update_supported: false,
    config: { language: "zh-Hans" },
  }));
  assert.equal(btnInstall.textContent, "下载并安装");

  ui.emitFromHost(makeSnapshot({
    silent_update_supported: true,
    config: { language: "zh-Hans" },
  }));
  ui.emitFromHost({
    type: "update_result",
    outcome: {
      kind: "available",
      manifest: { version: "0.8.3", build: "44" }, // no portable_url
    },
  });
  assert.equal(btnInstall.textContent, "下载并安装");

  // 8d. Live `update_status` phases render accurately in zh-Hans & en.
  ui.emitFromHost(makeSnapshot({
    silent_update_supported: true,
    config: { language: "zh-Hans" },
    update_status: {
      phase: "ready_pending_idle",
      current_version: "0.8.2",
      target_version: "0.8.3",
      target_build: "44",
      message: "",
      updated_unix_ms: 1000,
    },
  }));
  assert.equal(phaseBadge.hidden, false);
  assert.equal(phaseBadge.textContent, "待空闲升级");
  assert.equal(btnInstall.hidden, false);
  assert.equal(btnInstall.textContent, "立即无感升级 (免 UAC)");
  assert.match(statusEl.textContent, /60 秒/);

  ui.emitFromHost(makeSnapshot({
    silent_update_supported: true,
    config: { language: "zh-Hans" },
    update_status: {
      phase: "applying",
      current_version: "0.8.2",
      target_version: "0.8.3",
      target_build: "44",
      message: "",
      updated_unix_ms: 2000,
    },
  }));
  assert.equal(phaseBadge.textContent, "正在无感升级");
  assert.equal(btnInstall.disabled, true);
  assert.match(statusEl.textContent, /2–3 秒/);

  ui.emitFromHost(makeSnapshot({
    silent_update_supported: true,
    config: { language: "en" },
    update_status: {
      phase: "rolled_back",
      current_version: "0.8.2",
      target_version: "0.8.3",
      message: "",
      updated_unix_ms: 3000,
    },
  }));
  assert.equal(phaseBadge.textContent, "Rolled Back");
  assert.equal(btnInstall.disabled, false);
  assert.ok(statusEl.classList.contains("is-warn"));
  assert.match(statusEl.textContent, /rolled back/i);
});

// 9. Focused #panel-pair layout, Drivers & Health tab, degraded warning badges, and Settings authorization card.
check("Home tab focuses on pairing + readiness bar, Drivers & Health tab hosts driver cards, and danger zone lives in Settings", () => {
  const ui = createUiHarness();

  // Verify structural containment directly from windows/ui/index.html.
  const extractSection = (id) => {
    const re = new RegExp(`<section\\s+id="${id}"[\\s\\S]*?<\\/section>`);
    const m = re.exec(indexHtml);
    assert.ok(m, `expected <section id="${id}"> in windows/ui/index.html`);
    return m[0];
  };

  const pairHtml = extractSection("panel-pair");
  const driversHtml = extractSection("panel-drivers");
  const settingsHtml = extractSection("panel-settings");

  // #panel-pair must contain only session hero, QR pairing disclosure, and compact readiness bar.
  assert.ok(pairHtml.includes('id="session-hero-card"'));
  assert.ok(pairHtml.includes('id="qr-pairing-disclosure"'));
  assert.ok(pairHtml.includes('id="readiness-summary-card"'));
  assert.ok(!pairHtml.includes('id="system-health-card"'), "#system-health-card must not be in #panel-pair");
  assert.ok(!pairHtml.includes('id="vdd-health-card"'), "#vdd-health-card must not be in #panel-pair");
  assert.ok(!pairHtml.includes('id="vigem-badge"'), "ViGEmBus card must not be in #panel-pair");
  assert.ok(!pairHtml.includes('id="danger-zone-card"'), "#danger-zone-card must not be in #panel-pair");

  // #panel-drivers must host USB/service health, VDD, and ViGEmBus cards.
  assert.ok(driversHtml.includes('id="system-health-card"'));
  assert.ok(driversHtml.includes('id="vdd-health-card"'));
  assert.ok(driversHtml.includes('id="vigem-badge"'));

  // #panel-settings must host #danger-zone-card and must NOT render #btn-save-config.
  assert.ok(settingsHtml.includes('id="danger-zone-card"'));
  assert.ok(!settingsHtml.includes('id="btn-save-config"'), "#btn-save-config must be removed from #panel-settings");
  assert.equal(ui.byId.has("btn-save-config"), false, "#btn-save-config must not exist in DOM");

  // Clicking "Open Drivers & Health" button in readiness bar switches to #panel-drivers.
  assert.equal(ui.byId.get("panel-pair").hidden, false);
  assert.equal(ui.byId.get("panel-drivers").hidden, true);
  ui.byId.get("btn-open-drivers-health").click();
  assert.equal(ui.byId.get("panel-pair").hidden, true);
  assert.equal(ui.byId.get("panel-drivers").hidden, false);

  // Driver controls in #panel-drivers continue sending expected IPC messages.
  ui.clearPosted();
  ui.byId.get("btn-refresh-usb").click();
  ui.byId.get("btn-refresh-vigem").click();
  assert.deepEqual(ui.postedMessages, [
    { type: "refresh_usb" },
    { type: "request_state" },
  ]);

  // Degraded service or display health surfaces warning badges in sidebar and readiness bar.
  const navDriversBadge = ui.byId.get("nav-drivers-badge");
  const readinessWarn = ui.byId.get("readiness-warning-badge");
  const readinessCard = ui.byId.get("readiness-summary-card");

  // Healthy state hides warning badges.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    health: {
      service: { state: "service-ready" },
      usb: { state: "no-device" },
    },
    vdd_health: {
      driver_kind: "none",
      state: "missing",
      reason_code: "no_driver_found",
      checked_generation: 1,
    },
  }));
  assert.equal(navDriversBadge.hidden, true);
  assert.equal(readinessWarn.hidden, true);
  assert.equal(readinessCard.getAttribute("data-degraded"), "false");

  // Degraded service surfaces warning badges.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    health: {
      service: { state: "stopped" },
      usb: { state: "no-device" },
    },
    vdd_health: {
      driver_kind: "none",
      state: "missing",
      reason_code: "no_driver_found",
      checked_generation: 2,
    },
  }));
  assert.equal(navDriversBadge.hidden, false);
  assert.equal(readinessWarn.hidden, false);
  assert.equal(readinessCard.getAttribute("data-degraded"), "true");

  // Healthy service + degraded VDD display health still surfaces warning badges.
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    health: {
      service: { state: "service-ready" },
      usb: { state: "no-device" },
    },
    vdd_health: {
      driver_kind: "mtt_vdd",
      state: "need-reboot",
      reason_code: "devnode_need_restart",
      checked_generation: 3,
    },
  }));
  assert.equal(navDriversBadge.hidden, false);
  assert.equal(readinessWarn.hidden, false);
  assert.equal(readinessCard.getAttribute("data-degraded"), "true");

  // Two-click confirmation guard for Revoke All Authorized Devices still works in #panel-settings.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    authorized_peer_count: 2,
    can_revoke_authorized_peers: true,
  }));
  const dangerCard = ui.byId.get("danger-zone-card");
  const btnRevokeAll = ui.byId.get("btn-revoke-all");
  const btnRevokeCancel = ui.byId.get("btn-revoke-cancel");
  assert.equal(dangerCard.hidden, false);
  ui.clearPosted();
  btnRevokeAll.click();
  assert.equal(ui.postedMessages.length, 0, "first click must only arm confirmation");
  assert.equal(btnRevokeCancel.hidden, false);
  assert.match(btnRevokeAll.textContent, /Click again/i);
  btnRevokeAll.click();
  assert.deepEqual(ui.postedMessages, [{ type: "revoke_all_authorized_peers" }]);
});

// 10. Validated auto-save on blur and Enter for opt-relay and opt-port with inline feedback.
check("opt-relay and opt-port validate on blur and Enter, rejecting invalid values and auto-saving valid values", () => {
  const ui = createUiHarness();
  ui.emitFromHost(makeSnapshot({
    config: {
      language: "en",
      custom_relay_url: "",
      port: 47890,
    },
  }));
  ui.clearPosted();

  const optRelay = ui.byId.get("opt-relay");
  const relayErr = ui.byId.get("opt-relay-error");
  const optPort = ui.byId.get("opt-port");
  const portErr = ui.byId.get("opt-port-error");
  const saveStatus = ui.byId.get("settings-save-status");

  // 10a. Non-HTTPS relay URL is rejected on blur without calling save_config.
  optRelay.value = "http://insecure.relay.example";
  optRelay.dispatchEvent("blur");
  assert.equal(ui.postedMessages.length, 0, "non-HTTPS relay URL must not post save_config");
  assert.equal(relayErr.hidden, false);
  assert.match(relayErr.textContent, /https:\/\//i);
  assert.ok(optRelay.classList.contains("is-invalid"));
  assert.equal(saveStatus.hidden, false);
  assert.ok(saveStatus.classList.contains("is-error"));

  // Periodic snapshot must not silently wipe an invalid draft while error is shown.
  ui.emitFromHost(makeSnapshot({
    config: { language: "en", custom_relay_url: "", port: 47890 },
  }));
  assert.equal(optRelay.value, "http://insecure.relay.example");

  // 10b. Valid HTTPS relay URL saves on Enter and does not double-save on subsequent blur.
  optRelay.value = "https://relay.example.com";
  optRelay.dispatchEvent("input");
  assert.equal(relayErr.hidden, true);
  optRelay.dispatchEvent("keydown", { key: "Enter" });
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "save_config");
  assert.equal(ui.postedMessages[0].config.custom_relay_url, "https://relay.example.com");
  assert.equal(saveStatus.hidden, false);
  assert.ok(!saveStatus.classList.contains("is-saved"));
  assert.match(saveStatus.textContent, /Saving/i);

  optRelay.dispatchEvent("blur");
  assert.equal(ui.postedMessages.length, 1, "blur after Enter must not double-post save_config");

  saveResult(ui, ui.postedMessages[0]);
  assert.ok(saveStatus.classList.contains("is-saved"));
  assert.match(saveStatus.textContent, /Saved/i);

  // 10c. Clearing relay URL (optional field) saves empty string on blur.
  ui.clearPosted();
  optRelay.value = "   ";
  optRelay.dispatchEvent("blur");
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].config.custom_relay_url, "");

  saveResult(ui, ui.postedMessages[0]);

  // 10d. Invalid ports (out of range or non-integer) are rejected without calling save_config.
  for (const badPort of ["80", "1023", "65536", "abc", "47890.5", ""]) {
    ui.clearPosted();
    optPort.value = badPort;
    optPort.dispatchEvent("blur");
    assert.equal(ui.postedMessages.length, 0, `invalid port '${badPort}' must not post save_config`);
    assert.equal(portErr.hidden, false);
    assert.ok(optPort.classList.contains("is-invalid"));
  }

  // 10e. Valid port saves on blur and shows inline Saved confirmation.
  ui.clearPosted();
  optPort.value = "48123";
  optPort.dispatchEvent("input");
  optPort.dispatchEvent("blur");
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "save_config");
  assert.equal(ui.postedMessages[0].config.port, 48123);
  assert.equal(portErr.hidden, true);
  assert.equal(saveStatus.hidden, false);
  assert.ok(!saveStatus.classList.contains("is-saved"));
  saveResult(ui, ui.postedMessages[0]);
  assert.ok(saveStatus.classList.contains("is-saved"));
});

check("failed and superseded saves never overwrite newer drafts or claim success", () => {
  const ui = createUiHarness();
  const original = makeSnapshot({ config: { language: "en" }, listening_port: 47890 });
  ui.emitFromHost(original);
  ui.clearPosted();
  const status = ui.byId.get("settings-save-status");
  const launch = ui.byId.get("opt-launch");
  const port = ui.byId.get("opt-port");
  const retry = ui.byId.get("btn-retry-settings");
  launch.checked = true;
  launch.dispatchEvent("change");
  const first = ui.postedMessages[0];
  assert.ok(Number.isSafeInteger(first.request_id));
  assert.ok(!status.classList.contains("is-saved"));
  port.value = "49001";
  port.dispatchEvent("input");
  port.dispatchEvent("blur");
  const second = ui.postedMessages[1];
  assert.ok(second.request_id > first.request_id);
  saveResult(ui, first);
  ui.emitFromHost(original);
  assert.equal(launch.checked, true);
  assert.equal(port.value, "49001");
  assert.ok(!status.classList.contains("is-saved"));
  saveResult(ui, second, null);
  assert.ok(status.classList.contains("is-error"));
  assert.equal(retry.hidden, false);
  ui.emitFromHost(original);
  assert.equal(launch.checked, true);
  assert.equal(port.value, "49001");
  retry.click();
  const third = ui.postedMessages[2];
  assert.deepEqual(third.config, second.config);
  assert.ok(third.request_id > second.request_id);
  port.value = "49002";
  port.dispatchEvent("input");
  saveResult(ui, third);
  assert.equal(port.value, "49002");
  assert.ok(!status.classList.contains("is-saved"));
  port.dispatchEvent("blur");
  const latest = ui.postedMessages[3];
  saveResult(ui, latest);
  saveResult(ui, first, null);
  assert.ok(status.classList.contains("is-saved"));
  assert.equal(retry.hidden, true);
  assert.equal(port.value, "49002");
  assert.equal(ui.byId.get("kv-port").textContent, "47890");
  assert.match(ui.byId.get("conn-details-preview").textContent, /:47890$/);
  assert.match(ui.byId.get("port-activation").textContent, /restart/i);
  ui.emitFromHost(makeSnapshot({ config: latest.config, listening_port: 49002 }));
  assert.equal(ui.byId.get("kv-port").textContent, "49002");
  assert.equal(ui.byId.get("port-activation").hidden, true);
  ui.emitFromHost(makeSnapshot({ config: latest.config, listening_port: 47999, service_mode_active: true }));
  assert.equal(port.value, "49002");
  assert.equal(ui.byId.get("kv-port").textContent, "47999");
  assert.match(ui.byId.get("port-activation").textContent, /service/i);
});

check("lost save result leaves the draft retryable and a late result cannot undo it", () => {
  const ui = createUiHarness();
  const original = makeSnapshot({ config: { language: "en" }, listening_port: null });
  ui.emitFromHost(original);
  assert.equal(ui.byId.get("kv-port").textContent, "—");
  assert.match(ui.byId.get("port-activation").textContent, /service/i);
  ui.clearPosted();
  const relay = ui.byId.get("opt-relay");
  relay.value = "HTTPS://relay.example.com/";
  relay.dispatchEvent("input");
  relay.dispatchEvent("keydown", { key: "Enter" });
  const first = ui.postedMessages[0];
  assert.equal(first.config.custom_relay_url, "https://relay.example.com");
  ui.runTimer(10000);
  const retry = ui.byId.get("btn-retry-settings");
  assert.equal(retry.hidden, false);
  ui.emitFromHost(original);
  assert.equal(relay.value, first.config.custom_relay_url);
  retry.click();
  saveResult(ui, first);
  const status = ui.byId.get("settings-save-status");
  assert.ok(!status.classList.contains("is-saved"));
  saveResult(ui, ui.postedMessages[1]);
  assert.ok(status.classList.contains("is-saved"));
  relay.dispatchEvent("blur");
  assert.equal(ui.postedMessages.length, 2);
});

check("update channel change clears stale update result, duplicate check clicks are ignored, and live phases reset status classes", () => {
  const ui = createUiHarness();
  ui.emitFromHost(makeSnapshot({
    version: "0.9.0-rc.2",
    build: "60",
    config: { language: "zh-Hans", update_channel: "stable" },
  }));
  const btnCheck = ui.byId.get("btn-check-updates");
  const btnInstall = ui.byId.get("btn-install-update");
  const statusEl = ui.byId.get("update-status");
  const updatePill = ui.byId.get("update-pill");
  const optChannel = ui.byId.get("opt-channel");

  ui.clearPosted();
  btnCheck.click();
  updatePill.click();
  assert.equal(ui.postedMessages.length, 1, "in-flight update check must ignore duplicate trigger from update-pill");

  ui.emitFromHost({
    type: "update_result",
    outcome: {
      kind: "available",
      manifest: { version: "0.9.1", build: "65" },
    },
  });
  assert.equal(btnInstall.hidden, false);
  assert.ok(statusEl.classList.contains("is-ok"));

  // Live update phase transition must clear stale is-ok class when entering checking/downloading.
  ui.emitFromHost(makeSnapshot({
    version: "0.9.0-rc.2",
    build: "60",
    update_status: { phase: "downloading", target_version: "0.9.1", target_build: "65" },
  }));
  assert.equal(statusEl.classList.contains("is-ok"), false);
  assert.equal(statusEl.classList.contains("is-warn"), false);

  // Returning to idle and switching channel clears stale outcome and hides stale install button.
  ui.emitFromHost(makeSnapshot({
    version: "0.9.0-rc.2",
    build: "60",
    update_status: { phase: "idle" },
    config: { language: "zh-Hans", update_channel: "stable" },
  }));
  assert.equal(btnInstall.hidden, false);
  ui.clearPosted();
  optChannel.value = "prerelease";
  optChannel.dispatchEvent("change");
  assert.equal(btnInstall.hidden, true, "switching channel must hide stale install CTA");
  assert.equal(statusEl.classList.contains("is-ok"), false);
  assert.match(statusEl.textContent, /更新通道已切换/);
});

check("tabs sync aria-selected and keyboard navigation, viewer manual form validates empty input, and English locale updates options/placeholders", () => {
  const ui = createUiHarness();
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    vdd_health: {
      state: "missing",
      reason_code: "no_virtual_display_driver",
      driver_kind: "none",
      checked_generation: 1,
      evidence: [],
    },
    active_gamepads: [],
  }));

  // HTML lang + select option + placeholder localization.
  assert.equal(ui.document.documentElement.getAttribute("lang"), "en");
  assert.equal(ui.byId.get("v-name").placeholder, "e.g., Office Windows / MacBook Pro");
  const channelOptions = ui.document.querySelectorAll("[data-en]").filter((el) => el.tagName === "OPTION");
  assert.ok(channelOptions.some((o) => o.textContent === "Prerelease (RC)"));
  assert.ok(channelOptions.some((o) => o.textContent === "Match Display Aspect (Recommended)"));

  // Redundant missing-driver badge and empty ViGEmBus row stay hidden.
  assert.equal(ui.byId.get("display-driver").hidden, true);
  assert.equal(ui.byId.get("vigem-active-row").hidden, true);

  // Tab aria-selected + ArrowDown keyboard navigation.
  const tabPair = ui.byId.get("tab-pair");
  const tabViewer = ui.byId.get("tab-viewer");
  tabPair.dispatchEvent("keydown", { key: "ArrowDown" });
  assert.equal(tabPair.getAttribute("aria-selected"), "false");
  assert.equal(tabViewer.getAttribute("aria-selected"), "true");
  assert.equal(ui.byId.get("panel-viewer").hidden, false);

  // Viewer manual form opens, rejects empty address+P2P with toast, and cancels cleanly.
  ui.clearPosted();
  ui.byId.get("btn-viewer-toggle-manual").click();
  assert.equal(ui.byId.get("viewer-manual-card").hidden, false);
  ui.byId.get("btn-viewer-save-connect").click();
  assert.equal(ui.postedMessages.length, 0, "empty manual viewer form must not post viewer_save_manual");
  assert.equal(ui.byId.get("toast").hidden, false);
  assert.ok(ui.byId.get("toast").classList.contains("is-error"));

  ui.byId.get("v-addr").value = "192.168.1.50:47890";
  ui.byId.get("btn-viewer-save-only").click();
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "viewer_save_manual");
  assert.equal(ui.byId.get("viewer-manual-card").hidden, true, "valid submit closes manual viewer card");
});

check("virtual_display_as_primary defaults false, syncs from host snapshot, and posts save_config on toggle", () => {
  const ui = createUiHarness();
  const toggle = ui.byId.get("opt-virtual-display-as-primary");
  assert.ok(toggle, "missing #opt-virtual-display-as-primary toggle");

  // 1. Snapshot omitting virtual_display_as_primary keeps toggle unchecked (opt-in default false).
  const omittedSnap = makeSnapshot();
  delete omittedSnap.config.virtual_display_as_primary;
  ui.emitFromHost(omittedSnap);
  assert.equal(toggle.checked, false, "virtual_display_as_primary must default to false");

  // 2. Enabling toggle posts save_config with virtual_display_as_primary: true.
  ui.clearPosted();
  toggle.checked = true;
  toggle.dispatchEvent("change");
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "save_config");
  assert.equal(ui.postedMessages[0].config.virtual_display_as_primary, true);
  saveResult(ui, ui.postedMessages[0]);

  // 3. Host snapshot with virtual_display_as_primary: false syncs cleanly back to unchecked.
  ui.emitFromHost(makeSnapshot({ config: { virtual_display_as_primary: false } }));
  assert.equal(toggle.checked, false);

  // 4. Host snapshot with virtual_display_as_primary: true syncs checked, and disabling saves false.
  ui.emitFromHost(makeSnapshot({ config: { virtual_display_as_primary: true, language: "en" } }));
  assert.equal(toggle.checked, true);
  const enLabels = ui.document.querySelectorAll("[data-en]").map((el) => el.textContent);
  assert.ok(
    enLabels.some((t) => /Temporarily Set Virtual Display as Primary/.test(t)),
    "English label for virtual_display_as_primary must render"
  );
  ui.clearPosted();
  toggle.checked = false;
  toggle.dispatchEvent("change");
  assert.equal(ui.postedMessages.length, 1);
  assert.equal(ui.postedMessages[0].type, "save_config");
  assert.equal(ui.postedMessages[0].config.virtual_display_as_primary, false);
});

// 15. 4-Row Task Readiness Summary (#panel-drivers), progressive disclosure drawers, and honest VDD differentiation.
check("4-row Task Readiness Summary translates driver/service/USB diagnostics into honest task states and wires inline actions", () => {
  const MTT_URL = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases";
  const ADB_URL = "https://developer.android.com/tools/releases/platform-tools";
  const VIGEM_URL = "https://github.com/nefarius/ViGEmBus/releases/latest";
  const ui = createUiHarness();

  const overallBadge = ui.byId.get("task-readiness-overall-badge");
  const remoteBadge = ui.byId.get("task-remote-badge");
  const remoteDesc = ui.byId.get("task-remote-desc");
  const btnTaskRepair = ui.byId.get("btn-task-repair-service");
  const vddBadge = ui.byId.get("task-vdd-badge");
  const vddDesc = ui.byId.get("task-vdd-desc");
  const btnTaskVdd = ui.byId.get("btn-task-vdd-install");
  const gpBadge = ui.byId.get("task-gamepad-badge");
  const btnTaskGp = ui.byId.get("btn-task-vigem-install");
  const usbBadge = ui.byId.get("task-usb-badge");
  const btnTaskAdb = ui.byId.get("btn-task-adb-install");
  const vddDrawer = ui.byId.get("vdd-health-card");
  const sysDrawer = ui.byId.get("system-health-card");
  const vigemDrawer = ui.byId.get("vigem-driver-card");

  // Default healthy boot keeps engineering detail drawers collapsed.
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    vigem_installed: false,
    health: {
      service: { state: "service-ready", reason: "ready", identity_trusted: true },
      usb: { state: "no-device" },
    },
    vdd_health: {
      driver_kind: "none",
      state: "missing",
      reason_code: "no_driver_found",
      checked_generation: 1,
    },
  }));
  assert.equal(vddDrawer.open, false, "healthy VDD drawer starts collapsed");
  assert.equal(sysDrawer.open, false, "healthy system/USB drawer starts collapsed");
  assert.equal(vigemDrawer.open, false, "ViGEmBus drawer starts collapsed");
  assert.equal(overallBadge.textContent, "核心功能可用");
  assert.equal(remoteBadge.textContent, "可用");
  assert.equal(vddBadge.textContent, "可选安装");
  assert.equal(btnTaskVdd.hidden, false);
  assert.equal(gpBadge.textContent, "可选安装");
  assert.equal(btnTaskGp.hidden, false);
  assert.equal(usbBadge.textContent, "等待接入");
  assert.equal(btnTaskAdb.hidden, true);
  assert.equal(btnTaskRepair.hidden, true);

  // Inline install buttons route to trusted official driver URLs and arm focus re-scan.
  ui.clearPosted();
  btnTaskVdd.click();
  btnTaskGp.click();
  assert.deepEqual(ui.postedMessages, [
    { type: "open_external_url", url: MTT_URL },
    { type: "open_external_url", url: VIGEM_URL },
  ]);
  ui.clearPosted();
  ui.emitWindowEvent("focus");
  assert.deepEqual(ui.postedMessages, [{ type: "refresh_displays" }]);

  // Honest state differentiation: driver installed + detached != currently serving virtual display!
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    serving_display_mode: "primary",
    vigem_installed: true,
    active_gamepads: [{ slot: 0, kind: "xbox360" }],
    health: {
      service: { state: "service-ready", reason: "ready", identity_trusted: true },
      usb: { state: "wired-streaming" },
    },
    vdd_health: {
      driver_kind: "mtt_vdd",
      state: "installed",
      reason_code: "driver_installed_detached",
      checked_generation: 2,
    },
  }));
  assert.equal(vddBadge.textContent, "可用 · 按需启用");
  assert.match(vddDesc.textContent, /当前服务主显示器，未启用虚拟屏/);
  assert.equal(btnTaskVdd.hidden, true);
  assert.equal(gpBadge.textContent, "使用中 (1)");
  assert.equal(btnTaskGp.hidden, true);
  assert.equal(usbBadge.textContent, "已连接 · 传输中");

  // Active session actually serving virtual display transitions to "正在使用" / "In Use".
  ui.emitFromHost(makeSnapshot({
    config: { language: "en" },
    serving_display_mode: "virtual",
    display: { active_monitor_name: "Virtual Display", width: 2560, height: 1600, scale: 2, has_virtual_display: true },
    session: { connected: true, client_name: "Galaxy Tab S9", rtt_ms: 4 },
    vigem_installed: true,
    active_gamepads: [],
    health: {
      service: { state: "service-ready", reason: "ready", identity_trusted: true },
      usb: { state: "bridge-ready" },
    },
    vdd_health: {
      driver_kind: "mtt_vdd",
      state: "active",
      reason_code: "virtual_monitor_ready",
      checked_generation: 3,
    },
  }));
  assert.equal(remoteBadge.textContent, "In Use");
  assert.equal(vddBadge.textContent, "In Use");
  assert.equal(gpBadge.textContent, "Ready");
  assert.equal(usbBadge.textContent, "Connected");

  // Degraded service + missing ADB + VDD need-reboot auto-expand detail drawers and surface inline repair/ADB actions.
  ui.emitFromHost(makeSnapshot({
    config: { language: "zh-Hans" },
    pairing_token: null,
    qr_svg: "",
    pairing_json: "",
    can_copy_pairing: false,
    health: {
      service: { state: "stopped", reason: "service_stopped", identity_trusted: false },
      usb: { state: "missing-tool" },
    },
    vdd_health: {
      driver_kind: "mtt_vdd",
      state: "need-reboot",
      reason_code: "devnode_need_restart",
      checked_generation: 4,
    },
  }));
  assert.equal(overallBadge.textContent, "需要关注");
  assert.equal(remoteBadge.textContent, "需要修复");
  assert.equal(btnTaskRepair.hidden, false);
  assert.equal(btnTaskAdb.hidden, false);
  assert.equal(vddDrawer.open, true, "degraded VDD state must auto-open VDD drawer");
  assert.equal(sysDrawer.open, true, "degraded service/USB state must auto-open system drawer");

  ui.clearPosted();
  btnTaskRepair.click();
  btnTaskAdb.click();
  assert.deepEqual(ui.postedMessages, [
    { type: "repair_service" },
    { type: "open_external_url", url: ADB_URL },
  ]);
});

// 16. Grouped Settings (#panel-settings) progressive disclosure, extension hook, and unified cross-platform terminology.
check("Settings separates General vs Network & Security with clean extension hook, and standardized terminology holds in zh/en", () => {
  const ui = createUiHarness();

  // Extension slot exists, is hidden by default, and contains zero Pro/Live business logic leak in Vela base.
  const extSlot = ui.byId.get("settings-extension-slot");
  assert.ok(extSlot, "missing #settings-extension-slot extension hook in #panel-settings");
  assert.equal(extSlot.hidden, true);
  assert.ok(!/Vela Live|live-credentials-card|GEMINI_API_KEY/i.test(indexHtml), "OSS Vela index.html must remain zero-leak");

  // No stale mixed terminology remains in windows/ui/index.html.
  for (const forbidden of ["复制配对 JSON", "Copy Pairing JSON", "控制其他电脑", "粘贴配对码并连接"]) {
    assert.ok(!indexHtml.includes(forbidden), `stale terminology '${forbidden}' must be replaced in index.html`);
  }

  // Verify Chinese canonical terminology.
  ui.emitFromHost(makeSnapshot({
    config: {
      language: "zh-Hans",
      port: 47890,
      custom_relay_url: "https://relay.surfire.example",
      auto_detach_virtual_display: true,
      virtual_display_as_primary: true,
    },
  }));
  assert.equal(ui.byId.get("pair-page-title").textContent, "此电脑");
  assert.equal(ui.byId.get("btn-copy-qr").textContent, "复制配对信息");
  assert.equal(ui.byId.get("btn-viewer-paste-connect").textContent, "粘贴并连接");
  assert.match(ui.byId.get("tab-viewer").getAttribute("aria-controls"), /^panel-viewer$/);
  assert.equal(ui.byId.get("settings-vdd-advanced-meta").textContent, "自动回收 · 临时主屏");
  assert.equal(ui.byId.get("network-advanced-meta").textContent, "UDP :47890 · 自定义中继");

  // Validation failure on opt-relay auto-expands #network-advanced-disclosure so error is visible.
  const netAdv = ui.byId.get("network-advanced-disclosure");
  assert.equal(netAdv.open, false);
  const optRelay = ui.byId.get("opt-relay");
  optRelay.value = "http://invalid-plain-http.example";
  optRelay.dispatchEvent("blur");
  assert.equal(netAdv.open, true, "validation error must auto-expand network advanced disclosure");

  // Verify English canonical terminology.
  ui.document.activeElement = null;
  optRelay.value = "https://relay.surfire.example";
  optRelay.dispatchEvent("input");
  optRelay.dispatchEvent("blur");
  saveResult(ui, ui.postedMessages[ui.postedMessages.length - 1]);
  ui.emitFromHost(makeSnapshot({ config: { language: "en", port: 47890, custom_relay_url: "" } }));
  assert.equal(ui.byId.get("pair-page-title").textContent, "This Computer");
  assert.equal(ui.byId.get("btn-copy-qr").textContent, "Copy Pairing Info");
  assert.equal(ui.byId.get("btn-viewer-paste-connect").textContent, "Paste & Connect");
  assert.equal(ui.byId.get("network-advanced-meta").textContent, "UDP :47890");
});

// 17. Single update truth (`update_available_version`), drawer badge parity without sub-objects,
//     robust OS/language/mDNS normalization, and stripped English `(Installed)` suffixes.
check("background update_available_version renders About install CTA, drawers resolve without health sub-objects, and Viewer/Settings normalize edge inputs", () => {
  const ui = createUiHarness();

  // 1. Background `update_available_version` without prior `update_result` surfaces Install CTA as primary!
  ui.emitFromHost(makeSnapshot({
    version: "0.9.0",
    build: "68",
    silent_update_supported: true,
    update_available_version: "0.9.1",
    service_mode_active: true,
    vdd_driver: "MTT Virtual Display Driver (Installed)",
    config: { language: "zh-CN" }, // variant zh-CN must normalize to zh-Hans without blanking <select>
    saved_hosts: [
      { id: "h1", name: "MacBook-Pro-M4", host_os: "mac", tailscale_ip: "100.64.0.18", port: 47890 },
      { id: "h2", name: "Dev-Workstation", host_os: "unknown" },
    ],
    discovered_hosts: [
      { name: "Mac-Mini-M4", host_os: "darwin", port: 47890 }, // missing lan_ip & tailscale_ip
    ],
  }));

  // `#opt-lang` normalized to "zh-Hans" (never empty).
  assert.equal(ui.byId.get("opt-lang").value, "zh-Hans");
  assert.equal(ui.byId.get("service-mode-pill").textContent, "后台服务 · 支持锁屏与 UAC");

  // About tab shows v0.9.1 banner + primary Install CTA straight from `update_available_version`.
  const btnInstall = ui.byId.get("btn-install-update");
  const btnCheck = ui.byId.get("btn-check-updates");
  const updateStatus = ui.byId.get("update-status");
  assert.equal(btnInstall.hidden, false);
  assert.equal(btnInstall.className, "btn primary");
  assert.equal(btnCheck.className, "btn secondary");
  assert.match(updateStatus.textContent, /0\.9\.1/);

  // Drivers drawers resolve from snapshot truth even when `vdd_health` and `health` are omitted,
  // and Row 2 strips English `(Installed)`.
  assert.equal(ui.byId.get("vdd-health-state").textContent, "已安装 · 未启用");
  assert.equal(ui.byId.get("service-health-badge").textContent, "后台服务就绪");
  assert.doesNotMatch(ui.byId.get("task-vdd-desc").textContent, /\(Installed\)/i);
  assert.match(ui.byId.get("task-vdd-desc").textContent, /MTT VDD/);

  // Discovered host with missing IPs never renders `undefined:47890`, and `mac`/`darwin` normalize to `macOS`
  // while `unknown` omits a misleading `PC` badge.
  const mdnsRow = ui.byId.get("viewer-mdns-list").children[0];
  const mdnsLeft = mdnsRow.children[0];
  const mdnsTitleRow = mdnsLeft.children[0];
  const mdnsSub = mdnsLeft.children[1];
  assert.doesNotMatch(mdnsSub.textContent, /undefined/);
  assert.match(mdnsSub.textContent, /地址解析中/);
  assert.equal(mdnsTitleRow.children[1].textContent, "macOS");

  const savedCards = ui.byId.get("viewer-saved-grid").children;
  const macTitleRow = savedCards[0].children[0].children[0].children[0];
  assert.equal(macTitleRow.children[1].textContent, "macOS");
  const unknownTitleRow = savedCards[1].children[0].children[0].children[0];
  assert.equal(unknownTitleRow.children.length, 1, "unknown host_os must omit OS badge instead of showing PC");
  const unknownSub = savedCards[1].children[0].children[0].children[1];
  assert.doesNotMatch(unknownSub.textContent, /^--$/);
});

console.log(`[vela] Windows UI IPC contract passed (${assertionsRun} contract suites verified).`);
