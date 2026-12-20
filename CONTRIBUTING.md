# Contributing to Vela

Thank you for your interest in **Vela**! Questions, setup tips, and multi-screen workflow ideas are always welcome in [GitHub Discussions](https://github.com/Surfire/Vela/discussions).

## Prerequisites

- **Shared Rust Core (`core/`)**: Rust stable toolchain with `rustfmt`, `clippy`, and cross-compile targets `aarch64-apple-darwin` (macOS) and `aarch64-linux-android` (Android)
- **macOS Host (`macos/`)**: Apple Silicon Mac (`arm64`), **macOS 15 Sequoia+** with Xcode Command Line Tools (Swift 6)
- **Windows Host (`windows/`)**: Windows 10 2004+ / Windows 11 (`x64`), MSVC Build Tools, Edge WebView2 Runtime, and Inno Setup 6 (for installer packaging)
- **Android Client (`android/`)**: JDK 17, Android SDK (API 36) & Android NDK 27+

## Building & Testing Locally

```sh
# 1. Shared Rust core (protocol, QUIC/iroh transport, Apple RFB, FFI)
cargo fmt --manifest-path core/Cargo.toml --all --check
cargo clippy --manifest-path core/Cargo.toml --workspace --locked --all-targets -- -D warnings
cargo test --manifest-path core/Cargo.toml --locked --workspace

# 2. macOS Host (Apple Silicon)
./scripts/build-rust-macos.sh
(cd macos && swift test)

# 3. Android Client (arm64-v8a)
./scripts/build-rust-android.sh
(cd android && ./gradlew :app:testDebugUnitTest :app:assembleDebug)

# 4. Windows Host (PowerShell on Windows 10/11 x64)
cargo fmt --manifest-path windows/Cargo.toml --check
cargo clippy --manifest-path windows/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path windows/Cargo.toml --locked

# 5. Repository version sync & privacy gate
python3 -B scripts/check-version-sync.py
./scripts/privacy-scan.sh
```

## Engineering & Privacy Rules

- **Keep PRs focused**: One clear fix or feature per PR; include real regression tests that fail without the fix and assert observable contracts rather than mocking the unit under test.
- **Respect Vela's hard engineering red lines** (see [AGENTS.md](AGENTS.md)):
  - Anchor single-seat focus arbitration strictly to OS HID idle telemetry (`1.5s`); never claim dual-cursor OS hacks or run permanent full-tree AX/UIA observers without an `80ms` circuit breaker.
  - Keep video on **QUIC Stream-per-Frame** pinned to the RFC 9000 `1200`-byte UDP payload floor (PMTUD disabled) and `gop_id` epoch fencing.
  - Never auto-append `\r`/`\n` for voice input in terminal/IDE apps; keep Android gestures conflict-free with system back and 3-finger screenshot gestures.
  - Strictly distinguish **compiled**, **unit-tested**, and **live-verified** on real hardware.
- **Keep personal data out of commits**: Never commit real LAN/Tailscale IPs, local home paths, keystores, private certificates, signing material, or private screenshots (`scripts/privacy-scan.sh` enforces this in CI).

## Pull Request & Security Policy

- All changes to `main` should pass CI checks (`verify-rust`, `verify-macos`, `verify-android`, `verify-windows`).
- Please report security or privacy vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## Contributor License Agreement (CLA)

To keep open-source `Surfire/Vela` sustainable while allowing maintainers to lawfully offer a **Commercial Dual-License** and keep `Vela-Pro` legally clean, external pull requests to `Surfire/Vela` require accepting a lightweight **Individual or Corporate CLA**:

- **You retain copyright**: You keep ownership of your original contributions; the CLA grants the project maintainers a perpetual, worldwide, non-exclusive license to distribute your contribution under Vela's open-source licenses (`AGPL-3.0-or-later` for core engine & apps; `MIT` for `vela-protocol`, `SKILL.md`, plugin templates, and docs) as well as under a Commercial Dual-License.
- **Original work & authority**: By submitting a PR, you confirm that you have the legal right to contribute the code (and employer authorization if submitting on behalf of a company).
- **Lightweight acceptance**: First-time contributors accept the CLA once via the PR checklist or CLA confirmation comment; subsequent PRs require no repeat signing.

## License & Branding

Starting in **v0.8**, `Surfire/Vela` uses a tiered licensing model: **[GNU AGPL-3.0-or-later](LICENSE)** (+ Commercial Dual-License; see [SOURCE.md](SOURCE.md) for corresponding source instructions) for the core engine and apps, and **[MIT](LICENSE-MIT)** for protocol & ecosystem glue (`vela-protocol` with [`core/vela-protocol/LICENSE`](core/vela-protocol/LICENSE), [`SKILL.md`](SKILL.md), plugin templates, and docs). Historical `v0.1–v0.7.x` releases remain permanently under [MIT](LICENSE-MIT). The **Vela** name and official origami wing-sail icon/logo assets remain reserved for official releases published from `Surfire/Vela`.
