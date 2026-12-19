# Vela 分层验证与真机验收矩阵（v0.7.4+ Layered Verification Matrix）

> 本文档严格区分 **自动化 / CI 验证（Automated / CI-Verified）** 与 **真实硬件手工验收（Live-Hardware-Verified）**。自动化 L1–L4 门禁覆盖协议不变量、故障注入、真实 OS 边界与打包产物元数据，但**不能替代真实 macOS、Windows 与 Android 硬件上的端到端闭环验收**。

---

## 1. 四层自动化 CI 验证矩阵（Automated / CI-Verified）

以下 L1–L4 验证均在 CI（`.github/workflows/ci.yml`、`.github/workflows/soak.yml`、`.github/workflows/release.yml`）或本地无真机环境下自动运行，**通过不代表真机硬件已签核**：

| 层级 | 验证目标 | 关键测试 / 脚本 | 执行入口 | 状态 |
| :--- | :--- | :--- | :--- | :--- |
| **L1 Unit** | 协议编解码、状态机、键位/令牌、跨端一致性与隐私门禁 | `vela-protocol` 黄金向量、`vela-transport`（RFC 9000 `1200B`、取消安全 `ControlFrameReader`、配对轮换、`gop_id` 围栏）、`vela-rfb`、`vela-ffi`；macOS `swift test`；Windows `cargo test`；Android `testDebugUnitTest`；`check-version-sync.py`、`check-design-tokens.py`、`collect-baseline.py --self-test`、`privacy-scan.sh`、`cmp vela_ffi.h` | `ci.yml`（每次 PR / Push） | Automated / CI |
| **L2 Chaos / Fake-OS / Stale-CDN** | 代理抖动、假连接、伪造 ADB 拓扑与过时 CDN 源回退 | Rust `chaos_and_soak`（非 ignored 快速套件）、`chaos_rfb`、`rtc_chaos_profiles`、`rtc_quic_e2e_perf_gate`（加密 QUIC + UDP Chaos Proxy `<=1200B`）；macOS `UsbAdbBridgeIntegrationTests`；Android `VelaUpdateCheckerTest`；脚本自检 `e2e-android-adb.sh --self-test`、`e2e-windows-remote-smoke.sh --self-test` | `ci.yml`（每次 PR / Push） / Pre-RC | Automated / CI |
| **L3 Real OS-Boundary** | 真实 OS API / 渲染 / IPC 边界（非纯 mock） | macOS `OsBoundaryIntegrationTests`；Windows Win32 GDI CJK 胶囊单测 + `scripts/test-windows-ui-ipc.mjs`（经 `check-site-and-ui.py --require-node` 强制执行）；Android `AndroidOsBoundaryRobolectricTest` | `ci.yml`（每次 PR / Push） | Automated / CI |
| **L4 Nightly / Pre-GA Soak & Artifact** | 长时间稳定性压测 + 真实码流基准 + 真实打包产物元数据校验 | `.github/workflows/soak.yml`（90s USB 稳态 + 60s 丢包 WAN，执行 `chaos_and_soak -- --ignored --nocapture`）；`scripts/run-vela-rtc-rdbench.py`（加密 QUIC + 真实 H.264 码流 + 未修改 `rd-bench`）；`scripts/verify-artifact-metadata.py`（校验 DMG/ZIP/EXE/APK/清单版本、签名与元数据） | `soak.yml`（每日定时 / 手动触发）+ Pre-Major-Release + `ci.yml` & `release.yml` | Automated / CI |

---

## 2. Tier A — 5 分钟 Pre-RC 快速门禁（5-Minute Pre-RC Fast Gate）

适用于每个 PR / RC 候选版本，在提交或打 RC Tag 前执行：

### 2.1 自动化快速命令（本机可立即执行）
```sh
# 1. 跨端静态一致性、Windows UI IPC 路由与隐私扫描
python3 -B scripts/check-version-sync.py
python3 -B scripts/check-design-tokens.py
python3 -B scripts/check-site-and-ui.py --require-node
python3 -B scripts/verify-artifact-metadata.py --self-test
python3 -B scripts/collect-baseline.py --self-test
./scripts/privacy-scan.sh

# 2. 端到端硬件脚本自检（验证无真机依赖的参数解析与报告路径）
./scripts/e2e-android-adb.sh --self-test
./scripts/e2e-windows-remote-smoke.sh --self-test

# 3. 按改动模块跑对应 L1/L2/L3 回归（示例）
cargo test --manifest-path core/Cargo.toml --locked --workspace
# macOS 改动: (cd macos && swift test -Xswiftc -warnings-as-errors)
# Windows 改动: cargo test --manifest-path windows/Cargo.toml --locked
# Android 改动: (cd android && ./gradlew :app:testDebugUnitTest)
```

