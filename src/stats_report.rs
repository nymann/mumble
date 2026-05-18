//! Offline aggregation + HTML rendering for the JSONL metrics stream
//! written by `JsonlMetricsSink`. Consumed by the `mumble-stats` binary;
//! kept here so the heavy lifting is testable without spawning a process
//! or touching the user's real metrics directory.
//!
//! Deliberately self-contained: no chrono/time, no template engine. The
//! report is a single static HTML page that pulls Chart.js from a CDN
//! and inlines its data as JSON.
//!
//! Many struct fields are "only" consumed by the inlined-JSON serializer
//! at HTML render time, not by direct Rust reads — silence dead-code
//! noise at the module level rather than peppering `#[allow]` everywhere.

#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::SystemTime;

use serde::Deserialize;
use tracing::warn;

use crate::date_util::{DayNum, iso8601_utc, parse_ymd, system_time_for_day, ymd};

/// One JSONL line from `~/Library/Application Support/mumble/metrics`.
/// Every field is `#[serde(default)]` so old or hand-edited files don't
/// blow up the dashboard.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Record {
    /// ISO-8601 UTC string written by `JsonlMetricsSink`. We only need
    /// it to bucket records by day, so we parse `YYYY-MM-DD` off the
    /// front rather than the full timestamp.
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub audio_duration_sec: f64,
    #[serde(default)]
    pub speech_duration_sec: f64,
    #[serde(default)]
    pub pause_ratio: f64,
    #[serde(default)]
    pub segment_count: u64,
    #[serde(default)]
    pub total_words: u64,
    #[serde(default)]
    pub wpm: Option<f64>,
    #[serde(default)]
    pub filler_count: u64,
    #[serde(default)]
    pub filler_density: Option<f64>,
    #[serde(default)]
    pub restart_count: u64,
    #[serde(default)]
    pub app_bundle_id: Option<String>,
    #[serde(default)]
    pub app_name: Option<String>,
}

impl Record {
    /// Day number of this record's UTC timestamp, or `None` if the
    /// timestamp is missing/malformed.
    pub fn day(&self) -> Option<DayNum> {
        // The timestamp shape is `YYYY-MM-DDTHH:MM:SSZ` — slice off the
        // date prefix and reuse the strict `parse_ymd`.
        if self.timestamp.len() < 10 {
            return None;
        }
        parse_ymd(&self.timestamp[..10])
    }
}

/// Read every `*.jsonl` file in `metrics_dir` whose filename date falls
/// within `[since, until]`. Lines that fail to parse are logged and
/// skipped — best effort, never an error.
///
/// `Ok(vec![])` is returned if the directory doesn't exist, so the CLI
/// can treat "no metrics yet" as a friendly empty dashboard rather than
/// an error.
pub fn load_records(
    metrics_dir: &Path,
    since: DayNum,
    until: DayNum,
) -> std::io::Result<Vec<Record>> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(metrics_dir) {
        Ok(e) => e,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(err) => return Err(err),
    };

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                warn!(?err, "reading metrics dir entry");
                continue;
            }
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".jsonl") {
            continue;
        }
        let date_stem = &name[..name.len() - ".jsonl".len()];
        // Filter at the filename level so a "last 30 days" run doesn't
        // pay for a year of files.
        let Some(file_day) = parse_ymd(date_stem) else {
            continue;
        };
        if file_day < since || file_day > until {
            continue;
        }

        let file = match fs::File::open(&path) {
            Ok(f) => f,
            Err(err) => {
                warn!(?err, path = %path.display(), "open metrics file");
                continue;
            }
        };
        let reader = BufReader::new(file);
        for (lineno, line) in reader.lines().enumerate() {
            let line = match line {
                Ok(l) => l,
                Err(err) => {
                    warn!(?err, path = %path.display(), "read metrics line");
                    continue;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Record>(&line) {
                Ok(r) => out.push(r),
                Err(err) => {
                    warn!(
                        ?err,
                        path = %path.display(),
                        line = lineno + 1,
                        "skip malformed metrics line"
                    );
                }
            }
        }
    }

    Ok(out)
}

