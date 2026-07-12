//! Source-domain affinity via Welford online mean/M2.
//!
//! Exposes:
//! - [`domain_of`], registrable domain from a URL or host string.
/// - [`update_domain_affinity`], record an observed `quality ∈ [0,1]`.
/// - [`domain_affinity_score`], get re-ranking affinity with UCB bonus.
/// - [`compute_reward`], composite reward for bandit feedback.
///
/// ## What this is for
///
/// When the bandit picks a query reformulation, we still need to order the
/// search hits. Domains we've seen produce high-quality graphs in past
/// sessions should rank above unknowns (Welford mean) but we shouldn't
/// ignore unknowns entirely (UCB bonus).
///
/// ## Persistence
///
/// State is stored at `~/.cache/webify/ml_state.json` via
/// [`crate::ml::save_state`]. Mutations are serialized through a process-
/// wide Mutex, so concurrent `web_find` calls don't clobber each other's
/// updates.

use url::Url;

use super::state_lock;

/// Effective L2 norm (registrable domain).
///
/// - Strips a leading `www.`.
/// - Returns the last two labels when ≥2 are present (e.g. `nytimes.com`,
///   `co.uk`, `ac.uk`), otherwise falls back to the full host.
pub fn domain_of(host_or_url: &str) -> String {
    let host = if host_or_url.contains("://") {
        Url::parse(host_or_url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_string()))
            .unwrap_or_else(|| host_or_url.to_string())
    } else {
        host_or_url.to_string()
    };

    let stripped = host.strip_prefix("www.").unwrap_or(&host);
    let parts: Vec<&str> = stripped.split('.').collect();
    if parts.len() >= 2 {
        parts[parts.len() - 2..].join(".")
    } else {
        stripped.to_string()
    }
}

/// Record an observation of source quality for this URL's domain.
pub fn update_domain_affinity(url: &str, quality: f64) {
    let d = domain_of(url);
    let mut state = state_lock().lock().expect("ml state poisoned");
    let stats = state.domain_stats.entry(d).or_insert(super::DomainStats {
        n: 0,
        mean: 0.0,
        m2: 0.0,
    });
    // Welford online update of mean and M2.
    stats.n += 1;
    let delta = quality - stats.mean;
    stats.mean += delta / (stats.n as f64);
    let delta2 = quality - stats.mean;
    stats.m2 += delta * delta2;
    state.save();
}

/// Estimated quality ∈ [0, 1] with UCB bonus, capped at 1.0.
/// Returns 0.5 (neutral) for unseen domains.
pub fn domain_affinity_score(url: &str) -> f64 {
    let d = domain_of(url);
    let state = state_lock().lock().expect("ml state poisoned");
    let stats = match state.domain_stats.get(&d) {
        Some(s) if s.n > 0 => s.clone(),
        _ => return 0.5,
    };
    let n = stats.n as f64;
    let mean = stats.mean;
    let total = (state.total_pulls as f64).max(1.0);
    let bonus = (2.0 * total.ln() / n).sqrt();
    (mean + 0.1 * bonus).min(1.0)
}

