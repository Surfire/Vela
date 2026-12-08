//! Lossless 4:4:4 crisp still-frame PNG encoder (`StillFormat::Png`) and 250ms idle debouncer
//! matching macOS Vela's Hybrid Still-Sharpness semantics.
//!
//! During active video motion (`60–120fps`), [`StillFrameDebouncer::on_motion_frame`] records only
//! the latest `(gop_id, frame_id)` and timestamp with zero pixel touching or GPU readback. Once
//! the display stays visually still for `>= 250ms`, [`StillFrameDebouncer::should_emit_still`]
//! triggers exactly once for that frame, enabling a single lossless PNG still overlay that
//! decodes natively on Android via `BitmapFactory.decodeByteArray`.

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::borrow::Cow;
use std::io::Write;
use std::time::{Duration, Instant};
use vela_protocol::{StillFormat, StillFrameHeader};

/// Visual stillness duration before emitting a crisp lossless still overlay (matches macOS Vela).
pub const STILL_IDLE_DELAY: Duration = Duration::from_millis(250);

/// Maximum long edge (in pixels) for emitted still-frame PNGs so decode/upload stays fast on mobile.
pub const STILL_MAX_LONG_EDGE: u32 = 2560;

/// Maximum encoded PNG payload size (6 MiB safety guard matching transport/mobile memory budgets).
pub const STILL_MAX_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;

/// PNG 8-byte file signature.
const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Encoded still-frame overlay ready for `VelaSession::send_still_frame`.
#[derive(Clone, Debug)]
pub struct EncodedStillFrame {
    pub header: StillFrameHeader,
    pub payload: Bytes,
}

