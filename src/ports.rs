use std::path::PathBuf;
use std::time::SystemTime;

use anyhow::Result;
use crossbeam_channel::Receiver;
use serde::Deserialize;

/// Mono audio buffer at a known sample rate.
pub struct AudioFrame {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

#[derive(Default)]
pub struct Transcript {
    pub text: String,
    // Per-segment timestamps from the transcriber. Consumed by the
    // metrics sink (pause ratio, fillers, restarts).
    pub segments: Vec<Segment>,
}

pub struct Segment {
    pub text: String,
    pub start_sec: f32,
    pub end_sec: f32,
}

/// Per-recording speech-quality metrics derived from the transcript +
/// audio. Persisted by `MetricsSink` for offline review / self-training.
pub struct Metrics {
    pub timestamp: SystemTime,
    pub audio_duration_sec: f32,
    pub speech_duration_sec: f32,
    pub pause_ratio: f32,
    pub segment_count: usize,
    pub total_words: usize,
    pub wpm: Option<f32>,
    pub filler_count: usize,
    pub filler_density: Option<f32>,
    pub restart_count: usize,
    pub app_bundle_id: Option<String>,
    pub app_name: Option<String>,
}

/// Best-effort sink for per-recording metrics. `record` must not block
/// the orchestrator hot path — adapters swallow IO errors internally
/// and just warn.
pub trait MetricsSink: Send {
    fn record(&self, m: &Metrics);
}

#[derive(Default, Clone)]
pub struct ActiveContext {
    pub bundle_id: Option<String>,
    pub app_name: Option<String>,
    /// Per-project profile loaded from `.mumble.toml` at or above the
    /// frontmost app's working directory. `None` when no working dir is
    /// resolvable or no profile is found.
    pub project: Option<ProjectProfile>,
    /// Resolved mode for this recording. The orchestrator computes this
    /// before calling the post-processor: project override (if valid) wins,
    /// otherwise the global menu toggle applies. `None` means "no override
    /// resolved — fall back to whatever the consumer's default source is"
    /// (kept stringly/u8-y here so the `Mode` enum doesn't leak into ports).
    pub effective_mode: Option<u8>,
}

/// Parsed `.mumble.toml`. `root` is the directory containing the file;
/// everything else maps 1:1 to the file. Fields are intentionally
/// optional/empty so a stub `.mumble.toml` is still valid.
///
/// Downstream features (rewrite adapter, post-correction vocab biasing)
/// will consume these later; for now they're only parsed and carried.
#[allow(dead_code)]
#[derive(Default, Clone, Debug, Deserialize)]
pub struct ProjectProfile {
    #[serde(skip)]
    pub root: PathBuf,
    pub name: Option<String>,
    #[serde(default)]
    pub vocabulary: Vec<String>,
    pub rewrite_hint: Option<String>,
    /// `"direct"` or `"rewrite"`. Held stringly to avoid pulling the
    /// post-processor's `Mode` enum into the port layer; resolved (and
    /// validated) at the orchestrator boundary.
    pub mode: Option<String>,
    /// Sound name from `SOUNDS`; resolved to an index at the orchestrator
    /// boundary. Unknown names silently fall back to the global toggle.
    pub start_sound: Option<String>,
    pub stop_sound: Option<String>,
}

/// What the user is asking mumble to do for this recording. Carried on
/// every hotkey event so the orchestrator can route the transcript to
/// the right post-processor (polish vs. assist).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyIntent {
    /// Existing behavior: SelfCorrection (direct) or LLM rewrite of the
    /// dictated text, then insert.
    Polish,
    /// New: treat the dictation as a request the LLM should fulfill;
    /// insert the LLM's response.
    Assist,
}

#[derive(Debug, Clone, Copy)]
pub enum HotkeyEvent {
    Pressed { intent: HotkeyIntent },
    Released { intent: HotkeyIntent },
}

/// Push-to-talk hotkey source. Implementations spawn whatever
/// background machinery they need and expose events as a channel.
///
/// The orchestrator runs on a single worker thread (so the main thread
/// can host the menu-bar run loop), which is why these traits are
/// `Send`. Adapters that need their own threads (e.g. rdev) still
/// spawn them internally and communicate via channels.
pub trait HotkeySource: Send {
    fn events(&self) -> Receiver<HotkeyEvent>;
}

/// Microphone capture. `start` returns a handle that, when stopped,
/// yields the accumulated samples.
pub trait AudioSource: Send {
    fn start(&self) -> Result<Box<dyn Recording>>;
}

pub trait Recording {
    fn stop(self: Box<Self>) -> Result<AudioFrame>;
}

/// Speech-to-text. Implementations are expected to handle resampling
/// to whatever rate their model wants.
pub trait Transcriber: Send {
    fn transcribe(&mut self, audio: &AudioFrame) -> Result<Transcript>;
}

/// Post-processing hook. V1 ships a no-op adapter; future adapters
/// will handle "scratch that" cleanup, project-vocab fixups, and
/// prompt rewriting using `ctx`.
pub trait PostProcessor: Send {
    fn process(&mut self, transcript: Transcript, ctx: &ActiveContext) -> Result<String>;
}

/// Active foreground app / window. Used to choose which post-processor
/// profile to apply later. V1 just logs it.
pub trait ActiveContextProvider: Send {
    fn current(&self) -> Result<ActiveContext>;
}

/// Inserts text at the current cursor in the focused window.
/// Must not use the clipboard.
pub trait TextInserter: Send {
    fn insert(&mut self, text: &str) -> Result<()>;
}

/// Visual/audio feedback while recording. `start` fires when capture
/// begins, `stop` when it ends. Implementations must be cheap and
/// non-blocking — they are called from the hot path of the orchestrator.
pub trait RecordingIndicator: Send {
    fn start(&self);
    fn stop(&self);
}

/// Reads the value of the currently focused text element via macOS
/// Accessibility. `Ok(None)` means no text element is focused or the
/// app doesn't expose its value via AX. Used to capture user-applied
/// corrections to inserted text as fine-tuning samples.
pub trait FocusedTextReader: Send {
    fn read(&self) -> Result<Option<String>>;
}
