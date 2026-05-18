use std::path::PathBuf;
use std::time::SystemTime;

use anyhow::Result;
use tracing::{info, warn};

use crate::metrics::compute_metrics;
use crate::ports::{
    ActiveContext, ActiveContextProvider, AudioSource, FocusedTextReader, HotkeyEvent,
    HotkeySource, MetricsSink, PostProcessor, RecordingIndicator, TextInserter, Transcriber,
};
use crate::training_log::TrainingLog;

pub struct Orchestrator {
    pub hotkey: Box<dyn HotkeySource>,
    pub audio: Box<dyn AudioSource>,
    pub transcriber: Box<dyn Transcriber>,
    pub post: Box<dyn PostProcessor>,
    pub context: Box<dyn ActiveContextProvider>,
    pub inserter: Box<dyn TextInserter>,
    pub indicator: Box<dyn RecordingIndicator>,
    pub text_reader: Box<dyn FocusedTextReader>,
    pub training: Option<TrainingLog>,
    pub metrics: Option<Box<dyn MetricsSink>>,
}

/// Carry-over between the press that produced a transcript and the
/// next press, which is when we sample the field again to capture any
/// user-applied correction.
struct PendingSample {
    audio_wav_path: PathBuf,
    transcription: String,
    baseline_text: Option<String>,
    context: ActiveContext,
    timestamp: SystemTime,
}

impl Orchestrator {
    pub fn run(mut self) -> Result<()> {
        let events = self.hotkey.events();
        info!("mumble: waiting for hotkey");

        let mut pending: Option<PendingSample> = None;

        loop {
            match events.recv()? {
                HotkeyEvent::Pressed => {
                    // Finalize any prior sample now that the user has moved on
                    // to the next recording. Whatever's in the focused field
                    // is their final answer.
                    if let Some(p) = pending.take() {
                        self.finalize_sample(p);
                    }

                    let recording = match self.audio.start() {
                        Ok(r) => r,
                        Err(err) => {
                            warn!(?err, "failed to start recording");
                            continue;
                        }
                    };
                    self.indicator.start();
                    info!("recording");

                    // Block until released. Ignore any further Pressed events
                    // (key auto-repeat) while recording.
                    loop {
                        match events.recv()? {
                            HotkeyEvent::Released => break,
                            HotkeyEvent::Pressed => {}
                        }
                    }

                    let frame = match recording.stop() {
                        Ok(f) => f,
                        Err(err) => {
                            self.indicator.stop();
                            warn!(?err, "failed to stop recording");
                            continue;
                        }
                    };
                    self.indicator.stop();
                    info!(
                        samples = frame.samples.len(),
                        sample_rate = frame.sample_rate,
                        "captured"
                    );

                    let ctx = self.context.current().unwrap_or_default();
                    info!(?ctx.bundle_id, ?ctx.app_name, "active context");

                    let transcript = match self.transcriber.transcribe(&frame) {
                        Ok(t) => t,
                        Err(err) => {
                            warn!(?err, "transcription failed");
                            continue;
                        }
                    };

                    // Compute metrics before transcript is consumed by the
                    // post-processor. Best-effort; never blocks the path.
                    if let Some(sink) = self.metrics.as_ref()
                        && let Some(m) =
                            compute_metrics(&transcript, &frame, &ctx, SystemTime::now())
                    {
                        sink.record(&m);
                    }

                    let text = match self.post.process(transcript, &ctx) {
                        Ok(t) => t,
                        Err(err) => {
                            warn!(?err, "post-processing failed");
                            continue;
                        }
                    };

                    if text.trim().is_empty() {
                        info!("empty transcript, nothing to insert");
                        continue;
                    }

                    info!(text = %text, "inserting");
                    if let Err(err) = self.inserter.insert(&text) {
                        warn!(?err, "insertion failed");
                        continue;
                    }

                    // Snapshot baseline immediately after insertion so any
                    // user edit before the next press is detectable as a
                    // diff. AX errors are non-fatal — we just won't log.
                    let timestamp = SystemTime::now();
                    let baseline_text = match self.text_reader.read() {
                        Ok(v) => v,
                        Err(err) => {
                            warn!(?err, "ax read failed");
                            None
                        }
                    };

                    if let Some(log) = self.training.as_ref() {
                        match log.save_audio(timestamp, &frame) {
                            Ok(audio_wav_path) => {
                                pending = Some(PendingSample {
                                    audio_wav_path,
                                    transcription: text,
                                    baseline_text,
                                    context: ctx,
                                    timestamp,
                                });
                            }
                            Err(err) => {
                                warn!(?err, "training audio save failed");
                            }
                        }
                    }
                }
                HotkeyEvent::Released => {
                    // Stray release (e.g., we were already idle). Ignore.
                }
            }
        }
    }

    fn finalize_sample(&self, p: PendingSample) {
        let current = self.text_reader.read().ok().flatten();
        // If AX gave us nothing now, fall back to the baseline so we
        // still log something useful (final_text == transcription).
        let final_text = match (&current, &p.baseline_text) {
            (Some(cur), _) => cur.clone(),
            (None, _) => p.transcription.clone(),
        };
        if let Some(log) = self.training.as_ref()
            && let Err(err) = log.append(
                p.timestamp,
                &p.audio_wav_path,
                &p.transcription,
                &final_text,
                &p.context,
            )
        {
            warn!(?err, "training log append failed");
        }
    }
}
