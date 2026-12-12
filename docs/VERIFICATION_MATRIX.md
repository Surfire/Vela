# Vela 性能基线规程与真机验收矩阵（M3 / M5 Verification Matrix）

> 本文档严格区分 **自动化 / CI 门禁验证（Automated / CI-Verified）** 与 **真实硬件手工验收（Live-Hardware Sign-Off）**。单元测试与静态门禁可以证明协议边界、状态机不变量与色值对比度，但**不能替代真实 macOS、Windows 与 Android 硬件上的端到端闭环验收**。

---

## 1. M3 单变量性能基线采集规程（Single-Variable Baseline Protocol）

### 1.1 实验控制原则
每次性能回归或调优对比必须遵守**单变量原则**：
1. **固定变量**：同一组物理设备（例如 Apple Silicon Mac / Windows 11 GPU / Android 10+ 手机或平板）、同一操作系统版本、同一目标分辨率与刷新率档位（`60 / 90 / 120 Hz`）、同一网络路径（LAN 5GHz / USB-C `adb reverse` / 5G IPv6 / Tailscale / `iroh`）以及同一屏幕内容负载（静态代码编辑 / 60fps 滚动 / 视频播放）。
2. **仅变动 1 个实验变量**：例如仅变更编码码率上限、仅切换捕获后端（`WGC` vs `DXGI`）、或仅切换传输路径。
3. **默认零开销、按需开启遥测**：macOS（`SessionTelemetry`）与 Windows（`windows/src/session/telemetry.rs` `SessionTelemetry`）默认 `enabled = false`；采集基线时显式开启，每个采样窗口使用 256 槽零堆分配环形缓冲计算精确 nearest-rank `min / p50 / p95 / p99 / max`。
4. **严禁跨窗口平均 P95 / P99**：不同时间窗口或不同设备的 `p95` / `p99` 不可求算术平均（统计上无意义且掩盖尾延迟尖峰）。多段采集必须逐段记录，跨段汇总仅报告精确的 `[min, max]` 区间包络或原始样本合并后的精确分位数。
5. **严格隐私脱敏**：所有提交或分享的基线报告与日志**严禁包含**局域网/公网/Tailscale IP、主机名、设备序列号、本地用户目录路径（`/Users/<name>/`、`C:\Users\<name>\`）或配对令牌。

### 1.2 自动化汇总命令
使用零外部依赖脚本 [`scripts/collect-baseline.py`](../scripts/collect-baseline.py) 探测本机脱敏工具链并汇总 Mac / Windows 导出的 `SessionTelemetry` JSON：

```sh
# 1. 仅输出本机脱敏环境与工具链快照
python3 -B scripts/collect-baseline.py

# 2. 汇总一个或多个脱敏 SessionTelemetry JSON 并生成 Markdown 报表（不平均 P95/P99）
python3 -B scripts/collect-baseline.py \
  --input /tmp/mac-lan-120hz.json \
  --input /tmp/win-lan-120hz.json \
  --format markdown

# 3. 验证脚本解析、包络统计与 PII 脱敏门禁
python3 -B scripts/collect-baseline.py --self-test
```

---

## 2. 自动化 CI 门禁基线（Automated / CI-Verified）

以下门禁在 `.github/workflows/ci.yml` 与 `.github/workflows/pages.yml` 中自动执行，**不代表真机硬件已通过**：

| 门禁类别 | 执行命令 | 覆盖范围 | 当前状态 |
| :--- | :--- | :--- | :--- |
| Rust Core 协议与传输 | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --workspace` | `vela-protocol` 黄金向量、`vela-transport`（RFC 9000 `1200B`、取消安全 `ControlFrameReader`、一次性配对码轮换、`gop_id` 围栏）、`vela-rfb`、`vela-ffi` | Automated / CI |
| macOS 宿主与打包 | `./scripts/build-rust-macos.sh`, `cd macos && swift test`, `package-macos-release.sh` | `WorkspaceProfileStore`、`SessionTelemetry`、单席位 HID 门控、Viewer 状态机、DMG/ZIP/SHA256 | Automated / CI |
| Windows 宿主与客户端 | `cargo fmt/clippy/test/build --release`, `vela-win.exe --smoke` | `keymap`（`WindowsNative`）、`SessionTelemetry`、VDD 多屏恢复快照、Viewer 控制逻辑 | Automated / CI |
| Android 客户端 | `./scripts/build-rust-android.sh`, `./gradlew :app:testDebugUnitTest :app:assembleRelease` | 协议编解码、状态机、热待机切屏令牌、Release APK 组装 | Automated / CI |
| 跨端一致性与安全门禁 | `check-version-sync.py`, `check-design-tokens.py`, `check-site-and-ui.py --require-node`, `collect-baseline.py --self-test`, `privacy-scan.sh`, `diff vela_ffi.h` | 版本同步、98 组 WCAG AA + 31 项四端色值同步、官网/UI JS 语法与 i18n/实事求是文案门禁、FFI 头文件零差异、敏感信息扫描 | Automated / CI |

