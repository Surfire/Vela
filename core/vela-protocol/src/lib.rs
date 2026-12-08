//! Vela wire protocol: zero-copy framing for QUIC Stream-per-Frame video/still media
//! and compact postcard-encoded control, IME, AX, and window management messages.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u16 = 1;
pub const DEFAULT_PORT: u16 = 47890;

/// Safe QUIC UDP payload cap below double-tunnel MTU (5G IPv6 + FlClash TUN + Tailscale 1280B).
pub const SAFE_QUIC_MAX_UDP_PAYLOAD: u16 = 1120;

/// First byte on unidirectional QUIC streams.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniStreamKind {
    VideoFrame = 0x01,
    StillFrame = 0x02,
    AudioFrame = 0x03,
}

impl TryFrom<u8> for UniStreamKind {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x01 => Ok(Self::VideoFrame),
            0x02 => Ok(Self::StillFrame),
            0x03 => Ok(Self::AudioFrame),
            _ => Err(ProtocolError::UnknownStreamKind(v)),
        }
    }
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("truncated frame header: expected {expected} bytes, got {actual}")]
    TruncatedHeader { expected: usize, actual: usize },
    #[error("unknown stream kind: 0x{0:02x}")]
    UnknownStreamKind(u8),
    #[error("unknown codec id: {0}")]
    UnknownCodec(u8),
    #[error("unknown still format id: {0}")]
    UnknownStillFormat(u8),
    #[error("control message too large: {0} bytes")]
    MessageTooLarge(usize),
    #[error("postcard error: {0}")]
    Postcard(#[from] postcard::Error),
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264 = 1,
    Hevc = 2,
}

impl TryFrom<u8> for VideoCodec {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::H264),
            2 => Ok(Self::Hevc),
            _ => Err(ProtocolError::UnknownCodec(v)),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioCodec {
    Opus = 1,
    Pcm16 = 2,
}

impl TryFrom<u8> for AudioCodec {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::Opus),
            2 => Ok(Self::Pcm16),
            _ => Err(ProtocolError::UnknownCodec(v)),
        }
    }
}

/// First byte on secondary bidirectional QUIC streams carrying streaming file transfers.
pub const BIDI_STREAM_FILE_TRANSFER: u8 = 0x04;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StillFormat {
    WebP = 1,
    Png = 2,
    Jpeg = 3,
}

impl TryFrom<u8> for StillFormat {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::WebP),
            2 => Ok(Self::Png),
            3 => Ok(Self::Jpeg),
            _ => Err(ProtocolError::UnknownStillFormat(v)),
        }
    }
}

pub const VIDEO_FLAG_KEYFRAME: u8 = 0x01;
pub const VIDEO_FLAG_DISPOSABLE: u8 = 0x02;

/// Fixed 22-byte header (after 1-byte UniStreamKind) for Stream-per-Frame video packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFrameHeader {
    pub gop_id: u32,
    pub frame_id: u32,
    pub pts_us: u64,
    pub width: u16,
    pub height: u16,
    pub codec: VideoCodec,
    pub flags: u8,
}

impl VideoFrameHeader {
    pub const WIRE_LEN: usize = 22;

    pub fn is_keyframe(&self) -> bool {
        (self.flags & VIDEO_FLAG_KEYFRAME) != 0
    }

    pub fn is_disposable(&self) -> bool {
        (self.flags & VIDEO_FLAG_DISPOSABLE) != 0
    }

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::VideoFrame as u8);
        dst.put_u32(self.gop_id);
        dst.put_u32(self.frame_id);
        dst.put_u64(self.pts_us);
        dst.put_u16(self.width);
        dst.put_u16(self.height);
        dst.put_u8(self.codec as u8);
        dst.put_u8(self.flags);
    }

    /// Decodes from a buffer positioned immediately AFTER the 1-byte `UniStreamKind`.
    pub fn decode_body(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let gop_id = src.get_u32();
        let frame_id = src.get_u32();
        let pts_us = src.get_u64();
        let width = src.get_u16();
        let height = src.get_u16();
        let codec = VideoCodec::try_from(src.get_u8())?;
        let flags = src.get_u8();
        Ok(Self {
            gop_id,
            frame_id,
            pts_us,
            width,
            height,
            codec,
            flags,
        })
    }
}

