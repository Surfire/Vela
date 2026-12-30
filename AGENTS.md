# Vela Engineering & Axiomatic Design Guidelines

Vela is a tiered open-source (v0.8+ `AGPL-3.0-or-later` core with `MIT`-licensed protocol/plugin glue & Commercial Dual-License), non-intrusive Android → macOS remote desktop built with:
- `core/`: Shared Rust protocol, QUIC Stream-per-Frame transport (`quinn`), mTLS 1.3 pairing, and C/JNI FFI (`vela-protocol`, `vela-transport`, `vela-ffi`).
- `macos/`: Native Swift 6 macOS Host (`CGVirtualDisplay`, `ScreenCaptureKit`, `VideoToolbox`, `AXUIElement`, `CGEventKeyboardSetUnicodeString`).
- `android/`: Native Kotlin + Jetpack Compose Android client (`MediaCodec` zero-copy `SurfaceView`, `BitmapOverlay`, sentinel-buffered IME bridge, collapsible bottom dock).

## Hard Engineering Red Lines

1. **Respect macOS Single-Seat OS Reality**:
   - Never claim or hack global dual-cursor/dual-focus. Anchor focus arbitration strictly to `CGEventSourceSecondsSinceLastEventType(.hidSystemState, ...)`: Mac HID active (`<1.5s`) defaults to Mode A semantic-only; idle (`>=1.5s`) allows direct control without pointless focus ping-pong.
   - Never run permanent full-tree `AXObserver` sync or permanently force `AXManualAccessibility` globally. Session-scoped, on-demand `AXManualAccessibility = true` is allowed solely for opaque Electron/Chromium PIDs actually clicked during an active remote session and must reset to `false` on client disconnect / host stop. All AX calls run on a dedicated background serial queue with `AXUIElementSetMessagingTimeout(..., 0.08)` (80ms circuit breaker).
2. **Protect Video & Tunnel Stability**:
   - Never send raw, unprotected multi-packet video over QUIC Unreliable Datagrams. Default LAN/USB (`0%` loss) video to zero-tax `QUIC Stream-per-Frame`, and permit QUIC Datagram video media ONLY when protected by the negotiated `vela-rtc` media engine (adaptive 0-RTT FEC + Micro-Burst Pacer + shard-level selective NACK) with every wire datagram strictly `<= 1080` B. Always pin QUIC to the RFC 9000 minimum `1200`-byte UDP payload floor (`QUIC_RFC9000_MIN_UDP_PAYLOAD = 1200`, `mtu_discovery_config(None)` so QUIC never probes larger packets over 1280B IPv6/VPN tunnels). Never fake a sub-1200B QUIC wire cap (RFC 9000 §14 and `quinn-proto`/`noq-proto` enforce `>= 1200` B); paths whose double-encapsulated inner UDP budget drops below 1200 B must be documented honestly or routed via an alternate verified path (direct IPv6 / USB / `iroh` relay).
   - Never `stream.reset()` an ordinary mid-GOP reference P-frame silently. Only reset disposable non-reference frames, or fence on `gop_id` and emit a new IDR while resetting the obsolete GOP.
3. **Zero-Bloat Rendering & Input**:
   - Do not introduce FFmpeg software decode or hand-rolled YUV OpenGL shaders for MVP; use `MediaCodec -> SurfaceView` (HWC zero-copy) with high-bitrate hardware HEVC on unlocked sessions, plus `BitmapOverlay` (lossless 4:4:4 still frames for lock-screen/RFB previews and fallback decode paths).
   - Never auto-append `\r`/`\n` for voice input in terminal/IDE apps; always route through the Android voice preview capsule and Bracketed Paste (`\x1b[200~...\x1b[201~`) for multi-line terminal pastes.
   - Keep Android gestures conflict-free with Android 10+ edge back gestures and Chinese ROM 3-finger screenshot/split-screen gestures.
4. **MIT Axiomatic Design Gate**:
   - Every non-trivial feature, protocol change, or UI control must satisfy FR↔DP Independence, Zero Hot-Path Tax, Minimum Information Content, Real OS/Protocol Boundaries, and Real Verifiability.
5. **Real Verification Only**:
   - Strictly distinguish compiled, unit-tested, and live-verified on real macOS + Android hardware.

## Engineering Anti-Regression Laws (v0.7.4+)

1. **Verify End-State, Never Intent**: Never report success or cancel fallback races on send, TCP `SYN-ACK`, or memory-cache hit; require protocol/OS end-state confirmation (RFB 12-byte banner, QUIC handshake/data, `HostDisplaysUpdate`, `onConfigurationChanged`, `CGWindowList`, `adb reverse --list`).
2. **Respect Privilege & Session Boundaries**: Keep Windows `VelaHostService` (`LocalSystem`/Session 0) strictly limited to privileged OS duties (`SendSAS`, Winlogon, capture); keep user-environment tools, keys, and UI (`adb.exe`, tray, `HKCU`) in the interactive user process; guard all macOS AX/window calls against `targetPid == selfPid`.
3. **Reconcile State & Bound Every I/O**: Treat external mappings (`adb reverse`, VDD, mDNS, USB config, auto-start) as periodic idempotent reconciliation loops against live OS truth, never stale caches; bound every external I/O with explicit timeouts and cancellation safety.
4. **Survive All 6 Lifecycle Transitions**: Every new feature or hardware path must survive: (1) cold start / cold plug, (2) >=3 min sustained load or idle, (3) background / display sleep / wake, (4) transport roaming (`LAN <-> USB <-> P2P`), (5) abrupt disconnect & reconnect, and (6) in-place upgrade.
5. **Ship-What-You-Test & Artifact Verification**: Validate packaged release artifacts (`scripts/verify-artifact-metadata.py`), UI command routing (`scripts/test-windows-ui-ipc.mjs`), and Android lint/unit/native freshness checks (`cd android && ./gradlew :app:testDebugUnitTest :app:lintDebug :app:assembleDebug -PVELA_STRICT_NATIVE_FRESHNESS=true`), not just unit-tested internals. Run `python3 scripts/test-android-native-freshness.py` with the Android build environment configured when changing the JNI freshness gate.
6. **Observability-Driven Regression**: Every field diagnostic log turns into both missing telemetry coverage and an L2/L3 automated regression test.

