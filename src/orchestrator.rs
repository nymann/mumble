use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use anyhow::Result;
use tracing::{debug, info, warn};

use crate::adapters::indicator_audio::{NO_OVERRIDE, SoundOverride};
use crate::adapters::post_mode::Mode;
use crate::config::name_to_index;
use crate::metrics::compute_metrics;
use crate::ports::{
    ActiveContext, ActiveContextProvider, AudioSource, FocusedTextReader, HotkeyEvent,
    HotkeySource, MetricsSink, PostProcessor, ProjectProfile, RecordingIndicator, TextInserter,
    Transcriber,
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
    /// Per-recording sound override, shared with `AudioCueIndicator`.
    /// Populated from `project.start_sound`/`stop_sound` for this press,
    /// then cleared once the cue has fired.
    pub sound_override: Arc<SoundOverride>,
}

/// Effective overrides resolved from a `ProjectProfile` at press time.
/// `None` fields mean "no project override; defer to the global setting".
#[derive(Default)]
struct ResolvedOverrides {
    mode: Option<Mode>,
    start_sound: Option<usize>,
    stop_sound: Option<usize>,
}

fn resolve_overrides(project: Option<&ProjectProfile>) -> ResolvedOverrides {
    let Some(p) = project else {
        return ResolvedOverrides::default();
    };
    let mode = p.mode.as_deref().and_then(|raw| match Mode::parse(raw) {
        Some(m) => Some(m),
        None => {
            debug!(value = %raw, "project mode override unrecognized; using global");
            None
        }
    });
    let start_sound = p.start_sound.as_deref().and_then(|name| match name_to_index(name) {
        Some(i) => Some(i),
        None => {
            debug!(value = %name, "project start_sound unknown; using global");
            None
        }
    });
    let stop_sound = p.stop_sound.as_deref().and_then(|name| match name_to_index(name) {
        Some(i) => Some(i),
        None => {
            debug!(value = %name, "project stop_sound unknown; using global");
            None
        }
    });
    ResolvedOverrides {
        mode,
        start_sound,
        stop_sound,
    }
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

                    // Snapshot the active context up front so a project's
                    // sound override can take effect on the *start* cue. The
                    // alternative — sampling after release — would race the
                    // start cue against the wrong sound config.
                    let mut ctx = self.context.current().unwrap_or_default();
                    let overrides = resolve_overrides(ctx.project.as_ref());
                    ctx.effective_mode = overrides.mode.map(|m| m as u8);
                    self.apply_sound_overrides(&overrides);

                    let recording = match self.audio.start() {
                        Ok(r) => r,
                        Err(err) => {
                            warn!(?err, "failed to start recording");
                            self.sound_override.clear();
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
                            self.sound_override.clear();
                            warn!(?err, "failed to stop recording");
                            continue;
                        }
                    };
                    self.indicator.stop();
                    // Cue is done — clear so a later press outside the project
                    // doesn't inherit this recording's override.
                    self.sound_override.clear();
                    info!(
                        samples = frame.samples.len(),
                        sample_rate = frame.sample_rate,
                        "captured"
                    );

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

    /// Push resolved per-recording sound indices into the shared override.
    /// `None` means "no project override" → leave the slot at `NO_OVERRIDE`
    /// so the indicator falls through to the global `SoundConfig`.
    fn apply_sound_overrides(&self, overrides: &ResolvedOverrides) {
        self.sound_override
            .start_index
            .store(overrides.start_sound.unwrap_or(NO_OVERRIDE), Ordering::Release);
        self.sound_override
            .stop_index
            .store(overrides.stop_sound.unwrap_or(NO_OVERRIDE), Ordering::Release);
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
