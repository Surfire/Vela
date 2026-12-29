//! Shared, zero-C-dependency PNG encoder (table-driven CRC-32 + Sub scanline filter + `flate2`)
//! and native Windows Imaging Component (WIC) JPEG encoder (`IWICImagingFactory` +
//! `GUID_ContainerFormatJpeg` / `CLSID_WICJpegEncoder`) used by crisp still frames
//! (`capture/still_worker.rs`), cursor shapes (`cursor.rs`), and display/window thumbnails
//! (`windows_mgr.rs`).

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::Write;

/// Standard 8-byte PNG file signature.
pub const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Standard 2-byte JPEG Start-Of-Image (SOI) marker (`0xFF 0xD8`).
pub const JPEG_SOI_MARKER: [u8; 2] = [0xFF, 0xD8];

/// Compact JPEG quality for display switcher thumbnails (matching macOS Q0.82/0.85 balance).
pub const DISPLAY_THUMBNAIL_JPEG_QUALITY: f32 = 0.82;

/// Compact JPEG quality for multi-window overview thumbnails (matching macOS Q0.72).
pub const WINDOW_THUMBNAIL_JPEG_QUALITY: f32 = 0.72;

/// Encoded thumbnail format chosen by [`encode_bgra_thumbnail`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbnailImageFormat {
    Jpeg,
    PngFallback,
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

