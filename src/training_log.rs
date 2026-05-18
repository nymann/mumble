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

    /// Append one JSONL line capturing the three text layers of a press:
    ///
    /// - `raw_transcription`: Parakeet's output, before any post-processing.
    /// - `inserted_text`: what mumble actually typed (after polish/rewrite/
    ///   self-correction).
    /// - `final_text`: the focused field's contents on the next press, i.e.
    ///   after any manual user edits captured via AX. Falls back to
    ///   `inserted_text` when AX yields nothing.
    ///
    /// Together they let the dataset attribute every diff to the right
    /// stage of the pipeline (ASR vs. post-processor vs. human).
    pub fn append(
        &self,
        ts: SystemTime,
        audio_path: &Path,
        raw_transcription: &str,
        inserted_text: &str,
        final_text: &str,
        ctx: &ActiveContext,
    ) -> Result<()> {
        let date = ymd(ts);
        let jsonl = self.root.join(format!("{date}.jsonl"));
        let line = json!({
            "timestamp": iso8601_utc(ts),
            "audio": audio_path.file_name().and_then(|s| s.to_str()).unwrap_or(""),
            "raw_transcription": raw_transcription,
            "inserted_text": inserted_text,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, UNIX_EPOCH};

    /// 2026-05-17 00:00:00 UTC. Matches the date helper's known case.
    fn fixed_time() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(20590 * 86_400)
    }

    fn tempdir() -> PathBuf {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = base.join(format!("mumble-training-test-{pid}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn append_writes_three_text_layers_with_serde_keys() {
        let root = tempdir();
        let log = TrainingLog { root: root.clone() };
        let audio_path = root.join("rec.wav");
        let ctx = ActiveContext {
            bundle_id: Some("com.example.app".into()),
            app_name: Some("Example".into()),
            ..ActiveContext::default()
        };

        log.append(
            fixed_time(),
            &audio_path,
            "hello scratch that hi world",
            "hi world",
            "Hi, world!",
            &ctx,
        )
        .unwrap();

        let jsonl = root.join("2026-05-17.jsonl");
        let body = fs::read_to_string(&jsonl).unwrap();
        let line = body.lines().next().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(parsed["raw_transcription"], "hello scratch that hi world");
        assert_eq!(parsed["inserted_text"], "hi world");
        assert_eq!(parsed["final_text"], "Hi, world!");
        assert_eq!(parsed["audio"], "rec.wav");
        assert_eq!(parsed["app_bundle_id"], "com.example.app");
        assert_eq!(parsed["app_name"], "Example");
        // Old key must no longer appear; the dataset depends on the rename.
        assert!(parsed.get("transcription").is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn append_is_jsonl_one_line_per_call() {
        let root = tempdir();
        let log = TrainingLog { root: root.clone() };
        let audio_path = root.join("a.wav");
        let ctx = ActiveContext::default();

        log.append(fixed_time(), &audio_path, "raw1", "ins1", "fin1", &ctx).unwrap();
        log.append(fixed_time(), &audio_path, "raw2", "ins2", "fin2", &ctx).unwrap();

        let jsonl = root.join("2026-05-17.jsonl");
        let body = fs::read_to_string(&jsonl).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2);
        let p1: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        let p2: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(p1["raw_transcription"], "raw1");
        assert_eq!(p2["raw_transcription"], "raw2");

        let _ = fs::remove_dir_all(&root);
    }
}
