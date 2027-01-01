#ifndef VELA_FFI_H
#define VELA_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VelaServerHandle VelaServerHandle;
typedef struct VelaClientHandle VelaClientHandle;
typedef struct VelaUpdaterWatchdogHandle VelaUpdaterWatchdogHandle;

/// Event kinds pushed from Rust QUIC server into Swift/Windows Host.
#define VELA_EVENT_CLIENT_CONNECTED    1
#define VELA_EVENT_CLIENT_DISCONNECTED 2
#define VELA_EVENT_CONTROL_JSON        3
#define VELA_EVENT_ABR_UPDATE          4
#define VELA_EVENT_REQUEST_KEYFRAME    5
#define VELA_EVENT_FILE_RECEIVED       6
#define VELA_EVENT_FAST_INPUT          7
/// Client -> Host virtual microphone audio packet (`0x08`): 18-byte big-endian `AudioFrameHeader` + payload.
#define VELA_EVENT_CLIENT_AUDIO        8
/// Peer -> Host low-priority binary asset (`0x07`): 15-byte big-endian `AssetFrameHeader` + payload.
#define VELA_EVENT_BINARY_ASSET        9

/// Event kinds pushed from Rust QUIC client into macOS/Windows/Linux Client.
/// - CONNECTED: UTF-8 JSON `{"remote":"...","fingerprint":"..."}`
/// - DISCONNECTED: UTF-8 reason string
/// - CONTROL_JSON: UTF-8 JSON `ControlMessage`
/// - VIDEO_FRAME: 22-byte big-endian `VideoFrameHeader` body + Annex-B bitstream
/// - STILL_FRAME: 13-byte big-endian `StillFrameHeader` body + WebP/PNG/JPEG bytes
/// - AUDIO_FRAME: 18-byte big-endian `AudioFrameHeader` body + Opus/PCM16 bytes
/// - CURSOR_UPDATE: 30-byte big-endian `CursorUpdateHeader` body + optional PNG bytes
/// - BINARY_ASSET: 15-byte big-endian `AssetFrameHeader` body + raw asset bytes
/// - FILE_RECEIVED: UTF-8 JSON `{"transfer_id":...,"path":"...","size_bytes":...,"sha256_hex":"..."}`
/// - DISPOSABLE_SKIPPED: packed big-endian `(gop_id: uint32_t, frame_id: uint32_t)` pairs (`N * 8` bytes)
#define VELA_CLIENT_EVENT_CONNECTED          1
#define VELA_CLIENT_EVENT_DISCONNECTED       2
#define VELA_CLIENT_EVENT_CONTROL_JSON       3
#define VELA_CLIENT_EVENT_VIDEO_FRAME        4
#define VELA_CLIENT_EVENT_STILL_FRAME        5
#define VELA_CLIENT_EVENT_AUDIO_FRAME        6
#define VELA_CLIENT_EVENT_CURSOR_UPDATE      7
#define VELA_CLIENT_EVENT_BINARY_ASSET       8
#define VELA_CLIENT_EVENT_FILE_RECEIVED      9
#define VELA_CLIENT_EVENT_DISPOSABLE_SKIPPED 10

/// Event kinds pushed from Rust `vela-rfb` Apple Screen Sharing (RFB 3.8/3.889) client.
/// - CONNECTED: `width`/`height` framebuffer size; `data`/`data_len` optional UTF-8 server name
/// - FRAME_RGBA: `width`/`height` output image size; `data`/`data_len` RGBA8 pixels
/// - DISCONNECTED: `data`/`data_len` UTF-8 disconnect reason
/// - ERROR: `data`/`data_len` UTF-8 error message
#define VELA_RFB_EVENT_CONNECTED    1
#define VELA_RFB_EVENT_FRAME_RGBA   2
#define VELA_RFB_EVENT_DISCONNECTED 3
#define VELA_RFB_EVENT_ERROR        4

/// Status codes returned by `vela_server_send_video_ex`.
#define VELA_SEND_OK            0
#define VELA_SEND_QUEUE_FULL    1
#define VELA_SEND_DISCONNECTED  2
#define VELA_SEND_INVALID_ARG   3