/// Computes IEEE 802.3 CRC-32 over a PNG chunk type and payload.
#[inline]
pub fn crc32_png(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in chunk_type {
        crc = CRC32_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    for &b in data {
        crc = CRC32_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Appends one complete length-prefixed, CRC-checked PNG chunk to `out`.
pub fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).context("PNG chunk exceeds 4 GiB limit")?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_png(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(())
}

fn assemble_png(width: u32, height: u32, color_type: u8, idat: &[u8]) -> Result<Vec<u8>> {
    // 8 (sig) + 25 (IHDR) + 13 (sRGB) + (12 + idat.len()) (IDAT) + 12 (IEND)
    let mut png = Vec::with_capacity(PNG_SIGNATURE.len() + 25 + 13 + 12 + idat.len() + 12);
    png.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth: 8 bits/channel
    ihdr[9] = color_type; // 2 = Truecolor (RGB24), 6 = Truecolor with alpha (RGBA32)
    ihdr[10] = 0; // compression method: deflate
    ihdr[11] = 0; // filter method: adaptive
    ihdr[12] = 0; // interlace: none
    write_png_chunk(&mut png, b"IHDR", &ihdr)?;
    // Tag every PNG explicitly as standard sRGB (Perceptual intent = 0) immediately after IHDR
    // so macOS/Android/Windows match SDR video color space with zero gamma/brightness jump.
    write_png_chunk(&mut png, b"sRGB", &[0u8])?;
    write_png_chunk(&mut png, b"IDAT", idat)?;
    write_png_chunk(&mut png, b"IEND", &[])?;
    Ok(png)
}

/// Encodes a top-down BGRA8 pixel buffer into a lossless PNG byte stream using
/// PNG `Sub` scanline filtering (filter type 1) and `flate2` `Compression::fast()`.
///
/// - When `force_opaque_alpha == true`, emits PNG color type 2 (Truecolor RGB24, 3 B/px),
///   dropping the redundant opaque alpha byte to cut raw scanline bytes and deflate CPU by 25%.
/// - When `force_opaque_alpha == false`, emits PNG color type 6 (Truecolor + alpha RGBA32, 4 B/px).
///
/// Streams one scanline at a time (`O(width)` scratch memory).
pub fn encode_bgra_to_png(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    force_opaque_alpha: bool,
) -> Result<Bytes> {
    if width == 0 || height == 0 {
        bail!("invalid PNG dimensions: {width}x{height}");
    }
    let w = usize::try_from(width).context("width overflow")?;
    let h = usize::try_from(height).context("height overflow")?;
    let src_row_bytes = w.checked_mul(4).context("row byte size overflow")?;
    if stride < src_row_bytes {
        bail!("BGRA stride {stride} is smaller than width*4 ({src_row_bytes})");
    }
    let required = (h - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(src_row_bytes))
        .context("BGRA buffer size overflow")?;
    if bgra.len() < required {
        bail!(
            "BGRA buffer too short: got {} bytes, need at least {required}",
            bgra.len()
        );
    }

    if force_opaque_alpha {
        let dst_row_bytes = w.checked_mul(3).context("RGB24 row byte size overflow")?;
        let raw_total = h.saturating_mul(1 + dst_row_bytes);
        let mut encoder = ZlibEncoder::new(
            Vec::with_capacity(raw_total / 8 + 1024),
            Compression::fast(),
        );

        let mut filtered_row = vec![0u8; 1 + dst_row_bytes];
        filtered_row[0] = 1; // PNG Filter Type 1: Sub (bpp = 3)

        for y in 0..h {
            let src_row = &bgra[y * stride..y * stride + src_row_bytes];
            let mut prev_r = 0u8;
            let mut prev_g = 0u8;
            let mut prev_b = 0u8;

            let dst = &mut filtered_row[1..];
            for (src_px, dst_px) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<3>().0.iter_mut())
            {
                let b = src_px[0];
                let g = src_px[1];
                let r = src_px[2];

                dst_px[0] = r.wrapping_sub(prev_r);
                dst_px[1] = g.wrapping_sub(prev_g);
                dst_px[2] = b.wrapping_sub(prev_b);

                prev_r = r;
                prev_g = g;
                prev_b = b;
            }

            encoder
                .write_all(&filtered_row)
                .context("zlib deflate RGB24 scanline write failed")?;
        }

        let idat = encoder.finish().context("zlib deflate finish failed")?;
        let png = assemble_png(width, height, 2, &idat)?;
        return Ok(Bytes::from(png));
    }

    let raw_total = h.saturating_mul(1 + src_row_bytes);
    let mut encoder = ZlibEncoder::new(
        Vec::with_capacity(raw_total / 8 + 1024),
        Compression::fast(),
    );

    let mut filtered_row = vec![0u8; 1 + src_row_bytes];
    filtered_row[0] = 1; // PNG Filter Type 1: Sub (bpp = 4)

    for y in 0..h {
        let src_row = &bgra[y * stride..y * stride + src_row_bytes];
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
            let a = src_px[3];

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
    let png = assemble_png(width, height, 6, &idat)?;
    Ok(Bytes::from(png))
}

/// Encodes a tightly packed top-down RGBA8 pixel buffer into a compact zlib-compressed PNG
/// using PNG `Sub` scanline filtering and `flate2` `Compression::fast()`.
pub fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        bail!("invalid PNG dimensions: {width}x{height}");
    }
    let w = usize::try_from(width).context("width overflow")?;
    let h = usize::try_from(height).context("height overflow")?;
    let row_bytes = w.checked_mul(4).context("row byte size overflow")?;
    let expected = row_bytes.checked_mul(h).context("RGBA size overflow")?;
    if rgba.len() < expected {
        bail!(
            "RGBA buffer too short: got {} bytes, need at least {expected}",
            rgba.len()
        );
    }

    let mut encoder = ZlibEncoder::new(Vec::with_capacity(expected / 4 + 128), Compression::fast());
    let mut filtered_row = vec![0u8; 1 + row_bytes];
    filtered_row[0] = 1; // PNG Filter Type 1: Sub (bpp = 4)

    for y in 0..h {
        let src_row = &rgba[y * row_bytes..(y + 1) * row_bytes];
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
            let r = src_px[0];
            let g = src_px[1];
            let b = src_px[2];
            let a = src_px[3];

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
            .context("zlib deflate RGBA scanline write failed")?;
    }

    let idat = encoder.finish().context("zlib deflate finish failed")?;
    assemble_png(width, height, 6, &idat)
}

