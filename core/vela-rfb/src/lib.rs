//! Pure-Rust Apple Screen Sharing (RFB 3.8 / 3.889) client for Vela:
//! - Happy Eyeballs TCP :5900 race across LAN + Tailscale / FlClash TUN
//! - Security Type 30 (Apple Diffie-Hellman / ARD Auth with arbitrary 1024/2048/4096-bit key_len + MD5 + AES-128-ECB)
//! - RFC 6143 Raw, CopyRect, Zlib, and DesktopSize framebuffer decoding
//! - Multi-monitor downscaling (<= 1280px max side) for zero-OOM Android BitmapOverlay rendering
//! - KeyEvent, PointerEvent, and 1-tap Lock-Screen wake + password unlock assist (zero password logging)

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use flate2::{Decompress, FlushDecompress, Status};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use rand::RngCore;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

pub const DEFAULT_RFB_PORT: u16 = 5900;
const MAX_OUTPUT_DIMENSION: usize = 1280;
const MAX_FB_DIMENSION: usize = 16384;
const MAX_FB_PIXELS: usize = 128_000_000;
const MAX_COMPRESSED_RECT_BYTES: usize = 64 * 1024 * 1024;
const DRAIN_CHUNK_BYTES: usize = 4096;

fn valid_fb_dimensions(w: usize, h: usize) -> bool {
    w > 0
        && h > 0
        && w <= MAX_FB_DIMENSION
        && h <= MAX_FB_DIMENSION
        && w.checked_mul(h).is_some_and(|px| px <= MAX_FB_PIXELS)
}

fn scaled_output_dims(fb_w: usize, fb_h: usize, max_side: usize) -> (usize, usize) {
    let max_dim = fb_w.max(fb_h);
    if max_dim <= max_side {
        return (fb_w, fb_h);
    }
    let scale = max_side as f64 / max_dim as f64;
    let out_w = ((fb_w as f64 * scale).round() as usize).max(1);
    let out_h = ((fb_h as f64 * scale).round() as usize).max(1);
    (out_w, out_h)
}

/// Connection policy options for `connect_and_run_with_options`.
/// Security Type 1 (unauthenticated RFB None) is rejected by default.
#[derive(Debug, Clone, Copy, Default)]
pub struct RfbConnectOptions {
    /// Explicit opt-in for unauthenticated RFB Security Type 1 (local unit tests only).
    pub allow_insecure_none_auth: bool,
}

#[derive(Debug, Error)]
pub enum RfbError {
    #[error("无法连接到 Mac 屏幕共享（请确认系统设置 → 通用 → 共享已开启「屏幕共享」）: {0}")]
    ConnectFailed(String),
    #[error("无效的 RFB 服务端协议头")]
    InvalidHandshake,
    #[error("Mac 屏幕共享不支持的认证方式: {0:?}")]
    UnsupportedSecurity(Vec<u8>),
    #[error("用户名或密码错误{0}")]
    AuthFailed(String),
    #[error("无效的 DH 密钥参数: key_len={0}")]
    InvalidDhParams(usize),
    #[error("RFB 通信中断: {0}")]
    Io(#[from] std::io::Error),
    #[error("RFB 帧解码错误: {0}")]
    Decode(String),
}

#[derive(Debug, Clone)]
pub enum RfbEvent {
    Connected {
        width: u16,
        height: u16,
        server_name: String,
    },
    Frame {
        width: u16,
        height: u16,
        rgba: Vec<u8>,
    },
    Error(String),
    Disconnected(String),
}

#[derive(Debug)]
enum RfbCommand {
    Key {
        keysym: u32,
        down: bool,
    },
    Pointer {
        x_norm: f32,
        y_norm: f32,
        button_mask: u8,
    },
    TypeUnlockPassword {
        password: Zeroizing<String>,
    },
    RequestUpdate {
        incremental: bool,
    },
    RequestKeepalivePixel,
    SetPaused(bool),
    Close,
}

#[derive(Clone)]
pub struct RfbClientHandle {
    cmd_tx: mpsc::UnboundedSender<RfbCommand>,
    closed: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

impl RfbClientHandle {
    pub fn send_key(&self, keysym: u32, down: bool) {
        if !self.closed.load(Ordering::Relaxed) {
            let _ = self.cmd_tx.send(RfbCommand::Key { keysym, down });
        }
    }

    pub fn send_pointer(&self, x_norm: f32, y_norm: f32, button_mask: u8) {
        if !self.closed.load(Ordering::Relaxed) {
            let _ = self.cmd_tx.send(RfbCommand::Pointer {
                x_norm,
                y_norm,
                button_mask,
            });
        }
    }

    pub fn type_unlock_password(&self, password: String) {
        let password = Zeroizing::new(password);
        if !self.closed.load(Ordering::Relaxed) && !password.is_empty() {
            let _ = self
                .cmd_tx
                .send(RfbCommand::TypeUnlockPassword { password });
        }
    }

    /// Pauses framebuffer rendering & drops pixel buffers while keeping the TCP :5900
    /// session silently alive so macOS `screensharingd` does not immediately re-lock the Mac
    /// after remote unlock; unpausing resumes full-screen updates immediately.
    pub fn set_paused(&self, paused: bool) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let prev = self.paused.swap(paused, Ordering::SeqCst);
        if prev != paused {
            let _ = self.cmd_tx.send(RfbCommand::SetPaused(paused));
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.cmd_tx.send(RfbCommand::Close);
        }
    }
}

/// Pure helper: pads a `BigUint` to exact `key_len` big-endian bytes (zero-prefixed).
pub fn pad_biguint_be(val: &BigUint, key_len: usize) -> Vec<u8> {
    let raw = val.to_bytes_be();
    if raw.len() >= key_len {
        return raw[raw.len() - key_len..].to_vec();
    }
    let mut out = vec![0u8; key_len];
    let offset = key_len - raw.len();
    out[offset..].copy_from_slice(&raw);
    out
}

/// Pure helper: Apple RFB Security Type 30 (Diffie-Hellman + MD5 + AES-128-ECB) response builder.
/// Supports arbitrary dynamic `key_len` (128 / 256 / 512+ bytes; macOS 27 uses 512-byte 4096-bit DH).
pub fn build_apple_dh_response(
    generator: u16,
    prime_be: &[u8],
    server_pub_be: &[u8],
    username: &str,
    password: &str,
) -> Result<(Vec<u8>, Vec<u8>), RfbError> {
    let key_len = prime_be.len();
    if !(64..=1024).contains(&key_len) || server_pub_be.len() != key_len {
        return Err(RfbError::InvalidDhParams(key_len));
    }

    let one = BigUint::from(1u8);
    let two = BigUint::from(2u8);
    let g = BigUint::from(generator);
    let p = BigUint::from_bytes_be(prime_be);
    let s_pub = BigUint::from_bytes_be(server_pub_be);

    // Reject degenerate / small-subgroup DH parameters BEFORE calling `modpow` (prevents panic on p == 0
    // and trivial shared secrets on g < 2, g >= p, s_pub <= 1, or s_pub >= p - 1).
    if p <= two || g < two || g >= p {
        return Err(RfbError::InvalidDhParams(key_len));
    }
    let p_minus_one = &p - &one;
    if s_pub <= one || s_pub >= p_minus_one {
        return Err(RfbError::InvalidDhParams(key_len));
    }

    let mut rng = rand::thread_rng();
    let mut priv_bytes = Zeroizing::new(vec![0u8; key_len]);
    rng.fill_bytes(&mut priv_bytes);
    // Keep private exponent strictly positive and below prime modulus
    priv_bytes[0] &= 0x7F;
    priv_bytes[key_len - 1] |= 0x01;

    let priv_k = BigUint::from_bytes_be(&priv_bytes);
    let client_pub = pad_biguint_be(&g.modpow(&priv_k, &p), key_len);
    let shared_secret = Zeroizing::new(pad_biguint_be(&s_pub.modpow(&priv_k, &p), key_len));
    let aes_key: Zeroizing<[u8; 16]> = Zeroizing::new(Md5::digest(shared_secret.as_slice()).into());

    // Apple ARD credential block: 64B NUL-terminated username + 64B NUL-terminated password
    // with random padding after each NUL terminator, encrypted with AES-128-ECB (8 x 16B blocks).
    // Wrapped in `Zeroizing` so plaintext credentials are scrubbed on all exit paths.
    let mut creds = Zeroizing::new([0u8; 128]);
    rng.fill_bytes(creds.as_mut());

    let u_bytes = username.as_bytes();
    let u_len = u_bytes.len().min(63);
    creds[..u_len].copy_from_slice(&u_bytes[..u_len]);
    creds[u_len] = 0;

    let p_bytes = password.as_bytes();
    let p_len = p_bytes.len().min(63);
    creds[64..64 + p_len].copy_from_slice(&p_bytes[..p_len]);
    creds[64 + p_len] = 0;

    let cipher = Aes128::new(GenericArray::from_slice(aes_key.as_slice()));
    for chunk in creds.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
    }

    // Copy ciphertext out before `creds`, `aes_key`, `shared_secret`, and `priv_bytes` zeroize on drop.
    Ok((creds.to_vec(), client_pub))
}

/// Converts a Unicode character to its RFC 6143 / X11 keysym for RFB KeyEvent.
pub fn char_to_rfb_keysym(ch: char) -> Option<u32> {
    match ch {
        '\n' | '\r' => Some(0xFF0D),
        '\t' => Some(0xFF09),
        '\u{0008}' => Some(0xFF08),
        '\u{001B}' => Some(0xFF1B),
        c if (' '..='~').contains(&c) => Some(c as u32),
        c if (c as u32) >= 0x0100 => Some(0x0100_0000 | (c as u32)),
        _ => None,
    }
}

