//! Vela wire protocol: zero-copy framing for QUIC Stream-per-Frame video/still media
//! and compact postcard-encoded control, IME, AX, and window management messages.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u16 = 1;
pub const DEFAULT_PORT: u16 = 47890;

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
}

impl TryFrom<u8> for FastInputOp {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(Self::PointerMove),
            2 => Ok(Self::PointerDelta),
            3 => Ok(Self::Scroll),
            4 => Ok(Self::Stylus),
            _ => Err(ProtocolError::UnknownFastInputOp(v)),
        }
    }
}

/// Fixed 24-byte big-endian binary packet streamed over a persistent `UniStreamKind::FastInput`
/// (`0x05`) uni-stream for ultra-low-latency high-rate pointer, trackpad, scroll, and stylus input.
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
}

/// Fixed 30-byte big-endian header framed on a persistent `UniStreamKind::CursorUpdate` (`0x06`)
/// uni-stream: `[visible:u8, has_image:u8, hot_x:u16, hot_y:u16, width:u16, height:u16, x_norm:f32,
/// y_norm:f32, shape_hash:u64, img_len:u32]`, followed by `img_len` bytes of PNG when `img_len > 0`.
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
}

impl CursorUpdateHeader {
    pub const WIRE_LEN: usize = 30;

    pub fn encode(&self, dst: &mut BytesMut) {
        dst.reserve(Self::WIRE_LEN);
        dst.put_u8(u8::from(self.visible));
        dst.put_u8(u8::from(self.img_len > 0));
        dst.put_u16(self.hot_x);
        dst.put_u16(self.hot_y);
        dst.put_u16(self.width);
        dst.put_u16(self.height);
        dst.put_f32(self.x_norm);
        dst.put_f32(self.y_norm);
        dst.put_u64(self.shape_hash);
        dst.put_u32(self.img_len);
    }

    pub fn decode_body(mut src: &[u8]) -> Result<Self, ProtocolError> {
        if src.len() < Self::WIRE_LEN {
            return Err(ProtocolError::TruncatedHeader {
                expected: Self::WIRE_LEN,
                actual: src.len(),
            });
        }
        let visible = src.get_u8() != 0;
        let has_image = src.get_u8() != 0;
        let hot_x = src.get_u16();
        let hot_y = src.get_u16();
        let width = src.get_u16();
        let height = src.get_u16();
        let x_norm = src.get_f32();
        let y_norm = src.get_f32();
        let shape_hash = src.get_u64();
        let raw_img_len = src.get_u32();
        Ok(Self {
            visible,
            hot_x,
            hot_y,
            width,
            height,
            x_norm,
            y_norm,
            shape_hash,
            img_len: if has_image { raw_img_len } else { 0 },
        })
    }
}

/// First byte discriminator on QUIC unreliable datagrams (`RFC 9221`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramKind {
    FastInput = 0x15,
    CursorPosition = 0x16,
}

impl TryFrom<u8> for DatagramKind {
    type Error = ProtocolError;

    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x15 => Ok(Self::FastInput),
            0x16 => Ok(Self::CursorPosition),
            _ => Err(ProtocolError::UnknownDatagramKind(v)),
        }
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

/// Reliable Stream 0 control-plane messages exchanged between Vela Host and Client.
///
/// # WIRE-FREEZE GUARDRAIL (Postcard Stream 0)
/// `ControlMessage` is serialized on Stream 0 with **non-self-describing** `postcard` framing.
/// `#[serde(default)]` ONLY applies to JSON bridges (`serde_json`) and has NO effect on postcard!
/// - **NEVER** add, remove, reorder, or change the type of any field on an existing variant
///   (including `Hello`, `DisplayChanged`, `HostCapabilities`, `ClientCapabilities`, etc.).
/// - **NEVER** reorder, delete, or insert variants before existing discriminants (`0..=42`).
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
        };
        let mut buf = BytesMut::new();
        with_img.encode(&mut buf);
        assert_eq!(buf.len(), CursorUpdateHeader::WIRE_LEN);
        assert_eq!(buf[0], 1); // visible
        assert_eq!(buf[1], 1); // has_image
        let decoded = CursorUpdateHeader::decode_body(&buf).unwrap();
        assert_eq!(decoded, with_img);

        let pos_only = CursorUpdateHeader {
            visible: false,
            hot_x: 0,
            hot_y: 0,
            width: 0,
            height: 0,
            x_norm: 0.5,
            y_norm: 0.5,
            shape_hash: 0xDEAD_BEEF_CAFE_BABE,
            img_len: 0,
        };
        let mut buf2 = BytesMut::new();
        pos_only.encode(&mut buf2);
        assert_eq!(buf2.len(), 30);
        assert_eq!(buf2[0], 0); // visible
        assert_eq!(buf2[1], 0); // has_image
        let decoded2 = CursorUpdateHeader::decode_body(&buf2).unwrap();
        assert_eq!(decoded2, pos_only);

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
            let _ = FastInputDatagram::decode(&buf);
            let _ = CursorPositionDatagram::decode(&buf);
            let _ = decode_control(&buf);
            if buf.len() >= FastInputPacket::WIRE_LEN {
                let arr: [u8; FastInputPacket::WIRE_LEN] =
                    buf[..FastInputPacket::WIRE_LEN].try_into().unwrap();
                let _ = FastInputPacket::decode(&arr);
            }
        }
        // Oversized control payload must be rejected cleanly before postcard deserialization
        let oversized = vec![0u8; MAX_CONTROL_MSG_BYTES + 1];
        assert!(matches!(
            decode_control(&oversized),
            Err(ProtocolError::MessageTooLarge(_))
        ));
    }
}
