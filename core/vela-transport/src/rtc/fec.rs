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

use std::sync::OnceLock;

use bytes::Bytes;
use thiserror::Error;
use vela_protocol::RTC_MAX_BLOCK_TOTAL_SHARDS;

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

struct GfTables {
    mul: Box<[[u8; 256]; 256]>,
    inv: [u8; 256],
}

fn gf_tables() -> &'static GfTables {
    static TABLES: OnceLock<GfTables> = OnceLock::new();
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

        // Heap-allocate directly to avoid a 64 KiB stack frame.
        let mut mul_vec = vec![[0u8; 256]; 256];
        for a in 1..=255usize {
            let log_a = usize::from(log[a]);
            let row = &mut mul_vec[a];
            for b in 1..=255usize {
                row[b] = exp[log_a + usize::from(log[b])];
            }
        }
        let mul: Box<[[u8; 256]; 256]> = mul_vec
            .into_boxed_slice()
            .try_into()
            .expect("256 rows of [u8; 256]");
        GfTables { mul, inv }
    })
}

#[inline]
fn gf_mul(tables: &GfTables, a: u8, b: u8) -> u8 {
    tables.mul[usize::from(a)][usize::from(b)]
}

#[inline]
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
fn xor_slice(dst: &mut [u8], src: &[u8]) {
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
fn gf_mul_add_slice(tables: &GfTables, dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    if coeff == 1 {
        xor_slice(dst, src);
        return;
    }
    let row = &tables.mul[usize::from(coeff)];
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d ^= row[usize::from(s)];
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

/// Computes adaptive parity shard count `R` given source shard count `K`, observed loss rate,
/// and frame priority. Zero tax (`R = 0`) for disposable frames or clean paths (`loss <= 0.2%`).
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
    } else if p >= 0.009 {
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
    let mut p0 = vec![0u8; shard_size];
    for s in data_shards {
        xor_slice(&mut p0, s);
    }
    parities.push(p0);

    if r == 1 {
        return Ok(parities);
    }

    let tables = gf_tables();
    for parity_row in 1..r {
        let mut p = vec![0u8; shard_size];
        for (data_col, s) in data_shards.iter().enumerate() {
            let coeff = cauchy_coeff(tables, k, parity_row, data_col);
            gf_mul_add_slice(tables, &mut p, s, coeff);
        }
        parities.push(p);
    }
    Ok(parities)
}

/// Inverts an `m x m` matrix over `GF(2^8)` via Gauss-Jordan elimination.
fn invert_square_matrix(
    tables: &GfTables,
    mut mat: Vec<u8>,
    m: usize,
) -> Result<Vec<u8>, FecError> {
    let mut inv = vec![0u8; m * m];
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
            let mul_row = &tables.mul[usize::from(inv_pivot)];
            for c in 0..m {
                mat[col * m + c] = mul_row[usize::from(mat[col * m + c])];
                inv[col * m + c] = mul_row[usize::from(inv[col * m + c])];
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
            let mul_row = &tables.mul[usize::from(factor)];
            for c in 0..m {
                let pivot_a = mat[col * m + c];
                if pivot_a != 0 {
                    mat[row * m + c] ^= mul_row[usize::from(pivot_a)];
                }
                let pivot_i = inv[col * m + c];
                if pivot_i != 0 {
                    inv[row * m + c] ^= mul_row[usize::from(pivot_i)];
                }
            }
        }
    }

    Ok(inv)
}

