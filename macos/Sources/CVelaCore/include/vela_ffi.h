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

/// Copies the 64-char SHA-256 hex certificate fingerprint into `out_buf`. Returns bytes written.
size_t vela_server_fingerprint(const VelaServerHandle *handle, char *out_buf, size_t out_len);

/// Copies the server's `iroh` P2P EndpointId into `out_buf` (NUL-terminated).
/// Returns bytes written, or 0 if P2P is disabled.
size_t vela_server_p2p_endpoint_id(const VelaServerHandle *handle, char *out_buf, size_t out_len);

/// Sets the destination directory for incoming peer file transfers.
/// When set, incoming file streams emit `VELA_EVENT_FILE_RECEIVED` JSON payloads.
bool vela_server_set_file_download_dir(const VelaServerHandle *handle, const char *dir_path);

/// Streams a local file to the active connected client over a secondary bidi QUIC stream,
/// emitting `FileProgress` control messages at start and completion.
bool vela_server_send_file(
    const VelaServerHandle *handle,
    uint64_t transfer_id,
    const char *file_path
);

/// Returns the actual bound UDP port (useful when binding to port 0).
uint16_t vela_server_port(const VelaServerHandle *handle);

/// Sends a JSON-encoded ControlMessage to the active connected client.
bool vela_server_send_control_json(const VelaServerHandle *handle, const uint8_t *json_utf8, size_t len);

/// Sends an encoded video frame (Annex-B H.264/HEVC) on a dedicated QUIC uni-stream.
/// codec: 1 = H264, 2 = HEVC; flags: 0x01 = KEYFRAME, 0x02 = DISPOSABLE, 0x04 = TEN_BIT, 0x08 = CHROMA_444.
/// Returns true if a reference frame stalled (>120ms) and caller should force an IDR keyframe.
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

/// Sends a crisp lossless/Q95 4:4:4 still overlay image (format: 1=WebP, 2=PNG, 3=JPEG).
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

/// Sends an encoded audio frame (codec: 1=Opus, 2=PCM16) on a dedicated QUIC uni-stream.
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

/// Sends a client-rendered cursor update (position/visibility + optional PNG bitmap) over the
/// persistent `0x06` uni-stream. `png_bytes` may be NULL when `png_len == 0`.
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

/// Stops the QUIC server and frees all resources.
void vela_server_stop(VelaServerHandle *handle);

#ifdef __cplusplus
}
#endif

#endif // VELA_FFI_H