/// Composite reward ∈ [0, 1] from parallel retrieval results.
///
/// `r = 0.4 · confidence + 0.4 · content_depth + 0.2 · top_bm25_score_norm`
pub fn compute_reward(source_results: &[serde_json::Value]) -> f64 {
    if source_results.is_empty() {
        return 0.0;
    }
    let conf_map = |s: &str| match s {
        "high" => 1.0,
        "medium" => 0.6,
        "low" => 0.3,
        _ => 0.0,
    };

    let mut conf_sum = 0.0;
    for r in source_results {
        let c = r
            .get("confidence")
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        conf_sum += conf_map(c);
    }
    let conf = conf_sum / source_results.len() as f64;

    // Depth: average content length across all nodes, normalised at 400.
    let nodes: Vec<&serde_json::Value> = source_results
        .iter()
        .flat_map(|s| {
            s.get("nodes")
                .and_then(|n| n.as_array())
                .map(|arr| arr.iter().collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .collect();
    let depth = if !nodes.is_empty() {
        let avg_len: f64 = nodes
            .iter()
            .map(|n| {
                n.get("content")
                    .and_then(|c| c.as_str())
                    .map(|s| s.len() as f64)
                    .unwrap_or(0.0)
            })
            .sum::<f64>()
            / nodes.len() as f64;
        (avg_len / 400.0).min(1.0)
    } else {
        0.0
    };

    let top_bm25 = nodes
        .iter()
        .filter_map(|n| n.get("_score").and_then(|v| v.as_f64()))
        .fold(0.0_f64, f64::max);
    let bm25 = (top_bm25 / 30.0).min(1.0);

    0.4 * conf + 0.4 * depth + 0.2 * bm25
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml::MlState;
    use std::sync::Mutex;

    /// Serialises tests that touch the on-disk ML state to prevent races.
    static ML_LOCK: Mutex<()> = Mutex::new(());

    /// Snapshot/restore the global ML state. Each test that mutates state
    /// holds this lock for its full duration.
    fn with_fresh_state<F: FnOnce()>(f: F) {
        let _g = ML_LOCK.lock().unwrap();
        let mut g = state_lock().lock().expect("ml state poisoned");
        let saved = (*g).clone();
        *g = MlState::fresh();
        drop(g);
        f();
        let mut g = state_lock().lock().expect("ml state poisoned");
        *g = saved;
    }

    #[test]
    fn domain_of_strips_www() {
        assert_eq!(domain_of("www.nytimes.com"), "nytimes.com");
        assert_eq!(domain_of("nytimes.com"), "nytimes.com");
    }

    #[test]
    fn domain_of_full_url() {
        assert_eq!(
            domain_of("https://www.nytimes.com/article?id=1"),
            "nytimes.com"
        );
    }

    #[test]
    fn domain_of_two_part() {
        assert_eq!(domain_of("blog.example.org"), "example.org");
    }

    #[test]
    fn domain_of_singleton_fallback() {
        // "localhost" has no dot → return as-is.
        assert_eq!(domain_of("localhost"), "localhost");
    }

    #[test]
    fn domain_of_no_scheme() {
        // No scheme → falls back to full string, so the "domain" includes path.
        // This matches Python's `urlparse` behaviour for scheme-less input.
        assert_eq!(domain_of("github.com/user/repo"), "github.com/user/repo");
    }

    #[test]
    fn affinity_unseen_is_neutral() {
        with_fresh_state(|| {
            assert!(
                (domain_affinity_score("https://unseen-domain-xyz.test") - 0.5).abs() < 1e-9
            );
        });
    }

    #[test]
    fn affinity_grows_with_high_quality_obs() {
        with_fresh_state(|| {
            // 5 high-quality observations push mean above 0.5.
            for _ in 0..5 {
                update_domain_affinity("https://good.test/page", 0.9);
            }
            let s = domain_affinity_score("https://good.test/x");
            assert!(s > 0.5, "score {s} should exceed neutral 0.5");
        });
    }

    #[test]
    fn affinity_low_quality_pulls_below_neutral() {
        with_fresh_state(|| {
            for _ in 0..5 {
                update_domain_affinity("https://bad.test/page", 0.1);
            }
            let s = domain_affinity_score("https://bad.test/x");
            assert!(s < 0.5, "score {s} should fall below neutral");
        });
    }

    #[test]
    fn reward_empty_zero() {
        assert_eq!(compute_reward(&[]), 0.0);
    }

    #[test]
    fn reward_high_conf_high_depth() {
        let r = vec![serde_json::json!({
            "confidence": "high",
            "nodes": [
                {"content": "x".repeat(600), "_score": 40.0},
                {"content": "y".repeat(600), "_score": 30.0},
            ],
        })];
        let v = compute_reward(&r);
        // 0.4*1.0 + 0.4*1.0 + 0.2*1.0 = 1.0
        assert!((v - 1.0).abs() < 1e-9, "score {v}");
    }

    #[test]
    fn reward_low_conf_low_depth() {
        let r = vec![serde_json::json!({
            "confidence": "low",
            "nodes": [{"content": "x", "_score": 0.5}],
        })];
        let v = compute_reward(&r);
        // 0.4*0.3 + 0.4*~0.0025 + 0.2*~0.016
        assert!(v < 0.2, "score {v}");
    }

    #[test]
    fn reward_no_nodes_uses_zero_depth() {
        let r = vec![serde_json::json!({"confidence": "medium"})];
        let v = compute_reward(&r);
        // 0.4*0.6 + 0 + 0 = 0.24
        assert!((v - 0.24).abs() < 1e-9, "score {v}");
    }
}
