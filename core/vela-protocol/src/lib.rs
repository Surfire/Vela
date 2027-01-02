//! Vela wire protocol: zero-copy framing for QUIC Stream-per-Frame video/still media
//! and compact postcard-encoded control, IME, AX, and window management messages.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u16 = 1;
/// Minimum `ProtocolExtensionCapabilities.version` gating Phase 0/1/2 v3 wire extensions
/// (`ControlMessage::ClientMediaTelemetry` discriminant `66`, `DatagramKind::AudioFrame = 0x19`,
/// `FastInputOp::PointerButton = 6`, `FastInputOp::Key = 7`).
///
/// `v0.8.6` peers already advertise `ProtocolExtensionCapabilities.version = 2`, so every v3
/// extension MUST gate strictly on `peer_ext_version >= PROTOCOL_EXTENSION_VERSION_V3` (`>= 3`),
/// NEVER `>= 2`.
pub const PROTOCOL_EXTENSION_VERSION_V3: u16 = 3;
/// Minimum `ProtocolExtensionCapabilities.version` gating v4 dual-path speculative `0x15` +
/// reliable `0x05` gamepad edge delivery with unwrapped generation deduplication on the receiver.
pub const PROTOCOL_EXTENSION_VERSION_V4: u16 = 4;
/// Minimum `ProtocolExtensionCapabilities.version` gating v5 trailing
/// `ControlMessage::MediaCapabilitiesV2` (discriminant `67`) and its negotiated Wave 1A/1B
/// capabilities (`0x19`/`0x1A` adaptive RED `AudioDatagram`, `0x1B`/`0x1C` `InputBundle`/`InputAck`,
/// `0x07` `BinaryAsset` offload, and explicit YCbCr `color_range`).
///
/// v0.8.0–v0.8.7 GA peers advertise `version <= 4` and MUST NEVER receive discriminant `67`.
pub const PROTOCOL_EXTENSION_VERSION_V5: u16 = 5;
pub const DEFAULT_PORT: u16 = 47890;

/// Legacy v0.8.6 extension version constant (`2`). Do NOT gate `MediaCapabilitiesV2` (discriminant `67`)
/// on `V2`; gate strictly on [`PROTOCOL_EXTENSION_VERSION_V5`] (`>= 5`).
pub const PROTOCOL_EXTENSION_VERSION_V2: u16 = 2;

/// `ControlMessage::MediaCapabilitiesV2.media_flags` bit 0: enables `0x19` (`AudioFrame`)
/// and `0x1A` (`ClientAudioFrame`) QUIC audio datagrams with adaptive 0..=2-frame RED.
pub const MEDIA_CAP_AUDIO_DATAGRAM_V1: u32 = 1 << 0;
/// `ControlMessage::MediaCapabilitiesV2.media_flags` bit 1: enables `0x1B` (`InputBundle`)
/// redundant state + discrete edge-ring datagrams and `0x1C` (`InputAck`) edge ack + rumble datagrams.
pub const MEDIA_CAP_INPUT_BUNDLE_V1: u32 = 1 << 1;
/// `ControlMessage::MediaCapabilitiesV2.media_flags` bit 2: enables offloading thumbnails,
/// app icons, and clipboard images off Stream 0 onto low-priority `UniStreamKind::BinaryAsset (0x07)`.
pub const MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1: u32 = 1 << 2;

/// Normalizes an optional wire `color_range` string into canonical `"full"` or `"limited"`.
pub fn normalize_color_range(raw: Option<&str>) -> Option<&'static str> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "full" | "pc" | "jpeg" => Some("full"),
        "limited" | "studio" | "tv" | "mpeg" => Some("limited"),
        _ => None,
    }
}

/// RFC 9000 §14 minimum QUIC UDP payload floor (1200 B).
///
/// Both `quinn-proto` and `noq-proto` clamp `initial_mtu` and `min_mtu` up to `1200`.
/// Vela disables PMTUD (`mtu_discovery_config(None)`) so QUIC stays pinned at this 1200 B floor
/// without probing larger datagrams that blackhole on 1280 B IPv6/VPN tunnels. Double-encapsulated
/// paths whose inner UDP budget drops below 1200 B cannot carry standard QUIC directly.
pub const QUIC_RFC9000_MIN_UDP_PAYLOAD: u16 = 1200;

/// Backward-compatible alias for [`QUIC_RFC9000_MIN_UDP_PAYLOAD`] (`1200` B).
pub const SAFE_QUIC_MAX_UDP_PAYLOAD: u16 = QUIC_RFC9000_MIN_UDP_PAYLOAD;

/// First byte on unidirectional QUIC streams.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniStreamKind {
    VideoFrame = 0x01,
    StillFrame = 0x02,
    AudioFrame = 0x03,
    FastInput = 0x05,
    CursorUpdate = 0x06,
    BinaryAsset = 0x07,
    ClientAudioFrame = 0x08,
    RtcCapabilities = 0x09,
}

impl TryFrom<u8> for UniStreamKind {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x01 => Ok(Self::VideoFrame),
            0x02 => Ok(Self::StillFrame),
            0x03 => Ok(Self::AudioFrame),
            0x05 => Ok(Self::FastInput),
            0x06 => Ok(Self::CursorUpdate),
            0x07 => Ok(Self::BinaryAsset),
            0x08 => Ok(Self::ClientAudioFrame),
            0x09 => Ok(Self::RtcCapabilities),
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
    #[error("unknown asset kind: {0}")]
    UnknownAssetKind(u8),
    #[error("unknown fast input op: {0}")]
    UnknownFastInputOp(u8),
    #[error("unknown datagram kind: 0x{0:02x}")]
    UnknownDatagramKind(u8),
    #[error("invalid datagram payload: {0}")]
    InvalidDatagram(&'static str),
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
pub const VIDEO_FLAG_TEN_BIT: u8 = 0x04;
pub const VIDEO_FLAG_CHROMA_444: u8 = 0x08;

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

    pub fn is_ten_bit(&self) -> bool {
        (self.flags & VIDEO_FLAG_TEN_BIT) != 0
    }

    pub fn is_chroma_444(&self) -> bool {
        (self.flags & VIDEO_FLAG_CHROMA_444) != 0
    }

    /// Encodes the 22-byte header body WITHOUT the leading `UniStreamKind::VideoFrame` byte.
    pub fn encode_body(&self, dst: &mut BytesMut) {
        dst.reserve(Self::WIRE_LEN);
        dst.put_u32(self.gop_id);
        dst.put_u32(self.frame_id);
        dst.put_u64(self.pts_us);
        dst.put_u16(self.width);
        dst.put_u16(self.height);
        dst.put_u8(self.codec as u8);
        dst.put_u8(self.flags);
    }

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::VideoFrame as u8);
        self.encode_body(dst);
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

/// Reserved `StillFrameHeader.gop_id` sentinel marking an on-demand `SnapshotRequest`
/// response on `UniStreamKind::StillFrame (0x02)` (correlated by `frame_id = request_id`).
/// Live 250ms idle sharpness frames always use ordinary GOP epochs (`< u32::MAX`).
pub const SNAPSHOT_GOP_ID: u32 = u32::MAX;

/// Hard upper bounds enforced on host-side sparse AX/UIA tree capture and snapshots.
pub const AX_TREE_MAX_DEPTH: u8 = 6;
pub const AX_TREE_MAX_NODES: u16 = 150;
pub const SNAPSHOT_MAX_WIDTH: u16 = 3840;

/// Fixed 13-byte header (after 1-byte UniStreamKind) for Hybrid Still-Sharpness frames
/// and on-demand `SnapshotRequest` frames (`gop_id == SNAPSHOT_GOP_ID`).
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

    /// Encodes the 13-byte header body WITHOUT the leading `UniStreamKind::StillFrame` byte.
    pub fn encode_body(&self, dst: &mut BytesMut) {
        dst.reserve(Self::WIRE_LEN);
        dst.put_u32(self.gop_id);
        dst.put_u32(self.frame_id);
        dst.put_u16(self.width);
        dst.put_u16(self.height);
        dst.put_u8(self.format as u8);
    }

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::StillFrame as u8);
        self.encode_body(dst);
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

/// Fixed 18-byte header (after 1-byte `UniStreamKind::AudioFrame = 0x03` or
/// `UniStreamKind::ClientAudioFrame = 0x08`) for bidirectional live audio packets.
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

    /// Encodes the 18-byte header body WITHOUT the leading `UniStreamKind` discriminator byte.
    pub fn encode_body(&self, dst: &mut BytesMut) {
        dst.reserve(Self::WIRE_LEN);
        dst.put_u32(self.seq);
        dst.put_u64(self.pts_us);
        dst.put_u32(self.sample_rate);
        dst.put_u8(self.channels);
        dst.put_u8(self.codec as u8);
    }

    /// Encodes Host -> Client live audio (`UniStreamKind::AudioFrame = 0x03` + 18-byte body).
    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::AudioFrame as u8);
        self.encode_body(dst);
    }

    /// Encodes Client -> Host virtual-microphone audio (`UniStreamKind::ClientAudioFrame = 0x08` + 18-byte body).
    pub fn encode_client_audio(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::ClientAudioFrame as u8);
        self.encode_body(dst);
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

/// Binary asset kind carried on low-priority `UniStreamKind::BinaryAsset = 0x07` uni-streams.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssetKind {
    AppIcon = 1,
    WindowThumbnail = 2,
    ClipboardImage = 3,
}

impl TryFrom<u8> for AssetKind {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::AppIcon),
            2 => Ok(Self::WindowThumbnail),
            3 => Ok(Self::ClipboardImage),
            _ => Err(ProtocolError::UnknownAssetKind(v)),
        }
    }
}

/// Fixed 15-byte big-endian header (after 1-byte `UniStreamKind::BinaryAsset = 0x07`) for
/// offloaded binary payloads (app icons, window thumbnails, clipboard images).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetFrameHeader {
    pub asset_kind: AssetKind,
    pub asset_id: u64,
    pub flags: u16,
    pub payload_len: u32,
}

impl AssetFrameHeader {
    pub const WIRE_LEN: usize = 15;

    /// Encodes the 15-byte header body WITHOUT the leading `UniStreamKind::BinaryAsset` byte.
    pub fn encode_body(&self, dst: &mut BytesMut) {
        dst.reserve(Self::WIRE_LEN);
        dst.put_u8(self.asset_kind as u8);
        dst.put_u64(self.asset_id);
        dst.put_u16(self.flags);
        dst.put_u32(self.payload_len);
    }

    /// Encodes `UniStreamKind::BinaryAsset = 0x07` + 15-byte body.
    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::BinaryAsset as u8);
        self.encode_body(dst);
    }

    /// Decodes from a buffer positioned immediately AFTER the 1-byte `UniStreamKind::BinaryAsset`.
    pub fn decode_body(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let asset_kind = AssetKind::try_from(src.get_u8())?;
        let asset_id = src.get_u64();
        let flags = src.get_u16();
        let payload_len = src.get_u32();
        Ok(Self {
            asset_kind,
            asset_id,
            flags,
            payload_len,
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

/// Operation discriminator for zero-JSON binary `FastInputPacket` (`UniStreamKind::FastInput = 0x05`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastInputOp {
    PointerMove = 1,
    PointerDelta = 2,
    Scroll = 3,
    Stylus = 4,
    GamepadState = 5,
    /// Reliable binary mouse button edge over persistent `0x05` stream (gated on `ext_version >= 3`).
    PointerButton = 6,
    /// Reliable binary keyboard key edge over persistent `0x05` stream (gated on `ext_version >= 3`).
    Key = 7,
}

impl TryFrom<u8> for FastInputOp {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::PointerMove),
            2 => Ok(Self::PointerDelta),
            3 => Ok(Self::Scroll),
            4 => Ok(Self::Stylus),
            5 => Ok(Self::GamepadState),
            6 => Ok(Self::PointerButton),
            7 => Ok(Self::Key),
            _ => Err(ProtocolError::UnknownFastInputOp(v)),
        }
    }
}

/// Flag bit in `FastInputPacket::flags` for `FastInputOp::PointerButton` and `FastInputOp::Key`
/// indicating key/button press (`1`) vs release (`0`).
pub const FAST_INPUT_FLAG_DOWN: u8 = 0x01;
/// Flag bit in `FastInputPacket::flags` for `FastInputOp::PointerButton` indicating that the host
/// should click at its current virtual cursor position rather than warping to `(f0, f1)`.
pub const FAST_INPUT_FLAG_USE_CURRENT_POS: u8 = 0x02;

/// Flag bit in `FastInputPacket::flags` (when `op == FastInputOp::PointerDelta`) indicating
/// explicit raw relative mouse motion (e.g. 3D game camera / Pointer Capture) that bypasses
/// desktop virtual cursor clamping.
pub const POINTER_DELTA_FLAG_RAW_RELATIVE: u8 = 0x01;
/// Flag bit in `FastInputPacket::flags` (when `op == FastInputOp::PointerDelta`) indicating
/// `aux` carries a wrapping non-zero `u16` sequence number (`1..=65535`) and `(f2, f3)` carry
/// monotonic cumulative `(cum_dx, cum_dy)` totals for lossless QUIC datagram gap recovery
/// (`delta = pkt.cum - last_cum`).
pub const POINTER_DELTA_FLAG_CUMULATIVE: u8 = 0x02;

/// Wrap-safe sequence filter and lossless cumulative delta tracker for `FastInputOp::PointerDelta`
/// packets carried over zero-HOL QUIC unreliable datagrams (`0x15`).
///
/// - When `POINTER_DELTA_FLAG_CUMULATIVE` is set with a non-zero wrapping `u16` sequence in `aux`
///   and finite cumulative totals in `(f2, f3)`:
///   - Drops stale or duplicate out-of-order packets (`(seq.wrapping_sub(last) as i16) <= 0`).
///   - On the first packet (or right after [`Self::reset`]), records `(seq, f2, f3)` as the
///     baseline and returns incremental `(f0, f1)` (preventing jumps on mid-session reset).
///   - On every strictly newer packet, computes exact gap-recovered `(f2 - last_cum_x, f3 - last_cum_y)`
///     so any dropped intermediate datagrams are 100% recovered on the very next arrival.
/// - When `POINTER_DELTA_FLAG_CUMULATIVE` is unset (legacy peers) or `aux == 0` / non-finite `f2, f3`,
///   falls back cleanly to incremental `(f0, f1)`.
#[derive(Debug, Clone, Default)]
pub struct PointerDeltaCumTracker {
    last_seq: Option<u16>,
    last_cum_x: f64,
    last_cum_y: f64,
}

impl PointerDeltaCumTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears tracked sequence and cumulative baselines (call on reconnect or session reset).
    pub fn reset(&mut self) {
        self.last_seq = None;
        self.last_cum_x = 0.0;
        self.last_cum_y = 0.0;
    }

    pub fn last_seq(&self) -> Option<u16> {
        self.last_seq
    }

    /// Resolves effective `(dx, dy)` for a `FastInputOp::PointerDelta` packet.
    ///
    /// Returns `None` if `pkt` is not `FastInputOp::PointerDelta` or is a stale/duplicate
    /// out-of-order cumulative datagram.
    pub fn resolve(&mut self, pkt: &FastInputPacket) -> Option<(f32, f32)> {
        if pkt.op != FastInputOp::PointerDelta as u8 {
            return None;
        }
        let inc_dx = if pkt.f0.is_finite() { pkt.f0 } else { 0.0 };
        let inc_dy = if pkt.f1.is_finite() { pkt.f1 } else { 0.0 };

        if (pkt.flags & POINTER_DELTA_FLAG_CUMULATIVE) == 0 {
            self.reset();
            return Some((inc_dx, inc_dy));
        }

        if pkt.aux == 0 || !pkt.f2.is_finite() || !pkt.f3.is_finite() {
            return Some((inc_dx, inc_dy));
        }

        let cum_x = f64::from(pkt.f2);
        let cum_y = f64::from(pkt.f3);

        match self.last_seq {
            None => {
                self.last_seq = Some(pkt.aux);
                self.last_cum_x = cum_x;
                self.last_cum_y = cum_y;
                Some((inc_dx, inc_dy))
            }
            Some(prev_seq) => {
                let diff = pkt.aux.wrapping_sub(prev_seq) as i16;
                if diff <= 0 {
                    return None;
                }
                // Sequence numbers skip 0 (`1..=65535`), so zero-loss consecutive arrival is
                // `diff == 1` OR `65535 -> 1`. Returning exact `(inc_dx, inc_dy)` directly when no
                // packet was lost eliminates long-session `f32` cumulative precision drift while
                // keeping lossless cumulative hole-filling for `diff > 1`.
                let is_consecutive = diff == 1 || (prev_seq == u16::MAX && pkt.aux == 1);
                let (dx, dy) = if is_consecutive {
                    (inc_dx, inc_dy)
                } else {
                    (
                        (cum_x - self.last_cum_x) as f32,
                        (cum_y - self.last_cum_y) as f32,
                    )
                };
                self.last_seq = Some(pkt.aux);
                self.last_cum_x = cum_x;
                self.last_cum_y = cum_y;
                Some((dx, dy))
            }
        }
    }
}

/// Maximum number of concurrent virtual gamepad slots (`0..4`).
pub const GAMEPAD_MAX_SLOTS: u8 = 4;
/// Mask extracting the 2-bit gamepad slot (`0..=3`) from `FastInputPacket::flags`.
pub const GAMEPAD_FLAG_SLOT_MASK: u8 = 0x03;
/// Flag bit in `FastInputPacket::flags` indicating the packet carries a 4-bit transport
/// reliable-edge generation (`bits 2` + `bits 5..=7`) for cross-channel (`0x05` vs `0x15`)
/// stale-datagram fencing. Backward compatible with legacy peers that only read `0x03 | 0x10`.
pub const GAMEPAD_FLAG_HAS_GEN: u8 = 0x08;
/// Mask covering all transport generation header bits (`GAMEPAD_FLAG_HAS_GEN` + 4-bit gen).
pub const GAMEPAD_FLAG_GEN_MASK: u8 = 0xEC;
/// Flag bit in `FastInputPacket::flags` forcing reliable `0x05` uni-stream delivery
/// (used for button state edges, neutral stick/trigger resets, and disconnect zeroing).
pub const GAMEPAD_FLAG_RELIABLE_EDGE: u8 = 0x10;

/// Encodes a 4-bit wrapping gamepad reliable-edge generation (`0..=15`) into the unused
/// transport-fencing bits of `FastInputPacket::flags` (`0xEC`), leaving `GAMEPAD_FLAG_SLOT_MASK`
/// (`0x03`) and `GAMEPAD_FLAG_RELIABLE_EDGE` (`0x10`) untouched.
#[inline]
pub fn encode_gamepad_gen(gen_val: u8) -> u8 {
    let g = gen_val & 0x0F;
    GAMEPAD_FLAG_HAS_GEN | ((g & 0x01) << 2) | ((g & 0x0E) << 4)
}

/// Decodes the 4-bit wrapping gamepad reliable-edge generation (`0..=15`) from
/// `FastInputPacket::flags`, returning `None` for legacy peers without `GAMEPAD_FLAG_HAS_GEN`.
#[inline]
pub fn decode_gamepad_gen(flags: u8) -> Option<u8> {
    if (flags & GAMEPAD_FLAG_HAS_GEN) == 0 {
        return None;
    }
    Some(((flags >> 2) & 0x01) | ((flags >> 4) & 0x0E))
}

/// Returns `true` iff `pkt_gen` is strictly older than `latest_reliable_gen` in 4-bit modular
/// arithmetic (`1..=7` steps behind), meaning an unreliable `0x15` datagram predated a newer
/// reliable `0x05` edge (such as a stick release-to-zero) and must be dropped.
#[inline]
pub fn is_gamepad_gen_stale(pkt_gen: u8, latest_reliable_gen: u8) -> bool {
    let behind = latest_reliable_gen.wrapping_sub(pkt_gen) & 0x0F;
    (1..=7).contains(&behind)
}

/// Canonical 16-bit gamepad button bitmask carried in `FastInputPacket::aux`.
pub const GAMEPAD_BTN_DPAD_UP: u16 = 0x0001;
pub const GAMEPAD_BTN_DPAD_DOWN: u16 = 0x0002;
pub const GAMEPAD_BTN_DPAD_LEFT: u16 = 0x0004;
pub const GAMEPAD_BTN_DPAD_RIGHT: u16 = 0x0008;
pub const GAMEPAD_BTN_START: u16 = 0x0010;
pub const GAMEPAD_BTN_BACK: u16 = 0x0020;
pub const GAMEPAD_BTN_LEFT_THUMB: u16 = 0x0040;
pub const GAMEPAD_BTN_RIGHT_THUMB: u16 = 0x0080;
pub const GAMEPAD_BTN_LEFT_SHOULDER: u16 = 0x0100;
pub const GAMEPAD_BTN_RIGHT_SHOULDER: u16 = 0x0200;
pub const GAMEPAD_BTN_GUIDE: u16 = 0x0400;
pub const GAMEPAD_BTN_TOUCHPAD: u16 = 0x0800;
/// Bottom face button (Xbox A / PlayStation Cross).
pub const GAMEPAD_BTN_SOUTH: u16 = 0x1000;
/// Right face button (Xbox B / PlayStation Circle).
pub const GAMEPAD_BTN_EAST: u16 = 0x2000;
/// Left face button (Xbox X / PlayStation Square).
pub const GAMEPAD_BTN_WEST: u16 = 0x4000;
/// Top face button (Xbox Y / PlayStation Triangle).
pub const GAMEPAD_BTN_NORTH: u16 = 0x8000;

/// Losslessly packs dual 8-bit analog triggers (`lt`, `rt` in `0..=255`) into an IEEE-754 `f32`
/// (`0.0..=65535.0`, exact integer precision in 24-bit `f32` significand) for `FastInputPacket::f4`.
#[inline]
pub fn pack_gamepad_triggers(lt: u8, rt: u8) -> f32 {
    (((lt as u16) << 8) | (rt as u16)) as f32
}

/// Unpacks dual 8-bit analog triggers `(lt, rt)` from `FastInputPacket::f4`.
/// Non-finite or negative values sanitize cleanly to `(0, 0)`, and out-of-range values clamp to
/// `65535.0` before rounding.
#[inline]
pub fn unpack_gamepad_triggers(packed: f32) -> (u8, u8) {
    if !packed.is_finite() || packed <= 0.0 {
        return (0, 0);
    }
    let v = packed.clamp(0.0, 65535.0).round() as u16;
    ((v >> 8) as u8, (v & 0xFF) as u8)
}

#[inline]
fn sanitize_gamepad_axis(v: f32) -> f32 {
    if v.is_finite() {
        let clamped = v.clamp(-1.0, 1.0);
        if clamped == 0.0 { 0.0 } else { clamped }
    } else {
        0.0
    }
}

/// Fixed 24-byte big-endian binary packet streamed over a persistent `UniStreamKind::FastInput`
/// (`0x05`) uni-stream (or `FastInputDatagram` `0x15`) for ultra-low-latency high-rate pointer,
/// trackpad, scroll, stylus, and gamepad input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FastInputPacket {
    pub op: u8,
    pub flags: u8,
    pub aux: u16,
    pub f0: f32,
    pub f1: f32,
    pub f2: f32,
    pub f3: f32,
    pub f4: f32,
}

impl FastInputPacket {
    pub const WIRE_LEN: usize = 24;

    pub fn op_kind(&self) -> Result<FastInputOp, ProtocolError> {
        FastInputOp::try_from(self.op)
    }

    pub fn encode(&self, dst: &mut [u8; Self::WIRE_LEN]) {
        dst[0] = self.op;
        dst[1] = self.flags;
        dst[2..4].copy_from_slice(&self.aux.to_be_bytes());
        dst[4..8].copy_from_slice(&self.f0.to_be_bytes());
        dst[8..12].copy_from_slice(&self.f1.to_be_bytes());
        dst[12..16].copy_from_slice(&self.f2.to_be_bytes());
        dst[16..20].copy_from_slice(&self.f3.to_be_bytes());
        dst[20..24].copy_from_slice(&self.f4.to_be_bytes());
    }

    pub fn decode(src: &[u8; Self::WIRE_LEN]) -> Result<Self, ProtocolError> {
        let op = src[0];
        let _ = FastInputOp::try_from(op)?;
        Ok(Self {
            op,
            flags: src[1],
            aux: u16::from_be_bytes([src[2], src[3]]),
            f0: f32::from_be_bytes([src[4], src[5], src[6], src[7]]),
            f1: f32::from_be_bytes([src[8], src[9], src[10], src[11]]),
            f2: f32::from_be_bytes([src[12], src[13], src[14], src[15]]),
            f3: f32::from_be_bytes([src[16], src[17], src[18], src[19]]),
            f4: f32::from_be_bytes([src[20], src[21], src[22], src[23]]),
        })
    }

    /// Encodes a reliable binary `FastInputOp::PointerButton = 6` packet for persistent `0x05` delivery.
    pub fn pointer_button(
        x_norm: f32,
        y_norm: f32,
        button: MouseButton,
        down: bool,
        use_current_pos: bool,
    ) -> Self {
        let mut flags = 0u8;
        if down {
            flags |= FAST_INPUT_FLAG_DOWN;
        }
        if use_current_pos {
            flags |= FAST_INPUT_FLAG_USE_CURRENT_POS;
        }
        let aux = match button {
            MouseButton::Left => 0u16,
            MouseButton::Right => 1u16,
            MouseButton::Middle => 2u16,
        };
        Self {
            op: FastInputOp::PointerButton as u8,
            flags,
            aux,
            f0: if x_norm.is_finite() { x_norm } else { 0.0 },
            f1: if y_norm.is_finite() { y_norm } else { 0.0 },
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        }
    }

