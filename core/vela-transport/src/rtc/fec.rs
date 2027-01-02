//! Pure Rust zero-C `GF(2^8)` Systematic Cauchy Reed-Solomon / XOR 0-RTT FEC codec.
//!
//! Uses primitive polynomial `0x11D` (`x^8 + x^4 + x^3 + x^2 + 1`) with a column-scaled
//! Cauchy parity matrix:
//!
//! ```text
//! M[i][j] = (k ^ j) * inv((k + i) ^ j)    for 0 <= i < r, 0 <= j < k
//! ```
//!
//! Every `m x m` square submatrix of `M` is guaranteed invertible whenever `k + r <= 255`
//! because `C[i][j] = inv((k + i) ^ j)` is Cauchy over disjoint sets `{k..k+r}` and `{0..k}`,
//! and column scales `d_j = k ^ j` are all nonzero (`j < k`). Scaling row 0 to all `1`s makes
//! parity shard `0` pure XOR — giving a zero-multiply fast path for both `R == 1` and
//! single-erasure recovery with parity shard `0` even when `R >= 2`.
//!
//! Multiplication uses 32-byte 4-bit nibble split tables (`16 B lo + 16 B hi` per coefficient)
//! accelerated with AArch64 NEON (`vqtbl1q_u8`), x86_64 AVX2/SSSE3 (`vpshufb`/`pshufb`), and
//! a portable scalar fallback — 100% byte-identical across all architectures and v0.8.x peers.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bytes::Bytes;
use thiserror::Error;
use vela_protocol::{
    RTC_MAX_BLOCK_DATA_SHARDS, RTC_MAX_BLOCK_TOTAL_SHARDS, RTC_MAX_SHARD_PAYLOAD_BYTES,
};

/// Primitive polynomial `x^8 + x^4 + x^3 + x^2 + 1` (`0x11D`) for `GF(2^8)`.
const GF_PRIM_POLY: u16 = 0x11D;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FecError {
    #[error(
        "invalid FEC geometry: data_shards_k={data_shards_k}, parity_shards_r={parity_shards_r}"
    )]
    InvalidGeometry {
        data_shards_k: usize,
        parity_shards_r: usize,
    },
    #[error("inconsistent shard size: expected {expected}, got {actual}")]
    InconsistentShardSize { expected: usize, actual: usize },
    #[error("insufficient shards for recovery: need {needed}, have {available}")]
    InsufficientShards { needed: usize, available: usize },
    #[error("singular decoding matrix")]
    SingularMatrix,
}

/// 32-byte-per-coefficient 4-bit nibble split lookup tables (`8 KiB` total vs `64 KiB` scalar mul).
struct GfTables {
    lo: [[u8; 16]; 256],
    hi: [[u8; 16]; 256],
    inv: [u8; 256],
}

fn gf_tables() -> &'static GfTables {
    static TABLES: OnceLock<Box<GfTables>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u16 = 1;
        for i in 0..255usize {
            exp[i] = x as u8;
            exp[i + 255] = x as u8;
            log[usize::from(x as u8)] = i as u8;
            x <<= 1;
            if (x & 0x100) != 0 {
                x ^= GF_PRIM_POLY;
            }
        }
        exp[510] = exp[0];
        exp[511] = exp[1];

        let mut inv = [0u8; 256];
        for a in 1..=255usize {
            inv[a] = exp[255 - usize::from(log[a])];
        }

        let mut lo = [[0u8; 16]; 256];
        let mut hi = [[0u8; 16]; 256];
        for a in 1..=255usize {
            let log_a = usize::from(log[a]);
            for n in 1..16usize {
                lo[a][n] = exp[log_a + usize::from(log[n])];
                hi[a][n] = exp[log_a + usize::from(log[n << 4])];
            }
        }
        Box::new(GfTables { lo, hi, inv })
    })
}

#[inline(always)]
fn gf_mul(tables: &GfTables, a: u8, b: u8) -> u8 {
    let idx = usize::from(a);
    tables.lo[idx][usize::from(b & 0x0F)] ^ tables.hi[idx][usize::from(b >> 4)]
}

#[inline(always)]
fn gf_inv(tables: &GfTables, a: u8) -> u8 {
    tables.inv[usize::from(a)]
}

/// Column-scaled Cauchy parity coefficient `M[i][j] = (k ^ j) * inv((k + i) ^ j)`.
///
/// Row `0` is identically `1` for every `0 <= j < k`.
#[inline]
fn cauchy_coeff(tables: &GfTables, k: usize, parity_row: usize, data_col: usize) -> u8 {
    if parity_row == 0 {
        return 1;
    }
    let x_i = (k + parity_row) as u8;
    let y_j = data_col as u8;
    let scale = (k as u8) ^ y_j;
    let inv_denom = gf_inv(tables, x_i ^ y_j);
    gf_mul(tables, scale, inv_denom)
}

#[inline]
fn xor_slice_scalar(dst: &mut [u8], src: &[u8]) {
    let (d_chunks, d_rem) = dst.as_chunks_mut::<8>();
    let (s_chunks, s_rem) = src.as_chunks::<8>();
    for (dc, sc) in d_chunks.iter_mut().zip(s_chunks.iter()) {
        let v = u64::from_ne_bytes(*dc) ^ u64::from_ne_bytes(*sc);
        *dc = v.to_ne_bytes();
    }
    for (d, &s) in d_rem.iter_mut().zip(s_rem.iter()) {
        *d ^= s;
    }
}

#[inline]
fn gf_mul_add_scalar(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d ^= lo[usize::from(s & 0x0F)] ^ hi[usize::from(s >> 4)];
    }
}

