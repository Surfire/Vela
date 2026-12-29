//! Vela Remote Computer Use CLI, local IPC daemon, plugin installer, and stdio MCP server (`v0.8.0` track).

pub mod core {
    //! Open-core pure-Rust remote computer-use primitives.

    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    pub struct ApiErrorBody {
        pub code: String,
        pub message: String,
        pub retryable: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub confirm_token: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
    pub struct ApiResponse {
        pub ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub data: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub error: Option<ApiErrorBody>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub clocks: Option<telemetry::SixClocks>,
    }

    impl ApiResponse {
        pub fn ok(data: Value) -> Self {
            Self {
                ok: true,
                data: Some(data),
                error: None,
                clocks: None,
            }
        }

        pub fn ok_with_clocks(data: Value, clocks: telemetry::SixClocks) -> Self {
            Self {
                ok: true,
                data: Some(data),
                error: None,
                clocks: Some(clocks),
            }
        }

        pub fn err(code: impl Into<String>, message: impl Into<String>, retryable: bool) -> Self {
            Self {
                ok: false,
                data: None,
                error: Some(ApiErrorBody {
                    code: code.into(),
                    message: message.into(),
                    retryable,
                    confirm_token: None,
                }),
                clocks: None,
            }
        }

        pub fn confirm_required(
            confirm_token: String,
            reason: impl Into<String>,
            planned: Value,
        ) -> Self {
            Self {
                ok: false,
                data: Some(planned),
                error: Some(ApiErrorBody {
                    code: "CONFIRMATION_REQUIRED".into(),
                    message: reason.into(),
                    retryable: true,
                    confirm_token: Some(confirm_token),
                }),
                clocks: None,
            }
        }
    }

    pub mod coords {
        use serde::{Deserialize, Serialize};

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum CoordSpace {
            #[default]
            Norm1000,
            Norm01,
            Px,
        }

        impl CoordSpace {
            pub fn parse(raw: &str) -> Result<Self, String> {
                match raw.trim().to_ascii_lowercase().as_str() {
                    "norm1000" | "1000" | "grid1000" => Ok(Self::Norm1000),
                    "norm01" | "norm" | "01" => Ok(Self::Norm01),
                    "px" | "pixel" | "pixels" => Ok(Self::Px),
                    other => Err(format!(
                        "unsupported coord space '{other}' (expected norm1000 | norm01 | px)"
                    )),
                }
            }

            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::Norm1000 => "norm1000",
                    Self::Norm01 => "norm01",
                    Self::Px => "px",
                }
            }
        }

