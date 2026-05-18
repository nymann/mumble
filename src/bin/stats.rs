//! `mumble-stats` — read the metrics JSONL files mumble writes and
//! render an interactive HTML dashboard, opened in the default browser.
//!
//! Intentionally a separate binary so the dictation hot path doesn't pay
//! for any of this and so the dashboard can iterate without rebuilding
//! the audio pipeline. Pulls the shared aggregation/render module via
//! `#[path]` to avoid promoting the crate to a lib (the only other
//! consumer is `main.rs`, which is binary-only).

// Shared modules. `#[path]` keeps the existing `main.rs` untouched
// while letting the binary reuse the same source files.
#[path = "../date_util.rs"]
mod date_util;
#[path = "../stats_report.rs"]
mod stats_report;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use tracing_subscriber::EnvFilter;

use crate::date_util::{DayNum, day_num, parse_ymd};
use crate::stats_report::{Status, aggregate, load_records, render_html_with_status};

/// Default lookback window when `--since` isn't given.
const DEFAULT_WINDOW_DAYS: i64 = 30;

#[derive(Debug, Default)]
struct Args {
    since: Option<DayNum>,
    until: Option<DayNum>,
    no_open: bool,
    /// Override the metrics directory (used by tests; not exposed in help).
    metrics_dir: Option<PathBuf>,
    /// Override the output path (used by tests).
    out: Option<PathBuf>,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let args = parse_args(std::env::args().skip(1))?;
    let now = SystemTime::now();

    let today = day_num(now);
    let until = args.until.unwrap_or(today);
    let since = args.since.unwrap_or(until - (DEFAULT_WINDOW_DAYS - 1));
    if since > until {
        return Err(anyhow!(
            "--since must be on or before --until (got since > until)"
        ));
    }

    let metrics_dir = args
        .metrics_dir
        .clone()
        .map(Ok)
        .unwrap_or_else(default_metrics_dir)?;

    let records = load_records(&metrics_dir, since, until)
        .with_context(|| format!("read metrics dir {}", metrics_dir.display()))?;
    let agg = aggregate(&records, since, until);
    let status = build_status(&metrics_dir);
    let html = render_html_with_status(&agg, &status, now);

    let out_path = args
        .out
        .clone()
        .unwrap_or_else(|| default_output_path(now));
    fs::write(&out_path, &html)
        .with_context(|| format!("write {}", out_path.display()))?;

    if args.no_open {
        println!("{}", out_path.display());
    } else {
        open_in_browser(&out_path)?;
        println!("{}", out_path.display());
    }
    Ok(())
}

/// Build a runtime status snapshot for the "Setup" panel: app version,
/// active LLM model/endpoint (env vars or defaults), a quick reachability
/// probe of the LLM server, the documented hotkeys, and the data paths.
fn build_status(metrics_dir: &std::path::Path) -> Status {
    const DEFAULT_LLM_URL: &str = "http://127.0.0.1:8080/v1/chat/completions";
    const DEFAULT_LLM_MODEL: &str = "mlx-community/Qwen3.5-4B-MLX-4bit";

    let llm_model = std::env::var("MUMBLE_LOCAL_MODEL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_LLM_MODEL.to_string());
    let llm_endpoint = std::env::var("MUMBLE_LOCAL_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_LLM_URL.to_string());

    // Probe the server's /v1/models with a 2s timeout. Strip the chat
    // path off the configured endpoint to hit the right verb.
    let probe_url = llm_endpoint
        .split_once("/v1/")
        .map(|(base, _)| format!("{base}/v1/models"))
        .unwrap_or_else(|| format!("{llm_endpoint}/v1/models"));
    let llm_reachable = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .ok()
        .and_then(|c| c.get(&probe_url).send().ok())
        .map(|r| r.status().is_success());

    let training_dir = metrics_dir
        .parent()
        .map(|p| p.join("training").display().to_string());
    Status {
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        llm_model: Some(llm_model),
        llm_endpoint: Some(llm_endpoint),
        llm_reachable,
        polish_hotkey: Some("Hyper (⌃⌥⇧⌘) + J".to_string()),
        assist_hotkey: Some("Hyper (⌃⌥⇧⌘) + K".to_string()),
        training_dir,
        metrics_dir: Some(metrics_dir.display().to_string()),
    }
}

/// Parse the three documented flags out of a token stream. No `clap`,
/// no `argh` — only three flags, all optional, none with subcommands.
fn parse_args<I: IntoIterator<Item = String>>(it: I) -> Result<Args> {
    let mut out = Args::default();
    let mut it = it.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--since" => {
                let v = it
                    .next()
                    .ok_or_else(|| anyhow!("--since requires a YYYY-MM-DD argument"))?;
                out.since = Some(parse_ymd(&v).ok_or_else(|| anyhow!("invalid --since: {v}"))?);
            }
            "--until" => {
                let v = it
                    .next()
                    .ok_or_else(|| anyhow!("--until requires a YYYY-MM-DD argument"))?;
                out.until = Some(parse_ymd(&v).ok_or_else(|| anyhow!("invalid --until: {v}"))?);
            }
            "--no-open" => out.no_open = true,
            "--metrics-dir" => {
                // Undocumented; primarily for testing. Lets you point at a
                // fixture instead of `~/Library/...`.
                let v = it
                    .next()
                    .ok_or_else(|| anyhow!("--metrics-dir requires a path"))?;
                out.metrics_dir = Some(PathBuf::from(v));
            }
            "--out" => {
                let v = it
                    .next()
                    .ok_or_else(|| anyhow!("--out requires a path"))?;
                out.out = Some(PathBuf::from(v));
            }
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(anyhow!("unknown argument: {other}")),
        }
    }
    Ok(out)
}

