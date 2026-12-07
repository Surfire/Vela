# Vela Engineering & Axiomatic Design Guidelines

Vela is a MIT-licensed, non-intrusive Android → macOS remote desktop built with:
- `core/`: Shared Rust protocol, QUIC Stream-per-Frame transport (`quinn`), mTLS 1.3 pairing, and C/JNI FFI (`vela-protocol`, `vela-transport`, `vela-ffi`).
- `macos/`: Native Swift 6 macOS Host (`CGVirtualDisplay`, `ScreenCaptureKit`, `VideoToolbox`, `AXUIElement`, `CGEventKeyboardSetUnicodeString`).
- `android/`: Native Kotlin + Jetpack Compose Android client (`MediaCodec` zero-copy `SurfaceView`, `BitmapOverlay`, sentinel-buffered IME bridge, collapsible bottom dock).

## Hard Engineering Red Lines

1. **Respect macOS Single-Seat OS Reality**:
   - Never claim or hack global dual-cursor/dual-focus. Anchor focus arbitration strictly to `CGEventSourceSecondsSinceLastEventType(.hidSystemState, ...)`: Mac HID active (`<1.5s`) defaults to Mode A semantic-only; idle (`>=1.5s`) allows direct control without pointless focus ping-pong.
   - Never run permanent full-tree `AXObserver` sync or force `AXManualAccessibility` on Electron/Chromium. All AX calls run on a dedicated background serial queue with `AXUIElementSetMessagingTimeout(..., 0.08)` (80ms circuit breaker).
2. **Protect Video & Tunnel Stability**:
   - Never send multi-packet 60fps video over QUIC Unreliable Datagrams. Use `QUIC Stream-per-Frame` with `max_udp_payload_size <= 1120` bytes (safe over 5G IPv6 + FlClash TUN + Tailscale 1280B MTU).
   - Never `stream.reset()` an ordinary mid-GOP reference P-frame silently. Only reset disposable non-reference frames, or fence on `gop_id` and emit a new IDR while resetting the obsolete GOP.
3. **Zero-Bloat Rendering & Input**:
   - Do not introduce FFmpeg software decode or hand-rolled YUV OpenGL shaders for MVP; use `MediaCodec -> SurfaceView` (HWC zero-copy) + `BitmapOverlay` (250ms idle crisp lossless WebP 4:4:4; also shared by M3 RFB).
   - Never auto-append `\r`/`\n` for voice input in terminal/IDE apps; always route through the Android voice preview capsule and Bracketed Paste (`\x1b[200~...\x1b[201~`) for multi-line terminal pastes.
   - Keep Android gestures conflict-free with Android 10+ edge back gestures and Chinese ROM 3-finger screenshot/split-screen gestures.
4. **MIT Axiomatic Design Gate**:
   - Every non-trivial feature, protocol change, or UI control must satisfy FR↔DP Independence, Zero Hot-Path Tax, Minimum Information Content, Real OS/Protocol Boundaries, and Real Verifiability.
5. **Real Verification Only**:
   - Strictly distinguish compiled, unit-tested, and live-verified on real macOS + Android hardware.