/// Fixed 13-byte header (after 1-byte UniStreamKind) for Hybrid Still-Sharpness frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StillFrameHeader {
    pub gop_id: u32,
    pub frame_id: u32,
    pub width: u16,
    pub height: u16,
    pub format: StillFormat,
}

impl StillFrameHeader {
    pub const WIRE_LEN: usize = 13;

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::StillFrame as u8);
        dst.put_u32(self.gop_id);
        dst.put_u32(self.frame_id);
        dst.put_u16(self.width);
        dst.put_u16(self.height);
        dst.put_u8(self.format as u8);
    }

    pub fn decode_body(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let gop_id = src.get_u32();
        let frame_id = src.get_u32();
        let width = src.get_u16();
        let height = src.get_u16();
        let format = StillFormat::try_from(src.get_u8())?;
        Ok(Self {
            gop_id,
            frame_id,
            width,
            height,
            format,
        })
    }
}

/// Fixed 18-byte header (after 1-byte `UniStreamKind::AudioFrame = 0x03`) for live audio packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFrameHeader {
    pub seq: u32,
    pub pts_us: u64,
    pub sample_rate: u32,
    pub channels: u8,
    pub codec: AudioCodec,
}

impl AudioFrameHeader {
    pub const WIRE_LEN: usize = 18;

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::AudioFrame as u8);
        dst.put_u32(self.seq);
        dst.put_u64(self.pts_us);
        dst.put_u32(self.sample_rate);
        dst.put_u8(self.channels);
        dst.put_u8(self.codec as u8);
    }

    /// Decodes from a buffer positioned immediately AFTER the 1-byte `UniStreamKind`.
    pub fn decode_body(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let seq = src.get_u32();
        let pts_us = src.get_u64();
        let sample_rate = src.get_u32();
        let channels = src.get_u8();
        let codec = AudioCodec::try_from(src.get_u8())?;
        Ok(Self {
            seq,
            pts_us,
            sample_rate,
            channels,
            codec,
        })
    }
}

/// Fixed 16-byte header (after 1-byte `BIDI_STREAM_FILE_TRANSFER = 0x04`) for file streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStreamHeader {
    pub transfer_id: u64,
    pub size_bytes: u64,
}

