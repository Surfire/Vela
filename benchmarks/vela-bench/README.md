# Vela `v0.8.0-rc.2` 同网同机横评工具链 (`benchmarks/vela-bench/`)

公平、可复现、SHA256 存证、**零 `Vela` 闭源依赖**的同网同机（Mac 客户端 ↔ Win11 宿主机）横评套件，对标 **Vela `v0.8.0-rc.2` vs RustDesk / Moonlight+Sunshine / Parsec / 连连控**。

## 目录结构

- `schema.py`：统一数据模型与诚实口径校验器（`measured` / `manual` / `na` / `reference`），内建隐私与敏感路径扫描。
- `evidence.py`：`SHA256SUMS.txt` 确定性生成与校验器（防路径穿越、防符号链接逃逸、防篡改/漏文件）。
- `compare.py`：合并 Windows 宿主机 `raw/*.json`、导入 `scripts/run-vela-rtc-rdbench.py` 产出的 `combined_summary.json`、输出公平 Markdown/JSON 报告（仅对双方均为 `measured` 的值计算差值，绝不对 `N/A` / `manual` / `reference` 混算）。
- `svg_render.py`：双主题（深色 / 浅色）4 面板总览图 SVG 渲染器 + `rsvg-convert` 2× PNG 导出 + XML/零占位符校验。
- `windows/common.ps1`：纯 ASCII PowerShell 共享工具函数（安全工作区护栏、Private Working Set + `PrivateMemorySize64` 回退、60s 空载 CPU%、服务基线快照、SHA256）。
- `windows/run-win-host-bench.ps1`：纯 ASCII 一键宿主机采集脚本（默认安全：须显式传 `-DryRun` 或 `-ConfirmLiveHost`；不自动下载任何第三方安装包；LAN / 弱网实时抓拍项诚实标 `manual`）。
- `windows/cleanup-win-host.ps1`：纯 ASCII 强制零垃圾清场脚本（断开 Vela 测试隧道、仅卸载 `installed_temp_manifest.json` 登记的临时竞品、仅删除带 `.vela-bench-workspace` 标记的临时目录、复核 `VelaHostService` 与 Session-0 `adb.exe`）。
- `test_bench_harness.py`：离线单元测试套件（覆盖模型校验、SHA256、比较器、SVG/2× PNG 渲染与 PowerShell 静态审计）。

## 严格口径与诚实规则

1. 不能自动采集或待实拍的竞品指标必须标为 `na`（且 `value=None`）或 `manual`，绝不编造数字。
2. 合成预览数据必须显式设置 `synthetic=true`，报告与 SVG 会自动打上 `DEMO DATA` 醒目标识，严禁用于对外发布。
3. 弱网受控损伤口径为 **5 Mbps / 100 ms RTT / 3% loss**；传输层可复现基线复用既有 [`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py)。
4. 开源协议与特性矩阵按公开事实保守填写（Vela `v0.8.0-rc.2` 为 `AGPL-3.0-or-later` 核心 + `MIT` 协议胶水）。

## 离线测试与合成预览图导出

```bash
# 运行全部离线单元测试
python3 -B -m unittest discover -s benchmarks/vela-bench -p 'test_*.py' -v

# 导出合成示例深/浅色报告与 SVG + 2x PNG（需本机安装 rsvg-convert）
python3 -B benchmarks/vela-bench/compare.py --demo
python3 -B benchmarks/vela-bench/svg_render.py --demo --out-dir /tmp/vela-bench-demo
```

## 待 `SURFIRE-SERVER` 空闲后的一键实跑步骤

> 注意：以下操作仅在目标 Windows 宿主机释放且经确认后执行，本工具链不默认连接任何远端机器。

1. **预览无副作用检查（Dry-Run）**：
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\vela-bench\windows\run-win-host-bench.ps1 -DryRun
   powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\vela-bench\windows\cleanup-win-host.ps1 -DryRun
   ```
2. **正式采集安装体积与 60s 空载占用**（如需统计安装包大小，先准备本地校验过的 `-InstallerManifest installers.json`；如本次临时安装过竞品，将其卸载信息写入 `<WorkDir>\installed_temp_manifest.json`）：
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\vela-bench\windows\run-win-host-bench.ps1 `
     -ConfirmLiveHost `
     -WorkDir "$env:TEMP\vela-shootout-work" `
     -IdleSeconds 60 `
     -InstallerManifest .\installers.json
   ```
3. **同网同机抓拍（Mac 客户端 ↔ Win11 宿主机）**：
   - 在局域网 `1920x1080@120Hz` 与受控弱网（`5 Mbps / 100 ms RTT / 3% loss`）下逐个采集各软件首帧耗时、稳态帧率、端到端延迟；
   - 可选：将 `scripts/run-vela-rtc-rdbench.py` 产出的 `combined_summary.json` 导入 Vela 条目。
4. **合成报告、生成双主题图并校验 `SHA256SUMS.txt`**：
   ```bash
   python3 -B benchmarks/vela-bench/compare.py --input run.json --merge-raw-dir out/raw --markdown-out out/REPORT.md --json-out out/summary.json
   python3 -B benchmarks/vela-bench/svg_render.py --input run.json --out-dir out/charts --themes dark,light
   python3 -B benchmarks/vela-bench/compare.py --seal-evidence out
   python3 -B benchmarks/vela-bench/compare.py --verify-evidence out
   ```
5. **强制零垃圾清场**（保留 `out/` 证据目录加 `-KeepOutDir`，否则整目录移除；如需通过重启服务确保断开测试隧道加 `-RestartVelaService`）：
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\vela-bench\windows\cleanup-win-host.ps1 `
     -ConfirmLiveHost `
     -WorkDir "$env:TEMP\vela-shootout-work" `
     -RestartVelaService `
     -KeepOutDir `
     -ReportPath "$env:TEMP\vela-shootout-cleanup.json"
   ```
