# 发布与分发指南（Releasing Vela）

Vela 通过统一的 GitHub Actions 流水线（[`.github/workflows/release.yml`](../.github/workflows/release.yml)）、发布说明渲染器（[`scripts/render-release-notes.py`](../scripts/render-release-notes.py)）与 GitHub Pages 工作流（[`.github/workflows/pages.yml`](../.github/workflows/pages.yml)）完成 **macOS 15+ Apple Silicon**、**Windows 11/10 x64**、**Android 10+ (API 29+) arm64** 三端构建、Ed25519 更新清单签名、国内 `update-feed` 签名源发布、校验和合并、**完整双语 GitHub Release 正文直出**、Homebrew Tap 自动同步与官网部署。

> **强制铁律（对齐 Lumen 发布规范）**：
> 1. 任何 **RC / GA 正式发布**打 tag 推送前，必须先通过全量自动化门禁校验并获得项目维护者明确 **「确认发布」** 授权，禁止未经确认自动打标发布。
> 2. **禁止含糊模板式 Release 说明**：每个发布版本必须在 [`CHANGELOG.md`](../CHANGELOG.md) 顶部补齐结构化中文 + English Highlights 更新说明；`release.yml` 通过 `scripts/render-release-notes.py --strict` **自动将该版本完整更新内容直接渲染进 GitHub Release 正文与三端 `vela-update-*.json` 的 `notes` 字段**（缺节直接阻断发版），用户无需再跳转查 `CHANGELOG.md`。
> 3. **每次 GA 正式版必须同步更新与完善官网**：严禁只改版本号就发 GA；每次发布正式版前，必须同步审核并更新 [`site/index.html`](../site/index.html)、[`site/app.js`](../site/app.js)（中英双语 `zh` / `en`）、[`README.md`](../README.md) 与 [`README.en.md`](../README.en.md) 的核心功能亮点、渠道卡片、场景说明、安装文件名与边界条件，清理过时旧版本提示（如历史 `-rc` 专属说明），并在发版后线上复核 GitHub Pages 实际渲染内容。

---

## 一、三端发版五阶段强门禁 Checklist（每次发版逐项打钩）

### 阶段 1：代码、版本号与单调 Build 号全量对齐（RC & GA 必做）
- [ ] **全部清单、UI、脚本与测试版本/构建号同步一致**：
  - `core/Cargo.toml` & `core/Cargo.lock`
  - `windows/Cargo.toml` & `windows/Cargo.lock`、`windows/installer/vela.iss`、`windows/build.rs`、`windows/ui/index.html`
  - `scripts/build-macos-app.sh`（`VELA_VERSION` & `VELA_BUILD_NUMBER`）
  - `macos/Sources/VelaHostCore/VelaUpdater.swift`（`defaultVersion` & `defaultBuild`）及 `VelaHostCoreTests.swift`
  - `android/app/build.gradle.kts`（`versionName` & `versionCode`）
  - `packaging/homebrew/Casks/vela.rb`
  - `site/index.html` & `site/app.js`
- [ ] **四端自动化门禁全绿**：
  - Rust Core：`cargo fmt --manifest-path core/Cargo.toml --all --check`、`cargo clippy --manifest-path core/Cargo.toml --workspace --locked --all-targets -- -D warnings`、`cargo test --manifest-path core/Cargo.toml --locked --workspace`
  - macOS：`./scripts/build-rust-macos.sh` + `(cd macos && swift build -Xswiftc -warnings-as-errors && swift test -Xswiftc -warnings-as-errors)`
  - Windows：`cargo fmt --manifest-path windows/Cargo.toml --check`、`cargo clippy --manifest-path windows/Cargo.toml --locked --all-targets -- -D warnings`、`cargo test --manifest-path windows/Cargo.toml --locked` 及 `ISCC.exe windows/installer/vela.iss`
  - Android：`./scripts/build-rust-android.sh` + `(cd android && ./gradlew :app:testDebugUnitTest :app:assembleRelease)`
  - 跨端 IPC、产物元数据与 E2E 脚本自检：`python3 -B scripts/check-site-and-ui.py --require-node`（内置执行 `scripts/test-windows-ui-ipc.mjs`）、`python3 -B scripts/verify-artifact-metadata.py --self-test`（打包产物校验在 `ci.yml` & `release.yml` 强制执行）、`./scripts/e2e-android-adb.sh --self-test`、`./scripts/e2e-windows-remote-smoke.sh --self-test`
- [ ] **真机分级验收与 Pre-GA L4 Soak**：
  - RC 发版前完成 [`docs/VERIFICATION_MATRIX.md`](./VERIFICATION_MATRIX.md) 中的 **Tier A — 5 分钟 Pre-RC 快速门禁**（含改动路径针对性真机快检）；
  - GA 正式版发版前完成 **Tier B — 15 分钟 Pre-GA 野生环境真机门禁（W1–W4）** 并跑通 L4 Soak 压测（`.github/workflows/soak.yml` 或本地执行 `cargo test --manifest-path core/Cargo.toml --locked --test chaos_and_soak -- --ignored --nocapture`）；
  - 全程严格区分「已实现 / 自动化 CI 已过 / 真机已验」。

