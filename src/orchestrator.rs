use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use anyhow::Result;
use tracing::{debug, info, warn};

use crate::adapters::indicator_audio::{NO_OVERRIDE, SoundOverride, play_error};
use crate::adapters::post_mode::Mode;
use crate::config::name_to_index;
use crate::metrics::compute_metrics;
use crate::ports::{
    ActiveContext, ActiveContextProvider, AudioSource, FocusedTextReader, HotkeyEvent,
    HotkeyIntent, HotkeySource, MetricsSink, PostProcessor, ProjectProfile, RecordingIndicator,
    TextInserter, Transcriber,
};
use crate::training_log::TrainingLog;

pub struct Orchestrator {
    pub hotkey: Box<dyn HotkeySource>,
    pub audio: Box<dyn AudioSource>,
    pub transcriber: Box<dyn Transcriber>,
    /// Runs on `HotkeyIntent::Polish` recordings (existing behavior:
    /// direct self-correction or LLM rewrite, picked by `ModePostProcessor`).
    pub post_polish: Box<dyn PostProcessor>,
    /// Runs on `HotkeyIntent::Assist` recordings (treat transcript as a
    /// request, insert the LLM's response). Errors surface to the
    /// orchestrator so we can play a failure cue and skip insertion.
    pub post_assist: Box<dyn PostProcessor>,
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
    /// Parakeet's raw output, before any post-processing.
    raw_transcription: String,
    /// What mumble actually typed at the cursor (post-polish/rewrite).
    inserted_text: String,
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
                HotkeyEvent::Pressed { intent } => {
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
                    info!(?intent, "recording");

                    // Block until released. Ignore any further Pressed events
                    // (key auto-repeat) while recording. If the release
                    // carries a different intent than the press, log and use
                    // the press's intent (the recording was started for it).
                    loop {
                        match events.recv()? {
                            HotkeyEvent::Released { intent: rel_intent } => {
                                if rel_intent != intent {
                                    warn!(
                                        press = ?intent,
                                        release = ?rel_intent,
                                        "release intent mismatch; using press intent"
                                    );
                                }
                                break;
                            }
                            HotkeyEvent::Pressed { .. } => {}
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
                            if intent == HotkeyIntent::Assist {
                                play_error();
                            }
                            continue;
                        }
                    };
                    // Log the raw ASR output before the post-processor
                    // consumes it. Together with the later `inserting` log
                    // this brackets the polish step so diffs are visible.
                    info!(raw = %transcript.text, "transcribed");

                    // Compute metrics before transcript is consumed by the
                    // post-processor. Best-effort; never blocks the path.
                    if let Some(sink) = self.metrics.as_ref()
                        && let Some(m) =
                            compute_metrics(&transcript, &frame, &ctx, SystemTime::now())
                    {
                        sink.record(&m);
                    }

                    // Intent routing: polish keeps existing fail-soft behavior
                    // (warn + skip), assist surfaces failure via an audible
                    // Basso cue so the user knows nothing was inserted.
                    match intent {
                        HotkeyIntent::Polish => {
                            self.handle_polish(transcript, ctx, frame, &mut pending);
                        }
                        HotkeyIntent::Assist => {
                            self.handle_assist(transcript, ctx);
                        }
                    }
                }
                HotkeyEvent::Released { .. } => {
                    // Stray release (e.g., we were already idle). Ignore.
                }
            }
        }
    }

    fn handle_polish(
        &mut self,
        transcript: crate::ports::Transcript,
        ctx: ActiveContext,
        frame: crate::ports::AudioFrame,
        pending: &mut Option<PendingSample>,
    ) {
        // Capture the raw ASR output before post-processing consumes the
        // transcript; we want all three text layers in the training log.
        let raw_transcription = transcript.text.clone();
        let text = match self.post_polish.process(transcript, &ctx) {
            Ok(t) => t,
            Err(err) => {
                warn!(?err, "post-processing failed");
                return;
            }
        };

        if text.trim().is_empty() {
            info!("empty transcript, nothing to insert");
            return;
        }

        info!(text = %text, "inserting");
        if let Err(err) = self.inserter.insert(&text) {
            warn!(?err, "insertion failed");
            return;
        }

        // Snapshot baseline immediately after insertion so any user edit
        // before the next press is detectable as a diff. AX errors are
        // non-fatal — we just won't log.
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
                    *pending = Some(PendingSample {
                        audio_wav_path,
                        raw_transcription,
                        inserted_text: text,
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

    fn handle_assist(&mut self, transcript: crate::ports::Transcript, ctx: ActiveContext) {
        let text = match self.post_assist.process(transcript, &ctx) {
            Ok(t) => t,
            Err(err) => {
                warn!(?err, "assist failed");
                play_error();
                return;
            }
        };

        if text.trim().is_empty() {
            warn!("assist returned empty response");
            play_error();
            return;
        }

        info!(text = %text, "inserting (assist)");
        if let Err(err) = self.inserter.insert(&text) {
            warn!(?err, "insertion failed");
            play_error();
        }
        // Intentionally no baseline snapshot / training log: assistant
        // output isn't a transcript-correction pair, so the diff metric
        // would be meaningless.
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
        // If AX gave us nothing now, fall back to whatever we inserted so
        // we still log something useful (final_text == inserted_text).
        let final_text = match (&current, &p.baseline_text) {
            (Some(cur), _) => cur.clone(),
            (None, _) => p.inserted_text.clone(),
        };
        if let Some(log) = self.training.as_ref()
            && let Err(err) = log.append(
                p.timestamp,
                &p.audio_wav_path,
                &p.raw_transcription,
                &p.inserted_text,
                &final_text,
                &p.context,
            )
        {
            warn!(?err, "training log append failed");
        }
    }
}
