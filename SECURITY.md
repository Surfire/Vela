# Security Policy

## Supported Versions

Security and privacy fixes are provided on the latest release series (`main` and the latest tagged release / release candidate):

| Version | Supported |
| :--- | :--- |
| Latest release / `main` | Yes |
| Older releases | Please upgrade to the latest release |

## Reporting a Vulnerability

Please **do not** report security or privacy vulnerabilities through public GitHub Issues or Discussions.

Instead, report them privately using GitHub's built-in **Private Vulnerability Reporting**:

- Open a private advisory at: <https://github.com/Surfire/Vela/security/advisories/new>

Please include as much detail as possible:
- Affected component and version (macOS Host / Windows Host / Android Client / Rust `core`, release tag or commit SHA)
- Clear reproduction steps or proof of concept
- Potential security or privacy impact

We aim to acknowledge reports within **3 business days** and coordinate a fix and disclosure timeline with you.

## Security & Privacy Scope

Vela handles screen capture, remote input injection, peer-to-peer encrypted tunnels, and optional biometric lock-screen unlock. Reports involving any of the following boundaries are treated as high priority:

- **Transport authentication & mTLS 1.3 pinning**: Certificate verification bypass, TOFU downgrade, pairing token replay, or unauthorized peer acceptance over QUIC / iroh P2P.
- **Lock-screen unlock & credential vault**: Plaintext persistence, memory retention, or unauthorized decryption of credentials stored in `AndroidKeyStore` AES-256-GCM + `BiometricPrompt`, or weaknesses in Apple RFB Type 30 DH authentication.
- **Windows SYSTEM service privilege boundary (`VelaHostService`)**: Privilege escalation, unsafe IPC between user-session UI and the `LocalSystem` service, or unsafe Winlogon desktop switching / `SendSAS` invocation.
- **Clipboard & input privacy**: Unexpected clipboard leakage, terminal voice auto-execution bypasses, or unintended telemetry / outbound network traffic.
- **Release & updater integrity**: SHA-256 verification bypasses, insecure update manifest handling, or packaging integrity issues.

## Verifying Release Provenance

Official release binaries, archives, and `SHA256SUMS.txt` are accompanied by GitHub Artifact Attestations (SLSA Build Provenance) signed via short-lived OIDC certificates during the official release workflow.

1. Verify SHA-256 checksums against `SHA256SUMS.txt`:
   ```sh
   shasum -a 256 -c SHA256SUMS.txt
   ```
2. Verify build provenance with the [GitHub CLI](https://cli.github.com/):
   ```sh
   gh attestation verify <ARTIFACT_PATH> --repo Surfire/Vela
   ```

