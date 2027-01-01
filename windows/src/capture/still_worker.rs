//! Still-frame PNG/JPEG encoding helpers for Winlogon lock-screen previews
//! (`build_lock_screen_still_frame*`) and on-demand Agent `SnapshotRequest` captures
//! (`build_on_demand_snapshot*`).
//!
//! Unlocked desktop sharpness convergence is handled strictly in-stream by
//! `vela_transport::VisionEngine` progressive low-QP P-frame refinement (zero idle desktop PNG
//! side-channel).

use crate::png_util;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use std::borrow::Cow;
use vela_protocol::{StillFormat, StillFrameHeader};

/// Maximum long edge (in pixels) for still-frame captures (`build_still_frame_png` / snapshots).
pub const STILL_MAX_LONG_EDGE: u32 = 3840;

/// Maximum long edge (in pixels) for Winlogon lock-screen preview frames (1080p cap keeps
/// sign-in UI crisp while shrinking payload size and WAN bandwidth by ~15–30x vs 4K/2.5K PNG).
pub const LOCK_STILL_MAX_LONG_EDGE: u32 = 1920;

/// WIC JPEG quality (`0.80`) used for Winlogon lock-screen previews (`StillFormat::Jpeg`),
/// falling back cleanly to opaque PNG when WIC JPEG is unavailable.
pub const LOCK_STILL_JPEG_QUALITY: f32 = 0.80;

/// WIC JPEG quality (`0.82`) used for on-demand `SnapshotRequest` captures (`StillFormat::Jpeg`),
/// balancing crisp UI text with ~15-25x smaller wire payloads vs CPU PNG.
pub const ON_DEMAND_SNAPSHOT_JPEG_QUALITY: f32 = 0.82;

/// Maximum encoded PNG/JPEG payload size (6 MiB safety guard matching transport/mobile memory budgets).
pub const STILL_MAX_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;

/// Encoded still frame ready for `VelaSession::send_still_frame` (Winlogon lock-screen previews
/// and on-demand `SnapshotRequest` captures).
#[derive(Clone, Debug)]
pub struct EncodedStillFrame {
    pub header: StillFrameHeader,
    pub payload: Bytes,
}

/// Encodes a top-down BGRA8 pixel buffer into a valid, lossless RGBA PNG byte stream using
/// the shared [`crate::png_util::encode_bgra_to_png`] helper (`Sub` filter + `flate2` fast).
pub fn encode_bgra_to_png(bgra: &[u8], width: u32, height: u32, stride: usize) -> Result<Bytes> {
    png_util::encode_bgra_to_png(bgra, width, height, stride, false)
}

/// Computes aspect-preserving dimensions capped at `max_long_edge` (never upscaling).
pub fn cap_still_dimensions(src_w: u32, src_h: u32, max_long_edge: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (0, 0);
    }
    let cap = max_long_edge.clamp(2, STILL_MAX_LONG_EDGE);
    let long = src_w.max(src_h);
    if long <= cap {
        return (src_w, src_h);
    }
    let scale = f64::from(cap) / f64::from(long);
    let out_w = ((f64::from(src_w) * scale).round() as u32).clamp(2, cap);
    let out_h = ((f64::from(src_h) * scale).round() as u32).clamp(2, cap);
    (out_w, out_h)
}

/// Downscales a top-down BGRA8 frame via 2x2/bilinear-free point sampling only when `src_w` or
/// `src_h` exceeds `max_long_edge`. Returns a zero-copy borrow when already within budget.
fn downscale_bgra_if_needed<'a>(
    bgra: &'a [u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
) -> Result<(Cow<'a, [u8]>, u32, u32, usize)> {
    let (out_w, out_h) = cap_still_dimensions(src_w, src_h, max_long_edge);
    if out_w == 0 || out_h == 0 {
        bail!("invalid still frame dimensions: {src_w}x{src_h}");
    }
    let src_row_bytes = usize::try_from(src_w)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .context("source row byte overflow")?;
    if stride < src_row_bytes {
        bail!("BGRA stride {stride} is smaller than width*4 ({src_row_bytes})");
    }
    let required = (src_h as usize - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(src_row_bytes))
        .context("source buffer size overflow")?;
    if bgra.len() < required {
        bail!(
            "BGRA buffer too short: got {} bytes, need at least {required}",
            bgra.len()
        );
    }

    if out_w == src_w && out_h == src_h {
        return Ok((Cow::Borrowed(bgra), src_w, src_h, stride));
    }

    let out_stride = (out_w as usize) * 4;
    let scaled =
        super::scale_bgra_nearest_fixed16(bgra, src_w, src_h, stride, out_w, out_h, false)?;
    Ok((Cow::Owned(scaled), out_w, out_h, out_stride))
}

