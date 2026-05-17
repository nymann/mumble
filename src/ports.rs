use anyhow::Result;
use crossbeam_channel::Receiver;

/// Mono audio buffer at a known sample rate.
pub struct AudioFrame {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

#[derive(Default)]
pub struct Transcript {
    pub text: String,
    // Per-segment timestamps from the transcriber. Carried through the
    // ports so a future metrics adapter (pause ratio, fillers) can
    // consume them. Intentionally unused in V1.
    #[allow(dead_code)]
    pub segments: Vec<Segment>,
}

#[allow(dead_code)]
pub struct Segment {
    pub text: String,
    pub start_sec: f32,
    pub end_sec: f32,
}

#[derive(Default, Clone)]
pub struct ActiveContext {
    pub bundle_id: Option<String>,
    pub app_name: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub enum HotkeyEvent {
    Pressed,
    Released,
}

/// Push-to-talk hotkey source. Implementations spawn whatever
/// background machinery they need and expose events as a channel.
///
/// None of these port traits require `Send`: the orchestrator drives
/// every adapter from a single thread. Adapters that need their own
/// threads (e.g. rdev) spawn them internally and communicate via
/// channels.
pub trait HotkeySource {
    fn events(&self) -> Receiver<HotkeyEvent>;
}

/// Microphone capture. `start` returns a handle that, when stopped,
/// yields the accumulated samples.
pub trait AudioSource {
    fn start(&self) -> Result<Box<dyn Recording>>;
}

pub trait Recording {
    fn stop(self: Box<Self>) -> Result<AudioFrame>;
}

/// Speech-to-text. Implementations are expected to handle resampling
/// to whatever rate their model wants.
pub trait Transcriber {
    fn transcribe(&mut self, audio: &AudioFrame) -> Result<Transcript>;
}

/// Post-processing hook. V1 ships a no-op adapter; future adapters
/// will handle "scratch that" cleanup, project-vocab fixups, and
/// prompt rewriting using `ctx`.
pub trait PostProcessor {
    fn process(&mut self, transcript: Transcript, ctx: &ActiveContext) -> Result<String>;
}

/// Active foreground app / window. Used to choose which post-processor
/// profile to apply later. V1 just logs it.
pub trait ActiveContextProvider {
    fn current(&self) -> Result<ActiveContext>;
}

/// Inserts text at the current cursor in the focused window.
/// Must not use the clipboard.
pub trait TextInserter {
    fn insert(&mut self, text: &str) -> Result<()>;
}