/// Watchdog actions returned by `vela_updater_watchdog_step`.
#define VELA_WATCHDOG_CONTINUE    0
#define VELA_WATCHDOG_STALL_ABORT 1

typedef void (*VelaHostEventCallback)(
    void *userdata,
    uint32_t event_kind,
    const uint8_t *data,
    size_t len
);

typedef void (*VelaClientEventCallback)(
    void *userdata,
    uint32_t event_kind,
    const uint8_t *data,
    size_t len
);

/// Zero-concat split-slice video callback passing header fields by value alongside a direct
/// borrowed pointer to the Annex-B bitstream payload.
typedef void (*VelaClientVideoSplitCallback)(
    void *userdata,
    uint32_t gop_id,
    uint32_t frame_id,
    uint64_t pts_us,
    uint16_t width,
    uint16_t height,
    uint8_t codec,
    uint8_t flags,
    const uint8_t *payload,
    size_t payload_len
);

typedef void (*VelaRfbEventCallback)(
    void *user_ctx,
    uint32_t event_kind,
    uint16_t width,
    uint16_t height,
    const uint8_t *data,
    size_t data_len
);

/// Starts the QUIC server on `bind_addr` (e.g. "0.0.0.0:47890") with persistent cert in `cert_dir`.
/// When `cert_dir` is non-NULL and non-empty, mutual peer authentication (`authorized_clients.json`
/// + `Hello.pairing_token`) is enforced by default.
VelaServerHandle *vela_server_start(
    const char *bind_addr,
    const char *cert_dir,
    VelaHostEventCallback callback,
    void *userdata
);

/// Starts the QUIC server with optional pure-Rust `iroh` P2P NAT traversal and custom relay URL.
/// `custom_relay_url` may be NULL or empty to use default n0 relays.
VelaServerHandle *vela_server_start_ex(
    const char *bind_addr,
    const char *cert_dir,
    bool p2p_enabled,
    const char *custom_relay_url,
    VelaHostEventCallback callback,
    void *userdata
);

/// Copies the 64-char SHA-256 hex certificate fingerprint into `out_buf` (NUL-terminated).
/// Returns bytes written (excluding NUL), or 0 on error.
size_t vela_server_fingerprint(const VelaServerHandle *handle, char *out_buf, size_t out_len);

/// Copies the server's `iroh` P2P EndpointId into `out_buf` (NUL-terminated).
/// Returns bytes written, or 0 if P2P is disabled.
size_t vela_server_p2p_endpoint_id(const VelaServerHandle *handle, char *out_buf, size_t out_len);

/// Copies the server's active pairing token into `out_buf` (NUL-terminated).
/// Returns bytes written, or 0 on invalid handle/buffer.
size_t vela_server_pairing_token(const VelaServerHandle *handle, char *out_buf, size_t out_len);

/// Rotates the server's pairing token to a fresh cryptographically random secret.
/// Previously enrolled peers remain authorized via `authorized_clients.json`.
/// If `out_buf` is non-NULL and `out_len > 0`, copies the new NUL-terminated token and returns bytes written.
size_t vela_server_rotate_pairing_token(
    const VelaServerHandle *handle,
    char *out_buf,
    size_t out_len
);

/// Returns the number of persistently enrolled client devices in `authorized_clients.json`.
size_t vela_server_authorized_peer_count(const VelaServerHandle *handle);

/// Returns the live host-enforced permission tier (`0 = observe_only`, `1 = virtual_only`,
/// `2 = full_control`) for the currently active session's verified peer.
uint8_t vela_server_active_client_permission_tier(const VelaServerHandle *handle);

/// Copies the verified `peer_id` of the currently active session into `out_buf` (NUL-terminated).
size_t vela_server_active_client_peer_id(
    const VelaServerHandle *handle,
    char *out_buf,
    size_t out_len
);

/// Updates the persisted permission tier (`0 = observe_only`, `1 = virtual_only`,
/// `2 = full_control`) for an enrolled `peer_id` in `authorized_clients.json`.
bool vela_server_set_peer_permission_tier(
    const VelaServerHandle *handle,
    const char *peer_id,
    uint8_t tier
);