/// Roll-up of everything the dashboard needs to render. Kept as plain
/// data so tests can assert on it without going through HTML.
#[derive(Debug, Default, Clone)]
pub struct Aggregates {
    pub since: DayNum,
    pub until: DayNum,
    pub overall: Overall,
    pub per_day: Vec<DayBucket>,
    pub per_app: Vec<AppBucket>,
}

#[derive(Debug, Default, Clone)]
pub struct Overall {
    pub recordings: u64,
    pub total_speech_sec: f64,
    pub total_words: u64,
    pub avg_wpm: Option<f64>,
    pub avg_pause_ratio: Option<f64>,
    pub total_fillers: u64,
    pub total_restarts: u64,
}

#[derive(Debug, Default, Clone)]
pub struct DayBucket {
    pub day: DayNum,
    pub recordings: u64,
    pub total_words: u64,
    pub wpm: Option<f64>,
    pub pause_ratio: Option<f64>,
    pub filler_density: Option<f64>,
    pub restart_count: u64,
}

#[derive(Debug, Default, Clone)]
pub struct AppBucket {
    /// Display label: bundle id when present, else app name, else "unknown".
    pub label: String,
    pub recordings: u64,
    pub total_words: u64,
    pub avg_wpm: Option<f64>,
}

/// Compute per-day, per-app, and overall roll-ups for every record in
/// `[since, until]`. Records outside the window are dropped here, so
/// callers can pre-filter or not and get the same answer.
pub fn aggregate(records: &[Record], since: DayNum, until: DayNum) -> Aggregates {
    // Per-day weighted-average bookkeeping. We track the weight sums
    // alongside the running totals so the final divide is a single pass.
    struct DayAccum {
        recordings: u64,
        total_words: u64,
        weighted_wpm: f64,
        weighted_pause: f64,
        weighted_filler_density: f64,
        weight_sum: f64,
        restart_count: u64,
    }
    impl DayAccum {
        fn new() -> Self {
            Self {
                recordings: 0,
                total_words: 0,
                weighted_wpm: 0.0,
                weighted_pause: 0.0,
                weighted_filler_density: 0.0,
                weight_sum: 0.0,
                restart_count: 0,
            }
        }
    }

    struct AppAccum {
        recordings: u64,
        total_words: u64,
        weighted_wpm: f64,
        weight_sum: f64,
    }
    impl AppAccum {
        fn new() -> Self {
            Self {
                recordings: 0,
                total_words: 0,
                weighted_wpm: 0.0,
                weight_sum: 0.0,
            }
        }
    }

    let mut per_day: HashMap<DayNum, DayAccum> = HashMap::new();
    let mut per_app: HashMap<String, AppAccum> = HashMap::new();

    let mut overall_recordings: u64 = 0;
    let mut overall_speech: f64 = 0.0;
    let mut overall_words: u64 = 0;
    let mut overall_weighted_wpm = 0.0;
    let mut overall_weighted_pause = 0.0;
    let mut overall_weight_sum = 0.0;
    let mut overall_fillers: u64 = 0;
    let mut overall_restarts: u64 = 0;

    for r in records {
        let Some(day) = r.day() else { continue };
        if day < since || day > until {
            continue;
        }

        let w = r.speech_duration_sec.max(0.0);

        overall_recordings += 1;
        overall_speech += r.speech_duration_sec;
        overall_words += r.total_words;
        overall_fillers += r.filler_count;
        overall_restarts += r.restart_count;
        if let Some(wpm) = r.wpm {
            overall_weighted_wpm += wpm * w;
        }
        overall_weighted_pause += r.pause_ratio * w;
        overall_weight_sum += w;

        let acc = per_day.entry(day).or_insert_with(DayAccum::new);
        acc.recordings += 1;
        acc.total_words += r.total_words;
        if let Some(wpm) = r.wpm {
            acc.weighted_wpm += wpm * w;
        }
        acc.weighted_pause += r.pause_ratio * w;
        if let Some(fd) = r.filler_density {
            acc.weighted_filler_density += fd * w;
        }
        acc.weight_sum += w;
        acc.restart_count += r.restart_count;

        let label = r
            .app_bundle_id
            .clone()
            .or_else(|| r.app_name.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let app = per_app.entry(label).or_insert_with(AppAccum::new);
        app.recordings += 1;
        app.total_words += r.total_words;
        if let Some(wpm) = r.wpm {
            app.weighted_wpm += wpm * w;
        }
        app.weight_sum += w;
    }

    // Materialize the per-day series. Iterate the full `[since, until]`
    // window so days with zero recordings still get a bar (height 0)
    // and the x-axis stays evenly spaced.
    let mut per_day_out = Vec::with_capacity(((until - since).max(0) as usize) + 1);
    let mut day = since;
    while day <= until {
        let bucket = match per_day.get(&day) {
            Some(acc) if acc.weight_sum > 0.0 => DayBucket {
                day,
                recordings: acc.recordings,
                total_words: acc.total_words,
                wpm: Some(acc.weighted_wpm / acc.weight_sum),
                pause_ratio: Some(acc.weighted_pause / acc.weight_sum),
                filler_density: Some(acc.weighted_filler_density / acc.weight_sum),
                restart_count: acc.restart_count,
            },
            Some(acc) => DayBucket {
                day,
                recordings: acc.recordings,
                total_words: acc.total_words,
                wpm: None,
                pause_ratio: None,
                filler_density: None,
                restart_count: acc.restart_count,
            },
            None => DayBucket {
                day,
                ..Default::default()
            },
        };
        per_day_out.push(bucket);
        day += 1;
    }

    // Per-app, sorted by recordings desc then label asc for stable output.
    let mut per_app_out: Vec<AppBucket> = per_app
        .into_iter()
        .map(|(label, acc)| AppBucket {
            label,
            recordings: acc.recordings,
            total_words: acc.total_words,
            avg_wpm: if acc.weight_sum > 0.0 {
                Some(acc.weighted_wpm / acc.weight_sum)
            } else {
                None
            },
        })
        .collect();
    per_app_out.sort_by(|a, b| {
        b.recordings
            .cmp(&a.recordings)
            .then_with(|| a.label.cmp(&b.label))
    });
    per_app_out.truncate(10);

    let overall = Overall {
        recordings: overall_recordings,
        total_speech_sec: overall_speech,
        total_words: overall_words,
        avg_wpm: if overall_weight_sum > 0.0 {
            Some(overall_weighted_wpm / overall_weight_sum)
        } else {
            None
        },
        avg_pause_ratio: if overall_weight_sum > 0.0 {
            Some(overall_weighted_pause / overall_weight_sum)
        } else {
            None
        },
        total_fillers: overall_fillers,
        total_restarts: overall_restarts,
    };

    Aggregates {
        since,
        until,
        overall,
        per_day: per_day_out,
        per_app: per_app_out,
    }
}

// ---------------------------------------------------------------------------
// HTML rendering
// ---------------------------------------------------------------------------

/// Render the dashboard to a single self-contained HTML page. Pulls
/// Chart.js from a public CDN; all data is inlined as JSON.
/// Runtime / setup snapshot rendered as a "Setup" section at the top of
/// the dashboard. Populated by the `mumble-stats` binary at HTML
/// generation time so the report shows current configuration alongside
/// the historical metrics. All fields are `Option`-typed so callers can
/// omit data they can't compute (e.g. when probing the LLM server is
/// disabled).
#[derive(Debug, Clone, Default)]
pub struct Status {
    pub version: Option<String>,
    pub llm_model: Option<String>,
    pub llm_endpoint: Option<String>,
    pub llm_reachable: Option<bool>,
    pub polish_hotkey: Option<String>,
    pub assist_hotkey: Option<String>,
    pub training_dir: Option<String>,
    pub metrics_dir: Option<String>,
}

pub fn render_html(agg: &Aggregates, generated_at: SystemTime) -> String {
    render_html_with_status(agg, &Status::default(), generated_at)
}

pub fn render_html_with_status(
    agg: &Aggregates,
    status: &Status,
    generated_at: SystemTime,
) -> String {
    let range = format!("{} - {}", ymd_of(agg.since), ymd_of(agg.until));
    let title = format!("mumble stats - {range}");
    if agg.overall.recordings == 0 {
        return render_empty(&title, status, generated_at);
    }

    // Inline the per-day series as JSON arrays. Chart.js handles `null`
    // as a gap, which is what we want for days with no recordings.
    let labels: Vec<String> = agg.per_day.iter().map(|b| ymd_of(b.day)).collect();
    let recordings: Vec<u64> = agg.per_day.iter().map(|b| b.recordings).collect();
    let wpm: Vec<serde_json::Value> = agg
        .per_day
        .iter()
        .map(|b| match b.wpm {
            Some(v) => serde_json::json!(round1(v)),
            None => serde_json::Value::Null,
        })
        .collect();
    let pause: Vec<serde_json::Value> = agg
        .per_day
        .iter()
        .map(|b| match b.pause_ratio {
            Some(v) => serde_json::json!(round3(v)),
            None => serde_json::Value::Null,
        })
        .collect();
    let filler: Vec<serde_json::Value> = agg
        .per_day
        .iter()
        .map(|b| match b.filler_density {
            Some(v) => serde_json::json!(round3(v)),
            None => serde_json::Value::Null,
        })
        .collect();

    let app_labels: Vec<&str> = agg.per_app.iter().map(|a| a.label.as_str()).collect();
    let app_recordings: Vec<u64> = agg.per_app.iter().map(|a| a.recordings).collect();

    let data_json = serde_json::json!({
        "labels": labels,
        "recordings": recordings,
        "wpm": wpm,
        "pause": pause,
        "filler": filler,
        "app_labels": app_labels,
        "app_recordings": app_recordings,
    });
    let data_str = serde_json::to_string(&data_json).unwrap_or_else(|_| "{}".to_string());

    let cards = format!(
        r#"<div class="cards">
  <div class="card"><div class="value">{rec}</div><div class="label">Recordings</div></div>
  <div class="card"><div class="value">{mins}</div><div class="label">Spoken minutes</div></div>
  <div class="card"><div class="value">{words}</div><div class="label">Words</div></div>
  <div class="card"><div class="value">{wpm}</div><div class="label">Avg WPM</div></div>
  <div class="card"><div class="value">{pause}</div><div class="label">Avg pause ratio</div></div>
  <div class="card"><div class="value">{fillers}</div><div class="label">Fillers</div></div>
  <div class="card"><div class="value">{restarts}</div><div class="label">Restarts</div></div>
</div>"#,
        rec = agg.overall.recordings,
        mins = format!("{:.1}", agg.overall.total_speech_sec / 60.0),
        words = agg.overall.total_words,
        wpm = opt_one(agg.overall.avg_wpm),
        pause = opt_three(agg.overall.avg_pause_ratio),
        fillers = agg.overall.total_fillers,
        restarts = agg.overall.total_restarts,
    );

    let generated = iso8601_utc(generated_at);

    // Single static HTML page. Chart.js loads from jsdelivr; the
    // dashboard data is inlined so the file works without a backend.
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{title_esc}</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>{css}</style>
<script src="https://cdn.jsdelivr.net/npm/chart.js"></script>
</head>
<body>
<header>
  <h1>{title_esc}</h1>
  {cards}
</header>
<main>
  {setup_section}
  <section><h2>Daily activity</h2><canvas id="c-recordings"></canvas></section>
  <section><h2>Speaking pace</h2><canvas id="c-wpm"></canvas></section>
  <section><h2>Pause ratio over time</h2><canvas id="c-pause"></canvas><p class="hint">Lower is generally better for fluency.</p></section>
  <section><h2>Filler density over time</h2><canvas id="c-filler"></canvas><p class="hint">Lower is better.</p></section>
  <section><h2>Top apps</h2><canvas id="c-apps"></canvas></section>
</main>
<footer>Generated by mumble-stats at {generated}</footer>
<script>
const DATA = {data_str};
{chart_js}
</script>
</body>
</html>"#,
        title_esc = html_escape(&title),
        css = CSS,
        cards = cards,
        setup_section = render_setup_section(status),
        data_str = data_str,
        chart_js = CHART_BOOTSTRAP,
        generated = generated,
    )
}

