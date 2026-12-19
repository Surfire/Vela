## Summary

<!-- Briefly describe what this PR changes and why. -->

Closes #

## Type of Change

- [ ] Bug fix (non-breaking change that fixes an issue)
- [ ] New feature (non-breaking change that adds functionality)
- [ ] Documentation / website / CI improvement
- [ ] Breaking change

## Verification

Run the checks relevant to your change before requesting review (see [CONTRIBUTING.md](../CONTRIBUTING.md)):

- [ ] `cargo fmt --manifest-path core/Cargo.toml --all --check`
- [ ] `cargo clippy --manifest-path core/Cargo.toml --workspace --locked --all-targets -- -D warnings`
- [ ] `cargo test --manifest-path core/Cargo.toml --locked --workspace`
- [ ] `cd macos && swift test` (if touching `macos/` or `core/`)
- [ ] `cargo fmt/clippy/test --manifest-path windows/Cargo.toml` (if touching `windows/` or `core/`)
- [ ] `cd android && ./gradlew :app:testDebugUnitTest` (if touching `android/` or `core/`)
- [ ] `python3 -B scripts/check-version-sync.py` and `scripts/privacy-scan.sh`
- [ ] Added or updated regression test(s) covering real observable behavior

## Architecture & Privacy Checklist

- [ ] Respects single-seat HID idle arbitration (`1.5s`) and `80ms` AX/UIA circuit breaker
- [ ] Preserves QUIC Stream-per-Frame, `max_udp_payload_size <= 1120`, and `gop_id` epoch fencing
- [ ] Never auto-appends `\r`/`\n` for terminal/IDE voice input and keeps Android gestures conflict-free
- [ ] Contains no personal IPs, hostnames, paths, certificates, keystores, or private screenshots
- [ ] I agree that my contribution is licensed under the applicable module license ([AGPL-3.0-or-later](../LICENSE) for core engine & apps, [MIT](../LICENSE-MIT) for `vela-protocol`, `SKILL.md`, plugin templates, and docs) and the contributor terms in [CONTRIBUTING.md](../CONTRIBUTING.md)
