# Third-Party Dependencies & Attribution

Vela's core engine and applications (`v0.8+`) are released under the [GNU Affero General Public License v3.0 or later (AGPL-3.0-or-later)](LICENSE) (with a Commercial Dual-License option; see [SOURCE.md](SOURCE.md) for corresponding source instructions). The `vela-protocol` wire crate ([`core/vela-protocol/LICENSE`](core/vela-protocol/LICENSE)), `SKILL.md`, plugin templates, and documentation remain under the [MIT License](LICENSE-MIT), and historical `v0.1–v0.7.x` releases remain permanently under MIT. Third-party crates, libraries, platform SDKs, and optional external drivers retain their respective licenses.

## Inspecting Pinned Dependencies

Rust dependencies are pinned in `core/Cargo.lock` and `windows/Cargo.lock`. To inspect exact versions and licenses:

```sh
cargo metadata --manifest-path core/Cargo.toml --locked --format-version 1
cargo metadata --manifest-path windows/Cargo.toml --locked --format-version 1
```

Key open-source components include:

- **Rust Core (`core/`)**: `quinn`, `rustls`, `rcgen`, `iroh`, `tokio`, `postcard`, `serde`, `flate2`, `num-bigint`, `aes`, `cbc`, `jni`
- **Windows Host (`windows/`)**: `windows` / `windows-core` (Microsoft Rust Win32 bindings), `wry` / `tao`, `tray-icon`, `qrcode`, `png`, `mdns-sd`
- **Android Client (`android/`)**: AndroidX (Compose, Material 3, Biometric, Core), Kotlin Coroutines, ZXing (`com.google.zxing:core`)
- **Windows Installer Localization**: `windows/installer/languages/ChineseSimplified.isl` is vendored from `jrsoftware/issrc` for offline Inno Setup 6 compilation.

## Platform SDKs & Optional External Drivers

- **Apple / Microsoft / Android System Frameworks**: The macOS Host links Apple system frameworks (`CoreGraphics`, `ScreenCaptureKit`, `VideoToolbox`, `ApplicationServices`, `AppKit`, `SwiftUI`). The Windows Host uses Windows 10/11 system APIs (`DXGI`, `Windows.Graphics.Capture`, `Media Foundation`, `WASAPI`, `UI Automation`) and Microsoft Edge WebView2 Runtime. The Android Client links Android NDK (`libmediandk.so`, `libandroid.so`). This repository does not redistribute Apple, Microsoft, or Android proprietary runtimes.
- **Optional Windows Virtual Display Drivers**: On Windows, Vela automatically detects user-installed third-party virtual display drivers such as **Virtual Display Driver (MTT VDD)** (`VirtualDrivers/Virtual-Display-Driver`), **SudoVDA**, or **Parsec VDD** to provide adaptive virtual displays. These drivers are not bundled inside Vela's installer or repository and remain governed by their own upstream licenses.