/// Builds a complete [`EncodedStillFrame`] (`StillFormat::Png`) from a BGRA8 desktop capture,
/// capping dimensions at `max_long_edge` (never above [`STILL_MAX_LONG_EDGE`]), normalizing alpha
/// to opaque `255` (required for GDI `GetDIBits` / D3D11 desktop textures), and enforcing the
/// [`STILL_MAX_PAYLOAD_BYTES`] (6 MiB) safety guard.
pub fn build_still_frame_png(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
) -> Result<EncodedStillFrame> {
    let (buf, out_w, out_h, out_stride) =
        downscale_bgra_if_needed(bgra, src_w, src_h, stride, max_long_edge)?;
    let width = u16::try_from(out_w).context("still frame width exceeds u16::MAX")?;
    let height = u16::try_from(out_h).context("still frame height exceeds u16::MAX")?;
    let payload = png_util::encode_bgra_to_png(&buf, out_w, out_h, out_stride, true)?;
    if payload.len() > STILL_MAX_PAYLOAD_BYTES {
        bail!(
            "encoded still PNG {} bytes exceeds {} byte guard ({width}x{height})",
            payload.len(),
            STILL_MAX_PAYLOAD_BYTES
        );
    }
    Ok(EncodedStillFrame {
        header: StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format: StillFormat::Png,
        },
        payload,
    })
}

/// Builds a compact Winlogon lock-screen [`EncodedStillFrame`] capped at `max_long_edge`
/// (default [`LOCK_STILL_MAX_LONG_EDGE`] = 1920px), encoding as `StillFormat::Jpeg` via
/// `jpeg_encoder` when valid and within [`STILL_MAX_PAYLOAD_BYTES`], and transparently falling
/// back to opaque `StillFormat::Png` on failure or non-Windows hosts.
#[allow(clippy::too_many_arguments)]
pub fn build_lock_screen_still_frame_with<J>(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    jpeg_quality: f32,
    jpeg_encoder: J,
) -> Result<EncodedStillFrame>
where
    J: FnOnce(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    let capped_edge = max_long_edge.clamp(2, LOCK_STILL_MAX_LONG_EDGE);
    let (buf, out_w, out_h, out_stride) =
        downscale_bgra_if_needed(bgra, src_w, src_h, stride, capped_edge)?;
    let width = u16::try_from(out_w).context("lock still frame width exceeds u16::MAX")?;
    let height = u16::try_from(out_h).context("lock still frame height exceeds u16::MAX")?;
    let q = png_util::clamp_jpeg_quality(jpeg_quality);

    if let Ok(jpeg) = jpeg_encoder(&buf, out_w, out_h, out_stride, q)
        && png_util::is_valid_jpeg_bytes(&jpeg)
        && jpeg.len() <= STILL_MAX_PAYLOAD_BYTES
    {
        return Ok(EncodedStillFrame {
            header: StillFrameHeader {
                gop_id,
                frame_id,
                width,
                height,
                format: StillFormat::Jpeg,
            },
            payload: Bytes::from(jpeg),
        });
    }

    let payload = png_util::encode_bgra_to_png(&buf, out_w, out_h, out_stride, true)?;
    if payload.len() > STILL_MAX_PAYLOAD_BYTES {
        bail!(
            "encoded lock still PNG {} bytes exceeds {} byte guard ({width}x{height})",
            payload.len(),
            STILL_MAX_PAYLOAD_BYTES
        );
    }
    Ok(EncodedStillFrame {
        header: StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format: StillFormat::Png,
        },
        payload,
    })
}

