# Corresponding Source & Licensing Notice (AGPL-3.0-or-later §6 / §13)

Starting in **v0.8**, Vela's core engine and host/client applications (`core/`, `macos/`, `windows/`, `android/`) are licensed under the **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)** — see [`LICENSE`](LICENSE). A Commercial Dual-License is available separately for proprietary embedding or closed-source commercial redistribution.

The following components remain under the **MIT License** ([`LICENSE-MIT`](LICENSE-MIT)):

- `core/vela-protocol` (verbatim copy in [`core/vela-protocol/LICENSE`](core/vela-protocol/LICENSE))
- `SKILL.md`, plugin templates, and repository documentation
- All historical **`v0.1–v0.7.x`** releases (permanently MIT, non-retroactive)

Third-party dependency notices and platform SDK boundaries are documented in [`THIRD_PARTY.md`](THIRD_PARTY.md).

---

## Obtaining the Exact Corresponding Source for Any Release

To comply with **GNU AGPL-3.0-or-later §6 and §13**, every official release provides the exact Corresponding Source matching the distributed binaries (tagged release commit — not merely a moving `main` branch link):

1. **Release Asset Corresponding Source Archive (Preferred)**:
   Each official GitHub Release (`https://github.com/Surfire/Vela/releases/tag/<TAG>`, e.g., `v0.8.0` or `v0.8.0-rc.2`) attaches the version-pinned source archive:
   - `Vela-<TAG>-src.tar.gz` (checksummed in `SHA256SUMS.txt` alongside the binary artifacts)
   - Verify integrity before extracting:
     ```sh
     shasum -a 256 -c SHA256SUMS.txt --ignore-missing
     tar -xzf Vela-<TAG>-src.tar.gz
     ```
2. **Exact Git Tag or Commit Checkout**:
   ```sh
   git clone https://github.com/Surfire/Vela.git
   cd Vela
   git checkout <TAG>        # or: git checkout <EXACT_COMMIT_SHA>
   ```
   GitHub also serves the tagged archive at:
   `https://github.com/Surfire/Vela/archive/refs/tags/<TAG>.tar.gz`

To identify which release tag corresponds to an installed binary:
- **macOS (`VelaHost.app`)**: Check *Settings → About* or `defaults read /Applications/VelaHost.app/Contents/Info CFBundleShortVersionString`.
- **Windows (`vela-win.exe`)**: Check *Updates & About* or the Win32 `ProductVersion` file property.
- **Android (`Vela-android-arm64.apk`)**: Check Android App Info or `aapt2 dump badging Vela-android-arm64.apk`.

---

## Building from Corresponding Source

All Rust dependencies are pinned via `core/Cargo.lock` and `windows/Cargo.lock` (`--locked`):

### 1. Shared Rust Core (`core/`)
```sh
cargo test --manifest-path core/Cargo.toml --locked --workspace
```

### 2. macOS Host (macOS 15.0+, Apple Silicon `arm64`, Swift 6 + Rust stable)
```sh
./scripts/build-rust-macos.sh
VELA_ALLOW_UNSIGNED=1 ./scripts/package-macos-release.sh dist <(echo "Local build from source")
```

### 3. Windows Host (Windows 10 2004+ / 11 `x64`, MSVC + Rust stable + Inno Setup 6)
```powershell
cargo build --manifest-path windows/Cargo.toml --locked --release
# Optional installer:
iscc /DMyAppVersion=<VERSION> /DMySourceExe=windows\target\release\vela-win.exe /DMyOutputDir=dist windows\installer\vela.iss
```

### 4. Android Client (Android 10+ `arm64-v8a`, JDK 17 + Android SDK API 36 + NDK 27+)
```sh
./scripts/build-rust-android.sh
(cd android && ./gradlew :app:assembleRelease)
```

---

## Network Interaction Notice (AGPL-3.0 §13)

If you modify Vela (under `AGPL-3.0-or-later`) and make the Modified Version available to users interacting with it remotely over a computer network, you must prominently offer all users interacting with it remotely an opportunity to receive the Corresponding Source of your Modified Version from a network server at no charge under the terms of `AGPL-3.0-or-later`.

## Written Offer & Support

If you received a Vela binary distribution and have difficulty retrieving the Corresponding Source archive for your exact version or commit, open an issue at <https://github.com/Surfire/Vela/issues> naming the version and build number so the exact source snapshot can be provided.