/// Emergency security reset: revokes all persistently enrolled clients, closes any active
/// session immediately, and rotates the host pairing token.
size_t vela_server_revoke_all_peers(
    const VelaServerHandle *handle,
    char *out_buf,
    size_t out_len
);

/// Enables or disables mutual peer authentication enforcement on this server handle.
bool vela_server_set_auth_policy(const VelaServerHandle *handle, bool enforced);

/// Configures the persistent directory for client Ed25519 mTLS (`client_cert.der`/`client_key.der`)
/// and P2P (`p2p_client_secret.key`) identities. Passing NULL/empty switches to an ephemeral identity.
bool vela_client_set_identity_dir(const char *dir_path);

/// Copies the active client Ed25519 TLS certificate SHA-256 hex fingerprint into `out_buf` (NUL-terminated).
size_t vela_client_fingerprint(char *out_buf, size_t out_len);

/// Authorizes an incoming file transfer (`transfer_id`, up to `max_size_bytes <= 512 MiB`) for the
/// current active session before `accept_file_stream` writes any bytes to disk.
bool vela_server_authorize_file_transfer(
    const VelaServerHandle *handle,
    uint64_t transfer_id,
    uint64_t max_size_bytes
);

/// Sets the destination directory for incoming peer file transfers.
/// When set, incoming file streams (bounded to 512 MiB) emit `VELA_EVENT_FILE_RECEIVED` JSON payloads.
bool vela_server_set_file_download_dir(const VelaServerHandle *handle, const char *dir_path);

/// Asynchronously streams a local file to the active connected client over a secondary bidi QUIC stream,
/// emitting `FileProgress` control messages through 100% (done=false) or failure. Only a receiver can confirm save.
bool vela_server_send_file(
    const VelaServerHandle *handle,
    uint64_t transfer_id,
    const char *file_path
);

/// Returns the actual bound UDP port (useful when binding to port 0).
uint16_t vela_server_port(const VelaServerHandle *handle);

/// Enqueues a JSON-encoded ControlMessage onto the active session's strictly ordered FIFO control pump.
/// Returns true if accepted into the bounded queue; actual QUIC transmission happens asynchronously.
bool vela_server_send_control_json(const VelaServerHandle *handle, const uint8_t *json_utf8, size_t len);

/// Updates the host's live direct network endpoints JSON (`lan_ipv4`, `tailscale_ip`,
/// `global_ipv6s`, `port`) stored on `handle`. Immediately pushes `ControlMessage::HostDirectEndpoints`
/// to the active session ONLY if the peer has negotiated `vela-rtc` capabilities; legacy peers
/// never receive discriminant 60.
bool vela_server_set_direct_endpoints(
    const VelaServerHandle *handle,
    const uint8_t *json_ptr,
    size_t json_len
);

/// Enqueues an encoded video frame (Annex-B H.264/HEVC) onto the active session's strictly ordered
/// FIFO QUIC Stream-per-Frame sender pump, returning a granular `VELA_SEND_*` status code
/// (`0=OK`, `1=QUEUE_FULL`, `2=DISCONNECTED`, `3=INVALID_ARG`). Checks queue capacity before copying
/// `payload` so backpressure incurs zero wasted copies and callers can request an IDR on dropped
/// reference frames.
int32_t vela_server_send_video_ex(
    const VelaServerHandle *handle,
    uint32_t gop_id,
    uint32_t frame_id,
    uint64_t pts_us,
    uint16_t width,
    uint16_t height,
    uint8_t codec,
    uint8_t flags,
    const uint8_t *payload,
    size_t payload_len
);

/// Enqueues an encoded video frame (Annex-B H.264/HEVC) onto the active session's strictly ordered
/// FIFO QUIC Stream-per-Frame sender pump.
/// codec: 1 = H264, 2 = HEVC; flags: 0x01 = KEYFRAME, 0x02 = DISPOSABLE, 0x04 = TEN_BIT, 0x08 = CHROMA_444.
/// Returns true if the frame was enqueued for asynchronous transmission. Reference-frame stalls
/// (>200ms) are signaled asynchronously via `VELA_EVENT_REQUEST_KEYFRAME` and `VELA_EVENT_ABR_UPDATE`.
bool vela_server_send_video(
    const VelaServerHandle *handle,
    uint32_t gop_id,
    uint32_t frame_id,
    uint64_t pts_us,
    uint16_t width,
    uint16_t height,
    uint8_t codec,
    uint8_t flags,
    const uint8_t *payload,
    size_t payload_len
);