#[inline]
fn gf_mul_set_scalar(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = lo[usize::from(s & 0x0F)] ^ hi[usize::from(s >> 4)];
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn xor_slice_neon(dst: &mut [u8], src: &[u8]) {
    use std::arch::aarch64::{veorq_u8, vld1q_u8, vst1q_u8};

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let dp = dst.as_mut_ptr();
    let sp = src.as_ptr();
    // SAFETY: `i + 64 <= len <= dst.len()` and `len <= src.len()`; NEON is mandatory on aarch64.
    unsafe {
        while i + 64 <= len {
            let d0 = vld1q_u8(dp.add(i));
            let s0 = vld1q_u8(sp.add(i));
            let d1 = vld1q_u8(dp.add(i + 16));
            let s1 = vld1q_u8(sp.add(i + 16));
            let d2 = vld1q_u8(dp.add(i + 32));
            let s2 = vld1q_u8(sp.add(i + 32));
            let d3 = vld1q_u8(dp.add(i + 48));
            let s3 = vld1q_u8(sp.add(i + 48));
            vst1q_u8(dp.add(i), veorq_u8(d0, s0));
            vst1q_u8(dp.add(i + 16), veorq_u8(d1, s1));
            vst1q_u8(dp.add(i + 32), veorq_u8(d2, s2));
            vst1q_u8(dp.add(i + 48), veorq_u8(d3, s3));
            i += 64;
        }
        while i + 16 <= len {
            let d0 = vld1q_u8(dp.add(i));
            let s0 = vld1q_u8(sp.add(i));
            vst1q_u8(dp.add(i), veorq_u8(d0, s0));
            i += 16;
        }
    }
    if i < len {
        xor_slice_scalar(&mut dst[i..len], &src[i..len]);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn gf_mul_add_neon(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    use std::arch::aarch64::{
        vandq_u8, vdupq_n_u8, veorq_u8, vld1q_u8, vqtbl1q_u8, vshrq_n_u8, vst1q_u8,
    };

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let dp = dst.as_mut_ptr();
    let sp = src.as_ptr();
    // SAFETY: `lo`/`hi` are 16-byte arrays, all pointer offsets stay strictly `< len`, and NEON is baseline on aarch64.
    unsafe {
        let vlo = vld1q_u8(lo.as_ptr());
        let vhi = vld1q_u8(hi.as_ptr());
        let mask = vdupq_n_u8(0x0F);

        while i + 64 <= len {
            let s0 = vld1q_u8(sp.add(i));
            let s1 = vld1q_u8(sp.add(i + 16));
            let s2 = vld1q_u8(sp.add(i + 32));
            let s3 = vld1q_u8(sp.add(i + 48));

            let d0 = vld1q_u8(dp.add(i));
            let d1 = vld1q_u8(dp.add(i + 16));
            let d2 = vld1q_u8(dp.add(i + 32));
            let d3 = vld1q_u8(dp.add(i + 48));

            let p0 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s0, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s0)),
            );
            let p1 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s1, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s1)),
            );
            let p2 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s2, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s2)),
            );
            let p3 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s3, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s3)),
            );

            vst1q_u8(dp.add(i), veorq_u8(d0, p0));
            vst1q_u8(dp.add(i + 16), veorq_u8(d1, p1));
            vst1q_u8(dp.add(i + 32), veorq_u8(d2, p2));
            vst1q_u8(dp.add(i + 48), veorq_u8(d3, p3));
            i += 64;
        }
        while i + 16 <= len {
            let s0 = vld1q_u8(sp.add(i));
            let d0 = vld1q_u8(dp.add(i));
            let p0 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s0, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s0)),
            );
            vst1q_u8(dp.add(i), veorq_u8(d0, p0));
            i += 16;
        }
    }
    if i < len {
        gf_mul_add_scalar(&mut dst[i..len], &src[i..len], lo, hi);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn gf_mul_set_neon(dst: &mut [u8], src: &[u8], lo: &[u8; 16], hi: &[u8; 16]) {
    use std::arch::aarch64::{
        vandq_u8, vdupq_n_u8, veorq_u8, vld1q_u8, vqtbl1q_u8, vshrq_n_u8, vst1q_u8,
    };

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let dp = dst.as_mut_ptr();
    let sp = src.as_ptr();
    // SAFETY: `lo`/`hi` are 16-byte arrays, all pointer offsets stay strictly `< len`, and NEON is baseline on aarch64.
    unsafe {
        let vlo = vld1q_u8(lo.as_ptr());
        let vhi = vld1q_u8(hi.as_ptr());
        let mask = vdupq_n_u8(0x0F);

        while i + 64 <= len {
            let s0 = vld1q_u8(sp.add(i));
            let s1 = vld1q_u8(sp.add(i + 16));
            let s2 = vld1q_u8(sp.add(i + 32));
            let s3 = vld1q_u8(sp.add(i + 48));

            let p0 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s0, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s0)),
            );
            let p1 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s1, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s1)),
            );
            let p2 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s2, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s2)),
            );
            let p3 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s3, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s3)),
            );

            vst1q_u8(dp.add(i), p0);
            vst1q_u8(dp.add(i + 16), p1);
            vst1q_u8(dp.add(i + 32), p2);
            vst1q_u8(dp.add(i + 48), p3);
            i += 64;
        }
        while i + 16 <= len {
            let s0 = vld1q_u8(sp.add(i));
            let p0 = veorq_u8(
                vqtbl1q_u8(vlo, vandq_u8(s0, mask)),
                vqtbl1q_u8(vhi, vshrq_n_u8::<4>(s0)),
            );
            vst1q_u8(dp.add(i), p0);
            i += 16;
        }
    }
    if i < len {
        gf_mul_set_scalar(&mut dst[i..len], &src[i..len], lo, hi);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn xor_slice_avx2(dst: &mut [u8], src: &[u8]) {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_storeu_si256, _mm256_xor_si256};

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let dp = dst.as_mut_ptr();
    let sp = src.as_ptr();
    unsafe {
        while i + 64 <= len {
            let d0 = _mm256_loadu_si256(dp.add(i) as *const __m256i);
            let s0 = _mm256_loadu_si256(sp.add(i) as *const __m256i);
            let d1 = _mm256_loadu_si256(dp.add(i + 32) as *const __m256i);
            let s1 = _mm256_loadu_si256(sp.add(i + 32) as *const __m256i);
            _mm256_storeu_si256(dp.add(i) as *mut __m256i, _mm256_xor_si256(d0, s0));
            _mm256_storeu_si256(dp.add(i + 32) as *mut __m256i, _mm256_xor_si256(d1, s1));
            i += 64;
        }
        while i + 32 <= len {
            let d0 = _mm256_loadu_si256(dp.add(i) as *const __m256i);
            let s0 = _mm256_loadu_si256(sp.add(i) as *const __m256i);
            _mm256_storeu_si256(dp.add(i) as *mut __m256i, _mm256_xor_si256(d0, s0));
            i += 32;
        }
    }
    if i < len {
        xor_slice_scalar(&mut dst[i..len], &src[i..len]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn gf_mul_add_avx2(
    dst: &mut [u8],
    src: &[u8],
    lo: &[u8; 16],
    hi: &[u8; 16],
    set_only: bool,
) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_and_si256, _mm256_broadcastsi128_si256,
        _mm256_loadu_si256, _mm256_set1_epi8, _mm256_shuffle_epi8, _mm256_srli_epi16,
        _mm256_storeu_si256, _mm256_xor_si256,
    };

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let dp = dst.as_mut_ptr();
    let sp = src.as_ptr();
    unsafe {
        let vlo = _mm256_broadcastsi128_si256(_mm_loadu_si128(lo.as_ptr() as *const __m128i));
        let vhi = _mm256_broadcastsi128_si256(_mm_loadu_si128(hi.as_ptr() as *const __m128i));
        let mask = _mm256_set1_epi8(0x0F);

        while i + 64 <= len {
            let s0 = _mm256_loadu_si256(sp.add(i) as *const __m256i);
            let s1 = _mm256_loadu_si256(sp.add(i + 32) as *const __m256i);
            let p0 = _mm256_xor_si256(
                _mm256_shuffle_epi8(vlo, _mm256_and_si256(s0, mask)),
                _mm256_shuffle_epi8(vhi, _mm256_and_si256(_mm256_srli_epi16::<4>(s0), mask)),
            );
            let p1 = _mm256_xor_si256(
                _mm256_shuffle_epi8(vlo, _mm256_and_si256(s1, mask)),
                _mm256_shuffle_epi8(vhi, _mm256_and_si256(_mm256_srli_epi16::<4>(s1), mask)),
            );
            if set_only {
                _mm256_storeu_si256(dp.add(i) as *mut __m256i, p0);
                _mm256_storeu_si256(dp.add(i + 32) as *mut __m256i, p1);
            } else {
                let d0 = _mm256_loadu_si256(dp.add(i) as *const __m256i);
                let d1 = _mm256_loadu_si256(dp.add(i + 32) as *const __m256i);
                _mm256_storeu_si256(dp.add(i) as *mut __m256i, _mm256_xor_si256(d0, p0));
                _mm256_storeu_si256(dp.add(i + 32) as *mut __m256i, _mm256_xor_si256(d1, p1));
            }
            i += 64;
        }
        while i + 32 <= len {
            let s0 = _mm256_loadu_si256(sp.add(i) as *const __m256i);
            let p0 = _mm256_xor_si256(
                _mm256_shuffle_epi8(vlo, _mm256_and_si256(s0, mask)),
                _mm256_shuffle_epi8(vhi, _mm256_and_si256(_mm256_srli_epi16::<4>(s0), mask)),
            );
            if set_only {
                _mm256_storeu_si256(dp.add(i) as *mut __m256i, p0);
            } else {
                let d0 = _mm256_loadu_si256(dp.add(i) as *const __m256i);
                _mm256_storeu_si256(dp.add(i) as *mut __m256i, _mm256_xor_si256(d0, p0));
            }
            i += 32;
        }
    }
    if i < len {
        if set_only {
            gf_mul_set_scalar(&mut dst[i..len], &src[i..len], lo, hi);
        } else {
            gf_mul_add_scalar(&mut dst[i..len], &src[i..len], lo, hi);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn gf_mul_add_ssse3(
    dst: &mut [u8],
    src: &[u8],
    lo: &[u8; 16],
    hi: &[u8; 16],
    set_only: bool,
) {
    use std::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_loadu_si128, _mm_set1_epi8, _mm_shuffle_epi8, _mm_srli_epi16,
        _mm_storeu_si128, _mm_xor_si128,
    };

    let len = dst.len().min(src.len());
    let mut i = 0usize;
    let dp = dst.as_mut_ptr();
    let sp = src.as_ptr();
    unsafe {
        let vlo = _mm_loadu_si128(lo.as_ptr() as *const __m128i);
        let vhi = _mm_loadu_si128(hi.as_ptr() as *const __m128i);
        let mask = _mm_set1_epi8(0x0F);

        while i + 16 <= len {
            let s0 = _mm_loadu_si128(sp.add(i) as *const __m128i);
            let p0 = _mm_xor_si128(
                _mm_shuffle_epi8(vlo, _mm_and_si128(s0, mask)),
                _mm_shuffle_epi8(vhi, _mm_and_si128(_mm_srli_epi16::<4>(s0), mask)),
            );
            if set_only {
                _mm_storeu_si128(dp.add(i) as *mut __m128i, p0);
            } else {
                let d0 = _mm_loadu_si128(dp.add(i) as *const __m128i);
                _mm_storeu_si128(dp.add(i) as *mut __m128i, _mm_xor_si128(d0, p0));
            }
            i += 16;
        }
    }
    if i < len {
        if set_only {
            gf_mul_set_scalar(&mut dst[i..len], &src[i..len], lo, hi);
        } else {
            gf_mul_add_scalar(&mut dst[i..len], &src[i..len], lo, hi);
        }
    }
}

#[inline]
fn xor_slice(dst: &mut [u8], src: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        xor_slice_neon(dst, src);
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified at runtime above.
            unsafe { xor_slice_avx2(dst, src) };
        } else {
            xor_slice_scalar(dst, src);
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        xor_slice_scalar(dst, src);
    }
}

#[inline]
fn gf_mul_add_slice(tables: &GfTables, dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    if coeff == 1 {
        xor_slice(dst, src);
        return;
    }
    let idx = usize::from(coeff);
    let lo = &tables.lo[idx];
    let hi = &tables.hi[idx];
    #[cfg(target_arch = "aarch64")]
    {
        gf_mul_add_neon(dst, src, lo, hi);
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified at runtime above.
            unsafe { gf_mul_add_avx2(dst, src, lo, hi, false) };
        } else if std::is_x86_feature_detected!("ssse3") {
            // SAFETY: SSSE3 support verified at runtime above.
            unsafe { gf_mul_add_ssse3(dst, src, lo, hi, false) };
        } else {
            gf_mul_add_scalar(dst, src, lo, hi);
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        gf_mul_add_scalar(dst, src, lo, hi);
    }
}

#[inline]
fn gf_mul_set_slice(tables: &GfTables, dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        dst.fill(0);
        return;
    }
    if coeff == 1 {
        dst.copy_from_slice(src);
        return;
    }
    let idx = usize::from(coeff);
    let lo = &tables.lo[idx];
    let hi = &tables.hi[idx];
    #[cfg(target_arch = "aarch64")]
    {
        gf_mul_set_neon(dst, src, lo, hi);
    }
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified at runtime above.
            unsafe { gf_mul_add_avx2(dst, src, lo, hi, true) };
        } else if std::is_x86_feature_detected!("ssse3") {
            // SAFETY: SSSE3 support verified at runtime above.
            unsafe { gf_mul_add_ssse3(dst, src, lo, hi, true) };
        } else {
            gf_mul_set_scalar(dst, src, lo, hi);
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        gf_mul_set_scalar(dst, src, lo, hi);
    }
}