/// Precomputed IEEE 802.3 CRC-32 lookup table for fast PNG chunk checksumming.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[inline]
fn crc32_png(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type {
        crc = CRC32_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    for &b in data {
        crc = CRC32_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).context("PNG chunk exceeds 4 GiB limit")?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_png(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(())
}

/// Encodes a top-down BGRA8 pixel buffer into a valid, lossless RGBA PNG byte stream using
/// PNG `Sub` scanline filtering (filter type 1, 4 bpp) and `flate2` `Compression::fast()`.
///
/// Desktop UI frames (text, solid toolbars, code editors) typically compress 5–20x smaller than
/// uncompressed stored PNG blocks while staying fast enough for 250ms idle emission.
pub fn encode_bgra_to_png(bgra: &[u8], width: u32, height: u32, stride: usize) -> Result<Bytes> {
    encode_bgra_to_png_inner(bgra, width, height, stride, false)
}

fn encode_bgra_to_png_inner(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    force_opaque_alpha: bool,
) -> Result<Bytes> {
    if width == 0 || height == 0 {
        bail!("invalid still frame dimensions: {width}x{height}");
    }
    let w = usize::try_from(width).context("width overflow")?;
    let h = usize::try_from(height).context("height overflow")?;
    let row_bytes = w.checked_mul(4).context("row byte size overflow")?;
    if stride < row_bytes {
        bail!("BGRA stride {stride} is smaller than width*4 ({row_bytes})");
    }
    let required = (h - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(row_bytes))
        .context("BGRA buffer size overflow")?;
    if bgra.len() < required {
        bail!(
            "BGRA buffer too short: got {} bytes, need at least {required}",
            bgra.len()
        );
    }

    // Reserve roughly 1/8th of raw size for typical desktop UI frames to minimize reallocations.
    let raw_total = h.saturating_mul(1 + row_bytes);
    let mut encoder = ZlibEncoder::new(
        Vec::with_capacity(raw_total / 8 + 1024),
        Compression::fast(),
    );

    // Stream one filtered scanline at a time (O(width) scratch memory, never allocating a full
    // multi-megabyte RGBA copy of a 2560x1440 desktop).
    let mut filtered_row = vec![0u8; 1 + row_bytes];
    filtered_row[0] = 1; // PNG Filter Type 1: Sub (bpp = 4)

    for y in 0..h {
        let src_row = &bgra[y * stride..y * stride + row_bytes];
        let mut prev_r = 0u8;
        let mut prev_g = 0u8;
        let mut prev_b = 0u8;
        let mut prev_a = 0u8;

        let dst = &mut filtered_row[1..];
        for (src_px, dst_px) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            let b = src_px[0];
            let g = src_px[1];
            let r = src_px[2];
            let a = if force_opaque_alpha { 255 } else { src_px[3] };

            dst_px[0] = r.wrapping_sub(prev_r);
            dst_px[1] = g.wrapping_sub(prev_g);
            dst_px[2] = b.wrapping_sub(prev_b);
            dst_px[3] = a.wrapping_sub(prev_a);

            prev_r = r;
            prev_g = g;
            prev_b = b;
            prev_a = a;
        }

        encoder
            .write_all(&filtered_row)
            .context("zlib deflate scanline write failed")?;
    }

    let idat = encoder.finish().context("zlib deflate finish failed")?;

    let mut png = Vec::with_capacity(PNG_SIGNATURE.len() + 25 + 12 + idat.len() + 12);
    png.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth: 8 bits/channel
    ihdr[9] = 6; // color type: Truecolor with alpha (RGBA)
    ihdr[10] = 0; // compression method: deflate
    ihdr[11] = 0; // filter method: adaptive
    ihdr[12] = 0; // interlace: none
    write_png_chunk(&mut png, b"IHDR", &ihdr)?;
    write_png_chunk(&mut png, b"IDAT", &idat)?;
    write_png_chunk(&mut png, b"IEND", &[])?;

    Ok(Bytes::from(png))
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
    let mut scaled = vec![0u8; out_stride * (out_h as usize)];
    for dy in 0..out_h {
        let sy = ((u64::from(dy) * u64::from(src_h)) / u64::from(out_h)).min(u64::from(src_h - 1))
            as usize;
        let src_row = &bgra[sy * stride..sy * stride + src_row_bytes];
        let dst_row = &mut scaled[(dy as usize) * out_stride..(dy as usize + 1) * out_stride];
        for dx in 0..out_w {
            let sx = ((u64::from(dx) * u64::from(src_w)) / u64::from(out_w))
                .min(u64::from(src_w - 1)) as usize;
            let s0 = sx * 4;
            let d0 = (dx as usize) * 4;
            dst_row[d0..d0 + 4].copy_from_slice(&src_row[s0..s0 + 4]);
        }
    }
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
    let payload = encode_bgra_to_png_inner(&buf, out_w, out_h, out_stride, true)?;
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

/// Pure-Rust 250ms visual-stillness debouncer matching macOS Vela's Hybrid Still-Sharpness rules.
///
/// - Zero hot-path cost during motion: [`Self::on_motion_frame`] only updates integer metadata
///   and the quiet timer without touching pixel data.
/// - Fires [`Self::should_emit_still`] at most once per `(gop_id, frame_id)` after `>= idle_delay`
///   of stillness, never re-emitting for the same frame and resetting cleanly on new motion or
///   [`Self::reset`].
#[derive(Clone, Debug)]
pub struct StillFrameDebouncer {
    idle_delay: Duration,
    last_motion_at: Option<Instant>,
    last_gop_id: u32,
    last_frame_id: u32,
    last_emitted: Option<(u32, u32)>,
}

impl Default for StillFrameDebouncer {
    fn default() -> Self {
        Self::new()
    }
}

impl StillFrameDebouncer {
    /// Creates a debouncer with the standard 250ms idle threshold.
    pub fn new() -> Self {
        Self::with_delay(STILL_IDLE_DELAY)
    }

    /// Creates a debouncer with a custom idle threshold (useful in unit tests).
    pub fn with_delay(idle_delay: Duration) -> Self {
        Self {
            idle_delay,
            last_motion_at: None,
            last_gop_id: 0,
            last_frame_id: 0,
            last_emitted: None,
        }
    }

    /// Records an emitted motion video frame and resets the visual-stillness timer.
    #[inline]
    pub fn on_motion_frame(&mut self, gop_id: u32, frame_id: u32, now: Instant) {
        self.last_motion_at = Some(now);
        self.last_gop_id = gop_id;
        self.last_frame_id = frame_id;
    }

    /// Returns `Some((gop_id, frame_id))` ONCE when `now` is at least `idle_delay` past the last
    /// recorded motion frame and that exact `(gop_id, frame_id)` has not yet been emitted.
    #[inline]
    pub fn should_emit_still(&mut self, now: Instant) -> Option<(u32, u32)> {
        let last_at = self.last_motion_at?;
        let candidate = (self.last_gop_id, self.last_frame_id);
        if self.last_emitted == Some(candidate) {
            return None;
        }
        let elapsed = now.checked_duration_since(last_at)?;
        if elapsed >= self.idle_delay {
            self.last_emitted = Some(candidate);
            Some(candidate)
        } else {
            None
        }
    }

    /// Clears all motion and emission history (call when the capture stream restarts).
    pub fn reset(&mut self) {
        self.last_motion_at = None;
        self.last_gop_id = 0;
        self.last_frame_id = 0;
        self.last_emitted = None;
    }

    /// Returns the configured idle delay.
    pub fn idle_delay(&self) -> Duration {
        self.idle_delay
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            let calc_crc = crc32_png(&chunk_type, data);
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

    /// Reconstructs RGBA pixels from zlib-compressed PNG scanlines (supporting None + Sub filters).
    fn decode_png_rgba(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let (w, h, color_type, idat) = parse_and_verify_png(png);
        assert_eq!(color_type, 6, "expected RGBA color type 6");
        let mut raw = Vec::new();
        ZlibDecoder::new(idat.as_slice())
            .read_to_end(&mut raw)
            .expect("zlib decompress IDAT");

        let row_bytes = (w as usize) * 4;
        assert_eq!(raw.len(), (h as usize) * (1 + row_bytes));

        let mut rgba = vec![0u8; (h as usize) * row_bytes];
        for y in 0..(h as usize) {
            let filter = raw[y * (1 + row_bytes)];
            let src = &raw[y * (1 + row_bytes) + 1..(y + 1) * (1 + row_bytes)];
            let dst = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
            match filter {
                0 => dst.copy_from_slice(src),
                1 => {
                    for i in 0..row_bytes {
                        let left = if i >= 4 { dst[i - 4] } else { 0 };
                        dst[i] = src[i].wrapping_add(left);
                    }
                }
                other => panic!("unexpected PNG filter byte {other}"),
            }
        }
        (w, h, rgba)
    }

    #[test]
    fn encode_bgra_to_png_roundtrips_pixels_with_padded_stride() {
        // 4x3 BGRA image with 8 bytes of row padding (stride = 24 instead of 16)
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
        // Simulated 640x360 desktop frame with solid editor background + horizontal bars + text-like stripes.
        let w = 640u32;
        let h = 360u32;
        let stride = (w as usize) * 4;
        let mut bgra = vec![0u8; stride * (h as usize)];
        for y in 0..h {
            for x in 0..w {
                let off = (y as usize) * stride + (x as usize) * 4;
                let (b, g, r) = if y < 32 {
                    (40, 38, 36) // titlebar
                } else if x < 120 {
                    (32, 30, 28) // sidebar
                } else if y % 18 == 0 && (x % 7 == 0 || x % 7 == 1) {
                    (220, 220, 220) // crisp text strokes
                } else {
                    (24, 24, 24) // editor canvas
                };
                bgra[off] = b;
                bgra[off + 1] = g;
                bgra[off + 2] = r;
                bgra[off + 3] = 255;
            }
        }

        let raw_bytes = (w * h * 4) as usize;
        let png = encode_bgra_to_png(&bgra, w, h, stride).expect("encode desktop PNG");
        // Sub filter + deflate fast must compress far better than 10x on a UI frame.
        assert!(
            png.len() * 10 < raw_bytes,
            "expected >=10x compression on desktop UI frame, got {} vs raw {}",
            png.len(),
            raw_bytes
        );

        let (dw, dh, decoded) = decode_png_rgba(&png);
        assert_eq!((dw, dh), (w, h));
        // Spot-check titlebar pixel (0,0) and text pixel
        assert_eq!(&decoded[0..4], &[36, 38, 40, 255]);
    }

    #[test]
    fn encode_bgra_to_png_rejects_invalid_dimensions_and_short_buffers() {
        assert!(encode_bgra_to_png(&[0u8; 16], 0, 2, 8).is_err());
        assert!(encode_bgra_to_png(&[0u8; 16], 2, 0, 8).is_err());
        assert!(encode_bgra_to_png(&[0u8; 16], 4, 2, 12).is_err()); // stride < w*4
        assert!(encode_bgra_to_png(&[0u8; 12], 2, 2, 8).is_err()); // truncated
    }

    #[test]
    fn build_still_frame_png_caps_4k_and_forces_opaque_alpha() {
        // 3200x1800 solid frame with alpha = 0 (like GDI GetDIBits)
        let src_w = 3200u32;
        let src_h = 1800u32;
        let stride = (src_w as usize) * 4;
        let mut bgra = vec![0u8; stride * (src_h as usize)];
        for px in bgra.as_chunks_mut::<4>().0 {
            px[0] = 10; // B
            px[1] = 20; // G
            px[2] = 30; // R
            px[3] = 0; // A (zero from GDI)
        }

        let still = build_still_frame_png(7, 42, &bgra, src_w, src_h, stride, STILL_MAX_LONG_EDGE)
            .expect("build still frame");
        assert_eq!(still.header.gop_id, 7);
        assert_eq!(still.header.frame_id, 42);
        assert_eq!(still.header.width, 2560);
        assert_eq!(still.header.height, 1440);
        assert_eq!(still.header.format, StillFormat::Png);
        assert!(still.payload.len() <= STILL_MAX_PAYLOAD_BYTES);

        let (dw, dh, rgba) = decode_png_rgba(&still.payload);
        assert_eq!((dw, dh), (2560, 1440));
        assert_eq!(&rgba[0..4], &[30, 20, 10, 255]);
    }

    #[test]
    fn still_frame_debouncer_enforces_250ms_threshold_dedup_and_reset() {
        let t0 = Instant::now();
        let mut debouncer = StillFrameDebouncer::new();

        // Never fires before any motion frame is observed.
        assert_eq!(debouncer.should_emit_still(t0), None);
        assert_eq!(
            debouncer.should_emit_still(t0 + Duration::from_secs(1)),
            None
        );

        // Motion frame arrives at t0.
        debouncer.on_motion_frame(1, 10, t0);
        assert_eq!(
            debouncer.should_emit_still(t0 + Duration::from_millis(249)),
            None
        );

        // New motion at +200ms resets the quiet timer!
        let t1 = t0 + Duration::from_millis(200);
        debouncer.on_motion_frame(1, 11, t1);
        assert_eq!(
            debouncer.should_emit_still(t0 + Duration::from_millis(300)),
            None
        );
        assert_eq!(
            debouncer.should_emit_still(t1 + Duration::from_millis(249)),
            None
        );

        // At +250ms after t1, emits ONCE for (1, 11).
        let t2 = t1 + Duration::from_millis(250);
        assert_eq!(debouncer.should_emit_still(t2), Some((1, 11)));
        // Never re-emits for the same (gop_id, frame_id), even much later.
        assert_eq!(debouncer.should_emit_still(t2), None);
        assert_eq!(
            debouncer.should_emit_still(t2 + Duration::from_secs(5)),
            None
        );

        // New motion frame (same GOP, new frame_id) arms debouncer again.
        let t3 = t2 + Duration::from_secs(1);
        debouncer.on_motion_frame(1, 12, t3);
        assert_eq!(
            debouncer.should_emit_still(t3 + Duration::from_millis(250)),
            Some((1, 12))
        );
        assert_eq!(
            debouncer.should_emit_still(t3 + Duration::from_millis(500)),
            None
        );

        // Stream restart reset allows re-emitting even if frame IDs restart at (1, 1).
        debouncer.reset();
        assert_eq!(
            debouncer.should_emit_still(t3 + Duration::from_secs(2)),
            None
        );
        let t4 = t3 + Duration::from_secs(2);
        debouncer.on_motion_frame(1, 1, t4);
        assert_eq!(
            debouncer.should_emit_still(t4 + Duration::from_millis(250)),
            Some((1, 1))
        );
    }
}