    /// Decodes a `FastInputOp::PointerButton` packet into its equivalent `InputEvent::PointerButton`.
    pub fn decode_pointer_button(&self) -> Option<InputEvent> {
        if self.op != FastInputOp::PointerButton as u8 {
            return None;
        }
        let button = match self.aux {
            0 => MouseButton::Left,
            1 => MouseButton::Right,
            2 => MouseButton::Middle,
            _ => return None,
        };
        Some(InputEvent::PointerButton {
            x_norm: if self.f0.is_finite() { self.f0 } else { 0.0 },
            y_norm: if self.f1.is_finite() { self.f1 } else { 0.0 },
            button,
            down: (self.flags & FAST_INPUT_FLAG_DOWN) != 0,
            use_current_pos: (self.flags & FAST_INPUT_FLAG_USE_CURRENT_POS) != 0,
        })
    }

    /// Encodes a reliable binary `FastInputOp::Key = 7` packet for persistent `0x05` delivery.
    /// Splits `modifiers: u32` into exact low/high `u16` integer floats in `(f0, f1)` so all 32
    /// modifier bits survive JNI/Swift float bridges without NaN canonicalization hazards.
    pub fn key(mac_keycode: u16, modifiers: u32, down: bool) -> Self {
        Self {
            op: FastInputOp::Key as u8,
            flags: if down { FAST_INPUT_FLAG_DOWN } else { 0 },
            aux: mac_keycode,
            f0: (modifiers & 0xFFFF) as f32,
            f1: ((modifiers >> 16) & 0xFFFF) as f32,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        }
    }

    /// Decodes a `FastInputOp::Key` packet into its equivalent `InputEvent::Key`.
    pub fn decode_key(&self) -> Option<InputEvent> {
        if self.op != FastInputOp::Key as u8 {
            return None;
        }
        let lo = if self.f0.is_finite() && self.f0 >= 0.0 {
            self.f0.clamp(0.0, 65535.0).round() as u32
        } else {
            0
        };
        let hi = if self.f1.is_finite() && self.f1 >= 0.0 {
            self.f1.clamp(0.0, 65535.0).round() as u32
        } else {
            0
        };
        Some(InputEvent::Key {
            mac_keycode: self.aux,
            modifiers: lo | (hi << 16),
            down: (self.flags & FAST_INPUT_FLAG_DOWN) != 0,
        })
    }
}

/// Canonical cross-platform gamepad state carried in a 24-byte `FastInputPacket`
/// (`FastInputOp::GamepadState = 5`).
///
/// # Canonical Axis Sign Convention
/// - `lx`, `rx` in `[-1.0, +1.0]`: `-1.0` = left, `+1.0` = right.
/// - `ly`, `ry` in `[-1.0, +1.0]`: `+1.0` = UP, `-1.0` = DOWN.
/// - `lt`, `rt` in `0..=255`: analog triggers packed into `f4` via [`pack_gamepad_triggers`].
/// - `slot`: masked to `0..4` (`slot & GAMEPAD_FLAG_SLOT_MASK`).
/// - `buttons`: canonical 16-bit bitmask (`GAMEPAD_BTN_*`) carried in `aux`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GamepadState {
    pub slot: u8,
    pub buttons: u16,
    pub lx: f32,
    pub ly: f32,
    pub rx: f32,
    pub ry: f32,
    pub lt: u8,
    pub rt: u8,
}

impl GamepadState {
    /// Packs this gamepad snapshot into a 24-byte wire [`FastInputPacket`], sanitizing non-finite
    /// floats to `0.0`, clamping stick axes to `[-1.0, 1.0]`, and masking `slot` to `0..4`.
    pub fn to_fast_packet(&self, reliable_edge: bool) -> FastInputPacket {
        let mut flags = self.slot & GAMEPAD_FLAG_SLOT_MASK;
        if reliable_edge {
            flags |= GAMEPAD_FLAG_RELIABLE_EDGE;
        }
        FastInputPacket {
            op: FastInputOp::GamepadState as u8,
            flags,
            aux: self.buttons,
            f0: sanitize_gamepad_axis(self.lx),
            f1: sanitize_gamepad_axis(self.ly),
            f2: sanitize_gamepad_axis(self.rx),
            f3: sanitize_gamepad_axis(self.ry),
            f4: pack_gamepad_triggers(self.lt, self.rt),
        }
    }

    /// Decodes a [`GamepadState`] from a 24-byte [`FastInputPacket`], rejecting non-gamepad ops,
    /// sanitizing non-finite floats to `0.0`, clamping stick axes to `[-1.0, 1.0]`, and masking
    /// `slot` to `0..4`.
    pub fn from_fast_packet(pkt: &FastInputPacket) -> Result<Self, ProtocolError> {
        match pkt.op_kind()? {
            FastInputOp::GamepadState => {}
            other => return Err(ProtocolError::UnknownFastInputOp(other as u8)),
        }
        let (lt, rt) = unpack_gamepad_triggers(pkt.f4);
        Ok(Self {
            slot: pkt.flags & GAMEPAD_FLAG_SLOT_MASK,
            buttons: pkt.aux,
            lx: sanitize_gamepad_axis(pkt.f0),
            ly: sanitize_gamepad_axis(pkt.f1),
            rx: sanitize_gamepad_axis(pkt.f2),
            ry: sanitize_gamepad_axis(pkt.f3),
            lt,
            rt,
        })
    }
}

/// Fixed 30-byte big-endian header framed on a persistent `UniStreamKind::CursorUpdate` (`0x06`)
/// uni-stream: `[visible:u8, has_image:u8, hot_x:u16, hot_y:u16, width:u16, height:u16, x_norm:f32,
/// y_norm:f32, shape_hash:u64, img_len_or_meta:u32]`, followed by `img_len` bytes of PNG when
/// `has_image == 1`.
///
/// When `has_image == 0` (`img_len == 0`), bytes `26..30` carry an optional backward-compatible
/// metadata word tagged with magic byte `0xAC`:
/// `[0xAC, flags:u8, input_echo_seq:u16]` where:
/// - `META_FLAG_HAS_INPUT_ECHO` (`0x01`): `input_echo_seq` carries the latest applied 16-bit
///   client `FastInputPacket.aux` sequence number (`1..=65535`).
/// - `META_FLAG_IN_BOUNDS` (`0x02`): the cursor's geometric coordinate lies inside the streamed
///   display bounds even if `visible == false` (e.g. macOS typing auto-hide).
/// - `META_FLAG_SETTLE` (`0x04`): reliable `0x06` post-motion settle anchor so the receiver can
///   compare monotonic causality instead of relying on a wall-clock cutoff.
///
/// When `has_image != 0` (`img_len > 0`), `encode()` writes legacy byte 1 = `0x01`
/// (`HAS_IMAGE_FLAG_PNG`) for byte-for-byte v0.8.x compatibility. Peers that negotiate sprite echo
/// trailers use [`CursorUpdateHeader::encode_sprite_packet`] with `with_echo_trailer = true`,
/// which sets byte 1 = `HAS_IMAGE_FLAG_PNG | HAS_IMAGE_FLAG_ECHO_TRAILER` (`0x03`) and appends a
/// 2-byte big-endian `input_echo_seq` immediately after the `img_len` PNG bytes while keeping
/// `CursorUpdateHeader::WIRE_LEN == 30` and leaving the PNG payload untouched.
///
/// Legacy peers that write `0x0000_0000` decode cleanly as `(in_bounds = visible, input_echo_seq = 0)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorHeaderMeta {
    /// True when `META_FLAG_SETTLE` (`0x04`) was set on a reliable `0x06` settle anchor.
    pub is_settle: bool,
    /// True when a sprite PNG header (`img_len > 0`) is followed by a 2-byte big-endian
    /// `input_echo_seq` trailer immediately after the `img_len` PNG bytes.
    pub has_sprite_echo_trailer: bool,
    /// Raw metadata flags byte (`META_FLAG_*` when `img_len == 0`, `0` otherwise).
    pub raw_meta_flags: u8,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorUpdateHeader {
    pub visible: bool,
    pub hot_x: u16,
    pub hot_y: u16,
    pub width: u16,
    pub height: u16,
    pub x_norm: f32,
    pub y_norm: f32,
    pub shape_hash: u64,
    pub img_len: u32,
    pub in_bounds: bool,
    pub input_echo_seq: u16,
}

impl CursorUpdateHeader {
    pub const WIRE_LEN: usize = 30;
    pub const META_MAGIC_MASK: u32 = 0xFF00_0000;
    pub const META_MAGIC_VALUE: u32 = 0xAC00_0000;
    pub const META_FLAG_HAS_INPUT_ECHO: u8 = 0x01;
    pub const META_FLAG_IN_BOUNDS: u8 = 0x02;
    pub const META_FLAG_SETTLE: u8 = 0x04;
    pub const HAS_IMAGE_FLAG_PNG: u8 = 0x01;
    pub const HAS_IMAGE_FLAG_ECHO_TRAILER: u8 = 0x02;
    pub const SPRITE_ECHO_TRAILER_LEN: usize = 2;

    pub fn encode(&self, dst: &mut BytesMut) {
        self.encode_with_meta_flags(0, dst);
    }

    /// Encodes the 30-byte header, OR-ing `extra_meta_flags` (e.g. [`Self::META_FLAG_SETTLE`])
    /// into the `[0xAC, flags, echo]` metadata word when `img_len == 0`.
    pub fn encode_with_meta_flags(&self, extra_meta_flags: u8, dst: &mut BytesMut) {
        dst.reserve(Self::WIRE_LEN);
        dst.put_u8(u8::from(self.visible));
        dst.put_u8(if self.img_len > 0 {
            Self::HAS_IMAGE_FLAG_PNG
        } else {
            0
        });
        dst.put_u16(self.hot_x);
        dst.put_u16(self.hot_y);
        dst.put_u16(self.width);
        dst.put_u16(self.height);
        dst.put_f32(self.x_norm);
        dst.put_f32(self.y_norm);
        dst.put_u64(self.shape_hash);
        if self.img_len > 0 {
            dst.put_u32(self.img_len);
        } else {
            let mut flags: u8 = extra_meta_flags;
            if self.input_echo_seq != 0 {
                flags |= Self::META_FLAG_HAS_INPUT_ECHO;
            }
            if self.in_bounds || self.visible {
                flags |= Self::META_FLAG_IN_BOUNDS;
            }
            let meta =
                Self::META_MAGIC_VALUE | ((flags as u32) << 16) | (self.input_echo_seq as u32);
            dst.put_u32(meta);
        }
    }

    /// Encodes a 30-byte position-only reliable `0x06` settle anchor (`img_len = 0` with
    /// [`Self::META_FLAG_SETTLE`] set). Legacy v0.8.x peers ignore bit `0x04` and decode cleanly.
    pub fn encode_settle(&self, dst: &mut BytesMut) {
        let mut settle_hdr = *self;
        settle_hdr.img_len = 0;
        settle_hdr.encode_with_meta_flags(Self::META_FLAG_SETTLE, dst);
    }

    /// Encodes a full framed `0x06` cursor update (`30 B header + PNG bytes + optional 2 B
    /// big-endian input_echo_seq trailer`).
    ///
    /// When `with_echo_trailer` is `true`, `png` is non-empty, and `self.input_echo_seq != 0`,
    /// byte 1 is set to `HAS_IMAGE_FLAG_PNG | HAS_IMAGE_FLAG_ECHO_TRAILER` (`0x03`) and the
    /// 2-byte big-endian `input_echo_seq` is appended immediately after `png`. When
    /// `with_echo_trailer` is `false` (v0.8.x compatibility), output is byte-for-byte identical
    /// to legacy `encode()` + `png`.
    pub fn encode_sprite_packet(
        &self,
        png: &[u8],
        with_echo_trailer: bool,
        dst: &mut BytesMut,
    ) -> Result<(), ProtocolError> {
        let img_len =
            u32::try_from(png.len()).map_err(|_| ProtocolError::MessageTooLarge(png.len()))?;
        let emit_trailer = with_echo_trailer && !png.is_empty() && self.input_echo_seq != 0;
        let extra = if emit_trailer {
            Self::SPRITE_ECHO_TRAILER_LEN
        } else {
            0
        };
        dst.reserve(Self::WIRE_LEN + png.len() + extra);
        if png.is_empty() {
            let mut pos_hdr = *self;
            pos_hdr.img_len = 0;
            pos_hdr.encode(dst);
            return Ok(());
        }
        let has_image_byte = if emit_trailer {
            Self::HAS_IMAGE_FLAG_PNG | Self::HAS_IMAGE_FLAG_ECHO_TRAILER
        } else {
            Self::HAS_IMAGE_FLAG_PNG
        };
        dst.put_u8(u8::from(self.visible));
        dst.put_u8(has_image_byte);
        dst.put_u16(self.hot_x);
        dst.put_u16(self.hot_y);
        dst.put_u16(self.width);
        dst.put_u16(self.height);
        dst.put_f32(self.x_norm);
        dst.put_f32(self.y_norm);
        dst.put_u64(self.shape_hash);
        dst.put_u32(img_len);
        dst.extend_from_slice(png);
        if emit_trailer {
            dst.put_u16(self.input_echo_seq);
        }
        Ok(())
    }

    /// Decodes a 30-byte `CursorUpdateHeader` body along with its parsed [`CursorHeaderMeta`].
    pub fn decode_body_with_meta(
        mut src: &[u8],
    ) -> Result<(Self, CursorHeaderMeta), ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let visible = src.get_u8() != 0;
        let has_image_byte = src.get_u8();
        let has_image = has_image_byte != 0;
        let hot_x = src.get_u16();
        let hot_y = src.get_u16();
        let width = src.get_u16();
        let height = src.get_u16();
        let x_norm = src.get_f32();
        let y_norm = src.get_f32();
        let shape_hash = src.get_u64();
        let raw_img_len = src.get_u32();
        let (img_len, in_bounds, input_echo_seq, meta) = if has_image {
            let has_trailer =
                raw_img_len > 0 && (has_image_byte & Self::HAS_IMAGE_FLAG_ECHO_TRAILER) != 0;
            (
                raw_img_len,
                visible,
                0,
                CursorHeaderMeta {
                    is_settle: false,
                    has_sprite_echo_trailer: has_trailer,
                    raw_meta_flags: 0,
                },
            )
        } else if (raw_img_len & Self::META_MAGIC_MASK) == Self::META_MAGIC_VALUE {
            let flags = ((raw_img_len >> 16) & 0xFF) as u8;
            let ib = visible || (flags & Self::META_FLAG_IN_BOUNDS) != 0;
            let echo = if (flags & Self::META_FLAG_HAS_INPUT_ECHO) != 0 {
                (raw_img_len & 0xFFFF) as u16
            } else {
                0
            };
            (
                0,
                ib,
                echo,
                CursorHeaderMeta {
                    is_settle: (flags & Self::META_FLAG_SETTLE) != 0,
                    has_sprite_echo_trailer: false,
                    raw_meta_flags: flags,
                },
            )
        } else {
            (0, visible, 0, CursorHeaderMeta::default())
        };
        Ok((
            Self {
                visible,
                hot_x,
                hot_y,
                width,
                height,
                x_norm,
                y_norm,
                shape_hash,
                img_len,
                in_bounds,
                input_echo_seq,
            },
            meta,
        ))
    }

    pub fn decode_body(src: &[u8]) -> Result<Self, ProtocolError> {
        Self::decode_body_with_meta(src).map(|(hdr, _)| hdr)
    }

    /// Decodes a complete framed `0x06` cursor update (`30 B header + PNG + optional 2 B
    /// big-endian input_echo_seq trailer`), populating `header.input_echo_seq` from the trailer
    /// when `meta.has_sprite_echo_trailer` is set and failing closed on truncation or extra bytes.
    pub fn decode_sprite_packet(
        src: &[u8],
    ) -> Result<(Self, CursorHeaderMeta, &[u8]), ProtocolError> {
        let (mut hdr, meta) = Self::decode_body_with_meta(src)?;
        let img_len = hdr.img_len as usize;
        let trailer_len = if meta.has_sprite_echo_trailer {
            Self::SPRITE_ECHO_TRAILER_LEN
        } else {
            0
        };
        let expected_total = Self::WIRE_LEN
            .checked_add(img_len)
            .and_then(|n| n.checked_add(trailer_len))
            .ok_or(ProtocolError::InvalidDatagram(
                "cursor sprite packet length overflow",
            ))?;
        if src.len() < expected_total {
            return Err(ProtocolError::TruncatedHeader {
                expected: expected_total,
                actual: src.len(),
            });
        }
        if src.len() != expected_total {
            return Err(ProtocolError::InvalidDatagram(
                "cursor sprite packet has trailing bytes",
            ));
        }
        let png_end = Self::WIRE_LEN + img_len;
        let png = &src[Self::WIRE_LEN..png_end];
        if meta.has_sprite_echo_trailer {
            hdr.input_echo_seq = u16::from_be_bytes([src[png_end], src[png_end + 1]]);
        }
        Ok((hdr, meta, png))
    }
}

/// First byte discriminator on QUIC unreliable datagrams (`RFC 9221`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramKind {
    FastInput = 0x15,
    CursorPosition = 0x16,
    VideoShard = 0x17,
    VideoFeedback = 0x18,
    /// Low-latency Opus audio datagram (`AudioFrameDatagram` on `ext_version >= 3` / `AudioDatagram`
    /// with adaptive 0..=2x RED when `MEDIA_CAP_AUDIO_DATAGRAM_V1` is negotiated via `V5`).
    AudioFrame = 0x19,
    ClientAudioFrame = 0x1A,
    InputBundle = 0x1B,
    InputAck = 0x1C,
    /// Disposable zero-decode-cost `vela-rtc` v2 probe datagram (`0x1D`) carrying wire bytes,
    /// TWCC arrival timing, and settled receipt/loss without touching frame reassembly/decoder.
    RtcProbePad = 0x1D,
}

impl TryFrom<u8> for DatagramKind {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x15 => Ok(Self::FastInput),
            0x16 => Ok(Self::CursorPosition),
            0x17 => Ok(Self::VideoShard),
            0x18 => Ok(Self::VideoFeedback),
            0x19 => Ok(Self::AudioFrame),
            0x1A => Ok(Self::ClientAudioFrame),
            0x1B => Ok(Self::InputBundle),
            0x1C => Ok(Self::InputAck),
            0x1D => Ok(Self::RtcProbePad),
            _ => Err(ProtocolError::UnknownDatagramKind(v)),
        }
    }
}

/// Legacy `vela-rtc` v1 protocol revision (minimum supported for backward compatibility).
pub const RTC_PROTOCOL_VERSION_V1: u16 = 1;
/// `vela-rtc` v2 protocol revision adding negotiated settled cumulative `0x18` counters and `0x1D` probe pad.
pub const RTC_PROTOCOL_VERSION_V2: u16 = 2;
/// Current `vela-rtc` QUIC-Datagram media engine protocol revision.
pub const RTC_PROTOCOL_VERSION: u16 = RTC_PROTOCOL_VERSION_V2;
/// Hard ceiling on total wire bytes for any `vela-rtc` QUIC datagram (`0x17` or `0x18`),
/// keeping ample headroom inside the RFC 9000 `1200` B UDP payload floor.
pub const RTC_MAX_DATAGRAM_BYTES: usize = 1080;
/// Maximum payload bytes carried inside a single `0x17 VideoShard` datagram (`1080 - 30 = 1050`).
pub const RTC_MAX_SHARD_PAYLOAD_BYTES: usize = RTC_MAX_DATAGRAM_BYTES - VideoShardHeader::WIRE_LEN;
/// Maximum source data shards per `GF(2^8)` FEC sub-block (bounds RS matrix latency and fits inside a `u64` NACK bitmap).
pub const RTC_MAX_BLOCK_DATA_SHARDS: u8 = 48;
/// Maximum total shards (`K + R`) per `GF(2^8)` Reed-Solomon sub-block.
pub const RTC_MAX_BLOCK_TOTAL_SHARDS: u8 = 255;
/// Maximum TWCC-lite arrival samples packed into one `0x18 VideoFeedback` datagram.
pub const RTC_MAX_FEEDBACK_TWCC_SAMPLES: usize = 48;
/// Maximum shard-level NACK entries packed into one `0x18 VideoFeedback` datagram.
pub const RTC_MAX_FEEDBACK_NACK_ENTRIES: usize = 16;
/// Hard safety cap on total `[VideoFrameHeader || encoded_video_payload]` bytes carried over `vela-rtc` (`16 MiB`).
pub const RTC_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Supported FEC schemes bitmask advertised in `ControlMessage::RtcMediaCapabilities` and
/// `UniStreamKind::RtcCapabilities` (`0x09`).
pub const RTC_FEC_XOR: u8 = 0x01;
pub const RTC_FEC_RS_GF256: u8 = 0x02;
/// Optional `vela-rtc` v2 explicit feature bits carried in `ControlMessage::RtcMediaCapabilities.fec_schemes`
/// so Stream-0 postcard discriminant 59 stays wire-compatible with v1 peers (which only inspect bit `0x02`).
pub const RTC_FEC_CAP_RX_COUNTERS: u8 = 0x10;
pub const RTC_FEC_CAP_PROBE_PAD: u8 = 0x20;

/// Flag bits carried in `RtcCapabilitiesHeader` wire byte 5 (`flags`).
pub const RTC_CAPS_FLAG_ADAPTIVE_ENABLED: u8 = 0x01;
/// Negotiates the 16-byte settled cumulative trailer in `0x18 VideoFeedbackDatagram` (flag `0x02`).
pub const RTC_CAPS_FLAG_RX_COUNTERS: u8 = 0x02;
/// Negotiates `0x1D RtcProbePad` disposable probe datagrams.
pub const RTC_CAPS_FLAG_PROBE_PAD: u8 = 0x04;

/// Fixed 6-byte big-endian body (after 1-byte `UniStreamKind::RtcCapabilities = 0x09`) for
/// backward-compatible `vela-rtc` capability advertisement.
///
/// Unlike Stream-0 `ControlMessage::RtcMediaCapabilities` (discriminant `59`), legacy v0.6/v0.7
/// peers safely ignore unknown `UniStreamKind` uni-streams with `STOP_SENDING(0)` without breaking
/// Stream-0 postcard framing or disconnecting the QUIC session across Direct QUIC, USB-C, and
/// `iroh` P2P.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtcCapabilitiesHeader {
    pub version: u16,
    pub max_datagram_bytes: u16,
    pub fec_schemes: u8,
    pub adaptive_enabled: bool,
    /// Optional v2 capability feature flags (`RTC_CAPS_FLAG_RX_COUNTERS | RTC_CAPS_FLAG_PROBE_PAD`),
    /// packed into unused upper bits of wire byte 5 while keeping `WIRE_LEN == 6`.
    pub feature_flags: u8,
}

impl RtcCapabilitiesHeader {
    pub const WIRE_LEN: usize = 6;

    /// Returns `true` when this header positively advertises v2 settled cumulative `0x18` counters.
    pub fn supports_rx_counters(&self) -> bool {
        self.version >= RTC_PROTOCOL_VERSION_V2
            && ((self.feature_flags & RTC_CAPS_FLAG_RX_COUNTERS) != 0
                || (self.fec_schemes & RTC_FEC_CAP_RX_COUNTERS) != 0)
    }

    /// Returns `true` when this header positively advertises v2 `0x1D RtcProbePad` support.
    pub fn supports_probe_pad(&self) -> bool {
        self.version >= RTC_PROTOCOL_VERSION_V2
            && ((self.feature_flags & RTC_CAPS_FLAG_PROBE_PAD) != 0
                || (self.fec_schemes & RTC_FEC_CAP_PROBE_PAD) != 0)
    }

    /// Encodes the 6-byte body WITHOUT the leading `UniStreamKind::RtcCapabilities` (`0x09`) byte.
    pub fn encode_body(&self, dst: &mut BytesMut) {
        dst.reserve(Self::WIRE_LEN);
        dst.put_u16(self.version);
        dst.put_u16(self.max_datagram_bytes);
        dst.put_u8(self.fec_schemes);
        let wire_flags = (if self.adaptive_enabled {
            RTC_CAPS_FLAG_ADAPTIVE_ENABLED
        } else {
            0
        }) | (self.feature_flags & !RTC_CAPS_FLAG_ADAPTIVE_ENABLED);
        dst.put_u8(wire_flags);
    }

    /// Encodes `UniStreamKind::RtcCapabilities = 0x09` + 6-byte body (7 bytes total).
    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(1 + Self::WIRE_LEN);
        dst.put_u8(UniStreamKind::RtcCapabilities as u8);
        self.encode_body(dst);
    }

    /// Decodes from a buffer positioned immediately AFTER the 1-byte `UniStreamKind::RtcCapabilities`.
    pub fn decode_body(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let version = src.get_u16();
        let max_datagram_bytes = src.get_u16();
        let fec_schemes = src.get_u8();
        let flags = src.get_u8();
        Ok(Self {
            version,
            max_datagram_bytes,
            fec_schemes,
            adaptive_enabled: (flags & RTC_CAPS_FLAG_ADAPTIVE_ENABLED) != 0,
            feature_flags: flags & !RTC_CAPS_FLAG_ADAPTIVE_ENABLED,
        })
    }

    /// Converts this uni-stream advertisement into the equivalent `ControlMessage::RtcMediaCapabilities`
    /// payload for uniform higher-layer telemetry and host/client event callbacks.
    pub fn into_control_message(self) -> ControlMessage {
        let mut fec_schemes = self.fec_schemes;
        if (self.feature_flags & RTC_CAPS_FLAG_RX_COUNTERS) != 0 {
            fec_schemes |= RTC_FEC_CAP_RX_COUNTERS;
        }
        if (self.feature_flags & RTC_CAPS_FLAG_PROBE_PAD) != 0 {
            fec_schemes |= RTC_FEC_CAP_PROBE_PAD;
        }
        ControlMessage::RtcMediaCapabilities {
            version: self.version,
            max_datagram_bytes: self.max_datagram_bytes,
            fec_schemes,
            adaptive_enabled: self.adaptive_enabled,
        }
    }
}