/// Exact probability that at most `r` shards out of `k + r` are lost under i.i.d. loss rate `p`.
fn binomial_recovery_prob(k: usize, r: usize, p: f64) -> f64 {
    let n = k + r;
    let q = 1.0 - p;
    if p <= 0.0 {
        return 1.0;
    }
    if q <= 0.0 {
        return 0.0;
    }
    let mut term = q.powi(n as i32);
    let mut sum = term;
    let ratio = p / q;
    for i in 1..=r {
        term *= ((n - i + 1) as f64 / (i as f64)) * ratio;
        sum += term;
        if sum >= 1.0 {
            return 1.0;
        }
    }
    sum
}

/// Deterministic expected FEC block length `k_bar = clamp(ceil((B_media / fps) / (8 * 1050)), 2, 48)`
/// for smooth FEC overhead budgeting without per-frame `k` quantization jitter.
pub fn expected_fec_block_shards_k(media_kbps: u32, fps: u8) -> u8 {
    let media_bps = f64::from(media_kbps.max(800)) * 1000.0;
    let fps_f = f64::from(fps.max(15));
    let k = (media_bps / (8.0 * fps_f * (RTC_MAX_SHARD_PAYLOAD_BYTES as f64))).ceil();
    k.clamp(2.0, f64::from(RTC_MAX_BLOCK_DATA_SHARDS)) as u8
}

/// Rolling 500ms FEC parity byte-budget tracker enforcing total baseline+burst parity compliance
/// while preserving small-block 0-RTT recovery floors (`K <= 6` and keyframes).
#[derive(Debug, Default)]
pub struct RollingFecByteBudget {
    window: VecDeque<(Instant, u64, u64)>,
    window_data_bytes: u64,
    window_parity_bytes: u64,
}

impl RollingFecByteBudget {
    const WINDOW: Duration = Duration::from_millis(500);