/// Render the "Setup" section if any field is populated; empty string
/// otherwise so the dashboard stays focused on data when no status is
/// supplied (e.g. in unit tests).
fn render_setup_section(status: &Status) -> String {
    let mut rows: Vec<String> = Vec::new();
    let mut push = |label: &str, value: &str| {
        rows.push(format!(
            "<tr><th scope=\"row\">{}</th><td>{}</td></tr>",
            html_escape(label),
            html_escape(value),
        ));
    };
    if let Some(v) = &status.version {
        push("Mumble version", v);
    }
    if let Some(m) = &status.llm_model {
        push("Local LLM model", m);
    }
    if let (Some(url), reach) = (&status.llm_endpoint, status.llm_reachable) {
        let suffix = match reach {
            Some(true) => " (reachable)",
            Some(false) => " (unreachable)",
            None => "",
        };
        push("LLM endpoint", &format!("{url}{suffix}"));
    }
    if let Some(k) = &status.polish_hotkey {
        push("Polish hotkey", k);
    }
    if let Some(k) = &status.assist_hotkey {
        push("Assist hotkey", k);
    }
    if let Some(p) = &status.training_dir {
        push("Training data", p);
    }
    if let Some(p) = &status.metrics_dir {
        push("Metrics data", p);
    }
    if rows.is_empty() {
        return String::new();
    }
    let mut s = String::new();
    s.push_str("<section class=\"setup\"><h2>Setup</h2><table>");
    for r in rows {
        s.push_str(&r);
    }
    s.push_str("</table></section>");
    s
}