/// Enqueues a crisp lossless/Q95 4:4:4 still overlay image (format: 1=WebP, 2=PNG, 3=JPEG)
/// asynchronously at lower QUIC priority than live video. Returns true if enqueued.
bool vela_server_send_still(
    const VelaServerHandle *handle,
    uint32_t gop_id,
    uint32_t frame_id,
    uint16_t width,
    uint16_t height,
    uint8_t format,
    const uint8_t *payload,
    size_t payload_len
);

/// Enqueues an encoded audio frame (codec: 1=Opus, 2=PCM16) onto the active session's depth-3
/// drop-oldest audio pump. Returns true if accepted.
bool vela_server_send_audio_frame(
    const VelaServerHandle *handle,
    uint32_t seq,
    uint64_t pts_us,
    uint32_t sample_rate,
    uint8_t channels,
    uint8_t codec,
    const uint8_t *payload,
    size_t len
);

/// Submits interleaved float32 PCM samples (`num_frames * channels` floats) from the host capture
/// callback to be encoded with pure-Rust `rusty-opus` (`RestrictedLowDelay`, `128 kbps`) and sent
/// over the active session (`10ms` + `0x19` redundant datagram when the peer negotiated
/// `ProtocolExtensionCapabilities.version >= 3` and `max_datagram >= 1080`, or `20ms` over `0x03`
/// uni-stream for legacy peers).
bool vela_server_submit_audio_pcm_f32(
    const VelaServerHandle *handle,
    uint64_t pts_us,
    uint32_t sample_rate,
    uint8_t channels,
    const float *pcm_f32,
    size_t num_frames
);

/// Enqueues a client-rendered cursor update (position/visibility + optional PNG bitmap) onto the
/// active session's ordered cursor pump (position-only updates use QUIC datagrams when available;
/// PNG shape updates use the reliable `0x06` uni-stream). `png_bytes` may be NULL when `png_len == 0`.
bool vela_server_send_cursor_update(
    const VelaServerHandle *handle,
    bool visible,
    uint16_t hot_x,
    uint16_t hot_y,
    uint16_t width,
    uint16_t height,
    float x_norm,
    float y_norm,
    uint64_t shape_hash,
    const uint8_t *png_bytes,
    size_t png_len
);

/// Extended cursor update C-ABI carrying `in_bounds` (preserving real coordinates across typing
/// auto-hide) and `input_echo_seq` (16-bit causal echo of the latest applied `FastInput.aux` seq).
bool vela_server_send_cursor_update_ex(
    const VelaServerHandle *handle,
    bool visible,
    uint16_t hot_x,
    uint16_t hot_y,
    uint16_t width,
    uint16_t height,
    float x_norm,
    float y_norm,
    uint64_t shape_hash,
    const uint8_t *png_bytes,
    size_t png_len,
    bool in_bounds,
    uint16_t input_echo_seq
);

/// Updates the active session's ABR frame-rate and bitrate ceilings (up to 120 fps / 50_000 kbps).
bool vela_server_set_target_fps_cap(
    const VelaServerHandle *handle,
    uint8_t max_fps,
    uint32_t max_bitrate_kbps
);

/// Returns the active session's lock-free `VelaRtc` pacer queued wire delay in milliseconds
/// (`0` on LAN `StreamPerFrame` sessions or when idle/disconnected).
uint32_t vela_server_video_queue_delay_ms(
    const VelaServerHandle *handle
);

/// Enqueues a low-priority offloaded binary asset (`0x07`, asset_kind: 1=AppIcon,
/// 2=WindowThumbnail, 3=ClipboardImage) strictly below live video priority.
bool vela_server_send_binary_asset(
    const VelaServerHandle *handle,
    uint8_t asset_kind,
    uint64_t asset_id,
    uint16_t flags,
    const uint8_t *payload,
    size_t payload_len
);