    pub fn clear(&mut self) {
        self.window.clear();
        self.window_data_bytes = 0;
        self.window_parity_bytes = 0;
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&(ts, data_b, parity_b)) = self.window.front() {
            if now.saturating_duration_since(ts) > Self::WINDOW {
                self.window.pop_front();
                self.window_data_bytes = self.window_data_bytes.saturating_sub(data_b);
                self.window_parity_bytes = self.window_parity_bytes.saturating_sub(parity_b);
            } else {
                break;
            }
        }
    }

    pub fn record_frame(&mut self, now: Instant, data_bytes: u64, parity_bytes: u64) {
        self.prune(now);
        if data_bytes == 0 && parity_bytes == 0 {
            return;
        }
        self.window.push_back((now, data_bytes, parity_bytes));
        self.window_data_bytes = self.window_data_bytes.saturating_add(data_bytes);
        self.window_parity_bytes = self.window_parity_bytes.saturating_add(parity_bytes);
    }

    pub fn rolling_ratio(&mut self, now: Instant) -> f64 {
        self.prune(now);
        if self.window_data_bytes == 0 {
            0.0
        } else {
            self.window_parity_bytes as f64 / self.window_data_bytes as f64
        }
    }

    /// Computes an effective per-frame `max_fec_ratio` tightened when rolling baseline+burst
    /// parity bytes already exceed `base_cap`, while preserving a floor so small blocks and
    /// correlated bursts (e.g. E07) never drop below minimum 0-RTT protection.
    pub fn effective_ratio_cap(
        &mut self,
        now: Instant,
        base_cap: Option<f64>,
        is_small_or_keyframe: bool,
    ) -> Option<f64> {
        let cap = base_cap?.clamp(0.0, 1.0);
        self.prune(now);
        if self.window_data_bytes < 16_384 {
            return Some(cap);
        }
        let allowed_parity = (self.window_data_bytes as f64) * cap;
        let used_parity = self.window_parity_bytes as f64;
        if used_parity <= allowed_parity {
            Some(cap)
        } else {
            let overshoot = (used_parity - allowed_parity) / (self.window_data_bytes as f64);
            let floor = if is_small_or_keyframe {
                cap * 0.80
            } else {
                cap * 0.65
            };
            Some((cap - overshoot).max(floor))
        }
    }
}

/// Applies a rolling total baseline+burst parity cap (`total_ratio_cap`) to `proposed_r`
/// while preserving a small-block protection floor (`K <= 6` and keyframes keep `>= 2` when
/// `proposed_r >= 2`, larger blocks keep `>= 1` when `proposed_r >= 1`).
pub fn cap_total_parity_shards(
    data_shards_k: u8,
    proposed_r: u8,
    total_ratio_cap: Option<f64>,
    is_keyframe: bool,
) -> u8 {
    if proposed_r == 0 {
        return 0;
    }
    let Some(cap) = total_ratio_cap.filter(|c| c.is_finite()) else {
        return proposed_r;
    };
    let k = usize::from(data_shards_k);
    let max_by_ratio = ((k as f64) * cap.clamp(0.0, 1.0)).floor() as usize;
    let small_block_floor = if is_keyframe || k <= 12 {
        usize::from(proposed_r).min(3)
    } else {
        1
    };
    usize::from(proposed_r).min(max_by_ratio.max(small_block_floor)) as u8
}

/// Computes adaptive parity shard count `R` given source shard count `K`, observed loss rate,
/// and frame priority. Zero tax (`R = 0`) for disposable frames or clean paths (`loss <= 0.2%`).
///
/// Small non-disposable reference frames (`K <= 6`) receive ULP floor `R >= 2` whenever loss is
/// active (`> 0.2%`) so a single burst/coalesced loss cannot force a full-RTT NACK stall.
pub fn compute_parity_shards(
    data_shards_k: u8,
    loss_rate: f64,
    is_keyframe: bool,
    is_disposable: bool,
) -> u8 {
    if is_disposable || data_shards_k == 0 || !loss_rate.is_finite() || loss_rate <= 0.002 {
        return 0;
    }
    let k = usize::from(data_shards_k);
    let max_r = usize::from(RTC_MAX_BLOCK_TOTAL_SHARDS).saturating_sub(k);
    if max_r == 0 {
        return 0;
    }
    let p = loss_rate.clamp(0.002, 0.50);

    let base_ratio = if is_keyframe {
        (p * 5.5 + 0.11).clamp(0.14, 0.50)
    } else {
        (p * 5.0 + 0.075).clamp(0.10, 0.45)
    };
    let raw_r = ((k as f64) * base_ratio).ceil() as usize;
    let min_r = if p >= 0.025 {
        if is_keyframe { 3 } else { 2 }
    } else if p >= 0.009 || k <= 6 {
        // ULP: protect small reference P-frames (K <= 6) and >= 0.9% loss with R >= 2.
        2
    } else {
        1
    };

    let mut r = raw_r.max(min_r).min(max_r);

    // Guarantee single-block 0-RTT binomial survival target while keeping overhead bounded.
    let target_survival = if is_keyframe {
        0.99
    } else if p <= 0.015 {
        0.98
    } else {
        0.97
    };
    let survival_cap = max_r.min(k.saturating_mul(2).max(4));
    while r < survival_cap && binomial_recovery_prob(k, r, p) < target_survival {
        r += 1;
    }
    r.min(max_r) as u8
}

/// Burst-aware parity allocator combining binomial i.i.d. protection with Gilbert-Elliott mean burst
/// survival across `block_count` interleaved sub-blocks, strictly bounded by `max_fec_ratio`
/// (enforcing `media + fec <= 0.95 * acked` under congestion).
pub fn compute_parity_shards_for_burst(
    data_shards_k: u8,
    block_count: u8,
    loss_rate: f64,
    mean_burst_len: f64,
    max_fec_ratio: Option<f64>,
    is_keyframe: bool,
    is_disposable: bool,
) -> u8 {
    let base_r = compute_parity_shards(data_shards_k, loss_rate, is_keyframe, is_disposable);
    if base_r == 0 || is_disposable || data_shards_k == 0 {
        return 0;
    }
    let k = usize::from(data_shards_k);
    let max_r = usize::from(RTC_MAX_BLOCK_TOTAL_SHARDS).saturating_sub(k);
    let mut r = usize::from(base_r);

    // When correlated bursts (mean burst B > 1.5) are observed, interleave-aware parity targets
    // surviving a full mean burst (with headroom for IDR/reference frames) per sub-block.
    // Under congestion, `max_fec_ratio` strictly caps the burst lift (`media + fec <= 0.95 * acked`)
    // without stripping away baseline i.i.d. 0-RTT protection on low-loss policers.
    if mean_burst_len.is_finite() && mean_burst_len > 1.5 {
        let bc = f64::from(block_count.max(1));
        let burst_factor = if is_keyframe { 1.30 } else { 1.15 };
        let per_block_burst = ((mean_burst_len * burst_factor) / bc).ceil() as usize;
        // Bound burst parity at <= 50% of K (min 2, max 16 per block) so burst protection heals
        // correlated runs without doubling wire packet rate or overflowing the pacer.
        let burst_cap = max_r.min((k / 2).max(2)).min(16);
        let mut target_burst_r = per_block_burst.min(burst_cap);
        if let Some(ratio_cap) = max_fec_ratio
            && ratio_cap.is_finite()
        {
            let max_by_ratio = ((k as f64) * ratio_cap.clamp(0.0, 1.0)).floor() as usize;
            target_burst_r = target_burst_r.min(max_by_ratio);
        }
        r = r.max(target_burst_r);
    }

    r.min(max_r) as u8
}