impl FileStreamHeader {
    pub const WIRE_LEN: usize = 16;

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(BIDI_STREAM_FILE_TRANSFER);
        dst.put_u64(self.transfer_id);
        dst.put_u64(self.size_bytes);
    }

    /// Decodes from a buffer positioned immediately AFTER the 1-byte `BIDI_STREAM_FILE_TRANSFER`.
    pub fn decode_body(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let transfer_id = src.get_u64();
        let size_bytes = src.get_u64();
        Ok(Self {
            transfer_id,
            size_bytes,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Orientation {
    Portrait,
    Landscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScrollPhase {
    Began,
    Changed,
    Ended,
    Momentum,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMode {
    /// Mode A: strictly non-intrusive on-demand AX semantic action / background-safe text.
    SemanticOnly,
    /// Mode B: HID-idle-gated direct virtual display control or explicit focus-borrow.
    DirectOrBorrow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Absolute normalized coordinates `[0.0, 1.0]` inside the streamed virtual display.
    PointerMove { x_norm: f32, y_norm: f32 },
    /// Relative trackpad delta in logical points (for silky trackpad mode).
    PointerDelta { dx: f32, dy: f32 },
    PointerButton {
        x_norm: f32,
        y_norm: f32,
        button: MouseButton,
        down: bool,
        use_current_pos: bool,
    },
    Scroll {
        x_norm: f32,
        y_norm: f32,
        dx: f32,
        dy: f32,
        phase: ScrollPhase,
    },
    Key {
        mac_keycode: u16,
        modifiers: u32,
        down: bool,
    },
    /// UTF-8 committed text from Android sentinel IME bridge or Voice preview capsule.
    /// Delivered on Mac via 3-tier Unicode pipeline (AX -> CGEventUnicode -> TransientClipboard).
    TextCommit {
        text: String,
        /// When true, Mac Host never synthesizes Enter/CR unless user explicitly sends a Key event.
        bracketed_paste_if_multiline: bool,
    },
    /// On-demand Mode A semantic tap at normalized coordinate (80ms timeout AX hit-test).
    SemanticTap { x_norm: f32, y_norm: f32 },
    /// Explicit user confirmation to borrow focus while Mac HID is active.
    ConfirmFocusBorrow {
        x_norm: f32,
        y_norm: f32,
        button: MouseButton,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub window_id: u32,
    pub pid: i32,
    pub app_name: String,
    pub bundle_id: String,
    pub title: String,
    pub display_index: u8,
    pub is_on_virtual_display: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppIconEntry {
    pub bundle_id: String,
    pub png_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowThumbnailEntry {
    pub window_id: u32,
    pub width: u16,
    pub height: u16,
    pub jpeg_base64: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    Hello {
        protocol_version: u16,
        client_name: String,
        /// Phone safe-area physical pixel dimensions in current orientation.
        width: u16,
        height: u16,
        /// Requested HiDPI scale factor (1 or 2).
        scale: u8,
        orientation: Orientation,
        prefer_codec: VideoCodec,
    },
    HelloAck {
        protocol_version: u16,
        host_name: String,
        display_width: u16,
        display_height: u16,
        scale: u8,
        orientation: Orientation,
        active_codec: VideoCodec,
    },
    SetOrientation {
        orientation: Orientation,
        width: u16,
        height: u16,
        scale: u8,
    },
    DisplayChanged {
        width: u16,
        height: u16,
        scale: u8,
        orientation: Orientation,
    },
    Input(InputEvent),
    /// Host notifies Android when Mac physical HID is active (<1.5s) and an action needs focus.
    FocusRequiredNotice {
        reason: String,
        x_norm: f32,
        y_norm: f32,
    },
    /// Host pushes active app bundle_id on virtual display for Android App-Aware Dock.
    ActiveAppChanged {
        bundle_id: String,
        app_name: String,
        is_terminal: bool,
    },
    RequestKeyframe,
    WindowListRequest,
    WindowListResponse {
        windows: Vec<WindowInfo>,
    },
    PullWindow {
        window_id: u32,
    },
    ReturnWindow {
        window_id: u32,
    },
    AxInspectRequest {
        x_norm: f32,
        y_norm: f32,
    },
    AxInspectResponse {
        role: String,
        title: String,
        text: String,
        actions: Vec<String>,
    },
    ClipboardPush {
        text: String,
    },
    Ping {
        ts_us: u64,
    },
    Pong {
        ts_us: u64,
        rtt_us: u32,
        fps: u8,
        bitrate_kbps: u32,
    },
    Disconnect,
    /// Return all windows previously pulled onto the virtual display back to their physical displays.
    ReturnAllWindows,
    /// Raise and activate an already-pulled window on the virtual display.
    FocusWindow {
        window_id: u32,
    },
    /// Cached macOS app icons (48x48 PNG base64) keyed by bundle_id, pushed lazily once per app.
    AppIconsResponse {
        icons: Vec<AppIconEntry>,
    },
    /// Host informs Android after a click when an editable text input or terminal gains focus,
    /// along with its normalized Y position [0, 1] inside the virtual display for auto-IME & panning.
    TextInputFocus {
        active: bool,
        y_norm: f32,
    },
    /// Android -> Mac: on-demand request for compressed JPEG visual previews of active Mac windows.
    WindowThumbnailsRequest {
        max_width: u16,
        max_height: u16,
    },
    /// Mac -> Android: batch of compressed JPEG visual previews keyed by window_id.
    WindowThumbnailsResponse {
        thumbnails: Vec<WindowThumbnailEntry>,
    },
    /// Host -> Android: event-driven macOS lock-screen state (triggers RFB remote unlock & seamless resume).
    ScreenLockState {
        locked: bool,
        screen_sharing_available: bool,
        suggested_username: String,
    },
    // --- v0.2 trailing variants (MUST stay appended at tail for v0.1 postcard wire compatibility) ---
    /// Host -> Client: advertised OS and v0.2 capability flags.
    HostCapabilities {
        host_os: String,
        audio_supported: bool,
        p2p_endpoint_id: String,
        file_transfer_supported: bool,
    },
    /// Client -> Host: switch macOS Space / virtual desktop (`-1` left/prev, `+1` right/next).
    SwitchSpace {
        direction: i8,
    },
    /// Client -> Host: quantized pinch-to-zoom delta anchored at normalized display coordinates.
    PinchZoom {
        scale_delta: f32,
        x_norm: f32,
        y_norm: f32,
    },
    /// Client -> Host: toggle live remote audio streaming.
    AudioControl {
        enabled: bool,
    },
    /// Bidirectional: clipboard image transfer (base64 payload + content hash for dedup).
    ClipboardImage {
        mime: String,
        data_base64: String,
        content_hash: String,
    },
    /// Peer -> Peer: offer to stream a file over a secondary bidi QUIC stream (`0x04`).
    FileOffer {
        transfer_id: u64,
        filename: String,
        size_bytes: u64,
        sha256_hex: String,
    },
    /// Peer -> Peer: accept or reject an offered file transfer.
    FileResponse {
        transfer_id: u64,
        accepted: bool,
        reason: String,
    },
    /// Peer -> Peer: incremental progress / completion status for an active file transfer.
    FileProgress {
        transfer_id: u64,
        bytes_done: u64,
        total_bytes: u64,
        done: bool,
        error: String,
    },
}

pub const MAX_CONTROL_MSG_BYTES: usize = 2 * 1024 * 1024;

pub fn encode_control(msg: &ControlMessage) -> Result<Bytes, ProtocolError> {
    let payload = postcard::to_allocvec(msg)?;
    if payload.len() > MAX_CONTROL_MSG_BYTES {
        return Err(ProtocolError::MessageTooLarge(payload.len()));
    }
    let mut buf = BytesMut::with_capacity(4 + payload.len());
    buf.put_u32(payload.len() as u32);
    buf.extend_from_slice(&payload);
    Ok(buf.freeze())
}

pub fn decode_control(payload: &[u8]) -> Result<ControlMessage, ProtocolError> {
    if payload.len() > MAX_CONTROL_MSG_BYTES {
        return Err(ProtocolError::MessageTooLarge(payload.len()));
    }
    Ok(postcard::from_bytes(payload)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_header_roundtrip() {
        let hdr = VideoFrameHeader {
            gop_id: 7,
            frame_id: 42,
            pts_us: 1_234_567_890,
            width: 1260,
            height: 2800,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME,
        };
        let mut buf = BytesMut::new();
        hdr.encode(&mut buf);
        assert_eq!(buf.len(), 1 + VideoFrameHeader::WIRE_LEN);
        assert_eq!(
            UniStreamKind::try_from(buf[0]).unwrap(),
            UniStreamKind::VideoFrame
        );
        let decoded = VideoFrameHeader::decode_body(&buf[1..]).unwrap();
        assert_eq!(decoded, hdr);
        assert!(decoded.is_keyframe());
        assert!(!decoded.is_disposable());
    }

    #[test]
    fn still_header_roundtrip() {
        let hdr = StillFrameHeader {
            gop_id: 3,
            frame_id: 99,
            width: 2800,
            height: 1260,
            format: StillFormat::WebP,
        };
        let mut buf = BytesMut::new();
        hdr.encode(&mut buf);
        assert_eq!(buf.len(), 1 + StillFrameHeader::WIRE_LEN);
        assert_eq!(
            UniStreamKind::try_from(buf[0]).unwrap(),
            UniStreamKind::StillFrame
        );
        let decoded = StillFrameHeader::decode_body(&buf[1..]).unwrap();
        assert_eq!(decoded, hdr);
    }

    #[test]
    fn control_message_roundtrip_unicode_and_orientation() {
        let msgs = vec![
            ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Android Test Device".into(),
                width: 1260,
                height: 2800,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
            },
            ControlMessage::SetOrientation {
                orientation: Orientation::Landscape,
                width: 2800,
                height: 1260,
                scale: 2,
            },
            ControlMessage::Input(InputEvent::TextCommit {
                text: "你好 Vela 🚀 git status".into(),
                bracketed_paste_if_multiline: true,
            }),
            ControlMessage::ReturnAllWindows,
            ControlMessage::FocusWindow { window_id: 74978 },
            ControlMessage::AppIconsResponse {
                icons: vec![AppIconEntry {
                    bundle_id: "com.apple.Terminal".into(),
                    png_base64: "iVBORw0KGgo=".into(),
                }],
            },
            ControlMessage::TextInputFocus {
                active: true,
                y_norm: 0.88,
            },
            ControlMessage::WindowThumbnailsRequest {
                max_width: 360,
                max_height: 260,
            },
            ControlMessage::WindowThumbnailsResponse {
                thumbnails: vec![WindowThumbnailEntry {
                    window_id: 74978,
                    width: 360,
                    height: 225,
                    jpeg_base64: "/9j/4AAQ".into(),
                }],
            },
            ControlMessage::ScreenLockState {
                locked: true,
                screen_sharing_available: true,
                suggested_username: "demo".into(),
            },
        ];
        for m in msgs {
            let wire = encode_control(&m).unwrap();
            let len = u32::from_be_bytes(wire[0..4].try_into().unwrap()) as usize;
            assert_eq!(len, wire.len() - 4);
            let parsed = decode_control(&wire[4..]).unwrap();
            assert_eq!(parsed, m);
        }
    }

    #[test]
    fn audio_header_roundtrip_and_errors() {
        for codec in [AudioCodec::Opus, AudioCodec::Pcm16] {
            let hdr = AudioFrameHeader {
                seq: 1024,
                pts_us: 98_765_432_100,
                sample_rate: 48_000,
                channels: 2,
                codec,
            };
            let mut buf = BytesMut::new();
            hdr.encode(&mut buf);
            assert_eq!(buf.len(), 1 + AudioFrameHeader::WIRE_LEN);
            assert_eq!(
                UniStreamKind::try_from(buf[0]).unwrap(),
                UniStreamKind::AudioFrame
            );
            let decoded = AudioFrameHeader::decode_body(&buf[1..]).unwrap();
            assert_eq!(decoded, hdr);
        }

        // Truncated header must fail
        assert!(matches!(
            AudioFrameHeader::decode_body(&[0u8; 17]),
            Err(ProtocolError::TruncatedHeader {
                expected: 18,
                actual: 17
            })
        ));

        // Unknown codec id must fail
        let mut bad = [0u8; AudioFrameHeader::WIRE_LEN];
        bad[17] = 99;
        assert!(matches!(
            AudioFrameHeader::decode_body(&bad),
            Err(ProtocolError::UnknownCodec(99))
        ));
    }

    #[test]
    fn file_stream_header_roundtrip_and_errors() {
        let hdr = FileStreamHeader {
            transfer_id: 0x0102_0304_0506_0708,
            size_bytes: 512 * 1024 * 1024,
        };
        let mut buf = BytesMut::new();
        hdr.encode(&mut buf);
        assert_eq!(buf.len(), 1 + FileStreamHeader::WIRE_LEN);
        assert_eq!(buf[0], BIDI_STREAM_FILE_TRANSFER);
        let decoded = FileStreamHeader::decode_body(&buf[1..]).unwrap();
        assert_eq!(decoded, hdr);

        assert!(matches!(
            FileStreamHeader::decode_body(&[0u8; 15]),
            Err(ProtocolError::TruncatedHeader {
                expected: 16,
                actual: 15
            })
        ));
    }

    #[test]
    fn v02_trailing_control_variants_roundtrip() {
        let msgs = vec![
            ControlMessage::HostCapabilities {
                host_os: "macos".into(),
                audio_supported: true,
                p2p_endpoint_id: "node-abc123".into(),
                file_transfer_supported: true,
            },
            ControlMessage::SwitchSpace { direction: -1 },
            ControlMessage::SwitchSpace { direction: 1 },
            ControlMessage::PinchZoom {
                scale_delta: 0.15,
                x_norm: 0.5,
                y_norm: 0.4,
            },
            ControlMessage::AudioControl { enabled: true },
            ControlMessage::ClipboardImage {
                mime: "image/png".into(),
                data_base64: "iVBORw0KGgo=".into(),
                content_hash: "a".repeat(64),
            },
            ControlMessage::FileOffer {
                transfer_id: 42,
                filename: "report.pdf".into(),
                size_bytes: 1_048_576,
                sha256_hex: "b".repeat(64),
            },
            ControlMessage::FileResponse {
                transfer_id: 42,
                accepted: true,
                reason: String::new(),
            },
            ControlMessage::FileProgress {
                transfer_id: 42,
                bytes_done: 524_288,
                total_bytes: 1_048_576,
                done: false,
                error: String::new(),
            },
        ];
        for m in msgs {
            let wire = encode_control(&m).unwrap();
            let len = u32::from_be_bytes(wire[0..4].try_into().unwrap()) as usize;
            assert_eq!(len, wire.len() - 4);
            let parsed = decode_control(&wire[4..]).unwrap();
            assert_eq!(parsed, m);
        }
    }

    #[test]
    fn v01_postcard_wire_backward_compatibility() {
        // Postcard encodes enum discriminants as varint indices starting from 0.
        // Verify frozen v0.1 variant indices remain byte-for-byte identical.
        assert_eq!(
            decode_control(&[7]).unwrap(),
            ControlMessage::RequestKeyframe
        );
        assert_eq!(
            decode_control(&[8]).unwrap(),
            ControlMessage::WindowListRequest
        );
        assert_eq!(decode_control(&[17]).unwrap(), ControlMessage::Disconnect);
        assert_eq!(
            decode_control(&[18]).unwrap(),
            ControlMessage::ReturnAllWindows
        );

        // v0.1 ScreenLockState is discriminant 24: [24, locked=1, screen_sharing=1, len=4, "demo"]
        let v01_screen_lock: &[u8] = &[24, 1, 1, 4, b'd', b'e', b'm', b'o'];
        assert_eq!(
            decode_control(v01_screen_lock).unwrap(),
            ControlMessage::ScreenLockState {
                locked: true,
                screen_sharing_available: true,
                suggested_username: "demo".into(),
            }
        );

        // New v0.2 variants start strictly after v0.1's last variant (24 -> 25..=32)
        let cap_wire = encode_control(&ControlMessage::HostCapabilities {
            host_os: "macos".into(),
            audio_supported: false,
            p2p_endpoint_id: String::new(),
            file_transfer_supported: false,
        })
        .unwrap();
        assert_eq!(cap_wire[4], 25);

        let prog_wire = encode_control(&ControlMessage::FileProgress {
            transfer_id: 1,
            bytes_done: 1,
            total_bytes: 1,
            done: true,
            error: String::new(),
        })
        .unwrap();
        assert_eq!(prog_wire[4], 32);
    }
}