### 2.2 针对性真机快检（1–2 项，覆盖本次 PR 改动路径）
- 仅挑选与当前 PR 直接相关的 **1–2 项**真机闭环确认（如 USB 路径改动跑 `./scripts/e2e-android-adb.sh`；Windows 宿主/服务改动跑 `./scripts/e2e-windows-remote-smoke.sh`；渲染/输入改动做一次实际连接 + 旋转/输入验证）。
- 若本次 PR 涉及打包产物结构或版本注入，额外对产出的包运行 `python3 -B scripts/verify-artifact-metadata.py`。

### 2.3 发版前传输性能防退化门禁（Pre-Release Performance Non-Regression Gate）

> **边界声明**：以下 Chaos Proxy 与 `rd-bench` 门禁用于确定性验证 **真实加密 QUIC（`VelaServer` + `VelaSession`）+ `vela-rtc` + 真实 H.264 码流 + 因果 VSync 解码** 并锁定不退化底线，**不能替代**跨洲物理公网（如东京↔比利时）与真实 5G 基站上的实测验收。

1. **快速加密 QUIC 端到端性能门禁（每次 RC / 大版本必跑，~26s）**
   ```sh
   # 使用 --test-threads=1 避免 3 个真实墙钟测试互相抢占 CPU 造成假性 GOP 丢帧
   cargo test --manifest-path core/Cargo.toml -p vela-transport \
     --test rtc_quic_e2e_perf_gate -- --nocapture --test-threads=1
   ```
   - 覆盖 `wan_150ms_1pct`、`mobile_5g_60ms_spikes`、`eu240_2pct` 三个场景；强制校验 `max_udp_bytes <= 1200 B`（RFC 9000 下限），并断言 FPS / GCC 码率 / 尾延迟底线（`v0.8` 实测：`60.00 fps / 300/300` × 3，`eu240_2pct p95 = 211.4 ms`，`wan_150ms_1pct p95 = 94.4 ms`，`gcc = 13.5–18.2 Mbps`，`max_udp = 1200 B`）。

2. **完整真实码流 `rd-bench` 性能基线门禁（每个大版本 `v0.8+` 发版前必跑，~3min）**
   ```sh
   python3 scripts/run-vela-rtc-rdbench.py \
     --rd-bench-dir <rd-bench-path> \
     --out-dir <out-dir> \
     --profiles lan_60,lan_120,5g_60ms,wan_150ms_1pct,eu240_2pct,eu240_3pct
   ```
   以下为 `v0.8` 实测合成 Chaos Proxy 基线及后续大版本**防退化底线**（`1280×720` H.264 22s 4 阶段码流、`--max-kbps 25000`、未修改 `rd-bench analyze`）：

| Profile | Active Mode | `v0.8` 实测 Delivered FPS | `v0.8` Drop % | Freezes (>200ms) | 后续大版本防退化底线 |
| :--- | :--- | ---: | ---: | ---: | :--- |
| **`lan_60`** | `StreamPerFrame` | `59.95` | `0.00%` | `0` | `>= 59.0 fps`，`0` freezes，`max_udp <= 1200 B` |
| **`lan_120`** | `StreamPerFrame` | `119.77` | `0.04%` | `0` | `>= 118.0 fps`，`0` freezes，`max_udp <= 1200 B` |
| **`5g_60ms`** | `VelaRtc` | `46.27` | `22.90%` | `3` (`1533 ms`) | `>= 42.0 fps`（目标持续优化至 `>= 50 fps`），`max_udp <= 1200 B` |
| **`wan_150ms_1pct`** | `VelaRtc` | `57.18` (`60.00` transport) | `4.56%` | `1` (`233 ms`) | `>= 52.0 fps`，`<= 2` freezes，`max_udp <= 1200 B` |
| **`eu240_2pct`** | `VelaRtc` | `56.27` (`59.95` transport) | `7.62%` | `1` (`433 ms`) | `>= 50.0 fps`，`<= 2` freezes，`max_udp <= 1200 B` |
| **`eu240_3pct`** | `VelaRtc` | `54.45` (`59.95` transport) | `9.25%` | `1` (`433 ms`) | `>= 48.0 fps`，`<= 2` freezes，`max_udp <= 1200 B` |