/// Returns `true` when `bytes` starts with a valid JPEG SOI (`0xFF 0xD8 0xFF`) and ends with EOI
/// (`0xFF 0xD9`).
pub fn is_valid_jpeg_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 5
        && bytes[0] == 0xFF
        && bytes[1] == 0xD8
        && bytes[2] == 0xFF
        && bytes[bytes.len() - 2] == 0xFF
        && bytes[bytes.len() - 1] == 0xD9
}

/// Strips the alpha channel from a top-down BGRA8 pixel buffer into tightly packed `24bppBGR`
/// scanlines required by Windows WIC's native JPEG encoder (`GUID_WICPixelFormat24bppBGR`).
pub fn bgra_to_bgr24(bgra: &[u8], width: u32, height: u32, stride: usize) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        bail!("invalid JPEG dimensions: {width}x{height}");
    }
    let w = usize::try_from(width).context("width overflow")?;
    let h = usize::try_from(height).context("height overflow")?;
    let src_row_bytes = w.checked_mul(4).context("BGRA row byte overflow")?;
    if stride < src_row_bytes {
        bail!("BGRA stride {stride} is smaller than width*4 ({src_row_bytes})");
    }
    let required = (h - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(src_row_bytes))
        .context("BGRA buffer size overflow")?;
    if bgra.len() < required {
        bail!(
            "BGRA buffer too short: got {} bytes, need at least {required}",
            bgra.len()
        );
    }

    let dst_row_bytes = w.checked_mul(3).context("BGR24 row byte overflow")?;
    let dst_total = dst_row_bytes
        .checked_mul(h)
        .context("BGR24 size overflow")?;
    let mut out = vec![0u8; dst_total];
    for y in 0..h {
        let src_row = &bgra[y * stride..y * stride + src_row_bytes];
        let dst_row = &mut out[y * dst_row_bytes..(y + 1) * dst_row_bytes];
        for (src_px, dst_px) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<3>().0.iter_mut())
        {
            dst_px[0] = src_px[0];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[2];
        }
    }
    Ok(out)
}

/// Clamps JPEG quality into the valid WIC `ImageQuality` range `[0.1, 1.0]`.
pub fn clamp_jpeg_quality(quality: f32) -> f32 {
    if quality.is_finite() {
        quality.clamp(0.1, 1.0)
    } else {
        DISPLAY_THUMBNAIL_JPEG_QUALITY
    }
}

/// Encodes a top-down BGRA8 pixel buffer into a compact JPEG stream via native Windows Imaging
/// Component (`IWICImagingFactory` + `GUID_ContainerFormatJpeg` / `CLSID_WICJpegEncoder`).
/// Returns `Err` on non-Windows targets so callers fall back cleanly to PNG in cross-platform tests.
pub fn encode_bgra_to_jpeg(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    quality: f32,
) -> Result<Vec<u8>> {
    let clamped_q = clamp_jpeg_quality(quality);
    #[cfg(windows)]
    {
        wic_jpeg::encode_bgra_to_jpeg_wic(bgra, width, height, stride, clamped_q)
    }
    #[cfg(not(windows))]
    {
        let _ = (bgra, width, height, stride, clamped_q);
        bail!("WIC JPEG encoder is only available on Windows")
    }
}

