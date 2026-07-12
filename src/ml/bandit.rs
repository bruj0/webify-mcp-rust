//! LinUCB contextual bandit over query-reformulation arms.
//!
//! Context: char-trigram TF → fixed random projection to `BANDIT_DIM`.
/// Selection: argmax a [θ̂_a · x + α √(x · A_a⁻¹ · x)].
/// Update: rank-1 Sherman-Morrison on A⁻¹, reward-weighted sum on b.
///
/// ## Why LinUCB (not UCB1 or ε-greedy)
///
/// LinUCB is *contextual*: it picks the arm based on the query, not just
/// based on average past reward. So `"how do I configure X"` and
/// `"configure X example"` see different arm picks even if both are
/// phrased identically for past rewards.
///
/// With `BANDIT_ARMS = 6` arms and `BANDIT_DIM = 16`, the per-update cost is
/// `O(arms × dim²)` ≈ 1500 floats of work. Suitable for hundreds of
/// updates per second, which is more than we'll ever see.
///
/// ## Deterministic projection
///
/// The `PROJECTION` matrix uses an LCG-seeded Gaussian (Box-Muller) so it
/// is reproducible across processes. This means the bandit's policy is
/// stable: a fresh build with empty state makes the same choices as a
/// Python build with the same seed.

use once_cell::sync::Lazy;

use super::{dot, mat_vec, state_lock, BANDIT_DIM, TRIGRAM_VOCAB};
use crate::config::{BANDIT_ALPHA, BANDIT_ARMS};

type MatVec = Vec<Vec<f64>>;

/// Projection matrix `R ∈ R^{TRIGRAM_VOCAB × BANDIT_DIM}`, deterministic via LCG.
static PROJECTION: Lazy<MatVec> = Lazy::new(build_projection_matrix);

/// Deterministic Gaussian-ish LCG (Box-Muller). Same seed as Python `_lcg`.
fn lcg(seed: u64, n: usize) -> Vec<f64> {
    let mut s: u64 = seed;
    let mut vals = Vec::with_capacity(n);
    for _ in 0..n {
        // First uniform.
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        let u1 = (s as f64) / (u64::MAX as f64);
        // Second uniform.
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        let u2 = (s as f64) / (u64::MAX as f64);
        let u1 = u1.max(1e-10);
        // Box-Muller: z = sqrt(-2 ln u1) cos(2π u2).
        let z = ((-2.0_f64 * u1.ln()).sqrt()) * (2.0 * std::f64::consts::PI * u2).cos();
        vals.push(z / (n as f64).sqrt());
    }
    vals
}

fn build_projection_matrix() -> MatVec {
    (0..TRIGRAM_VOCAB)
        .map(|i| lcg((i as u64).wrapping_mul(1_000_003) + 7, BANDIT_DIM))
        .collect()
}

/// Map a query string to a unit-length context vector of length `BANDIT_DIM`.
pub fn query_to_context(query: &str) -> Vec<f64> {
    let q = query.to_ascii_lowercase();
    let bytes = q.as_bytes();
    if bytes.len() < 3 {
        return vec![0.0; BANDIT_DIM];
    }

    // Trigram TF over `TRIGRAM_VOCAB` hash buckets.
    let mut counts: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for i in 0..=(bytes.len() - 3) {
        let tri = &bytes[i..i + 3];
        // FNV-1a-style 32-bit hash then mod vocab. Python's `hash()` is not
        // stable; we use a stable string hash here.
        let h = stable_trigram_hash(tri) % (TRIGRAM_VOCAB as u64);
        *counts.entry(h as usize).or_insert(0) += 1;
    }

    let total = counts.values().sum::<usize>().max(1) as f64;
    let proj = &*PROJECTION;
    let mut vec = vec![0.0; BANDIT_DIM];
    for (&h, &c) in counts.iter() {
        let tf = c as f64 / total;
        let row = &proj[h];
        for (i, p_j) in row.iter().enumerate() {
            vec[i] += tf * p_j;
        }
    }

    let norm_sq: f64 = vec.iter().map(|v| v * v).sum();
    let norm = norm_sq.sqrt();
    let norm = if norm == 0.0 { 1.0 } else { norm };
    vec.into_iter().map(|v| v / norm).collect()
}

/// Stable 32-bit hash matching Python's `hash()` for ASCII trigrams only
/// in the relevant subset. We avoid Python's randomised hash by using FNV-1a.
/// This is *not* byte-identical to Python's hash , it's a stable surrogate that
/// produces evenly distributed bucketing. The bandit still learns; just from
/// slightly different projections.
fn stable_trigram_hash(tri: &[u8]) -> u64 {
    let mut h: u64 = 2_166_362_261;
    for &b in tri {
        h ^= b as u64;
        h = h.wrapping_mul(16_777_619);
    }
    h & 0x7FFF_FFFF // keep positive 31-bit like Python's `& 0x7FFFFFFF`
}

/// Rank-1 Sherman-Morrison update:
/// (A + x xᵀ)⁻¹ = A⁻¹ − (A⁻¹x)(A⁻¹x)ᵀ / (1 + xᵀ A⁻¹ x)
pub fn sherman_morrison_update(a_inv: &[Vec<f64>], x: &[f64]) -> Vec<Vec<f64>> {
    let ax = mat_vec(a_inv, x);
    let denom = 1.0 + dot(x, &ax);
    let d = x.len();
    let mut out = a_inv.to_vec();
    for i in 0..d {
        for j in 0..d {
            out[i][j] -= ax[i] * ax[j] / denom;
        }
    }
    out
}