### 阶段 2：Release Notes、文档与官网同步（RC & GA 必做）
- [ ] **[`CHANGELOG.md`](../CHANGELOG.md)**：在文件顶部新增 `## [<X.Y.Z>] - YYYY-MM-DD`（或 `## [<X.Y.Z-rc.N>] - YYYY-MM-DD`）小节，**必须包含**：
  - 首行 `> **一句话版本主题概要**`（自动写入三端 `vela-update-*.json` 的 `notes` 字段）；
  - 按 `Added` / `Fixed` / `Changed` 分类的清晰用户视角中文更新条目（说清解决什么痛点、体感变化是什么，不只堆文件名）；
  - `### Highlights (English)` 简明英文亮点（GA 正式版必写）。
- [ ] **本地预览验证 Release 正文渲染无误（0 报错）**：
  ```sh
  python3 -B scripts/render-release-notes.py body --changelog CHANGELOG.md --tag v<X.Y.Z> --build <N> --strict
  ```
- [ ] **官网内容与 README 同步完善（每次 GA 正式版必做，不可仅改版本号）**：
  - 核对并更新 [`site/index.html`](../site/index.html)、[`site/app.js`](../site/app.js)（`zh` / `en` 双语全量同步）、[`README.md`](../README.md) 与 [`README.en.md`](../README.en.md)：
    1. **版本号与下载产物一致**：Hero 徽章、页脚版本号、Windows 安装包文件名（`Vela-<X.Y.Z>-win64-setup.exe`）及下载按钮链接全部对齐新版本；
    2. **新增重大能力与场景同步上墙**：将本周期新增的核心能力（例如手柄/虚拟手柄、手势 2.0、USB 有线自愈、输入法/音视频架构升级等）补充进官网核心亮点、场景卡片与架构深潜，保持中英双语 `data-i18n` 键值 1:1 对齐；
    3. **清理过时历史文案**：移除已被正式版内置的旧版 Prerelease/RC 专属提示与过期标签（如历史 `v0.6.1-rc.2` 残留引用），避免误导新用户；
    4. **实事求是边界核对**：所有性能/协议/系统边界表述与代码实现严格一致，通过 `python3 -B scripts/check-site-and-ui.py --require-node` 全部门禁。

### 阶段 3：发版前自动门禁 + 人工确认放行（不可跳过）
- [ ] 运行全量发版前静态与安全门禁，**0 报错**：
  ```sh
  cmp -s core/vela-ffi/include/vela_ffi.h macos/Sources/CVelaCore/include/vela_ffi.h
  python3 -B scripts/check-version-sync.py --strict --tag v<X.Y.Z>
  python3 -B scripts/render-release-notes.py --self-test
  python3 -B scripts/render-release-notes.py summary --changelog CHANGELOG.md --tag v<X.Y.Z> --strict
  python3 -B scripts/check-design-tokens.py
  python3 -B scripts/check-site-and-ui.py --require-node   # 含 scripts/test-windows-ui-ipc.mjs 路由门禁
  python3 -B scripts/verify-artifact-metadata.py --self-test  # 产物元数据门禁（ci.yml & release.yml 对三端实包强制执行）
  ./scripts/e2e-android-adb.sh --self-test
  ./scripts/e2e-windows-remote-smoke.sh --self-test
  ./scripts/privacy-scan.sh
  ```
- [ ] 将完整改动清单、测试与真机验证状态、Release Notes 预览呈交维护者确认并获得明确授权。

### 阶段 4：合并 PR、避免 `macos-15` 槽位抢占与推送 Tag
- [ ] 发起 PR 等待四端 CI（`verify-rust`、`verify-macos`、`verify-windows`、`verify-android`，含 `scripts/test-windows-ui-ipc.mjs` 与 `scripts/verify-artifact-metadata.py` 门禁）全绿后 Squash 合并至 `main`；GA 正式版同时确认 `.github/workflows/soak.yml` 最近一次 L4 Soak 运行为绿。
- [ ] **避免 `macos-15` 槽位抢占**：合并发布 PR 后若需立即打标，先取消该合并提交在 `main` 上重复触发的 `CI` push run（同一棵代码树刚通过 PR 四端 CI，且 `Release` 工作流紧接着会再次执行完整构建与门禁校验），立即释放 `macos-15` Runner 槽位：
  ```sh
  gh run list --workflow=ci.yml --branch main --limit 3
  # 若合并提交触发的 CI 正在 queued/in_progress：
  gh run cancel <run_id>
  ```