---

## 3. M5 六大真机发布验收矩阵（Live-Hardware Release Acceptance Matrix）

> **签核规则**：发版前必须由真实设备完成下列 6 组端到端硬件验收并填写实测日期、固件/OS 版本与签核结论；未在真机执行前状态一律保持 `Pending Live-Hardware Sign-Off`。

| 编号 | 验收场景 | 真机测试步骤与必填检查项 | 通过标准（Pass Criteria） | 自动化覆盖 | 真机签核状态 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **S1** | **Phone → macOS Host**（20× 横竖屏旋转 + 9 宫格 IME 矩阵） | 1. Android 10+ 手机连 Apple Silicon macOS 15+ 虚拟副屏；<br>2. 连续执行 **20 次竖屏 ↔ 横屏旋转**（含取消方向锁与实体屏切回虚拟屏）；<br>3. 在 **9 宫格区域**（左上/中上/右上/左中/正中/右中/左下/中下/右下）分别唤起与收起 **Gboard、搜狗、微信输入法、Jovi**，完成中英文+Emoji 输入与终端语音预览；<br>4. 在 Mac 物理键鼠活跃（`<1.5s`）时从手机发送文字输入；<br>5. 断开会话验证窗口归位与虚拟屏销毁。 | • 20 次旋转零黑屏卡死、无幽灵副屏、画面比例准确；<br>• 9 宫格在国产 ROM IME 展开/收起后触控坐标 **零偏移**，无吞字、空缓冲退格正常、不污染剪贴板；<br>• 终端语音绝不自动发送回车；<br>• Mac 本机键鼠活跃时不越权写入本机焦点；<br>• 断开后所有拉取窗口精准归位主屏。 | 部分（状态机与输入单测） | **Pending Live-Hardware Sign-Off** |
| **S2** | **Phone → Windows Host**（VDD 虚拟屏 & 异常恢复） | 1. Windows 11/10 x64 安装 MTT VDD 或 SudoVDA + 可选 `VelaHostService`；<br>2. 手机连 Windows 虚拟副屏，验证横竖屏旋转、点击任务栏拉取主屏窗口与跨 DPI（如 200% ↔ 100%）缩放；<br>3. 触发正常断开、注销/关机信号（`WM_QUERYENDSESSION`/`WM_ENDSESSION`）与 `--headless` `Ctrl+C`；<br>4. 锁屏后使用手机指纹解锁（`SendSAS` + Winlogon 硬件扫描码）并操控 UAC 管理员弹窗。 | • 虚拟屏旋转无黑屏/无色偏（BT.709 / 10-bit HDR PQ 正常）；<br>• 断开/关机/重启后所有窗口恢复原显示器、位置与最大化状态，多屏快照完整还原；<br>• 锁屏 `BitmapOverlay` 4:4:4 清晰可读，指纹解锁与 UAC 操控一次成功。 | 部分（VDD 快照与 keymap 单测） | **Pending Live-Hardware Sign-Off** |
| **S3** | **Desktop-to-Desktop Viewer 互控**（Mac ↔ Win / Win ↔ Win / Mac ↔ Mac） | 1. 实测 Mac Viewer → Win Host、Win Viewer（`v0.6.1-rc.2`+）→ Mac Host、Win Viewer → Win Host；<br>2. 验证硬件解码（`VTDecompressionSession` / `DXVA D3D11`）、音频（AudioToolbox / WASAPI Opus & PCM16）、全屏悬浮条、双向剪贴板与实体屏 ↔ 虚拟屏切换；<br>3. 验证 Win ↔ Win 下 `Win+D/E/R`、`Ctrl+C/V`、`Alt+F4` 1:1 透传与 Mac → Win `⌘→Ctrl`；<br>4. 输入错误配对码验证 `401` 拒绝；验证已配对后 QR 隐私遮罩、配对成功自动轮换旧码失效与「撤销全部授权」。 | • 零死锁、零假连接（错误配对码不落盘、不显示已连接）；<br>• 硬件解码流畅无周期性重置闪烁，Opus/PCM16 音频无爆音且延迟受控；<br>• 键位映射符合 OS 习惯；<br>• 旧配对码截图重放被 QUIC `401` 拒绝，撤销后立即踢出活跃会话。 | 部分（会话池与鉴权单测） | **Pending Live-Hardware Sign-Off** |
| **S4** | **2 / 4 台多主机 30 分钟长稳压测**（Multi-Host 30min Soak） | 1. 在 Android 端与桌面 Viewer 端同时保持 **2 台与 4 台** Mac/Windows 主机在线；<br>2. 持续运行 **30 分钟**，周期性通过 CoverFlow / `⌘1..4` / `Ctrl+Alt+1..4` 切换活跃主机，并穿插主/副屏切换与系统休眠唤醒；<br>3. 采集后台主机 GPU/带宽占用与 `SessionTelemetry` 分段快照（通过 `collect-baseline.py` 汇总）。 | • 切换无黑屏假成功、无旧连接晚到帧串流；<br>• 后台热待机主机持续 `0` 编码、零音频冲突；<br>• 30 分钟内无内存持续泄漏、无主线程卡死、无编解码器崩溃；<br>• 休眠唤醒后可明确重连恢复。 | 部分（epoch 与待机单测） | **Pending Live-Hardware Sign-Off** |
| **S5** | **真实网络与路径 MTU 扫描**（LAN / USB / 5G / Tailscale+FlClash / iroh） | 1. 依次在 **5GHz LAN Wi-Fi**、**USB-C `adb reverse`**、**5G IPv6**、**Tailscale + FlClash 双层 TUN** 与 **公网 `iroh` P2P / Relay** 链路下建连并持续高动态滚动与代码浏览；<br>2. 观察 RFC 9000 `1200 B` 下限（PMTUD 关闭）下的首帧、ABR 2.0 升降档与发送队列背压 IDR 恢复行为；<br>3. 如遇双层 TUN 实际内层 UDP 有效载荷 `< 1200 B`，确认文档提示与切 USB / 直连 IPv6 / `iroh` 中继路径可用。 | • LAN 与 USB 链路稳定达到目标高帧率低延迟（记录单段 `p50/p95/p99`，不跨段平均）；<br>• 弱网/丢包下绝不静默丢弃参考 P 帧导致花屏死锁，背压触发防抖 IDR 迅速恢复；<br>• Android 零 `VpnService` 冲突，与 Tailscale / FlClash 和平共存；<br>• 双层 TUN 超出 1200 B 预算时边界清晰且备用路径畅通。 | 部分（Rust MTU/背压单测） | **Pending Live-Hardware Sign-Off** |
| **S6** | **跨版本兼容、无障碍读屏与隐私日志审计** | 1. 验证 **`v0.6.0` ↔ `v0.6.1`** 双向互连（含主机/客户端交叉版本与能力协商）；<br>2. 分别开启 **macOS VoiceOver**、**Android TalkBack**、**Windows Narrator** 走查主界面、配对页、设置与连接控制焦点顺序和语义标签；<br>3. 检查三端实时运行日志、崩溃导出与 `collect-baseline.py` 报表，同时复跑 `scripts/privacy-scan.sh`。 | • `v0.6.0` 与 `v0.6.1` 互连不崩溃、协议降级/协商正常；<br>• 三端读屏软件可完整朗读关键按钮与状态，无焦点陷阱，亮/暗/OLED 模式满足 WCAG AA；<br>• 实时日志与导出文件零明文密码、零配对码泄露、零未脱敏私网 IP / 序列号 / 绝对用户路径。 | 部分（黄金向量与静态扫描） | **Pending Live-Hardware Sign-Off** |

---

## 4. 真机签核记录模板（Release Sign-Off Log）

```text
Release Candidate : v0.6.1-rc.x
Git Commit        : <short-sha>
Hardware Matrix   : <redacted model classes only, e.g. Apple Silicon Mac / Windows 11 x64 RTX / Android 14 Phone & Tablet>
Baseline Report   : <path or link to redacted collect-baseline.py markdown output>

[ ] S1 Phone -> macOS (20x rotate + 9-point IME grid)       : PASS / FAIL (notes)
[ ] S2 Phone -> Windows (VDD + shutdown recovery + unlock)  : PASS / FAIL (notes)
[ ] S3 Desktop Viewer (Mac <-> Win / Win <-> Win + QR mask) : PASS / FAIL (notes)
[ ] S4 Multi-Host 2/4-Host 30min Soak                       : PASS / FAIL (notes)
[ ] S5 Network & MTU Sweep (LAN/USB/5G/TS+FlClash/iroh)     : PASS / FAIL (notes)
[ ] S6 v0.6.0 <-> v0.6.1 + VoiceOver/TalkBack/Narrator/PII  : PASS / FAIL (notes)
```
