use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde_json::json;
use tracing::warn;

use crate::ports::{Metrics, MetricsSink};

/// Writes one JSON line per recording to
/// `~/Library/Application Support/mumble/metrics/{YYYY-MM-DD}.jsonl`.
/// All IO is best-effort; failures warn and are dropped.
pub struct JsonlMetricsSink {
    root: PathBuf,
}

impl JsonlMetricsSink {
    /// `Ok(None)` when `$HOME` isn't set — caller treats that as
    /// metrics-disabled and passes `None` to the orchestrator.
    pub fn new() -> Result<Option<Self>> {
        let Ok(home) = std::env::var("HOME") else {
            return Ok(None);
        };
        let root = PathBuf::from(home).join("Library/Application Support/mumble/metrics");
        fs::create_dir_all(&root)
            .with_context(|| format!("create metrics dir {}", root.display()))?;
        Ok(Some(Self { root }))
    }

    fn write_line(&self, m: &Metrics) -> Result<()> {
        let date = ymd(m.timestamp);
        let jsonl = self.root.join(format!("{date}.jsonl"));
        let line = json!({
            "timestamp": iso8601_utc(m.timestamp),
            "audio_duration_sec": m.audio_duration_sec,
            "speech_duration_sec": m.speech_duration_sec,
            "pause_ratio": m.pause_ratio,
            "segment_count": m.segment_count,
            "total_words": m.total_words,
            "wpm": m.wpm,
            "filler_count": m.filler_count,
            "filler_density": m.filler_density,
            "restart_count": m.restart_count,
            "app_bundle_id": m.app_bundle_id,
            "app_name": m.app_name,
        });
        let serialized = serde_json::to_string(&line).context("serialize metrics line")?;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&jsonl)
            .with_context(|| format!("open {}", jsonl.display()))?;
        writeln!(f, "{serialized}").with_context(|| format!("append to {}", jsonl.display()))?;
        Ok(())
    }
}

impl MetricsSink for JsonlMetricsSink {
    fn record(&self, m: &Metrics) {
        if let Err(err) = self.write_line(m) {
            warn!(?err, "metrics write failed");
        }
    }
}

// ---------------------------------------------------------------------------
// Tiny custom date formatting. Mirrors training_log to avoid pulling in
// chrono/time for two format strings.
// ---------------------------------------------------------------------------

fn iso8601_utc(ts: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = ymd_hms(ts);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn ymd(ts: SystemTime) -> String {
    let (y, mo, d, _, _, _) = ymd_hms(ts);
    format!("{y:04}-{mo:02}-{d:02}")
}

fn ymd_hms(ts: SystemTime) -> (i32, u32, u32, u32, u32, u32) {
    let secs = ts
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400) as u32;
    let h = tod / 3600;
    let mi = (tod % 3600) / 60;
    let s = tod % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    (y as i32, mo, d, h, mi, s)
}