/// Stops the QUIC server, removes the handle from the thread-safe registry, drains any in-flight
/// C callbacks so `userdata` is guaranteed never accessed after return, and tears down cleanly.
void vela_server_stop(VelaServerHandle *handle);

// --- Shared `vela-domain` security & sanitization helpers ---

/// Verifies an Ed25519 signature over `message`.
/// Accepts either raw 32-byte public key + raw 64-byte signature, or UTF-8 hex/base64 encoded
/// key/signature bytes. Never panics; returns false on any malformed input or bad signature.
bool vela_domain_verify_manifest_ed25519(
    const uint8_t *public_key,
    size_t public_key_len,
    const uint8_t *message,
    size_t message_len,
    const uint8_t *signature,
    size_t signature_len
);

/// Sanitizes an untrusted peer filename (strips path traversal, reserved Windows device names,
/// control/bidi spoofing chars) into `out_buf` (NUL-terminated). Returns bytes written, or 0 on error.
size_t vela_domain_sanitize_filename(
    const char *raw_name,
    char *out_buf,
    size_t out_len
);

// --- Shared `vela-domain::updater` C-ABI helpers ---

/// Plans ordered, origin-pinned HTTPS update feed URLs for `channel` ("stable"/"prerelease") and
/// `platform` ("macos"/"windows"/"android") with optional JSON `mirror_prefixes_json` (may be NULL
/// or empty). Writes a NUL-terminated JSON string array into `out_buf`.
/// Returns bytes written (excluding NUL), or 0 on error / invalid input / buffer too small.
size_t vela_updater_plan_urls(
    const char *channel,
    const char *platform,
    const char *mirror_prefixes_json,
    char *out_buf,
    size_t out_len
);

/// Validates an update download URL against pinned GitHub release origins and optional JSON
/// `allowed_mirrors_json` (may be NULL or empty). Returns true iff allowed.
bool vela_updater_validate_url(
    const char *url,
    const char *allowed_mirrors_json
);

/// Verifies detached Ed25519 signature (`signature_b64`, hex or base64) over `manifest_json`,
/// validates channel/platform/SemVer/SHA-256/URL allowlist, and writes normalized compact JSON
/// (`{"version","build","url","sha256","notes","min_os"}`) into `out_buf` (NUL-terminated).
/// Returns bytes written (excluding NUL), or 0 on verification/validation failure or buffer too small.
size_t vela_updater_verify_manifest(
    const char *manifest_json,
    const char *signature_b64,
    const char *expected_channel,
    const char *expected_platform,
    char *out_buf,
    size_t out_len
);

/// Creates a streaming download speed/stall watchdog handle backed by a thread-safe HandleTable.
VelaUpdaterWatchdogHandle *vela_updater_watchdog_new(
    uint64_t min_bytes_per_sec,
    uint64_t grace_ms,
    uint64_t stall_window_ms
);

/// Advances the download speed watchdog with monotonic `now_ms` and cumulative `total_bytes`.
/// Returns `VELA_WATCHDOG_CONTINUE` (0) or `VELA_WATCHDOG_STALL_ABORT` (1); returns 0 on invalid handle.
int32_t vela_updater_watchdog_step(
    const VelaUpdaterWatchdogHandle *handle,
    uint64_t now_ms,
    uint64_t total_bytes
);

/// Destroys a watchdog handle. NULL or double-free is a safe no-op.
void vela_updater_watchdog_free(VelaUpdaterWatchdogHandle *handle);

// --- Desktop/Cross-Platform Client Mode C-ABI ---

/// Connects a Vela QUIC client to `candidates_csv` (comma-separated `"ip:port"` list; may be NULL
/// when `p2p_endpoint_id` is non-empty) with optional SHA-256 hex certificate pinning and optional
/// `iroh` P2P EndpointId. Uses persistent Ed25519 client identity configured via
/// `vela_client_set_identity_dir`. Returns an opaque handle backed by a thread-safe HandleTable,
/// or NULL on failure (after emitting `VELA_CLIENT_EVENT_DISCONNECTED`).
VelaClientHandle *vela_client_connect(
    const char *candidates_csv,
    const char *pinned_fp_hex,
    const char *p2p_endpoint_id,
    VelaClientEventCallback cb,
    void *userdata
);