fn render_empty(title: &str, status: &Status, generated_at: SystemTime) -> String {
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{title_esc}</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>{css}</style>
<script src="https://cdn.jsdelivr.net/npm/chart.js"></script>
</head>
<body>
<header>
  <h1>{title_esc}</h1>
  <div class="cards">
    <div class="card empty"><div class="value">No data yet</div><div class="label">Record something with Hyper+J and try again.</div></div>
  </div>
</header>
<main>{setup_section}</main>
<footer>Generated by mumble-stats at {generated}</footer>
</body>
</html>"#,
        title_esc = html_escape(title),
        css = CSS,
        setup_section = render_setup_section(status),
        generated = iso8601_utc(generated_at),
    )
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn ymd_of(day: DayNum) -> String {
    ymd(system_time_for_day(day))
}

fn opt_one(v: Option<f64>) -> String {
    match v {
        Some(x) => format!("{x:.1}"),
        None => "-".to_string(),
    }
}

fn opt_three(v: Option<f64>) -> String {
    match v {
        Some(x) => format!("{x:.3}"),
        None => "-".to_string(),
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

const CSS: &str = r#"
:root {
  color-scheme: light dark;
  --bg: #f7f7f8;
  --fg: #1a1a1c;
  --muted: #6b6b70;
  --card: #ffffff;
  --border: #e4e4e7;
  --accent: #2563eb;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #0f0f12;
    --fg: #f1f1f4;
    --muted: #a0a0a8;
    --card: #1a1a1f;
    --border: #2a2a30;
    --accent: #60a5fa;
  }
}
* { box-sizing: border-box; }
body {
  margin: 0;
  background: var(--bg);
  color: var(--fg);
  font: 15px/1.45 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Oxygen, Ubuntu, Cantarell, "Helvetica Neue", sans-serif;
}
header {
  padding: 24px 28px 8px;
}
header h1 {
  margin: 0 0 16px;
  font-size: 22px;
  font-weight: 600;
}
.cards {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(160px, 1fr));
  gap: 12px;
  margin-bottom: 16px;
}
.card {
  background: var(--card);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 14px 16px;
}
.card.empty { grid-column: 1 / -1; }
.card .value {
  font-size: 22px;
  font-weight: 600;
  letter-spacing: -0.01em;
}
.card .label {
  color: var(--muted);
  font-size: 12px;
  margin-top: 4px;
  text-transform: uppercase;
  letter-spacing: 0.04em;
}
main {
  padding: 8px 28px 28px;
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(420px, 1fr));
  gap: 20px;
}
section {
  background: var(--card);
  border: 1px solid var(--border);
  border-radius: 10px;
  padding: 16px 18px;
}
section h2 {
  margin: 0 0 12px;
  font-size: 14px;
  font-weight: 600;
  color: var(--muted);
  text-transform: uppercase;
  letter-spacing: 0.06em;
}
section.setup { grid-column: 1 / -1; }
section.setup table {
  width: 100%;
  border-collapse: collapse;
  font-size: 13px;
}
section.setup th,
section.setup td {
  padding: 6px 8px;
  text-align: left;
  border-bottom: 1px solid var(--border);
  vertical-align: top;
}
section.setup th {
  width: 180px;
  font-weight: 500;
  color: var(--muted);
  text-transform: none;
  letter-spacing: 0;
  font-size: 13px;
}
section.setup td {
  font-family: ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace;
}
section.setup tr:last-child th,
section.setup tr:last-child td { border-bottom: none; }
.hint {
  color: var(--muted);
  font-size: 12px;
  margin: 8px 0 0;
}
footer {
  padding: 8px 28px 24px;
  color: var(--muted);
  font-size: 12px;
}
canvas { width: 100% !important; height: 240px !important; }
"#;

