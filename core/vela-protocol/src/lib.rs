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
}