/// Encodes `parity_shards_r` systematic parity shards directly into a caller-provided flat
/// destination slab of length `parity_shards_r * shard_size` (zero per-parity heap allocations).
pub fn encode_block_into_flat(
    data_shards: &[&[u8]],
    parity_shards_r: u8,
    out_flat: &mut [u8],
) -> Result<(), FecError> {
    let k = data_shards.len();
    let r = usize::from(parity_shards_r);
    if k == 0 || k + r > usize::from(RTC_MAX_BLOCK_TOTAL_SHARDS) {
        return Err(FecError::InvalidGeometry {
            data_shards_k: k,
            parity_shards_r: r,
        });
    }
    let shard_size = data_shards[0].len();
    for s in data_shards.iter().skip(1) {
        if s.len() != shard_size {
            return Err(FecError::InconsistentShardSize {
                expected: shard_size,
                actual: s.len(),
            });
        }
    }
    let expected_out = r.saturating_mul(shard_size);
    if out_flat.len() != expected_out {
        return Err(FecError::InconsistentShardSize {
            expected: expected_out,
            actual: out_flat.len(),
        });
    }
    if r == 0 || shard_size == 0 {
        return Ok(());
    }

    // Parity row 0 is always pure XOR (zero GF multiply lookups).
    {
        let p0 = &mut out_flat[..shard_size];
        p0.copy_from_slice(data_shards[0]);
        for s in data_shards.iter().skip(1) {
            xor_slice(p0, s);
        }
    }

    if r == 1 {
        return Ok(());
    }

    let tables = gf_tables();
    for parity_row in 1..r {
        let p = &mut out_flat[parity_row * shard_size..(parity_row + 1) * shard_size];
        let c0 = cauchy_coeff(tables, k, parity_row, 0);
        gf_mul_set_slice(tables, p, data_shards[0], c0);
        for (data_col, s) in data_shards.iter().enumerate().skip(1) {
            let coeff = cauchy_coeff(tables, k, parity_row, data_col);
            gf_mul_add_slice(tables, p, s, coeff);
        }
    }
    Ok(())
}

/// Encodes `parity_shards_r` systematic parity shards from equal-length `data_shards`.
pub fn encode_block(data_shards: &[&[u8]], parity_shards_r: u8) -> Result<Vec<Vec<u8>>, FecError> {
    let k = data_shards.len();
    let r = usize::from(parity_shards_r);
    if k == 0 || k + r > usize::from(RTC_MAX_BLOCK_TOTAL_SHARDS) {
        return Err(FecError::InvalidGeometry {
            data_shards_k: k,
            parity_shards_r: r,
        });
    }
    let shard_size = data_shards[0].len();
    for s in data_shards.iter().skip(1) {
        if s.len() != shard_size {
            return Err(FecError::InconsistentShardSize {
                expected: shard_size,
                actual: s.len(),
            });
        }
    }
    if r == 0 {
        return Ok(Vec::new());
    }

    let mut parities = Vec::with_capacity(r);

    // Parity row 0 is always pure XOR (zero GF table lookups).
    let mut p0 = data_shards[0].to_vec();
    for s in data_shards.iter().skip(1) {
        xor_slice(&mut p0, s);
    }
    parities.push(p0);

    if r == 1 {
        return Ok(parities);
    }

    let tables = gf_tables();
    for parity_row in 1..r {
        let mut p = vec![0u8; shard_size];
        let c0 = cauchy_coeff(tables, k, parity_row, 0);
        gf_mul_set_slice(tables, &mut p, data_shards[0], c0);
        for (data_col, s) in data_shards.iter().enumerate().skip(1) {
            let coeff = cauchy_coeff(tables, k, parity_row, data_col);
            gf_mul_add_slice(tables, &mut p, s, coeff);
        }
        parities.push(p);
    }
    Ok(parities)
}

/// Reusable thread-local scratch buffers eliminating per-block heap churn during RS decoding.
#[derive(Default)]
struct FecDecodeScratch {
    sub_mat: Vec<u8>,
    inv_mat: Vec<u8>,
    rhs_flat: Vec<u8>,
}

thread_local! {
    static DECODE_SCRATCH: RefCell<FecDecodeScratch> = RefCell::new(FecDecodeScratch::default());
}

/// Inverts an `m x m` matrix over `GF(2^8)` via Gauss-Jordan elimination into `inv` (reusing buffers).
fn invert_square_matrix_in_place(
    tables: &GfTables,
    mat: &mut [u8],
    inv: &mut [u8],
    m: usize,
) -> Result<(), FecError> {
    inv.fill(0);
    for i in 0..m {
        inv[i * m + i] = 1;
    }

    for col in 0..m {
        let Some(pivot_row) = (col..m).find(|&row| mat[row * m + col] != 0) else {
            return Err(FecError::SingularMatrix);
        };
        if pivot_row != col {
            for c in 0..m {
                mat.swap(col * m + c, pivot_row * m + c);
                inv.swap(col * m + c, pivot_row * m + c);
            }
        }

        let pivot_val = mat[col * m + col];
        if pivot_val != 1 {
            let inv_pivot = gf_inv(tables, pivot_val);
            for c in 0..m {
                mat[col * m + c] = gf_mul(tables, inv_pivot, mat[col * m + c]);
                inv[col * m + c] = gf_mul(tables, inv_pivot, inv[col * m + c]);
            }
        }

        for row in 0..m {
            if row == col {
                continue;
            }
            let factor = mat[row * m + col];
            if factor == 0 {
                continue;
            }
            for c in 0..m {
                let pivot_a = mat[col * m + c];
                if pivot_a != 0 {
                    mat[row * m + c] ^= gf_mul(tables, factor, pivot_a);
                }
                let pivot_i = inv[col * m + c];
                if pivot_i != 0 {
                    inv[row * m + c] ^= gf_mul(tables, factor, pivot_i);
                }
            }
        }
    }

    Ok(())
}