/// Encodes a BGRA8 thumbnail using `jpeg_encoder` first, transparently falling back to lossless
/// opaque PNG (`encode_bgra_to_png(..., force_opaque_alpha = true)`) if JPEG encoding fails or
/// returns malformed output.
pub fn encode_bgra_thumbnail_with<J>(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    jpeg_quality: f32,
    jpeg_encoder: J,
) -> Result<(Vec<u8>, ThumbnailImageFormat)>
where
    J: FnOnce(&[u8], u32, u32, usize, f32) -> Result<Vec<u8>>,
{
    let q = clamp_jpeg_quality(jpeg_quality);
    if let Ok(jpeg) = jpeg_encoder(bgra, width, height, stride, q)
        && is_valid_jpeg_bytes(&jpeg)
    {
        return Ok((jpeg, ThumbnailImageFormat::Jpeg));
    }
    let png = encode_bgra_to_png(bgra, width, height, stride, true)?;
    Ok((png.to_vec(), ThumbnailImageFormat::PngFallback))
}

/// Encodes a top-down BGRA8 thumbnail as compact native Windows WIC JPEG (`quality` in
/// `[0.1, 1.0]`), falling back cleanly to opaque PNG on non-Windows tests or WIC failure.
pub fn encode_bgra_thumbnail(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    jpeg_quality: f32,
) -> Result<(Vec<u8>, ThumbnailImageFormat)> {
    encode_bgra_thumbnail_with(
        bgra,
        width,
        height,
        stride,
        jpeg_quality,
        encode_bgra_to_jpeg,
    )
}