const CHART_BOOTSTRAP: &str = r#"
(function () {
  const isDark = window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches;
  const grid = isDark ? 'rgba(255,255,255,0.08)' : 'rgba(0,0,0,0.08)';
  const tick = isDark ? '#a0a0a8' : '#6b6b70';
  const accent = isDark ? '#60a5fa' : '#2563eb';
  Chart.defaults.color = tick;
  Chart.defaults.borderColor = grid;
  Chart.defaults.font.family = '-apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif';
  const baseScales = {
    x: { grid: { color: grid }, ticks: { color: tick, maxRotation: 0, autoSkip: true } },
    y: { grid: { color: grid }, ticks: { color: tick }, beginAtZero: true }
  };
  function line(canvasId, label, data, color) {
    const ctx = document.getElementById(canvasId);
    if (!ctx) return;
    new Chart(ctx, {
      type: 'line',
      data: { labels: DATA.labels, datasets: [{ label, data, borderColor: color, backgroundColor: color + '22', tension: 0.25, spanGaps: true, pointRadius: 2 }] },
      options: { responsive: true, maintainAspectRatio: false, plugins: { legend: { display: false } }, scales: baseScales }
    });
  }
  function bar(canvasId, label, labels, data, color, horizontal) {
    const ctx = document.getElementById(canvasId);
    if (!ctx) return;
    new Chart(ctx, {
      type: 'bar',
      data: { labels, datasets: [{ label, data, backgroundColor: color }] },
      options: { responsive: true, maintainAspectRatio: false, indexAxis: horizontal ? 'y' : 'x', plugins: { legend: { display: false } }, scales: baseScales }
    });
  }
  bar('c-recordings', 'Recordings', DATA.labels, DATA.recordings, accent, false);
  line('c-wpm', 'WPM', DATA.wpm, accent);
  line('c-pause', 'Pause ratio', DATA.pause, accent);
  line('c-filler', 'Filler density', DATA.filler, accent);
  bar('c-apps', 'Recordings', DATA.app_labels, DATA.app_recordings, accent, true);
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn rec(timestamp: &str, words: u64, wpm: Option<f64>, speech: f64, app: &str) -> Record {
        Record {
            timestamp: timestamp.to_string(),
            audio_duration_sec: speech + 1.0,
            speech_duration_sec: speech,
            pause_ratio: 0.2,
            segment_count: 1,
            total_words: words,
            wpm,
            filler_count: 1,
            filler_density: Some(0.1),
            restart_count: 1,
            app_bundle_id: Some(app.to_string()),
            app_name: Some(app.to_string()),
        }
    }

    #[test]
    fn aggregate_basic() {
        // Two days, two apps.
        let since = parse_ymd("2026-05-15").unwrap();
        let until = parse_ymd("2026-05-17").unwrap();

        // 2026-05-15: one record, app A, 100 wpm, 10s speech.
        // 2026-05-16: two records, app B (60s speech, 90 wpm) and app A (10s speech, 180 wpm).
        // Weighted-avg wpm for 2026-05-16: (90*60 + 180*10) / 70 = (5400 + 1800)/70 = 102.857...
        let records = vec![
            rec("2026-05-15T10:00:00Z", 50, Some(100.0), 10.0, "com.app.a"),
            rec("2026-05-16T10:00:00Z", 200, Some(90.0), 60.0, "com.app.b"),
            rec("2026-05-16T11:00:00Z", 30, Some(180.0), 10.0, "com.app.a"),
        ];

        let agg = aggregate(&records, since, until);
        assert_eq!(agg.overall.recordings, 3);
        assert_eq!(agg.overall.total_words, 280);
        // Overall weighted wpm = (100*10 + 90*60 + 180*10) / 80 = (1000+5400+1800)/80 = 102.5
        let avg = agg.overall.avg_wpm.unwrap();
        assert!((avg - 102.5).abs() < 0.001, "got {avg}");

        // Per-day series spans the full window (3 days).
        assert_eq!(agg.per_day.len(), 3);
        let d15 = &agg.per_day[0];
        let d16 = &agg.per_day[1];
        let d17 = &agg.per_day[2];
        assert_eq!(d15.recordings, 1);
        assert_eq!(d16.recordings, 2);
        assert_eq!(d17.recordings, 0);
        let wpm16 = d16.wpm.unwrap();
        assert!(
            (wpm16 - (90.0 * 60.0 + 180.0 * 10.0) / 70.0).abs() < 0.001,
            "got {wpm16}"
        );
        // Day with no recordings has Nones, not 0.
        assert!(d17.wpm.is_none());

        // Per-app: A has 2 recordings, B has 1.
        assert_eq!(agg.per_app.len(), 2);
        assert_eq!(agg.per_app[0].label, "com.app.a");
        assert_eq!(agg.per_app[0].recordings, 2);
        assert_eq!(agg.per_app[1].label, "com.app.b");
        assert_eq!(agg.per_app[1].recordings, 1);
    }

    #[test]
    fn date_range_filters_records_outside_window() {
        let since = parse_ymd("2026-05-15").unwrap();
        let until = parse_ymd("2026-05-15").unwrap();
        let records = vec![
            rec("2026-05-14T10:00:00Z", 10, Some(100.0), 5.0, "x"),
            rec("2026-05-15T10:00:00Z", 20, Some(100.0), 5.0, "x"),
            rec("2026-05-16T10:00:00Z", 30, Some(100.0), 5.0, "x"),
        ];
        let agg = aggregate(&records, since, until);
        assert_eq!(agg.overall.recordings, 1);
        assert_eq!(agg.overall.total_words, 20);
        assert_eq!(agg.per_day.len(), 1);
        assert_eq!(agg.per_day[0].recordings, 1);
    }

    #[test]
    fn malformed_lines_are_skipped_in_load() {
        let dir = std::env::temp_dir().join(format!("mumble-stats-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("2026-05-17.jsonl");
        fs::write(
            &path,
            r#"{"timestamp":"2026-05-17T10:00:00Z","total_words":10,"speech_duration_sec":5.0,"wpm":100.0,"app_bundle_id":"com.app.a","filler_count":0,"restart_count":0,"pause_ratio":0.1,"filler_density":0.0,"segment_count":1,"audio_duration_sec":6.0,"app_name":"App A"}
{not valid json}

{"timestamp":"2026-05-17T11:00:00Z","total_words":20,"speech_duration_sec":10.0,"wpm":120.0,"app_bundle_id":"com.app.a","filler_count":0,"restart_count":0,"pause_ratio":0.1,"filler_density":0.0,"segment_count":1,"audio_duration_sec":11.0,"app_name":"App A"}
"#,
        )
        .unwrap();
        let since = parse_ymd("2026-05-17").unwrap();
        let until = parse_ymd("2026-05-17").unwrap();
        let records = load_records(&dir, since, until).unwrap();
        assert_eq!(records.len(), 2, "two well-formed lines survive");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_records_missing_dir_is_ok() {
        let dir = std::env::temp_dir().join(format!(
            "mumble-stats-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Don't create it.
        let records = load_records(&dir, 0, 100_000).unwrap();
        assert!(records.is_empty());
    }

    #[test]
    fn render_html_with_data_includes_expected_tokens() {
        let since = parse_ymd("2026-05-15").unwrap();
        let until = parse_ymd("2026-05-16").unwrap();
        let records = vec![
            rec("2026-05-15T10:00:00Z", 50, Some(100.0), 10.0, "com.app.a"),
            rec("2026-05-16T10:00:00Z", 200, Some(120.0), 60.0, "com.app.b"),
        ];
        let agg = aggregate(&records, since, until);
        let html = render_html(&agg, UNIX_EPOCH + Duration::from_secs(20_590 * 86_400));
        assert!(!html.is_empty());
        assert!(html.contains("mumble stats"));
        assert!(html.contains("Chart"), "should reference Chart.js");
        assert!(html.contains("cdn.jsdelivr.net/npm/chart.js"));
        assert!(html.contains("Daily activity"));
        assert!(html.contains("com.app.a"));
        // At least one numeric data point inlined.
        assert!(html.contains("100") || html.contains("120"));
        assert!(html.contains("2026-05-15"));
    }

    #[test]
    fn render_html_empty_uses_no_data_variant() {
        let agg = Aggregates {
            since: parse_ymd("2026-05-15").unwrap(),
            until: parse_ymd("2026-05-16").unwrap(),
            ..Default::default()
        };
        let html = render_html(&agg, UNIX_EPOCH);
        assert!(html.contains("No data yet"));
        // No charts rendered for the empty case — no canvas tags.
        assert!(!html.contains("<canvas"));
    }

    #[test]
    fn setup_section_omitted_when_status_default() {
        let s = Status::default();
        assert!(render_setup_section(&s).is_empty());
    }

    #[test]
    fn setup_section_renders_populated_fields_only() {
        let s = Status {
            version: Some("9.9.9".into()),
            llm_endpoint: Some("http://127.0.0.1:8080/v1/chat/completions".into()),
            llm_reachable: Some(true),
            ..Status::default()
        };
        let html = render_setup_section(&s);
        assert!(html.contains("9.9.9"));
        assert!(html.contains("http://127.0.0.1:8080/v1/chat/completions"));
        assert!(html.contains("(reachable)"));
        // Omitted fields don't leak placeholder rows.
        assert!(!html.contains("Polish hotkey"));
        assert!(!html.contains("Assist hotkey"));
    }

    #[test]
    fn setup_section_marks_unreachable_endpoint() {
        let s = Status {
            llm_endpoint: Some("http://127.0.0.1:9999/v1/chat/completions".into()),
            llm_reachable: Some(false),
            ..Status::default()
        };
        let html = render_setup_section(&s);
        assert!(html.contains("(unreachable)"));
    }
}
