# 发布与分发指南（Releasing Vela）

Vela 通过统一的 GitHub Actions 流水线（[`.github/workflows/release.yml`](../.github/workflows/release.yml)）与 GitHub Pages 工作流（[`.github/workflows/pages.yml`](../.github/workflows/pages.yml)）完成 **macOS 15+ Apple Silicon**、**Windows 11/10 x64**、**Android 10+ (API 29+) arm64** 三端构建、Ed25519 更新清单签名、国内 `update-feed` 签名源发布、校验和合并、GitHub Release 发布与官网同步。

---

## 1. 发布前检查清单（Pre-Release Checklist）

在推送正式标签（如 `v0.6.1`）之前，逐项确认：

1. **三端版本与设计 Token 同步**：确认 `core/Cargo.toml`、`windows/Cargo.toml`、`windows/installer/vela.iss`、`scripts/build-macos-app.sh`、`android/app/build.gradle.kts`、`VelaUpdater.swift`（含 `defaultBuild`）、`packaging/homebrew/Casks/vela.rb`、`windows/ui/index.html` 与 `site/` 一致，且已递增 `versionCode` / `VELA_BUILD_NUMBER`：
   ```sh
   python3 -B scripts/check-version-sync.py --strict --tag v0.6.1
   python3 -B scripts/check-design-tokens.py
   cmp -s core/vela-ffi/include/vela_ffi.h macos/Sources/CVelaCore/include/vela_ffi.h
   ```
2. **隐私与凭据红线扫描**：确认零本机路径、IP、私钥、keystore 泄漏：
   ```sh
   ./scripts/privacy-scan.sh
   ```
3. **全平台自动化测试与 Lint 门禁**：
   - Rust Core：`cargo fmt --check`、`cargo clippy --workspace --locked --all-targets -- -D warnings`、`cargo test --locked --workspace`
   - macOS：`./scripts/build-rust-macos.sh` + `(cd macos && swift build -Xswiftc -warnings-as-errors && swift test -Xswiftc -warnings-as-errors)`
   - Windows：`cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked` 及 `ISCC.exe windows/installer/vela.iss`（在真实 Windows 10/11 MSVC 环境验证）
   - Android：NDK `cargo clippy --manifest-path core/Cargo.toml -p vela-ffi --locked --target aarch64-linux-android -- -D warnings`、`./scripts/build-rust-android.sh` + `(cd android && ./gradlew :app:testDebugUnitTest :app:assembleRelease)`
4. **文档与官网同步**：更新 `CHANGELOG.md`、`README.md`、`README.en.md` 与 `site/` 版本文案、下载链接及媒体资产，并在浏览器实测浅/深色及中/英文渲染。

---

## 2. 触发三平台自动发版

推送 `main` 并确认 CI 全绿后，打签名/附注标签并推送：

```sh
git tag -a v0.3.0 -m "Vela v0.3.0 (macOS, Windows & Android)"
git push origin v0.3.0
```

`Release` 工作流将并行产出以下全部正式附件并自动生成合并的 **`SHA256SUMS.txt`**：

| 平台 | 发布产物 | 签名状态 |
| :--- | :--- | :--- |
| **macOS 15+ (`arm64`)** | `Vela-macos-arm64.dmg`、`Vela-macos-arm64.zip`、`vela-update-macos.json(.sig)` | Path B 社区 Ad-hoc（可搭配 `setup-local-signing.sh` 保留 TCC 权限）或 Path A Developer ID 公证 |
| **Windows 11/10 (`x64`)** | `Vela-<version>-win64-setup.exe`、`Vela-windows-x64-portable.zip`、`vela-update-windows.json(.sig)` | Inno Setup 6 安装版 + 零残留便携版 |
| **Android 10+ (`arm64-v8a`)** | `Vela-android-arm64.apk`、`vela-update-android.json(.sig)` | 已配置 Release Keystore 自动通过 `apksigner` 签名校验 |

---

## 3. 必需与可选签名密钥（GitHub Repository Secrets）

| 分组 | Secret 名称 | 说明 |
| :--- | :--- | :--- |
| **三端更新清单签名（必需，Fail-Closed）** | `VELA_UPDATE_SIGNING_KEY_PEM` | 脱机 Ed25519 私钥，自动签名三端（或按 `include_windows=false` 过滤后的活动平台）更新清单 `.sig`、推送 `update-feed` 孤儿分支并刷新 jsDelivr CDN；未配置时 `publish` 作业将立即失败以防止发布无 `.sig` 失效清单 |
| **Android Release 签名（可选，无密钥时退回未签名预发布包）** | `ANDROID_KEYSTORE_BASE64`、`ANDROID_KEYSTORE_PASSWORD`、`ANDROID_KEY_ALIAS`、`ANDROID_KEY_PASSWORD` | 自动签名 `Vela-android-arm64.apk` 并执行 `apksigner verify`；`VELA_VERSION_CODE` 按 `max(manifest_default, GITHUB_RUN_NUMBER)` 单调递增 |
| **macOS Path A 公证（可选，无证书时走 Path B 社区 Ad-hoc）** | `APPLE_CERT_P12_BASE64`、`APPLE_CERT_PASSWORD`、`VELA_SIGN_IDENTITY`（及 `APPLE_NOTARY_*`） | 配置后自动切换为 Developer ID 签名与公证（更新清单统一由 `VELA_UPDATE_SIGNING_KEY_PEM` 生成 Ed25519 `.sig`，不再使用旧 `.cms`）；`VELA_BUILD_NUMBER` 按 `max(manifest_default, GITHUB_RUN_NUMBER)` 单调递增 |
| **Homebrew Tap 自动同步（可选）** | `HOMEBREW_TAP_DEPLOY_KEY`（推荐，永不过期）或 `HOMEBREW_TAP_TOKEN` | 绑定到 `Surfire/homebrew-tap` 的只读/可写 SSH Deploy Key 私钥（或仅授 `Contents: Read and write` 的 Fine-grained PAT）；正式版（非 prerelease）发布后自动校验并更新 `Casks/vela.rb`（未配置时安全跳过）；发版时同步保持仓库内模板 [`packaging/homebrew/Casks/vela.rb`](../packaging/homebrew/Casks/vela.rb) 一致（可用 `ruby -c packaging/homebrew/Casks/vela.rb` 校验） |

---

## 4. 官网部署（GitHub Pages）

- 推送 `site/**`、`docs/brand/**`、`.github/workflows/pages.yml` 或发布新 GitHub Release 时，`.github/workflows/pages.yml` 自动打包发布至 <https://surfire.github.io/Vela/>。
- 首次启用 Pages 时可在仓库 Settings → Pages 选择 **GitHub Actions** 作为构建来源。