---

## 3. Tier B — 15 分钟 Pre-GA 野生环境真机门禁（15-Minute Pre-GA Wild-Matrix Hardware Gate）

适用于 **GA 正式版发版前**，聚焦真实用户最高风险的 4 类非默认硬件/网络环境。未在真实设备完成前一律标记 `Pending Live-Hardware Sign-Off`：

| 编号 | 野生环境场景 | 可执行验证步骤 | 通过标准（Pass Criteria） | 自动化辅助 | 真机签核状态 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **W1** | **Windows 服务 + 交互伴随进程 + USB-C ADB 3 分钟长稳与自愈** | 1. 在 Windows 11/10 x64 启动 `VelaHostService`（Session 0）+ 交互式 Companion（用户会话）；<br>2. 通过 USB-C 连接 Android 设备并运行 `./scripts/e2e-windows-remote-smoke.sh` 与 `./scripts/e2e-android-adb.sh`；<br>3. 持续推流 **>= 3 分钟**，期间拔插一次数据线或手动清除 `adb reverse` 规则，观察自动重建。 | • `adb.exe` 与托盘仅运行在交互用户会话，Service 仅负责特权职责；<br>• 3 分钟内零黑屏卡死、零内存/句柄持续增长；<br>• 拔插线缆或清规则后，`adb reverse` 对账循环自动自愈并恢复出画。 | L2 `UsbAdbBridgeIntegrationTests` / L3 `test-windows-ui-ipc.mjs` / L4 90s USB Soak | **Pending Live-Hardware Sign-Off** |
| **W2** | **5G / TUN 代理（FlClash / Clash）+ 远程锁屏解锁** | 1. Android 开启 5G 与 TUN 代理（FlClash/Clash），连接处于锁屏态的 macOS / Windows 宿主；<br>2. 验证锁屏画面 `BitmapOverlay` 可读性，触发指纹/密码远程解锁（Windows 侧经 `SendSAS` + Winlogon 扫描码）；<br>3. 解锁后持续滚动高动态页面 60 秒观察切回硬件流与丢包恢复。 | • Android 零 `VpnService` 冲突，建连确认真实协议/出画端态（非 TCP `SYN-ACK` 假成功）；<br>• 锁屏画面清晰、指纹/密码解锁一次成功并平滑切入解锁后视频流；<br>• 弱网/丢包不静默丢弃参考 P 帧导致花屏死锁，超 1200 B 隧道边界时备用路径清晰可用。 | L2 `chaos_rfb` & `chaos_and_soak` / L4 60s Lossy WAN Soak | **Pending Live-Hardware Sign-Off** |
| **W3** | **多屏 / 竖屏虚拟副屏切换 + 窗口幂等归位 + Android 侧滑返回防冲突** | 1. 宿主挂接多物理屏，连接后在「物理主屏 ↔ 竖屏虚拟副屏」间往返切换并旋转手机；<br>2. 将主屏应用窗口拉至虚拟副屏操作，然后正常断开及异常断开会话；<br>3. 在 Android 10+ 全面屏手势下测试边缘滑动与国产 ROM 三指手势。 | • 切屏与旋转等待真实 `HostDisplaysUpdate` / `onConfigurationChanged` 端态，零黑屏、零幽灵副屏；<br>• 断开后被拉取窗口幂等归位原显示器与几何位置，不误操作宿主自身进程（`targetPid != selfPid`）；<br>• 不误触发 Android 系统边缘返回或 ROM 三指截屏/分屏手势。 | L3 `OsBoundaryIntegrationTests` & `AndroidOsBoundaryRobolectricTest` | **Pending Live-Hardware Sign-Off** |
| **W4** | **真实 Chrome 离散滚轮 + macOS 快捷键 + LAN↔P2P 漫游 + 更新器检查** | 1. 在真实 Chrome 浏览器中测试离散滚轮滚动、缩放及 macOS 常用快捷键（`⌘C/V/W/Tab` 等）；<br>2. 会话保持期间触发 `LAN ↔ P2P`（或 `LAN ↔ USB`）跨传输漫游；<br>3. 在三端触发应用内「检查更新」，核对版本比对与签名清单校验。 | • Chrome 离散滚轮步进平滑无反向/跳页，快捷键无黏键与焦点错乱；<br>• 跨传输漫游无旧连接晚到帧串流、无假在线死锁；<br>• 更新器正确校验 Ed25519 签名并在 CDN 缓存过期时回退无误。 | L2 `VelaUpdateCheckerTest` / L4 `verify-artifact-metadata.py` | **Pending Live-Hardware Sign-Off** |