/// Registers (or clears when `cb` is NULL) a zero-concat split-slice video callback on a live
/// client handle, avoiding intermediate header+payload concatenation copies on video receive.
bool vela_client_set_video_split_callback(
    const VelaClientHandle *handle,
    VelaClientVideoSplitCallback cb,
    void *userdata
);

/// Disconnects and destroys a client handle, gating and draining all in-flight C callbacks so
/// `userdata` is guaranteed never accessed after return. Double-disconnect is a safe no-op.
void vela_client_disconnect(VelaClientHandle *handle);

/// Enqueues a JSON-encoded `ControlMessage` onto the client's strictly ordered FIFO control pump.
bool vela_client_send_control_json(
    const VelaClientHandle *handle,
    const uint8_t *json_utf8,
    size_t len
);

/// Enqueues a high-rate binary `FastInputPacket` (op: 1=PointerMove, 2=PointerDelta, 3=Scroll,
/// 4=Stylus, 5=GamepadState) onto the client's ordered pump (coalesced pointer/stylus/analog
/// gamepad motion uses QUIC datagrams). Use `vela_client_send_fast_input_ex` when `aux` or `f4`
/// must be populated (e.g. `GamepadState` button bitmask & packed triggers).
bool vela_client_send_fast_input(
    const VelaClientHandle *handle,
    uint8_t op,
    uint8_t flags,
    float a,
    float b,
    float c,
    float d
);

/// Enqueues a full 24-byte binary `FastInputPacket` (op: 1=PointerMove, 2=PointerDelta, 3=Scroll,
/// 4=Stylus, 5=GamepadState, 6=PointerButton, 7=Key) preserving `flags`, `aux`, and `f0..f4`.
bool vela_client_send_fast_input_ex(
    const VelaClientHandle *handle,
    uint8_t op,
    uint8_t flags,
    uint16_t aux,
    float f0,
    float f1,
    float f2,
    float f3,
    float f4
);

/// Returns the live QUIC transport smoothed RTT in milliseconds for an active client handle,
/// or `0` if `handle` is NULL or disconnected.
uint32_t vela_client_rtt_ms(const VelaClientHandle *handle);

/// Enqueues a Client -> Host virtual-microphone Opus audio packet (`0x08`) onto the client's
/// strictly ordered FIFO pump.
bool vela_client_send_client_audio(
    const VelaClientHandle *handle,
    uint32_t seq,
    uint64_t pts_us,
    uint32_t sample_rate,
    uint8_t channels,
    const uint8_t *payload,
    size_t len
);

/// Enqueues a Client -> Host low-priority binary asset (`0x07`) onto the client's ordered pump.
bool vela_client_send_binary_asset(
    const VelaClientHandle *handle,
    uint8_t asset_kind,
    uint64_t asset_id,
    uint16_t flags,
    const uint8_t *payload,
    size_t payload_len
);

/// Rebinds the client's underlying UDP socket / notifies `iroh` after a network interface switch
/// (Wi-Fi <-> Ethernet / 5G roaming) for seamless QUIC migration.
bool vela_client_rebind_network(const VelaClientHandle *handle);

/// Sets the destination directory for incoming peer file transfers on this client handle.
/// When set, authorized incoming file streams (bounded to 512 MiB) emit `VELA_CLIENT_EVENT_FILE_RECEIVED`.
bool vela_client_set_file_download_dir(
    const VelaClientHandle *handle,
    const char *dir_path
);

/// Authorizes an incoming file transfer (`transfer_id`, up to `max_size_bytes <= 512 MiB`) for this
/// client session before `accept_file_stream` writes any bytes to disk.
bool vela_client_authorize_file_transfer(
    const VelaClientHandle *handle,
    uint64_t transfer_id,
    uint64_t max_size_bytes
);

/// Asynchronously streams a local file to the connected host over a secondary bidi QUIC stream (`0x04`),
/// emitting `FileProgress` control messages through 100% (done=false) or failure. Only a receiver can confirm save.
/// Returns true if the transfer was scheduled.
bool vela_client_send_file(
    const VelaClientHandle *handle,
    uint64_t transfer_id,
    const char *file_path
);

