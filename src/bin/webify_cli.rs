//! `webify` CLI — command-line front-end for the Webify library.
//!
//! Mirrors the Python CLI in `webify.py`:
//!     webify build <url>           # Build graph
//!     webify lookup <url> <query>  # Retrieve via graph
//!     webify stats <url>           # Graph statistics
//!     webify find <query>          # Multi-source search
//!     webify search <query>        # Raw web search

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use webify::{graph, orchestrate, retrieve, search};

#[derive(Parser, Debug)]
#[command(name = "webify", version, about = "Adaptive web research CLI")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Build graph for a URL.
    Build {
        /// URL to build the graph for.
        url: String,
        /// Force refresh, bypassing cache.
        #[arg(long)]
        force: bool,
    },
    /// Retrieve relevant content from a URL for a query.
    Lookup {
        /// URL to look up.
        url: String,
        /// Query terms.
        query: Vec<String>,
    },
    /// Show graph statistics for a URL.
    Stats {
        /// URL to inspect.
        url: String,
    },
    /// Multi-source web search + synthesis.
    Find {
        /// Query to search for.
        query: Vec<String>,
        /// Skip Haiku synthesis; emit raw fragments.
        #[arg(long)]
        no_synthesize: bool,
    },
    /// Raw web search (no graph build).
    Search {
        /// Query to search for.
        query: Vec<String>,
        /// Maximum results to return.
        #[arg(long, default_value_t = 10)]
        max: usize,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();

    let cli = Cli::parse();

    match cli.cmd {
        Cmd::Build { url, force } => cmd_build(&url, force).await,
        Cmd::Lookup { url, query } => {
            let q = query.join(" ");
            cmd_lookup(&url, &q).await
        }
        Cmd::Stats { url } => cmd_stats(&url).await,
        Cmd::Find { query, no_synthesize } => {
            let q = query.join(" ");
            cmd_find(&q, !no_synthesize).await
        }
        Cmd::Search { query, max } => {
            let q = query.join(" ");
            cmd_search(&q, max).await
        }
    }
}

/// Initialise tracing subscriber so `RUST_LOG` controls stderr log level.
/// stdout is reserved for JSON output, so logs go to stderr.
fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")))
        .with_writer(std::io::stderr)
        .try_init();
}

async fn cmd_build(url: &str, force: bool) -> Result<()> {
    let g = graph::build_graph(url, force)
        .await
        .with_context(|| format!("building graph for {url}"))?;
    println!("Built graph: {}", truncate(&g.title, 60));
    println!("  Nodes: {}", g.stats.total_nodes);
    println!("  Edges: {}", g.stats.total_edges);
    println!("  Stored: {} tokens", g.stats.total_tokens_stored);
    println!("  Raw: {} tokens", g.stats.raw_page_tokens);
    let ratio = g.stats.raw_page_tokens as f64 / (g.stats.total_tokens_stored as f64).max(1.0);
    println!("  Compression: {ratio:.1}x");
    println!("  Confidence: {} ({})", g.confidence.level, g.confidence.reason);
    Ok(())
}

async fn cmd_lookup(url: &str, query: &str) -> Result<()> {
    let result = retrieve::lookup(url, query, 10).await?;
    println!("{result}");
    Ok(())
}

async fn cmd_stats(url: &str) -> Result<()> {
    let g = graph::build_graph(url, false)
        .await
        .with_context(|| format!("building graph for {url}"))?;
    let json = serde_json::to_string_pretty(&g.stats)?;
    println!("{json}");
    Ok(())
}

async fn cmd_find(query: &str, synthesize: bool) -> Result<()> {
    let opts = orchestrate::WebFindOptions {
        synthesize,
        num_sources: None,
        max_results_per_source: None,
    };
    let result = orchestrate::web_find(query, opts).await;
    println!("Status: {}  |  {} tokens used", result.status, result.tokens_used);
    println!("Sources: {}", result.sources.len());
    for s in &result.sources {
        println!(
            "  [{}] {} ({} tok) — {}",
            s.confidence,
            truncate(&s.title, 60),
            s.tokens,
            s.url
        );
    }
    println!();
    println!("{}", result.content);
    Ok(())
}

async fn cmd_search(query: &str, max: usize) -> Result<()> {
    let hits = search::search_web(query, max).await;
    let json = serde_json::to_string_pretty(&hits)?;
    println!("{json}");
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}