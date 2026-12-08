#ifndef VELA_FFI_H
#define VELA_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VelaServerHandle VelaServerHandle;

/// Event kinds pushed from Rust QUIC server into Swift Host.
#define VELA_EVENT_CLIENT_CONNECTED    1
#define VELA_EVENT_CLIENT_DISCONNECTED 2
#define VELA_EVENT_CONTROL_JSON        3
#define VELA_EVENT_ABR_UPDATE          4
#define VELA_EVENT_REQUEST_KEYFRAME    5
#define VELA_EVENT_FILE_RECEIVED       6
#define VELA_EVENT_FAST_INPUT          7

typedef void (*VelaHostEventCallback)(
    void *userdata,
    uint32_t event_kind,
    const uint8_t *data,
    size_t len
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
/// emitting `FileProgress` control messages at start and completion. Returns true if transfer was scheduled.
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

/// Enqueues an encoded audio frame (codec: 1=Opus, 2=PCM16) onto the active session's strictly
/// ordered FIFO audio pump. Returns true if accepted into the bounded queue.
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

/// Updates the active session's ABR frame-rate and bitrate ceilings (up to 120 fps / 50_000 kbps).
bool vela_server_set_target_fps_cap(
    const VelaServerHandle *handle,
    uint8_t max_fps,
    uint32_t max_bitrate_kbps
);

/// Stops the QUIC server, removes the handle from the thread-safe registry, and tears down
/// asynchronously without blocking caller threads or causing UAF on concurrent calls.
void vela_server_stop(VelaServerHandle *handle);

#ifdef __cplusplus
}
#endif

#endif // VELA_FFI_H