/// Builds an on-demand snapshot [`EncodedStillFrame`] for `ControlMessage::SnapshotRequest`,
/// honoring `StillFormat::Png` losslessly when requested, encoding `StillFormat::Jpeg` (and
/// `StillFormat::WebP` fallback on Windows) via `jpeg_encoder` at `jpeg_quality` with clean
/// fallback to opaque `StillFormat::Png` if JPEG encoding fails or exceeds payload limits.
#[allow(clippy::too_many_arguments)]
pub fn build_on_demand_snapshot_with<J>(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    format: StillFormat,
    jpeg_quality: f32,
    jpeg_encoder: J,
) -> Result<EncodedStillFrame>
where
    J: FnOnce(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    let (buf, out_w, out_h, out_stride) =
        downscale_bgra_if_needed(bgra, src_w, src_h, stride, max_long_edge)?;
    let width = u16::try_from(out_w).context("snapshot width exceeds u16::MAX")?;
    let height = u16::try_from(out_h).context("snapshot height exceeds u16::MAX")?;

    if matches!(format, StillFormat::Jpeg | StillFormat::WebP) {
        let q = png_util::clamp_jpeg_quality(jpeg_quality);
        if let Ok(jpeg) = jpeg_encoder(&buf, out_w, out_h, out_stride, q)
            && png_util::is_valid_jpeg_bytes(&jpeg)
            && jpeg.len() <= STILL_MAX_PAYLOAD_BYTES
        {
            return Ok(EncodedStillFrame {
                header: StillFrameHeader {
                    gop_id,
                    frame_id,
                    width,
                    height,
                    format: StillFormat::Jpeg,
                },
                payload: Bytes::from(jpeg),
            });
        }
    }

    let payload = png_util::encode_bgra_to_png(&buf, out_w, out_h, out_stride, true)?;
    if payload.len() > STILL_MAX_PAYLOAD_BYTES {
        bail!(
            "encoded snapshot PNG {} bytes exceeds {} byte guard ({width}x{height})",
            payload.len(),
            STILL_MAX_PAYLOAD_BYTES
        );
    }
    Ok(EncodedStillFrame {
        header: StillFrameHeader {
            gop_id,
            frame_id,
            width,
            height,
            format: StillFormat::Png,
        },
        payload,
    })
}

/// Builds an on-demand snapshot [`EncodedStillFrame`] using native Windows WIC JPEG at quality
/// `0.82` for `StillFormat::Jpeg` (and `StillFormat::WebP` fallback), falling back cleanly to
/// opaque PNG on WIC failure, and honoring `StillFormat::Png` losslessly when requested.
#[allow(clippy::too_many_arguments)]
pub fn build_on_demand_snapshot(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
    max_long_edge: u32,
    format: StillFormat,
) -> Result<EncodedStillFrame> {
    build_on_demand_snapshot_with(
        gop_id,
        frame_id,
        bgra,
        src_w,
        src_h,
        stride,
        max_long_edge,
        format,
        ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
        png_util::encode_bgra_to_jpeg,
    )
}