// --- Cross-Platform `vela-rfb` Apple Screen Sharing (RFB 3.8/3.889) C-ABI ---

/// Connects to comma-separated `host:port` RFB endpoints (e.g. `"127.0.0.1:5900"`) using
/// Apple DH (Security Type 30) with `RfbConnectOptions::default()` (Security Type 1 / None
/// is strictly rejected). Returns a non-zero handle ID on success, or `0` on invalid arguments
/// or connection/authentication failure (emitting `VELA_RFB_EVENT_ERROR` on failure when `cb`
/// is non-NULL).
uint64_t vela_rfb_connect(
    const char *endpoints_csv,
    const char *username,
    const char *password,
    VelaRfbEventCallback cb,
    void *user_ctx
);

/// Queues lock-screen wake + unlock password typing over an active RFB handle.
/// Password bytes are zeroized on drop and never logged.
bool vela_rfb_type_unlock_password(uint64_t handle, const char *password);

/// Sends a normalized pointer event (`x_norm`, `y_norm` in `[0.0, 1.0]`, RFB `button_mask`).
bool vela_rfb_send_pointer(uint64_t handle, float x_norm, float y_norm, uint8_t button_mask);

/// Sends an X11 keysym key press/release event over an active RFB handle.
bool vela_rfb_send_key(uint64_t handle, uint32_t keysym, bool down);

/// Pauses or resumes framebuffer updates while keeping the RFB TCP session alive.
bool vela_rfb_set_paused(uint64_t handle, bool paused);

/// Disconnects an active RFB handle, suppresses subsequent callbacks, drains all in-flight
/// callbacks so `user_ctx` is never accessed after return, and shuts down the runtime.
/// Safe no-op for `0` or already-disconnected handles.
void vela_rfb_disconnect(uint64_t handle);

// --- Single-Source-of-Truth Zero-Allocation Adaptive Playout Pacer C-ABI ---

/// Fixed-layout POD state matching `vela_transport::AdaptivePlayoutPacer` byte-for-byte
/// (112 bytes, zero heap allocations, value-copyable across Swift/C/Rust).
typedef struct VelaPlayoutPacerState {
    uint32_t initial_fps;
    uint8_t has_last;
    uint8_t cadence_window_len;
    uint8_t cadence_window_cursor;
    uint8_t _pad0;
    int64_t last_arrival_ns;
    uint64_t last_pts_us;
    double peak_jitter_ns;
    int64_t anchor_arrival_ns;
    uint64_t anchor_pts_us;
    int64_t last_scheduled_render_ns;
    int64_t cadence_window[5];
    uint64_t cadence_samples;
    double cadence_interval_ns;
} VelaPlayoutPacerState;

/// Initializes `state` for `initial_fps` (clamped to `[15, 120]`). NULL is a safe no-op.
void vela_playout_pacer_init(VelaPlayoutPacerState *state, uint32_t initial_fps);

/// Resets `state` to its initial cadence and zero jitter. NULL is a safe no-op.
void vela_playout_pacer_reset(VelaPlayoutPacerState *state);

/// Advances the playout jitter pacer for one frame. Returns `true` and writes `*out_render_ts_ns`
/// when smoothing is active; returns `false` on clean LAN/USB (`0.0ms` immediate present), idle
/// re-anchor, or active interactive low-jitter bypass.
bool vela_playout_pacer_compute_render_ts(
    VelaPlayoutPacerState *state,
    int64_t now_ns,
    uint64_t frame_pts_us,
    uint32_t fallback_fps,
    bool ultra_low_latency,
    int64_t last_user_input_ns,
    int64_t *out_render_ts_ns
);

/// Returns `true` when an already-decoded display queue (`backlog_frames > 2`) exceeds the active
/// playout age budget and can safely drop this decoded frame to catch up.
bool vela_playout_pacer_should_drop_stale(
    const VelaPlayoutPacerState *state,
    size_t backlog_frames,
    uint32_t frame_age_ms
);

/// Returns the current wall-clock decayed peak arrival jitter in milliseconds.
double vela_playout_pacer_peak_jitter_ms(const VelaPlayoutPacerState *state);