> **Pre-GA L4 Soak 门禁**：GA 打标前须确认最近一次 `.github/workflows/soak.yml` 为绿，或在本地执行完整 L4 压测：
> ```sh
> cargo test --manifest-path core/Cargo.toml --locked --test chaos_and_soak -- --ignored --nocapture
> ```

---

## 4. 单变量性能基线规程与真机签核模板

### 4.1 单变量性能基线采集规程（Single-Variable Baseline Protocol）
每次性能回归或调优对比必须遵守**单变量原则**：
1. **固定变量**：同一组物理设备（Apple Silicon Mac / Windows 11 x64 GPU / Android 10+）、同一 OS 版本、同一目标分辨率与刷新率档位（`60 / 90 / 120 Hz`）、同一网络路径与同一屏幕内容负载。
2. **仅变动 1 个实验变量**：例如仅变更码率上限、仅切换捕获后端（`WGC` vs `DXGI`）或仅切换传输路径。
3. **默认零开销、按需开启遥测**：macOS 与 Windows `SessionTelemetry` 默认 `enabled = false`；采集基线时显式开启，每个采样窗口使用 256 槽零堆分配环形缓冲计算精确 nearest-rank `min / p50 / p95 / p99 / max`。
4. **严禁跨窗口平均 P95 / P99**：不同时间窗口或不同设备的 `p95` / `p99` 不可求算术平均（统计上无意义且掩盖尾延迟尖峰）。多段采集必须逐段记录，跨段汇总仅报告精确 `[min, max]` 包络或原始样本合并后的精确分位数。
5. **严格隐私脱敏**：所有基线报告与日志**严禁包含**私网/公网/Tailscale IP、主机名、SSH 别名、设备序列号、本地用户目录路径（`/Users/<name>/`、`C:\Users\<name>\`）或配对令牌。

使用零外部依赖脚本 [`scripts/collect-baseline.py`](../scripts/collect-baseline.py) 采集与汇总：
```sh
# 1. 输出本机脱敏环境快照
python3 -B scripts/collect-baseline.py

# 2. 汇总一个或多个脱敏 SessionTelemetry JSON（绝不平均 P95/P99）
python3 -B scripts/collect-baseline.py \
  --input /tmp/mac-lan-120hz.json \
  --input /tmp/win-lan-120hz.json \
  --format markdown

# 3. 验证解析、包络统计与 PII 脱敏门禁
python3 -B scripts/collect-baseline.py --self-test
```

### 4.2 真机签核记录模板（Release Sign-Off Log）
```text
Release           : v0.7.4 (RC / GA)
Git Commit        : <short-sha>
Hardware Matrix   : <redacted classes only, e.g. Apple Silicon Mac / Windows 11 x64 / Android 14 Phone>
Baseline Report   : <path or link to redacted collect-baseline.py markdown output>

[ ] Tier A (5-Min Pre-RC Fast Gate + targeted live checks)  : PASS / FAIL (notes)
[ ] L4 Soak (soak.yml or ignored chaos_and_soak)            : PASS / FAIL (notes)
[ ] W1 Win Service + Companion + USB-C ADB 3m + self-heal   : PASS / FAIL (notes)
[ ] W2 5G / TUN proxy (FlClash/Clash) + remote unlock       : PASS / FAIL (notes)
[ ] W3 Multi-monitor / portrait VDD + window return + back  : PASS / FAIL (notes)
[ ] W4 Chrome discrete wheel + shortcuts + roam + updater   : PASS / FAIL (notes)
```