/// Flags carried in `VideoShardHeader.flags`.
pub const RTC_SHARD_FLAG_KEYFRAME: u8 = 0x01;
pub const RTC_SHARD_FLAG_DISPOSABLE: u8 = 0x02;
pub const RTC_SHARD_FLAG_RETRANSMIT: u8 = 0x04;

/// Flags carried in `VideoFeedbackDatagram.flags`.
pub const RTC_FEEDBACK_FLAG_PLI: u8 = 0x01;
/// Gates the 16-byte `RtcFeedbackRxCountersV2` cumulative trailer appended to `0x18` feedback.
pub const RTC_FEEDBACK_FLAG_RX_COUNTERS_V2: u8 = 0x02;

/// Fixed 30-byte wire header (including leading `0x17` kind byte) for a FEC-protected `vela-rtc`
/// video shard datagram. The FEC-protected frame payload begins with the 22-byte
/// `VideoFrameHeader` body followed by the encoded H.264/HEVC bitstream bytes, so metadata
/// survives even if shard 0 is lost and recovered via FEC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoShardHeader {
    pub flags: u8,
    pub transport_seq: u32,
    pub gop_id: u32,
    pub frame_id: u32,
    pub send_ts_us: u32,
    /// Exact unpadded byte length of `[VideoFrameHeader (22 B) || encoded_video_payload]`.
    pub frame_len: u32,
    pub block_idx: u8,
    pub block_count: u8,
    pub data_shards_k: u8,
    pub parity_shards_r: u8,
    pub shard_idx: u8,
    pub payload_len: u16,
}

impl VideoShardHeader {
    pub const WIRE_LEN: usize = 30;

    pub fn is_keyframe(&self) -> bool {
        (self.flags & RTC_SHARD_FLAG_KEYFRAME) != 0
    }

    pub fn is_disposable(&self) -> bool {
        (self.flags & RTC_SHARD_FLAG_DISPOSABLE) != 0
    }

    pub fn is_retransmit(&self) -> bool {
        (self.flags & RTC_SHARD_FLAG_RETRANSMIT) != 0
    }

    pub fn is_parity(&self) -> bool {
        self.shard_idx >= self.data_shards_k
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        let frame_len = self.frame_len as usize;
        if !(VideoFrameHeader::WIRE_LEN..=RTC_MAX_FRAME_BYTES).contains(&frame_len) {
            return Err(ProtocolError::InvalidDatagram(
                "video shard frame_len out of bounds",
            ));
        }
        if self.block_count == 0 || self.block_idx >= self.block_count {
            return Err(ProtocolError::InvalidDatagram(
                "video shard block index out of bounds",
            ));
        }
        if self.data_shards_k == 0 || self.data_shards_k > RTC_MAX_BLOCK_DATA_SHARDS {
            return Err(ProtocolError::InvalidDatagram(
                "video shard data_shards_k out of bounds",
            ));
        }
        let total_shards = u16::from(self.data_shards_k) + u16::from(self.parity_shards_r);
        if total_shards > u16::from(RTC_MAX_BLOCK_TOTAL_SHARDS)
            || u16::from(self.shard_idx) >= total_shards
        {
            return Err(ProtocolError::InvalidDatagram(
                "video shard shard_idx or parity_shards_r out of bounds",
            ));
        }
        let payload_len = usize::from(self.payload_len);
        if payload_len == 0 || payload_len > RTC_MAX_SHARD_PAYLOAD_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard payload_len out of bounds",
            ));
        }
        Ok(())
    }

    pub fn encode(&self, dst: &mut [u8; Self::WIRE_LEN]) -> Result<(), ProtocolError> {
        self.validate()?;
        dst[0] = DatagramKind::VideoShard as u8;
        dst[1] = self.flags;
        dst[2..6].copy_from_slice(&self.transport_seq.to_be_bytes());
        dst[6..10].copy_from_slice(&self.gop_id.to_be_bytes());
        dst[10..14].copy_from_slice(&self.frame_id.to_be_bytes());
        dst[14..18].copy_from_slice(&self.send_ts_us.to_be_bytes());
        dst[18..22].copy_from_slice(&self.frame_len.to_be_bytes());
        dst[22] = self.block_idx;
        dst[23] = self.block_count;
        dst[24] = self.data_shards_k;
        dst[25] = self.parity_shards_r;
        dst[26] = self.shard_idx;
        dst[27] = 0; // reserved
        dst[28..30].copy_from_slice(&self.payload_len.to_be_bytes());
        Ok(())
    }

    pub fn encode_datagram(&self, payload: &[u8], dst: &mut BytesMut) -> Result<(), ProtocolError> {
        if payload.len() != usize::from(self.payload_len) {
            return Err(ProtocolError::InvalidDatagram(
                "video shard payload slice length mismatch",
            ));
        }
        let mut hdr = [0u8; Self::WIRE_LEN];
        self.encode(&mut hdr)?;
        let total_len = Self::WIRE_LEN + payload.len();
        if total_len > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard datagram exceeds 1080B wire cap",
            ));
        }
        dst.reserve(total_len);
        dst.extend_from_slice(&hdr);
        dst.extend_from_slice(payload);
        Ok(())
    }

    pub fn decode_datagram(src: &[u8]) -> Result<(Self, &[u8]), ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        if src.len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video shard datagram exceeds 1080B wire cap",
            ));
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::VideoShard {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let header = Self {
            flags: src[1],
            transport_seq: u32::from_be_bytes([src[2], src[3], src[4], src[5]]),
            gop_id: u32::from_be_bytes([src[6], src[7], src[8], src[9]]),
            frame_id: u32::from_be_bytes([src[10], src[11], src[12], src[13]]),
            send_ts_us: u32::from_be_bytes([src[14], src[15], src[16], src[17]]),
            frame_len: u32::from_be_bytes([src[18], src[19], src[20], src[21]]),
            block_idx: src[22],
            block_count: src[23],
            data_shards_k: src[24],
            parity_shards_r: src[25],
            shard_idx: src[26],
            payload_len: u16::from_be_bytes([src[28], src[29]]),
        };
        header.validate()?;
        let expected_total = Self::WIRE_LEN + usize::from(header.payload_len);
        if src.len() != expected_total {
            return Err(ProtocolError::InvalidDatagram(
                "video shard wire length does not match payload_len",
            ));
        }
        Ok((header, &src[Self::WIRE_LEN..]))
    }
}

/// 12-byte TWCC-lite arrival timestamp record carried inside `0x18 VideoFeedbackDatagram`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TwccArrivalSample {
    pub transport_seq: u32,
    pub send_ts_us: u32,
    pub recv_ts_us: u32,
}

impl TwccArrivalSample {
    pub const WIRE_LEN: usize = 12;
}

/// 18-byte shard-level selective NACK entry carried inside `0x18 VideoFeedbackDatagram`.
/// Bit `i` (`0..64`) in `missing_bitmap` requests shard `base_shard_idx + i`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardNackEntry {
    pub gop_id: u32,
    pub frame_id: u32,
    pub block_idx: u8,
    pub base_shard_idx: u8,
    pub missing_bitmap: u64,
}

impl ShardNackEntry {
    pub const WIRE_LEN: usize = 18;
}

/// 16-byte monotonic settled receiver counters appended to `0x18 VideoFeedbackDatagram` when
/// `RTC_FEEDBACK_FLAG_RX_COUNTERS_V2` (`0x02`) is negotiated & set.
///
/// Immune to 48-sample TWCC truncation at 100+ Mbps and reverse `0x18` feedback loss:
/// - `R_deliv = 8 * Δrx_total_wire_bytes / Δrx_now_us`
/// - `p_loss = Δrx_settled_lost / (Δrx_settled_received + Δrx_settled_lost)`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RtcFeedbackRxCountersV2 {
    pub rx_total_wire_bytes: u32,
    pub rx_now_us: u32,
    pub rx_settled_received: u32,
    pub rx_settled_lost: u32,
}

impl RtcFeedbackRxCountersV2 {
    pub const WIRE_LEN: usize = 16;
}

/// Disposable zero-decode-cost `0x1D RtcProbePad` datagram (`<= 1080 B`).
///
/// Wire layout (13-byte fixed header + `pad_len` zero-filled pad bytes):
/// `[0x1D (1) | transport_seq (4 BE) | send_ts_us (4 BE) | probe_id (2 BE) | flags (2 BE) | 0u8 * pad_len]`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtcProbePadDatagram {
    pub transport_seq: u32,
    pub send_ts_us: u32,
    pub probe_id: u16,
    pub flags: u16,
    pub pad_len: u16,
}

impl RtcProbePadDatagram {
    pub const HEADER_LEN: usize = 13;
    pub const MAX_PAD_LEN: usize = RTC_MAX_DATAGRAM_BYTES - Self::HEADER_LEN;

    pub fn wire_len(&self) -> usize {
        Self::HEADER_LEN + usize::from(self.pad_len)
    }

    pub fn encode(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        let total = self.wire_len();
        if total > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "rtc probe pad datagram exceeds 1080B wire cap",
            ));
        }
        dst.reserve(total);
        dst.put_u8(DatagramKind::RtcProbePad as u8);
        dst.put_u32(self.transport_seq);
        dst.put_u32(self.send_ts_us);
        dst.put_u16(self.probe_id);
        dst.put_u16(self.flags);
        dst.put_bytes(0u8, usize::from(self.pad_len));
        Ok(())
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::HEADER_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::HEADER_LEN,
                actual: src.len(),
            });
        }
        if src.len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "rtc probe pad datagram exceeds 1080B wire cap",
            ));
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::RtcProbePad {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let mut cur = &src[1..];
        let transport_seq = cur.get_u32();
        let send_ts_us = cur.get_u32();
        let probe_id = cur.get_u16();
        let flags = cur.get_u16();
        let pad_len = (src.len() - Self::HEADER_LEN) as u16;
        Ok(Self {
            transport_seq,
            send_ts_us,
            probe_id,
            flags,
            pad_len,
        })
    }
}

/// Compact receiver-to-sender `0x18 VideoFeedback` datagram carrying TWCC-lite arrival timings,
/// shard-level NACK bitmaps, sliding-window loss rate, decoded watermark, optional PLI, and
/// (when v2 `RX_COUNTERS` is negotiated) the 16-byte `RtcFeedbackRxCountersV2` cumulative trailer.
/// Maximum wire size is `30 + 48*12 + 16*18 = 894` B (`v1`) or `894 + 16 = 910` B (`v2`) (`<= 1080` B).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoFeedbackDatagram {
    pub flags: u8,
    pub feedback_seq: u32,
    pub echo_send_ts_us: u32,
    pub hold_time_us: u32,
    pub highest_decoded_gop_id: u32,
    pub highest_decoded_frame_id: u32,
    pub pli_gop_id: u32,
    pub loss_rate_q16: u16,
    pub twcc_samples: Vec<TwccArrivalSample>,
    pub nack_entries: Vec<ShardNackEntry>,
    pub rx_counters_v2: Option<RtcFeedbackRxCountersV2>,
}

impl VideoFeedbackDatagram {
    pub const FIXED_HEADER_LEN: usize = 30;

    pub fn is_pli(&self) -> bool {
        (self.flags & RTC_FEEDBACK_FLAG_PLI) != 0
    }

    pub fn has_rx_counters_v2(&self) -> bool {
        self.rx_counters_v2.is_some()
    }

    pub fn loss_rate(&self) -> f64 {
        f64::from(self.loss_rate_q16) / f64::from(u16::MAX)
    }

    pub fn quantize_loss_rate(rate: f64) -> u16 {
        (rate.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16
    }

    pub fn wire_len(&self) -> usize {
        Self::FIXED_HEADER_LEN
            + self.twcc_samples.len() * TwccArrivalSample::WIRE_LEN
            + self.nack_entries.len() * ShardNackEntry::WIRE_LEN
            + if self.rx_counters_v2.is_some() {
                RtcFeedbackRxCountersV2::WIRE_LEN
            } else {
                0
            }
    }

    pub fn encode(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        if (self.flags & RTC_FEEDBACK_FLAG_RX_COUNTERS_V2) != 0 && self.rx_counters_v2.is_none() {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback v2 counters flag set without trailer",
            ));
        }
        if self.twcc_samples.len() > RTC_MAX_FEEDBACK_TWCC_SAMPLES {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback twcc_samples exceeds max limit",
            ));
        }
        if self.nack_entries.len() > RTC_MAX_FEEDBACK_NACK_ENTRIES {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback nack_entries exceeds max limit",
            ));
        }
        let total_len = self.wire_len();
        if total_len > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback datagram exceeds 1080B wire cap",
            ));
        }
        let wire_flags = if self.rx_counters_v2.is_some() {
            self.flags | RTC_FEEDBACK_FLAG_RX_COUNTERS_V2
        } else {
            self.flags
        };
        dst.reserve(total_len);
        dst.put_u8(DatagramKind::VideoFeedback as u8);
        dst.put_u8(wire_flags);
        dst.put_u32(self.feedback_seq);
        dst.put_u32(self.echo_send_ts_us);
        dst.put_u32(self.hold_time_us);
        dst.put_u32(self.highest_decoded_gop_id);
        dst.put_u32(self.highest_decoded_frame_id);
        dst.put_u32(self.pli_gop_id);
        dst.put_u16(self.loss_rate_q16);
        dst.put_u8(self.twcc_samples.len() as u8);
        dst.put_u8(self.nack_entries.len() as u8);
        for s in &self.twcc_samples {
            dst.put_u32(s.transport_seq);
            dst.put_u32(s.send_ts_us);
            dst.put_u32(s.recv_ts_us);
        }
        for n in &self.nack_entries {
            dst.put_u32(n.gop_id);
            dst.put_u32(n.frame_id);
            dst.put_u8(n.block_idx);
            dst.put_u8(n.base_shard_idx);
            dst.put_u64(n.missing_bitmap);
        }
        if let Some(c) = self.rx_counters_v2 {
            dst.put_u32(c.rx_total_wire_bytes);
            dst.put_u32(c.rx_now_us);
            dst.put_u32(c.rx_settled_received);
            dst.put_u32(c.rx_settled_lost);
        }
        Ok(())
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::FIXED_HEADER_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::FIXED_HEADER_LEN,
                actual: src.len(),
            });
        }
        if src.len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback datagram exceeds 1080B wire cap",
            ));
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::VideoFeedback {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let mut cur = &src[1..];
        let flags = cur.get_u8();
        let feedback_seq = cur.get_u32();
        let echo_send_ts_us = cur.get_u32();
        let hold_time_us = cur.get_u32();
        let highest_decoded_gop_id = cur.get_u32();
        let highest_decoded_frame_id = cur.get_u32();
        let pli_gop_id = cur.get_u32();
        let loss_rate_q16 = cur.get_u16();
        let twcc_count = usize::from(cur.get_u8());
        let nack_count = usize::from(cur.get_u8());
        if twcc_count > RTC_MAX_FEEDBACK_TWCC_SAMPLES {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback twcc_count exceeds max limit",
            ));
        }
        if nack_count > RTC_MAX_FEEDBACK_NACK_ENTRIES {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback nack_count exceeds max limit",
            ));
        }
        let has_v2_counters = (flags & RTC_FEEDBACK_FLAG_RX_COUNTERS_V2) != 0;
        let expected_rem = twcc_count * TwccArrivalSample::WIRE_LEN
            + nack_count * ShardNackEntry::WIRE_LEN
            + if has_v2_counters {
                RtcFeedbackRxCountersV2::WIRE_LEN
            } else {
                0
            };
        if cur.len() != expected_rem {
            return Err(ProtocolError::InvalidDatagram(
                "video feedback wire length mismatch",
            ));
        }
        let mut twcc_samples = Vec::with_capacity(twcc_count);
        for _ in 0..twcc_count {
            twcc_samples.push(TwccArrivalSample {
                transport_seq: cur.get_u32(),
                send_ts_us: cur.get_u32(),
                recv_ts_us: cur.get_u32(),
            });
        }
        let mut nack_entries = Vec::with_capacity(nack_count);
        for _ in 0..nack_count {
            nack_entries.push(ShardNackEntry {
                gop_id: cur.get_u32(),
                frame_id: cur.get_u32(),
                block_idx: cur.get_u8(),
                base_shard_idx: cur.get_u8(),
                missing_bitmap: cur.get_u64(),
            });
        }
        let rx_counters_v2 = if has_v2_counters {
            Some(RtcFeedbackRxCountersV2 {
                rx_total_wire_bytes: cur.get_u32(),
                rx_now_us: cur.get_u32(),
                rx_settled_received: cur.get_u32(),
                rx_settled_lost: cur.get_u32(),
            })
        } else {
            None
        };
        Ok(Self {
            flags,
            feedback_seq,
            echo_send_ts_us,
            hold_time_us,
            highest_decoded_gop_id,
            highest_decoded_frame_id,
            pli_gop_id,
            loss_rate_q16,
            twcc_samples,
            nack_entries,
            rx_counters_v2,
        })
    }
}

/// Sequence-numbered 29-byte QUIC unreliable datagram carrying a coalesced high-rate
/// `FastInputPacket` (pointer move/delta or continuous stylus motion).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FastInputDatagram {
    pub seq: u32,
    pub packet: FastInputPacket,
}

impl FastInputDatagram {
    pub const WIRE_LEN: usize = 1 + 4 + FastInputPacket::WIRE_LEN;

    pub fn encode(&self, dst: &mut [u8; Self::WIRE_LEN]) {
        dst[0] = DatagramKind::FastInput as u8;
        dst[1..5].copy_from_slice(&self.seq.to_be_bytes());
        let mut pkt_buf = [0u8; FastInputPacket::WIRE_LEN];
        self.packet.encode(&mut pkt_buf);
        dst[5..Self::WIRE_LEN].copy_from_slice(&pkt_buf);
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::FastInput {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let seq = u32::from_be_bytes([src[1], src[2], src[3], src[4]]);
        let pkt_bytes: &[u8; FastInputPacket::WIRE_LEN] = src[5..Self::WIRE_LEN]
            .try_into()
            .map_err(|_| ProtocolError::InvalidDatagram("fast input length mismatch"))?;
        let packet = FastInputPacket::decode(pkt_bytes)?;
        Ok(Self { seq, packet })
    }
}

/// Sequence-numbered 35-byte QUIC unreliable datagram carrying a position-only cursor update
/// (`img_len == 0`). Cursor PNG shape changes MUST stay on the reliable `0x06` uni-stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorPositionDatagram {
    pub seq: u32,
    pub header: CursorUpdateHeader,
}

impl CursorPositionDatagram {
    pub const WIRE_LEN: usize = 1 + 4 + CursorUpdateHeader::WIRE_LEN;

    pub fn encode(&self, dst: &mut [u8; Self::WIRE_LEN]) {
        dst[0] = DatagramKind::CursorPosition as u8;
        dst[1..5].copy_from_slice(&self.seq.to_be_bytes());
        let mut hdr = self.header;
        hdr.img_len = 0;
        let mut buf = BytesMut::with_capacity(CursorUpdateHeader::WIRE_LEN);
        hdr.encode(&mut buf);
        dst[5..Self::WIRE_LEN].copy_from_slice(&buf);
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::CursorPosition {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let seq = u32::from_be_bytes([src[1], src[2], src[3], src[4]]);
        let header = CursorUpdateHeader::decode_body(&src[5..Self::WIRE_LEN])?;
        if header.img_len != 0 {
            return Err(ProtocolError::InvalidDatagram(
                "cursor position datagram cannot carry PNG image bytes",
            ));
        }
        Ok(Self { seq, header })
    }
}

/// Flag bit in `AudioFrameDatagram::flags` indicating `prev_opus` carries the previous packet's
/// Opus payload for zero-RTT 1-packet loss recovery.
pub const AUDIO_DGRAM_FLAG_HAS_PREV: u8 = 0x01;
/// Flag bit in `AudioFrameDatagram::flags` indicating 10ms Opus framing (`0` = 20ms framing).
pub const AUDIO_DGRAM_FLAG_FRAME_10MS: u8 = 0x02;

/// Compact binary QUIC unreliable datagram (`DatagramKind::AudioFrame = 0x19`) carrying a
/// low-latency Opus audio packet plus optional 1-packet redundancy (`prev_opus`) strictly bounded
/// to `<= RTC_MAX_DATAGRAM_BYTES` (`1080` B).
///
/// Wire layout (20-byte fixed header + `curr_len` + `prev_len` bytes, big-endian):
/// `[0x19:u8, flags:u8, sample_rate_khz:u8, channels:u8, seq:u32, pts_us:u64, curr_len:u16,
///   prev_len:u16, curr_opus[curr_len], prev_opus[prev_len]]`.
///
/// Gated strictly on `peer_ext_version >= PROTOCOL_EXTENSION_VERSION_V3 && max_datagram >= 1080`
/// for v0.8.7 GA peers (`V3`/`V4`). V5 peers negotiating `MEDIA_CAP_AUDIO_DATAGRAM_V1` upgrade to
/// [`AudioDatagram`] (adaptive 0..=2x RED).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrameDatagram {
    pub seq: u32,
    pub pts_us: u64,
    pub sample_rate_khz: u8,
    pub channels: u8,
    pub flags: u8,
    pub curr_opus: Bytes,
    pub prev_opus: Bytes,
}

impl AudioFrameDatagram {
    pub const FIXED_HEADER_LEN: usize = 20;
    pub const MAX_COMBINED_PAYLOAD_BYTES: usize = RTC_MAX_DATAGRAM_BYTES - Self::FIXED_HEADER_LEN;

    pub fn is_valid_sample_rate_khz(khz: u8) -> bool {
        matches!(khz, 8 | 12 | 16 | 24 | 48)
    }

    pub fn sample_rate_hz(&self) -> u32 {
        u32::from(self.sample_rate_khz) * 1_000
    }

    pub fn is_10ms(&self) -> bool {
        (self.flags & AUDIO_DGRAM_FLAG_FRAME_10MS) != 0
    }

    pub fn frame_duration_us(&self) -> u64 {
        if self.is_10ms() { 10_000 } else { 20_000 }
    }

    pub fn has_prev(&self) -> bool {
        !self.prev_opus.is_empty()
    }

    pub fn wire_len(&self) -> usize {
        Self::FIXED_HEADER_LEN + self.curr_opus.len() + self.prev_opus.len()
    }

    pub fn to_audio_frame_header(&self) -> AudioFrameHeader {
        AudioFrameHeader {
            seq: self.seq,
            pts_us: self.pts_us,
            sample_rate: self.sample_rate_hz(),
            channels: self.channels,
            codec: AudioCodec::Opus,
        }
    }

    pub fn prev_audio_frame_header(&self) -> AudioFrameHeader {
        AudioFrameHeader {
            seq: self.seq.wrapping_sub(1),
            pts_us: self.pts_us.saturating_sub(self.frame_duration_us()),
            sample_rate: self.sample_rate_hz(),
            channels: self.channels,
            codec: AudioCodec::Opus,
        }
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !Self::is_valid_sample_rate_khz(self.sample_rate_khz) {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram sample_rate_khz must be 8, 12, 16, 24, or 48",
            ));
        }
        if !(1..=2).contains(&self.channels) {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram channels must be 1 or 2",
            ));
        }
        if self.curr_opus.is_empty() {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram curr_opus cannot be empty",
            ));
        }
        let total = self.wire_len();
        if total > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram exceeds 1080B wire cap",
            ));
        }
        Ok(())
    }

    pub fn encode(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        self.validate()?;
        let mut flags = self.flags & !AUDIO_DGRAM_FLAG_HAS_PREV;
        if !self.prev_opus.is_empty() {
            flags |= AUDIO_DGRAM_FLAG_HAS_PREV;
        }
        let total = self.wire_len();
        dst.reserve(total);
        dst.put_u8(DatagramKind::AudioFrame as u8);
        dst.put_u8(flags);
        dst.put_u8(self.sample_rate_khz);
        dst.put_u8(self.channels);
        dst.put_u32(self.seq);
        dst.put_u64(self.pts_us);
        dst.put_u16(self.curr_opus.len() as u16);
        dst.put_u16(self.prev_opus.len() as u16);
        dst.extend_from_slice(&self.curr_opus);
        dst.extend_from_slice(&self.prev_opus);
        Ok(())
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        Self::decode_bytes(Bytes::copy_from_slice(src))
    }

    pub fn decode_bytes(src: Bytes) -> Result<Self, ProtocolError> {
        if src.len() < Self::FIXED_HEADER_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::FIXED_HEADER_LEN,
                actual: src.len(),
            });
        }
        if src.len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram exceeds 1080B wire cap",
            ));
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::AudioFrame {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let flags = src[1];
        let sample_rate_khz = src[2];
        let channels = src[3];
        let seq = u32::from_be_bytes([src[4], src[5], src[6], src[7]]);
        let pts_us = u64::from_be_bytes([
            src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
        ]);
        let curr_len = usize::from(u16::from_be_bytes([src[16], src[17]]));
        let prev_len = usize::from(u16::from_be_bytes([src[18], src[19]]));
        if curr_len == 0 {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram curr_len cannot be zero",
            ));
        }
        if (flags & AUDIO_DGRAM_FLAG_HAS_PREV) != 0 && prev_len == 0 {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram HAS_PREV flag set with zero prev_len",
            ));
        }
        if (flags & AUDIO_DGRAM_FLAG_HAS_PREV) == 0 && prev_len != 0 {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram non-zero prev_len without HAS_PREV flag",
            ));
        }
        let expected_total = Self::FIXED_HEADER_LEN
            .saturating_add(curr_len)
            .saturating_add(prev_len);
        if src.len() != expected_total {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram wire length mismatch",
            ));
        }
        let curr_start = Self::FIXED_HEADER_LEN;
        let prev_start = curr_start + curr_len;
        let dg = Self {
            seq,
            pts_us,
            sample_rate_khz,
            channels,
            flags,
            curr_opus: src.slice(curr_start..prev_start),
            prev_opus: if prev_len > 0 {
                src.slice(prev_start..expected_total)
            } else {
                Bytes::new()
            },
        };
        dg.validate()?;
        Ok(dg)
    }
}