/// Returns the dynamically estimated stream cadence in FPS (`[15, 120]`).
uint32_t vela_playout_pacer_estimated_fps(const VelaPlayoutPacerState *state);

// --- Single-Source-of-Truth Content-Aware Budget & Progressive Refinement C-ABI ---

#define VELA_VISION_SCENE_STATIC        0
#define VELA_VISION_SCENE_UI_LOCAL_EDIT 1
#define VELA_VISION_SCENE_SCROLL_PAN    2
#define VELA_VISION_SCENE_HIGH_MOTION   3
#define VELA_VISION_SCENE_SCENE_CUT     4

#define VELA_VISION_REFINE_NONE  0
#define VELA_VISION_REFINE_PASS1 1
#define VELA_VISION_REFINE_PASS2 2

/// Fixed-layout POD encoding directive matching `vela_transport::VisionDirective` (16 bytes).
typedef struct VelaVisionDirective {
    uint8_t scene_class;
    uint8_t refine_pass;
    uint8_t is_refinement_frame;
    uint8_t max_qp_hint;
    uint32_t effective_bitrate_kbps;
    uint32_t max_frame_bytes_hint;
    uint16_t novelty_permille;
    uint16_t moved_permille;
} VelaVisionDirective;

/// Fixed-layout POD state matching `vela_transport::VisionEngine` (296 bytes, zero heap allocs).
typedef struct VelaVisionState {
    uint16_t width;
    uint16_t height;
    uint8_t target_fps;
    uint8_t has_prev_luma;
    uint8_t refine_stage_done;
    uint8_t needs_refine;
    uint8_t last_scene_class;
    uint8_t last_was_high_motion;
    uint8_t _pad0[6];
    int64_t last_motion_ns;
    int64_t last_frame_ns;
    uint32_t last_encoded_bytes;
    uint16_t ema_novelty_permille;
    uint16_t ema_moved_permille;
    uint8_t prev_luma[256];
} VelaVisionState;

/// Initializes `state` for `width x height @ target_fps`. NULL is a safe no-op.
void vela_vision_init(VelaVisionState *state, uint16_t width, uint16_t height, uint8_t target_fps);

/// Resets `state` cleanly. NULL is a safe no-op.
void vela_vision_reset(VelaVisionState *state);

/// Updates geometry and target FPS on `state`. NULL is a safe no-op.
void vela_vision_set_geometry(
    VelaVisionState *state,
    uint16_t width,
    uint16_t height,
    uint8_t target_fps
);

/// Evaluates one frame using a 16x16 (256-byte) sparse luma probe and writes `*out_directive`.
bool vela_vision_on_frame_luma(
    VelaVisionState *state,
    int64_t now_ns,
    const uint8_t *luma_16x16,
    uint32_t network_budget_kbps,
    bool is_lan,
    VelaVisionDirective *out_directive
);

/// Evaluates one frame using OS-native changed/moved surface ratios in permille (`0..=1000`).
bool vela_vision_on_frame_rects(
    VelaVisionState *state,
    int64_t now_ns,
    uint16_t changed_permille,
    uint16_t moved_permille,
    uint32_t network_budget_kbps,
    bool is_lan,
    VelaVisionDirective *out_directive
);

/// Records encoded frame feedback for the progressive refinement controller.
void vela_vision_on_encoded(
    VelaVisionState *state,
    uint32_t encoded_bytes,
    bool was_keyframe,
    bool was_refinement
);

/// Returns milliseconds until the next progressive refinement poll (`-1` if none pending, `0` if due).
int32_t vela_vision_next_refine_delay_ms(const VelaVisionState *state, int64_t now_ns);

/// Polls whether a single-stream progressive refinement P-frame should be emitted right now.
/// Returns `true` iff `out_directive->is_refinement_frame != 0`.
bool vela_vision_poll_refine(
    VelaVisionState *state,
    int64_t now_ns,
    uint32_t network_budget_kbps,
    bool is_lan,
    uint32_t pacer_queue_delay_ms,
    VelaVisionDirective *out_directive
);

#ifdef __cplusplus
}
#endif

#endif // VELA_FFI_H