/// Happy Eyeballs concurrent TCP connect across LAN + Tailscale endpoints.
pub async fn connect_tcp_race(
    candidates: &[SocketAddr],
    timeout: Duration,
) -> Result<(TcpStream, SocketAddr), RfbError> {
    if candidates.is_empty() {
        return Err(RfbError::ConnectFailed("未配置主机地址".into()));
    }
    let mut tasks = tokio::task::JoinSet::new();
    for &addr in candidates {
        tasks.spawn(async move {
            let stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
                .await
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"))??;
            let _ = stream.set_nodelay(true);
            Ok::<(TcpStream, SocketAddr), std::io::Error>((stream, addr))
        });
    }

    let mut last_err = String::from("connection failed");
    while let Some(res) = tasks.join_next().await {
        match res {
            Ok(Ok(pair)) => {
                tasks.abort_all();
                return Ok(pair);
            }
            Ok(Err(e)) => last_err = e.to_string(),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(RfbError::ConnectFailed(last_err))
}

/// Connects to macOS Screen Sharing (RFB 3.8 / 3.889), authenticates via Apple DH (Type 30),
/// spawns the live framebuffer reader + input writer loop, and optionally runs 1-tap password unlock.
/// Security Type 1 (None) is rejected by default.
pub async fn connect_and_run<F>(
    candidates: Vec<SocketAddr>,
    username: String,
    password: String,
    auto_type_unlock: bool,
    timeout: Duration,
    on_event: F,
) -> Result<RfbClientHandle, RfbError>
where
    F: Fn(RfbEvent) + Send + Sync + 'static,
{
    connect_and_run_with_options(
        candidates,
        username,
        password,
        auto_type_unlock,
        timeout,
        RfbConnectOptions::default(),
        on_event,
    )
    .await
}

/// Connects to an RFB 3.8 / 3.889 server with explicit security policy options.
pub async fn connect_and_run_with_options<F>(
    candidates: Vec<SocketAddr>,
    username: String,
    password: String,
    auto_type_unlock: bool,
    timeout: Duration,
    options: RfbConnectOptions,
    on_event: F,
) -> Result<RfbClientHandle, RfbError>
where
    F: Fn(RfbEvent) + Send + Sync + 'static,
{
    // Wrap password immediately so early errors, auth failures, or cancellations zeroize it on drop.
    let password = Zeroizing::new(password);
    let (mut stream, _addr) = connect_tcp_race(&candidates, timeout).await?;

    // 1. Version handshake (negotiate RFB 003.008 so macOS screensharingd speaks standard RFC 6143 + Type 30)
    let mut srv_ver = [0u8; 12];
    tokio::time::timeout(timeout, stream.read_exact(&mut srv_ver))
        .await
        .map_err(|_| RfbError::ConnectFailed("握手超时".into()))??;
    if !srv_ver.starts_with(b"RFB ") {
        return Err(RfbError::InvalidHandshake);
    }
    stream.write_all(b"RFB 003.008\n").await?;

    // 2. Security type negotiation (reject Security Type 1 / None unless explicitly opted in)
    let num_types = stream.read_u8().await?;
    if num_types == 0 {
        let reason_len = stream.read_u32().await? as usize;
        let mut buf = vec![0u8; reason_len.min(1024)];
        stream.read_exact(&mut buf).await?;
        let msg = String::from_utf8_lossy(&buf).into_owned();
        return Err(RfbError::ConnectFailed(msg));
    }
    let mut sec_types = vec![0u8; num_types as usize];
    stream.read_exact(&mut sec_types).await?;

    let chosen = if sec_types.contains(&30) {
        30u8
    } else if options.allow_insecure_none_auth && sec_types.contains(&1) {
        1u8
    } else {
        return Err(RfbError::UnsupportedSecurity(sec_types));
    };
    stream.write_all(&[chosen]).await?;

    // 3. Authenticate
    if chosen == 30 {
        let generator = stream.read_u16().await?;
        let key_len = stream.read_u16().await? as usize;
        if !(64..=1024).contains(&key_len) {
            return Err(RfbError::InvalidDhParams(key_len));
        }
        let mut prime = vec![0u8; key_len];
        let mut server_pub = vec![0u8; key_len];
        stream.read_exact(&mut prime).await?;
        stream.read_exact(&mut server_pub).await?;

        let (encrypted_creds, client_pub) =
            build_apple_dh_response(generator, &prime, &server_pub, &username, password.as_str())?;
        stream.write_all(&encrypted_creds).await?;
        stream.write_all(&client_pub).await?;
    }

    let sec_result = stream.read_u32().await?;
    if sec_result != 0 {
        let mut reason = String::new();
        if let Ok(Ok(rlen)) =
            tokio::time::timeout(Duration::from_millis(300), stream.read_u32()).await
        {
            let rlen = (rlen as usize).min(512);
            let mut rbuf = vec![0u8; rlen];
            if stream.read_exact(&mut rbuf).await.is_ok() {
                let s = String::from_utf8_lossy(&rbuf).trim().to_string();
                if !s.is_empty() {
                    reason = format!("（{s}）");
                }
            }
        }
        return Err(RfbError::AuthFailed(reason));
    }

    // 4. ClientInit (shared = 1) & ServerInit
    stream.write_all(&[1u8]).await?;
    let init_w = stream.read_u16().await?;
    let init_h = stream.read_u16().await?;
    if !valid_fb_dimensions(init_w as usize, init_h as usize) {
        return Err(RfbError::Decode(format!(
            "invalid ServerInit framebuffer dimensions: {init_w}x{init_h}"
        )));
    }
    let mut _srv_pf = [0u8; 16];
    stream.read_exact(&mut _srv_pf).await?;
    let name_len = stream.read_u32().await? as usize;
    let keep_len = name_len.min(512);
    let mut name_buf = vec![0u8; keep_len];
    if keep_len > 0 {
        stream.read_exact(&mut name_buf).await?;
    }
    if name_len > keep_len {
        // Drain excess desktop name bytes in bounded 4 KiB chunks (never allocate `name_len` bytes).
        drain_bytes(&mut stream, name_len - keep_len).await?;
    }
    let server_name = String::from_utf8_lossy(&name_buf).into_owned();

    // 5. Configure 32bpp RGBA8888 (red_shift=0, green_shift=8, blue_shift=16) + Zlib/CopyRect/Raw/DesktopSize
    let set_pf: [u8; 20] = [
        0, 0, 0, 0, // SetPixelFormat + 3B padding
        32, 24, 0, 1, // bpp=32, depth=24, little-endian, true-colour
        0, 255, 0, 255, 0, 255, // red_max=255, green_max=255, blue_max=255
        0, 8, 16, // red_shift=0, green_shift=8, blue_shift=16 -> [R, G, B, X]
        0, 0, 0, // 3B padding
    ];
    stream.write_all(&set_pf).await?;

    let encodings: [i32; 4] = [6, 1, 0, -223]; // Zlib, CopyRect, Raw, DesktopSize
    let mut set_enc = Vec::with_capacity(4 + encodings.len() * 4);
    set_enc.extend_from_slice(&[2, 0]);
    set_enc.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for enc in encodings {
        set_enc.extend_from_slice(&enc.to_be_bytes());
    }
    stream.write_all(&set_enc).await?;

    // Request initial full framebuffer
    send_fb_update_request(&mut stream, false, init_w, init_h).await?;

    let cb = Arc::new(on_event);
    cb(RfbEvent::Connected {
        width: init_w,
        height: init_h,
        server_name,
    });

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<RfbCommand>();
    let closed = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let first_frame_seen = Arc::new(AtomicBool::new(false));
    let first_frame_notify = Arc::new(tokio::sync::Notify::new());
    let handle = RfbClientHandle {
        cmd_tx: cmd_tx.clone(),
        closed: closed.clone(),
        paused: paused.clone(),
    };

    if auto_type_unlock && !password.is_empty() {
        let _ = cmd_tx.send(RfbCommand::TypeUnlockPassword { password });
    }

    let (mut reader, mut writer) = stream.into_split();
    let fb_dims = Arc::new(std::sync::atomic::AtomicU32::new(
        ((init_w as u32) << 16) | (init_h as u32),
    ));

    // Writer task
    let writer_closed = closed.clone();
    let writer_dims = fb_dims.clone();
    let writer_first_frame_seen = first_frame_seen.clone();
    let writer_first_frame_notify = first_frame_notify.clone();
    tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                RfbCommand::Key { keysym, down } => {
                    if write_key_event(&mut writer, keysym, down).await.is_err() {
                        break;
                    }
                }
                RfbCommand::Pointer {
                    x_norm,
                    y_norm,
                    button_mask,
                } => {
                    let packed = writer_dims.load(Ordering::Relaxed);
                    let w = (packed >> 16) as u16;
                    let h = (packed & 0xFFFF) as u16;
                    let px = ((x_norm.clamp(0.0, 1.0) * (w.saturating_sub(1)) as f32).round()
                        as u16)
                        .min(w.saturating_sub(1));
                    let py = ((y_norm.clamp(0.0, 1.0) * (h.saturating_sub(1)) as f32).round()
                        as u16)
                        .min(h.saturating_sub(1));
                    let mut buf = [0u8; 6];
                    buf[0] = 5;
                    buf[1] = button_mask;
                    buf[2..4].copy_from_slice(&px.to_be_bytes());
                    buf[4..6].copy_from_slice(&py.to_be_bytes());
                    if writer.write_all(&buf).await.is_err() {
                        break;
                    }
                }
                RfbCommand::TypeUnlockPassword { password } => {
                    // 1. Wait up to 1800ms for a meaningful non-black lock-screen frame (ignoring
                    //    solid-black display-waking frames), then settle 250ms before sending input.
                    //    Even a pure-black wallpaper will never stall past the 1800ms cap.
                    if !writer_first_frame_seen.load(Ordering::Acquire) {
                        let notified = writer_first_frame_notify.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if !writer_first_frame_seen.load(Ordering::Acquire) {
                            let _ =
                                tokio::time::timeout(Duration::from_millis(1800), notified).await;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if writer_closed.load(Ordering::Relaxed) {
                        // `password` is `Zeroizing<String>` and scrubs automatically on drop.
                        break;
                    }

                    // 2. Explicitly release any potentially stuck modifier keys before typing.
                    const STUCK_MODIFIERS: [u32; 5] = [
                        0xFFE1, // Shift_L
                        0xFFE2, // Shift_R
                        0xFFE3, // Control_L
                        0xFFE9, // Alt_L
                        0xFFEB, // Super_L (Command)
                    ];
                    for mod_ks in STUCK_MODIFIERS {
                        let _ = write_key_event(&mut writer, mod_ks, false).await;
                    }

                    // 3. Gently nudge pointer on primary screen (center -> +4px) to activate
                    //    loginwindow UI without clicking, then settle 150ms.
                    let packed = writer_dims.load(Ordering::Relaxed);
                    let w = (packed >> 16) as u16;
                    let h = (packed & 0xFFFF) as u16;
                    if w > 1 && h > 1 {
                        let px1 = w / 2;
                        let py1 = h / 2;
                        let px2 = (w / 2).saturating_add(4).min(w - 1);
                        let mut p1 = [0u8; 6];
                        p1[0] = 5;
                        p1[2..4].copy_from_slice(&px1.to_be_bytes());
                        p1[4..6].copy_from_slice(&py1.to_be_bytes());
                        let mut p2 = [0u8; 6];
                        p2[0] = 5;
                        p2[2..4].copy_from_slice(&px2.to_be_bytes());
                        p2[4..6].copy_from_slice(&py1.to_be_bytes());
                        let _ = writer.write_all(&p1).await;
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        let _ = writer.write_all(&p2).await;
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }

                    // 4. Reveal collapsed "Touch ID or Enter Password" box on macOS Sonoma/Sequoia/Tahoe:
                    //    NEVER send Escape (0xFF1B — collapses box & sleeps screen) and NEVER send Space
                    //    (0x0020 — inserts a literal space when the field is already focused).
                    //    Tap Shift_L (0xFFE1) to expand/focus cleanly without typing any character, then wait 650ms.
                    let _ = write_key_event(&mut writer, 0xFFE1, true).await;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = write_key_event(&mut writer, 0xFFE1, false).await;
                    tokio::time::sleep(Duration::from_millis(650)).await;

                    // 5. Clear ANY stale characters left in the password field from prior failed attempts
                    //    via Cmd+A (Super_L 0xFFEB + 'a' 0x0061) followed by Backspace (0xFF08) x2.
                    let _ = write_key_event(&mut writer, 0xFFEB, true).await;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = write_key_event(&mut writer, 0x0061, true).await;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = write_key_event(&mut writer, 0x0061, false).await;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let _ = write_key_event(&mut writer, 0xFFEB, false).await;
                    tokio::time::sleep(Duration::from_millis(35)).await;
                    for _ in 0..2 {
                        let _ = write_key_event(&mut writer, 0xFF08, true).await;
                        tokio::time::sleep(Duration::from_millis(12)).await;
                        let _ = write_key_event(&mut writer, 0xFF08, false).await;
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                    tokio::time::sleep(Duration::from_millis(160)).await;

                    // 6. Type password characters cleanly (12ms press + 32ms inter-key gap), zero memory,
                    //    settle 180ms, and submit with Return (0xFF0D).
                    for ch in password.chars() {
                        if writer_closed.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Some(ks) = char_to_rfb_keysym(ch) {
                            if write_key_event(&mut writer, ks, true).await.is_err() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(12)).await;
                            if write_key_event(&mut writer, ks, false).await.is_err() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(32)).await;
                        }
                    }
                    // Drop `Zeroizing<String>` immediately after typing to scrub RAM before final Return.
                    drop(password);
                    tokio::time::sleep(Duration::from_millis(180)).await;
                    let _ = write_key_event(&mut writer, 0xFF0D, true).await;
                    tokio::time::sleep(Duration::from_millis(12)).await;
                    let _ = write_key_event(&mut writer, 0xFF0D, false).await;
                }
                RfbCommand::RequestUpdate { incremental } => {
                    let packed = writer_dims.load(Ordering::Relaxed);
                    let w = (packed >> 16) as u16;
                    let h = (packed & 0xFFFF) as u16;
                    if send_fb_update_request(&mut writer, incremental, w, h)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                RfbCommand::RequestKeepalivePixel => {
                    // 1x1 incremental keepalive request (<10 bytes every 25s) prevents TCP idle timeout
                    // without transferring any desktop frames while QUIC virtual display is active.
                    if send_fb_update_request(&mut writer, true, 1, 1)
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                RfbCommand::SetPaused(is_paused) => {
                    if !is_paused {
                        let packed = writer_dims.load(Ordering::Relaxed);
                        let w = (packed >> 16) as u16;
                        let h = (packed & 0xFFFF) as u16;
                        if send_fb_update_request(&mut writer, false, w, h)
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                RfbCommand::Close => {
                    let _ = writer.shutdown().await;
                    break;
                }
            }
        }
        writer_closed.store(true, Ordering::SeqCst);
    });

    // Lightweight 25s keepalive task active ONLY while paused (holds screensharingd session open
    // with ~10 bytes / 25s so Mac stays unlocked until Vela session disconnects).
    let ka_closed = closed.clone();
    let ka_paused = paused.clone();
    let ka_tx = cmd_tx.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(25));
        interval.tick().await;
        loop {
            interval.tick().await;
            if ka_closed.load(Ordering::Relaxed) {
                break;
            }
            if ka_paused.load(Ordering::Relaxed) {
                let _ = ka_tx.send(RfbCommand::RequestKeepalivePixel);
            }
        }
    });

    // Reader task
    let reader_closed = closed.clone();
    let reader_paused = paused.clone();
    let reader_cmd_tx = cmd_tx;
    let reader_first_frame_seen = first_frame_seen;
    let reader_first_frame_notify = first_frame_notify;
    tokio::spawn(async move {
        let mut fb_w = init_w as usize;
        let mut fb_h = init_h as usize;
        let (mut out_w, mut out_h) = scaled_output_dims(fb_w, fb_h, MAX_OUTPUT_DIMENSION);
        // Keep the framebuffer strictly at bounded preview dimensions (<= 1280px max side, <= 6.5 MiB)
        // and stream-decode multi-monitor 4K/5K/6K Raw/Zlib rects row-by-row (~24 KiB scratch buffer)
        // instead of allocating 80-240 MiB full-resolution buffers on Android.
        let mut fb = vec![0u8; out_w.saturating_mul(out_h).saturating_mul(4)];
        let mut row_buf: Vec<u8> = Vec::new();
        let mut zlib = Decompress::new(true);

        loop {
            if reader_closed.load(Ordering::Relaxed) {
                break;
            }
            let msg_type = match reader.read_u8().await {
                Ok(t) => t,
                Err(e) => {
                    if !reader_closed.load(Ordering::Relaxed) {
                        cb(RfbEvent::Disconnected(e.to_string()));
                    }
                    break;
                }
            };

            match msg_type {
                0 => {
                    // FramebufferUpdate
                    let _pad = match reader.read_u8().await {
                        Ok(v) => v,
                        Err(e) => {
                            cb(RfbEvent::Disconnected(e.to_string()));
                            break;
                        }
                    };
                    let num_rects = match reader.read_u16().await {
                        Ok(v) => v,
                        Err(e) => {
                            cb(RfbEvent::Disconnected(e.to_string()));
                            break;
                        }
                    };

                    let mut had_pixels = false;
                    let mut fatal: Option<String> = None;

                    for _ in 0..num_rects {
                        let rx = match reader.read_u16().await {
                            Ok(v) => v as usize,
                            Err(e) => {
                                fatal = Some(e.to_string());
                                break;
                            }
                        };
                        let ry = match reader.read_u16().await {
                            Ok(v) => v as usize,
                            Err(e) => {
                                fatal = Some(e.to_string());
                                break;
                            }
                        };
                        let rw = match reader.read_u16().await {
                            Ok(v) => v as usize,
                            Err(e) => {
                                fatal = Some(e.to_string());
                                break;
                            }
                        };
                        let rh = match reader.read_u16().await {
                            Ok(v) => v as usize,
                            Err(e) => {
                                fatal = Some(e.to_string());
                                break;
                            }
                        };
                        let enc = match reader.read_i32().await {
                            Ok(v) => v,
                            Err(e) => {
                                fatal = Some(e.to_string());
                                break;
                            }
                        };

                        match enc {
                            -223 => {
                                // DesktopSize pseudo-encoding
                                if !valid_fb_dimensions(rw, rh) {
                                    fatal =
                                        Some(format!("invalid DesktopSize dimensions: {rw}x{rh}"));
                                    break;
                                }
                                fb_w = rw;
                                fb_h = rh;
                                (out_w, out_h) =
                                    scaled_output_dims(fb_w, fb_h, MAX_OUTPUT_DIMENSION);
                                fb.clear();
                                fb.resize(out_w * out_h * 4, 0);
                                fb_dims.store(
                                    ((fb_w as u32) << 16) | (fb_h as u32),
                                    Ordering::Relaxed,
                                );
                                let _ = reader_cmd_tx
                                    .send(RfbCommand::RequestUpdate { incremental: false });
                            }
                            0 => {
                                // Raw 32bpp RGBA — stream row-by-row into bounded preview buffer
                                if !rect_in_bounds(rx, ry, rw, rh, fb_w, fb_h) {
                                    fatal = Some("Raw rect out of framebuffer bounds".into());
                                    break;
                                }
                                if rw > 0 && rh > 0 {
                                    let Some(row_bytes) = rw.checked_mul(4) else {
                                        fatal = Some("Raw rect size overflow".into());
                                        break;
                                    };
                                    row_buf.resize(row_bytes, 0);
                                    let ox_start = (rx * out_w).div_ceil(fb_w).min(out_w);
                                    let ox_end = ((rx + rw) * out_w).div_ceil(fb_w).min(out_w);
                                    let mut oy = (ry * out_h).div_ceil(fb_h).min(out_h);
                                    for row in 0..rh {
                                        if let Err(e) = reader.read_exact(&mut row_buf).await {
                                            fatal = Some(e.to_string());
                                            break;
                                        }
                                        let src_y = ry + row;
                                        while oy < out_h && (oy * fb_h) / out_h == src_y {
                                            blit_scaled_row(
                                                &mut fb, out_w, fb_w, oy, rx, rw, ox_start, ox_end,
                                                &row_buf,
                                            );
                                            oy += 1;
                                        }
                                    }
                                    if fatal.is_some() {
                                        break;
                                    }
                                    had_pixels = true;
                                }
                            }
                            1 => {
                                // CopyRect
                                let src_x = match reader.read_u16().await {
                                    Ok(v) => v as usize,
                                    Err(e) => {
                                        fatal = Some(e.to_string());
                                        break;
                                    }
                                };
                                let src_y = match reader.read_u16().await {
                                    Ok(v) => v as usize,
                                    Err(e) => {
                                        fatal = Some(e.to_string());
                                        break;
                                    }
                                };
                                if !rect_in_bounds(rx, ry, rw, rh, fb_w, fb_h)
                                    || !rect_in_bounds(src_x, src_y, rw, rh, fb_w, fb_h)
                                {
                                    fatal = Some("CopyRect out of framebuffer bounds".into());
                                    break;
                                }
                                if rw > 0 && rh > 0 {
                                    if fb_w == out_w && fb_h == out_h {
                                        copy_rect(
                                            &mut fb, out_w, out_h, src_x, src_y, rx, ry, rw, rh,
                                        );
                                    } else {
                                        let ox_src = (src_x * out_w) / fb_w;
                                        let oy_src = (src_y * out_h) / fb_h;
                                        let ox_dst = (rx * out_w) / fb_w;
                                        let oy_dst = (ry * out_h) / fb_h;
                                        let ow = (rw * out_w)
                                            .div_ceil(fb_w)
                                            .max(1)
                                            .min(out_w.saturating_sub(ox_src.max(ox_dst)));
                                        let oh = (rh * out_h)
                                            .div_ceil(fb_h)
                                            .max(1)
                                            .min(out_h.saturating_sub(oy_src.max(oy_dst)));
                                        copy_rect(
                                            &mut fb, out_w, out_h, ox_src, oy_src, ox_dst, oy_dst,
                                            ow, oh,
                                        );
                                    }
                                    had_pixels = true;
                                }
                            }
                            6 => {
                                // Zlib compressed Raw 32bpp RGBA — stream-inflate row-by-row directly
                                // into bounded preview buffer (supports 4K/5K/6K multi-monitor macOS
                                // screensharingd rects > 64 MiB uncompressed with ~24 KiB scratch RAM).
                                let zlen = match reader.read_u32().await {
                                    Ok(v) => v as usize,
                                    Err(e) => {
                                        fatal = Some(e.to_string());
                                        break;
                                    }
                                };
                                if !rect_in_bounds(rx, ry, rw, rh, fb_w, fb_h) {
                                    fatal = Some("Zlib rect out of framebuffer bounds".into());
                                    break;
                                }
                                if zlen > MAX_COMPRESSED_RECT_BYTES {
                                    fatal = Some("Zlib rect exceeds cap".into());
                                    break;
                                }
                                let mut zbuf = vec![0u8; zlen];
                                if let Err(e) = reader.read_exact(&mut zbuf).await {
                                    fatal = Some(e.to_string());
                                    break;
                                }
                                match inflate_rect_into_scaled_fb(
                                    &mut zlib,
                                    &zbuf,
                                    &mut fb,
                                    fb_w,
                                    fb_h,
                                    out_w,
                                    out_h,
                                    rx,
                                    ry,
                                    rw,
                                    rh,
                                    &mut row_buf,
                                ) {
                                    Ok(()) => {
                                        if rw > 0 && rh > 0 {
                                            had_pixels = true;
                                        }
                                    }
                                    Err(e) => {
                                        fatal = Some(e.to_string());
                                        break;
                                    }
                                }
                            }
                            other => {
                                fatal = Some(format!("unsupported RFB encoding {other}"));
                                break;
                            }
                        }
                    }

                    if let Some(err) = fatal {
                        if !reader_closed.load(Ordering::Relaxed) {
                            cb(RfbEvent::Error(err));
                        }
                        break;
                    }

                    if had_pixels
                        && out_w > 0
                        && out_h > 0
                        && !reader_paused.load(Ordering::Relaxed)
                    {
                        if !reader_first_frame_seen.load(Ordering::Acquire)
                            && is_meaningful_non_black_frame(&fb)
                            && !reader_first_frame_seen.swap(true, Ordering::Release)
                        {
                            reader_first_frame_notify.notify_waiters();
                        }
                        cb(RfbEvent::Frame {
                            width: out_w as u16,
                            height: out_h as u16,
                            rgba: fb.clone(),
                        });
                    }

                    if !reader_paused.load(Ordering::Relaxed) {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        if !reader_paused.load(Ordering::Relaxed) {
                            let _ =
                                reader_cmd_tx.send(RfbCommand::RequestUpdate { incremental: true });
                        }
                    }
                }
                1 => {
                    // SetColourMapEntries
                    if reader.read_u8().await.is_err() || reader.read_u16().await.is_err() {
                        break;
                    }
                    let Ok(n) = reader.read_u16().await else {
                        break;
                    };
                    if drain_bytes(&mut reader, (n as usize) * 6).await.is_err() {
                        break;
                    }
                }
                2 => {
                    // Bell
                }
                3 => {
                    // ServerCutText: drain full declared length in bounded 4 KiB chunks so the
                    // RFB stream never desyncs and never performs unbounded allocations.
                    let mut pad = [0u8; 3];
                    if reader.read_exact(&mut pad).await.is_err() {
                        break;
                    }
                    let Ok(len) = reader.read_u32().await else {
                        break;
                    };
                    if drain_bytes(&mut reader, len as usize).await.is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        reader_closed.store(true, Ordering::SeqCst);
        let _ = reader_cmd_tx.send(RfbCommand::Close);
    });

    Ok(handle)
}

fn rect_in_bounds(rx: usize, ry: usize, rw: usize, rh: usize, fb_w: usize, fb_h: usize) -> bool {
    rx.checked_add(rw).is_some_and(|x_end| x_end <= fb_w)
        && ry.checked_add(rh).is_some_and(|y_end| y_end <= fb_h)
}

async fn drain_bytes<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    mut remaining: usize,
) -> std::io::Result<()> {
    let mut discard = [0u8; DRAIN_CHUNK_BYTES];
    while remaining > 0 {
        let step = remaining.min(DRAIN_CHUNK_BYTES);
        reader.read_exact(&mut discard[..step]).await?;
        remaining -= step;
    }
    Ok(())
}

async fn send_fb_update_request<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    incremental: bool,
    width: u16,
    height: u16,
) -> std::io::Result<()> {
    let mut req = [0u8; 10];
    req[0] = 3; // FramebufferUpdateRequest
    req[1] = if incremental { 1 } else { 0 };
    req[2..4].copy_from_slice(&0u16.to_be_bytes());
    req[4..6].copy_from_slice(&0u16.to_be_bytes());
    req[6..8].copy_from_slice(&width.to_be_bytes());
    req[8..10].copy_from_slice(&height.to_be_bytes());
    w.write_all(&req).await
}

async fn write_key_event<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    keysym: u32,
    down: bool,
) -> std::io::Result<()> {
    let mut ev = [0u8; 8];
    ev[0] = 4;
    ev[1] = if down { 1 } else { 0 };
    ev[4..8].copy_from_slice(&keysym.to_be_bytes());
    w.write_all(&ev).await
}