/// Maximum number of redundant prior audio frames (RED) carried in one `0x19` / `0x1A`
/// [`AudioDatagram`].
pub const AUDIO_DATAGRAM_MAX_RED_FRAMES: usize = 2;
/// Maximum supported audio channel count inside an [`AudioDatagram`].
pub const AUDIO_DATAGRAM_MAX_CHANNELS: u8 = 8;

/// Redundant prior audio frame carried inside an [`AudioDatagram`] (`0x19` or `0x1A`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioRedFrame {
    /// Positive sequence distance behind `AudioDatagram::primary_seq` (`>= 1`, typically `1` or `2`).
    pub seq_offset: u8,
    /// Presentation timestamp delta in microseconds prior to `AudioDatagram::pts_us`.
    pub pts_delta_us: u32,
    /// Encoded prior audio payload bytes (non-empty).
    pub payload: Bytes,
}

impl AudioRedFrame {
    /// Fixed 7-byte header per RED entry: `[seq_offset:u8, pts_delta_us:u32, payload_len:u16]`.
    pub const HEADER_WIRE_LEN: usize = 7;
}

/// Compact QUIC unreliable audio datagram carrying a primary audio frame plus `0..=2` redundant
/// prior frames (adaptive RED) for both Host -> Client audio (`0x19`) and Client -> Host mic
/// uplink (`0x1A`), strictly capped at `<= RTC_MAX_DATAGRAM_BYTES` (`1080 B`) on encode & decode.
///
/// Negotiated via `ControlMessage::MediaCapabilitiesV2` (`V5`, `MEDIA_CAP_AUDIO_DATAGRAM_V1`).
///
/// Big-endian wire layout:
/// - Fixed header (`22 B`): `[kind:u8 (0x19|0x1A), primary_seq:u32, pts_us:u64, sample_rate:u32,
///   channels:u8, codec:u8, red_count:u8 (0..=2), primary_len:u16]`
/// - `primary_payload` (`primary_len` bytes, `>= 1`)
/// - Repeated `red_count` times: `[seq_offset:u8 (>=1), pts_delta_us:u32, red_len:u16 (>=1),
///   red_payload (red_len bytes)]`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDatagram {
    /// Must be [`DatagramKind::AudioFrame`] (`0x19`) or [`DatagramKind::ClientAudioFrame`] (`0x1A`).
    pub kind: DatagramKind,
    pub primary_seq: u32,
    pub pts_us: u64,
    pub sample_rate: u32,
    pub channels: u8,
    pub codec: AudioCodec,
    pub primary_payload: Bytes,
    pub red_frames: Vec<AudioRedFrame>,
}

impl AudioDatagram {
    pub const FIXED_HEADER_LEN: usize = 22;
    pub const MAX_PRIMARY_ONLY_PAYLOAD: usize = RTC_MAX_DATAGRAM_BYTES - Self::FIXED_HEADER_LEN;

    pub fn host_audio(
        primary_seq: u32,
        pts_us: u64,
        sample_rate: u32,
        channels: u8,
        codec: AudioCodec,
        primary_payload: Bytes,
        red_frames: Vec<AudioRedFrame>,
    ) -> Self {
        Self {
            kind: DatagramKind::AudioFrame,
            primary_seq,
            pts_us,
            sample_rate,
            channels,
            codec,
            primary_payload,
            red_frames,
        }
    }

    pub fn client_audio(
        primary_seq: u32,
        pts_us: u64,
        sample_rate: u32,
        channels: u8,
        codec: AudioCodec,
        primary_payload: Bytes,
        red_frames: Vec<AudioRedFrame>,
    ) -> Self {
        Self {
            kind: DatagramKind::ClientAudioFrame,
            primary_seq,
            pts_us,
            sample_rate,
            channels,
            codec,
            primary_payload,
            red_frames,
        }
    }

    pub fn primary_header(&self) -> AudioFrameHeader {
        AudioFrameHeader {
            seq: self.primary_seq,
            pts_us: self.pts_us,
            sample_rate: self.sample_rate,
            channels: self.channels,
            codec: self.codec,
        }
    }

    pub fn red_header(&self, red: &AudioRedFrame) -> AudioFrameHeader {
        AudioFrameHeader {
            seq: self.primary_seq.wrapping_sub(u32::from(red.seq_offset)),
            pts_us: self.pts_us.saturating_sub(u64::from(red.pts_delta_us)),
            sample_rate: self.sample_rate,
            channels: self.channels,
            codec: self.codec,
        }
    }

    pub fn wire_len(&self) -> usize {
        let mut total = Self::FIXED_HEADER_LEN.saturating_add(self.primary_payload.len());
        for red in &self.red_frames {
            total = total
                .saturating_add(AudioRedFrame::HEADER_WIRE_LEN)
                .saturating_add(red.payload.len());
        }
        total
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !matches!(
            self.kind,
            DatagramKind::AudioFrame | DatagramKind::ClientAudioFrame
        ) {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram kind must be 0x19 AudioFrame or 0x1A ClientAudioFrame",
            ));
        }
        if self.sample_rate == 0 {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram sample_rate must be non-zero",
            ));
        }
        if self.channels == 0 || self.channels > AUDIO_DATAGRAM_MAX_CHANNELS {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram channels out of bounds",
            ));
        }
        if self.red_frames.len() > AUDIO_DATAGRAM_MAX_RED_FRAMES {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram red_count exceeds max 2",
            ));
        }
        if self.primary_payload.is_empty() || self.primary_payload.len() > usize::from(u16::MAX) {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram primary payload length out of bounds",
            ));
        }
        for (idx, red) in self.red_frames.iter().enumerate() {
            if red.seq_offset == 0 {
                return Err(ProtocolError::InvalidDatagram(
                    "audio datagram RED seq_offset must be >= 1",
                ));
            }
            if red.payload.is_empty() || red.payload.len() > usize::from(u16::MAX) {
                return Err(ProtocolError::InvalidDatagram(
                    "audio datagram RED payload length out of bounds",
                ));
            }
            if self.red_frames[..idx]
                .iter()
                .any(|prev| prev.seq_offset == red.seq_offset)
            {
                return Err(ProtocolError::InvalidDatagram(
                    "audio datagram contains duplicate RED seq_offset",
                ));
            }
        }
        if self.wire_len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram exceeds 1080B wire cap",
            ));
        }
        Ok(())
    }

    pub fn encode(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        self.validate()?;
        let total = self.wire_len();
        dst.reserve(total);
        dst.put_u8(self.kind as u8);
        dst.put_u32(self.primary_seq);
        dst.put_u64(self.pts_us);
        dst.put_u32(self.sample_rate);
        dst.put_u8(self.channels);
        dst.put_u8(self.codec as u8);
        dst.put_u8(self.red_frames.len() as u8);
        dst.put_u16(self.primary_payload.len() as u16);
        dst.extend_from_slice(&self.primary_payload);
        for red in &self.red_frames {
            dst.put_u8(red.seq_offset);
            dst.put_u32(red.pts_delta_us);
            dst.put_u16(red.payload.len() as u16);
            dst.extend_from_slice(&red.payload);
        }
        Ok(())
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        Self::decode_inner(src, None)
    }

    /// Zero-copy decoder slicing payloads directly out of an incoming `Bytes` datagram buffer.
    pub fn decode_bytes(src: &Bytes) -> Result<Self, ProtocolError> {
        Self::decode_inner(src.as_ref(), Some(src))
    }

    fn decode_inner(src: &[u8], owned: Option<&Bytes>) -> Result<Self, ProtocolError> {
        if src.len() < Self::FIXED_HEADER_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::FIXED_HEADER_LEN,
                actual: src.len(),
            });
        }
        if src.len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram exceeds 1080B wire cap",
            ));
        }
        let kind = DatagramKind::try_from(src[0])?;
        if !matches!(
            kind,
            DatagramKind::AudioFrame | DatagramKind::ClientAudioFrame
        ) {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let primary_seq = u32::from_be_bytes([src[1], src[2], src[3], src[4]]);
        let pts_us = u64::from_be_bytes([
            src[5], src[6], src[7], src[8], src[9], src[10], src[11], src[12],
        ]);
        let sample_rate = u32::from_be_bytes([src[13], src[14], src[15], src[16]]);
        let channels = src[17];
        let codec = AudioCodec::try_from(src[18])?;
        let red_count = usize::from(src[19]);
        let primary_len = usize::from(u16::from_be_bytes([src[20], src[21]]));
        if red_count > AUDIO_DATAGRAM_MAX_RED_FRAMES {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram red_count exceeds max 2",
            ));
        }
        if primary_len == 0 {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram primary_len must be > 0",
            ));
        }
        let mut pos = Self::FIXED_HEADER_LEN;
        let primary_end = pos
            .checked_add(primary_len)
            .ok_or(ProtocolError::InvalidDatagram("audio primary_len overflow"))?;
        if primary_end > src.len() {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram truncated inside primary payload",
            ));
        }
        let slice_bytes = |start: usize, end: usize| -> Bytes {
            match owned {
                Some(b) => b.slice(start..end),
                None => Bytes::copy_from_slice(&src[start..end]),
            }
        };
        let primary_payload = slice_bytes(pos, primary_end);
        pos = primary_end;

        let mut red_frames = Vec::with_capacity(red_count);
        for _ in 0..red_count {
            let hdr_end = pos
                .checked_add(AudioRedFrame::HEADER_WIRE_LEN)
                .ok_or(ProtocolError::InvalidDatagram("audio RED header overflow"))?;
            if hdr_end > src.len() {
                return Err(ProtocolError::InvalidDatagram(
                    "audio datagram truncated inside RED header",
                ));
            }
            let seq_offset = src[pos];
            let pts_delta_us =
                u32::from_be_bytes([src[pos + 1], src[pos + 2], src[pos + 3], src[pos + 4]]);
            let red_len = usize::from(u16::from_be_bytes([src[pos + 5], src[pos + 6]]));
            pos = hdr_end;
            let red_end = pos
                .checked_add(red_len)
                .ok_or(ProtocolError::InvalidDatagram("audio RED length overflow"))?;
            if red_end > src.len() {
                return Err(ProtocolError::InvalidDatagram(
                    "audio datagram truncated inside RED payload",
                ));
            }
            red_frames.push(AudioRedFrame {
                seq_offset,
                pts_delta_us,
                payload: slice_bytes(pos, red_end),
            });
            pos = red_end;
        }
        if pos != src.len() {
            return Err(ProtocolError::InvalidDatagram(
                "audio datagram has trailing bytes",
            ));
        }
        let dg = Self {
            kind,
            primary_seq,
            pts_us,
            sample_rate,
            channels,
            codec,
            primary_payload,
            red_frames,
        };
        dg.validate()?;
        Ok(dg)
    }
}

/// Maximum discrete edge entries carried in one `0x1B` [`InputBundleDatagram`].
pub const INPUT_BUNDLE_MAX_EDGES: usize = 6;
/// `InputBundleDatagram` flags bit 0: includes 18-byte [`InputBundlePointerState`].
pub const INPUT_BUNDLE_FLAG_POINTER_STATE: u8 = 0x01;
/// `InputBundleDatagram` flags bit 1: includes 13-byte [`InputBundleGamepadState`].
pub const INPUT_BUNDLE_FLAG_GAMEPAD_STATE: u8 = 0x02;
/// `InputBundleDatagram` flags bit 2: pointer motion is raw relative (3D game camera).
pub const INPUT_BUNDLE_FLAG_POINTER_RAW_RELATIVE: u8 = 0x04;
const INPUT_BUNDLE_FLAGS_MASK: u8 = INPUT_BUNDLE_FLAG_POINTER_STATE
    | INPUT_BUNDLE_FLAG_GAMEPAD_STATE
    | INPUT_BUNDLE_FLAG_POINTER_RAW_RELATIVE;

const INPUT_EDGE_BTN_FLAG_DOWN: u8 = 0x01;
const INPUT_EDGE_BTN_FLAG_USE_CURRENT_POS: u8 = 0x02;
const INPUT_EDGE_BTN_FLAGS_MASK: u8 =
    INPUT_EDGE_BTN_FLAG_DOWN | INPUT_EDGE_BTN_FLAG_USE_CURRENT_POS;
const INPUT_EDGE_GAMEPAD_FLAG_NEUTRAL_RESET: u8 = 0x01;

/// Compact 18-byte latest pointer snapshot carried inside `0x1B` [`InputBundleDatagram`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputBundlePointerState {
    pub x_norm: f32,
    pub y_norm: f32,
    pub cum_dx: f32,
    pub cum_dy: f32,
    pub input_seq: u16,
}

impl InputBundlePointerState {
    pub const WIRE_LEN: usize = 18;
}

/// Compact 13-byte latest gamepad snapshot carried inside `0x1B` [`InputBundleDatagram`].
/// Stick axes use signed 16-bit precision (`-32767..=32767` matching XInput/DS4 hardware range).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InputBundleGamepadState {
    pub slot: u8,
    pub buttons: u16,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u8,
    pub rt: u8,
}

impl InputBundleGamepadState {
    pub const WIRE_LEN: usize = 13;

    #[inline]
    fn f32_to_i16_axis(v: f32) -> i16 {
        (sanitize_gamepad_axis(v) * 32767.0).round() as i16
    }

    #[inline]
    fn i16_to_f32_axis(v: i16) -> f32 {
        (f32::from(v) / 32767.0).clamp(-1.0, 1.0)
    }

    pub fn from_gamepad_state(st: &GamepadState) -> Self {
        Self {
            slot: st.slot & GAMEPAD_FLAG_SLOT_MASK,
            buttons: st.buttons,
            lx: Self::f32_to_i16_axis(st.lx),
            ly: Self::f32_to_i16_axis(st.ly),
            rx: Self::f32_to_i16_axis(st.rx),
            ry: Self::f32_to_i16_axis(st.ry),
            lt: st.lt,
            rt: st.rt,
        }
    }

    pub fn to_gamepad_state(&self) -> GamepadState {
        GamepadState {
            slot: self.slot & GAMEPAD_FLAG_SLOT_MASK,
            buttons: self.buttons,
            lx: Self::i16_to_f32_axis(self.lx),
            ly: Self::i16_to_f32_axis(self.ly),
            rx: Self::i16_to_f32_axis(self.rx),
            ry: Self::i16_to_f32_axis(self.ry),
            lt: self.lt,
            rt: self.rt,
        }
    }
}

/// Discriminator for compact discrete edge entries inside `0x1B` [`InputBundleDatagram`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEdgeKind {
    PointerButton = 1,
    Key = 2,
    Scroll = 3,
    GamepadEdge = 4,
}

impl TryFrom<u8> for InputEdgeKind {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::PointerButton),
            2 => Ok(Self::Key),
            3 => Ok(Self::Scroll),
            4 => Ok(Self::GamepadEdge),
            _ => Err(ProtocolError::InvalidDatagram(
                "unknown input bundle edge kind",
            )),
        }
    }
}

/// Compact discrete input edge payload carried inside `0x1B` [`InputBundleDatagram`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEdgePayload {
    /// 10-byte payload (`15 B` total edge): `[button:u8, flags:u8, x_norm:f32, y_norm:f32]`.
    PointerButton {
        button: MouseButton,
        down: bool,
        use_current_pos: bool,
        x_norm: f32,
        y_norm: f32,
    },
    /// 7-byte payload (`12 B` total edge): `[mac_keycode:u16, modifiers:u32, down:u8]`.
    Key {
        mac_keycode: u16,
        modifiers: u32,
        down: bool,
    },
    /// 17-byte payload (`22 B` total edge): `[phase:u8, x_norm:f32, y_norm:f32, dx:f32, dy:f32]`.
    Scroll {
        x_norm: f32,
        y_norm: f32,
        dx: f32,
        dy: f32,
        phase: ScrollPhase,
    },
    /// 6-byte payload (`11 B` total edge): `[slot:u8, buttons:u16, lt:u8, rt:u8, flags:u8]`.
    GamepadEdge {
        slot: u8,
        buttons: u16,
        lt: u8,
        rt: u8,
        neutral_reset: bool,
    },
}

impl InputEdgePayload {
    pub fn kind(&self) -> InputEdgeKind {
        match self {
            Self::PointerButton { .. } => InputEdgeKind::PointerButton,
            Self::Key { .. } => InputEdgeKind::Key,
            Self::Scroll { .. } => InputEdgeKind::Scroll,
            Self::GamepadEdge { .. } => InputEdgeKind::GamepadEdge,
        }
    }

    pub fn payload_wire_len(&self) -> usize {
        match self {
            Self::PointerButton { .. } => 10,
            Self::Key { .. } => 7,
            Self::Scroll { .. } => 17,
            Self::GamepadEdge { .. } => 6,
        }
    }
}

/// Monotonically sequenced discrete input edge replicated across 2-3 consecutive `0x1B`
/// [`InputBundleDatagram`]s to eliminate 5G click/key/gamepad stalls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputBundleEdge {
    pub edge_seq: u32,
    pub payload: InputEdgePayload,
}

impl InputBundleEdge {
    /// Fixed 5-byte edge prefix: `[edge_seq:u32, edge_kind:u8]`.
    pub const PREFIX_WIRE_LEN: usize = 5;

    pub fn wire_len(&self) -> usize {
        Self::PREFIX_WIRE_LEN + self.payload.payload_wire_len()
    }
}

fn mouse_button_to_u8(btn: MouseButton) -> u8 {
    match btn {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

fn mouse_button_from_u8(v: u8) -> Result<MouseButton, ProtocolError> {
    match v {
        0 => Ok(MouseButton::Left),
        1 => Ok(MouseButton::Right),
        2 => Ok(MouseButton::Middle),
        _ => Err(ProtocolError::InvalidDatagram(
            "invalid mouse button in input bundle",
        )),
    }
}

fn scroll_phase_to_u8(phase: ScrollPhase) -> u8 {
    match phase {
        ScrollPhase::Began => 0,
        ScrollPhase::Changed => 1,
        ScrollPhase::Ended => 2,
        ScrollPhase::Momentum => 3,
    }
}

fn scroll_phase_from_u8(v: u8) -> Result<ScrollPhase, ProtocolError> {
    match v {
        0 => Ok(ScrollPhase::Began),
        1 => Ok(ScrollPhase::Changed),
        2 => Ok(ScrollPhase::Ended),
        3 => Ok(ScrollPhase::Momentum),
        _ => Err(ProtocolError::InvalidDatagram(
            "invalid scroll phase in input bundle",
        )),
    }
}

/// Compact Client -> Host `0x1B InputBundle` QUIC datagram combining latest pointer/button/gamepad
/// state snapshots with `K <= 6` monotonically sequenced discrete edges (typically `36..64 B` on
/// the wire, strictly capped at `<= RTC_MAX_DATAGRAM_BYTES = 1080 B`).
///
/// Big-endian wire layout:
/// - Fixed header (`10 B`): `[0x1B, flags:u8, bundle_seq:u32, ack_feedback_seq:u16,
///   button_mask:u8, edge_count:u8 (0..=6)]`
/// - Optional `InputBundlePointerState` (`18 B`, when `flags & 0x01 != 0`)
/// - Optional `InputBundleGamepadState` (`13 B`, when `flags & 0x02 != 0`)
/// - Repeated `edge_count` times: `[edge_seq:u32, edge_kind:u8, kind-specific compact payload]`
#[derive(Debug, Clone, PartialEq)]
pub struct InputBundleDatagram {
    pub bundle_seq: u32,
    pub ack_feedback_seq: u16,
    pub button_mask: u8,
    pub pointer_raw_relative: bool,
    pub pointer_state: Option<InputBundlePointerState>,
    pub gamepad_state: Option<InputBundleGamepadState>,
    pub edges: Vec<InputBundleEdge>,
}

impl InputBundleDatagram {
    pub const FIXED_HEADER_LEN: usize = 10;

    pub fn wire_len(&self) -> usize {
        let mut total = Self::FIXED_HEADER_LEN;
        if self.pointer_state.is_some() {
            total += InputBundlePointerState::WIRE_LEN;
        }
        if self.gamepad_state.is_some() {
            total += InputBundleGamepadState::WIRE_LEN;
        }
        for edge in &self.edges {
            total = total.saturating_add(edge.wire_len());
        }
        total
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.pointer_raw_relative && self.pointer_state.is_none() {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle raw_relative flag requires pointer_state",
            ));
        }
        if let Some(gp) = self.gamepad_state
            && gp.slot >= GAMEPAD_MAX_SLOTS
        {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle gamepad slot out of bounds",
            ));
        }
        if self.edges.len() > INPUT_BUNDLE_MAX_EDGES {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle edge_count exceeds max 6",
            ));
        }
        for edge in &self.edges {
            if let InputEdgePayload::GamepadEdge { slot, .. } = edge.payload
                && slot >= GAMEPAD_MAX_SLOTS
            {
                return Err(ProtocolError::InvalidDatagram(
                    "input bundle gamepad edge slot out of bounds",
                ));
            }
        }
        if self.wire_len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle datagram exceeds 1080B wire cap",
            ));
        }
        Ok(())
    }

    pub fn encode(&self, dst: &mut BytesMut) -> Result<(), ProtocolError> {
        self.validate()?;
        let total = self.wire_len();
        dst.reserve(total);
        let mut flags = 0u8;
        if self.pointer_state.is_some() {
            flags |= INPUT_BUNDLE_FLAG_POINTER_STATE;
            if self.pointer_raw_relative {
                flags |= INPUT_BUNDLE_FLAG_POINTER_RAW_RELATIVE;
            }
        }
        if self.gamepad_state.is_some() {
            flags |= INPUT_BUNDLE_FLAG_GAMEPAD_STATE;
        }
        dst.put_u8(DatagramKind::InputBundle as u8);
        dst.put_u8(flags);
        dst.put_u32(self.bundle_seq);
        dst.put_u16(self.ack_feedback_seq);
        dst.put_u8(self.button_mask);
        dst.put_u8(self.edges.len() as u8);

        if let Some(p) = self.pointer_state {
            dst.put_f32(p.x_norm);
            dst.put_f32(p.y_norm);
            dst.put_f32(p.cum_dx);
            dst.put_f32(p.cum_dy);
            dst.put_u16(p.input_seq);
        }
        if let Some(gp) = self.gamepad_state {
            dst.put_u8(gp.slot);
            dst.put_u16(gp.buttons);
            dst.put_i16(gp.lx);
            dst.put_i16(gp.ly);
            dst.put_i16(gp.rx);
            dst.put_i16(gp.ry);
            dst.put_u8(gp.lt);
            dst.put_u8(gp.rt);
        }
        for edge in &self.edges {
            dst.put_u32(edge.edge_seq);
            dst.put_u8(edge.payload.kind() as u8);
            match edge.payload {
                InputEdgePayload::PointerButton {
                    button,
                    down,
                    use_current_pos,
                    x_norm,
                    y_norm,
                } => {
                    let mut bflags = 0u8;
                    if down {
                        bflags |= INPUT_EDGE_BTN_FLAG_DOWN;
                    }
                    if use_current_pos {
                        bflags |= INPUT_EDGE_BTN_FLAG_USE_CURRENT_POS;
                    }
                    dst.put_u8(mouse_button_to_u8(button));
                    dst.put_u8(bflags);
                    dst.put_f32(x_norm);
                    dst.put_f32(y_norm);
                }
                InputEdgePayload::Key {
                    mac_keycode,
                    modifiers,
                    down,
                } => {
                    dst.put_u16(mac_keycode);
                    dst.put_u32(modifiers);
                    dst.put_u8(u8::from(down));
                }
                InputEdgePayload::Scroll {
                    x_norm,
                    y_norm,
                    dx,
                    dy,
                    phase,
                } => {
                    dst.put_u8(scroll_phase_to_u8(phase));
                    dst.put_f32(x_norm);
                    dst.put_f32(y_norm);
                    dst.put_f32(dx);
                    dst.put_f32(dy);
                }
                InputEdgePayload::GamepadEdge {
                    slot,
                    buttons,
                    lt,
                    rt,
                    neutral_reset,
                } => {
                    dst.put_u8(slot);
                    dst.put_u16(buttons);
                    dst.put_u8(lt);
                    dst.put_u8(rt);
                    dst.put_u8(if neutral_reset {
                        INPUT_EDGE_GAMEPAD_FLAG_NEUTRAL_RESET
                    } else {
                        0
                    });
                }
            }
        }
        Ok(())
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::FIXED_HEADER_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::FIXED_HEADER_LEN,
                actual: src.len(),
            });
        }
        if src.len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle datagram exceeds 1080B wire cap",
            ));
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::InputBundle {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let mut cur = &src[1..];
        let flags = cur.get_u8();
        if (flags & !INPUT_BUNDLE_FLAGS_MASK) != 0 {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle has reserved flag bits set",
            ));
        }
        let bundle_seq = cur.get_u32();
        let ack_feedback_seq = cur.get_u16();
        let button_mask = cur.get_u8();
        let edge_count = usize::from(cur.get_u8());
        if edge_count > INPUT_BUNDLE_MAX_EDGES {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle edge_count exceeds max 6",
            ));
        }
        let has_pointer = (flags & INPUT_BUNDLE_FLAG_POINTER_STATE) != 0;
        let has_gamepad = (flags & INPUT_BUNDLE_FLAG_GAMEPAD_STATE) != 0;
        let pointer_raw_relative = (flags & INPUT_BUNDLE_FLAG_POINTER_RAW_RELATIVE) != 0;
        if pointer_raw_relative && !has_pointer {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle raw_relative flag requires pointer_state",
            ));
        }

        let pointer_state = if has_pointer {
            if cur.len() < InputBundlePointerState::WIRE_LEN {
                return Err(ProtocolError::InvalidDatagram(
                    "input bundle truncated in pointer_state",
                ));
            }
            Some(InputBundlePointerState {
                x_norm: cur.get_f32(),
                y_norm: cur.get_f32(),
                cum_dx: cur.get_f32(),
                cum_dy: cur.get_f32(),
                input_seq: cur.get_u16(),
            })
        } else {
            None
        };

        let gamepad_state = if has_gamepad {
            if cur.len() < InputBundleGamepadState::WIRE_LEN {
                return Err(ProtocolError::InvalidDatagram(
                    "input bundle truncated in gamepad_state",
                ));
            }
            let slot = cur.get_u8();
            if slot >= GAMEPAD_MAX_SLOTS {
                return Err(ProtocolError::InvalidDatagram(
                    "input bundle gamepad slot out of bounds",
                ));
            }
            Some(InputBundleGamepadState {
                slot,
                buttons: cur.get_u16(),
                lx: cur.get_i16(),
                ly: cur.get_i16(),
                rx: cur.get_i16(),
                ry: cur.get_i16(),
                lt: cur.get_u8(),
                rt: cur.get_u8(),
            })
        } else {
            None
        };

        let mut edges = Vec::with_capacity(edge_count);
        for _ in 0..edge_count {
            if cur.len() < InputBundleEdge::PREFIX_WIRE_LEN {
                return Err(ProtocolError::InvalidDatagram(
                    "input bundle truncated in edge prefix",
                ));
            }
            let edge_seq = cur.get_u32();
            let kind = InputEdgeKind::try_from(cur.get_u8())?;
            let payload = match kind {
                InputEdgeKind::PointerButton => {
                    if cur.len() < 10 {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle truncated in PointerButton edge",
                        ));
                    }
                    let button = mouse_button_from_u8(cur.get_u8())?;
                    let bflags = cur.get_u8();
                    if (bflags & !INPUT_EDGE_BTN_FLAGS_MASK) != 0 {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle PointerButton has reserved flag bits",
                        ));
                    }
                    InputEdgePayload::PointerButton {
                        button,
                        down: (bflags & INPUT_EDGE_BTN_FLAG_DOWN) != 0,
                        use_current_pos: (bflags & INPUT_EDGE_BTN_FLAG_USE_CURRENT_POS) != 0,
                        x_norm: cur.get_f32(),
                        y_norm: cur.get_f32(),
                    }
                }
                InputEdgeKind::Key => {
                    if cur.len() < 7 {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle truncated in Key edge",
                        ));
                    }
                    let mac_keycode = cur.get_u16();
                    let modifiers = cur.get_u32();
                    let down_raw = cur.get_u8();
                    if down_raw > 1 {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle Key edge down byte must be 0 or 1",
                        ));
                    }
                    InputEdgePayload::Key {
                        mac_keycode,
                        modifiers,
                        down: down_raw != 0,
                    }
                }
                InputEdgeKind::Scroll => {
                    if cur.len() < 17 {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle truncated in Scroll edge",
                        ));
                    }
                    let phase = scroll_phase_from_u8(cur.get_u8())?;
                    InputEdgePayload::Scroll {
                        x_norm: cur.get_f32(),
                        y_norm: cur.get_f32(),
                        dx: cur.get_f32(),
                        dy: cur.get_f32(),
                        phase,
                    }
                }
                InputEdgeKind::GamepadEdge => {
                    if cur.len() < 6 {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle truncated in GamepadEdge",
                        ));
                    }
                    let slot = cur.get_u8();
                    if slot >= GAMEPAD_MAX_SLOTS {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle gamepad edge slot out of bounds",
                        ));
                    }
                    let buttons = cur.get_u16();
                    let lt = cur.get_u8();
                    let rt = cur.get_u8();
                    let gflags = cur.get_u8();
                    if (gflags & !INPUT_EDGE_GAMEPAD_FLAG_NEUTRAL_RESET) != 0 {
                        return Err(ProtocolError::InvalidDatagram(
                            "input bundle GamepadEdge has reserved flag bits",
                        ));
                    }
                    InputEdgePayload::GamepadEdge {
                        slot,
                        buttons,
                        lt,
                        rt,
                        neutral_reset: (gflags & INPUT_EDGE_GAMEPAD_FLAG_NEUTRAL_RESET) != 0,
                    }
                }
            };
            edges.push(InputBundleEdge { edge_seq, payload });
        }

        if !cur.is_empty() {
            return Err(ProtocolError::InvalidDatagram(
                "input bundle has trailing bytes",
            ));
        }

        Ok(Self {
            bundle_seq,
            ack_feedback_seq,
            button_mask,
            pointer_raw_relative,
            pointer_state,
            gamepad_state,
            edges,
        })
    }
}