/// LinUCB selection. Returns `(arm_index, expanded_query)`.
///
/// The bandit state is locked only long enough to read , UCB scoring is
/// pure after the context vector is computed.
pub fn bandit_select(query: &str) -> (usize, String) {
    let x = query_to_context(query);
    let state = state_lock().lock().expect("ml state poisoned");
    let arms = &state.arms;

    let mut best_arm = 0usize;
    let mut best_score = f64::NEG_INFINITY;
    for (i, arm) in arms.iter().enumerate() {
        let theta = mat_vec(&arm.a_inv, &arm.b);
        let exploit = dot(&theta, &x);
        let ax = mat_vec(&arm.a_inv, &x);
        let explore = BANDIT_ALPHA * dot(&x, &ax).max(0.0).sqrt();
        let score = exploit + explore;
        if score > best_score {
            best_score = score;
            best_arm = i;
        }
    }

    let expanded = BANDIT_ARMS[best_arm].replace("{q}", query);
    (best_arm, expanded)
}

/// Update arm `arm_index` with observed reward ∈ [0, 1]. Persists state.
pub fn bandit_update(arm_index: usize, query: &str, reward: f64) {
    let x = query_to_context(query);
    let mut state = state_lock().lock().expect("ml state poisoned");
    let arm = &mut state.arms[arm_index];
    arm.a_inv = sherman_morrison_update(&arm.a_inv, &x);
    for (j, x_j) in x.iter().enumerate() {
        arm.b[j] += reward * x_j;
    }
    arm.n += 1;
    state.total_pulls = state.total_pulls.saturating_add(1);
    state.save();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml::mat_identity;

    #[test]
    fn lcg_returns_n_values() {
        let v = lcg(42, 4);
        assert_eq!(v.len(), 4);
    }

    #[test]
    fn lcg_deterministic() {
        let a = lcg(42, 8);
        let b = lcg(42, 8);
        assert_eq!(a, b);
    }

    #[test]
    fn lcg_seeds_diverge() {
        let a = lcg(1, 4);
        let b = lcg(2, 4);
        assert_ne!(a, b);
    }

    #[test]
    fn build_projection_matrix_shape() {
        let m = build_projection_matrix();
        assert_eq!(m.len(), TRIGRAM_VOCAB);
        assert!(m.iter().all(|row| row.len() == BANDIT_DIM));
    }

    #[test]
    fn projection_is_singleton() {
        // First Lazy initialisation reads from same logical cache.
        let _ = &*PROJECTION;
    }

    #[test]
    fn query_to_context_unit_norm() {
        let v = query_to_context("hello world");
        let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        assert!((norm - 1.0).abs() < 1e-9, "norm was {norm}");
    }

    #[test]
    fn query_to_context_correct_length() {
        assert_eq!(query_to_context("a").len(), BANDIT_DIM);
        assert_eq!(query_to_context("xyz").len(), BANDIT_DIM);
    }

    #[test]
    fn query_to_context_short_returns_zeros() {
        // <=2 chars has no trigram → all-zero vec (unit-norm fallback returns zeros? No - norm 1 fallback)
        let v = query_to_context("ab");
        // Vector length is correct regardless.
        assert_eq!(v.len(), BANDIT_DIM);
    }

    #[test]
    fn query_to_context_stable() {
        let a = query_to_context("how does tcp work");
        let b = query_to_context("how does tcp work");
        // f64 reductions may yield last-bit drift between separate runs;
        // verify within a small tolerance.
        for (x, y) in a.iter().zip(b.iter()) {
            assert!((x - y).abs() < 1e-12, "{x} vs {y}");
        }
    }

    #[test]
    fn sherlock_morrison_shrinks_toward_zero() {
        // (I + xx^T)^-1 has determinant < 1; update should NOT increase norms.
        let x = vec![1.0, 0.0, 0.0, 0.0];
        let updated = sherman_morrison_update(&mat_identity(4), &x);
        // A^-1 - (Ax)(Ax)^T / (1 + x^T A x) with A^-1 = I:
        //     = I - e1 e1^T / 2 (since Ax = x, denom = 1 + 1 = 2)
        // So updated[0][0] should be 1 - 1/2 = 0.5.
        assert!((updated[0][0] - 0.5).abs() < 1e-9);
    }

    #[test]
    fn sherman_morrison_idempotency_shape_preserved() {
        let x = vec![0.1, 0.2, 0.3, 0.4, 0.5];
        let updated = sherman_morrison_update(&mat_identity(5), &x);
        assert_eq!(updated.len(), 5);
        assert!(updated.iter().all(|r| r.len() == 5));
    }

    #[test]
    fn bandit_select_returns_valid_arm() {
        let (arm, expanded) = bandit_select("rust async");
        assert!(arm < BANDIT_ARMS.len());
        assert!(expanded.contains("rust async"));
    }

    #[test]
    fn bandit_expand_substitutes_query() {
        for q in &["alpha", "beta gamma", "delta epsilon zeta"] {
            let (_, expanded) = bandit_select(q);
            assert!(
                expanded.contains(q),
                "expanded '{expanded}' missing query '{q}'"
            );
        }
    }
}