        pub fn to_wire_norm(
            x: f64,
            y: f64,
            space: CoordSpace,
            display_width: u16,
            display_height: u16,
        ) -> Result<(f32, f32), String> {
            if !x.is_finite() || !y.is_finite() {
                return Err("coordinates must be finite numbers".into());
            }
            let (nx, ny) = match space {
                CoordSpace::Norm1000 => {
                    if !(0.0..=1000.0).contains(&x) || !(0.0..=1000.0).contains(&y) {
                        return Err(format!(
                            "norm1000 coordinates ({x}, {y}) out of bounds [0, 1000]"
                        ));
                    }
                    (x / 1000.0, y / 1000.0)
                }
                CoordSpace::Norm01 => {
                    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
                        return Err(format!(
                            "norm01 coordinates ({x}, {y}) out of bounds [0.0, 1.0]"
                        ));
                    }
                    (x, y)
                }
                CoordSpace::Px => {
                    if display_width == 0 || display_height == 0 {
                        return Err(
                            "cannot convert px coordinates without known display dimensions".into(),
                        );
                    }
                    let w = f64::from(display_width);
                    let h = f64::from(display_height);
                    if x < 0.0 || y < 0.0 || x > w || y > h {
                        return Err(format!(
                            "px coordinates ({x}, {y}) out of display bounds ({display_width}x{display_height})"
                        ));
                    }
                    (x / w, y / h)
                }
            };
            Ok((nx.clamp(0.0, 1.0) as f32, ny.clamp(0.0, 1.0) as f32))
        }

        pub fn wire_norm_to_norm1000(x_norm: f32, y_norm: f32) -> (u16, u16) {
            let x = (f64::from(x_norm.clamp(0.0, 1.0)) * 1000.0).round() as u16;
            let y = (f64::from(y_norm.clamp(0.0, 1.0)) * 1000.0).round() as u16;
            (x.min(1000), y.min(1000))
        }

        /// Dual-endpoint `(x0, y0)` / `(x1, y1)` quantization of normalized `[x, y, w, h]` into
        /// `norm1000` `[x0, y0, w, h]`, eliminating independent rounding drift.
        pub fn rect_norm_to_norm1000(rect_norm: [f32; 4]) -> [u16; 4] {
            let x0_f = f64::from(rect_norm[0]).clamp(0.0, 1.0);
            let y0_f = f64::from(rect_norm[1]).clamp(0.0, 1.0);
            let x1_f = (x0_f + f64::from(rect_norm[2]).max(0.0)).clamp(x0_f, 1.0);
            let y1_f = (y0_f + f64::from(rect_norm[3]).max(0.0)).clamp(y0_f, 1.0);
            let x0 = (x0_f * 1000.0).round().clamp(0.0, 1000.0) as u16;
            let y0 = (y0_f * 1000.0).round().clamp(0.0, 1000.0) as u16;
            let x1 = (x1_f * 1000.0).round().clamp(f64::from(x0), 1000.0) as u16;
            let y1 = (y1_f * 1000.0).round().clamp(f64::from(y0), 1000.0) as u16;
            [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
        }
    }

    pub mod grid {
        use std::io::{Read, Write};

        use flate2::Compression;
        use flate2::read::ZlibDecoder;
        use flate2::write::ZlibEncoder;
        use vela_protocol::StillFormat;
        use zune_jpeg::JpegDecoder;
        use zune_jpeg::zune_core::colorspace::ColorSpace;
        use zune_jpeg::zune_core::options::DecoderOptions;

        const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

        pub fn overlay_norm1000_grid_for_format(
            bytes: &[u8],
            format: StillFormat,
        ) -> Result<Vec<u8>, String> {
            match format {
                StillFormat::Png => overlay_norm1000_grid(bytes),
                StillFormat::Jpeg => overlay_norm1000_grid_jpeg(bytes),
                StillFormat::WebP => Err("grid overlay is not supported for WebP".into()),
            }
        }

        pub fn overlay_norm1000_grid_jpeg(jpeg_bytes: &[u8]) -> Result<Vec<u8>, String> {
            if jpeg_bytes.len() < 4 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
                return Err("input is not a valid JPEG".into());
            }
            let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
            let mut decoder = JpegDecoder::new_with_options(jpeg_bytes, options);
            let mut pixels = decoder
                .decode()
                .map_err(|e| format!("JPEG decode failed: {e}"))?;
            let info = decoder
                .info()
                .ok_or_else(|| "missing JPEG header info".to_string())?;
            let width = usize::from(info.width);
            let height = usize::from(info.height);
            if width == 0 || height == 0 {
                return Err("invalid JPEG dimensions".into());
            }
            let expected = width
                .checked_mul(height)
                .and_then(|px| px.checked_mul(3))
                .ok_or_else(|| "JPEG pixel buffer size overflow".to_string())?;
            if pixels.len() < expected {
                return Err(format!(
                    "decoded JPEG buffer shorter than expected ({} < {expected})",
                    pixels.len()
                ));
            }
            draw_norm1000_overlay(&mut pixels[..expected], width, height, 3);
            encode_png(&pixels[..expected], width as u32, height as u32, 2, 3)
        }

        pub fn overlay_norm1000_grid(png_bytes: &[u8]) -> Result<Vec<u8>, String> {
            if png_bytes.len() < 33 || png_bytes[..8] != PNG_SIG {
                return Err("input is not a valid PNG".into());
            }

            let mut pos = 8usize;
            let mut width = 0u32;
            let mut height = 0u32;
            let mut bit_depth = 0u8;
            let mut color_type = 0u8;
            let mut interlace = 0u8;
            let mut idat = Vec::new();

            while pos + 12 <= png_bytes.len() {
                let len = u32::from_be_bytes(png_bytes[pos..pos + 4].try_into().unwrap()) as usize;
                let ctype = &png_bytes[pos + 4..pos + 8];
                let data_start = pos + 8;
                let data_end = data_start
                    .checked_add(len)
                    .ok_or_else(|| "PNG chunk length overflow".to_string())?;
                if data_end + 4 > png_bytes.len() {
                    return Err("truncated PNG chunk".into());
                }
                let chunk_data = &png_bytes[data_start..data_end];
                match ctype {
                    b"IHDR" if chunk_data.len() == 13 => {
                        width = u32::from_be_bytes(chunk_data[0..4].try_into().unwrap());
                        height = u32::from_be_bytes(chunk_data[4..8].try_into().unwrap());
                        bit_depth = chunk_data[8];
                        color_type = chunk_data[9];
                        interlace = chunk_data[12];
                    }
                    b"IDAT" => idat.extend_from_slice(chunk_data),
                    b"IEND" => break,
                    _ => {}
                }
                pos = data_end + 4;
            }

            if width == 0 || height == 0 || bit_depth != 8 || interlace != 0 {
                return Err(format!(
                    "unsupported PNG format for grid overlay ({width}x{height} depth={bit_depth} interlace={interlace})"
                ));
            }
            let bpp: usize = match color_type {
                2 => 3,
                6 => 4,
                other => {
                    return Err(format!(
                        "unsupported PNG color_type {other} (expected RGB=2 or RGBA=6)"
                    ));
                }
            };

            let row_bytes = (width as usize)
                .checked_mul(bpp)
                .ok_or_else(|| "PNG row size overflow".to_string())?;
            let expected_raw = (row_bytes + 1)
                .checked_mul(height as usize)
                .ok_or_else(|| "PNG buffer overflow".to_string())?;

            let mut decoder = ZlibDecoder::new(&idat[..]);
            let mut raw = Vec::with_capacity(expected_raw);
            decoder
                .read_to_end(&mut raw)
                .map_err(|e| format!("zlib inflate failed: {e}"))?;
            if raw.len() < expected_raw {
                return Err("decompressed PNG scanlines shorter than expected".into());
            }

            let mut pixels = vec![0u8; row_bytes * (height as usize)];
            for y in 0..height as usize {
                let src_row = &raw[y * (row_bytes + 1)..(y + 1) * (row_bytes + 1)];
                let filter = src_row[0];
                let filt = &src_row[1..];
                let dst_off = y * row_bytes;
                for i in 0..row_bytes {
                    let a = if i >= bpp {
                        pixels[dst_off + i - bpp]
                    } else {
                        0
                    };
                    let b = if y > 0 {
                        pixels[dst_off - row_bytes + i]
                    } else {
                        0
                    };
                    let c = if y > 0 && i >= bpp {
                        pixels[dst_off - row_bytes + i - bpp]
                    } else {
                        0
                    };
                    let val = match filter {
                        0 => filt[i],
                        1 => filt[i].wrapping_add(a),
                        2 => filt[i].wrapping_add(b),
                        3 => filt[i].wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
                        4 => filt[i].wrapping_add(paeth(a, b, c)),
                        other => return Err(format!("unknown PNG filter {other}")),
                    };
                    pixels[dst_off + i] = val;
                }
            }

            draw_norm1000_overlay(&mut pixels, width as usize, height as usize, bpp);
            encode_png(&pixels, width, height, color_type, bpp)
        }

        fn paeth(a: u8, b: u8, c: u8) -> u8 {
            let ai = i32::from(a);
            let bi = i32::from(b);
            let ci = i32::from(c);
            let p = ai + bi - ci;
            let pa = (p - ai).abs();
            let pb = (p - bi).abs();
            let pc = (p - ci).abs();
            if pa <= pb && pa <= pc {
                a
            } else if pb <= pc {
                b
            } else {
                c
            }
        }

        struct Raster<'a> {
            pixels: &'a mut [u8],
            w: usize,
            h: usize,
            bpp: usize,
        }

        impl Raster<'_> {
            fn blend_px(&mut self, x: usize, y: usize, rgb: [u8; 3], alpha: f32) {
                if x >= self.w || y >= self.h {
                    return;
                }
                let off = (y * self.w + x) * self.bpp;
                let inv = 1.0 - alpha;
                self.pixels[off] =
                    (f32::from(self.pixels[off]) * inv + f32::from(rgb[0]) * alpha).round() as u8;
                self.pixels[off + 1] = (f32::from(self.pixels[off + 1]) * inv
                    + f32::from(rgb[1]) * alpha)
                    .round() as u8;
                self.pixels[off + 2] = (f32::from(self.pixels[off + 2]) * inv
                    + f32::from(rgb[2]) * alpha)
                    .round() as u8;
                if self.bpp == 4 {
                    self.pixels[off + 3] = 255;
                }
            }

            fn draw_badge(&mut self, x0: usize, y0: usize, text: &str, bg: [u8; 3], fg: [u8; 3]) {
                let scale = if self.w >= 1200 { 2 } else { 1 };
                let pad = 2 * scale;
                let bw = text.len() * 4 * scale + pad * 2;
                let bh = 5 * scale + pad * 2;
                for dy in 0..bh {
                    for dx in 0..bw {
                        self.blend_px(x0 + dx, y0 + dy, bg, 0.78);
                    }
                }
                for (ci, ch) in text.chars().enumerate() {
                    let glyph = digit_3x5(ch);
                    let cx = x0 + pad + ci * 4 * scale;
                    let cy = y0 + pad;
                    for (row, &bits) in glyph.iter().enumerate() {
                        for col in 0..3 {
                            if (bits >> (2 - col)) & 1 == 1 {
                                for sy in 0..scale {
                                    for sx in 0..scale {
                                        self.blend_px(
                                            cx + col * scale + sx,
                                            cy + row * scale + sy,
                                            fg,
                                            0.96,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        fn draw_norm1000_overlay(pixels: &mut [u8], w: usize, h: usize, bpp: usize) {
            let mut raster = Raster { pixels, w, h, bpp };
            let cyan = [42, 209, 227];
            let dark = [12, 16, 22];

            for step in 1..10 {
                let is_mid = step == 5;
                let alpha = if is_mid { 0.58 } else { 0.34 };
                let gx = (w * step) / 10;
                let gy = (h * step) / 10;

                for y in 0..h {
                    raster.blend_px(gx, y, cyan, alpha);
                    if is_mid && gx + 1 < w {
                        raster.blend_px(gx + 1, y, cyan, alpha * 0.7);
                    }
                }
                for x in 0..w {
                    raster.blend_px(x, gy, cyan, alpha);
                    if is_mid && gy + 1 < h {
                        raster.blend_px(x, gy + 1, cyan, alpha * 0.7);
                    }
                }

                let label = format!("{}", step * 100);
                raster.draw_badge(gx.saturating_add(3), 4, &label, dark, cyan);
                raster.draw_badge(4, gy.saturating_add(3), &label, dark, cyan);
            }
        }

        fn digit_3x5(ch: char) -> [u8; 5] {
            match ch {
                '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
                '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
                '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
                '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
                '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
                '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
                '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
                '7' => [0b111, 0b001, 0b010, 0b010, 0b010],
                '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
                '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
                _ => [0, 0, 0, 0, 0],
            }
        }

        fn encode_png(
            pixels: &[u8],
            width: u32,
            height: u32,
            color_type: u8,
            bpp: usize,
        ) -> Result<Vec<u8>, String> {
            let row_bytes = (width as usize) * bpp;
            let mut raw = Vec::with_capacity((row_bytes + 1) * (height as usize));
            for y in 0..height as usize {
                raw.push(0u8);
                raw.extend_from_slice(&pixels[y * row_bytes..(y + 1) * row_bytes]);
            }

            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(&raw)
                .map_err(|e| format!("zlib deflate failed: {e}"))?;
            let compressed = enc
                .finish()
                .map_err(|e| format!("zlib finish failed: {e}"))?;

            let mut out = Vec::with_capacity(64 + compressed.len());
            out.extend_from_slice(&PNG_SIG);

            let mut ihdr = [0u8; 13];
            ihdr[0..4].copy_from_slice(&width.to_be_bytes());
            ihdr[4..8].copy_from_slice(&height.to_be_bytes());
            ihdr[8] = 8;
            ihdr[9] = color_type;
            write_chunk(&mut out, b"IHDR", &ihdr);
            write_chunk(&mut out, b"IDAT", &compressed);
            write_chunk(&mut out, b"IEND", &[]);
            Ok(out)
        }

        fn write_chunk(dst: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
            dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
            dst.extend_from_slice(chunk_type);
            dst.extend_from_slice(data);
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(chunk_type);
            hasher.update(data);
            dst.extend_from_slice(&hasher.finalize().to_be_bytes());
        }
    }

    pub mod keymap {
        pub const MOD_SHIFT: u32 = 0x01;
        pub const MOD_CTRL: u32 = 0x02;
        pub const MOD_ALT: u32 = 0x04;
        pub const MOD_CMD: u32 = 0x08;

        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct KeyCombo {
            pub mac_keycode: u16,
            pub modifiers: u32,
            pub canonical: String,
            pub is_enter: bool,
        }

        pub fn parse_key_combo(spec: &str) -> Result<KeyCombo, String> {
            let trimmed = spec.trim();
            if trimmed.is_empty() {
                return Err("empty key combo".into());
            }

            let mut modifiers: u32 = 0;
            let mut main_key: Option<(u16, String)> = None;

            for raw_part in trimmed.split('+') {
                let part = raw_part.trim().to_ascii_lowercase();
                if part.is_empty() {
                    continue;
                }
                match part.as_str() {
                    "shift" => modifiers |= MOD_SHIFT,
                    "ctrl" | "control" => modifiers |= MOD_CTRL,
                    "alt" | "opt" | "option" => modifiers |= MOD_ALT,
                    "cmd" | "command" | "meta" | "super" | "win" => modifiers |= MOD_CMD,
                    other => {
                        if main_key.is_some() {
                            return Err(format!(
                                "key combo '{spec}' specifies multiple primary keys"
                            ));
                        }
                        let code = lookup_mac_keycode(other).ok_or_else(|| {
                            format!("unknown key name '{other}' in combo '{spec}'")
                        })?;
                        main_key = Some((code, other.to_string()));
                    }
                }
            }

            let (mac_keycode, key_label) = main_key.ok_or_else(|| {
                format!("key combo '{spec}' has modifiers only and no primary key")
            })?;

            let mut parts = Vec::new();
            if (modifiers & MOD_CMD) != 0 {
                parts.push("cmd");
            }
            if (modifiers & MOD_CTRL) != 0 {
                parts.push("ctrl");
            }
            if (modifiers & MOD_ALT) != 0 {
                parts.push("alt");
            }
            if (modifiers & MOD_SHIFT) != 0 {
                parts.push("shift");
            }
            parts.push(&key_label);
            let canonical = parts.join("+");
            let is_enter = mac_keycode == 36 || mac_keycode == 76;

            Ok(KeyCombo {
                mac_keycode,
                modifiers,
                canonical,
                is_enter,
            })
        }

        pub fn lookup_mac_keycode(name: &str) -> Option<u16> {
            match name {
                "a" => Some(0x00),
                "s" => Some(0x01),
                "d" => Some(0x02),
                "f" => Some(0x03),
                "h" => Some(0x04),
                "g" => Some(0x05),
                "z" => Some(0x06),
                "x" => Some(0x07),
                "c" => Some(0x08),
                "v" => Some(0x09),
                "b" => Some(0x0B),
                "q" => Some(0x0C),
                "w" => Some(0x0D),
                "e" => Some(0x0E),
                "r" => Some(0x0F),
                "y" => Some(0x10),
                "t" => Some(0x11),
                "1" => Some(0x12),
                "2" => Some(0x13),
                "3" => Some(0x14),
                "4" => Some(0x15),
                "6" => Some(0x16),
                "5" => Some(0x17),
                "=" | "equal" | "plus" => Some(0x18),
                "9" => Some(0x19),
                "7" => Some(0x1A),
                "-" | "minus" => Some(0x1B),
                "8" => Some(0x1C),
                "0" => Some(0x1D),
                "]" | "rbracket" => Some(0x1E),
                "o" => Some(0x1F),
                "u" => Some(0x20),
                "[" | "lbracket" => Some(0x21),
                "i" => Some(0x22),
                "p" => Some(0x23),
                "return" | "enter" => Some(0x24),
                "l" => Some(0x25),
                "j" => Some(0x26),
                "'" | "quote" => Some(0x27),
                "k" => Some(0x28),
                ";" | "semicolon" => Some(0x29),
                "\\" | "backslash" => Some(0x2A),
                "," | "comma" => Some(0x2B),
                "/" | "slash" => Some(0x2C),
                "n" => Some(0x2D),
                "m" => Some(0x2E),
                "." | "period" => Some(0x2F),
                "tab" => Some(0x30),
                "space" => Some(0x31),
                "`" | "grave" | "backtick" => Some(0x32),
                "backspace" | "delete" | "bs" => Some(0x33),
                "esc" | "escape" => Some(0x35),
                "kp_enter" | "numpad_enter" => Some(0x4C),
                "f5" => Some(0x60),
                "f6" => Some(0x61),
                "f7" => Some(0x62),
                "f3" => Some(0x63),
                "f8" => Some(0x64),
                "f9" => Some(0x65),
                "f11" => Some(0x67),
                "f10" => Some(0x6D),
                "f12" => Some(0x6F),
                "home" => Some(0x73),
                "pageup" | "pgup" => Some(0x74),
                "forwarddelete" | "del" => Some(0x75),
                "f4" => Some(0x76),
                "end" => Some(0x77),
                "f2" => Some(0x78),
                "pagedown" | "pgdn" => Some(0x79),
                "f1" => Some(0x7A),
                "left" => Some(0x7B),
                "right" => Some(0x7C),
                "down" => Some(0x7D),
                "up" => Some(0x7E),
                _ => None,
            }
        }
    }

    pub mod instant {
        use serde::{Deserialize, Serialize};
        use vela_protocol::{ControlMessage, InputEvent, ScrollPhase};

        use super::keymap::{MOD_CMD, MOD_CTRL, MOD_SHIFT, lookup_mac_keycode};

        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum InstantCommand {
            ScrollDown,
            ScrollUp,
            ScrollLeft,
            ScrollRight,
            PageDown,
            PageUp,
            TabNext,
            TabPrev,
            TabNew,
            TabClose,
            ZoomIn,
            ZoomOut,
            ZoomReset,
            Back,
            Forward,
            Copy,
            Paste,
            Cut,
            Undo,
            Redo,
            SelectAll,
            Save,
            Find,
            Refresh,
            Spotlight,
            Escape,
            SpaceLeft,
            SpaceRight,
        }

        impl InstantCommand {
            pub const fn canonical_name(&self) -> &'static str {
                match self {
                    Self::ScrollDown => "scroll-down",
                    Self::ScrollUp => "scroll-up",
                    Self::ScrollLeft => "scroll-left",
                    Self::ScrollRight => "scroll-right",
                    Self::PageDown => "page-down",
                    Self::PageUp => "page-up",
                    Self::TabNext => "tab-next",
                    Self::TabPrev => "tab-prev",
                    Self::TabNew => "tab-new",
                    Self::TabClose => "tab-close",
                    Self::ZoomIn => "zoom-in",
                    Self::ZoomOut => "zoom-out",
                    Self::ZoomReset => "zoom-reset",
                    Self::Back => "back",
                    Self::Forward => "forward",
                    Self::Copy => "copy",
                    Self::Paste => "paste",
                    Self::Cut => "cut",
                    Self::Undo => "undo",
                    Self::Redo => "redo",
                    Self::SelectAll => "select-all",
                    Self::Save => "save",
                    Self::Find => "find",
                    Self::Refresh => "refresh",
                    Self::Spotlight => "spotlight",
                    Self::Escape => "escape",
                    Self::SpaceLeft => "space-left",
                    Self::SpaceRight => "space-right",
                }
            }

            pub fn match_deterministic(input: &str) -> Option<Self> {
                let norm = input.trim().to_ascii_lowercase().replace('_', "-");
                match norm.as_str() {
                    "scroll-down" | "scroll down" | "向下滚动" | "往下滚" | "下滑" => {
                        Some(Self::ScrollDown)
                    }
                    "scroll-up" | "scroll up" | "向上滚动" | "往上滚" | "上滑" => {
                        Some(Self::ScrollUp)
                    }
                    "scroll-left" | "scroll left" | "向左滚动" => Some(Self::ScrollLeft),
                    "scroll-right" | "scroll right" | "向右滚动" => Some(Self::ScrollRight),
                    "page-down" | "page down" | "下一页" | "向下翻页" => {
                        Some(Self::PageDown)
                    }
                    "page-up" | "page up" | "上一页" | "向上翻页" => Some(Self::PageUp),
                    "tab-next" | "next tab" | "next-tab" | "下一个标签" | "下一个标签页" => {
                        Some(Self::TabNext)
                    }
                    "tab-prev" | "prev tab" | "prev-tab" | "previous tab" | "上一个标签"
                    | "上一个标签页" => Some(Self::TabPrev),
                    "tab-new" | "new tab" | "新建标签" | "新建标签页" => {
                        Some(Self::TabNew)
                    }
                    "tab-close" | "close tab" | "关闭标签" | "关闭标签页" => {
                        Some(Self::TabClose)
                    }
                    "zoom-in" | "zoom in" | "放大" => Some(Self::ZoomIn),
                    "zoom-out" | "zoom out" | "缩小" => Some(Self::ZoomOut),
                    "zoom-reset" | "zoom reset" | "重置缩放" => Some(Self::ZoomReset),
                    "back" | "go back" | "返回" | "后退" => Some(Self::Back),
                    "forward" | "go forward" | "前进" => Some(Self::Forward),
                    "copy" | "复制" => Some(Self::Copy),
                    "paste" | "粘贴" => Some(Self::Paste),
                    "cut" | "剪切" => Some(Self::Cut),
                    "undo" | "撤销" => Some(Self::Undo),
                    "redo" | "重做" => Some(Self::Redo),
                    "select-all" | "select all" | "全选" => Some(Self::SelectAll),
                    "save" | "保存" => Some(Self::Save),
                    "find" | "search" | "查找" => Some(Self::Find),
                    "refresh" | "reload" | "刷新" => Some(Self::Refresh),
                    "spotlight" | "聚焦搜索" => Some(Self::Spotlight),
                    "escape" | "esc" | "取消" => Some(Self::Escape),
                    "space-left" | "prev space" | "左桌面" => Some(Self::SpaceLeft),
                    "space-right" | "next space" | "右桌面" => Some(Self::SpaceRight),
                    _ => None,
                }
            }

            pub fn to_wire_messages(&self, host_os: &str) -> Vec<ControlMessage> {
                let is_macos = host_os.is_empty() || host_os.eq_ignore_ascii_case("macos");
                let primary = if is_macos { MOD_CMD } else { MOD_CTRL };

                let key_tap = |name: &str, mods: u32| -> Vec<ControlMessage> {
                    let code = lookup_mac_keycode(name).unwrap_or(0);
                    vec![
                        ControlMessage::Input(InputEvent::Key {
                            mac_keycode: code,
                            modifiers: mods,
                            down: true,
                        }),
                        ControlMessage::Input(InputEvent::Key {
                            mac_keycode: code,
                            modifiers: mods,
                            down: false,
                        }),
                    ]
                };

                let scroll_burst = |dx: f32, dy: f32| -> Vec<ControlMessage> {
                    vec![
                        ControlMessage::Input(InputEvent::Scroll {
                            x_norm: 0.5,
                            y_norm: 0.5,
                            dx,
                            dy,
                            phase: ScrollPhase::Began,
                        }),
                        ControlMessage::Input(InputEvent::Scroll {
                            x_norm: 0.5,
                            y_norm: 0.5,
                            dx,
                            dy,
                            phase: ScrollPhase::Changed,
                        }),
                        ControlMessage::Input(InputEvent::Scroll {
                            x_norm: 0.5,
                            y_norm: 0.5,
                            dx: 0.0,
                            dy: 0.0,
                            phase: ScrollPhase::Ended,
                        }),
                    ]
                };

                match self {
                    Self::ScrollDown => scroll_burst(0.0, -320.0),
                    Self::ScrollUp => scroll_burst(0.0, 320.0),
                    Self::ScrollLeft => scroll_burst(240.0, 0.0),
                    Self::ScrollRight => scroll_burst(-240.0, 0.0),
                    Self::PageDown => key_tap("pagedown", 0),
                    Self::PageUp => key_tap("pageup", 0),
                    Self::TabNext => key_tap("tab", MOD_CTRL),
                    Self::TabPrev => key_tap("tab", MOD_CTRL | MOD_SHIFT),
                    Self::TabNew => key_tap("t", primary),
                    Self::TabClose => key_tap("w", primary),
                    Self::ZoomIn => key_tap("=", primary),
                    Self::ZoomOut => key_tap("-", primary),
                    Self::ZoomReset => key_tap("0", primary),
                    Self::Back => key_tap("[", primary),
                    Self::Forward => key_tap("]", primary),
                    Self::Copy => key_tap("c", primary),
                    Self::Paste => key_tap("v", primary),
                    Self::Cut => key_tap("x", primary),
                    Self::Undo => key_tap("z", primary),
                    Self::Redo => {
                        if is_macos {
                            key_tap("z", MOD_CMD | MOD_SHIFT)
                        } else {
                            key_tap("y", MOD_CTRL)
                        }
                    }
                    Self::SelectAll => key_tap("a", primary),
                    Self::Save => key_tap("s", primary),
                    Self::Find => key_tap("f", primary),
                    Self::Refresh => key_tap("r", primary),
                    Self::Spotlight => key_tap("space", primary),
                    Self::Escape => key_tap("escape", 0),
                    Self::SpaceLeft => vec![ControlMessage::SwitchSpace { direction: -1 }],
                    Self::SpaceRight => vec![ControlMessage::SwitchSpace { direction: 1 }],
                }
            }
        }
    }

    pub mod safety {
        use std::collections::HashMap;
        use std::time::{Duration, Instant};

        use serde::{Deserialize, Serialize};
        use sha2::{Digest, Sha256};

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum ExecutionMode {
            #[default]
            DryRun,
            Live,
        }

        impl ExecutionMode {
            pub const fn as_str(self) -> &'static str {
                match self {
                    Self::DryRun => "dry-run",
                    Self::Live => "live",
                }
            }
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum RiskLevel {
            Low,
            High,
        }

        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct RiskAssessment {
            pub risk: RiskLevel,
            pub hard_block: bool,
            pub code: Option<String>,
            pub reason: Option<String>,
        }

        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct ActionContext<'a> {
            pub action_kind: &'a str,
            pub fingerprint: String,
            pub target_label: Option<&'a str>,
            pub target_is_secure: bool,
            pub text_payload: Option<&'a str>,
            pub is_terminal_app: bool,
            pub is_enter_key: bool,
            pub recent_terminal_text: Option<&'a str>,
            pub force_borrow: bool,
        }

        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum GateDecision {
            Execute,
            DryRun {
                risk: RiskLevel,
                reason: Option<String>,
            },
            RequireConfirmation {
                confirm_token: String,
                reason: String,
            },
            Blocked {
                code: String,
                message: String,
            },
        }

        const HIGH_RISK_UI_KEYWORDS: &[&str] = &[
            "delete",
            "remove",
            "erase",
            "format",
            "wipe",
            "destroy",
            "empty trash",
            "清空废纸篓",
            "删除",
            "永久删除",
            "格式化",
            "send",
            "publish",
            "post",
            "发送",
            "发布",
            "pay",
            "purchase",
            "checkout",
            "place order",
            "transfer money",
            "支付",
            "付款",
            "下单",
            "转账",
            "shut down",
            "shutdown",
            "restart",
            "log out",
            "关机",
            "重启",
            "退出登录",
            "allow",
            "grant permission",
            "unlock",
            "authorize",
            "授权",
        ];

        const DANGEROUS_TERMINAL_PATTERNS: &[&str] = &[
            "rm -rf",
            "rm -fr",
            "sudo ",
            "mkfs",
            "dd if=",
            "diskutil erase",
            "shutdown",
            "reboot",
            "chmod -r 777",
            "curl ",
            "wget ",
            "| sh",
            "| bash",
            ":(){",
            "git push --force",
            "git reset --hard",
            "drop table",
            "drop database",
        ];

        pub fn assess_risk(ctx: &ActionContext<'_>) -> RiskAssessment {
            if ctx.target_is_secure {
                return RiskAssessment {
                    risk: RiskLevel::High,
                    hard_block: true,
                    code: Some("SECURE_FIELD_BLOCKED".into()),
                    reason: Some(
                        "Target control is a secure password field (zero-read / zero-auto-act policy)"
                            .into(),
                    ),
                };
            }

            if ctx.force_borrow {
                return RiskAssessment {
                    risk: RiskLevel::High,
                    hard_block: false,
                    code: Some("CONFIRMATION_REQUIRED".into()),
                    reason: Some(
                        "force-borrow interrupts an active human user on the remote host; explicit confirmation required"
                            .into(),
                    ),
                };
            }

            if let Some(label) = ctx.target_label {
                let lower = label.to_ascii_lowercase();
                for kw in HIGH_RISK_UI_KEYWORDS {
                    if lower.contains(kw) || label.contains(kw) {
                        return RiskAssessment {
                            risk: RiskLevel::High,
                            hard_block: false,
                            code: Some("CONFIRMATION_REQUIRED".into()),
                            reason: Some(format!(
                                "target label '{label}' matches high-risk keyword '{kw}'"
                            )),
                        };
                    }
                }
            }

            if ctx.is_terminal_app
                && ctx.is_enter_key
                && let Some(recent) = ctx.recent_terminal_text
            {
                let lower = recent.to_ascii_lowercase();
                for pat in DANGEROUS_TERMINAL_PATTERNS {
                    if lower.contains(pat) {
                        return RiskAssessment {
                            risk: RiskLevel::High,
                            hard_block: false,
                            code: Some("CONFIRMATION_REQUIRED".into()),
                            reason: Some(format!(
                                "executing Enter in terminal with dangerous command pattern '{pat}'"
                            )),
                        };
                    }
                }
            }

            if let Some(text) = ctx.text_payload
                && (text.contains('\n') || text.contains('\r'))
            {
                let lower = text.to_ascii_lowercase();
                for pat in DANGEROUS_TERMINAL_PATTERNS {
                    if lower.contains(pat) {
                        return RiskAssessment {
                            risk: RiskLevel::High,
                            hard_block: false,
                            code: Some("CONFIRMATION_REQUIRED".into()),
                            reason: Some(format!(
                                "multiline payload contains dangerous command pattern '{pat}'"
                            )),
                        };
                    }
                }
            }

            RiskAssessment {
                risk: RiskLevel::Low,
                hard_block: false,
                code: None,
                reason: None,
            }
        }

        struct PendingConfirmation {
            fingerprint: String,
            expires_at: Instant,
        }

        pub struct SafetyGate {
            session_salt: String,
            pending: HashMap<String, PendingConfirmation>,
            ttl: Duration,
        }

        impl SafetyGate {
            pub fn new(session_salt: String) -> Self {
                Self {
                    session_salt,
                    pending: HashMap::new(),
                    ttl: Duration::from_secs(120),
                }
            }

            fn prune_expired(&mut self) {
                let now = Instant::now();
                self.pending.retain(|_, v| v.expires_at > now);
            }

            fn issue_token(&mut self, fingerprint: &str) -> String {
                self.prune_expired();
                let mut hasher = Sha256::new();
                hasher.update(self.session_salt.as_bytes());
                hasher.update(b":");
                hasher.update(fingerprint.as_bytes());
                let digest = hasher.finalize();
                let mut hex = String::with_capacity(16);
                for b in &digest[..8] {
                    hex.push_str(&format!("{b:02x}"));
                }
                let token = format!("cfm_{hex}");
                self.pending.insert(
                    token.clone(),
                    PendingConfirmation {
                        fingerprint: fingerprint.to_string(),
                        expires_at: Instant::now() + self.ttl,
                    },
                );
                token
            }

            fn consume_token(&mut self, token: &str, fingerprint: &str) -> bool {
                self.prune_expired();
                if let Some(entry) = self.pending.get(token)
                    && entry.fingerprint == fingerprint
                {
                    self.pending.remove(token);
                    return true;
                }
                false
            }

            pub fn evaluate(
                &mut self,
                ctx: &ActionContext<'_>,
                session_mode: ExecutionMode,
                execute_override: bool,
                dry_run_override: bool,
                confirm_token: Option<&str>,
            ) -> GateDecision {
                let assessment = assess_risk(ctx);
                if assessment.hard_block {
                    return GateDecision::Blocked {
                        code: assessment
                            .code
                            .unwrap_or_else(|| "SECURE_FIELD_BLOCKED".into()),
                        message: assessment
                            .reason
                            .unwrap_or_else(|| "action blocked by safety policy".into()),
                    };
                }

                let effective_live =
                    !dry_run_override && (session_mode == ExecutionMode::Live || execute_override);
                if !effective_live {
                    return GateDecision::DryRun {
                        risk: assessment.risk,
                        reason: assessment.reason,
                    };
                }

                if assessment.risk == RiskLevel::High {
                    if let Some(tok) = confirm_token
                        && self.consume_token(tok.trim(), &ctx.fingerprint)
                    {
                        return GateDecision::Execute;
                    }
                    let issued = self.issue_token(&ctx.fingerprint);
                    return GateDecision::RequireConfirmation {
                        confirm_token: issued,
                        reason: assessment.reason.unwrap_or_else(|| {
                            "high-risk action requires explicit confirmation".into()
                        }),
                    };
                }

                GateDecision::Execute
            }
        }
    }

    pub mod telemetry {
        use std::fs::{self, OpenOptions};
        use std::io::Write;
        use std::path::{Path, PathBuf};
        use std::time::{SystemTime, UNIX_EPOCH};

        use serde::{Deserialize, Serialize};

        #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
        pub struct SixClocks {
            #[serde(skip_serializing_if = "Option::is_none")]
            pub capture_ms: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub transport_ms: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub inference_ms: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub dispatch_ms: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub settle_ms: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub verify_ms: Option<f64>,
            pub total_ms: f64,
        }

        #[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
        pub struct TelemetryRecord {
            pub ts_unix_ms: u64,
            pub cmd: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub host: Option<String>,
            pub dry_run: bool,
            pub ok: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            pub error_code: Option<String>,
            pub clocks: SixClocks,
        }

        pub fn now_unix_ms() -> u64 {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        }

        pub fn default_state_dir() -> PathBuf {
            if let Ok(override_dir) = std::env::var("VELA_CLI_STATE_DIR")
                && !override_dir.trim().is_empty()
            {
                return PathBuf::from(override_dir);
            }
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            home.join(".local").join("state").join("vela-cli")
        }

        pub fn default_telemetry_path(state_dir: &Path) -> PathBuf {
            state_dir.join("telemetry.jsonl")
        }

        pub fn append_record(path: &Path, rec: &TelemetryRecord) -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let line = serde_json::to_string(rec)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            let mut f = OpenOptions::new().create(true).append(true).open(path)?;
            writeln!(f, "{line}")?;
            Ok(())
        }

        pub fn tail_records(path: &Path, limit: usize) -> std::io::Result<Vec<TelemetryRecord>> {
            if !path.exists() {
                return Ok(Vec::new());
            }
            let raw = fs::read_to_string(path)?;
            let parsed: Vec<TelemetryRecord> = raw
                .lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| serde_json::from_str::<TelemetryRecord>(l).ok())
                .collect();
            let keep = limit.max(1);
            if parsed.len() <= keep {
                Ok(parsed)
            } else {
                Ok(parsed[parsed.len() - keep..].to_vec())
            }
        }
    }
}

/// Parses a guide annotation kind (`circle | highlight | arrow | label`).
pub fn parse_guide_kind(raw: &str) -> vela_protocol::GuideAnnotationKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "highlight" | "box" | "rect" => vela_protocol::GuideAnnotationKind::Highlight,
        "arrow" | "point" => vela_protocol::GuideAnnotationKind::Arrow,
        "label" | "text" => vela_protocol::GuideAnnotationKind::Label,
        _ => vela_protocol::GuideAnnotationKind::Circle,
    }
}

