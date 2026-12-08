//! Shared, zero-C-dependency PNG encoder (table-driven CRC-32 + Sub scanline filter + `flate2`)
//! used by crisp still frames (`capture/still_worker.rs`), cursor shapes (`cursor.rs`), and window icons /
//! thumbnails (`windows_mgr.rs`).

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::Write;

/// Standard 8-byte PNG file signature.
pub const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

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

fn assemble_rgba_png(width: u32, height: u32, idat: &[u8]) -> Result<Vec<u8>> {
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
    write_png_chunk(&mut png, b"IDAT", idat)?;
    write_png_chunk(&mut png, b"IEND", &[])?;
    Ok(png)
}

/// Encodes a top-down BGRA8 pixel buffer into a lossless RGBA8 PNG byte stream using
/// PNG `Sub` scanline filtering (filter type 1, 4 bpp) and `flate2` `Compression::fast()`.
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

    let raw_total = h.saturating_mul(1 + row_bytes);
    let mut encoder = ZlibEncoder::new(
        Vec::with_capacity(raw_total / 8 + 1024),
        Compression::fast(),
    );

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
    let png = assemble_rgba_png(width, height, &idat)?;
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
    assemble_rgba_png(width, height, &idat)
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

        // Verify IDAT decompresses and reconstructs exact RGBA bytes.
        let idat_off = 8 + 4 + 4 + 13 + 4;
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
}