#[cfg(test)]
fn inflate_rect(
    zlib: &mut Decompress,
    compressed: &[u8],
    expected_len: usize,
) -> Result<Vec<u8>, RfbError> {
    let mut out = vec![0u8; expected_len];
    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    while out_pos < expected_len && in_pos < compressed.len() {
        let before_in = zlib.total_in();
        let before_out = zlib.total_out();
        let status = zlib
            .decompress(
                &compressed[in_pos..],
                &mut out[out_pos..],
                FlushDecompress::Sync,
            )
            .map_err(|e| RfbError::Decode(e.to_string()))?;
        let consumed = (zlib.total_in() - before_in) as usize;
        let produced = (zlib.total_out() - before_out) as usize;
        in_pos += consumed;
        out_pos += produced;
        if status == Status::StreamEnd || (consumed == 0 && produced == 0) {
            break;
        }
    }
    if out_pos != expected_len {
        return Err(RfbError::Decode(format!(
            "zlib short inflate: got {out_pos}, expected {expected_len}"
        )));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn blit_scaled_row(
    fb: &mut [u8],
    out_w: usize,
    fb_w: usize,
    oy: usize,
    rx: usize,
    rw: usize,
    ox_start: usize,
    ox_end: usize,
    row_rgba: &[u8],
) {
    if ox_start >= ox_end || rw == 0 || row_rgba.len() < rw * 4 {
        return;
    }
    let dst_row_off = oy * out_w * 4;
    if dst_row_off + ox_end * 4 > fb.len() {
        return;
    }
    if out_w == fb_w {
        let count = (ox_end - ox_start).min(rw);
        for i in 0..count {
            let s = i * 4;
            let d = dst_row_off + (ox_start + i) * 4;
            fb[d] = row_rgba[s];
            fb[d + 1] = row_rgba[s + 1];
            fb[d + 2] = row_rgba[s + 2];
            fb[d + 3] = 0xFF;
        }
        return;
    }
    for ox in ox_start..ox_end {
        let sx = (ox * fb_w) / out_w;
        if sx < rx || sx - rx >= rw {
            continue;
        }
        let s = (sx - rx) * 4;
        let d = dst_row_off + ox * 4;
        fb[d] = row_rgba[s];
        fb[d + 1] = row_rgba[s + 1];
        fb[d + 2] = row_rgba[s + 2];
        fb[d + 3] = 0xFF;
    }
}

#[allow(clippy::too_many_arguments)]
fn inflate_rect_into_scaled_fb(
    zlib: &mut Decompress,
    compressed: &[u8],
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    out_w: usize,
    out_h: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    row_buf: &mut Vec<u8>,
) -> Result<(), RfbError> {
    if rw == 0 || rh == 0 {
        return Ok(());
    }
    let row_bytes = rw
        .checked_mul(4)
        .ok_or_else(|| RfbError::Decode("Zlib row size overflow".into()))?;
    row_buf.resize(row_bytes, 0);
    let ox_start = (rx * out_w).div_ceil(fb_w).min(out_w);
    let ox_end = ((rx + rw) * out_w).div_ceil(fb_w).min(out_w);
    let mut oy = (ry * out_h).div_ceil(fb_h).min(out_h);
    let mut in_pos = 0usize;

    for row in 0..rh {
        let mut out_pos = 0usize;
        while out_pos < row_bytes {
            let before_in = zlib.total_in();
            let before_out = zlib.total_out();
            let status = zlib
                .decompress(
                    &compressed[in_pos..],
                    &mut row_buf[out_pos..],
                    FlushDecompress::Sync,
                )
                .map_err(|e| RfbError::Decode(e.to_string()))?;
            let consumed = (zlib.total_in() - before_in) as usize;
            let produced = (zlib.total_out() - before_out) as usize;
            in_pos += consumed;
            out_pos += produced;
            if status == Status::StreamEnd || (consumed == 0 && produced == 0) {
                break;
            }
        }
        if out_pos != row_bytes {
            return Err(RfbError::Decode(format!(
                "zlib short inflate on row {row}/{rh}: got {out_pos}, expected {row_bytes}"
            )));
        }
        let src_y = ry + row;
        while oy < out_h && (oy * fb_h) / out_h == src_y {
            blit_scaled_row(fb, out_w, fb_w, oy, rx, rw, ox_start, ox_end, row_buf);
            oy += 1;
        }
    }

    // Consume any trailing Z_SYNC_FLUSH marker bytes (e.g. `00 00 ff ff`) so the persistent
    // RFC 6143 Zlib stream remains aligned for subsequent rectangles.
    while in_pos < compressed.len() {
        let before_in = zlib.total_in();
        let status = zlib
            .decompress(&compressed[in_pos..], &mut [], FlushDecompress::Sync)
            .map_err(|e| RfbError::Decode(e.to_string()))?;
        let consumed = (zlib.total_in() - before_in) as usize;
        in_pos += consumed;
        if status == Status::StreamEnd || consumed == 0 {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn blit_rgba(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    raw: &[u8],
) {
    let copy_w = rw.min(fb_w.saturating_sub(rx));
    let copy_h = rh.min(fb_h.saturating_sub(ry));
    if copy_w == 0 || copy_h == 0 {
        return;
    }
    let Some(fb_required) = fb_w.checked_mul(fb_h).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    if fb.len() < fb_required {
        return;
    }
    for row in 0..copy_h {
        let Some(src_off) = row.checked_mul(rw).and_then(|n| n.checked_mul(4)) else {
            break;
        };
        let Some(dst_off) = (ry + row)
            .checked_mul(fb_w)
            .and_then(|n| n.checked_add(rx))
            .and_then(|n| n.checked_mul(4))
        else {
            break;
        };
        for col in 0..copy_w {
            let s = src_off + col * 4;
            let d = dst_off + col * 4;
            if s + 3 >= raw.len() || d + 3 >= fb.len() {
                return;
            }
            fb[d] = raw[s];
            fb[d + 1] = raw[s + 1];
            fb[d + 2] = raw[s + 2];
            fb[d + 3] = 0xFF;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_rect(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    src_x: usize,
    src_y: usize,
    dst_x: usize,
    dst_y: usize,
    rw: usize,
    rh: usize,
) {
    let copy_w = rw
        .min(fb_w.saturating_sub(src_x))
        .min(fb_w.saturating_sub(dst_x));
    let copy_h = rh
        .min(fb_h.saturating_sub(src_y))
        .min(fb_h.saturating_sub(dst_y));
    if copy_w == 0 || copy_h == 0 {
        return;
    }
    let Some(fb_required) = fb_w.checked_mul(fb_h).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    if fb.len() < fb_required {
        return;
    }
    let Some(tmp_len) = copy_w.checked_mul(copy_h).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    let mut tmp = vec![0u8; tmp_len];
    for row in 0..copy_h {
        let s = ((src_y + row) * fb_w + src_x) * 4;
        let t = row * copy_w * 4;
        tmp[t..t + copy_w * 4].copy_from_slice(&fb[s..s + copy_w * 4]);
    }
    for row in 0..copy_h {
        let t = row * copy_w * 4;
        let d = ((dst_y + row) * fb_w + dst_x) * 4;
        fb[d..d + copy_w * 4].copy_from_slice(&tmp[t..t + copy_w * 4]);
    }
}

/// Samples across an RGBA8888 framebuffer and returns `true` once meaningful non-black
/// pixels appear, filtering out solid-black `(0, 0, 0)` and near-black waking frames
/// emitted by `screensharingd` before macOS `loginwindow` renders its visible lock-screen UI.
pub fn is_meaningful_non_black_frame(rgba: &[u8]) -> bool {
    let total_pixels = rgba.len() / 4;
    if total_pixels == 0 {
        return false;
    }
    // Sample up to ~2048 evenly spaced pixels; odd stride avoids vertical column aliasing.
    let raw_step = (total_pixels / 2048).max(1);
    let stride = if raw_step > 1 && raw_step.is_multiple_of(2) {
        raw_step + 1
    } else {
        raw_step
    };
    const NON_BLACK_CHANNEL_THRESHOLD: u8 = 24;
    let mut sampled = 0usize;
    let mut lit = 0usize;
    let mut idx = 0usize;
    while idx < total_pixels {
        let off = idx * 4;
        let r = rgba[off];
        let g = rgba[off + 1];
        let b = rgba[off + 2];
        sampled += 1;
        if r >= NON_BLACK_CHANNEL_THRESHOLD
            || g >= NON_BLACK_CHANNEL_THRESHOLD
            || b >= NON_BLACK_CHANNEL_THRESHOLD
        {
            lit += 1;
        }
        idx += stride;
    }
    // Reject tiny stray artifacts (e.g. a lone cursor on a waking black display) while
    // accepting dark-mode lock screens and small synthetic framebuffers.
    let min_lit = (sampled / 256).clamp(1, 6);
    lit >= min_lit
}

/// Downscales large multi-monitor framebuffers cleanly so max(w, h) <= `max_side`.
pub fn downscale_rgba(
    fb: &[u8],
    fb_w: usize,
    fb_h: usize,
    max_side: usize,
) -> (usize, usize, Vec<u8>) {
    let (out_w, out_h) = scaled_output_dims(fb_w, fb_h, max_side);
    if out_w == fb_w && out_h == fb_h {
        return (fb_w, fb_h, fb.to_vec());
    }
    let mut out = vec![0u8; out_w * out_h * 4];
    for y in 0..out_h {
        let sy = (y * fb_h) / out_h;
        for x in 0..out_w {
            let sx = (x * fb_w) / out_w;
            let s = (sy * fb_w + sx) * 4;
            let d = (y * out_w + x) * 4;
            out[d..d + 4].copy_from_slice(&fb[s..s + 4]);
        }
    }
    (out_w, out_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockDecrypt;
    use flate2::{Compress, Compression, FlushCompress};
    use tokio::net::TcpListener;

    #[test]
    fn apple_dh_4096bit_roundtrip_decrypts_username_and_password() {
        // Synthetic 512-byte (4096-bit) prime-shaped modulus matching macOS 27 screensharingd key_len=512
        let key_len = 512usize;
        let mut prime_bytes = vec![0xABu8; key_len];
        prime_bytes[0] = 0xFF;
        prime_bytes[key_len - 1] = 0xFB;
        let p = BigUint::from_bytes_be(&prime_bytes);
        let g = BigUint::from(5u16);
        let srv_priv = BigUint::from(0x13579BDFu64);
        let srv_pub = pad_biguint_be(&g.modpow(&srv_priv, &p), key_len);

        let (mut ciphertext, client_pub) =
            build_apple_dh_response(5, &prime_bytes, &srv_pub, "alice", "s3cr3t!Pass").unwrap();
        assert_eq!(ciphertext.len(), 128);
        assert_eq!(client_pub.len(), key_len);

        // Server side derives the exact same DH shared secret & decrypts credentials
        let c_pub_int = BigUint::from_bytes_be(&client_pub);
        let srv_shared = pad_biguint_be(&c_pub_int.modpow(&srv_priv, &p), key_len);
        let aes_key: [u8; 16] = Md5::digest(&srv_shared).into();
        let cipher = Aes128::new(GenericArray::from_slice(&aes_key));
        for chunk in ciphertext.as_chunks_mut::<16>().0 {
            cipher.decrypt_block(GenericArray::from_mut_slice(chunk));
        }

        let u_end = ciphertext[..64].iter().position(|&b| b == 0).unwrap();
        let p_end = ciphertext[64..128].iter().position(|&b| b == 0).unwrap();
        assert_eq!(&ciphertext[..u_end], b"alice");
        assert_eq!(&ciphertext[64..64 + p_end], b"s3cr3t!Pass");
    }

    #[test]
    fn downscale_caps_large_multi_monitor_buffer() {
        let w = 2560usize;
        let h = 1600usize;
        let mut fb = vec![0u8; w * h * 4];
        for px in fb.as_chunks_mut::<4>().0 {
            px[0] = 10;
            px[1] = 200;
            px[2] = 240;
            px[3] = 255;
        }
        let (ow, oh, out) = downscale_rgba(&fb, w, h, 1280);
        assert_eq!(ow, 1280);
        assert_eq!(oh, 800);
        assert_eq!(out.len(), 1280 * 800 * 4);
        assert_eq!(&out[0..4], &[10, 200, 240, 255]);
    }

    #[tokio::test]
    async fn rfb_loopback_sec30_zlib_frame_and_unlock_keys() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (keys_tx, mut keys_rx) = mpsc::unbounded_channel::<(u32, bool)>();

        // Minimal synthetic Apple RFB 3.889 server supporting Sec Type 30 + Zlib frame + KeyEvent capture
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.889\n").await.unwrap();
            let mut cver = [0u8; 12];
            s.read_exact(&mut cver).await.unwrap();
            assert_eq!(&cver, b"RFB 003.008\n");

            // Offer [30, 33]
            s.write_all(&[2, 30, 33]).await.unwrap();
            let chosen = s.read_u8().await.unwrap();
            assert_eq!(chosen, 30);

            // Send 128-byte DH challenge
            let key_len = 128usize;
            let mut prime = vec![0xCDu8; key_len];
            prime[0] = 0xEF;
            prime[key_len - 1] = 0xFD;
            let p = BigUint::from_bytes_be(&prime);
            let g = BigUint::from(5u16);
            let srv_priv = BigUint::from(0xABCDEF123u64);
            let srv_pub = pad_biguint_be(&g.modpow(&srv_priv, &p), key_len);

            s.write_all(&5u16.to_be_bytes()).await.unwrap();
            s.write_all(&(key_len as u16).to_be_bytes()).await.unwrap();
            s.write_all(&prime).await.unwrap();
            s.write_all(&srv_pub).await.unwrap();

            let mut creds = [0u8; 128];
            let mut cpub = vec![0u8; key_len];
            s.read_exact(&mut creds).await.unwrap();
            s.read_exact(&mut cpub).await.unwrap();

            // Verify credentials decrypt to ("bob", "ab1")
            let shared = pad_biguint_be(
                &BigUint::from_bytes_be(&cpub).modpow(&srv_priv, &p),
                key_len,
            );
            let key: [u8; 16] = Md5::digest(&shared).into();
            let cipher = Aes128::new(GenericArray::from_slice(&key));
            for blk in creds.as_chunks_mut::<16>().0 {
                cipher.decrypt_block(GenericArray::from_mut_slice(blk));
            }
            assert_eq!(&creds[..3], b"bob");
            assert_eq!(creds[3], 0);
            assert_eq!(&creds[64..67], b"ab1");
            assert_eq!(creds[67], 0);

            // Auth OK
            s.write_all(&0u32.to_be_bytes()).await.unwrap();
            let _shared_flag = s.read_u8().await.unwrap();

            // ServerInit: 4x4 screen named "TestMac"
            s.write_all(&4u16.to_be_bytes()).await.unwrap();
            s.write_all(&4u16.to_be_bytes()).await.unwrap();
            s.write_all(&[0u8; 16]).await.unwrap();
            s.write_all(&7u32.to_be_bytes()).await.unwrap();
            s.write_all(b"TestMac").await.unwrap();

            // Consume SetPixelFormat (20B), SetEncodings (4 + 16B), FramebufferUpdateRequest (10B)
            let mut pf = [0u8; 20];
            s.read_exact(&mut pf).await.unwrap();
            let mut enc_hdr = [0u8; 4];
            s.read_exact(&mut enc_hdr).await.unwrap();
            let n_enc = u16::from_be_bytes([enc_hdr[2], enc_hdr[3]]) as usize;
            let mut encs = vec![0u8; n_enc * 4];
            s.read_exact(&mut encs).await.unwrap();
            let mut req = [0u8; 10];
            s.read_exact(&mut req).await.unwrap();

            // Send 1 Zlib-compressed 4x4 red pixel rect
            let raw = [0xAA, 0x22, 0x33, 0x00].repeat(16);
            let mut comp = Compress::new(Compression::fast(), true);
            let mut zout = vec![0u8; 256];
            comp.compress(&raw, &mut zout, FlushCompress::Sync).unwrap();
            let zlen = comp.total_out() as usize;
            zout.truncate(zlen);

            let mut fbu = Vec::new();
            fbu.extend_from_slice(&[0, 0, 0, 1]); // FramebufferUpdate, 1 rect
            fbu.extend_from_slice(&0u16.to_be_bytes());
            fbu.extend_from_slice(&0u16.to_be_bytes());
            fbu.extend_from_slice(&4u16.to_be_bytes());
            fbu.extend_from_slice(&4u16.to_be_bytes());
            fbu.extend_from_slice(&6i32.to_be_bytes()); // Zlib
            fbu.extend_from_slice(&(zout.len() as u32).to_be_bytes());
            fbu.extend_from_slice(&zout);
            s.write_all(&fbu).await.unwrap();

            // Read KeyEvents from auto-type unlock
            while let Ok(mt) = s.read_u8().await {
                match mt {
                    4 => {
                        let mut rest = [0u8; 7];
                        if s.read_exact(&mut rest).await.is_err() {
                            break;
                        }
                        let down = rest[0] != 0;
                        let ks = u32::from_be_bytes([rest[3], rest[4], rest[5], rest[6]]);
                        let _ = keys_tx.send((ks, down));
                    }
                    3 => {
                        let mut rest = [0u8; 9];
                        let _ = s.read_exact(&mut rest).await;
                    }
                    5 => {
                        // PointerEvent (5 bytes payload after type byte)
                        let mut rest = [0u8; 5];
                        let _ = s.read_exact(&mut rest).await;
                    }
                    _ => break,
                }
            }
        });

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<RfbEvent>();
        let handle = connect_and_run(
            vec![addr],
            "bob".into(),
            "ab1".into(),
            true,
            Duration::from_secs(3),
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        )
        .await
        .unwrap();

        let ev1 = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev1 {
            RfbEvent::Connected {
                width,
                height,
                server_name,
            } => {
                assert_eq!((width, height), (4, 4));
                assert_eq!(server_name, "TestMac");
            }
            other => panic!("expected Connected, got {other:?}"),
        }

        let ev2 = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev2 {
            RfbEvent::Frame {
                width,
                height,
                rgba,
            } => {
                assert_eq!((width, height), (4, 4));
                assert_eq!(&rgba[0..4], &[0xAA, 0x22, 0x33, 0xFF]);
            }
            other => panic!("expected Frame, got {other:?}"),
        }

        // Expect:
        // 1. 5 stuck-modifier key-ups (Shift_L, Shift_R, Control_L, Alt_L, Super_L)
        // 2. Shift_L reveal + Cmd+A (Super_L + 'a') + Backspace x2 clear + 'a', 'b', '1' + Return
        //    (NEVER Escape 0xFF1B and NEVER Space 0x0020!)
        let mut events = Vec::new();
        for _ in 0..23 {
            let ev = tokio::time::timeout(Duration::from_secs(4), keys_rx.recv())
                .await
                .unwrap()
                .unwrap();
            events.push(ev);
        }
        assert_eq!(
            &events[..5],
            &[
                (0xFFE1, false),
                (0xFFE2, false),
                (0xFFE3, false),
                (0xFFE9, false),
                (0xFFEB, false),
            ],
            "must explicitly release potentially stuck modifiers before unlock typing"
        );
        let keydowns: Vec<u32> = events
            .iter()
            .filter_map(|&(ks, down)| down.then_some(ks))
            .collect();
        assert!(
            !keydowns.contains(&0xFF1B),
            "must never send Escape on macOS lock screen"
        );
        assert!(
            !keydowns.contains(&0x0020),
            "must never send Space to wake macOS lock screen (pollutes already-focused field)"
        );
        assert_eq!(
            keydowns,
            vec![
                0xFFE1, 0xFFEB, 'a' as u32, 0xFF08, 0xFF08, 'a' as u32, 'b' as u32, '1' as u32,
                0xFF0D,
            ]
        );
        handle.close();
    }

    #[test]
    fn meaningful_non_black_frame_filters_black_and_near_black_waking_frames() {
        // Empty / truncated slices -> false
        assert!(!is_meaningful_non_black_frame(&[]));
        assert!(!is_meaningful_non_black_frame(&[255, 255, 255]));

        // Solid black (0, 0, 0, 255) -> false
        let solid_black = [0u8, 0, 0, 255].repeat(64 * 64);
        assert!(!is_meaningful_non_black_frame(&solid_black));

        // Near-black waking frame (12, 14, 16, 255) -> false
        let near_black = [12u8, 14, 16, 255].repeat(64 * 64);
        assert!(!is_meaningful_non_black_frame(&near_black));

        // Single stray bright pixel on a large black screen (e.g. lone waking cursor) -> false
        let mut lone_pixel = [0u8, 0, 0, 255].repeat(128 * 128);
        lone_pixel[0] = 255;
        lone_pixel[1] = 255;
        lone_pixel[2] = 255;
        assert!(!is_meaningful_non_black_frame(&lone_pixel));

        // Real UI lock-screen wallpaper / chrome -> true
        let real_ui = [48u8, 72, 110, 255].repeat(64 * 64);
        assert!(is_meaningful_non_black_frame(&real_ui));

        // Dark-mode lock screen (black wallpaper with bright clock / password box ~5% of frame) -> true
        let mut dark_mode_lock = [0u8, 0, 0, 255].repeat(100 * 100);
        for px in dark_mode_lock[..500 * 4].as_chunks_mut::<4>().0 {
            px[0] = 220;
            px[1] = 225;
            px[2] = 235;
            px[3] = 255;
        }
        assert!(is_meaningful_non_black_frame(&dark_mode_lock));
    }

    #[tokio::test]
    async fn unlock_waits_past_solid_black_frame_until_visible_ui_frame_arrives() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (first_key_time_tx, first_key_time_rx) =
            tokio::sync::oneshot::channel::<tokio::time::Instant>();
        let (lit_sent_tx, lit_sent_rx) = tokio::sync::oneshot::channel::<tokio::time::Instant>();

        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut cver = [0u8; 12];
            s.read_exact(&mut cver).await.unwrap();

            // Security Type 1 (None) for lightweight loopback verification
            s.write_all(&[1, 1]).await.unwrap();
            let _chosen = s.read_u8().await.unwrap();
            s.write_all(&0u32.to_be_bytes()).await.unwrap();
            let _shared = s.read_u8().await.unwrap();

            // ServerInit: 4x4 screen
            s.write_all(&4u16.to_be_bytes()).await.unwrap();
            s.write_all(&4u16.to_be_bytes()).await.unwrap();
            s.write_all(&[0u8; 16]).await.unwrap();
            s.write_all(&4u32.to_be_bytes()).await.unwrap();
            s.write_all(b"Wake").await.unwrap();

            let mut pf = [0u8; 20];
            s.read_exact(&mut pf).await.unwrap();
            let mut enc_hdr = [0u8; 4];
            s.read_exact(&mut enc_hdr).await.unwrap();
            let n_enc = u16::from_be_bytes([enc_hdr[2], enc_hdr[3]]) as usize;
            let mut encs = vec![0u8; n_enc * 4];
            s.read_exact(&mut encs).await.unwrap();
            let mut req = [0u8; 10];
            s.read_exact(&mut req).await.unwrap();

            // Frame 1: solid black waking frame (Raw 4x4 all zeros)
            let mut black_fbu = Vec::new();
            black_fbu.extend_from_slice(&[0, 0, 0, 1]);
            black_fbu.extend_from_slice(&0u16.to_be_bytes());
            black_fbu.extend_from_slice(&0u16.to_be_bytes());
            black_fbu.extend_from_slice(&4u16.to_be_bytes());
            black_fbu.extend_from_slice(&4u16.to_be_bytes());
            black_fbu.extend_from_slice(&0i32.to_be_bytes()); // Raw
            black_fbu.extend_from_slice(&[0u8; 4 * 4 * 4]);
            s.write_all(&black_fbu).await.unwrap();

            // Wait 550ms (> 250ms settle) before sending a real lit lock-screen frame;
            // if the black frame had falsely triggered first_frame_notify, keys would arrive around ~250ms.
            tokio::time::sleep(Duration::from_millis(550)).await;
            let lit_sent = tokio::time::Instant::now();
            let _ = lit_sent_tx.send(lit_sent);

            let mut lit_fbu = Vec::new();
            lit_fbu.extend_from_slice(&[0, 0, 0, 1]);
            lit_fbu.extend_from_slice(&0u16.to_be_bytes());
            lit_fbu.extend_from_slice(&0u16.to_be_bytes());
            lit_fbu.extend_from_slice(&4u16.to_be_bytes());
            lit_fbu.extend_from_slice(&4u16.to_be_bytes());
            lit_fbu.extend_from_slice(&0i32.to_be_bytes()); // Raw
            lit_fbu.extend_from_slice(&[80u8, 120, 200, 255].repeat(16));
            s.write_all(&lit_fbu).await.unwrap();

            let mut sent_first_key = Some(first_key_time_tx);
            while let Ok(mt) = s.read_u8().await {
                match mt {
                    4 => {
                        let mut rest = [0u8; 7];
                        if s.read_exact(&mut rest).await.is_err() {
                            break;
                        }
                        if let Some(tx) = sent_first_key.take() {
                            let _ = tx.send(tokio::time::Instant::now());
                            break;
                        }
                    }
                    3 => {
                        let mut rest = [0u8; 9];
                        let _ = s.read_exact(&mut rest).await;
                    }
                    5 => {
                        let mut rest = [0u8; 5];
                        let _ = s.read_exact(&mut rest).await;
                    }
                    _ => break,
                }
            }
        });

        let handle = connect_and_run_with_options(
            vec![addr],
            "bob".into(),
            "x".into(),
            true,
            Duration::from_secs(3),
            RfbConnectOptions {
                allow_insecure_none_auth: true,
            },
            |_| {},
        )
        .await
        .unwrap();

        let lit_sent = tokio::time::timeout(Duration::from_secs(2), lit_sent_rx)
            .await
            .unwrap()
            .unwrap();
        let first_key = tokio::time::timeout(Duration::from_secs(2), first_key_time_rx)
            .await
            .unwrap()
            .unwrap();

        // First unlock KeyEvent must occur AFTER the visible frame was delivered (plus ~250ms settle),
        // proving the initial solid-black frame did NOT prematurely trigger unlock typing.
        assert!(
            first_key >= lit_sent + Duration::from_millis(200),
            "unlock typing started too early (delta={:?}); black frame must not trigger first_frame_notify",
            first_key.saturating_duration_since(lit_sent)
        );
        handle.close();
    }

    #[tokio::test]
    async fn security_type_none_is_rejected_by_default() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut cver = [0u8; 12];
            let _ = s.read_exact(&mut cver).await;
            // Offer ONLY Security Type 1 (None)
            let _ = s.write_all(&[1, 1]).await;
        });

        let err = connect_and_run(
            vec![addr],
            "bob".into(),
            "secret".into(),
            false,
            Duration::from_secs(2),
            |_| {},
        )
        .await
        .err()
        .expect("Security Type 1 (None) MUST be rejected by default");
        assert!(
            matches!(err, RfbError::UnsupportedSecurity(ref types) if types == &[1]),
            "expected UnsupportedSecurity([1]), got {err:?}"
        );
    }

    #[test]
    fn apple_dh_rejects_degenerate_params_without_panicking() {
        let key_len = 128usize;
        let mut valid_prime = vec![0xCDu8; key_len];
        valid_prime[0] = 0xEF;
        valid_prime[key_len - 1] = 0xFD;
        let p = BigUint::from_bytes_be(&valid_prime);
        let valid_pub = pad_biguint_be(
            &BigUint::from(5u16).modpow(&BigUint::from(7u16), &p),
            key_len,
        );

        // p == 0 (previously panicked in BigUint::modpow!)
        let zero_prime = vec![0u8; key_len];
        assert!(matches!(
            build_apple_dh_response(5, &zero_prime, &valid_pub, "u", "p"),
            Err(RfbError::InvalidDhParams(128))
        ));

        // p == 1 and p == 2
        for small_p in [1u8, 2u8] {
            let mut prime = vec![0u8; key_len];
            prime[key_len - 1] = small_p;
            assert!(matches!(
                build_apple_dh_response(5, &prime, &valid_pub, "u", "p"),
                Err(RfbError::InvalidDhParams(128))
            ));
        }

        // g == 0, g == 1, and g >= p
        assert!(matches!(
            build_apple_dh_response(0, &valid_prime, &valid_pub, "u", "p"),
            Err(RfbError::InvalidDhParams(128))
        ));
        assert!(matches!(
            build_apple_dh_response(1, &valid_prime, &valid_pub, "u", "p"),
            Err(RfbError::InvalidDhParams(128))
        ));
        let mut tiny_p = vec![0u8; key_len];
        tiny_p[key_len - 1] = 5;
        assert!(matches!(
            build_apple_dh_response(5, &tiny_p, &valid_pub, "u", "p"),
            Err(RfbError::InvalidDhParams(128))
        ));

        // s_pub == 0, s_pub == 1, s_pub == p - 1, s_pub == p
        let zero_pub = vec![0u8; key_len];
        let mut one_pub = vec![0u8; key_len];
        one_pub[key_len - 1] = 1;
        let p_minus_1_pub = pad_biguint_be(&(&p - BigUint::from(1u8)), key_len);
        for bad_pub in [&zero_pub, &one_pub, &p_minus_1_pub, &valid_prime] {
            assert!(matches!(
                build_apple_dh_response(5, &valid_prime, bad_pub, "u", "p"),
                Err(RfbError::InvalidDhParams(128))
            ));
        }

        // Mismatched lengths
        assert!(matches!(
            build_apple_dh_response(5, &valid_prime, &valid_pub[..64], "u", "p"),
            Err(RfbError::InvalidDhParams(128))
        ));
    }

    #[tokio::test]
    async fn server_init_rejects_oversized_dimensions_and_drains_huge_name_bounded() {
        // 1. Oversized ServerInit dimensions (> MAX_FB_DIMENSION) must fail cleanly
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut cver = [0u8; 12];
            s.read_exact(&mut cver).await.unwrap();
            s.write_all(&[1, 1]).await.unwrap();
            let _ = s.read_u8().await.unwrap();
            s.write_all(&0u32.to_be_bytes()).await.unwrap();
            let _ = s.read_u8().await.unwrap();
            // Send 16384 x 16384 (> MAX_FB_DIMENSION = 8192)
            s.write_all(&16384u16.to_be_bytes()).await.unwrap();
            s.write_all(&16384u16.to_be_bytes()).await.unwrap();
        });
        let err = connect_and_run_with_options(
            vec![addr],
            "bob".into(),
            "pw".into(),
            false,
            Duration::from_secs(2),
            RfbConnectOptions {
                allow_insecure_none_auth: true,
            },
            |_| {},
        )
        .await
        .err()
        .expect("oversized ServerInit dimensions must be rejected");
        assert!(matches!(err, RfbError::Decode(_)), "got {err:?}");

        // 2. Malicious 4 GiB name_len followed by EOF must NOT allocate 4 GiB (bounded 4 KiB drain)
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener2.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut cver = [0u8; 12];
            s.read_exact(&mut cver).await.unwrap();
            s.write_all(&[1, 1]).await.unwrap();
            let _ = s.read_u8().await.unwrap();
            s.write_all(&0u32.to_be_bytes()).await.unwrap();
            let _ = s.read_u8().await.unwrap();
            s.write_all(&64u16.to_be_bytes()).await.unwrap();
            s.write_all(&64u16.to_be_bytes()).await.unwrap();
            s.write_all(&[0u8; 16]).await.unwrap();
            // Claim u32::MAX (4 GiB) desktop name and close immediately
            s.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
            s.write_all(&[b'A'; 1024]).await.unwrap();
            let _ = s.shutdown().await;
        });
        let err2 = connect_and_run_with_options(
            vec![addr2],
            "bob".into(),
            "pw".into(),
            false,
            Duration::from_secs(2),
            RfbConnectOptions {
                allow_insecure_none_auth: true,
            },
            |_| {},
        )
        .await
        .err()
        .expect("truncated 4 GiB name_len must fail with IO error without OOM");
        assert!(matches!(err2, RfbError::Io(_)), "got {err2:?}");
    }

    #[tokio::test]
    async fn zlib_rect_out_of_bounds_or_oversized_is_rejected_before_inflate() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut cver = [0u8; 12];
            s.read_exact(&mut cver).await.unwrap();
            s.write_all(&[1, 1]).await.unwrap();
            let _ = s.read_u8().await.unwrap();
            s.write_all(&0u32.to_be_bytes()).await.unwrap();
            let _ = s.read_u8().await.unwrap();

            // ServerInit: 16x16 framebuffer
            s.write_all(&16u16.to_be_bytes()).await.unwrap();
            s.write_all(&16u16.to_be_bytes()).await.unwrap();
            s.write_all(&[0u8; 16]).await.unwrap();
            s.write_all(&4u32.to_be_bytes()).await.unwrap();
            s.write_all(b"Bomb").await.unwrap();

            let mut pf = [0u8; 20];
            s.read_exact(&mut pf).await.unwrap();
            let mut enc_hdr = [0u8; 4];
            s.read_exact(&mut enc_hdr).await.unwrap();
            let n_enc = u16::from_be_bytes([enc_hdr[2], enc_hdr[3]]) as usize;
            let mut encs = vec![0u8; n_enc * 4];
            s.read_exact(&mut encs).await.unwrap();
            let mut req = [0u8; 10];
            s.read_exact(&mut req).await.unwrap();

            // Send malicious Zlib rect claiming rx=10, rw=65535, rh=65535 (way out of 16x16 bounds & > MAX_RECT_BYTES)
            let mut fbu = Vec::new();
            fbu.extend_from_slice(&[0, 0, 0, 1]);
            fbu.extend_from_slice(&10u16.to_be_bytes());
            fbu.extend_from_slice(&0u16.to_be_bytes());
            fbu.extend_from_slice(&65535u16.to_be_bytes());
            fbu.extend_from_slice(&65535u16.to_be_bytes());
            fbu.extend_from_slice(&6i32.to_be_bytes()); // Zlib
            fbu.extend_from_slice(&4u32.to_be_bytes()); // tiny compressed payload
            fbu.extend_from_slice(&[0x78, 0x01, 0x01, 0x00]);
            let _ = s.write_all(&fbu).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<RfbEvent>();
        let handle = connect_and_run_with_options(
            vec![addr],
            "bob".into(),
            "pw".into(),
            false,
            Duration::from_secs(2),
            RfbConnectOptions {
                allow_insecure_none_auth: true,
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        )
        .await
        .unwrap();

        let _connected = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let err_ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(err_ev, RfbEvent::Error(ref msg) if msg.contains("bounds") || msg.contains("cap")),
            "expected bounds/cap Error event, got {err_ev:?}"
        );
        handle.close();
    }

    #[tokio::test]
    async fn server_cut_text_over_1mib_drains_cleanly_without_stream_desync() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut cver = [0u8; 12];
            s.read_exact(&mut cver).await.unwrap();
            s.write_all(&[1, 1]).await.unwrap();
            let _ = s.read_u8().await.unwrap();
            s.write_all(&0u32.to_be_bytes()).await.unwrap();
            let _ = s.read_u8().await.unwrap();

            // ServerInit: 4x4 screen with 20 KiB desktop name (tests bounded name drain too!)
            s.write_all(&4u16.to_be_bytes()).await.unwrap();
            s.write_all(&4u16.to_be_bytes()).await.unwrap();
            s.write_all(&[0u8; 16]).await.unwrap();
            let long_name_len = 20 * 1024usize;
            s.write_all(&(long_name_len as u32).to_be_bytes())
                .await
                .unwrap();
            s.write_all(&vec![b'N'; long_name_len]).await.unwrap();

            let mut pf = [0u8; 20];
            s.read_exact(&mut pf).await.unwrap();
            let mut enc_hdr = [0u8; 4];
            s.read_exact(&mut enc_hdr).await.unwrap();
            let n_enc = u16::from_be_bytes([enc_hdr[2], enc_hdr[3]]) as usize;
            let mut encs = vec![0u8; n_enc * 4];
            s.read_exact(&mut encs).await.unwrap();
            let mut req = [0u8; 10];
            s.read_exact(&mut req).await.unwrap();

            // Send 1.5 MiB ServerCutText (> old 1 MiB cap that desynced the stream!)
            let cut_len = 1536 * 1024usize;
            s.write_all(&[3, 0, 0, 0]).await.unwrap();
            s.write_all(&(cut_len as u32).to_be_bytes()).await.unwrap();
            let chunk = vec![b'X'; 64 * 1024];
            for _ in 0..(cut_len / chunk.len()) {
                s.write_all(&chunk).await.unwrap();
            }

            // Immediately follow with a valid 4x4 Raw FramebufferUpdate; if stream stayed in sync,
            // the client MUST decode these exact RGBA bytes cleanly.
            let mut fbu = Vec::new();
            fbu.extend_from_slice(&[0, 0, 0, 1]);
            fbu.extend_from_slice(&0u16.to_be_bytes());
            fbu.extend_from_slice(&0u16.to_be_bytes());
            fbu.extend_from_slice(&4u16.to_be_bytes());
            fbu.extend_from_slice(&4u16.to_be_bytes());
            fbu.extend_from_slice(&0i32.to_be_bytes()); // Raw
            fbu.extend_from_slice(&[0x11, 0x22, 0x33, 0x00].repeat(16));
            s.write_all(&fbu).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<RfbEvent>();
        let handle = connect_and_run_with_options(
            vec![addr],
            "bob".into(),
            "pw".into(),
            false,
            Duration::from_secs(3),
            RfbConnectOptions {
                allow_insecure_none_auth: true,
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        )
        .await
        .unwrap();

        let ev1 = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev1 {
            RfbEvent::Connected {
                width,
                height,
                server_name,
            } => {
                assert_eq!((width, height), (4, 4));
                assert_eq!(server_name.len(), 512);
            }
            other => panic!("expected Connected, got {other:?}"),
        }

        let ev2 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev2 {
            RfbEvent::Frame {
                width,
                height,
                rgba,
            } => {
                assert_eq!((width, height), (4, 4));
                assert_eq!(&rgba[0..4], &[0x11, 0x22, 0x33, 0xFF]);
            }
            other => panic!("expected Frame after 1.5 MiB ServerCutText, got {other:?}"),
        }
        handle.close();
    }

    #[tokio::test]
    async fn multimonitor_hidpi_zlib_rect_over_64mib_decodes_cleanly_with_streaming_downscale() {
        // Reproduces macOS multi-monitor screensharingd (e.g. Built-in Retina + LG 4K HiDPI 6016x3384
        // + vertical 1080x1920 -> 7096x5722 desktop) where Display 4's Zlib rect is 6016x3384x4 =
        // 81.4 MiB (> old 64 MiB MAX_RECT_BYTES cap) followed by a second rect on the same Zlib stream.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut cver = [0u8; 12];
            s.read_exact(&mut cver).await.unwrap();
            s.write_all(&[1, 1]).await.unwrap();
            let _ = s.read_u8().await.unwrap();
            s.write_all(&0u32.to_be_bytes()).await.unwrap();
            let _ = s.read_u8().await.unwrap();

            // ServerInit: 7096 x 5722 multi-monitor desktop
            s.write_all(&7096u16.to_be_bytes()).await.unwrap();
            s.write_all(&5722u16.to_be_bytes()).await.unwrap();
            s.write_all(&[0u8; 16]).await.unwrap();
            s.write_all(&8u32.to_be_bytes()).await.unwrap();
            s.write_all(b"MacMulti").await.unwrap();

            let mut pf = [0u8; 20];
            s.read_exact(&mut pf).await.unwrap();
            let mut enc_hdr = [0u8; 4];
            s.read_exact(&mut enc_hdr).await.unwrap();
            let n_enc = u16::from_be_bytes([enc_hdr[2], enc_hdr[3]]) as usize;
            let mut encs = vec![0u8; n_enc * 4];
            s.read_exact(&mut encs).await.unwrap();
            let mut req = [0u8; 10];
            s.read_exact(&mut req).await.unwrap();

            let mut comp = Compress::new(Compression::fast(), true);
            let compress_solid_rect =
                |comp: &mut Compress, rw: usize, rh: usize, pixel: [u8; 4]| -> Vec<u8> {
                    let row: Vec<u8> = pixel.repeat(rw);
                    let mut out = Vec::new();
                    let mut scratch = vec![0u8; 64 * 1024];
                    for r in 0..rh {
                        let flush = if r + 1 == rh {
                            FlushCompress::Sync
                        } else {
                            FlushCompress::None
                        };
                        let mut in_off = 0usize;
                        loop {
                            let before_in = comp.total_in();
                            let before_out = comp.total_out();
                            comp.compress(&row[in_off..], &mut scratch, flush).unwrap();
                            let consumed = (comp.total_in() - before_in) as usize;
                            let produced = (comp.total_out() - before_out) as usize;
                            in_off += consumed;
                            out.extend_from_slice(&scratch[..produced]);
                            if in_off == row.len()
                                && (flush == FlushCompress::None || produced < scratch.len())
                            {
                                break;
                            }
                        }
                    }
                    out
                };

            // Rect 1: 6016 x 3384 = 81,432,576 bytes uncompressed (> 64 MiB!) at (1080, 0)
            let z1 = compress_solid_rect(&mut comp, 6016, 3384, [0x22, 0x99, 0xCC, 0x00]);
            // Rect 2: 1080 x 1920 at (0, 1004) on the SAME persistent Zlib stream
            let z2 = compress_solid_rect(&mut comp, 1080, 1920, [0xEE, 0x44, 0x11, 0x00]);

            let mut fbu = Vec::new();
            fbu.extend_from_slice(&[0, 0, 0, 2]); // FramebufferUpdate, 2 rects
            // Rect 1 header + payload
            fbu.extend_from_slice(&1080u16.to_be_bytes());
            fbu.extend_from_slice(&0u16.to_be_bytes());
            fbu.extend_from_slice(&6016u16.to_be_bytes());
            fbu.extend_from_slice(&3384u16.to_be_bytes());
            fbu.extend_from_slice(&6i32.to_be_bytes());
            fbu.extend_from_slice(&(z1.len() as u32).to_be_bytes());
            fbu.extend_from_slice(&z1);
            // Rect 2 header + payload
            fbu.extend_from_slice(&0u16.to_be_bytes());
            fbu.extend_from_slice(&1004u16.to_be_bytes());
            fbu.extend_from_slice(&1080u16.to_be_bytes());
            fbu.extend_from_slice(&1920u16.to_be_bytes());
            fbu.extend_from_slice(&6i32.to_be_bytes());
            fbu.extend_from_slice(&(z2.len() as u32).to_be_bytes());
            fbu.extend_from_slice(&z2);
            s.write_all(&fbu).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
        });

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<RfbEvent>();
        let handle = connect_and_run_with_options(
            vec![addr],
            "chenmin".into(),
            "pw".into(),
            false,
            Duration::from_secs(5),
            RfbConnectOptions {
                allow_insecure_none_auth: true,
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        )
        .await
        .unwrap();

        let ev1 = tokio::time::timeout(Duration::from_secs(3), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev1,
            RfbEvent::Connected {
                width: 7096,
                height: 5722,
                ..
            }
        ));

        let ev2 = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev2 {
            RfbEvent::Frame {
                width,
                height,
                rgba,
            } => {
                assert_eq!(width, 1280);
                assert!(height > 1000 && height <= 1280);
                assert_eq!(rgba.len(), (width as usize) * (height as usize) * 4);
                // Pixel inside Rect 1 (top-right monitor: ox=800, oy=200) -> [0x22, 0x99, 0xCC, 0xFF]
                let off1 = (200 * (width as usize) + 800) * 4;
                assert_eq!(&rgba[off1..off1 + 4], &[0x22, 0x99, 0xCC, 0xFF]);
                // Pixel inside Rect 2 (left vertical monitor: ox=50, oy=300) -> [0xEE, 0x44, 0x11, 0xFF]
                let off2 = (300 * (width as usize) + 50) * 4;
                assert_eq!(&rgba[off2..off2 + 4], &[0xEE, 0x44, 0x11, 0xFF]);
            }
            other => panic!("expected Frame for 81.4 MiB multi-monitor Zlib rect, got {other:?}"),
        }
        handle.close();
    }

    #[test]
    fn zeroize_scrubs_sensitive_buffer_on_drop() {
        use zeroize::Zeroize;
        let mut secret = Zeroizing::new(b"top-secret-password".to_vec());
        assert_eq!(secret.as_slice(), b"top-secret-password");
        secret.zeroize();
        assert!(secret.iter().all(|&b| b == 0));
    }

    #[test]
    fn adversarial_malformed_inputs_never_panic_in_vela_rfb() {
        // Deterministic PRNG exercising all RFB parsers/crypto/framebuffer helpers across 1,500
        // corrupted, zero-size, extreme-dimension, and degenerate DH inputs — zero panics allowed!
        let mut state: u64 = 0x517C_C1B7_2722_0A95;
        let mut next_u64 = || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        let mut raw_buf = Vec::with_capacity(256);
        let mut fb = vec![0u8; 32 * 32 * 4];
        for i in 0..1_500usize {
            let len = (next_u64() as usize) % 128;
            raw_buf.clear();
            for _ in 0..len {
                raw_buf.push((next_u64() & 0xFF) as u8);
            }

            // 1. Degenerate & adversarial Apple DH parameters (short/zero/max-edge/random)
            let g = (next_u64() & 0xFFFF) as u16;
            let p_len = (next_u64() as usize) % 16;
            let s_len = (next_u64() as usize) % 16;
            let p_bytes: Vec<u8> = (0..p_len).map(|_| (next_u64() & 0xFF) as u8).collect();
            let s_bytes: Vec<u8> = (0..s_len).map(|_| (next_u64() & 0xFF) as u8).collect();
            let _ = build_apple_dh_response(g, &p_bytes, &s_bytes, "user", "pass");
            let _ = pad_biguint_be(
                &BigUint::from_bytes_be(&p_bytes),
                (next_u64() as usize) % 32,
            );

            // 2. Keysym mapper over edge unicode scalar values
            if let Some(ch) = char::from_u32((next_u64() & 0x10_FFFF) as u32) {
                let _ = char_to_rfb_keysym(ch);
            }

            // 3. Rect bounds, Zlib inflate with corrupted compressed bytes, blit & copy_rect
            let rx = (next_u64() & 0xFFFF) as usize;
            let ry = (next_u64() & 0xFFFF) as usize;
            let rw = (next_u64() & 0xFFFF) as usize;
            let rh = (next_u64() & 0xFFFF) as usize;
            let _ = rect_in_bounds(rx, ry, rw, rh, 32, 32);

            let mut decomp = Decompress::new(true);
            let expected = (next_u64() as usize) % 1024;
            let _ = inflate_rect(&mut decomp, &raw_buf, expected);

            let mut decomp_stream = Decompress::new(true);
            let mut stream_row_buf = Vec::new();
            let _ = inflate_rect_into_scaled_fb(
                &mut decomp_stream,
                &raw_buf,
                &mut fb,
                64,
                64,
                32,
                32,
                rx % 64,
                ry % 64,
                (rw % 64).min(64 - (rx % 64)),
                (rh % 64).min(64 - (ry % 64)),
                &mut stream_row_buf,
            );

            // Bounded random blit/copy into 32x32 framebuffer
            let bw = (next_u64() % 40) as usize;
            let bh = (next_u64() % 40) as usize;
            let bx = (next_u64() % 40) as usize;
            let by = (next_u64() % 40) as usize;
            blit_rgba(&mut fb, 32, 32, bx, by, bw, bh, &raw_buf);
            copy_rect(
                &mut fb,
                32,
                32,
                (next_u64() % 40) as usize,
                (next_u64() % 40) as usize,
                bx,
                by,
                bw,
                bh,
            );

            // 4. Downscale & meaningful frame checks across malformed lengths/dimensions
            if i % 10 == 0 {
                let dw = ((next_u64() % 16) + 1) as usize;
                let dh = ((next_u64() % 16) + 1) as usize;
                let valid_fb = vec![(i & 0xFF) as u8; dw * dh * 4];
                let _ = downscale_rgba(&valid_fb, dw, dh, ((next_u64() % 16) + 1) as usize);
                let _ = is_meaningful_non_black_frame(&valid_fb);
            }
            let _ = is_meaningful_non_black_frame(&raw_buf);
        }
    }
}