/// `InputAckDatagram` flags bit 0: carries optional dual-motor gamepad rumble command.
pub const INPUT_ACK_FLAG_HAS_RUMBLE: u8 = 0x01;
/// `InputAckDatagram` flags bit 1: `echo_seq` carries a valid client echo sequence.
pub const INPUT_ACK_FLAG_HAS_ECHO_SEQ: u8 = 0x02;
const INPUT_ACK_FLAGS_MASK: u8 = INPUT_ACK_FLAG_HAS_RUMBLE | INPUT_ACK_FLAG_HAS_ECHO_SEQ;

/// Compact dual-motor gamepad rumble command optionally piggybacked on `0x1C` [`InputAckDatagram`]
/// so haptic feedback escapes Stream 0 head-of-line blocking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputAckRumble {
    pub slot: u8,
    pub low_freq: u8,
    pub high_freq: u8,
    pub duration_ms: u16,
}

/// Fixed 16-byte Host -> Client `0x1C InputAck` datagram acknowledging applied `0x1B InputBundle`
/// edges and optionally piggybacking a dual-motor gamepad rumble command off Stream 0.
///
/// Big-endian 16-byte wire layout:
/// `[0x1C, flags:u8, ack_edge_seq:u32, echo_seq:u16, selective_ack_bitmap:u16,
///   rumble_slot:u8, rumble_low_freq:u8, rumble_high_freq:u8, rumble_duration_ms:u16, reserved:u8]`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputAckDatagram {
    pub ack_edge_seq: u32,
    pub selective_ack_bitmap: u16,
    pub echo_seq: u16,
    pub rumble: Option<InputAckRumble>,
}

impl InputAckDatagram {
    pub const WIRE_LEN: usize = 16;

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if let Some(r) = self.rumble
            && r.slot >= GAMEPAD_MAX_SLOTS
        {
            return Err(ProtocolError::InvalidDatagram(
                "input ack rumble slot out of bounds",
            ));
        }
        Ok(())
    }

    pub fn encode(&self, dst: &mut [u8; Self::WIRE_LEN]) -> Result<(), ProtocolError> {
        self.validate()?;
        let mut flags = 0u8;
        if self.rumble.is_some() {
            flags |= INPUT_ACK_FLAG_HAS_RUMBLE;
        }
        if self.echo_seq != 0 {
            flags |= INPUT_ACK_FLAG_HAS_ECHO_SEQ;
        }
        dst[0] = DatagramKind::InputAck as u8;
        dst[1] = flags;
        dst[2..6].copy_from_slice(&self.ack_edge_seq.to_be_bytes());
        dst[6..8].copy_from_slice(&self.echo_seq.to_be_bytes());
        dst[8..10].copy_from_slice(&self.selective_ack_bitmap.to_be_bytes());
        if let Some(r) = self.rumble {
            dst[10] = r.slot;
            dst[11] = r.low_freq;
            dst[12] = r.high_freq;
            dst[13..15].copy_from_slice(&r.duration_ms.to_be_bytes());
        } else {
            dst[10..15].fill(0);
        }
        dst[15] = 0; // reserved
        Ok(())
    }

    pub fn decode(src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        if src.len() != Self::WIRE_LEN || src.len() > RTC_MAX_DATAGRAM_BYTES {
            return Err(ProtocolError::InvalidDatagram(
                "input ack datagram must be exactly 16 bytes",
            ));
        }
        if DatagramKind::try_from(src[0])? != DatagramKind::InputAck {
            return Err(ProtocolError::UnknownDatagramKind(src[0]));
        }
        let flags = src[1];
        if (flags & !INPUT_ACK_FLAGS_MASK) != 0 {
            return Err(ProtocolError::InvalidDatagram(
                "input ack datagram has reserved flag bits set",
            ));
        }
        if src[15] != 0 {
            return Err(ProtocolError::InvalidDatagram(
                "input ack datagram reserved byte must be zero",
            ));
        }
        let ack_edge_seq = u32::from_be_bytes([src[2], src[3], src[4], src[5]]);
        let raw_echo_seq = u16::from_be_bytes([src[6], src[7]]);
        let echo_seq = if (flags & INPUT_ACK_FLAG_HAS_ECHO_SEQ) != 0 {
            if raw_echo_seq == 0 {
                return Err(ProtocolError::InvalidDatagram(
                    "input ack HAS_ECHO_SEQ flag requires non-zero echo_seq",
                ));
            }
            raw_echo_seq
        } else {
            if raw_echo_seq != 0 {
                return Err(ProtocolError::InvalidDatagram(
                    "input ack echo_seq bytes must be zero without HAS_ECHO_SEQ",
                ));
            }
            0
        };
        let selective_ack_bitmap = u16::from_be_bytes([src[8], src[9]]);
        let rumble = if (flags & INPUT_ACK_FLAG_HAS_RUMBLE) != 0 {
            let slot = src[10];
            if slot >= GAMEPAD_MAX_SLOTS {
                return Err(ProtocolError::InvalidDatagram(
                    "input ack rumble slot out of bounds",
                ));
            }
            Some(InputAckRumble {
                slot,
                low_freq: src[11],
                high_freq: src[12],
                duration_ms: u16::from_be_bytes([src[13], src[14]]),
            })
        } else {
            if src[10..15] != [0, 0, 0, 0, 0] {
                return Err(ProtocolError::InvalidDatagram(
                    "input ack rumble bytes must be zero without HAS_RUMBLE",
                ));
            }
            None
        };
        Ok(Self {
            ack_edge_seq,
            selective_ack_bitmap,
            echo_seq,
            rumble,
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

/// Input events encoded inside `ControlMessage::Input` (`discriminant = 4`).
///
/// # WIRE-FREEZE GUARDRAIL (Postcard Stream 0)
/// `InputEvent` is serialized with **non-self-describing** `postcard` on Stream 0.
/// - NEVER add, remove, reorder, or change the type of any field on an existing variant.
/// - NEVER reorder or insert variants ahead of existing variants.
/// - Any future input schema extension MUST append a new trailing variant.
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

/// Descriptor of one selectable display target on the host (virtual display or physical monitor).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDisplayInfo {
    /// Stable target identifier used in `ControlMessage::DisplayTargetControl`:
    /// - `"virtual"` for the adaptive virtual display
    /// - `"primary"` for the host's physical primary display
    /// - `"physical:<id>"` for secondary physical displays
    pub id: String,
    /// Human-readable display label (e.g. "虚拟副屏", "Built-in Retina Display", "Display 1").
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub scale: u8,
    pub is_primary: bool,
    pub is_virtual: bool,
}

/// Downscaled preview thumbnail for one selectable host display (`display_id` matches `HostDisplayInfo.id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayThumbnailEntry {
    pub display_id: String,
    pub width: u16,
    pub height: u16,
    /// Base64-encoded compressed JPEG or PNG thumbnail bytes (decoded natively by Android & macOS).
    pub jpeg_base64: String,
}

/// Virtual gamepad emulation profile negotiated on Stream 0 control messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GamepadKind {
    #[default]
    Xbox360,
    DualShock4,
}

/// Single bounded accessibility node returned by `ControlMessage::AxTreeResponse`.
///
/// Security invariant: whenever `is_secure` is `true` (macOS `AXSecureTextField` /
/// `AXPasswordField` or Windows UIA `IsPassword`), the host MUST NOT read the control's
/// value/selected-text attribute and MUST emit `value: ""`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxElementNode {
    /// Snapshot-bound generation token formatted as `"s<8hex>:<index>"`.
    pub token: String,
    pub role: String,
    #[serde(default)]
    pub subrole: String,
    pub name: String,
    #[serde(default)]
    pub value: String,
    /// Normalized bounding box `[x, y, width, height]` in `[0.0, 1.0]` inside the target display/window.
    pub rect_norm: [f32; 4],
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub is_secure: bool,
}

/// Visual annotation primitive rendered by the Host in read-only Guide mode ("point without clicking").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideAnnotationKind {
    Highlight,
    Circle,
    Arrow,
    Label,
}

/// Single `norm1000` (`0..=1000`) read-only overlay annotation rendered on the Host's active display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuideAnnotation {
    pub kind: GuideAnnotationKind,
    pub x_1000: u16,
    pub y_1000: u16,
    #[serde(default)]
    pub w_1000: u16,
    #[serde(default)]
    pub h_1000: u16,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub ttl_ms: u32,
}

/// Rich cross-display window placement entry returned by `ControlMessage::WindowLocationsResponse` (`57`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowLocationEntry {
    pub window_id: u32,
    pub pid: u32,
    pub app_name: String,
    #[serde(default)]
    pub bundle_id: String,
    #[serde(default)]
    pub title: String,
    pub display_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub is_on_virtual_display: bool,
    #[serde(default)]
    pub moved_by_vela: bool,
    #[serde(default)]
    pub original_display_id: Option<String>,
    #[serde(default)]
    pub is_frontmost: bool,
}

/// Six-state desktop classification used by trailing `ControlMessage::DesktopStateV2` (`61`).
///
/// Never modifies the wire-frozen legacy `ControlMessage::ScreenLockState` (`24`) variant.
/// `PreLogon` (discriminant `5`) is emitted only when `ProtocolExtensionCapabilities.version >= 2`
/// (hosts fall back to `Locked` for `v1` peers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DesktopStateKind {
    #[default]
    Interactive,
    Locked,
    SecurePrompt,
    AccessDenied,
    Transitioning,
    /// Pre-logon / FileVault / reboot LoginWindow / Windows pre-signin desktop.
    /// Emitted only when `ProtocolExtensionCapabilities.version >= 2` (fallback to `Locked` for `v1`).
    PreLogon,
}

/// Immutable physical-pixel display geometry entry carried by trailing
/// `ControlMessage::DisplayGeometryV2` (`62`).
///
/// Never modifies the wire-frozen legacy `HostDisplayInfo` struct layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayGeometryEntryV2 {
    pub epoch: u64,
    pub stable_device_id: String,
    pub display_id: String,
    pub desktop_epoch: u64,
    /// `[left, top, width, height]` in physical desktop pixels (signed origin).
    pub monitor_rect_px: [i32; 4],
    /// `[left, top, width, height]` work area (`rcWork`) in physical pixels.
    pub work_area_px: [i32; 4],
    /// `[left, top, width, height]` full virtual desktop bounding rect in physical pixels.
    pub virtual_desktop_rect_px: [i32; 4],
    pub dpi_x: u32,
    pub dpi_y: u32,
    pub dpi_percent: u32,
    /// Display rotation in clockwise degrees (`0`, `90`, `180`, `270`).
    pub rotation: u16,
    /// `[left, top, width, height]` captured monitor rect in physical pixels.
    pub capture_rect_px: [i32; 4],
    pub encoded_width: u16,
    pub encoded_height: u16,
    /// `[x, y, width, height]` active content viewport inside the encoded frame.
    pub content_viewport_px: [i32; 4],
    pub is_primary: bool,
    pub is_virtual: bool,
}

fn default_true() -> bool {
    true
}

/// Reliable Stream 0 control-plane messages exchanged between Vela Host and Client.
///
/// # WIRE-FREEZE GUARDRAIL (Postcard Stream 0)
/// `ControlMessage` is serialized on Stream 0 with **non-self-describing** `postcard` framing.
/// `#[serde(default)]` ONLY applies to JSON bridges (`serde_json`) and has NO effect on postcard!
/// - **NEVER** add, remove, reorder, or change the type of any field on an existing variant
///   (including `Hello`, `DisplayChanged`, `HostCapabilities`, `ClientCapabilities`, etc.).
/// - **NEVER** reorder, delete, or insert variants before existing discriminants (`0..=46`).
/// - **ALL** future wire schema extensions MUST append a new trailing enum variant (e.g.
///   `HostCapabilitiesV2`, `ClientCapabilitiesV2`) at the end of this enum.
///
/// Legacy wire-recovery exception: `decode_control` preserves narrow fallback decoders strictly
/// for the three historically mutated variants (`Hello` 7-field v0.1, `DisplayChanged` 4-field
/// v0.1, `ClientCapabilities` 7-field v0.3) and rejects any trailing garbage bytes fail-closed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    /// Discriminant 0 — WIRE-FROZEN (do NOT add/remove/reorder fields; append a new variant instead).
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
        /// Optional one-time/host pairing token to enroll this client's cryptographic identity.
        #[serde(default)]
        pairing_token: Option<String>,
        /// Optional stable human/app client identifier recorded in the host's authorized store.
        #[serde(default)]
        client_id: Option<String>,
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
    /// Discriminant 3 — WIRE-FROZEN (do NOT add/remove/reorder fields; append a new variant instead).
    DisplayChanged {
        width: u16,
        height: u16,
        scale: u8,
        orientation: Orientation,
        /// Optional negotiated color primaries (e.g. "bt709", "display_p3", "bt2020").
        #[serde(default)]
        color_primaries: Option<String>,
        /// Optional negotiated transfer function (e.g. "srgb", "bt709", "pq", "hlg").
        #[serde(default)]
        color_transfer: Option<String>,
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
    /// Discriminant 25 — WIRE-FROZEN (do NOT add/remove/reorder fields; append a trailing `HostCapabilitiesV2` variant instead).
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
    // --- v0.3 trailing variants (MUST stay appended at tail for v0.1/v0.2 postcard compatibility) ---
    /// Discriminant 33 — WIRE-FROZEN (do NOT add/remove/reorder fields; append a trailing variant instead).
    /// Client -> Host: advertised display refresh, form factor, codec, cursor, stylus, mic, and HDR capabilities.
    ClientCapabilities {
        max_refresh_hz: u16,
        form_factor: String,
        display_placement: String,
        supports_hevc_10bit: bool,
        supports_hevc_444: bool,
        supports_client_cursor: bool,
        supports_stylus: bool,
        /// Whether this client supports streaming microphone audio (`0x08`) back to the host.
        #[serde(default)]
        supports_client_mic: bool,
        /// Preferred/supported color primaries (e.g. "bt709", "display_p3", "bt2020").
        #[serde(default)]
        color_primaries: Option<String>,
        /// Preferred/supported transfer function (e.g. "srgb", "bt709", "pq", "hlg").
        #[serde(default)]
        color_transfer: Option<String>,
    },
    /// Client -> Host: request virtual display placement relative to Mac main display.
    DisplayPlacementControl {
        placement: String,
    },
    /// Client -> Host: request target display/capture refresh rate in Hz (e.g. 60, 90, 120).
    RefreshRateControl {
        target_hz: u16,
    },
    /// Client -> Host: request video color/chroma quality mode (e.g. "sdr_420", "10bit_420", "444").
    VideoQualityControl {
        color_mode: String,
    },
    // --- v0.5 trailing variants (MUST stay appended at tail for v0.1..v0.3 postcard compatibility) ---
    /// Bidirectional: toggle Client -> Host virtual microphone streaming (`UniStreamKind::ClientAudioFrame = 0x08`).
    AudioMicControl {
        #[serde(default)]
        mic_enabled: bool,
    },
    // --- v0.6 trailing variants (MUST stay appended at tail for v0.1..v0.5 postcard compatibility) ---
    /// Host -> Client: advertises selectable display targets (adaptive virtual display + physical
    /// monitors) and the currently active target ID. Receiving this also signals v0.6 capability
    /// support for `DisplayTargetControl` and `VideoStreamControl`.
    HostDisplaysUpdate {
        displays: Vec<HostDisplayInfo>,
        active_display_id: String,
        #[serde(default)]
        virtual_supported: bool,
    },
    /// Client -> Host: switch active capture/input target between adaptive virtual display
    /// (`"virtual"`), physical primary display (`"primary"`), or a specific physical monitor
    /// (`"physical:<id>"`).
    DisplayTargetControl {
        target: String,
    },
    /// Client -> Host: pause or resume live video capture/encoding while keeping the encrypted
    /// QUIC session, keepalive, and display state alive for instant multi-host warm standby.
    VideoStreamControl {
        #[serde(default)]
        paused: bool,
    },
    /// Client -> Host: request downscaled preview thumbnails for all active host displays
    /// (used on-demand by the full-screen Quick Switcher preview carousel).
    DisplayThumbnailsRequest {
        max_width: u16,
        max_height: u16,
    },
    /// Host -> Client: downscaled preview thumbnails for selectable host displays.
    DisplayThumbnailsResponse {
        thumbnails: Vec<DisplayThumbnailEntry>,
    },
    // --- v0.7 trailing variants (MUST stay appended at tail for v0.1..v0.6 postcard compatibility) ---
    /// Discriminant 43 — Client -> Host: attach a virtual gamepad on `slot` (`0..4`).
    GamepadConnect {
        slot: u8,
        #[serde(default)]
        kind: GamepadKind,
        #[serde(default)]
        name: String,
    },
    /// Discriminant 44 — Client -> Host: detach the virtual gamepad on `slot` (`0..4`).
    GamepadDisconnect {
        slot: u8,
    },
    /// Discriminant 45 — Host -> Client: virtual gamepad attachment and driver readiness status.
    GamepadStatus {
        slot: u8,
        connected: bool,
        #[serde(default)]
        driver_ready: bool,
        #[serde(default)]
        kind: GamepadKind,
        #[serde(default)]
        message: String,
    },
    /// Discriminant 46 — Host -> Client: dual-motor vibration/rumble command for `slot` (`0..4`).
    GamepadRumble {
        slot: u8,
        large_motor: u8,
        small_motor: u8,
        #[serde(default)]
        duration_ms: u16,
    },
    // --- v0.8 trailing variants (MUST stay appended at tail for v0.1..v0.7 postcard compatibility) ---
    /// Discriminant 47 — Client -> Host: on-demand single-frame snapshot request (works even when
    /// live video capture is paused). Host replies on `UniStreamKind::StillFrame (0x02)` with
    /// `gop_id = SNAPSHOT_GOP_ID` (`u32::MAX`) and `frame_id = request_id`, or sends `AgentError`.
    SnapshotRequest {
        request_id: u32,
        #[serde(default)]
        display_id: Option<String>,
        #[serde(default)]
        window_id: Option<u32>,
        #[serde(default)]
        max_width: u16,
        format: StillFormat,
    },
    /// Discriminant 48 — Client -> Host: on-demand bounded sparse accessibility tree capture
    /// (enforces 80ms per-call timeout, depth/node caps, and zero-read on secure password fields).
    AxTreeRequest {
        request_id: u32,
        #[serde(default)]
        display_id: Option<String>,
        #[serde(default)]
        window_id: Option<u32>,
        #[serde(default)]
        max_depth: u8,
        #[serde(default)]
        max_nodes: u16,
    },
    /// Discriminant 49 — Host -> Client: bounded sparse accessibility tree with snapshot-bound tokens.
    AxTreeResponse {
        request_id: u32,
        generation: u32,
        #[serde(default)]
        window_id: Option<u32>,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        elapsed_ms: u16,
        #[serde(default)]
        elements: Vec<AxElementNode>,
    },
    /// Discriminant 50 — Client -> Host: execute a semantic accessibility action against a
    /// snapshot-bound `element_token` (`"s<8hex>:<index>"`) without stealing cursor/focus.
    AxActionRequest {
        request_id: u32,
        token: String,
        action: String,
        #[serde(default)]
        text: Option<String>,
    },
    /// Discriminant 51 — Host -> Client: structured execution result for `AxActionRequest`.
    AxActionResponse {
        request_id: u32,
        ok: bool,
        #[serde(default)]
        error_code: Option<String>,
        #[serde(default)]
        message: String,
        #[serde(default)]
        retryable: bool,
    },
    /// Discriminant 52 — Host -> Client: fail-fast structured error correlated by `request_id`
    /// (`0` when unsolicited, e.g. `TIER_DENIED` on write input).
    AgentError {
        request_id: u32,
        code: String,
        #[serde(default)]
        message: String,
        #[serde(default)]
        retryable: bool,
    },
    /// Discriminant 53 — Client -> Host: read-only visual guidance overlay ("Guide mode":
    /// draw click-through highlights/circles/arrows/labels in `norm1000` without injecting input).
    /// Allowed in `ObserveOnly`, `VirtualOnly`, and `FullControl` permission tiers.
    GuideOverlay {
        #[serde(default)]
        annotations: Vec<GuideAnnotation>,
        #[serde(default)]
        clear: bool,
    },
    /// Discriminant 54 — Client -> Host: mobile/remote Live Voice+Vision session control.
    LiveSessionControl {
        active: bool,
        #[serde(default)]
        provider: Option<String>,
        #[serde(default)]
        tts_model: Option<String>,
        #[serde(default)]
        control_mode: Option<String>,
        #[serde(default)]
        text_input: Option<String>,
        #[serde(default)]
        barge_in: bool,
        #[serde(default)]
        confirm_token: Option<String>,
        #[serde(default)]
        follow_agent_display: Option<bool>,
    },
    /// Discriminant 55 — Host -> Client: serialized `BridgeEvent` JSON emitted during Live sessions.
    LiveSessionEvent {
        event_json: String,
    },
    /// Discriminant 56 — Client -> Host: query rich cross-display window locations (optional app filter).
    WindowLocationsRequest {
        request_id: u32,
        #[serde(default)]
        app_filter: Option<String>,
    },
    /// Discriminant 57 — Host -> Client: cross-display window placement list correlated by `request_id`.
    WindowLocationsResponse {
        request_id: u32,
        #[serde(default)]
        windows: Vec<WindowLocationEntry>,
    },
    /// Discriminant 58 — Client -> Host: move a window to `"virtual"`, `"primary"`, or `"physical:<id>"`.
    MoveWindowToDisplay {
        request_id: u32,
        window_id: u32,
        target_display: String,
        #[serde(default = "default_true")]
        fit_to_display: bool,
    },
    /// Discriminant 59 — Bidirectional: advertises `vela-rtc` QUIC-Datagram media engine support
    /// and negotiated limits. Older v0.1..v0.8.0 peers never send this variant, so sessions remain
    /// on zero-tax QUIC Stream-per-Frame with full backward wire compatibility.
    RtcMediaCapabilities {
        version: u16,
        max_datagram_bytes: u16,
        fec_schemes: u8,
        #[serde(default = "default_true")]
        adaptive_enabled: bool,
    },
    /// Discriminant 60 — Host -> Client: advertises live host direct network endpoints (LAN IPv4,
    /// Tailscale IP, global unicast IPv6 addresses, and UDP port) for zero-config direct/IPv6
    /// roaming. Sent ONLY after peer advertises `RtcMediaCapabilities` (`0x09` or Stream-0 `59`)
    /// so legacy v0.1..v0.8.0 clients never encounter discriminant 60.
    HostDirectEndpoints {
        #[serde(default)]
        lan_ipv4: String,
        #[serde(default)]
        tailscale_ip: String,
        #[serde(default)]
        global_ipv6s: Vec<String>,
        port: u16,
    },
    // --- v0.9 trailing variants (MUST stay appended at tail for v0.1..v0.8 postcard compatibility) ---
    /// Discriminant 61 — Host -> Client: explicit 5-state desktop & epoch snapshot.
    /// Sent ONLY after the peer advertises `ProtocolExtensionCapabilities` (`63`) with
    /// `supports_desktop_state_v2 == true`; legacy clients continue receiving `ScreenLockState` (`24`).
    DesktopStateV2 {
        session_id: u32,
        desktop_epoch: u64,
        state: DesktopStateKind,
        #[serde(default)]
        desktop_name: String,
        #[serde(default)]
        can_capture_secure_desktop: bool,
        #[serde(default)]
        can_send_sas: bool,
        #[serde(default)]
        input_frozen: bool,
        #[serde(default)]
        suggested_username: String,
    },
    /// Discriminant 62 — Host -> Client: mixed-DPI physical-pixel display geometry snapshot.
    /// Sent ONLY after the peer advertises `ProtocolExtensionCapabilities` (`63`) with
    /// `supports_display_geometry_v2 == true`; legacy clients continue receiving `HostDisplaysUpdate` (`38`).
    DisplayGeometryV2 {
        #[serde(default)]
        displays: Vec<DisplayGeometryEntryV2>,
        #[serde(default)]
        active_stable_device_id: Option<String>,
        #[serde(default)]
        target_reselect_required: bool,
    },
    /// Discriminant 63 — Bidirectional: explicit capability negotiation for v0.9+ trailing
    /// protocol extensions (`DesktopStateV2`, `DisplayGeometryV2`, v3/v4 extensions, and
    /// `MediaCapabilitiesV2` when `version >= PROTOCOL_EXTENSION_VERSION_V5`). Older clients never
    /// send this variant, guaranteeing zero unsolicited trailing discriminants on legacy sessions.
    ProtocolExtensionCapabilities {
        version: u16,
        #[serde(default)]
        supports_desktop_state_v2: bool,
        #[serde(default)]
        supports_display_geometry_v2: bool,
    },
    /// Discriminant 64 — Client -> Host: encrypted credential/unlock submission over mTLS 1.3 QUIC
    /// Stream 0 (used for unified macOS loopback RFB & Windows Winlogon unlock). Never log `secret`.
    UnlockSessionRequest {
        request_id: u32,
        #[serde(default)]
        username: String,
        secret: String,
        #[serde(default)]
        auto_submit: bool,
    },
    /// Discriminant 65 — Host -> Client: authoritative unlock acceptance/rejection response.
    UnlockSessionResponse {
        request_id: u32,
        accepted: bool,
        #[serde(default)]
        error_code: Option<String>,
        #[serde(default)]
        message: String,
    },
    /// Discriminant 66 — Client -> Host: periodic compact client media pipeline telemetry.
    /// Sent ONLY when `ProtocolExtensionCapabilities.version >= PROTOCOL_EXTENSION_VERSION_V3` (`>= 3`).
    ClientMediaTelemetry {
        #[serde(default)]
        ndk_decoder_active: bool,
        #[serde(default)]
        ultra_low_latency_active: bool,
        #[serde(default)]
        feeder_queue_depth: u8,
        #[serde(default)]
        playout_delay_ms_x10: u16,
        #[serde(default)]
        decode_time_us_p95: u16,
        #[serde(default)]
        rendered_fps: u8,
        #[serde(default)]
        aaudio_direct_bound: bool,
        #[serde(default)]
        aaudio_exclusive: bool,
        #[serde(default)]
        aaudio_ring_ms_x10: u16,
        #[serde(default)]
        aaudio_underruns: u32,
        #[serde(default)]
        pointer_delta_dgram_sent: u32,
        #[serde(default)]
        pointer_delta_stream_sent: u32,
    },
    /// Discriminant 67 — Bidirectional: optional media/rendering capability & video color-range
    /// metadata. Sent ONLY after both peers negotiate `ProtocolExtensionCapabilities` (`63`) with
    /// `version >= PROTOCOL_EXTENSION_VERSION_V5` (`5`), keeping frozen postcard variants `0..=66`
    /// byte-for-byte compatible with v0.1..v0.8.7 GA peers.
    MediaCapabilitiesV2 {
        /// Client -> Host: whether the client renders unlocked-desktop StillFrame PNG overlays
        /// (`Some(false)` on Android NDK zero-GC SurfaceView; `None` / `Some(true)` preserves
        /// legacy unlocked-still overlays). Locked-screen Winlogon GDI preview stills remain
        /// permitted regardless of this flag.
        #[serde(default)]
        supports_unlocked_still_overlay: Option<bool>,
        /// Host -> Client: explicit encoded YCbCr color range (`Some("full")` for macOS
        /// VideoToolbox Full-Range; `Some("limited")` for Windows Media Foundation Studio-Range;
        /// `None` preserves legacy peer heuristic).
        #[serde(default)]
        color_range: Option<String>,
        /// Bidirectional bitflags (`MEDIA_CAP_AUDIO_DATAGRAM_V1`, `MEDIA_CAP_INPUT_BUNDLE_V1`,
        /// `MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1`) enabling zero-HOL datagram/offload upgrades.
        #[serde(default)]
        media_flags: u32,
    },
}