pub mod cli;
pub mod daemon;
pub mod mcp;
pub mod plugin;
pub mod process_group;
pub mod readiness;
pub mod store;

#[cfg(test)]
mod tests {
    use super::core::grid::{overlay_norm1000_grid, overlay_norm1000_grid_for_format};
    use base64::Engine;
    use vela_protocol::StillFormat;

    // Real 40x30 baseline JPEG (RGB #182838) generated via ImageIO/sips.
    const SAMPLE_40X30_JPEG_B64: &str = "/9j/4AAQSkZJRgABAQAASABIAAD/4QBMRXhpZgAATU0AKgAAAAgAAYdpAAQAAAABAAAAGgAAAAAAA6ABAAMAAAABAAEAAKACAAQAAAABAAAAKKADAAQAAAABAAAAHgAAAAD/7QA4UGhvdG9zaG9wIDMuMAA4QklNBAQAAAAAAAA4QklNBCUAAAAAABDUHYzZjwCyBOmACZjs+EJ+/8AAEQgAHgAoAwEiAAIRAQMRAf/EAB8AAAEFAQEBAQEBAAAAAAAAAAABAgMEBQYHCAkKC//EALUQAAIBAwMCBAMFBQQEAAABfQECAwAEEQUSITFBBhNRYQcicRQygZGhCCNCscEVUtHwJDNicoIJChYXGBkaJSYnKCkqNDU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6g4SFhoeIiYqSk5SVlpeYmZqio6Slpqeoqaqys7S1tre4ubrCw8TFxsfIycrS09TV1tfY2drh4uPk5ebn6Onq8fLz9PX29/j5+v/EAB8BAAMBAQEBAQEBAQEAAAAAAAABAgMEBQYHCAkKC//EALURAAIBAgQEAwQHBQQEAAECdwABAgMRBAUhMQYSQVEHYXETIjKBCBRCkaGxwQkjM1LwFWJy0QoWJDThJfEXGBkaJicoKSo1Njc4OTpDREVGR0hJSlNUVVZXWFlaY2RlZmdoaWpzdHV2d3h5eoKDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uLj5OXm5+jp6vLz9PX29/j5+v/bAEMAAgICAgICAwICAwQDAwMEBQQEBAQFBwUFBQUFBwgHBwcHBwcICAgICAgICAoKCgoKCgsLCwsLDQ0NDQ0NDQ0NDf/bAEMBAgICAwMDBgMDBg0JBwkNDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDf/dAAQAA//aAAwDAQACEQMRAD8A/JOiiivrD5sKKKKACiiigD//0PyTooor6w+bCiiigAooooA//9k=";

