//! 120Hz binary cursor separation tracker (`UniStreamKind::CursorUpdate = 0x06`) with
//! deterministic FNV-1a shape deduplication and a zero-dependency RGBA PNG encoder.
//!
//! Runs ONLY while a connected client advertises `supports_client_cursor == true` and emits
//! 0% idle network traffic when neither cursor position nor shape has changed.

use bytes::Bytes;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use vela_protocol::CursorUpdateHeader;

/// Maximum cursor bitmap edge length sent over the wire (matches macOS & Android LRU cache).
pub const MAX_CURSOR_DIMENSION: u32 = 64;

/// Deterministic 64-bit FNV-1a hash matching macOS `CursorOverlayTracker.fnv1a64`.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Downscales an RGBA8 cursor bitmap when larger than `max_dim`, scaling the hotspot proportionally.
pub fn scale_rgba_cursor(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    hot_x: u32,
    hot_y: u32,
    max_dim: u32,
) -> Option<(Vec<u8>, u16, u16, u16, u16)> {
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    if src_w == 0 || src_h == 0 || max_dim == 0 || rgba.len() < expected {
        return None;
    }
    let largest = src_w.max(src_h);
    if largest <= max_dim {
        let out_w = src_w as u16;
        let out_h = src_h as u16;
        let hx = hot_x.min(src_w.saturating_sub(1)) as u16;
        let hy = hot_y.min(src_h.saturating_sub(1)) as u16;
        return Some((rgba[..expected].to_vec(), out_w, out_h, hx, hy));
    }

    let scale = f64::from(max_dim) / f64::from(largest);
    let out_w = ((f64::from(src_w) * scale).round() as u32).clamp(1, max_dim);
    let out_h = ((f64::from(src_h) * scale).round() as u32).clamp(1, max_dim);
    let mut out = vec![0u8; (out_w * out_h * 4) as usize];

    for dy in 0..out_h {
        let sy = ((u64::from(dy) * u64::from(src_h)) / u64::from(out_h)).min(u64::from(src_h - 1))
            as usize;
        for dx in 0..out_w {
            let sx = ((u64::from(dx) * u64::from(src_w)) / u64::from(out_w))
                .min(u64::from(src_w - 1)) as usize;
            let src_idx = (sy * src_w as usize + sx) * 4;
            let dst_idx = (dy as usize * out_w as usize + dx as usize) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&rgba[src_idx..src_idx + 4]);
        }
    }

    let hx = ((f64::from(hot_x) * f64::from(out_w) / f64::from(src_w)).round() as u32)
        .min(out_w.saturating_sub(1)) as u16;
    let hy = ((f64::from(hot_y) * f64::from(out_h) / f64::from(src_h)).round() as u32)
        .min(out_h.saturating_sub(1)) as u16;
    Some((out, out_w as u16, out_h as u16, hx, hy))
}