pub const MAX_CONTROL_MSG_BYTES: usize = 2 * 1024 * 1024;
const CONTROL_ENCODE_INITIAL_CAP: usize = 64;

/// Single-allocation `postcard` serializer writing directly into a length-prefixed `BytesMut`
/// (eliminates intermediate `postcard::to_allocvec` heap allocation + copy while aborting early
/// if serialized payload size exceeds `MAX_CONTROL_MSG_BYTES`).
struct BytesMutControlFlavor<'a> {
    buf: BytesMut,
    max_payload: usize,
    overflow_len: &'a mut usize,
}

impl postcard::ser_flavors::Flavor for BytesMutControlFlavor<'_> {
    type Output = BytesMut;

    #[inline]
    fn try_push(&mut self, data: u8) -> postcard::Result<()> {
        let next_len = (self.buf.len() - 4).saturating_add(1);
        if next_len > self.max_payload {
            *self.overflow_len = next_len;
            return Err(postcard::Error::SerializeBufferFull);
        }
        self.buf.put_u8(data);
        Ok(())
    }

    #[inline]
    fn try_extend(&mut self, data: &[u8]) -> postcard::Result<()> {
        let next_len = (self.buf.len() - 4).saturating_add(data.len());
        if next_len > self.max_payload {
            *self.overflow_len = next_len;
            return Err(postcard::Error::SerializeBufferFull);
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    #[inline]
    fn finalize(self) -> postcard::Result<Self::Output> {
        Ok(self.buf)
    }
}

pub fn encode_control(msg: &ControlMessage) -> Result<Bytes, ProtocolError> {
    let mut buf = BytesMut::with_capacity(CONTROL_ENCODE_INITIAL_CAP);
    buf.put_u32(0); // 4-byte big-endian length prefix placeholder
    let mut overflow_len = 0usize;
    let flavor = BytesMutControlFlavor {
        buf,
        max_payload: MAX_CONTROL_MSG_BYTES,
        overflow_len: &mut overflow_len,
    };
    let mut buf = match postcard::serialize_with_flavor(msg, flavor) {
        Ok(b) => b,
        Err(postcard::Error::SerializeBufferFull) if overflow_len > MAX_CONTROL_MSG_BYTES => {
            return Err(ProtocolError::MessageTooLarge(overflow_len));
        }
        Err(err) => return Err(ProtocolError::Postcard(err)),
    };
    let payload_len = buf.len() - 4;
    if payload_len > MAX_CONTROL_MSG_BYTES {
        return Err(ProtocolError::MessageTooLarge(payload_len));
    }
    buf[0..4].copy_from_slice(&(payload_len as u32).to_be_bytes());
    Ok(buf.freeze())
}

/// Fallback postcard decoder strictly for historically shipped v0.1/v0.3 wire frames whose
/// enum variants later gained trailing `#[serde(default)]` fields (`Hello`, `DisplayChanged`,
/// `ClientCapabilities`). Asserts `remaining.is_empty()` so truncated v0.6 frames or trailing
/// garbage ALWAYS fail closed.
fn decode_legacy_control(payload: &[u8]) -> Option<ControlMessage> {
    let (discriminant, body) = postcard::take_from_bytes::<u32>(payload).ok()?;
    match discriminant {
        // Discriminant 0: v0.1 7-field Hello (prior to pairing_token & client_id).
        0 => {
            #[derive(Deserialize)]
            struct LegacyHelloV01 {
                protocol_version: u16,
                client_name: String,
                width: u16,
                height: u16,
                scale: u8,
                orientation: Orientation,
                prefer_codec: VideoCodec,
            }
            let (legacy, remaining) = postcard::take_from_bytes::<LegacyHelloV01>(body).ok()?;
            if !remaining.is_empty() {
                return None;
            }
            Some(ControlMessage::Hello {
                protocol_version: legacy.protocol_version,
                client_name: legacy.client_name,
                width: legacy.width,
                height: legacy.height,
                scale: legacy.scale,
                orientation: legacy.orientation,
                prefer_codec: legacy.prefer_codec,
                pairing_token: None,
                client_id: None,
            })
        }
        // Discriminant 3: v0.1 4-field DisplayChanged (prior to color_primaries & color_transfer).
        3 => {
            #[derive(Deserialize)]
            struct LegacyDisplayChangedV01 {
                width: u16,
                height: u16,
                scale: u8,
                orientation: Orientation,
            }
            let (legacy, remaining) =
                postcard::take_from_bytes::<LegacyDisplayChangedV01>(body).ok()?;
            if !remaining.is_empty() {
                return None;
            }
            Some(ControlMessage::DisplayChanged {
                width: legacy.width,
                height: legacy.height,
                scale: legacy.scale,
                orientation: legacy.orientation,
                color_primaries: None,
                color_transfer: None,
            })
        }
        // Discriminant 33: v0.3 7-field ClientCapabilities (prior to v0.5 mic/color fields).
        33 => {
            #[derive(Deserialize)]
            struct LegacyClientCapabilitiesV03 {
                max_refresh_hz: u16,
                form_factor: String,
                display_placement: String,
                supports_hevc_10bit: bool,
                supports_hevc_444: bool,
                supports_client_cursor: bool,
                supports_stylus: bool,
            }
            let (legacy, remaining) =
                postcard::take_from_bytes::<LegacyClientCapabilitiesV03>(body).ok()?;
            if !remaining.is_empty() {
                return None;
            }
            Some(ControlMessage::ClientCapabilities {
                max_refresh_hz: legacy.max_refresh_hz,
                form_factor: legacy.form_factor,
                display_placement: legacy.display_placement,
                supports_hevc_10bit: legacy.supports_hevc_10bit,
                supports_hevc_444: legacy.supports_hevc_444,
                supports_client_cursor: legacy.supports_client_cursor,
                supports_stylus: legacy.supports_stylus,
                supports_client_mic: false,
                color_primaries: None,
                color_transfer: None,
            })
        }
        _ => None,
    }
}

pub fn decode_control(payload: &[u8]) -> Result<ControlMessage, ProtocolError> {
    if payload.len() > MAX_CONTROL_MSG_BYTES {
        return Err(ProtocolError::MessageTooLarge(payload.len()));
    }
    match postcard::take_from_bytes(payload) {
        Ok((msg, [])) => Ok(msg),
        Ok(_) => Err(ProtocolError::Postcard(
            postcard::Error::DeserializeBadEncoding,
        )),
        Err(postcard::Error::DeserializeUnexpectedEnd) => decode_legacy_control(payload).ok_or(
            ProtocolError::Postcard(postcard::Error::DeserializeUnexpectedEnd),
        ),
        Err(err) => Err(ProtocolError::Postcard(err)),
    }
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
                pairing_token: None,
                client_id: None,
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

    #[test]
    fn legacy_v01_and_v03_postcard_recovery_and_trailing_garbage_rejection() {
        #[derive(Serialize)]
        struct LegacyHelloV01<'a> {
            protocol_version: u16,
            client_name: &'a str,
            width: u16,
            height: u16,
            scale: u8,
            orientation: Orientation,
            prefer_codec: VideoCodec,
        }
        #[derive(Serialize)]
        struct LegacyDisplayChangedV01 {
            width: u16,
            height: u16,
            scale: u8,
            orientation: Orientation,
        }
        #[derive(Serialize)]
        struct LegacyClientCapabilitiesV03<'a> {
            max_refresh_hz: u16,
            form_factor: &'a str,
            display_placement: &'a str,
            supports_hevc_10bit: bool,
            supports_hevc_444: bool,
            supports_client_cursor: bool,
            supports_stylus: bool,
        }

        // 1. Legacy v0.1 7-field Hello (discriminant 0)
        let mut legacy_hello = vec![0u8];
        legacy_hello.extend_from_slice(
            &postcard::to_allocvec(&LegacyHelloV01 {
                protocol_version: PROTOCOL_VERSION,
                client_name: "Pixel 9",
                width: 1280,
                height: 2856,
                scale: 2,
                orientation: Orientation::Portrait,
                prefer_codec: VideoCodec::Hevc,
            })
            .unwrap(),
        );
        let expected_hello = ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "Pixel 9".into(),
            width: 1280,
            height: 2856,
            scale: 2,
            orientation: Orientation::Portrait,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: None,
            client_id: None,
        };
        assert_eq!(decode_control(&legacy_hello).unwrap(), expected_hello);

        // 2. Legacy v0.1 4-field DisplayChanged (discriminant 3)
        let mut legacy_dc = vec![3u8];
        legacy_dc.extend_from_slice(
            &postcard::to_allocvec(&LegacyDisplayChangedV01 {
                width: 2800,
                height: 1752,
                scale: 2,
                orientation: Orientation::Landscape,
            })
            .unwrap(),
        );
        let expected_dc = ControlMessage::DisplayChanged {
            width: 2800,
            height: 1752,
            scale: 2,
            orientation: Orientation::Landscape,
            color_primaries: None,
            color_transfer: None,
        };
        assert_eq!(decode_control(&legacy_dc).unwrap(), expected_dc);

        // 3. Legacy v0.3 7-field ClientCapabilities (discriminant 33)
        let mut legacy_caps = vec![33u8];
        legacy_caps.extend_from_slice(
            &postcard::to_allocvec(&LegacyClientCapabilitiesV03 {
                max_refresh_hz: 120,
                form_factor: "tablet",
                display_placement: "right",
                supports_hevc_10bit: true,
                supports_hevc_444: false,
                supports_client_cursor: true,
                supports_stylus: true,
            })
            .unwrap(),
        );
        let expected_caps = ControlMessage::ClientCapabilities {
            max_refresh_hz: 120,
            form_factor: "tablet".into(),
            display_placement: "right".into(),
            supports_hevc_10bit: true,
            supports_hevc_444: false,
            supports_client_cursor: true,
            supports_stylus: true,
            supports_client_mic: false,
            color_primaries: None,
            color_transfer: None,
        };
        assert_eq!(decode_control(&legacy_caps).unwrap(), expected_caps);

        // 4. Trailing garbage & partial v0.6 frames MUST fail closed
        for base in [&legacy_hello, &legacy_dc, &legacy_caps] {
            for suffix in [
                &[0x00u8][..],
                &[0x01][..],
                &[0xFF][..],
                &[0xDE, 0xAD][..],
                &[0x00, 0x00, 0x00, 0xFF][..],
            ] {
                let mut mutated = base.clone();
                mutated.extend_from_slice(suffix);
                assert!(
                    decode_control(&mutated).is_err(),
                    "trailing garbage {suffix:02x?} must fail closed on discriminant {}",
                    base[0]
                );
            }
            // Truncated legacy payload must also fail closed
            assert!(decode_control(&base[..base.len() - 1]).is_err());
        }

        // 5. Current v0.6 frame with trailing garbage must also fail closed
        let mut current_with_garbage = encode_control(&expected_hello).unwrap()[4..].to_vec();
        current_with_garbage.push(0xAA);
        assert!(decode_control(&current_with_garbage).is_err());
    }

    #[test]
    fn video_flags_ten_bit_and_chroma_444_roundtrip() {
        let hdr = VideoFrameHeader {
            gop_id: 12,
            frame_id: 1,
            pts_us: 99_000,
            width: 2800,
            height: 1752,
            codec: VideoCodec::Hevc,
            flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_TEN_BIT | VIDEO_FLAG_CHROMA_444,
        };
        let mut buf = BytesMut::new();
        hdr.encode(&mut buf);
        let decoded = VideoFrameHeader::decode_body(&buf[1..]).unwrap();
        assert_eq!(decoded, hdr);
        assert!(decoded.is_keyframe());
        assert!(!decoded.is_disposable());
        assert!(decoded.is_ten_bit());
        assert!(decoded.is_chroma_444());
        assert_eq!(VIDEO_FLAG_TEN_BIT, 0x04);
        assert_eq!(VIDEO_FLAG_CHROMA_444, 0x08);
    }

    #[test]
    fn fast_input_packet_roundtrip_and_errors() {
        assert_eq!(
            UniStreamKind::try_from(0x05).unwrap(),
            UniStreamKind::FastInput
        );
        for op in [
            FastInputOp::PointerMove,
            FastInputOp::PointerDelta,
            FastInputOp::Scroll,
            FastInputOp::Stylus,
            FastInputOp::GamepadState,
        ] {
            let pkt = FastInputPacket {
                op: op as u8,
                flags: 0x03,
                aux: 0x1234,
                f0: 0.425,
                f1: -12.75,
                f2: 0.85,
                f3: 15.0,
                f4: -30.5,
            };
            let mut wire = [0u8; FastInputPacket::WIRE_LEN];
            pkt.encode(&mut wire);
            assert_eq!(wire.len(), 24);
            let decoded = FastInputPacket::decode(&wire).unwrap();
            assert_eq!(decoded, pkt);
            assert_eq!(decoded.op_kind().unwrap(), op);
        }

        let bad = [99u8; FastInputPacket::WIRE_LEN];
        assert!(matches!(
            FastInputPacket::decode(&bad),
            Err(ProtocolError::UnknownFastInputOp(99))
        ));
    }

    #[test]
    fn cursor_update_header_roundtrip_and_errors() {
        assert_eq!(
            UniStreamKind::try_from(0x06).unwrap(),
            UniStreamKind::CursorUpdate
        );
        let with_img = CursorUpdateHeader {
            visible: true,
            hot_x: 4,
            hot_y: 6,
            width: 32,
            height: 32,
            x_norm: 0.25,
            y_norm: 0.75,
            shape_hash: 0xDEAD_BEEF_CAFE_BABE,
            img_len: 1024,
            in_bounds: true,
            input_echo_seq: 0,
        };
        let mut buf = BytesMut::new();
        with_img.encode(&mut buf);
        assert_eq!(buf.len(), CursorUpdateHeader::WIRE_LEN);
        assert_eq!(buf[0], 1); // visible
        assert_eq!(buf[1], 1); // has_image
        let decoded = CursorUpdateHeader::decode_body(&buf).unwrap();
        assert_eq!(decoded, with_img);

        let pos_only_hidden_in_bounds = CursorUpdateHeader {
            visible: false,
            hot_x: 0,
            hot_y: 0,
            width: 0,
            height: 0,
            x_norm: 0.35,
            y_norm: 0.85,
            shape_hash: 0xDEAD_BEEF_CAFE_BABE,
            img_len: 0,
            in_bounds: true,
            input_echo_seq: 42,
        };
        let mut buf2 = BytesMut::new();
        pos_only_hidden_in_bounds.encode(&mut buf2);
        assert_eq!(buf2.len(), 30);
        assert_eq!(buf2[0], 0); // visible
        assert_eq!(buf2[1], 0); // has_image
        let decoded2 = CursorUpdateHeader::decode_body(&buf2).unwrap();
        assert_eq!(decoded2, pos_only_hidden_in_bounds);

        let pos_only_oob = CursorUpdateHeader {
            visible: false,
            hot_x: 0,
            hot_y: 0,
            width: 0,
            height: 0,
            x_norm: 0.0,
            y_norm: 0.0,
            shape_hash: 0xDEAD_BEEF_CAFE_BABE,
            img_len: 0,
            in_bounds: false,
            input_echo_seq: 0,
        };
        let mut buf_oob = BytesMut::new();
        pos_only_oob.encode(&mut buf_oob);
        assert_eq!(
            CursorUpdateHeader::decode_body(&buf_oob).unwrap(),
            pos_only_oob
        );

        // Legacy 30-byte payload with has_image=0 and raw_img_len=0 decodes safely
        let mut legacy = buf2.clone();
        legacy[26..30].copy_from_slice(&0u32.to_be_bytes());
        let decoded_legacy = CursorUpdateHeader::decode_body(&legacy).unwrap();
        assert!(!decoded_legacy.visible);
        assert!(!decoded_legacy.in_bounds);
        assert_eq!(decoded_legacy.input_echo_seq, 0);
        assert_eq!(decoded_legacy.img_len, 0);

        assert!(matches!(
            CursorUpdateHeader::decode_body(&[0u8; 29]),
            Err(ProtocolError::TruncatedHeader {
                expected: 30,
                actual: 29
            })
        ));
    }

    #[test]
    fn v03_trailing_control_variants_roundtrip_and_indices() {
        let msgs = vec![
            (
                33u8,
                ControlMessage::ClientCapabilities {
                    max_refresh_hz: 120,
                    form_factor: "tablet".into(),
                    display_placement: "right".into(),
                    supports_hevc_10bit: true,
                    supports_hevc_444: false,
                    supports_client_cursor: true,
                    supports_stylus: true,
                    supports_client_mic: true,
                    color_primaries: Some("display_p3".into()),
                    color_transfer: Some("pq".into()),
                },
            ),
            (
                34u8,
                ControlMessage::DisplayPlacementControl {
                    placement: "left".into(),
                },
            ),
            (35u8, ControlMessage::RefreshRateControl { target_hz: 120 }),
            (
                36u8,
                ControlMessage::VideoQualityControl {
                    color_mode: "10bit_420".into(),
                },
            ),
            (37u8, ControlMessage::AudioMicControl { mic_enabled: true }),
            (
                38u8,
                ControlMessage::HostDisplaysUpdate {
                    displays: vec![
                        HostDisplayInfo {
                            id: "virtual".into(),
                            name: "虚拟副屏".into(),
                            width: 3840,
                            height: 2160,
                            scale: 2,
                            is_primary: false,
                            is_virtual: true,
                        },
                        HostDisplayInfo {
                            id: "primary".into(),
                            name: "Display 1".into(),
                            width: 2560,
                            height: 1440,
                            scale: 1,
                            is_primary: true,
                            is_virtual: false,
                        },
                    ],
                    active_display_id: "primary".into(),
                    virtual_supported: true,
                },
            ),
            (
                39u8,
                ControlMessage::DisplayTargetControl {
                    target: "primary".into(),
                },
            ),
            (40u8, ControlMessage::VideoStreamControl { paused: true }),
            (
                41u8,
                ControlMessage::DisplayThumbnailsRequest {
                    max_width: 384,
                    max_height: 240,
                },
            ),
            (
                42u8,
                ControlMessage::DisplayThumbnailsResponse {
                    thumbnails: vec![DisplayThumbnailEntry {
                        display_id: "primary".into(),
                        width: 384,
                        height: 216,
                        jpeg_base64: "/9j/4AAQ".into(),
                    }],
                },
            ),
        ];
        for (expected_discriminant, m) in msgs {
            let wire = encode_control(&m).unwrap();
            assert_eq!(wire[4], expected_discriminant);
            let len = u32::from_be_bytes(wire[0..4].try_into().unwrap()) as usize;
            assert_eq!(len, wire.len() - 4);
            let parsed = decode_control(&wire[4..]).unwrap();
            assert_eq!(parsed, m);
        }
    }

    #[test]
    fn hello_pairing_token_and_client_id_roundtrip() {
        let msg = ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "Pixel 9".into(),
            width: 1280,
            height: 2856,
            scale: 2,
            orientation: Orientation::Portrait,
            prefer_codec: VideoCodec::Hevc,
            pairing_token: Some("pair-tok-1234".into()),
            client_id: Some("pixel9-main".into()),
        };
        let wire = encode_control(&msg).unwrap();
        assert_eq!(decode_control(&wire[4..]).unwrap(), msg);
    }

    #[test]
    fn datagram_fast_input_and_cursor_position_roundtrip() {
        let fast_dg = FastInputDatagram {
            seq: 42,
            packet: FastInputPacket {
                op: FastInputOp::PointerDelta as u8,
                flags: 0,
                aux: 0,
                f0: 5.5,
                f1: -3.25,
                f2: 0.0,
                f3: 0.0,
                f4: 0.0,
            },
        };
        let mut fast_wire = [0u8; FastInputDatagram::WIRE_LEN];
        fast_dg.encode(&mut fast_wire);
        assert_eq!(fast_wire.len(), 29);
        assert_eq!(fast_wire[0], DatagramKind::FastInput as u8);
        assert_eq!(FastInputDatagram::decode(&fast_wire).unwrap(), fast_dg);

        let cur_dg = CursorPositionDatagram {
            seq: 99,
            header: CursorUpdateHeader {
                visible: true,
                hot_x: 4,
                hot_y: 8,
                width: 24,
                height: 24,
                x_norm: 0.35,
                y_norm: 0.65,
                shape_hash: 0x1234_5678,
                img_len: 0,
                in_bounds: true,
                input_echo_seq: 1234,
            },
        };
        let mut cur_wire = [0u8; CursorPositionDatagram::WIRE_LEN];
        cur_dg.encode(&mut cur_wire);
        assert_eq!(cur_wire.len(), 35);
        assert_eq!(cur_wire[0], DatagramKind::CursorPosition as u8);
        assert_eq!(CursorPositionDatagram::decode(&cur_wire).unwrap(), cur_dg);

        // Corrupt has_image + img_len in CursorPositionDatagram must be rejected
        cur_wire[6] = 1; // has_image
        cur_wire[31..35].copy_from_slice(&16u32.to_be_bytes());
        assert!(matches!(
            CursorPositionDatagram::decode(&cur_wire),
            Err(ProtocolError::InvalidDatagram(_))
        ));
    }

    #[test]
    fn binary_asset_and_client_audio_headers_roundtrip_and_errors() {
        assert_eq!(
            UniStreamKind::try_from(0x07).unwrap(),
            UniStreamKind::BinaryAsset
        );
        assert_eq!(
            UniStreamKind::try_from(0x08).unwrap(),
            UniStreamKind::ClientAudioFrame
        );

        for kind in [
            AssetKind::AppIcon,
            AssetKind::WindowThumbnail,
            AssetKind::ClipboardImage,
        ] {
            let hdr = AssetFrameHeader {
                asset_kind: kind,
                asset_id: 0x0123_4567_89AB_CDEF,
                flags: 0x0003,
                payload_len: 12_345,
            };
            let mut buf = BytesMut::new();
            hdr.encode(&mut buf);
            assert_eq!(buf.len(), 1 + AssetFrameHeader::WIRE_LEN);
            assert_eq!(buf[0], 0x07);
            let decoded = AssetFrameHeader::decode_body(&buf[1..]).unwrap();
            assert_eq!(decoded, hdr);
        }

        assert!(matches!(
            AssetFrameHeader::decode_body(&[0u8; 14]),
            Err(ProtocolError::TruncatedHeader {
                expected: 15,
                actual: 14
            })
        ));
        let mut bad_kind = [0u8; AssetFrameHeader::WIRE_LEN];
        bad_kind[0] = 99;
        assert!(matches!(
            AssetFrameHeader::decode_body(&bad_kind),
            Err(ProtocolError::UnknownAssetKind(99))
        ));

        let mic_hdr = AudioFrameHeader {
            seq: 77,
            pts_us: 123_456_789,
            sample_rate: 48_000,
            channels: 1,
            codec: AudioCodec::Opus,
        };
        let mut mic_buf = BytesMut::new();
        mic_hdr.encode_client_audio(&mut mic_buf);
        assert_eq!(mic_buf.len(), 1 + AudioFrameHeader::WIRE_LEN);
        assert_eq!(mic_buf[0], 0x08);
        assert_eq!(
            AudioFrameHeader::decode_body(&mic_buf[1..]).unwrap(),
            mic_hdr
        );
    }

    #[test]
    fn adversarial_malformed_inputs_never_panic_in_vela_protocol() {
        // Deterministic PRNG (xorshift64*) exercising every wire decoder with 2,500 corrupted,
        // truncated, oversized, and random payloads. Zero panics allowed!
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        let mut buf = Vec::with_capacity(256);
        for i in 0..2_500usize {
            let len = (next_u64() as usize) % 256;
            buf.clear();
            for _ in 0..len {
                buf.push((next_u64() & 0xFF) as u8);
            }
            if i % 5 == 0 && !buf.is_empty() {
                buf[0] = (i % 40) as u8;
            }
            let _ = UniStreamKind::try_from(buf.first().copied().unwrap_or(0));
            let _ = DatagramKind::try_from(buf.first().copied().unwrap_or(0));
            let _ = VideoCodec::try_from(buf.first().copied().unwrap_or(0));
            let _ = AudioCodec::try_from(buf.first().copied().unwrap_or(0));
            let _ = StillFormat::try_from(buf.first().copied().unwrap_or(0));
            let _ = AssetKind::try_from(buf.first().copied().unwrap_or(0));
            let _ = FastInputOp::try_from(buf.first().copied().unwrap_or(0));
            let _ = VideoFrameHeader::decode_body(&buf);
            let _ = StillFrameHeader::decode_body(&buf);
            let _ = AudioFrameHeader::decode_body(&buf);
            let _ = AssetFrameHeader::decode_body(&buf);
            let _ = FileStreamHeader::decode_body(&buf);
            let _ = CursorUpdateHeader::decode_body(&buf);
            let _ = CursorUpdateHeader::decode_body_with_meta(&buf);
            let _ = CursorUpdateHeader::decode_sprite_packet(&buf);
            let _ = FastInputDatagram::decode(&buf);
            let _ = CursorPositionDatagram::decode(&buf);
            let _ = AudioDatagram::decode(&buf);
            let _ = InputBundleDatagram::decode(&buf);
            let _ = InputAckDatagram::decode(&buf);
            let _ = decode_control(&buf);
            if buf.len() >= FastInputPacket::WIRE_LEN {
                let arr: [u8; FastInputPacket::WIRE_LEN] =
                    buf[..FastInputPacket::WIRE_LEN].try_into().unwrap();
                if let Ok(pkt) = FastInputPacket::decode(&arr) {
                    let _ = GamepadState::from_fast_packet(&pkt);
                }
            }
        }
        // Oversized control payload must be rejected cleanly before postcard deserialization
        let oversized = vec![0u8; MAX_CONTROL_MSG_BYTES + 1];
        assert!(matches!(
            decode_control(&oversized),
            Err(ProtocolError::MessageTooLarge(_))
        ));
    }

    #[test]
    fn gamepad_triggers_buttons_and_state_fast_packet_roundtrip_and_sanitization() {
        assert_eq!(FastInputOp::GamepadState as u8, 5);
        assert_eq!(FastInputPacket::WIRE_LEN, 24);
        assert_eq!(GAMEPAD_MAX_SLOTS, 4);
        assert_eq!(GAMEPAD_FLAG_SLOT_MASK, 0x03);
        assert_eq!(GAMEPAD_FLAG_RELIABLE_EDGE, 0x10);

        // All 16 button masks are distinct single-bit flags covering 0xFFFF.
        let all_btns = [
            GAMEPAD_BTN_DPAD_UP,
            GAMEPAD_BTN_DPAD_DOWN,
            GAMEPAD_BTN_DPAD_LEFT,
            GAMEPAD_BTN_DPAD_RIGHT,
            GAMEPAD_BTN_START,
            GAMEPAD_BTN_BACK,
            GAMEPAD_BTN_LEFT_THUMB,
            GAMEPAD_BTN_RIGHT_THUMB,
            GAMEPAD_BTN_LEFT_SHOULDER,
            GAMEPAD_BTN_RIGHT_SHOULDER,
            GAMEPAD_BTN_GUIDE,
            GAMEPAD_BTN_TOUCHPAD,
            GAMEPAD_BTN_SOUTH,
            GAMEPAD_BTN_EAST,
            GAMEPAD_BTN_WEST,
            GAMEPAD_BTN_NORTH,
        ];
        let mut union = 0u16;
        for b in all_btns {
            assert_eq!(b.count_ones(), 1);
            assert_eq!(union & b, 0);
            union |= b;
        }
        assert_eq!(union, 0xFFFF);

        // Exhaustive 65,536-pair lossless trigger pack/unpack roundtrip
        for lt in 0u8..=255 {
            for rt in 0u8..=255 {
                let packed = pack_gamepad_triggers(lt, rt);
                assert_eq!(unpack_gamepad_triggers(packed), (lt, rt));
            }
        }
        // Adversarial trigger floats sanitize cleanly
        assert_eq!(unpack_gamepad_triggers(f32::NAN), (0, 0));
        assert_eq!(unpack_gamepad_triggers(f32::INFINITY), (0, 0));
        assert_eq!(unpack_gamepad_triggers(f32::NEG_INFINITY), (0, 0));
        assert_eq!(unpack_gamepad_triggers(-1.0), (0, 0));
        assert_eq!(unpack_gamepad_triggers(-0.0), (0, 0));
        assert_eq!(unpack_gamepad_triggers(999_999.0), (255, 255));

        // Roundtrip valid state with reliable_edge=true and wire encoding
        let state = GamepadState {
            slot: 2,
            buttons: GAMEPAD_BTN_SOUTH | GAMEPAD_BTN_RIGHT_SHOULDER | GAMEPAD_BTN_DPAD_UP,
            lx: -0.75,
            ly: 1.0,
            rx: 0.5,
            ry: -0.25,
            lt: 128,
            rt: 255,
        };
        let pkt = state.to_fast_packet(true);
        assert_eq!(pkt.op, FastInputOp::GamepadState as u8);
        assert_eq!(pkt.flags, 2 | GAMEPAD_FLAG_RELIABLE_EDGE);
        assert_eq!(pkt.aux, state.buttons);
        let mut wire = [0u8; FastInputPacket::WIRE_LEN];
        pkt.encode(&mut wire);
        let wire_pkt = FastInputPacket::decode(&wire).unwrap();
        assert_eq!(GamepadState::from_fast_packet(&wire_pkt).unwrap(), state);

        // Steady analog packet clears reliable_edge flag
        let analog_pkt = state.to_fast_packet(false);
        assert_eq!(analog_pkt.flags, 2);
        assert_eq!(GamepadState::from_fast_packet(&analog_pkt).unwrap(), state);

        // 4-bit transport generation stamping never collides with slot (0x03) or reliable_edge (0x10)
        assert_eq!(GAMEPAD_FLAG_GEN_MASK & GAMEPAD_FLAG_SLOT_MASK, 0);
        assert_eq!(GAMEPAD_FLAG_GEN_MASK & GAMEPAD_FLAG_RELIABLE_EDGE, 0);
        assert_eq!(decode_gamepad_gen(2 | GAMEPAD_FLAG_RELIABLE_EDGE), None);
        for g in 0u8..16 {
            for slot in 0u8..4 {
                for rel in [0u8, GAMEPAD_FLAG_RELIABLE_EDGE] {
                    let flags = slot | rel | encode_gamepad_gen(g);
                    assert_eq!(flags & GAMEPAD_FLAG_SLOT_MASK, slot);
                    assert_eq!(flags & GAMEPAD_FLAG_RELIABLE_EDGE, rel);
                    assert_eq!(decode_gamepad_gen(flags), Some(g));
                    assert_eq!(flags & !GAMEPAD_FLAG_GEN_MASK, slot | rel);
                }
            }
        }
        assert!(!is_gamepad_gen_stale(1, 1));
        assert!(is_gamepad_gen_stale(0, 1));
        assert!(is_gamepad_gen_stale(15, 0));
        assert!(is_gamepad_gen_stale(14, 1));
        assert!(!is_gamepad_gen_stale(2, 1));
        assert!(!is_gamepad_gen_stale(0, 15));

        // Sanitization of non-finite / out-of-range axes & slot masking on both encode and decode
        let dirty = GamepadState {
            slot: 0xFD, // & 0x03 == 1
            buttons: GAMEPAD_BTN_TOUCHPAD,
            lx: f32::NAN,
            ly: 2.5,
            rx: f32::NEG_INFINITY,
            ry: -3.2,
            lt: 10,
            rt: 20,
        };
        let sanitized_pkt = dirty.to_fast_packet(false);
        assert_eq!(sanitized_pkt.flags, 1);
        assert_eq!(sanitized_pkt.f0, 0.0);
        assert_eq!(sanitized_pkt.f1, 1.0);
        assert_eq!(sanitized_pkt.f2, 0.0);
        assert_eq!(sanitized_pkt.f3, -1.0);

        let raw_dirty_pkt = FastInputPacket {
            op: FastInputOp::GamepadState as u8,
            flags: 0xFF, // slot -> 3
            aux: GAMEPAD_BTN_NORTH,
            f0: f32::INFINITY,
            f1: -1.5,
            f2: f32::NAN,
            f3: 1.5,
            f4: f32::NAN,
        };
        assert_eq!(
            GamepadState::from_fast_packet(&raw_dirty_pkt).unwrap(),
            GamepadState {
                slot: 3,
                buttons: GAMEPAD_BTN_NORTH,
                lx: 0.0,
                ly: -1.0,
                rx: 0.0,
                ry: 1.0,
                lt: 0,
                rt: 0,
            }
        );

        // Non-gamepad op MUST be rejected by from_fast_packet
        let pointer_pkt = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 0,
            f0: 0.5,
            f1: 0.5,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        assert!(matches!(
            GamepadState::from_fast_packet(&pointer_pkt),
            Err(ProtocolError::UnknownFastInputOp(1))
        ));
    }

    #[test]
    fn v07_gamepad_trailing_control_variants_roundtrip_and_discriminants() {
        assert_eq!(
            serde_json::to_string(&GamepadKind::Xbox360).unwrap(),
            "\"xbox360\""
        );
        assert_eq!(
            serde_json::to_string(&GamepadKind::DualShock4).unwrap(),
            "\"dual_shock4\""
        );

        let msgs = vec![
            (
                43u8,
                ControlMessage::GamepadConnect {
                    slot: 0,
                    kind: GamepadKind::DualShock4,
                    name: "DualSense Wireless Controller".into(),
                },
            ),
            (44u8, ControlMessage::GamepadDisconnect { slot: 0 }),
            (
                45u8,
                ControlMessage::GamepadStatus {
                    slot: 0,
                    connected: true,
                    driver_ready: true,
                    kind: GamepadKind::Xbox360,
                    message: String::new(),
                },
            ),
            (
                46u8,
                ControlMessage::GamepadRumble {
                    slot: 0,
                    large_motor: 200,
                    small_motor: 90,
                    duration_ms: 180,
                },
            ),
        ];

        for (expected_discriminant, msg) in msgs {
            let wire = encode_control(&msg).unwrap();
            assert_eq!(wire[4], expected_discriminant);
            assert_eq!(decode_control(&wire[4..]).unwrap(), msg);
            let json = serde_json::to_string(&msg).unwrap();
            let reparsed: ControlMessage = serde_json::from_str(&json).unwrap();
            assert_eq!(reparsed, msg);
        }

        // Legacy/minimal JSON omitting #[serde(default)] fields must populate canonical defaults
        let min_connect: ControlMessage =
            serde_json::from_str(r#"{"GamepadConnect":{"slot":1}}"#).unwrap();
        assert_eq!(
            min_connect,
            ControlMessage::GamepadConnect {
                slot: 1,
                kind: GamepadKind::Xbox360,
                name: String::new(),
            }
        );

        let min_status: ControlMessage =
            serde_json::from_str(r#"{"GamepadStatus":{"slot":2,"connected":false}}"#).unwrap();
        assert_eq!(
            min_status,
            ControlMessage::GamepadStatus {
                slot: 2,
                connected: false,
                driver_ready: false,
                kind: GamepadKind::Xbox360,
                message: String::new(),
            }
        );

        let min_rumble: ControlMessage = serde_json::from_str(
            r#"{"GamepadRumble":{"slot":0,"large_motor":120,"small_motor":40}}"#,
        )
        .unwrap();
        assert_eq!(
            min_rumble,
            ControlMessage::GamepadRumble {
                slot: 0,
                large_motor: 120,
                small_motor: 40,
                duration_ms: 0,
            }
        );
    }

    #[test]
    fn v08_live_and_spatial_window_variants_roundtrip_and_discriminants() {
        let msgs = vec![
            (
                54u8,
                ControlMessage::LiveSessionControl {
                    active: true,
                    provider: Some("mira".into()),
                    tts_model: Some("moss-tts-nano".into()),
                    control_mode: Some("live".into()),
                    text_input: Some("把微信移到虚拟屏".into()),
                    barge_in: true,
                    confirm_token: Some("cfm_abc".into()),
                    follow_agent_display: Some(true),
                },
            ),
            (
                55u8,
                ControlMessage::LiveSessionEvent {
                    event_json: r#"{"event":"turn_complete"}"#.into(),
                },
            ),
            (
                56u8,
                ControlMessage::WindowLocationsRequest {
                    request_id: 201,
                    app_filter: Some("WeChat".into()),
                },
            ),
            (
                57u8,
                ControlMessage::WindowLocationsResponse {
                    request_id: 201,
                    windows: vec![WindowLocationEntry {
                        window_id: 42,
                        pid: 1337,
                        app_name: "WeChat".into(),
                        bundle_id: "com.tencent.xinWeChat".into(),
                        title: "Chat".into(),
                        display_id: "virtual".into(),
                        display_name: "Vela Virtual".into(),
                        is_on_virtual_display: true,
                        moved_by_vela: true,
                        original_display_id: Some("primary".into()),
                        is_frontmost: true,
                    }],
                },
            ),
            (
                58u8,
                ControlMessage::MoveWindowToDisplay {
                    request_id: 202,
                    window_id: 42,
                    target_display: "virtual".into(),
                    fit_to_display: true,
                },
            ),
        ];

        for (expected_discriminant, msg) in msgs {
            let wire = encode_control(&msg).unwrap();
            assert_eq!(wire[4], expected_discriminant);
            assert_eq!(decode_control(&wire[4..]).unwrap(), msg);
            let json = serde_json::to_string(&msg).unwrap();
            let reparsed: ControlMessage = serde_json::from_str(&json).unwrap();
            assert_eq!(reparsed, msg);
        }

        // MoveWindowToDisplay omitting `fit_to_display` defaults to `true`.
        let min_move: ControlMessage = serde_json::from_str(
            r#"{"MoveWindowToDisplay":{"request_id":9,"window_id":12,"target_display":"primary"}}"#,
        )
        .unwrap();
        assert_eq!(
            min_move,
            ControlMessage::MoveWindowToDisplay {
                request_id: 9,
                window_id: 12,
                target_display: "primary".into(),
                fit_to_display: true,
            }
        );
    }

    #[test]
    fn host_direct_endpoints_discriminant_60_roundtrip_and_bounds() {
        let caps = ControlMessage::RtcMediaCapabilities {
            version: RTC_PROTOCOL_VERSION,
            max_datagram_bytes: RTC_MAX_DATAGRAM_BYTES as u16,
            fec_schemes: RTC_FEC_XOR | RTC_FEC_RS_GF256,
            adaptive_enabled: true,
        };
        assert_eq!(encode_control(&caps).unwrap()[4], 59);

        let ep = ControlMessage::HostDirectEndpoints {
            lan_ipv4: "192.168.1.42".into(),
            tailscale_ip: "100.64.0.9".into(),
            global_ipv6s: vec!["240e:390:1234::1".into(), "2409:8a00::2".into()],
            port: 47890,
        };
        let wire = encode_control(&ep).unwrap();
        let declared_len = u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize;
        assert_eq!(declared_len, wire.len() - 4);
        assert_eq!(wire[4], 60, "HostDirectEndpoints MUST be discriminant 60");
        assert_eq!(decode_control(&wire[4..]).unwrap(), ep);

        // Truncated postcard & trailing garbage fail closed.
        assert!(decode_control(&wire[4..wire.len() - 1]).is_err());
        let mut trailing = wire[4..].to_vec();
        trailing.push(0x00);
        assert!(decode_control(&trailing).is_err());

        // Canonical JSON roundtrip + optional default fields.
        let json = serde_json::to_string(&ep).unwrap();
        let reparsed: ControlMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(reparsed, ep);

        let minimal: ControlMessage =
            serde_json::from_str(r#"{"HostDirectEndpoints":{"port":47890}}"#).unwrap();
        assert_eq!(
            minimal,
            ControlMessage::HostDirectEndpoints {
                lan_ipv4: String::new(),
                tailscale_ip: String::new(),
                global_ipv6s: Vec::new(),
                port: 47890,
            }
        );
    }

    #[test]
    fn frozen_legacy_screen_lock_and_host_displays_golden_bytes_unchanged() {
        // Frozen discriminant 24: ScreenLockState { locked: true, screen_sharing_available: false, suggested_username: "Alice" }
        let legacy_lock_golden: &[u8] = &[24, 1, 0, 5, b'A', b'l', b'i', b'c', b'e'];
        let lock_msg = ControlMessage::ScreenLockState {
            locked: true,
            screen_sharing_available: false,
            suggested_username: "Alice".into(),
        };
        let encoded_lock = encode_control(&lock_msg).unwrap();
        assert_eq!(&encoded_lock[4..], legacy_lock_golden);
        assert_eq!(decode_control(legacy_lock_golden).unwrap(), lock_msg);

        // Frozen discriminant 38: HostDisplaysUpdate with 1 HostDisplayInfo("primary", "Main", 1920, 1080, 2, true, false)
        // Postcard layout: [38, vec_len=1, id_len=7, "primary", name_len=4, "Main", 1920 varint (0x80, 0x0f),
        //                   1080 varint (0xb8, 0x08), scale=2, is_primary=1, is_virtual=0,
        //                   active_id_len=7, "primary", virtual_supported=1]
        let legacy_displays_golden: &[u8] = &[
            38, 1, 7, b'p', b'r', b'i', b'm', b'a', b'r', b'y', 4, b'M', b'a', b'i', b'n', 0x80,
            0x0f, 0xb8, 0x08, 2, 1, 0, 7, b'p', b'r', b'i', b'm', b'a', b'r', b'y', 1,
        ];
        let displays_msg = ControlMessage::HostDisplaysUpdate {
            displays: vec![HostDisplayInfo {
                id: "primary".into(),
                name: "Main".into(),
                width: 1920,
                height: 1080,
                scale: 2,
                is_primary: true,
                is_virtual: false,
            }],
            active_display_id: "primary".into(),
            virtual_supported: true,
        };
        let encoded_displays = encode_control(&displays_msg).unwrap();
        assert_eq!(&encoded_displays[4..], legacy_displays_golden);
        assert_eq!(
            decode_control(legacy_displays_golden).unwrap(),
            displays_msg
        );
    }

    #[test]
    fn v09_trailing_desktop_state_geometry_and_capabilities_golden_roundtrip() {
        let caps = ControlMessage::ProtocolExtensionCapabilities {
            version: 1,
            supports_desktop_state_v2: true,
            supports_display_geometry_v2: true,
        };
        let caps_golden: &[u8] = &[63, 1, 1, 1];
        let caps_wire = encode_control(&caps).unwrap();
        assert_eq!(&caps_wire[4..], caps_golden);
        assert_eq!(decode_control(caps_golden).unwrap(), caps);

        let desktop = ControlMessage::DesktopStateV2 {
            session_id: 2,
            desktop_epoch: 5,
            state: DesktopStateKind::SecurePrompt,
            desktop_name: "Winlogon".into(),
            can_capture_secure_desktop: true,
            can_send_sas: true,
            input_frozen: true,
            suggested_username: "Bob".into(),
        };
        let desktop_golden: &[u8] = &[
            61, 2, 5, 2, 8, b'W', b'i', b'n', b'l', b'o', b'g', b'o', b'n', 1, 1, 1, 3, b'B', b'o',
            b'b',
        ];
        let desktop_wire = encode_control(&desktop).unwrap();
        assert_eq!(&desktop_wire[4..], desktop_golden);
        assert_eq!(decode_control(desktop_golden).unwrap(), desktop);

        let geom = ControlMessage::DisplayGeometryV2 {
            displays: vec![DisplayGeometryEntryV2 {
                epoch: 7,
                stable_device_id: "ccd:0:1234:1".into(),
                display_id: "physical:\\\\.\\DISPLAY2".into(),
                desktop_epoch: 3,
                monitor_rect_px: [-1920, 0, 1920, 1080],
                work_area_px: [-1920, 0, 1920, 1040],
                virtual_desktop_rect_px: [-1920, 0, 5760, 2160],
                dpi_x: 144,
                dpi_y: 144,
                dpi_percent: 150,
                rotation: 90,
                capture_rect_px: [-1920, 0, 1920, 1080],
                encoded_width: 1920,
                encoded_height: 1080,
                content_viewport_px: [0, 0, 1920, 1080],
                is_primary: false,
                is_virtual: false,
            }],
            active_stable_device_id: Some("ccd:0:1234:1".into()),
            target_reselect_required: false,
        };
        let geom_wire = encode_control(&geom).unwrap();
        assert_eq!(
            geom_wire[4], 62,
            "DisplayGeometryV2 MUST be discriminant 62"
        );
        assert_eq!(decode_control(&geom_wire[4..]).unwrap(), geom);

        // Truncation and trailing garbage fail closed on every new trailing variant.
        for wire in [&caps_wire, &desktop_wire, &geom_wire] {
            assert!(decode_control(&wire[4..wire.len() - 1]).is_err());
            let mut trailing = wire[4..].to_vec();
            trailing.push(0x00);
            assert!(decode_control(&trailing).is_err());
        }
    }

    #[test]
    fn v09_trailing_prelogon_and_unlock_session_golden_roundtrip() {
        // DesktopStateKind::PreLogon MUST be discriminant 5 (trailing after Transitioning = 4).
        let prelogon_raw = postcard::to_allocvec(&DesktopStateKind::PreLogon).unwrap();
        assert_eq!(
            prelogon_raw,
            vec![5],
            "DesktopStateKind::PreLogon MUST be discriminant 5"
        );
        assert_eq!(
            serde_json::to_string(&DesktopStateKind::PreLogon).unwrap(),
            "\"pre_logon\""
        );
        assert_eq!(
            serde_json::from_str::<DesktopStateKind>("\"pre_logon\"").unwrap(),
            DesktopStateKind::PreLogon
        );

        let desktop_prelogon = ControlMessage::DesktopStateV2 {
            session_id: 1,
            desktop_epoch: 2,
            state: DesktopStateKind::PreLogon,
            desktop_name: "LoginWindow".into(),
            can_capture_secure_desktop: false,
            can_send_sas: false,
            input_frozen: true,
            suggested_username: "alice".into(),
        };
        let desktop_prelogon_golden: &[u8] = &[
            61, 1, 2, 5, 11, b'L', b'o', b'g', b'i', b'n', b'W', b'i', b'n', b'd', b'o', b'w', 0,
            0, 1, 5, b'a', b'l', b'i', b'c', b'e',
        ];
        let desktop_wire = encode_control(&desktop_prelogon).unwrap();
        assert_eq!(&desktop_wire[4..], desktop_prelogon_golden);
        assert_eq!(
            decode_control(desktop_prelogon_golden).unwrap(),
            desktop_prelogon
        );
        let desktop_json = serde_json::to_string(&desktop_prelogon).unwrap();
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&desktop_json).unwrap(),
            desktop_prelogon
        );

        // UnlockSessionRequest MUST be discriminant 64.
        let unlock_req = ControlMessage::UnlockSessionRequest {
            request_id: 42,
            username: "alice".into(),
            secret: "s3cr3t".into(),
            auto_submit: true,
        };
        let unlock_req_golden: &[u8] = &[
            64, 42, 5, b'a', b'l', b'i', b'c', b'e', 6, b's', b'3', b'c', b'r', b'3', b't', 1,
        ];
        let req_wire = encode_control(&unlock_req).unwrap();
        assert_eq!(
            req_wire[4], 64,
            "UnlockSessionRequest MUST be discriminant 64"
        );
        assert_eq!(&req_wire[4..], unlock_req_golden);
        assert_eq!(decode_control(unlock_req_golden).unwrap(), unlock_req);
        let req_json = serde_json::to_string(&unlock_req).unwrap();
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&req_json).unwrap(),
            unlock_req
        );
        // Optional fields default cleanly in JSON.
        let minimal_req: ControlMessage =
            serde_json::from_str(r#"{"UnlockSessionRequest":{"request_id":7,"secret":"pw"}}"#)
                .unwrap();
        assert_eq!(
            minimal_req,
            ControlMessage::UnlockSessionRequest {
                request_id: 7,
                username: String::new(),
                secret: "pw".into(),
                auto_submit: false,
            }
        );

        // UnlockSessionResponse MUST be discriminant 65.
        let unlock_resp = ControlMessage::UnlockSessionResponse {
            request_id: 42,
            accepted: false,
            error_code: Some("auth_failed".into()),
            message: "bad password".into(),
        };
        let unlock_resp_golden: &[u8] = &[
            65, 42, 0, 1, 11, b'a', b'u', b't', b'h', b'_', b'f', b'a', b'i', b'l', b'e', b'd', 12,
            b'b', b'a', b'd', b' ', b'p', b'a', b's', b's', b'w', b'o', b'r', b'd',
        ];
        let resp_wire = encode_control(&unlock_resp).unwrap();
        assert_eq!(
            resp_wire[4], 65,
            "UnlockSessionResponse MUST be discriminant 65"
        );
        assert_eq!(&resp_wire[4..], unlock_resp_golden);
        assert_eq!(decode_control(unlock_resp_golden).unwrap(), unlock_resp);
        let resp_json = serde_json::to_string(&unlock_resp).unwrap();
        assert_eq!(
            serde_json::from_str::<ControlMessage>(&resp_json).unwrap(),
            unlock_resp
        );
        let minimal_resp: ControlMessage =
            serde_json::from_str(r#"{"UnlockSessionResponse":{"request_id":42,"accepted":true}}"#)
                .unwrap();
        assert_eq!(
            minimal_resp,
            ControlMessage::UnlockSessionResponse {
                request_id: 42,
                accepted: true,
                error_code: None,
                message: String::new(),
            }
        );

        // Truncation and trailing garbage fail closed on every new trailing variant.
        for wire in [&desktop_wire, &req_wire, &resp_wire] {
            assert!(decode_control(&wire[4..wire.len() - 1]).is_err());
            let mut trailing = wire[4..].to_vec();
            trailing.push(0x00);
            assert!(decode_control(&trailing).is_err());
        }
    }

    #[test]
    fn v09_trailing_media_capabilities_v2_discriminant_67_roundtrip_and_compat() {
        assert_eq!(PROTOCOL_EXTENSION_VERSION_V5, 5);
        // ProtocolExtensionCapabilities with version=5 keeps exact 3-field 4-byte wire layout.
        let caps_v5 = ControlMessage::ProtocolExtensionCapabilities {
            version: PROTOCOL_EXTENSION_VERSION_V5,
            supports_desktop_state_v2: false,
            supports_display_geometry_v2: true,
        };
        let caps_v5_wire = encode_control(&caps_v5).unwrap();
        assert_eq!(&caps_v5_wire[4..], &[63, 5, 0, 1]);
        assert_eq!(decode_control(&caps_v5_wire[4..]).unwrap(), caps_v5);

        // Client -> Host: disable unlocked still overlay on Android NDK + advertise Wave 1A flags.
        let client_media = ControlMessage::MediaCapabilitiesV2 {
            supports_unlocked_still_overlay: Some(false),
            color_range: None,
            media_flags: 0,
        };
        let client_wire = encode_control(&client_media).unwrap();
        assert_eq!(
            &client_wire[4..],
            &[67, 1, 0, 0, 0],
            "MediaCapabilitiesV2 MUST be trailing discriminant 67 (v0.8.7 GA froze 64..=66)"
        );
        assert_eq!(decode_control(&client_wire[4..]).unwrap(), client_media);

        // Host -> Client: macOS full-range / Windows limited-range advertisement + media_flags.
        let host_full = ControlMessage::MediaCapabilitiesV2 {
            supports_unlocked_still_overlay: None,
            color_range: Some("full".into()),
            media_flags: 0,
        };
        let host_full_wire = encode_control(&host_full).unwrap();
        assert_eq!(
            &host_full_wire[4..],
            &[67, 0, 1, 4, b'f', b'u', b'l', b'l', 0]
        );
        assert_eq!(decode_control(&host_full_wire[4..]).unwrap(), host_full);

        let all_flags = MEDIA_CAP_AUDIO_DATAGRAM_V1
            | MEDIA_CAP_INPUT_BUNDLE_V1
            | MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1;
        assert_eq!(MEDIA_CAP_AUDIO_DATAGRAM_V1, 1 << 0);
        assert_eq!(MEDIA_CAP_INPUT_BUNDLE_V1, 1 << 1);
        assert_eq!(MEDIA_CAP_BINARY_ASSET_OFFLOAD_V1, 1 << 2);
        let host_limited = ControlMessage::MediaCapabilitiesV2 {
            supports_unlocked_still_overlay: Some(true),
            color_range: Some("limited".into()),
            media_flags: all_flags,
        };
        let host_limited_wire = encode_control(&host_limited).unwrap();
        assert_eq!(host_limited_wire[4], 67);
        assert_eq!(
            decode_control(&host_limited_wire[4..]).unwrap(),
            host_limited
        );

        // Truncated postcard & trailing garbage fail closed.
        for wire in [&client_wire, &host_full_wire, &host_limited_wire] {
            assert!(decode_control(&wire[4..wire.len() - 1]).is_err());
            let mut trailing = wire[4..].to_vec();
            trailing.push(0x00);
            assert!(decode_control(&trailing).is_err());
        }

        // JSON bridge partial-field defaults work cleanly for both directions.
        let parsed_client: ControlMessage = serde_json::from_str(
            r#"{"MediaCapabilitiesV2":{"supports_unlocked_still_overlay":false}}"#,
        )
        .unwrap();
        assert_eq!(parsed_client, client_media);

        let parsed_host: ControlMessage =
            serde_json::from_str(r#"{"MediaCapabilitiesV2":{"color_range":"full"}}"#).unwrap();
        assert_eq!(parsed_host, host_full);

        let parsed_flags: ControlMessage =
            serde_json::from_str(r#"{"MediaCapabilitiesV2":{"media_flags":7}}"#).unwrap();
        assert_eq!(
            parsed_flags,
            ControlMessage::MediaCapabilitiesV2 {
                supports_unlocked_still_overlay: None,
                color_range: None,
                media_flags: all_flags,
            }
        );

        let parsed_empty: ControlMessage =
            serde_json::from_str(r#"{"MediaCapabilitiesV2":{}}"#).unwrap();
        assert_eq!(
            parsed_empty,
            ControlMessage::MediaCapabilitiesV2 {
                supports_unlocked_still_overlay: None,
                color_range: None,
                media_flags: 0,
            }
        );

        // Canonical color_range normalization.
        assert_eq!(normalize_color_range(Some("full")), Some("full"));
        assert_eq!(normalize_color_range(Some(" FULL ")), Some("full"));
        assert_eq!(normalize_color_range(Some("pc")), Some("full"));
        assert_eq!(normalize_color_range(Some("limited")), Some("limited"));
        assert_eq!(normalize_color_range(Some("studio")), Some("limited"));
        assert_eq!(normalize_color_range(Some("tv")), Some("limited"));
        assert_eq!(normalize_color_range(Some("")), None);
        assert_eq!(normalize_color_range(Some("unknown")), None);
        assert_eq!(normalize_color_range(None), None);
    }

    #[test]
    fn pointer_delta_cum_tracker_recovers_drops_rejects_stale_and_handles_u16_wrap() {
        let mut tracker = PointerDeltaCumTracker::new();
        let make = |seq: u16, dx: f32, dy: f32, cx: f32, cy: f32, raw: bool| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_CUMULATIVE
                | if raw {
                    POINTER_DELTA_FLAG_RAW_RELATIVE
                } else {
                    0
                },
            aux: seq,
            f0: dx,
            f1: dy,
            f2: cx,
            f3: cy,
            f4: 0.0,
        };

        // Non-PointerDelta packets return None.
        let non_delta = FastInputPacket {
            op: FastInputOp::PointerMove as u8,
            flags: 0,
            aux: 1,
            f0: 0.5,
            f1: 0.5,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        assert_eq!(tracker.resolve(&non_delta), None);

        // First cumulative packet establishes baseline and uses incremental (f0, f1).
        let p1 = make(65534, 10.0, -4.0, 100.0, -40.0, true);
        assert_eq!(tracker.resolve(&p1), Some((10.0, -4.0)));
        assert_eq!(tracker.last_seq(), Some(65534));

        // Packet 65535 (dx=7.5, dy=2.5 -> cum=(107.5, -37.5)) is dropped;
        // Packet 1 (wrapped past 0! dx=2.5, dy=1.5 -> cum=(110.0, -36.0)) recovers BOTH drops!
        let p_wrap = make(1, 2.5, 1.5, 110.0, -36.0, true);
        assert_eq!(tracker.resolve(&p_wrap), Some((10.0, 4.0)));
        assert_eq!(tracker.last_seq(), Some(1));

        // Out-of-order delayed packet 65535 and duplicate packet 1 are strictly rejected.
        let p_stale = make(65535, 7.5, 2.5, 107.5, -37.5, true);
        assert_eq!(tracker.resolve(&p_stale), None);
        assert_eq!(tracker.resolve(&p_wrap), None);
        assert_eq!(tracker.last_seq(), Some(1));

        // Reset/reconnect does NOT teleport from prior cumulative totals.
        tracker.reset();
        assert_eq!(tracker.last_seq(), None);
        let p_after_reset = make(2, 3.0, -2.0, 5000.0, -3000.0, false);
        assert_eq!(tracker.resolve(&p_after_reset), Some((3.0, -2.0)));

        // Legacy non-cumulative packet falls back cleanly to (f0, f1) and clears cumulative baseline.
        let legacy = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: 0,
            aux: 0,
            f0: -6.5,
            f1: 9.25,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        assert_eq!(tracker.resolve(&legacy), Some((-6.5, 9.25)));
        assert_eq!(tracker.last_seq(), None);
    }

    #[test]
    fn cursor_settle_flag_and_sprite_echo_trailer_roundtrip_and_v08_compat() {
        // 1. META_FLAG_SETTLE (0x04) roundtrips via encode_settle + decode_body_with_meta
        //    while staying 30 bytes and remaining backward-compatible with decode_body().
        let settle_hdr = CursorUpdateHeader {
            visible: true,
            hot_x: 0,
            hot_y: 0,
            width: 0,
            height: 0,
            x_norm: 0.625,
            y_norm: 0.375,
            shape_hash: 0xAABB_CCDD_EEFF_0011,
            img_len: 99, // encode_settle forces img_len = 0
            in_bounds: true,
            input_echo_seq: 0x4321,
        };
        let mut settle_wire = BytesMut::new();
        settle_hdr.encode_settle(&mut settle_wire);
        assert_eq!(settle_wire.len(), CursorUpdateHeader::WIRE_LEN);
        assert_eq!(settle_wire[1], 0);
        assert_eq!(settle_wire[26], 0xAC);
        assert_eq!(
            settle_wire[27],
            CursorUpdateHeader::META_FLAG_HAS_INPUT_ECHO
                | CursorUpdateHeader::META_FLAG_IN_BOUNDS
                | CursorUpdateHeader::META_FLAG_SETTLE
        );
        let (dec_settle, meta) = CursorUpdateHeader::decode_body_with_meta(&settle_wire).unwrap();
        assert!(meta.is_settle);
        assert!(!meta.has_sprite_echo_trailer);
        assert_eq!(dec_settle.img_len, 0);
        assert_eq!(dec_settle.input_echo_seq, 0x4321);
        assert!(dec_settle.in_bounds);
        // Legacy decode_body() ignores bit 0x04 and decodes cleanly.
        assert_eq!(
            CursorUpdateHeader::decode_body(&settle_wire).unwrap(),
            dec_settle
        );

        // Non-settle position update does NOT set is_settle.
        let mut non_settle_wire = BytesMut::new();
        dec_settle.encode(&mut non_settle_wire);
        let (_, non_settle_meta) =
            CursorUpdateHeader::decode_body_with_meta(&non_settle_wire).unwrap();
        assert!(!non_settle_meta.is_settle);

        // 2. Sprite PNG packet WITH 2-byte echo trailer preserves untouched PNG + input_echo_seq.
        let fake_png = b"\x89PNG\r\n\x1a\nfake-sprite-bytes";
        let sprite_hdr = CursorUpdateHeader {
            visible: true,
            hot_x: 4,
            hot_y: 8,
            width: 32,
            height: 32,
            x_norm: 0.25,
            y_norm: 0.75,
            shape_hash: 0x1122_3344_5566_7788,
            img_len: fake_png.len() as u32,
            in_bounds: true,
            input_echo_seq: 0xBEEF,
        };
        let mut sprite_wire = BytesMut::new();
        sprite_hdr
            .encode_sprite_packet(fake_png, true, &mut sprite_wire)
            .unwrap();
        assert_eq!(
            sprite_wire.len(),
            CursorUpdateHeader::WIRE_LEN
                + fake_png.len()
                + CursorUpdateHeader::SPRITE_ECHO_TRAILER_LEN
        );
        assert_eq!(
            sprite_wire[1],
            CursorUpdateHeader::HAS_IMAGE_FLAG_PNG
                | CursorUpdateHeader::HAS_IMAGE_FLAG_ECHO_TRAILER
        );
        let (dec_sprite, sprite_meta, dec_png) =
            CursorUpdateHeader::decode_sprite_packet(&sprite_wire).unwrap();
        assert!(sprite_meta.has_sprite_echo_trailer);
        assert!(!sprite_meta.is_settle);
        assert_eq!(dec_sprite, sprite_hdr);
        assert_eq!(dec_png, fake_png);

        // Truncated trailer or trailing garbage on sprite packet fails closed.
        assert!(
            CursorUpdateHeader::decode_sprite_packet(&sprite_wire[..sprite_wire.len() - 1])
                .is_err()
        );
        let mut sprite_extra = sprite_wire.to_vec();
        sprite_extra.push(0x00);
        assert!(CursorUpdateHeader::decode_sprite_packet(&sprite_extra).is_err());

        // 3. v0.8.x sprite PNG packet (with_echo_trailer = false) stays byte-for-byte identical.
        let mut legacy_sprite = BytesMut::new();
        sprite_hdr
            .encode_sprite_packet(fake_png, false, &mut legacy_sprite)
            .unwrap();
        let mut direct_legacy = BytesMut::new();
        sprite_hdr.encode(&mut direct_legacy);
        direct_legacy.extend_from_slice(fake_png);
        assert_eq!(legacy_sprite, direct_legacy);
        let (dec_leg, leg_meta, leg_png) =
            CursorUpdateHeader::decode_sprite_packet(&legacy_sprite).unwrap();
        assert!(!leg_meta.has_sprite_echo_trailer);
        assert_eq!(dec_leg.input_echo_seq, 0);
        assert_eq!(leg_png, fake_png);
    }

    #[test]
    fn encode_control_single_alloc_matches_postcard_and_rejects_oversize() {
        let msgs = [
            ControlMessage::Ping { ts_us: 987_654_321 },
            ControlMessage::ClipboardPush {
                text: "x".repeat(4096),
            },
            ControlMessage::MediaCapabilitiesV2 {
                supports_unlocked_still_overlay: Some(false),
                color_range: Some("full".into()),
                media_flags: MEDIA_CAP_AUDIO_DATAGRAM_V1 | MEDIA_CAP_INPUT_BUNDLE_V1,
            },
        ];
        for msg in &msgs {
            let wire = encode_control(msg).unwrap();
            let reference = postcard::to_allocvec(msg).unwrap();
            assert_eq!(
                u32::from_be_bytes([wire[0], wire[1], wire[2], wire[3]]) as usize,
                reference.len()
            );
            assert_eq!(&wire[4..], reference.as_slice());
            assert_eq!(decode_control(&wire[4..]).unwrap(), *msg);
        }

        let huge = ControlMessage::ClipboardPush {
            text: "A".repeat(MAX_CONTROL_MSG_BYTES + 1),
        };
        assert!(matches!(
            encode_control(&huge),
            Err(ProtocolError::MessageTooLarge(n)) if n > MAX_CONTROL_MSG_BYTES
        ));
    }

    #[test]
    fn pointer_delta_cum_tracker_non_cumulative_reset_prevents_jump_on_next_cumulative() {
        let mut tracker = PointerDeltaCumTracker::new();
        let make_cum = |seq: u16, dx: f32, dy: f32, cx: f32, cy: f32| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_CUMULATIVE | POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux: seq,
            f0: dx,
            f1: dy,
            f2: cx,
            f3: cy,
            f4: 0.0,
        };

        // Accumulate close to the 32_768.0 reset threshold.
        assert_eq!(
            tracker.resolve(&make_cum(10, 32_760.0, -100.0, 32_760.0, -100.0)),
            Some((32_760.0, -100.0))
        );
        // Reliable 0x05 non-cumulative reset frame (0x02 absent, f2=0, f3=0, aux preserved).
        let reset_pkt = FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux: 11,
            f0: 20.0,
            f1: 5.0,
            f2: 0.0,
            f3: 0.0,
            f4: 0.0,
        };
        assert_eq!(tracker.resolve(&reset_pkt), Some((20.0, 5.0)));
        assert_eq!(tracker.last_seq(), None);

        // Next cumulative packet restarts from 0.0 with zero negative jump.
        assert_eq!(
            tracker.resolve(&make_cum(12, 4.5, -2.5, 4.5, -2.5)),
            Some((4.5, -2.5))
        );
        // Subsequent drop after reset recovers cleanly from the new baseline.
        // Packet 13 (dx=3.0, dy=1.5 -> cum=(7.5, -1.0)) dropped; packet 14 arrives.
        assert_eq!(
            tracker.resolve(&make_cum(14, 2.5, 1.0, 10.0, 0.0)),
            Some((5.5, 2.5))
        );
    }

    #[test]
    fn pointer_delta_cum_tracker_diff_one_uses_exact_inc_without_f32_drift() {
        let mut tracker = PointerDeltaCumTracker::new();
        let make = |seq: u16, dx: f32, dy: f32, cx: f32, cy: f32| FastInputPacket {
            op: FastInputOp::PointerDelta as u8,
            flags: POINTER_DELTA_FLAG_CUMULATIVE | POINTER_DELTA_FLAG_RAW_RELATIVE,
            aux: seq,
            f0: dx,
            f1: dy,
            f2: cx,
            f3: cy,
            f4: 0.0,
        };

        // At 16_777_216.0 (2^24), f32 ULP is 2.0, so (16_777_216.0_f32 + 0.5_f32) rounds back to
        // 16_777_216.0_f32! Previously (cum - last_cum) returned 0.0 and dropped all fine mouse motion.
        let huge = 16_777_216.0_f32;
        assert_eq!(
            tracker.resolve(&make(10, 1.0, -1.0, huge, -huge)),
            Some((1.0, -1.0))
        );
        // Zero-loss consecutive diff == 1 MUST return exact incremental (0.5, -0.25)!
        assert_eq!(
            tracker.resolve(&make(11, 0.5, -0.25, huge + 0.5, -huge - 0.25)),
            Some((0.5, -0.25))
        );
        // Zero-loss consecutive wraparound 65535 -> 1 also returns exact incremental (f0, f1).
        tracker.reset();
        assert_eq!(
            tracker.resolve(&make(u16::MAX, 2.0, -2.0, huge, -huge)),
            Some((2.0, -2.0))
        );
        assert_eq!(
            tracker.resolve(&make(1, 0.25, -0.75, huge + 0.25, -huge - 0.75)),
            Some((0.25, -0.75))
        );
        // Packet loss (diff > 1) still recovers dropped displacement via cumulative difference.
        tracker.reset();
        assert_eq!(
            tracker.resolve(&make(100, 3.0, 4.0, 100.0, 200.0)),
            Some((3.0, 4.0))
        );
        assert_eq!(
            tracker.resolve(&make(102, 5.0, 6.0, 112.0, 215.0)),
            Some((12.0, 15.0))
        );
    }

    #[test]
    fn fast_input_pointer_button_and_key_v3_wire_roundtrip() {
        assert_eq!(
            FastInputOp::try_from(6).unwrap(),
            FastInputOp::PointerButton
        );
        assert_eq!(FastInputOp::try_from(7).unwrap(), FastInputOp::Key);

        let btn = FastInputPacket::pointer_button(0.25, 0.75, MouseButton::Right, true, true);
        let mut wire = [0u8; FastInputPacket::WIRE_LEN];
        btn.encode(&mut wire);
        let decoded_btn = FastInputPacket::decode(&wire).unwrap();
        assert_eq!(decoded_btn, btn);
        assert_eq!(
            decoded_btn.decode_pointer_button(),
            Some(InputEvent::PointerButton {
                x_norm: 0.25,
                y_norm: 0.75,
                button: MouseButton::Right,
                down: true,
                use_current_pos: true,
            })
        );

        let full_mods = 0xDEAD_BEEF_u32;
        let key = FastInputPacket::key(0x24, full_mods, false);
        key.encode(&mut wire);
        let decoded_key = FastInputPacket::decode(&wire).unwrap();
        assert_eq!(decoded_key, key);
        assert_eq!(
            decoded_key.decode_key(),
            Some(InputEvent::Key {
                mac_keycode: 0x24,
                modifiers: full_mods,
                down: false,
            })
        );
    }

    #[test]
    fn v3_client_media_telemetry_discriminant_66_roundtrip_and_version_gate() {
        assert_eq!(PROTOCOL_EXTENSION_VERSION_V3, 3);
        assert_eq!(PROTOCOL_EXTENSION_VERSION_V4, 4);
        assert_eq!(PROTOCOL_EXTENSION_VERSION_V5, 5);
        let msg = ControlMessage::ClientMediaTelemetry {
            ndk_decoder_active: true,
            ultra_low_latency_active: true,
            feeder_queue_depth: 2,
            playout_delay_ms_x10: 15,
            decode_time_us_p95: 3200,
            rendered_fps: 120,
            aaudio_direct_bound: true,
            aaudio_exclusive: true,
            aaudio_ring_ms_x10: 95,
            aaudio_underruns: 4,
            pointer_delta_dgram_sent: 1024,
            pointer_delta_stream_sent: 3,
        };
        let wire = encode_control(&msg).unwrap();
        assert_eq!(
            wire[4], 66,
            "ClientMediaTelemetry MUST be trailing discriminant 66"
        );
        assert_eq!(decode_control(&wire[4..]).unwrap(), msg);
        assert!(decode_control(&wire[4..wire.len() - 1]).is_err());
        let mut trailing = wire[4..].to_vec();
        trailing.push(0x00);
        assert!(decode_control(&trailing).is_err());

        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ControlMessage>(&json).unwrap(), msg);
        let empty_json: ControlMessage =
            serde_json::from_str(r#"{"ClientMediaTelemetry":{}}"#).unwrap();
        assert!(matches!(
            empty_json,
            ControlMessage::ClientMediaTelemetry {
                ndk_decoder_active: false,
                rendered_fps: 0,
                ..
            }
        ));
    }
}