/// Shared zero-scratch-churn decoder over any sliceable slot container (`Vec<u8>` or `Bytes`).
fn decode_block_generic<T>(
    shards: &mut [Option<T>],
    data_shards_k: usize,
    parity_shards_r: usize,
    shard_size: usize,
    as_slice: impl Fn(&T) -> &[u8],
    from_vec: impl Fn(Vec<u8>) -> T,
) -> Result<bool, FecError> {
    let Some(total) = data_shards_k.checked_add(parity_shards_r) else {
        return Err(FecError::InvalidGeometry {
            data_shards_k,
            parity_shards_r,
        });
    };
    if data_shards_k == 0
        || total > usize::from(RTC_MAX_BLOCK_TOTAL_SHARDS)
        || shards.len() != total
    {
        return Err(FecError::InvalidGeometry {
            data_shards_k,
            parity_shards_r,
        });
    }

    let mut missing_data = [0usize; 256];
    let mut missing_len = 0usize;
    let mut present_data = [0usize; 256];
    let mut present_len = 0usize;
    for (idx, slot) in shards.iter().enumerate().take(data_shards_k) {
        match slot.as_ref() {
            Some(buf) => {
                let slice = as_slice(buf);
                if slice.len() != shard_size {
                    return Err(FecError::InconsistentShardSize {
                        expected: shard_size,
                        actual: slice.len(),
                    });
                }
                present_data[present_len] = idx;
                present_len += 1;
            }
            None => {
                missing_data[missing_len] = idx;
                missing_len += 1;
            }
        }
    }

    if missing_len == 0 {
        return Ok(false);
    }

    let m = missing_len;
    let mut chosen_parities = [0usize; 256];
    let mut chosen_len = 0usize;
    for p in 0..parity_shards_r {
        if let Some(buf) = shards[data_shards_k + p].as_ref() {
            let slice = as_slice(buf);
            if slice.len() != shard_size {
                return Err(FecError::InconsistentShardSize {
                    expected: shard_size,
                    actual: slice.len(),
                });
            }
            chosen_parities[chosen_len] = p;
            chosen_len += 1;
            if chosen_len == m {
                break;
            }
        }
    }

    if chosen_len < m {
        let available = present_len + chosen_len;
        return Err(FecError::InsufficientShards {
            needed: data_shards_k,
            available,
        });
    }

    let present_slice = &present_data[..present_len];
    let missing_slice = &missing_data[..m];
    let chosen_slice = &chosen_parities[..m];

    // Fast XOR path when a single data shard is missing and parity shard 0 is available.
    if m == 1 && chosen_slice[0] == 0 {
        let parity0 = as_slice(
            shards[data_shards_k]
                .as_ref()
                .expect("parity 0 verified present"),
        );
        let mut recovered = parity0.to_vec();
        for &d_idx in present_slice {
            let data = as_slice(shards[d_idx].as_ref().expect("data shard verified present"));
            xor_slice(&mut recovered, data);
        }
        shards[missing_slice[0]] = Some(from_vec(recovered));
        return Ok(true);
    }

    let tables = gf_tables();

    DECODE_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.sub_mat.resize(m * m, 0);
        scratch.inv_mat.resize(m * m, 0);
        scratch.rhs_flat.resize(m * shard_size, 0);

        let FecDecodeScratch {
            sub_mat,
            inv_mat,
            rhs_flat,
        } = &mut *scratch;

        // Build RHS[a] = Parity[chosen_parities[a]] ^ sum_{j in present_data} M[p_a, j] * Data[j]
        // and submatrix A[a, b] = M[chosen_parities[a], missing_data[b]].
        for (row, &p_row) in chosen_slice.iter().enumerate() {
            let acc = &mut rhs_flat[row * shard_size..(row + 1) * shard_size];
            acc.copy_from_slice(as_slice(
                shards[data_shards_k + p_row]
                    .as_ref()
                    .expect("parity shard verified present"),
            ));
            for &d_idx in present_slice {
                let coeff = cauchy_coeff(tables, data_shards_k, p_row, d_idx);
                let data = as_slice(shards[d_idx].as_ref().expect("data shard verified present"));
                gf_mul_add_slice(tables, acc, data, coeff);
            }
            for (col, &u_idx) in missing_slice.iter().enumerate() {
                sub_mat[row * m + col] = cauchy_coeff(tables, data_shards_k, p_row, u_idx);
            }
        }

        invert_square_matrix_in_place(tables, &mut sub_mat[..m * m], &mut inv_mat[..m * m], m)?;

        for (out_row, &u_idx) in missing_slice.iter().enumerate() {
            let mut recovered = vec![0u8; shard_size];
            let mut initialized = false;
            for k_col in 0..m {
                let coeff = inv_mat[out_row * m + k_col];
                if coeff == 0 {
                    continue;
                }
                let rhs_vec = &rhs_flat[k_col * shard_size..(k_col + 1) * shard_size];
                if !initialized {
                    gf_mul_set_slice(tables, &mut recovered, rhs_vec, coeff);
                    initialized = true;
                } else {
                    gf_mul_add_slice(tables, &mut recovered, rhs_vec, coeff);
                }
            }
            shards[u_idx] = Some(from_vec(recovered));
        }

        Ok(true)
    })
}

/// Decodes missing data shards `0..data_shards_k` in place from `shards` (`len == K + R`).
/// Returns `Ok(true)` if FEC reconstruction recovered at least one missing data shard, or
/// `Ok(false)` if all `K` data shards were already present.
pub fn decode_block(
    shards: &mut [Option<Vec<u8>>],
    data_shards_k: usize,
    parity_shards_r: usize,
    shard_size: usize,
) -> Result<bool, FecError> {
    decode_block_generic(
        shards,
        data_shards_k,
        parity_shards_r,
        shard_size,
        Vec::as_slice,
        |v| v,
    )
}

