//! Process-wide configuration: paths, env-var lookups, magic numbers.
//!
//! Mirrors the constants at the top of `webify.py`. Values chosen to match the
//! Python implementation exactly so caches and behavior stay interchangeable.
///
/// ## Constants and their meaning
///
/// * `MAX_PAGE_BYTES`, cap on a single fetched page (matches Python's
///   `MAX_PAGE_BYTES = 3_000_000`).
/// * `TARGET_CHUNK_TOKENS`, target chunk size in tokens (informational;
///   not currently a hard gate on chunking).
/// * `MIN_NODES_FOR_CONFIDENCE` / `MIN_AVG_CONTENT_LEN` /
///   `MAX_BOILERPLATE_RATIO`, thresholds for `Confidence` scoring in
///   `graph::confidence`.
/// * `BANDIT_DIM`, `BANDIT_ALPHA`, `BANDIT_ARMS`, LinUCB hyperparameters.
///   `BANDIT_ARMS` is a 6-element array of query-reformulation templates
///   (baseline, evidence-seeking, mechanistic, analytical, contextual,
///   practical). The bandit picks one per `web_find` call.
/// * `CACHE_TTL_SECS`, 24h graph cache TTL. After this, the next
///   `web_build` rebuilds.
/// * `TRIGRAM_VOCAB`, hash-trigram vocabulary size for LinUCB query
///   context projection.
///
/// ## Environment variables
///
/// * `WEBIFY_CACHE_DIR`, override the cache directory.
/// * `ANTHROPIC_API_KEY`, enable Haiku synthesis.
/// * `BRAVE_SEARCH_API_KEY`, enable Brave Search (falls back to DDG
///   without).
/// * `HTTP_PROXY` / `HTTPS_PROXY`, forwarded to `reqwest`.

use std::path::{Path, PathBuf};

/// Cap on a single fetched page (matches `MAX_PAGE_BYTES = 3_000_000`).
pub const MAX_PAGE_BYTES: usize = 3_000_000;

/// Target chunk size in tokens (informational; not currently a hard gate).
pub const TARGET_CHUNK_TOKENS: usize = 250;

/// Minimum node count for confidence to score above the lowest tier.
pub const MIN_NODES_FOR_CONFIDENCE: usize = 5;

/// Minimum average content length per node (chars).
pub const MIN_AVG_CONTENT_LEN: usize = 40;

/// Maximum ratio of nodes that may look like boilerplate.
pub const MAX_BOILERPLATE_RATIO: f64 = 0.6;

/// LinUCB context-vector dimension.
pub const BANDIT_DIM: usize = 16;

/// LinUCB UCB exploration coefficient.
pub const BANDIT_ALPHA: f64 = 1.0;

/// LinUCB arm count , one per query reformulation template.
pub const BANDIT_ARMS: [&str; 6] = [
    "{q}",                                  // baseline
    "{q} evidence research study",          // evidence-seeking
    "{q} mechanism explained how it works", // mechanistic
    "{q} review analysis findings data",    // analytical
    "{q} history background context causes", // contextual/historical
    "{q} guide tutorial examples",          // practical
];

/// Cache TTL , graphs older than this are re-fetched.
pub const CACHE_TTL_SECS: u64 = 86_400;

/// Hash-trigram vocabulary size for LinUCB query context projection.
pub const TRIGRAM_VOCAB: usize = 1000;

/// Resolves the cache directory for graphs and ML state.
///
/// Honors `$WEBIFY_CACHE_DIR`, otherwise defaults to `$HOME/.cache/webify`.
/// Creates the directory if missing (idempotent, mirrors `Path.mkdir(exist_ok=True)`).
pub fn cache_dir() -> PathBuf {
    let path = std::env::var_os("WEBIFY_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            home.join(".cache").join("webify")
        });
    std::fs::create_dir_all(&path).ok();
    path
}

/// Cache file path for a given URL hash.
pub fn graph_cache_path(url_hash: &str) -> PathBuf {
    cache_dir().join(format!("{url_hash}.json"))
}

/// ML state file path (LinUCB arms + domain affinity).
pub fn ml_state_path() -> PathBuf {
    cache_dir().join("ml_state.json")
}

/// Resolves the path to the `Anthropic` API key, if any.
pub fn anthropic_api_key() -> Option<String> {
    std::env::var("ANTHROPIC_API_KEY").ok().filter(|s| !s.is_empty())
}

/// Resolves the `Brave Search` API key, if any.
pub fn brave_api_key() -> Option<String> {
    std::env::var("BRAVE_SEARCH_API_KEY").ok().filter(|s| !s.is_empty())
}

/// True if a path points to an existing readable file.
pub fn is_readable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Process-wide mutex serialising tests that mutate `WEBIFY_CACHE_DIR`.
    /// Without this, parallel tests can observe each other's set/unset.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cache_dir_honors_env_override() {
        let _guard = ENV_LOCK.lock().unwrap();
        // Use a scoped env var that we always unset, including on panic.
        let tmp = std::env::temp_dir().join("webify-test-cache");
        std::fs::create_dir_all(&tmp).unwrap();
        let prev = std::env::var_os("WEBIFY_CACHE_DIR");
        std::env::set_var("WEBIFY_CACHE_DIR", &tmp);
        let resolved = cache_dir();
        match prev {
            Some(v) => std::env::set_var("WEBIFY_CACHE_DIR", v),
            None => std::env::remove_var("WEBIFY_CACHE_DIR"),
        }
        assert_eq!(resolved, tmp);
    }

    #[test]
    fn graph_cache_path_uses_hash() {
        let _guard = ENV_LOCK.lock().unwrap();
        let p = graph_cache_path("abc123");
        assert!(p.ends_with("abc123.json"));
        assert!(p.starts_with(cache_dir()));
    }

    #[test]
    fn ml_state_path_in_cache_dir() {
        let _guard = ENV_LOCK.lock().unwrap();
        let p = ml_state_path();
        assert!(p.ends_with("ml_state.json"));
        assert!(p.starts_with(cache_dir()));
    }
}