fn print_help() {
    println!(
        "mumble-stats — render mumble's metrics as an HTML dashboard

Usage:
  mumble-stats [--since YYYY-MM-DD] [--until YYYY-MM-DD] [--no-open]

Options:
  --since YYYY-MM-DD   First day to include (default: 30 days before --until).
  --until YYYY-MM-DD   Last day to include (default: today, UTC).
  --no-open            Skip opening the report; just print its path.
  -h, --help           Show this help.
"
    );
}

fn default_metrics_dir() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("$HOME not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/mumble/metrics"))
}

fn default_output_path(now: SystemTime) -> PathBuf {
    let epoch = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let tmp = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    tmp.join(format!("mumble-stats-{epoch}.html"))
}

#[cfg(target_os = "macos")]
fn open_in_browser(path: &Path) -> Result<()> {
    // `/usr/bin/open` honours the default browser; no need for a crate.
    Command::new("/usr/bin/open")
        .arg(path)
        .status()
        .with_context(|| format!("spawn /usr/bin/open {}", path.display()))?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn open_in_browser(path: &Path) -> Result<()> {
    eprintln!(
        "mumble-stats: not opening a browser on non-macOS, the report is at {}",
        path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_defaults_to_empty() {
        let a = parse_args(Vec::<String>::new()).unwrap();
        assert!(a.since.is_none());
        assert!(a.until.is_none());
        assert!(!a.no_open);
    }

    #[test]
    fn parse_args_flags() {
        let a = parse_args(
            ["--since", "2026-05-01", "--until", "2026-05-17", "--no-open"]
                .into_iter()
                .map(String::from),
        )
        .unwrap();
        assert_eq!(a.since, Some(parse_ymd("2026-05-01").unwrap()));
        assert_eq!(a.until, Some(parse_ymd("2026-05-17").unwrap()));
        assert!(a.no_open);
    }

    #[test]
    fn parse_args_rejects_unknown() {
        let err = parse_args(["--bogus".to_string()].into_iter()).unwrap_err();
        assert!(format!("{err}").contains("--bogus"));
    }

    #[test]
    fn parse_args_rejects_bad_date() {
        let err = parse_args(
            ["--since", "not-a-date"]
                .into_iter()
                .map(String::from),
        )
        .unwrap_err();
        assert!(format!("{err}").contains("invalid --since"));
    }

    #[test]
    fn end_to_end_writes_report_with_no_open() {
        // Build a tiny fixture, point both --metrics-dir and --out at temp
        // paths, and assert the report file is created and non-empty
        // without touching ~/Library/... and without spawning /usr/bin/open.
        let stamp = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mumble-stats-e2e-{stamp}"));
        fs::create_dir_all(&dir).unwrap();
        let metrics = dir.join("metrics");
        fs::create_dir_all(&metrics).unwrap();
        fs::write(
            metrics.join("2026-05-17.jsonl"),
            r#"{"timestamp":"2026-05-17T10:00:00Z","total_words":10,"speech_duration_sec":5.0,"wpm":120.0,"pause_ratio":0.1,"filler_count":1,"restart_count":0,"filler_density":0.1,"segment_count":1,"audio_duration_sec":6.0,"app_bundle_id":"com.app.a","app_name":"App A"}
"#,
        )
        .unwrap();
        let out = dir.join("report.html");

        // Drive the same pipeline `main` uses without going through std::env::args.
        let since = parse_ymd("2026-05-17").unwrap();
        let until = parse_ymd("2026-05-17").unwrap();
        let records = load_records(&metrics, since, until).unwrap();
        let agg = aggregate(&records, since, until);
        let html = crate::stats_report::render_html(&agg, UNIX_EPOCH);
        fs::write(&out, &html).unwrap();

        let written = fs::read_to_string(&out).unwrap();
        assert!(written.contains("mumble stats"));
        assert!(written.contains("com.app.a"));

        let _ = fs::remove_dir_all(&dir);
    }
}