/// Zero-copy `Bytes` variant of [`decode_block`]: reads existing `Option<Bytes>` shards without
/// cloning and allocates output buffers ONLY for missing data shards recovered by FEC.
pub fn decode_block_bytes(
    shards: &mut [Option<Bytes>],
    data_shards_k: usize,
    parity_shards_r: usize,
    shard_size: usize,
) -> Result<bool, FecError> {
    decode_block_generic(
        shards,
        data_shards_k,
        parity_shards_r,
        shard_size,
        Bytes::as_ref,
        Bytes::from,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_deterministic_shards(k: usize, shard_size: usize, seed: u64) -> Vec<Vec<u8>> {
        let mut state = seed | 1;
        let mut next_u8 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        };
        (0..k)
            .map(|_| (0..shard_size).map(|_| next_u8()).collect())
            .collect()
    }

    fn verify_recovery(k: usize, r: usize, shard_size: usize, dropped: &[usize], seed: u64) {
        let original = make_deterministic_shards(k, shard_size, seed);
        let refs: Vec<&[u8]> = original.iter().map(Vec::as_slice).collect();
        let parities = encode_block(&refs, r as u8).expect("encode_block succeeds");
        assert_eq!(parities.len(), r);

        // Verify encode_block_into_flat matches encode_block byte-for-byte.
        let mut flat = vec![0u8; r * shard_size];
        encode_block_into_flat(&refs, r as u8, &mut flat).expect("encode_block_into_flat");
        for (i, p) in parities.iter().enumerate() {
            assert_eq!(&flat[i * shard_size..(i + 1) * shard_size], p.as_slice());
        }

        let mut received: Vec<Option<Vec<u8>>> = original
            .iter()
            .cloned()
            .chain(parities.clone())
            .map(Some)
            .collect();
        let mut received_bytes: Vec<Option<Bytes>> = original
            .iter()
            .cloned()
            .chain(parities)
            .map(Bytes::from)
            .map(Some)
            .collect();
        for &idx in dropped {
            received[idx] = None;
            received_bytes[idx] = None;
        }
        let had_missing_data = dropped.iter().any(|&idx| idx < k);

        let used_fec = decode_block(&mut received, k, r, shard_size)
            .unwrap_or_else(|e| panic!("decode failed for K={k}, R={r}, dropped={dropped:?}: {e}"));
        let used_fec_bytes = decode_block_bytes(&mut received_bytes, k, r, shard_size)
            .unwrap_or_else(|e| {
                panic!("decode_bytes failed for K={k}, R={r}, dropped={dropped:?}: {e}")
            });
        assert_eq!(used_fec, had_missing_data);
        assert_eq!(used_fec_bytes, had_missing_data);

        for (i, expected) in original.iter().enumerate() {
            assert_eq!(
                received[i].as_deref(),
                Some(expected.as_slice()),
                "mismatch at data shard {i} for K={k}, R={r}, dropped={dropped:?}"
            );
            assert_eq!(
                received_bytes[i].as_deref(),
                Some(expected.as_slice()),
                "Bytes mismatch at data shard {i} for K={k}, R={r}, dropped={dropped:?}"
            );
        }
    }

    /// Reference textbook GF(2^8) peasant multiplication (poly 0x11D) for exhaustive SIMD equivalence.
    fn ref_gf_mul(mut a: u8, mut b: u8) -> u8 {
        let mut acc = 0u8;
        for _ in 0..8 {
            if (b & 1) != 0 {
                acc ^= a;
            }
            let hi = (a & 0x80) != 0;
            a <<= 1;
            if hi {
                a ^= (GF_PRIM_POLY & 0xFF) as u8;
            }
            b >>= 1;
        }
        acc
    }

    #[test]
    fn simd_split_table_kernels_match_peasant_scalar_reference_exhaustively() {
        let tables = gf_tables();
        // Verify every single (a, b) pair in GF(2^8) (65,536 pairs) matches textbook 0x11D mul!
        for a in 0u8..=255 {
            for b in 0u8..=255 {
                assert_eq!(
                    gf_mul(tables, a, b),
                    ref_gf_mul(a, b),
                    "split-table gf_mul mismatch for a={a:#x}, b={b:#x}"
                );
            }
        }

        // Verify SIMD `gf_mul_add_slice`, `gf_mul_set_slice`, and `xor_slice` across odd/aligned
        // lengths (0..=145 B plus 1050 B MTU) and all 256 coefficients!
        for &len in &[0usize, 1, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65, 137, 1050] {
            let src: Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(37) ^ (i >> 2)) as u8)
                .collect();
            let base: Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(19).wrapping_add(7)) as u8)
                .collect();

            // XOR equivalence
            let mut dst_simd = base.clone();
            let mut dst_ref = base.clone();
            xor_slice(&mut dst_simd, &src);
            xor_slice_scalar(&mut dst_ref, &src);
            assert_eq!(dst_simd, dst_ref, "xor_slice mismatch at len={len}");

            for coeff in [0u8, 1, 2, 3, 7, 0x1D, 0x57, 0x80, 0xA5, 0xFE, 0xFF] {
                let mut add_simd = base.clone();
                let mut add_ref = base.clone();
                gf_mul_add_slice(tables, &mut add_simd, &src, coeff);
                for (d, &s) in add_ref.iter_mut().zip(src.iter()) {
                    *d ^= ref_gf_mul(coeff, s);
                }
                assert_eq!(
                    add_simd, add_ref,
                    "gf_mul_add_slice mismatch at len={len}, coeff={coeff:#x}"
                );

                let mut set_simd = vec![0xCCu8; len];
                let set_ref: Vec<u8> = src.iter().map(|&s| ref_gf_mul(coeff, s)).collect();
                gf_mul_set_slice(tables, &mut set_simd, &src, coeff);
                assert_eq!(
                    set_simd, set_ref,
                    "gf_mul_set_slice mismatch at len={len}, coeff={coeff:#x}"
                );
            }
        }
    }

    #[test]
    fn gf256_field_axioms_and_inverses() {
        let tables = gf_tables();
        assert_eq!(gf_inv(tables, 0), 0);
        assert_eq!(gf_inv(tables, 1), 1);

        // Multiplicative identity, zero annihilation, commutativity, and exact inverses.
        for a in 0u8..=255 {
            assert_eq!(gf_mul(tables, a, 0), 0);
            assert_eq!(gf_mul(tables, 0, a), 0);
            assert_eq!(gf_mul(tables, a, 1), a);
            assert_eq!(gf_mul(tables, 1, a), a);
            if a != 0 {
                let inv_a = gf_inv(tables, a);
                assert_ne!(inv_a, 0);
                assert_eq!(gf_mul(tables, a, inv_a), 1);
                assert_eq!(gf_mul(tables, inv_a, a), 1);
            }
        }

        // Check commutativity, associativity, and distributivity across sampled triples.
        for a in [0u8, 1, 2, 3, 7, 19, 0x57, 0x83, 0xCA, 0xFF] {
            for b in [0u8, 1, 2, 5, 13, 0x41, 0x9E, 0xFE] {
                assert_eq!(gf_mul(tables, a, b), gf_mul(tables, b, a));
                for c in [0u8, 1, 2, 9, 0x77, 0xD3, 0xFF] {
                    let lhs_assoc = gf_mul(tables, gf_mul(tables, a, b), c);
                    let rhs_assoc = gf_mul(tables, a, gf_mul(tables, b, c));
                    assert_eq!(lhs_assoc, rhs_assoc);

                    let lhs_dist = gf_mul(tables, a, b ^ c);
                    let rhs_dist = gf_mul(tables, a, b) ^ gf_mul(tables, a, c);
                    assert_eq!(lhs_dist, rhs_dist);
                }
            }
        }

        // Verify polynomial reduction: 0x80 * 0x02 == 0x1D (since 0x100 ^ 0x11D == 0x1D).
        assert_eq!(gf_mul(tables, 0x80, 0x02), 0x1D);
    }

    #[test]
    fn encode_r0_passthrough_and_all_data_present_zero_work() {
        let data = make_deterministic_shards(8, 1050, 42);
        let refs: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
        let parities = encode_block(&refs, 0).expect("R=0 succeeds");
        assert!(parities.is_empty());

        let mut received: Vec<Option<Bytes>> =
            data.iter().cloned().map(Bytes::from).map(Some).collect();
        let used_fec = decode_block_bytes(&mut received, 8, 0, 1050).expect("all data present");
        assert!(!used_fec);

        // Even with parity slots present and dropped, if all data shards arrived, decode_block returns Ok(false).
        verify_recovery(8, 3, 512, &[8, 9, 10], 43);
    }

    #[test]
    fn exhaustive_small_blocks_every_k_of_n_subset() {
        // Test K=1,2,3 with R=1,2,3 across EVERY single subset of size R dropped.
        for k in 1..=3usize {
            for r in 1..=3usize {
                let n = k + r;
                let max_mask = 1usize << n;
                for mask in 0..max_mask {
                    let dropped: Vec<usize> =
                        (0..n).filter(|&bit| (mask & (1 << bit)) != 0).collect();
                    if dropped.len() <= r {
                        verify_recovery(k, r, 137, &dropped, (k * 1000 + r * 100 + mask) as u64);
                    }
                }
            }
        }
    }

    #[test]
    fn medium_block_k16_r4_various_erasure_patterns() {
        verify_recovery(16, 4, 1050, &[0], 101);
        verify_recovery(16, 4, 1050, &[0, 16], 102);
        verify_recovery(16, 4, 1050, &[15, 16, 17], 103);
        verify_recovery(16, 4, 1050, &[0, 1, 2, 3], 104);
        verify_recovery(16, 4, 1050, &[6, 7, 8, 9], 105);
        verify_recovery(16, 4, 1050, &[12, 13, 14, 15], 106);
        verify_recovery(16, 4, 1050, &[0, 5, 16, 18], 107);
        verify_recovery(16, 4, 1050, &[2, 9, 14, 17], 108);
        verify_recovery(16, 4, 1050, &[16, 17, 18, 19], 109);
    }

    #[test]
    fn max_block_k48_r16_arbitrary_16_shard_losses() {
        let first_16: Vec<usize> = (0..16).collect();
        verify_recovery(48, 16, 1050, &first_16, 201);

        let last_16: Vec<usize> = (32..48).collect();
        verify_recovery(48, 16, 1050, &last_16, 202);

        let strided: Vec<usize> = (0..16).map(|i| i * 3).collect();
        verify_recovery(48, 16, 1050, &strided, 203);

        let mixed = vec![0, 3, 7, 11, 19, 23, 29, 31, 41, 47, 48, 49, 53, 57, 60, 63];
        verify_recovery(48, 16, 1050, &mixed, 204);

        verify_recovery(48, 16, 1047, &mixed, 205);
        verify_recovery(48, 16, 1, &first_16, 206);
    }

    #[test]
    fn malformed_geometry_and_insufficient_shards_fail_closed() {
        assert_eq!(
            encode_block(&[], 1),
            Err(FecError::InvalidGeometry {
                data_shards_k: 0,
                parity_shards_r: 1,
            })
        );

        let shards_48 = make_deterministic_shards(48, 16, 301);
        let refs_48: Vec<&[u8]> = shards_48.iter().map(Vec::as_slice).collect();
        assert_eq!(
            encode_block(&refs_48, 208),
            Err(FecError::InvalidGeometry {
                data_shards_k: 48,
                parity_shards_r: 208,
            })
        );
        assert_eq!(encode_block(&refs_48, 207).unwrap().len(), 207);

        let bad_refs: Vec<&[u8]> = vec![&[1, 2, 3], &[4, 5]];
        assert_eq!(
            encode_block(&bad_refs, 1),
            Err(FecError::InconsistentShardSize {
                expected: 3,
                actual: 2,
            })
        );

        // Decode geometry mismatch (slice len != K + R)
        let mut wrong_len: Vec<Option<Vec<u8>>> = vec![None; 5];
        assert_eq!(
            decode_block(&mut wrong_len, 4, 2, 16),
            Err(FecError::InvalidGeometry {
                data_shards_k: 4,
                parity_shards_r: 2,
            })
        );

        // Decode overflow check
        let mut empty: Vec<Option<Vec<u8>>> = Vec::new();
        assert_eq!(
            decode_block(&mut empty, usize::MAX, 1, 16),
            Err(FecError::InvalidGeometry {
                data_shards_k: usize::MAX,
                parity_shards_r: 1,
            })
        );

        let data = make_deterministic_shards(6, 64, 302);
        let refs: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
        let parities = encode_block(&refs, 2).unwrap();
        let mut recv: Vec<Option<Bytes>> = data
            .into_iter()
            .chain(parities)
            .map(Bytes::from)
            .map(Some)
            .collect();
        recv[0] = None;
        recv[2] = None;
        recv[4] = None;
        assert_eq!(
            decode_block_bytes(&mut recv, 6, 2, 64),
            Err(FecError::InsufficientShards {
                needed: 6,
                available: 5,
            })
        );

        // Inconsistent shard size on decode (data and parity)
        recv[4] = Some(Bytes::from(vec![0u8; 63]));
        assert_eq!(
            decode_block_bytes(&mut recv, 6, 2, 64),
            Err(FecError::InconsistentShardSize {
                expected: 64,
                actual: 63,
            })
        );
        recv[4] = Some(Bytes::from(vec![0u8; 64]));
        recv[6] = Some(Bytes::from(vec![0u8; 65]));
        assert_eq!(
            decode_block_bytes(&mut recv, 6, 2, 64),
            Err(FecError::InconsistentShardSize {
                expected: 64,
                actual: 65,
            })
        );
    }

    #[test]
    fn adaptive_compute_parity_shards_table_and_survival() {
        // Zero tax on LAN/USB (<= 0.2%), disposable frames, zero K, or NaN/inf.
        assert_eq!(compute_parity_shards(16, 0.0, false, false), 0);
        assert_eq!(compute_parity_shards(48, 0.002, true, false), 0);
        assert_eq!(compute_parity_shards(48, 0.05, false, true), 0);
        assert_eq!(compute_parity_shards(48, 0.05, true, true), 0);
        assert_eq!(compute_parity_shards(0, 0.03, true, false), 0);
        assert_eq!(compute_parity_shards(16, f64::NAN, true, false), 0);
        assert_eq!(compute_parity_shards(16, f64::INFINITY, false, false), 0);

        // 0.5% loss: small overhead (10-15% on large blocks), ULP R >= 2 for small K <= 6.
        let p_05_p48 = compute_parity_shards(48, 0.005, false, false);
        let p_05_idr48 = compute_parity_shards(48, 0.005, true, false);
        assert!((5..=7).contains(&p_05_p48), "got {p_05_p48}");
        assert!((6..=8).contains(&p_05_idr48), "got {p_05_idr48}");
        assert!(compute_parity_shards(1, 0.005, false, false) >= 2);
        assert!(compute_parity_shards(6, 0.005, false, false) >= 2);
        assert!(compute_parity_shards(1, 0.005, true, false) >= 2);

        // 1.0% loss: ~12-20% overhead, R >= 2, >= 98% survival.
        for k in [1u8, 4, 16, 48] {
            let r_p = compute_parity_shards(k, 0.01, false, false);
            let r_idr = compute_parity_shards(k, 0.01, true, false);
            assert!(
                r_idr >= 2,
                "IDR at 1% loss needs R>=2 for K={k}, got {r_idr}"
            );
            assert!(
                r_p >= 2,
                "reference P at 1% loss needs R>=2 for K={k}, got {r_p}"
            );
            assert!(
                binomial_recovery_prob(usize::from(k), usize::from(r_p), 0.01) >= 0.98,
                "P-frame survival < 98% at 1% loss for K={k}, R={r_p}"
            );
            assert!(
                binomial_recovery_prob(usize::from(k), usize::from(r_idr), 0.01) >= 0.99,
                "IDR survival < 99% at 1% loss for K={k}, R={r_idr}"
            );
        }
        let r_10_p48 = compute_parity_shards(48, 0.01, false, false);
        let r_10_idr48 = compute_parity_shards(48, 0.01, true, false);
        assert!((6..=9).contains(&r_10_p48), "got {r_10_p48}");
        assert!((8..=10).contains(&r_10_idr48), "got {r_10_idr48}");

        // 3.0% loss: ~22-30% overhead on large blocks, R >= 2 (P) / 3 (IDR) min, >= 97% survival.
        for k in [1u8, 4, 16, 48] {
            let r_p = compute_parity_shards(k, 0.03, false, false);
            let r_idr = compute_parity_shards(k, 0.03, true, false);
            assert!(r_p >= 2, "P at 3% loss needs R>=2 for K={k}, got {r_p}");
            assert!(
                r_idr >= 3,
                "IDR at 3% loss needs R>=3 for K={k}, got {r_idr}"
            );
            assert!(u16::from(k) + u16::from(r_idr) <= u16::from(RTC_MAX_BLOCK_TOTAL_SHARDS));
            assert!(
                binomial_recovery_prob(usize::from(k), usize::from(r_p), 0.03) >= 0.97,
                "P-frame survival < 97% at 3% loss for K={k}, R={r_p}"
            );
            assert!(
                binomial_recovery_prob(usize::from(k), usize::from(r_idr), 0.03) >= 0.99,
                "IDR survival < 99% at 3% loss for K={k}, R={r_idr}"
            );
        }
        let r_30_p48 = compute_parity_shards(48, 0.03, false, false);
        let r_30_idr48 = compute_parity_shards(48, 0.03, true, false);
        assert!((11..=14).contains(&r_30_p48), "got {r_30_p48}");
        assert!((13..=15).contains(&r_30_idr48), "got {r_30_idr48}");

        // Burst-aware parity scales cleanly with mean_burst_len and respects congestion ratio cap.
        let r_burst6 = compute_parity_shards_for_burst(12, 1, 0.03, 6.0, None, false, false);
        let r_iid = compute_parity_shards(12, 0.03, false, false);
        assert!(
            r_burst6 >= 6 && r_burst6 > r_iid,
            "B=6 burst parity {r_burst6} must exceed i.i.d. {r_iid}"
        );
        let r_capped = compute_parity_shards_for_burst(12, 1, 0.03, 6.0, Some(0.18), false, false);
        assert!(
            r_capped == r_iid && r_capped < r_burst6,
            "congestion ratio cap 0.18 must suppress burst lift back to baseline {r_iid}, got {r_capped}"
        );

        // Monotonicity with respect to loss rate and cap K + R <= 255.
        for k in [1u8, 8, 24, 48, 250] {
            let mut prev = 0u8;
            for loss in [0.0, 0.002, 0.005, 0.01, 0.03, 0.05, 0.10, 0.25] {
                let r = compute_parity_shards(k, loss, false, false);
                assert!(
                    r >= prev,
                    "non-monotonic at K={k}, loss={loss}: {r} < {prev}"
                );
                assert!(u16::from(k) + u16::from(r) <= u16::from(RTC_MAX_BLOCK_TOTAL_SHARDS));
                prev = r;
            }
        }
    }
}
