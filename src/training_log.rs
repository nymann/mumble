use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use hound::{SampleFormat, WavSpec, WavWriter};
use serde_json::json;

use crate::date_util::{compact_timestamp, iso8601_utc, ymd};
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

// Date/time formatting lives in `crate::date_util` so other adapters
// (e.g. the assistant post-processor) can reuse the same UTC-only,
// chrono-free helpers.