- [ ] 在合并后的 `origin/main` 提交上打附注标签并推送，触发 `.github/workflows/release.yml` 与 `.github/workflows/pages.yml`：
  ```sh
  git tag -a v<X.Y.Z> -m "Vela v<X.Y.Z> (build <N>)"
  git push origin v<X.Y.Z>
  ```
- [ ] 监控 `Release` 工作流直至 `build-macos`、`build-android`、`build-windows`（均内置 `scripts/verify-artifact-metadata.py` 打包产物校验）与 `publish`（含 Ed25519 `.sig` 签名、`update-feed` 推送、jsDelivr CDN 刷新及 `Surfire/homebrew-tap` 自动同步）全部成功。

### 阶段 5：发版后线上全链路复核（GA 正式版必做）
- [ ] 核验线上 GitHub Release 页面（`gh release view v<X.Y.Z>`）：
  - `isDraft == false`、`isPrerelease == false`（RC 为 `true`）；
  - 正文直接包含完整结构化中英双语更新内容、安装与校验指令，无空洞模板；
  - 12 个发布资产齐全（macOS `.dmg`/`.zip`、Windows `-setup.exe`/`-portable.zip`、Android `.apk`、3 端 `vela-update-*.json` 及 `.sig`、`SHA256SUMS.txt`）。
- [ ] 核验 `Surfire/homebrew-tap/Casks/vela.rb` 已自动同步为新版本与真实 `sha256`（必要时顺手同步仓内 `packaging/homebrew/Casks/vela.rb` 保持一致）。
- [ ] 验证 GitHub Pages 官网（<https://surfire.github.io/Vela/>）已自动部署成功，且页面中英双语版本号、下载链接、核心亮点、渠道卡片与本版 GA 正式版完全一致（无过期旧版 RC 文案残留）。

---

## 二、三平台发布产物一览

| 平台 | 发布产物 | 签名与版本注入 |
| :--- | :--- | :--- |
| **macOS 15+ (`arm64`)** | `Vela-macos-arm64.dmg`、`Vela-macos-arm64.zip`、`vela-update-macos.json(.sig)` | Path B 社区 Ad-hoc（搭配 `setup-local-signing.sh` 保留 TCC 权限）或 Path A Developer ID 公证；`Info.plist` 注入精确 tag 版本与单调 `CFBundleVersion` |
| **Windows 11/10 (`x64`)** | `Vela-<version>-win64-setup.exe`、`Vela-windows-x64-portable.zip`、`vela-update-windows.json(.sig)` | Inno Setup 6 安装版 + 零残留便携版；编译期通过 `VELA_RELEASE_VERSION` / `VELA_BUILD_NUMBER` 注入精确 `-rc.x` 版本与单调 build 号至 `vela-win.exe` 与 Win32 `ProductVersion` |
| **Android 10+ (`arm64-v8a`)** | `Vela-android-arm64.apk`、`vela-update-android.json(.sig)` | Release Keystore 自动通过 `apksigner` 校验；Gradle 注入精确 `versionName` 与单调 `versionCode` |

---

## 三、必需与可选签名密钥（GitHub Repository Secrets）

| 分组 | Secret 名称 | 说明 |
| :--- | :--- | :--- |
| **三端更新清单签名（必需，Fail-Closed）** | `VELA_UPDATE_SIGNING_KEY_PEM` | 脱机 Ed25519 私钥，自动签名三端更新清单 `.sig`、推送 `update-feed` 分支并刷新 jsDelivr CDN；未配置时 `publish` 作业立即阻断 |
| **Android Release 签名（可选）** | `ANDROID_KEYSTORE_BASE64`、`ANDROID_KEYSTORE_PASSWORD`、`ANDROID_KEY_ALIAS`、`ANDROID_KEY_PASSWORD` | 自动签名 `Vela-android-arm64.apk` 并执行 `apksigner verify`；`VELA_VERSION_CODE` 按 `max(manifest_default, GITHUB_RUN_NUMBER)` 单调递增 |
| **macOS Path A 公证（可选）** | `APPLE_CERT_P12_BASE64`、`APPLE_CERT_PASSWORD`、`VELA_SIGN_IDENTITY`（及 `APPLE_NOTARY_*`） | 配置后自动切换为 Developer ID 签名与 `notarytool` 公证；未配置时走 Path B 社区构建 |
| **Homebrew Tap 自动同步（可选）** | `HOMEBREW_TAP_DEPLOY_KEY`（推荐）或 `HOMEBREW_TAP_TOKEN` | 正式版（非 prerelease）发布后自动校验并更新 `Surfire/homebrew-tap/Casks/vela.rb` |

---

## 四、官网部署（GitHub Pages）

- 推送 `site/**`、`docs/brand/**`、`.github/workflows/pages.yml` 或发布新 GitHub Release 时，`.github/workflows/pages.yml` 自动打包发布至 <https://surfire.github.io/Vela/>。