/// Decodes missing data shards `0..data_shards_k` in place from `shards` (`len == K + R`).
/// Returns `Ok(true)` if FEC reconstruction recovered at least one missing data shard, or
/// `Ok(false)` if all `K` data shards were already present.
pub fn decode_block(
    shards: &mut [Option<Bytes>],
    data_shards_k: usize,
    parity_shards_r: usize,
    shard_size: usize,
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

    let mut missing_data = Vec::new();
    let mut present_data = Vec::with_capacity(data_shards_k);
    for (idx, slot) in shards.iter().enumerate().take(data_shards_k) {
        match slot.as_ref() {
            Some(buf) => {
                if buf.len() != shard_size {
                    return Err(FecError::InconsistentShardSize {
                        expected: shard_size,
                        actual: buf.len(),
                    });
                }
                present_data.push(idx);
            }
            None => missing_data.push(idx),
        }
    }

    if missing_data.is_empty() {
        return Ok(false);
    }

    let m = missing_data.len();
    let mut chosen_parities = Vec::with_capacity(m);
    for p in 0..parity_shards_r {
        if let Some(buf) = shards[data_shards_k + p].as_ref() {
            if buf.len() != shard_size {
                return Err(FecError::InconsistentShardSize {
                    expected: shard_size,
                    actual: buf.len(),
                });
            }
            chosen_parities.push(p);
            if chosen_parities.len() == m {
                break;
            }
        }
    }

    if chosen_parities.len() < m {
        let available = present_data.len() + chosen_parities.len();
        return Err(FecError::InsufficientShards {
            needed: data_shards_k,
            available,
        });
    }

    // Fast XOR path when a single data shard is missing and parity shard 0 is available.
    if m == 1 && chosen_parities[0] == 0 {
        let mut recovered = shards[data_shards_k]
            .as_ref()
            .expect("parity 0 verified present")
            .to_vec();
        for &d_idx in &present_data {
            let data = shards[d_idx].as_ref().expect("data shard verified present");
            xor_slice(&mut recovered, data);
        }
        shards[missing_data[0]] = Some(Bytes::from(recovered));
        return Ok(true);
    }

    let tables = gf_tables();

    // Build RHS[a] = Parity[chosen_parities[a]] ^ sum_{j in present_data} M[p_a, j] * Data[j]
    // and submatrix A[a, b] = M[chosen_parities[a], missing_data[b]].
    let mut rhs = Vec::with_capacity(m);
    let mut sub_mat = vec![0u8; m * m];
    for (row, &p_row) in chosen_parities.iter().enumerate() {
        let mut acc = shards[data_shards_k + p_row]
            .as_ref()
            .expect("parity shard verified present")
            .to_vec();
        for &d_idx in &present_data {
            let coeff = cauchy_coeff(tables, data_shards_k, p_row, d_idx);
            let data = shards[d_idx].as_ref().expect("data shard verified present");
            gf_mul_add_slice(tables, &mut acc, data, coeff);
        }
        rhs.push(acc);
        for (col, &u_idx) in missing_data.iter().enumerate() {
            sub_mat[row * m + col] = cauchy_coeff(tables, data_shards_k, p_row, u_idx);
        }
    }

    let inv_mat = invert_square_matrix(tables, sub_mat, m)?;

    for (out_row, &u_idx) in missing_data.iter().enumerate() {
        let mut recovered = vec![0u8; shard_size];
        for (k_col, rhs_vec) in rhs.iter().enumerate() {
            let coeff = inv_mat[out_row * m + k_col];
            gf_mul_add_slice(tables, &mut recovered, rhs_vec, coeff);
        }
        shards[u_idx] = Some(Bytes::from(recovered));
    }

    Ok(true)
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

        let mut received: Vec<Option<Bytes>> = original
            .iter()
            .cloned()
            .chain(parities)
            .map(Bytes::from)
            .map(Some)
            .collect();
        for &idx in dropped {
            received[idx] = None;
        }
        let had_missing_data = dropped.iter().any(|&idx| idx < k);

        let used_fec = decode_block(&mut received, k, r, shard_size)
            .unwrap_or_else(|e| panic!("decode failed for K={k}, R={r}, dropped={dropped:?}: {e}"));
        assert_eq!(used_fec, had_missing_data);

        for (i, expected) in original.iter().enumerate() {
            assert_eq!(
                received[i].as_deref(),
                Some(expected.as_slice()),
                "mismatch at data shard {i} for K={k}, R={r}, dropped={dropped:?}"
            );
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
        let used_fec = decode_block(&mut received, 8, 0, 1050).expect("all data present");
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
        // Single loss with parity 0 (XOR fast path) and single loss without parity 0 (RS path).
        verify_recovery(16, 4, 1050, &[0], 101);
        verify_recovery(16, 4, 1050, &[0, 16], 102);
        verify_recovery(16, 4, 1050, &[15, 16, 17], 103);
        // 4 consecutive data losses (burst drop).
        verify_recovery(16, 4, 1050, &[0, 1, 2, 3], 104);
        verify_recovery(16, 4, 1050, &[6, 7, 8, 9], 105);
        verify_recovery(16, 4, 1050, &[12, 13, 14, 15], 106);
        // Mixed data + parity losses up to R=4.
        verify_recovery(16, 4, 1050, &[0, 5, 16, 18], 107);
        verify_recovery(16, 4, 1050, &[2, 9, 14, 17], 108);
        // Parity-only loss.
        verify_recovery(16, 4, 1050, &[16, 17, 18, 19], 109);
    }

    #[test]
    fn max_block_k48_r16_arbitrary_16_shard_losses() {
        // Drop first 16 data shards (all 16 parity shards used).
        let first_16: Vec<usize> = (0..16).collect();
        verify_recovery(48, 16, 1050, &first_16, 201);

        // Drop last 16 data shards.
        let last_16: Vec<usize> = (32..48).collect();
        verify_recovery(48, 16, 1050, &last_16, 202);

        // Drop strided data shards across the block.
        let strided: Vec<usize> = (0..16).map(|i| i * 3).collect();
        verify_recovery(48, 16, 1050, &strided, 203);

        // Mixed 10 data + 6 parity losses (including parity 0 dropped).
        let mixed = vec![0, 3, 7, 11, 19, 23, 29, 31, 41, 47, 48, 49, 53, 57, 60, 63];
        verify_recovery(48, 16, 1050, &mixed, 204);

        // Non-8-byte-aligned shard size (tests remainder bytes in xor_slice & GF loops).
        verify_recovery(48, 16, 1047, &mixed, 205);
        verify_recovery(48, 16, 1, &first_16, 206);
    }

    #[test]
    fn malformed_geometry_and_insufficient_shards_fail_closed() {
        // K == 0
        assert_eq!(
            encode_block(&[], 1),
            Err(FecError::InvalidGeometry {
                data_shards_k: 0,
                parity_shards_r: 1,
            })
        );

        // K + R > 255
        let shards_48 = make_deterministic_shards(48, 16, 301);
        let refs_48: Vec<&[u8]> = shards_48.iter().map(Vec::as_slice).collect();
        assert_eq!(
            encode_block(&refs_48, 208),
            Err(FecError::InvalidGeometry {
                data_shards_k: 48,
                parity_shards_r: 208,
            })
        );
        // K + R == 255 is valid!
        assert_eq!(encode_block(&refs_48, 207).unwrap().len(), 207);

        // Inconsistent shard sizes on encode
        let bad_refs: Vec<&[u8]> = vec![&[1, 2, 3], &[4, 5]];
        assert_eq!(
            encode_block(&bad_refs, 1),
            Err(FecError::InconsistentShardSize {
                expected: 3,
                actual: 2,
            })
        );

        // Decode geometry mismatch (slice len != K + R)
        let mut wrong_len: Vec<Option<Bytes>> = vec![None; 5];
        assert_eq!(
            decode_block(&mut wrong_len, 4, 2, 16),
            Err(FecError::InvalidGeometry {
                data_shards_k: 4,
                parity_shards_r: 2,
            })
        );

        // Decode overflow check
        let mut empty: Vec<Option<Bytes>> = Vec::new();
        assert_eq!(
            decode_block(&mut empty, usize::MAX, 1, 16),
            Err(FecError::InvalidGeometry {
                data_shards_k: usize::MAX,
                parity_shards_r: 1,
            })
        );

        // Insufficient shards (more than R dropped)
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
            decode_block(&mut recv, 6, 2, 64),
            Err(FecError::InsufficientShards {
                needed: 6,
                available: 5,
            })
        );

        // Inconsistent shard size on decode (data and parity)
        recv[4] = Some(Bytes::from(vec![0u8; 63]));
        assert_eq!(
            decode_block(&mut recv, 6, 2, 64),
            Err(FecError::InconsistentShardSize {
                expected: 64,
                actual: 63,
            })
        );
        recv[4] = Some(Bytes::from(vec![0u8; 64]));
        recv[6] = Some(Bytes::from(vec![0u8; 65]));
        assert_eq!(
            decode_block(&mut recv, 6, 2, 64),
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

        // 0.5% loss: small overhead (10-15% on large blocks), R >= 1.
        let p_05_p48 = compute_parity_shards(48, 0.005, false, false);
        let p_05_idr48 = compute_parity_shards(48, 0.005, true, false);
        assert!((5..=7).contains(&p_05_p48), "got {p_05_p48}");
        assert!((6..=8).contains(&p_05_idr48), "got {p_05_idr48}");
        assert!(compute_parity_shards(1, 0.005, false, false) >= 1);
        assert!(compute_parity_shards(1, 0.005, true, false) >= 1);

        // 1.0% loss: ~12-20% overhead, R >= 2 for IDR & all reference P-frames (including K=1
        // tiny static-screen frames so triple-drop probability stays ~p^3), >= 98% survival.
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