#[cfg(windows)]
mod wic_jpeg {
    use super::{bgra_to_bgr24, is_valid_jpeg_bytes};
    use anyhow::{Context, Result, anyhow, bail};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, CLSID_WICJpegEncoder, GUID_ContainerFormatJpeg,
        GUID_WICPixelFormat24bppBGR, IWICBitmapEncoder, IWICBitmapFrameEncode, IWICImagingFactory,
        WICBitmapEncoderNoCache,
    };
    use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::SHCreateMemStream;
    use windows::core::PWSTR;

    struct CoGuard(bool);
    impl Drop for CoGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    pub fn encode_bgra_to_jpeg_wic(
        bgra: &[u8],
        width: u32,
        height: u32,
        stride: usize,
        quality: f32,
    ) -> Result<Vec<u8>> {
        let bgr24 = bgra_to_bgr24(bgra, width, height, stride)?;
        let bgr_stride = width
            .checked_mul(3)
            .ok_or_else(|| anyhow!("BGR24 stride overflow"))?;

        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _co = if hr == S_OK || hr == S_FALSE {
            CoGuard(true)
        } else if hr == RPC_E_CHANGED_MODE {
            CoGuard(false)
        } else {
            bail!("CoInitializeEx failed for WIC JPEG encoder: 0x{:08x}", hr.0);
        };

        // Release every WIC/COM interface strictly before `_co` drops and calls `CoUninitialize()`.
        (|| -> Result<Vec<u8>> {
            let factory: IWICImagingFactory =
                unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                    .context("CoCreateInstance(CLSID_WICImagingFactory) failed")?;
            let stream = unsafe { SHCreateMemStream(None) }
                .ok_or_else(|| anyhow!("SHCreateMemStream returned null"))?;

            let encoder: IWICBitmapEncoder = unsafe {
                factory
                    .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                    .or_else(|_| {
                        CoCreateInstance(&CLSID_WICJpegEncoder, None, CLSCTX_INPROC_SERVER)
                    })
            }
            .context("WIC JPEG encoder creation failed")?;

            unsafe { encoder.Initialize(&stream, WICBitmapEncoderNoCache) }
                .context("IWICBitmapEncoder::Initialize failed")?;

            let mut frame_opt: Option<IWICBitmapFrameEncode> = None;
            let mut props_opt: Option<IPropertyBag2> = None;
            unsafe { encoder.CreateNewFrame(&mut frame_opt, &mut props_opt) }
                .context("IWICBitmapEncoder::CreateNewFrame failed")?;
            let frame =
                frame_opt.ok_or_else(|| anyhow!("WIC CreateNewFrame returned null frame"))?;

            if let Some(props) = props_opt.as_ref() {
                let mut prop_name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
                let option = PROPBAG2 {
                    pstrName: PWSTR::from_raw(prop_name.as_mut_ptr()),
                    ..Default::default()
                };
                let val = VARIANT::from(quality);
                let _ = unsafe { props.Write(1, &option, &val) };
            }

            unsafe { frame.Initialize(props_opt.as_ref()) }
                .context("IWICBitmapFrameEncode::Initialize failed")?;
            unsafe { frame.SetSize(width, height) }
                .context("IWICBitmapFrameEncode::SetSize failed")?;

            let mut pixel_format = GUID_WICPixelFormat24bppBGR;
            unsafe { frame.SetPixelFormat(&mut pixel_format) }
                .context("IWICBitmapFrameEncode::SetPixelFormat failed")?;
            if pixel_format != GUID_WICPixelFormat24bppBGR {
                bail!("WIC JPEG encoder negotiated unsupported pixel format");
            }

            unsafe { frame.WritePixels(height, bgr_stride, &bgr24) }
                .context("IWICBitmapFrameEncode::WritePixels failed")?;
            unsafe { frame.Commit() }.context("IWICBitmapFrameEncode::Commit failed")?;
            unsafe { encoder.Commit() }.context("IWICBitmapEncoder::Commit failed")?;

            let mut stat = STATSTG::default();
            unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }.context("IStream::Stat failed")?;
            let total_size =
                usize::try_from(stat.cbSize).context("WIC JPEG stream size overflow")?;
            if !(5..=16 * 1024 * 1024).contains(&total_size) {
                bail!("unexpected WIC JPEG payload size: {total_size}");
            }
            unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.context("IStream::Seek failed")?;

            let mut out = vec![0u8; total_size];
            let mut offset = 0usize;
            while offset < total_size {
                let mut read_bytes = 0u32;
                let chunk = (total_size - offset).min(u32::MAX as usize) as u32;
                let read_hr = unsafe {
                    stream.Read(
                        out[offset..].as_mut_ptr().cast(),
                        chunk,
                        Some(&mut read_bytes),
                    )
                };
                if read_hr.is_err() {
                    return Err(windows::core::Error::from(read_hr))
                        .context("IStream::Read failed");
                }
                if read_bytes == 0 {
                    break;
                }
                offset += read_bytes as usize;
            }
            out.truncate(offset);
            if !is_valid_jpeg_bytes(&out) {
                bail!(
                    "WIC JPEG output failed SOI/EOI validation ({} bytes)",
                    out.len()
                );
            }
            Ok(out)
        })()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::ZlibDecoder;
    use std::io::Read;

    #[test]
    fn encodes_rgba_and_bgra_to_identical_decoded_pixels() {
        let rgba = [
            10u8, 20, 30, 255, 40, 50, 60, 128, // row 0
            70, 80, 90, 200, 100, 110, 120, 255, // row 1
        ];
        let bgra = [
            30u8, 20, 10, 255, 60, 50, 40, 128, // row 0
            90, 80, 70, 200, 120, 110, 100, 255, // row 1
        ];

        let png_rgba = encode_rgba_to_png(&rgba, 2, 2).unwrap();
        let png_bgra = encode_bgra_to_png(&bgra, 2, 2, 8, false).unwrap();
        assert_eq!(png_rgba, png_bgra.as_ref());
        assert_eq!(&png_rgba[..8], &PNG_SIGNATURE);

        // Verify sRGB chunk (13 bytes) sits immediately after IHDR (25 bytes), followed by IDAT.
        let srgb_off = 8 + 4 + 4 + 13 + 4;
        assert_eq!(&png_rgba[srgb_off..srgb_off + 4], &1u32.to_be_bytes());
        assert_eq!(&png_rgba[srgb_off + 4..srgb_off + 8], b"sRGB");
        assert_eq!(png_rgba[srgb_off + 8], 0);
        let idat_off = srgb_off + 4 + 4 + 1 + 4;
        assert_eq!(&png_rgba[idat_off + 4..idat_off + 8], b"IDAT");
        let idat_len =
            u32::from_be_bytes(png_rgba[idat_off..idat_off + 4].try_into().unwrap()) as usize;
        let mut raw = Vec::new();
        ZlibDecoder::new(&png_rgba[idat_off + 8..idat_off + 8 + idat_len])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw.len(), 2 * (1 + 8));
        assert_eq!(raw[0], 1); // Sub filter
        assert_eq!(&raw[1..5], &[10, 20, 30, 255]);
    }

    #[test]
    fn force_opaque_alpha_emits_valid_rgb24_png_with_exact_sub_unfiltered_pixels() {
        // 3x2 BGRA buffer with padded stride (16 bytes/row vs 12 bytes active) and varied alpha.
        let bgra: [u8; 32] = [
            // row 0: (R=10,G=20,B=30,A=0), (R=250,G=10,B=5,A=128), (R=12,G=240,B=200,A=255), pad
            30, 20, 10, 0, 5, 10, 250, 128, 200, 240, 12, 255, 99, 99, 99, 99,
            // row 1: (R=0,G=128,B=255,A=17), (R=128,G=128,B=128,A=0), (R=255,G=0,B=1,A=255), pad
            255, 128, 0, 17, 128, 128, 128, 0, 1, 0, 255, 255, 88, 88, 88, 88,
        ];

        let png = encode_bgra_to_png(&bgra, 3, 2, 16, true).unwrap();
        assert_eq!(&png[..8], &PNG_SIGNATURE);

        // Parse & CRC-verify all PNG chunks (IHDR, sRGB, IDAT, IEND).
        let mut off = 8usize;
        let mut ihdr_data: Option<&[u8]> = None;
        let mut saw_srgb = false;
        let mut idat_data = Vec::new();
        let mut saw_iend = false;
        while off < png.len() {
            let len = u32::from_be_bytes(png[off..off + 4].try_into().unwrap()) as usize;
            let ctype: [u8; 4] = png[off + 4..off + 8].try_into().unwrap();
            let payload = &png[off + 8..off + 8 + len];
            let crc = u32::from_be_bytes(png[off + 8 + len..off + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32_png(&ctype, payload), "CRC mismatch on {ctype:?}");
            match &ctype {
                b"IHDR" => ihdr_data = Some(payload),
                b"sRGB" => {
                    assert_eq!(payload, &[0u8]);
                    saw_srgb = true;
                }
                b"IDAT" => idat_data.extend_from_slice(payload),
                b"IEND" => {
                    assert_eq!(len, 0);
                    saw_iend = true;
                }
                _ => panic!("unexpected PNG chunk {ctype:?}"),
            }
            off += 12 + len;
        }
        assert!(saw_srgb);
        assert!(saw_iend);
        let ihdr = ihdr_data.expect("missing IHDR");
        assert_eq!(u32::from_be_bytes(ihdr[0..4].try_into().unwrap()), 3);
        assert_eq!(u32::from_be_bytes(ihdr[4..8].try_into().unwrap()), 2);
        assert_eq!(ihdr[8], 8, "bit depth must be 8");
        assert_eq!(
            ihdr[9], 2,
            "force_opaque_alpha must emit PNG color type 2 (RGB24)"
        );
        assert_eq!(&ihdr[10..13], &[0, 0, 0]);

        // Inflate IDAT and undo PNG Sub filter (bpp = 3).
        let mut raw = Vec::new();
        ZlibDecoder::new(idat_data.as_slice())
            .read_to_end(&mut raw)
            .unwrap();
        let row_len = 1 + 3 * 3;
        assert_eq!(
            raw.len(),
            2 * row_len,
            "RGB24 scanlines must be 3 B/px (+1 filter byte)"
        );

        let mut decoded_rgb = Vec::with_capacity(3 * 2 * 3);
        for y in 0..2 {
            let row = &raw[y * row_len..(y + 1) * row_len];
            assert_eq!(row[0], 1, "Sub filter expected");
            let mut prev = [0u8; 3];
            for px in row[1..].as_chunks::<3>().0 {
                let r = px[0].wrapping_add(prev[0]);
                let g = px[1].wrapping_add(prev[1]);
                let b = px[2].wrapping_add(prev[2]);
                decoded_rgb.extend_from_slice(&[r, g, b]);
                prev = [r, g, b];
            }
        }
        assert_eq!(
            decoded_rgb,
            vec![
                10, 20, 30, 250, 10, 5, 12, 240, 200, // row 0 RGB
                0, 128, 255, 128, 128, 128, 255, 0, 1, // row 1 RGB
            ]
        );
    }

    #[test]
    fn png_writes_standard_srgb_chunk_immediately_after_ihdr_with_valid_crc32() {
        let bgra = [0x10u8, 0x20, 0x30, 0xFF, 0x40, 0x50, 0x60, 0xFF];
        let png = encode_bgra_to_png(&bgra, 2, 1, 8, true).unwrap();

        assert_eq!(&png[..8], &PNG_SIGNATURE);
        // Chunk 0: IHDR (len=13, total=25 bytes at offsets 8..33)
        assert_eq!(u32::from_be_bytes(png[8..12].try_into().unwrap()), 13);
        assert_eq!(&png[12..16], b"IHDR");

        // Chunk 1: sRGB (len=1, Perceptual intent=0, total=13 bytes at offsets 33..46)
        let srgb_off = 8 + 25;
        assert_eq!(
            u32::from_be_bytes(png[srgb_off..srgb_off + 4].try_into().unwrap()),
            1
        );
        assert_eq!(&png[srgb_off + 4..srgb_off + 8], b"sRGB");
        assert_eq!(png[srgb_off + 8], 0, "expected Perceptual rendering intent");
        let stored_crc = u32::from_be_bytes(png[srgb_off + 9..srgb_off + 13].try_into().unwrap());
        let expected_crc = crc32_png(b"sRGB", &[0u8]);
        assert_eq!(stored_crc, expected_crc);
        assert_eq!(stored_crc, 0xAECE_1CE9);

        // Chunk 2: IDAT immediately follows sRGB
        let idat_off = srgb_off + 13;
        assert_eq!(&png[idat_off + 4..idat_off + 8], b"IDAT");
    }

    #[test]
    fn bgra_to_bgr24_and_thumbnail_jpeg_vs_png_fallback_contract() {
        let bgra = [
            10u8, 20, 30, 0, // px 0 (alpha=0 stripped)
            40, 50, 60, 255, // px 1
        ];
        let bgr24 = bgra_to_bgr24(&bgra, 2, 1, 8).unwrap();
        assert_eq!(bgr24, vec![10, 20, 30, 40, 50, 60]);

        assert_eq!(clamp_jpeg_quality(0.72), 0.72);
        assert_eq!(clamp_jpeg_quality(0.01), 0.1);
        assert_eq!(clamp_jpeg_quality(2.5), 1.0);
        assert_eq!(clamp_jpeg_quality(f32::NAN), DISPLAY_THUMBNAIL_JPEG_QUALITY);

        // Valid JPEG bytes pass through with ThumbnailImageFormat::Jpeg.
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        assert!(is_valid_jpeg_bytes(&fake_jpeg));
        let (encoded_j, fmt_j) = encode_bgra_thumbnail_with(
            &bgra,
            2,
            1,
            8,
            WINDOW_THUMBNAIL_JPEG_QUALITY,
            |_, _, _, _, q| {
                assert!((q - WINDOW_THUMBNAIL_JPEG_QUALITY).abs() < 1e-6);
                Ok(fake_jpeg.clone())
            },
        )
        .unwrap();
        assert_eq!(fmt_j, ThumbnailImageFormat::Jpeg);
        assert_eq!(encoded_j, fake_jpeg);

        // WIC failure or malformed JPEG bytes fall back cleanly to opaque PNG.
        let (encoded_p, fmt_p) = encode_bgra_thumbnail_with(
            &bgra,
            2,
            1,
            8,
            DISPLAY_THUMBNAIL_JPEG_QUALITY,
            |_, _, _, _, _| anyhow::bail!("simulated WIC error"),
        )
        .unwrap();
        assert_eq!(fmt_p, ThumbnailImageFormat::PngFallback);
        assert_eq!(&encoded_p[..8], &PNG_SIGNATURE);

        // Malformed JPEG output also falls back cleanly to PNG.
        let (encoded_bad, fmt_bad) = encode_bgra_thumbnail_with(
            &bgra,
            2,
            1,
            8,
            DISPLAY_THUMBNAIL_JPEG_QUALITY,
            |_, _, _, _, _| Ok(vec![0x00, 0x01, 0x02]),
        )
        .unwrap();
        assert_eq!(fmt_bad, ThumbnailImageFormat::PngFallback);
        assert_eq!(&encoded_bad[..8], &PNG_SIGNATURE);

        // On Windows, verify real WIC JPEG encoder honors ImageQuality and produces compact
        // output << lossless PNG on a realistic continuous-tone + textured desktop image
        // (note: modulo-wrapping linear gradients have constant PNG Sub-filter deltas and
        // 255-amplitude sawtooth cliffs, which artificially invert PNG vs JPEG size).
        #[cfg(windows)]
        {
            let (w, h) = (384u32, 240u32);
            let mut photo = vec![0u8; (w * h * 4) as usize];
            let mut rng: u32 = 0x5EED_CAFE;
            for y in 0..h {
                let fy = (y as f32) / (h as f32);
                for x in 0..w {
                    let fx = (x as f32) / (w as f32);
                    rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let jitter = ((rng >> 24) as i32 % 17) - 8; // +-8 photographic grain
                    let b = (128.0 + 70.0 * (fx * 3.1 + fy * 1.7).sin() + jitter as f32)
                        .clamp(0.0, 255.0) as u8;
                    let g = (120.0 + 65.0 * (fx * 2.3 - fy * 2.9).cos() + jitter as f32)
                        .clamp(0.0, 255.0) as u8;
                    let r = (135.0 + 60.0 * ((fx + fy) * 2.5).sin() - jitter as f32)
                        .clamp(0.0, 255.0) as u8;
                    let i = ((y * w + x) * 4) as usize;
                    photo[i] = b;
                    photo[i + 1] = g;
                    photo[i + 2] = r;
                    photo[i + 3] = 255;
                }
            }
            let png = encode_bgra_to_png(&photo, w, h, (w * 4) as usize, true).unwrap();
            let (jpg, fmt) = encode_bgra_thumbnail(
                &photo,
                w,
                h,
                (w * 4) as usize,
                DISPLAY_THUMBNAIL_JPEG_QUALITY,
            )
            .unwrap();
            let (jpg_low, fmt_low) =
                encode_bgra_thumbnail(&photo, w, h, (w * 4) as usize, 0.45).unwrap();
            assert_eq!(fmt, ThumbnailImageFormat::Jpeg);
            assert_eq!(fmt_low, ThumbnailImageFormat::Jpeg);
            assert!(is_valid_jpeg_bytes(&jpg));
            assert!(is_valid_jpeg_bytes(&jpg_low));
            assert!(
                jpg_low.len() < jpg.len(),
                "WIC ImageQuality should shrink Q45 ({} B) below Q82 ({} B)",
                jpg_low.len(),
                jpg.len()
            );
            assert!(
                jpg.len() * 3 < png.len(),
                "WIC JPEG ({} B) should be much smaller than lossless PNG ({} B)",
                jpg.len(),
                png.len()
            );
        }
    }
}