/// Encodes an RGBA8 image into a valid PNG byte stream using uncompressed zlib stored blocks.
/// Keeps `vela-win` free of extra C/compression dependencies while staying tiny (~4 KB for 32x32)
/// and sent at most once per unique cursor shape hash.
pub fn encode_rgba_png(rgba: &[u8], width: u16, height: u16) -> Option<Vec<u8>> {
    let w = usize::from(width);
    let h = usize::from(height);
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }

    // Raw PNG scanlines: 1 filter byte (0 = None) + 4*width RGBA bytes per row.
    let row_bytes = w * 4;
    let mut raw = Vec::with_capacity(h * (1 + row_bytes));
    for y in 0..h {
        raw.push(0u8);
        raw.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Zlib stream: CMF=0x78 (deflate, 32K window), FLG=0x01 (no dict, check bits).
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
    zlib.push(0x78);
    zlib.push(0x01);

    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(u8::from(is_final));
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }

    // Adler-32 checksum of raw scanlines.
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in &raw {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    let adler = (s2 << 16) | s1;
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(height as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_png(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_png(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Normalizes a screen cursor coordinate against `monitor_bounds` `(left, top, width, height)`.
/// Returns `(visible_on_monitor, x_norm, y_norm)`.
pub fn normalize_cursor_pos(
    pt_x: i32,
    pt_y: i32,
    cursor_showing: bool,
    monitor_bounds: (i32, i32, i32, i32),
) -> (bool, f32, f32) {
    let (left, top, width, height) = monitor_bounds;
    if !cursor_showing || width <= 0 || height <= 0 {
        return (false, 0.0, 0.0);
    }
    if pt_x < left || pt_x >= left + width || pt_y < top || pt_y >= top + height {
        return (false, 0.0, 0.0);
    }
    let xn = ((pt_x - left) as f32 / width as f32).clamp(0.0, 1.0);
    let yn = ((pt_y - top) as f32 / height as f32).clamp(0.0, 1.0);
    (true, xn, yn)
}

/// Background 120Hz Win32 cursor separation tracker handle.
pub struct CursorTrackerController {
    running: Arc<AtomicBool>,
}

impl Default for CursorTrackerController {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorTrackerController {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Starts polling the Win32 cursor at ~120Hz using `prefer_virtual` monitor selection,
    /// calling `on_update` ONLY when visibility, position, or cursor shape changes.
    pub fn start<F>(&self, prefer_virtual: Arc<AtomicBool>, on_update: F)
    where
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        self.start_with_bounds(
            move || crate::display::target_monitor_bounds(prefer_virtual.load(Ordering::Relaxed)),
            on_update,
        );
    }

    /// Starts polling the Win32 cursor at ~120Hz using a caller-provided monitor bounds resolver
    /// (e.g. bound to `VirtualDisplayManager::active_device_name()` with fallback),
    /// calling `on_update` ONLY when visibility, position, or cursor shape changes.
    pub fn start_with_bounds<B, F>(&self, get_bounds: B, on_update: F)
    where
        B: Fn() -> (i32, i32, i32, i32) + Send + 'static,
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let flag = Arc::clone(&self.running);
        #[cfg(windows)]
        {
            let _ = std::thread::Builder::new()
                .name("vela-win-cursor".to_string())
                .spawn(move || {
                    windows_impl::run_cursor_loop(&flag, get_bounds, on_update);
                    flag.store(false, Ordering::SeqCst);
                });
        }
        #[cfg(not(windows))]
        {
            let _ = (flag, get_bounds, on_update);
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        MAX_CURSOR_DIMENSION, encode_rgba_png, fnv1a64, normalize_cursor_pos, scale_rgba_cursor,
    };
    use bytes::Bytes;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use vela_protocol::CursorUpdateHeader;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HCURSOR, ICONINFO,
    };

    struct CachedCursorShape {
        hcursor_raw: isize,
        hot_x: u16,
        hot_y: u16,
        width: u16,
        height: u16,
        shape_hash: u64,
        png: Bytes,
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteObject(self.0.into());
                }
            }
        }
    }

    fn extract_cursor_shape(hcursor: HCURSOR) -> Option<CachedCursorShape> {
        if hcursor.is_invalid() {
            return None;
        }
        let mut icon = ICONINFO::default();
        unsafe { GetIconInfo(hcursor.into(), &mut icon) }.ok()?;
        let _color_guard = BitmapGuard(icon.hbmColor);
        let _mask_guard = BitmapGuard(icon.hbmMask);

        let hdc = unsafe { GetDC(None) };
        if hdc.is_invalid() {
            return None;
        }
        struct DcGuard(windows::Win32::Graphics::Gdi::HDC);
        impl Drop for DcGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
        let _dc_guard = DcGuard(hdc);

        let (rgba, src_w, src_h) = if !icon.hbmColor.is_invalid() {
            let mut bm = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    icon.hbmColor.into(),
                    std::mem::size_of::<BITMAP>() as i32,
                    Some((&mut bm as *mut BITMAP).cast()),
                )
            };
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
                return None;
            }
            let w = bm.bmWidth as u32;
            let h = bm.bmHeight as u32;
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            let lines = unsafe {
                GetDIBits(
                    hdc,
                    icon.hbmColor,
                    0,
                    h,
                    Some(bgra.as_mut_ptr().cast()),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            };
            if lines == 0 {
                return None;
            }
            // Convert BGRA -> RGBA and handle opaque cursors where all alpha bytes are 0.
            let any_alpha = bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
            let mut rgba = vec![0u8; bgra.len()];
            for (dst, src) in rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(bgra.as_chunks::<4>().0.iter())
            {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = if any_alpha {
                    src[3]
                } else if src[0] != 0 || src[1] != 0 || src[2] != 0 {
                    255
                } else {
                    0
                };
            }
            (rgba, w, h)
        } else if !icon.hbmMask.is_invalid() {
            // Monochrome cursor (e.g. I-beam): hbmMask has double height (top = AND mask, bottom = XOR mask).
            let mut bm = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    icon.hbmMask.into(),
                    std::mem::size_of::<BITMAP>() as i32,
                    Some((&mut bm as *mut BITMAP).cast()),
                )
            };
            if got == 0 || bm.bmWidth <= 0 || bm.bmHeight < 2 {
                return None;
            }
            let w = bm.bmWidth as u32;
            let full_h = bm.bmHeight as u32;
            let h = full_h / 2;
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(full_h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * full_h * 4) as usize];
            let lines = unsafe {
                GetDIBits(
                    hdc,
                    icon.hbmMask,
                    0,
                    full_h,
                    Some(buf.as_mut_ptr().cast()),
                    &mut bmi,
                    DIB_RGB_COLORS,
                )
            };
            if lines == 0 {
                return None;
            }
            let plane_bytes = (w * h * 4) as usize;
            let and_plane = &buf[..plane_bytes];
            let xor_plane = &buf[plane_bytes..plane_bytes * 2];
            let mut rgba = vec![0u8; plane_bytes];
            for idx in 0..(w * h) as usize {
                let p = idx * 4;
                let and_white = and_plane[p] > 127;
                let xor_white = xor_plane[p] > 127;
                match (and_white, xor_white) {
                    (false, false) => {
                        // Opaque black
                        rgba[p..p + 4].copy_from_slice(&[0, 0, 0, 255]);
                    }
                    (false, true) => {
                        // Opaque white
                        rgba[p..p + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                    (true, true) => {
                        // Invert (I-beam stem): render crisp dark gray with high contrast
                        rgba[p..p + 4].copy_from_slice(&[32, 32, 32, 230]);
                    }
                    (true, false) => {
                        // Transparent
                        rgba[p..p + 4].copy_from_slice(&[0, 0, 0, 0]);
                    }
                }
            }
            (rgba, w, h)
        } else {
            return None;
        };

        let (scaled, width, height, hot_x, hot_y) = scale_rgba_cursor(
            &rgba,
            src_w,
            src_h,
            icon.xHotspot,
            icon.yHotspot,
            MAX_CURSOR_DIMENSION,
        )?;
        let png_vec = encode_rgba_png(&scaled, width, height)?;
        let shape_hash = fnv1a64(&png_vec);
        Some(CachedCursorShape {
            hcursor_raw: hcursor.0 as isize,
            hot_x,
            hot_y,
            width,
            height,
            shape_hash,
            png: Bytes::from(png_vec),
        })
    }

    pub fn run_cursor_loop<B, F>(running: &AtomicBool, get_bounds: B, on_update: F)
    where
        B: Fn() -> (i32, i32, i32, i32) + Send + 'static,
        F: Fn(CursorUpdateHeader, Bytes) + Send + 'static,
    {
        let mut bounds = get_bounds();
        let mut last_bounds_refresh = Instant::now();
        let mut cached_shape: Option<CachedCursorShape> = None;
        let mut last_visible: Option<bool> = None;
        let mut last_x: f32 = -1.0;
        let mut last_y: f32 = -1.0;
        let mut last_sent_hash: u64 = 0;

        while running.load(Ordering::Relaxed) {
            if last_bounds_refresh.elapsed() >= Duration::from_millis(250) {
                bounds = get_bounds();
                last_bounds_refresh = Instant::now();
            }

            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetCursorInfo(&mut ci) }.is_ok() {
                let showing = (ci.flags.0 & CURSOR_SHOWING.0) != 0;
                let (visible, x_norm, y_norm) =
                    normalize_cursor_pos(ci.ptScreenPos.x, ci.ptScreenPos.y, showing, bounds);

                if visible {
                    let raw_handle = ci.hCursor.0 as isize;
                    let needs_extract = cached_shape
                        .as_ref()
                        .map(|s| s.hcursor_raw != raw_handle)
                        .unwrap_or(true);
                    if needs_extract && let Some(shape) = extract_cursor_shape(ci.hCursor) {
                        cached_shape = Some(shape);
                    }
                }

                let shape_hash = cached_shape.as_ref().map(|s| s.shape_hash).unwrap_or(0);
                let pos_changed = (x_norm - last_x).abs() > 1e-4 || (y_norm - last_y).abs() > 1e-4;
                let vis_changed = last_visible != Some(visible);
                let shape_changed = visible && shape_hash != 0 && shape_hash != last_sent_hash;

                if vis_changed || (visible && pos_changed) || shape_changed {
                    last_visible = Some(visible);
                    last_x = x_norm;
                    last_y = y_norm;
                    let include_png = shape_changed;
                    if include_png {
                        last_sent_hash = shape_hash;
                    }
                    let (hot_x, hot_y, width, height, png) = match cached_shape.as_ref() {
                        Some(s) => (
                            s.hot_x,
                            s.hot_y,
                            s.width,
                            s.height,
                            if include_png {
                                s.png.clone()
                            } else {
                                Bytes::new()
                            },
                        ),
                        None => (0, 0, 0, 0, Bytes::new()),
                    };
                    let hdr = CursorUpdateHeader {
                        visible,
                        hot_x,
                        hot_y,
                        width,
                        height,
                        x_norm,
                        y_norm,
                        shape_hash,
                        img_len: png.len() as u32,
                    };
                    on_update(hdr, png);
                }
            }

            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_matches_reference_vector() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn encodes_valid_rgba_png_and_downscales_large_cursors() {
        let big = vec![0xAAu8; 128 * 128 * 4];
        let (scaled, w, h, hx, hy) = scale_rgba_cursor(&big, 128, 128, 16, 32, 64).unwrap();
        assert_eq!((w, h, hx, hy), (64, 64, 8, 16));
        assert_eq!(scaled.len(), 64 * 64 * 4);

        let png = encode_rgba_png(&scaled, w, h).unwrap();
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn normalize_cursor_pos_clips_outside_target_monitor() {
        assert_eq!(
            normalize_cursor_pos(2000, 500, true, (1920, 0, 1920, 1080)),
            (true, 80.0 / 1920.0, 500.0 / 1080.0)
        );
        assert_eq!(
            normalize_cursor_pos(100, 500, true, (1920, 0, 1920, 1080)),
            (false, 0.0, 0.0)
        );
        assert_eq!(
            normalize_cursor_pos(2000, 500, false, (1920, 0, 1920, 1080)),
            (false, 0.0, 0.0)
        );
    }
}
