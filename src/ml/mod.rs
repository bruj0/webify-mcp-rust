//! Online learning for query-strategy selection and source-domain re-ranking.
//!
//! Mirrors `_bandit_*` and `_domain_*` from `webify.py`.
//!
//! - **Bandit**: LinUCB with 6 query-reformulation arms. Context = char-trigram
//!   TF hash → fixed random projection → L2-normalised unit vector (d=16).
//!   Selection: argmax a (θ̂_a · x + α √(x · A_a⁻¹ · x)). Update via rank-1
//!   Sherman-Morrison.
//! - **Domain affinity**: Welford online mean/M2 per registrable domain, with
//!   UCB exploration bonus.
//!
//! Persistent state lives at `~/.cache/webify/ml_state.json`; mutations are
//! serialized with a process-wide Mutex (writers from concurrent fetches).

use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::config::{ml_state_path, BANDIT_ARMS, BANDIT_DIM, TRIGRAM_VOCAB};

pub mod bandit;
pub mod domain;

pub use bandit::{bandit_select, bandit_update};
pub use domain::{
    compute_reward, domain_affinity_score, domain_of, update_domain_affinity,
};

/// Per-arm LinUCB state: A⁻¹ (d×d) and b (d-vector), plus pull count.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArmState {
    /// Inverse covariance matrix (d × d), starts as identity.
    pub a_inv: Vec<Vec<f64>>,
    /// Reward-weighted context sum, starts as zeros.
    pub b: Vec<f64>,
    /// Number of times this arm has been pulled.
    pub n: u64,
}

/// Per-domain Welford aggregate.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DomainStats {
    /// Number of observations for this domain.
    pub n: u64,
    /// Running mean of observed quality.
    pub mean: f64,
    /// Sum of squared deltas (Welford's M2), for variance.
    pub m2: f64,
}

/// On-disk and in-memory ML state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MlState {
    /// Per-arm bandit state, indexed by arm slot.
    pub arms: Vec<ArmState>,
    /// Per-domain Welford quality statistics.
    pub domain_stats: std::collections::HashMap<String, DomainStats>,
    /// Total bandit pulls across all arms; used for UCB scaling.
    pub total_pulls: u64,
}

impl MlState {
    /// Fresh state: each arm initialised with A⁻¹=I, b=0, n=0.
    pub fn fresh() -> Self {
        Self {
            arms: BANDIT_ARMS
                .iter()
                .map(|_| ArmState {
                    a_inv: mat_identity(BANDIT_DIM),
                    b: vec![0.0; BANDIT_DIM],
                    n: 0,
                })
                .collect(),
            domain_stats: std::collections::HashMap::new(),
            total_pulls: 0,
        }
    }

    /// Load state from disk if it validates; otherwise fresh.
    pub fn load_or_fresh() -> Self {
        match std::fs::read_to_string(ml_state_path()) {
            Ok(text) => match serde_json::from_str::<MlState>(&text) {
                Ok(state) if Self::is_valid(&state) => state,
                _ => Self::fresh(),
            },
            _ => Self::fresh(),
        }
    }

    /// Save to disk; lenient on IO errors.
    pub fn save(&self) {
        let _ = std::fs::create_dir_all(
            ml_state_path()
                .parent()
                .unwrap_or_else(|| std::path::Path::new(".")),
        );
        if let Ok(text) = serde_json::to_string(self) {
            let _ = std::fs::write(ml_state_path(), text);
        }
    }

    fn is_valid(state: &MlState) -> bool {
        state.arms.len() == BANDIT_ARMS.len()
            && state.arms.iter().all(|a| {
                a.a_inv.len() == BANDIT_DIM
                    && a.b.len() == BANDIT_DIM
                    && a.a_inv.iter().all(|row| row.len() == BANDIT_DIM)
            })
    }
}

/// Process-wide state handle, lazily loaded.
static STATE: OnceLock<Mutex<MlState>> = OnceLock::new();

/// Returns the global ML state mutex. Initialises on first call.
pub fn state_lock() -> &'static Mutex<MlState> {
    STATE.get_or_init(|| Mutex::new(MlState::load_or_fresh()))
}

/// Allocate a d × d identity matrix.
pub fn mat_identity(d: usize) -> Vec<Vec<f64>> {
    let mut m = vec![vec![0.0; d]; d];
    for (i, row) in m.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    m
}

/// Matrix–vector multiply: returns `M · v` as a fresh `Vec<f64>`.
pub fn mat_vec(m: &[Vec<f64>], v: &[f64]) -> Vec<f64> {
    m.iter()
        .map(|row| row.iter().zip(v.iter()).map(|(a, b)| a * b).sum())
        .collect()
}

/// Dot product of two equal-length slices.
pub fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// Compute effective L2 norm of a URL's registrable domain with no IO.
#[allow(dead_code)]
pub fn domain_of_url(url: &str) -> String {
    if let Ok(parsed) = Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            return domain_of(host);
        }
    }
    domain_of(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mat_identity_diagonals_only() {
        let m = mat_identity(3);
        assert_eq!(m[0][0], 1.0);
        assert_eq!(m[0][1], 0.0);
        assert_eq!(m[2][2], 1.0);
    }

    #[test]
    fn mat_identity_zero_off_diag() {
        let m = mat_identity(4);
        for (i, row) in m.iter().enumerate() {
            for (j, val) in row.iter().enumerate() {
                if i != j {
                    assert_eq!(*val, 0.0);
                }
            }
        }
    }

    #[test]
    fn mat_vec_basic() {
        // I · v = v.
        let v = vec![1.0, 2.0, 3.0];
        let r = mat_vec(&mat_identity(3), &v);
        assert_eq!(r, v);
    }

    #[test]
    fn mat_vec_scaled_columns() {
        // M = [[2,0],[0,3]]; v=[1,1] → [2, 3].
        let m = vec![vec![2.0, 0.0], vec![0.0, 3.0]];
        assert_eq!(mat_vec(&m, &[1.0, 1.0]), vec![2.0, 3.0]);
    }

    #[test]
    fn dot_basic() {
        assert_eq!(dot(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]), 4.0 + 10.0 + 18.0);
    }

    #[test]
    fn dot_zero_when_orthogonal() {
        assert_eq!(dot(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
    }

    #[test]
    fn fresh_state_is_valid() {
        let s = MlState::fresh();
        assert!(MlState::is_valid(&s));
        assert_eq!(s.arms.len(), BANDIT_ARMS.len());
        assert_eq!(s.arms[0].a_inv.len(), BANDIT_DIM);
        assert_eq!(s.arms[0].b.len(), BANDIT_DIM);
        assert_eq!(s.arms[0].n, 0);
    }

    #[test]
    fn domain_stats_default_zero() {
        let s = MlState::fresh();
        assert!(s.domain_stats.is_empty());
        assert_eq!(s.total_pulls, 0);
    }
}