    #[test]
    fn grid_overlay_renders_cleanly_on_jpeg_and_png_snapshots() {
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(SAMPLE_40X30_JPEG_B64)
            .expect("decode sample jpeg b64");
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);

        let gridded_from_jpeg =
            overlay_norm1000_grid_for_format(&jpeg, StillFormat::Jpeg).expect("grid on jpeg");
        // Output is crisp PNG with preserved 40x30 dimensions.
        assert_eq!(&gridded_from_jpeg[..8], b"\x89PNG\r\n\x1a\n");
        let w = u32::from_be_bytes(gridded_from_jpeg[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(gridded_from_jpeg[20..24].try_into().unwrap());
        assert_eq!((w, h), (40, 30));

        // PNG path continues to work cleanly too.
        let gridded_from_png =
            overlay_norm1000_grid_for_format(&gridded_from_jpeg, StillFormat::Png)
                .expect("grid on png");
        assert_eq!(&gridded_from_png[..8], b"\x89PNG\r\n\x1a\n");
        assert_ne!(gridded_from_png, gridded_from_jpeg);

        // Invalid JPEG fails cleanly.
        assert!(overlay_norm1000_grid_for_format(b"not-a-jpeg", StillFormat::Jpeg).is_err());
        assert!(overlay_norm1000_grid(b"not-a-png").is_err());
    }
}