/// Builds a compact Winlogon lock-screen [`EncodedStillFrame`] (1080p cap, native Windows WIC
/// `StillFormat::Jpeg` at quality `0.80` with automatic `StillFormat::Png` fallback).
pub fn build_lock_screen_still_frame(
    gop_id: u32,
    frame_id: u32,
    bgra: &[u8],
    src_w: u32,
    src_h: u32,
    stride: usize,
) -> Result<EncodedStillFrame> {
    build_lock_screen_still_frame_with(
        gop_id,
        frame_id,
        bgra,
        src_w,
        src_h,
        stride,
        LOCK_STILL_MAX_LONG_EDGE,
        LOCK_STILL_JPEG_QUALITY,
        png_util::encode_bgra_to_jpeg,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::png_util::PNG_SIGNATURE;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    /// Parses PNG chunks, verifies signature + every CRC32, and returns `(width, height, color_type, idat_bytes)`.
    fn parse_and_verify_png(png: &[u8]) -> (u32, u32, u8, Vec<u8>) {
        assert!(png.len() >= 8, "PNG shorter than signature");
        assert_eq!(&png[..8], &PNG_SIGNATURE, "invalid PNG signature");

        let mut pos = 8usize;
        let mut width = 0u32;
        let mut height = 0u32;
        let mut color_type = 0u8;
        let mut saw_ihdr = false;
        let mut saw_iend = false;
        let mut idat = Vec::new();

        while pos < png.len() {
            assert!(pos + 12 <= png.len(), "truncated PNG chunk header");
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let chunk_type: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
            let data_start = pos + 8;
            let data_end = data_start + len;
            assert!(data_end + 4 <= png.len(), "truncated PNG chunk body");
            let data = &png[data_start..data_end];
            let stored_crc = u32::from_be_bytes(png[data_end..data_end + 4].try_into().unwrap());
            let calc_crc = png_util::crc32_png(&chunk_type, data);
            assert_eq!(
                stored_crc,
                calc_crc,
                "CRC32 mismatch on chunk {:?}",
                std::str::from_utf8(&chunk_type)
            );

            match &chunk_type {
                b"IHDR" => {
                    assert_eq!(len, 13);
                    width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                    height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                    assert_eq!(data[8], 8, "expected 8-bit depth");
                    color_type = data[9];
                    assert_eq!(data[10], 0, "expected deflate compression");
                    assert_eq!(data[11], 0, "expected adaptive filter method");
                    assert_eq!(data[12], 0, "expected non-interlaced");
                    saw_ihdr = true;
                }
                b"IDAT" => {
                    assert!(saw_ihdr, "IDAT before IHDR");
                    idat.extend_from_slice(data);
                }
                b"IEND" => {
                    assert_eq!(len, 0);
                    saw_iend = true;
                }
                _ => {}
            }
            pos = data_end + 4;
        }

        assert!(saw_ihdr, "missing IHDR");
        assert!(saw_iend, "missing IEND");
        assert!(!idat.is_empty(), "missing IDAT payload");
        (width, height, color_type, idat)
    }

    /// Reconstructs RGBA pixels from zlib-compressed PNG scanlines (supporting color type 2 RGB24
    /// with opaque alpha=255 and color type 6 RGBA32, under None + Sub filters).
    fn decode_png_rgba(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let (w, h, color_type, idat) = parse_and_verify_png(png);
        let bpp = match color_type {
            2 => 3usize,
            6 => 4usize,
            other => panic!("expected RGB24 (2) or RGBA32 (6) color type, got {other}"),
        };
        let mut raw = Vec::new();
        ZlibDecoder::new(idat.as_slice())
            .read_to_end(&mut raw)
            .expect("zlib decompress IDAT");

        let row_bytes = (w as usize) * bpp;
        assert_eq!(raw.len(), (h as usize) * (1 + row_bytes));

        let mut unfiltered = vec![0u8; (h as usize) * row_bytes];
        for y in 0..(h as usize) {
            let filter = raw[y * (1 + row_bytes)];
            let src = &raw[y * (1 + row_bytes) + 1..(y + 1) * (1 + row_bytes)];
            let dst = &mut unfiltered[y * row_bytes..(y + 1) * row_bytes];
            match filter {
                0 => dst.copy_from_slice(src),
                1 => {
                    for i in 0..row_bytes {
                        let left = if i >= bpp { dst[i - bpp] } else { 0 };
                        dst[i] = src[i].wrapping_add(left);
                    }
                }
                other => panic!("unexpected PNG filter byte {other}"),
            }
        }
        if bpp == 4 {
            (w, h, unfiltered)
        } else {
            let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for rgb in unfiltered.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            (w, h, rgba)
        }
    }

    #[test]
    fn encode_bgra_to_png_roundtrips_pixels_with_padded_stride() {
        let w = 4u32;
        let h = 3u32;
        let stride = 24usize;
        let mut bgra = vec![0xAAu8; stride * (h as usize)];
        let mut expected_rgba = Vec::with_capacity((w * h * 4) as usize);

        for y in 0..h {
            for x in 0..w {
                let b = ((x * 50 + y * 10) & 0xFF) as u8;
                let g = ((x * 20 + y * 70) & 0xFF) as u8;
                let r = ((255 - x * 40) & 0xFF) as u8;
                let a = if (x + y) % 2 == 0 { 255 } else { 180 };
                let off = (y as usize) * stride + (x as usize) * 4;
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = a;
                expected_rgba.extend_from_slice(&[r, g, b, a]);
            }
        }

        let png = encode_bgra_to_png(&bgra, w, h, stride).expect("encode PNG");
        let (dw, dh, decoded_rgba) = decode_png_rgba(&png);
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded_rgba, expected_rgba);
    }

    #[test]
    fn encode_bgra_to_png_compresses_desktop_like_image_strongly() {
        let w = 640u32;
        let h = 360u32;
        let stride = (w as usize) * 4;
        let mut bgra = vec![0u8; stride * (h as usize)];
        for y in 0..h {
            for x in 0..w {
                let off = (y as usize) * stride + (x as usize) * 4;
                let (b, g, r) = if y < 32 {
                    (40, 38, 36)
                } else if x < 120 {
                    (32, 30, 28)
                } else if y % 18 == 0 && (x % 7 == 0 || x % 7 == 1) {
                    (220, 220, 220)
                } else {
                    (24, 24, 24)
                };
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = 255;
            }
        }

        let raw_bytes = (w * h * 4) as usize;
        let png = encode_bgra_to_png(&bgra, w, h, stride).expect("encode desktop PNG");
        assert!(
            png.len() * 10 < raw_bytes,
            "expected >=10x compression on desktop UI frame, got {} vs raw {}",
            png.len(),
            raw_bytes
        );

        let (dw, dh, decoded) = decode_png_rgba(&png);
        assert_eq!((dw, dh), (w, h));
        assert_eq!(&decoded[0..4], &[36, 38, 40, 255]);
    }

    #[test]
    fn encode_bgra_to_png_rejects_invalid_dimensions_and_short_buffers() {
        assert!(encode_bgra_to_png(&[0u8; 16], 0, 2, 8).is_err());
        assert!(encode_bgra_to_png(&[0u8; 16], 2, 0, 8).is_err());
        assert!(encode_bgra_to_png(&[0u8; 16], 4, 2, 12).is_err());
        assert!(encode_bgra_to_png(&[0u8; 12], 2, 2, 8).is_err());
    }

    #[test]
    fn build_still_frame_png_preserves_retina_4k_caps_5k_and_forces_opaque_alpha() {
        assert_eq!(STILL_MAX_LONG_EDGE, 3840);
        // Zero point-downscale for 1:1 Retina and 4K resolutions:
        for (w, h) in [(2880u32, 1800u32), (3200, 2000), (3840, 2160), (3840, 2400)] {
            assert_eq!(cap_still_dimensions(w, h, STILL_MAX_LONG_EDGE), (w, h));
        }

        // 2880x1800 Retina frame encodes 1:1 without downscaling and forces opaque alpha.
        let src_w = 2880u32;
        let src_h = 1800u32;
        let stride = (src_w as usize) * 4;
        let mut bgra = vec![0u8; stride * (src_h as usize)];
        for px in bgra.as_chunks_mut::<4>().0 {
            px[0] = 10;
            px[1] = 20;
            px[2] = 30;
            px[3] = 0;
        }

        let still = build_still_frame_png(7, 42, &bgra, src_w, src_h, stride, STILL_MAX_LONG_EDGE)
            .expect("build 1:1 Retina still frame");
        assert_eq!(still.header.gop_id, 7);
        assert_eq!(still.header.frame_id, 42);
        assert_eq!(still.header.width, 2880);
        assert_eq!(still.header.height, 1800);
        assert_eq!(still.header.format, StillFormat::Png);
        assert!(still.payload.len() <= STILL_MAX_PAYLOAD_BYTES);

        let (dw, dh, rgba) = decode_png_rgba(&still.payload);
        assert_eq!((dw, dh), (2880, 1800));
        assert_eq!(&rgba[0..4], &[30, 20, 10, 255]);

        // Above 3840px (e.g. 5K 5120x2880) still caps cleanly to 3840x2160.
        assert_eq!(
            cap_still_dimensions(5120, 2880, STILL_MAX_LONG_EDGE),
            (3840, 2160)
        );
    }

    #[test]
    fn build_lock_screen_still_frame_caps_4k_to_1080p_jpeg_and_falls_back_to_png() {
        let src_w = 3840u32;
        let src_h = 2160u32;
        let stride = (src_w as usize) * 4;
        let bgra = vec![0x42u8; stride * (src_h as usize)];

        // 1. Valid JPEG encoder output -> 1920x1080 StillFormat::Jpeg (never 2560px/4K PNG).
        let mut seen_dims = (0u32, 0u32);
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        let jpeg_still = build_lock_screen_still_frame_with(
            3,
            7,
            &bgra,
            src_w,
            src_h,
            stride,
            STILL_MAX_LONG_EDGE, // intentionally pass 2560 to verify 1920 hard cap
            LOCK_STILL_JPEG_QUALITY,
            |_buf, w, h, _stride, _q| {
                seen_dims = (w, h);
                Ok(fake_jpeg.clone())
            },
        )
        .expect("build JPEG lock still");
        assert_eq!(seen_dims, (1920, 1080));
        assert_eq!(jpeg_still.header.width, 1920);
        assert_eq!(jpeg_still.header.height, 1080);
        assert_eq!(jpeg_still.header.format, StillFormat::Jpeg);
        assert_eq!(jpeg_still.payload.as_ref(), fake_jpeg.as_slice());

        // 2. WIC JPEG failure or malformed bytes -> falls back cleanly to opaque 1080p PNG.
        let png_still = build_lock_screen_still_frame_with(
            3,
            8,
            &bgra,
            src_w,
            src_h,
            stride,
            LOCK_STILL_MAX_LONG_EDGE,
            LOCK_STILL_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| anyhow::bail!("simulated WIC unavailable"),
        )
        .expect("build PNG fallback lock still");
        assert_eq!(png_still.header.width, 1920);
        assert_eq!(png_still.header.height, 1080);
        assert_eq!(png_still.header.format, StillFormat::Png);
        assert_eq!(&png_still.payload[..8], &PNG_SIGNATURE);
    }

    #[test]
    fn build_on_demand_snapshot_honors_jpeg_webp_and_png_with_fallback() {
        let src_w = 2560u32;
        let src_h = 1440u32;
        let stride = (src_w as usize) * 4;
        let bgra = vec![0x7Au8; stride * (src_h as usize)];
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0xFF, 0xD9];

        // 1. StillFormat::Jpeg encodes via JPEG encoder at 0.82 quality and returns Jpeg header.
        let mut seen_dims = (0u32, 0u32);
        let mut seen_q = 0.0f32;
        let jpeg_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            41,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::Jpeg,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, w, h, _stride, q| {
                seen_dims = (w, h);
                seen_q = q;
                Ok(fake_jpeg.clone())
            },
        )
        .expect("jpeg snapshot");
        assert_eq!(seen_dims, (1280, 720));
        assert!((seen_q - 0.82).abs() < 1e-6);
        assert_eq!(jpeg_snap.header.format, StillFormat::Jpeg);
        assert_eq!(
            (jpeg_snap.header.width, jpeg_snap.header.height),
            (1280, 720)
        );
        assert!(png_util::is_valid_jpeg_bytes(&jpeg_snap.payload));

        // 2. StillFormat::WebP falls back to StillFormat::Jpeg on Windows.
        let webp_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            42,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::WebP,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| Ok(fake_jpeg.clone()),
        )
        .expect("webp->jpeg snapshot");
        assert_eq!(webp_snap.header.format, StillFormat::Jpeg);
        assert!(png_util::is_valid_jpeg_bytes(&webp_snap.payload));

        // 3. StillFormat::Png honors lossless PNG without invoking JPEG encoder.
        let mut jpeg_called = false;
        let png_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            43,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::Png,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| {
                jpeg_called = true;
                Ok(fake_jpeg.clone())
            },
        )
        .expect("png snapshot");
        assert!(!jpeg_called);
        assert_eq!(png_snap.header.format, StillFormat::Png);
        assert_eq!((png_snap.header.width, png_snap.header.height), (1280, 720));
        assert_eq!(&png_snap.payload[..8], &PNG_SIGNATURE);

        // 4. WIC JPEG failure falls back cleanly to StillFormat::Png.
        let fallback_snap = build_on_demand_snapshot_with(
            vela_protocol::SNAPSHOT_GOP_ID,
            44,
            &bgra,
            src_w,
            src_h,
            stride,
            1280,
            StillFormat::Jpeg,
            ON_DEMAND_SNAPSHOT_JPEG_QUALITY,
            |_buf, _w, _h, _stride, _q| anyhow::bail!("simulated WIC JPEG failure"),
        )
        .expect("jpeg->png fallback snapshot");
        assert_eq!(fallback_snap.header.format, StillFormat::Png);
        assert_eq!(&fallback_snap.payload[..8], &PNG_SIGNATURE);
    }
}