## Verification Gates

Run all relevant checks before opening a PR (aligned with `.github/workflows/ci.yml`).

### Local Git Hooks (One-Time Setup)

Enable the tracked `.githooks/pre-commit` hook once per clone so formatting, Clippy, FFI header parity, script syntax, version sync, design token, and privacy checks run automatically on staged changes:

```sh
scripts/install-hooks.sh
```

### Shared Rust Core (`core/`)

```sh
cargo fmt --manifest-path core/Cargo.toml --all --check
cargo clippy --manifest-path core/Cargo.toml --workspace --locked --all-targets -- -D warnings
cargo test --manifest-path core/Cargo.toml --locked --workspace -- --skip wan_150ms_1pct_perf_gate --skip eu240_2pct_perf_gate --skip mobile_5g_60ms_spikes_perf_gate
cargo test --manifest-path core/Cargo.toml --locked -p vela-transport --test rtc_quic_e2e_perf_gate -- --test-threads=1
cargo test --manifest-path core/Cargo.toml --locked --workspace --doc
```

### Windows Host (`windows/`)

```sh
cargo fmt --manifest-path windows/Cargo.toml --check
cargo clippy --manifest-path windows/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path windows/Cargo.toml --locked
cargo build --manifest-path windows/Cargo.toml --locked
```

### macOS Host (`macos/`)

```sh
./scripts/build-rust-macos.sh
(cd macos && swift build --build-tests -Xswiftc -warnings-as-errors && swift test --skip-build)
```

### Android Client (`android/`)

```sh
cargo clippy --manifest-path core/Cargo.toml -p vela-ffi --locked --target aarch64-linux-android -- -D warnings
./scripts/build-rust-android.sh
(cd android && ./gradlew :app:testDebugUnitTest :app:lintDebug :app:assembleDebug -PVELA_STRICT_NATIVE_FRESHNESS=true)
```

### Scripts, FFI Header Parity, Version Sync, Design Tokens & Privacy Gates

```sh
diff -u core/vela-ffi/include/vela_ffi.h macos/Sources/CVelaCore/include/vela_ffi.h
cmp -s core/vela-ffi/include/vela_ffi.h macos/Sources/CVelaCore/include/vela_ffi.h
sh -n .githooks/pre-commit scripts/install-hooks.sh scripts/package-macos-release.sh
bash -n scripts/build-macos-app.sh scripts/build-rust-macos.sh scripts/build-rust-android.sh scripts/local-verify-macos.sh scripts/package-android-release.sh scripts/privacy-scan.sh scripts/setup-local-signing.sh scripts/e2e-android-adb.sh scripts/e2e-windows-remote-smoke.sh
scripts/e2e-android-adb.sh --self-test
scripts/e2e-windows-remote-smoke.sh --self-test
python3 -B -m py_compile scripts/*.py benchmarks/vela-bench/*.py
python3 -B scripts/check-ci-scope.py --self-test
python3 -B scripts/check-verified-ci.py --self-test
python3 -B -m unittest discover -s scripts -p 'test_*.py' -v
ruby scripts/test-workflow-policy.rb
python3 -B -m unittest discover -s benchmarks/vela-bench -p 'test_*.py' -v
python3 -B scripts/publish-update-feed.py --self-test
python3 -B scripts/render-release-notes.py --self-test
python3 -B scripts/check-version-sync.py --self-test
python3 -B scripts/check-version-sync.py --strict
python3 -B scripts/check-design-tokens.py --self-test
python3 -B scripts/check-design-tokens.py
python3 -B scripts/check-site-and-ui.py --require-node
python3 -B scripts/collect-baseline.py --self-test
python3 -B scripts/verify-artifact-metadata.py --self-test
scripts/privacy-scan.sh
```

## macOS Local-First CI Verification

On Apple Silicon macOS, run local verification and attest the PR head commit when pushing or opening PRs so routine PRs skip GitHub Actions macOS queue wait automatically while preserving Linux/Windows/Android checks:

```sh
scripts/local-verify-macos.sh --attest --push  # run full local macOS suite, push non-main branch, and post vela/local-macos-verified
scripts/local-verify-macos.sh --attest         # attest an already-pushed clean HEAD
scripts/local-verify-macos.sh --release        # optional release-profile local verification
```

- Trust boundary: CI skips `verify-macos` ONLY on `pull_request` events when the newest `vela/local-macos-verified` Commit Status is `state=success`, authored by the repository owner (`creator.type == "User"`), and its `tree=<40-hex>` matches `git rev-parse HEAD^{tree}` (fails closed on stale PR base, non-owner/fork status, or API errors).
- Escape hatches: pushes to `main`, PRs with `full_release_check=true`, and PRs labeled `force-cloud-macos` always run cloud `verify-macos`.

## Workflow & Release Verification

For changes to Actions permissions, triggers, or release workflows, run:

```sh
python3 -B -m unittest scripts/test_release_workflow.py -v
ruby scripts/test-workflow-policy.rb
```
