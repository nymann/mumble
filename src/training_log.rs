use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use hound::{SampleFormat, WavSpec, WavWriter};
use serde_json::json;

use crate::ports::{ActiveContext, AudioFrame};

/// Writes per-recording samples (audio + JSONL line) under
/// `~/Library/Application Support/mumble/training/`. Used to build a
/// fine-tuning dataset from real user corrections.
pub struct TrainingLog {
    root: PathBuf,
}

impl TrainingLog {
    /// Returns `Ok(None)` if we can't resolve a writable root (no
    /// `$HOME`); in that case the orchestrator skips logging silently.
    pub fn new() -> Result<Option<Self>> {
        let Ok(home) = std::env::var("HOME") else {
            return Ok(None);
        };
        let root = PathBuf::from(home)
            .join("Library/Application Support/mumble/training");
        fs::create_dir_all(&root)
            .with_context(|| format!("create training dir {}", root.display()))?;
        Ok(Some(Self { root }))
    }

    /// Persist the captured audio to a WAV next to today's JSONL.
    /// Returned path is what the JSONL `audio` field will reference.
    pub fn save_audio(&self, ts: SystemTime, frame: &AudioFrame) -> Result<PathBuf> {
        let filename = format!("{}.wav", compact_timestamp(ts));
        let path = self.root.join(&filename);
        write_wav(&path, frame).with_context(|| format!("write wav {}", path.display()))?;
        Ok(path)
    }

    pub fn append(
        &self,
        ts: SystemTime,
        audio_path: &Path,
        transcription: &str,
        final_text: &str,
        ctx: &ActiveContext,
    ) -> Result<()> {
        let date = ymd(ts);
        let jsonl = self.root.join(format!("{date}.jsonl"));
        let line = json!({
            "timestamp": iso8601_utc(ts),
            "audio": audio_path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
            "transcription": transcription,
            "final_text": final_text,
            "app_bundle_id": ctx.bundle_id,
            "app_name": ctx.app_name,
        });
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&jsonl)
            .with_context(|| format!("open {}", jsonl.display()))?;
        writeln!(f, "{line}").with_context(|| format!("append to {}", jsonl.display()))?;
        Ok(())
    }
}

fn write_wav(path: &Path, frame: &AudioFrame) -> Result<()> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: frame.sample_rate,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut w = WavWriter::create(path, spec)?;
    for &s in &frame.samples {
        // cpal yields f32 in [-1, 1]; saturate to be safe.
        let clamped = s.clamp(-1.0, 1.0);
        let sample = (clamped * i16::MAX as f32) as i16;
        w.write_sample(sample)?;
    }
    w.finalize()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tiny custom date formatting. We only need YYYY-MM-DD, YYYYMMDDTHHMMSS,
// and an ISO-8601 UTC string — not worth a chrono/time dependency.
// ---------------------------------------------------------------------------

fn compact_timestamp(ts: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = ymd_hms(ts);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}")
}

fn iso8601_utc(ts: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = ymd_hms(ts);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn ymd(ts: SystemTime) -> String {
    let (y, mo, d, _, _, _) = ymd_hms(ts);
    format!("{y:04}-{mo:02}-{d:02}")
}

/// Convert a `SystemTime` into UTC Y/M/D h/m/s using the standard
/// civil-from-days algorithm (Howard Hinnant).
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

    // Shift so that the era begins on 0000-03-01.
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
