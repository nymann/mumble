mod adapters;
mod config;
mod date_util;
mod metrics;
mod orchestrator;
mod ports;
mod tools;
mod training_log;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::thread;

use anyhow::{Context, Result};
use global_hotkey::hotkey::{Code, Modifiers};
use tracing::error;
use tracing_subscriber::EnvFilter;

use crate::adapters::{
    audio_cpal::CpalDefaultMic,
    hotkey_fifo::FifoHotkey,
    hotkey_global::GlobalHotkey,
    indicator_audio::{AudioCueIndicator, SoundConfig, SoundOverride},
    indicator_composite::CompositeIndicator,
    insert_enigo::EnigoTyper,
    metrics_composite::CompositeMetricsSink,
    metrics_jsonl::JsonlMetricsSink,
    metrics_prometheus::PrometheusMetricsSink,
    post_assist::AssistantPostProcessor,
    post_correction::SelfCorrectionPostProcessor,
    post_mode::{Mode, ModePostProcessor, SharedMode, shared_mode},
    post_rewrite_anthropic::AnthropicRewriteProcessor,
    post_rewrite_local::LocalRewriteProcessor,
    transcribe_parakeet::ParakeetTranscriber,
};
use crate::ports::{HotkeyIntent, PostProcessor};
use global_hotkey::hotkey::HotKey;
use crate::config::Config;
use crate::orchestrator::Orchestrator;
use crate::ports::{
    ActiveContextProvider, FocusedTextReader, HotkeySource, MetricsSink, RecordingIndicator,
};
use crate::training_log::TrainingLog;

/// Polish-mode push-to-talk key: Hyper (⌃⌥⇧⌘, emitted by the CAPS helper
/// when Caps Lock is held) + J. Registered via Carbon's
/// `RegisterEventHotKey`.
///
/// Q used to be the trigger but conflicts with macOS's `⌃⌘Q` "Lock
/// Screen" Symbolic Hotkey: those are dispatched before Carbon
/// hotkeys, so any ⌃⌘ chord containing Q locks the screen. `⌃⌘J`
/// isn't a system shortcut, so `Hyper+J` reaches us cleanly.
const TRIGGER_KEY: Code = Code::KeyJ;

/// Assistant-mode push-to-talk key: Hyper + K. Picked because (a) it sits
/// right next to J on QWERTY so the two motions feel related, and (b)
/// `⌃⌘K` is not a system Symbolic Hotkey, so the chord reaches Carbon
/// cleanly the same way `Hyper+J` does.
const ASSIST_KEY: Code = Code::KeyK;

/// Reuse the Parakeet V3 bundle that `handy` already downloaded.
/// Override with `MUMBLE_MODEL_DIR` if you want a different copy.
const HANDY_PARAKEET_V3_REL: &str =
    "Library/Application Support/com.pais.handy/models/parakeet-tdt-0.6b-v3-int8";

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let model_dir = resolve_model_dir()?;

    // Shared recording-state flag: the orchestrator flips it, the menu
    // bar polls it.
    let recording_state = Arc::new(AtomicBool::new(false));
    // Shared sound selection: the orchestrator reads it (for cues), the
    // menu writes it (when the user picks a different sound). Seeded
    // from the persisted on-disk config, falling back to defaults.
    let persisted = Config::load();
    let defaults = SoundConfig::default();
    let start_idx = Config::resolve_index(
        &persisted.start_sound,
        defaults.start_index.load(std::sync::atomic::Ordering::Relaxed),
    );
    let stop_idx = Config::resolve_index(
        &persisted.stop_sound,
        defaults.stop_index.load(std::sync::atomic::Ordering::Relaxed),
    );
    let sound_config = Arc::new(SoundConfig {
        start_index: AtomicUsize::new(start_idx),
        stop_index: AtomicUsize::new(stop_idx),
    });
    // Shared post-processing mode: the orchestrator reads it (every press),
    // the menu writes it (when the user toggles Rewrite mode).
    let mode = shared_mode(initial_mode());

    // Shared per-recording sound override: the orchestrator sets it from
    // the active project profile just before each cue, and clears it after.
    // The indicator reads it first and falls back to `sound_config` when
    // unset, so menu picks remain the default outside any project.
    let sound_override = Arc::new(SoundOverride::default());

    let training = match TrainingLog::new() {
        Ok(t) => t,
        Err(err) => {
            tracing::warn!(?err, "training log disabled");
            None
        }
    };

    let metrics = build_metrics_sink();

    let post_polish = ModePostProcessor::new(
        mode.clone(),
        Box::new(SelfCorrectionPostProcessor),
        build_rewrite_backend(),
    );
    // Assistant mode shares the same local mlx_lm.server backend as the
    // rewrite path (same model, same env knobs) — only the prompt and
    // failure semantics differ.
    let post_assist = AssistantPostProcessor::new(build_tool_registry());

    let orch = Orchestrator {
        hotkey: build_hotkey()?,
        audio: Box::new(CpalDefaultMic::new()?),
        transcriber: Box::new(ParakeetTranscriber::load(model_dir)?),
        post_polish: Box::new(post_polish),
        post_assist: Box::new(post_assist),
        context: active_context_provider(),
        inserter: Box::new(EnigoTyper::new()?),
        indicator: build_indicator(
            recording_state.clone(),
            sound_config.clone(),
            sound_override.clone(),
        ),
        text_reader: focused_text_reader(),
        training,
        metrics,
        sound_override,
    };

    // The orchestrator runs on a worker thread so the main thread is
    // free for AppKit's run loop (required for the menu-bar status item).
    thread::Builder::new()
        .name("mumble-orchestrator".into())
        .spawn(move || {
            if let Err(err) = orch.run() {
                error!(?err, "orchestrator exited");
                std::process::exit(1);
            }
        })?;

    run_main_event_loop(recording_state, sound_config, mode)
}

/// Compose the metrics sinks (JSONL + Prometheus). Each is best-effort:
/// failures warn and are dropped from the composite; if both fail the
/// orchestrator gets `None` and metrics are disabled, same as before.
fn build_metrics_sink() -> Option<Box<dyn MetricsSink>> {
    let mut sinks: Vec<Box<dyn MetricsSink>> = Vec::new();
    match JsonlMetricsSink::new() {
        Ok(Some(s)) => sinks.push(Box::new(s)),
        Ok(None) => {}
        Err(err) => tracing::warn!(?err, "jsonl metrics sink disabled"),
    }
    match PrometheusMetricsSink::new() {
        Ok(s) => sinks.push(Box::new(s)),
        Err(err) => tracing::warn!(?err, "prometheus metrics sink disabled"),
    }
    if sinks.is_empty() {
        return None;
    }
    Some(Box::new(CompositeMetricsSink::new(sinks)))
}

/// Assemble the tool registry handed to the assistant adapter. The
/// macOS-only `GetClipboard` is registered conditionally so the binary
/// doesn't expose a tool it can't fulfill on other platforms.
fn build_tool_registry() -> Arc<crate::tools::ToolRegistry> {
    use crate::tools::{Tool, ToolRegistry, clock, read_file, weather, web_fetch};
    let mut tools: Vec<Box<dyn Tool>> = vec![
        Box::new(weather::GetWeather::new()),
        Box::new(clock::CurrentTime::new()),
        Box::new(web_fetch::WebFetch::new()),
        Box::new(read_file::ReadFile::new()),
    ];
    #[cfg(target_os = "macos")]
    {
        use crate::tools::{calendar_today, clipboard, mdfind, open_url};
        tools.push(Box::new(clipboard::GetClipboard::new()));
        tools.push(Box::new(open_url::OpenUrl::new()));
        tools.push(Box::new(mdfind::MdFind::new()));
        tools.push(Box::new(calendar_today::CalendarToday::new()));
    }
    Arc::new(ToolRegistry::new(tools))
}

/// Rewrite-mode backend choice. Resolved from `MUMBLE_REWRITE_BACKEND`
/// before construction so the selection itself is unit-testable without
/// instantiating real adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RewriteBackend {
    Local,
    Anthropic,
}

/// Parse a raw `MUMBLE_REWRITE_BACKEND` value. `None` means "use the
/// default" (local). Caller decides whether to warn on the invalid case.
fn parse_rewrite_backend(raw: Option<&str>) -> (RewriteBackend, bool) {
    let normalized = raw
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match normalized.as_str() {
        "" | "local" => (RewriteBackend::Local, false),
        "anthropic" => (RewriteBackend::Anthropic, false),
        _ => (RewriteBackend::Local, true),
    }
}

/// Pick the rewrite-mode backend at startup. Defaults to the local
/// `mlx_lm.server` adapter; `MUMBLE_REWRITE_BACKEND=anthropic` opts into
/// the cloud adapter. Unknown values warn and fall back to local — the
/// local backend is itself fail-soft, so a typo can't break dictation.
fn build_rewrite_backend() -> Box<dyn PostProcessor> {
    let raw = std::env::var("MUMBLE_REWRITE_BACKEND").ok();
    let (backend, invalid) = parse_rewrite_backend(raw.as_deref());
    if invalid {
        tracing::warn!(
            value = raw.as_deref().unwrap_or(""),
            "invalid MUMBLE_REWRITE_BACKEND, falling back to local"
        );
    }
    match backend {
        RewriteBackend::Local => Box::new(LocalRewriteProcessor::new()),
        RewriteBackend::Anthropic => Box::new(AnthropicRewriteProcessor::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_backend_defaults_to_local() {
        assert_eq!(parse_rewrite_backend(None), (RewriteBackend::Local, false));
        assert_eq!(parse_rewrite_backend(Some("")), (RewriteBackend::Local, false));
    }

    #[test]
    fn rewrite_backend_parses_known_values_case_insensitive() {
        assert_eq!(parse_rewrite_backend(Some("local")), (RewriteBackend::Local, false));
        assert_eq!(parse_rewrite_backend(Some("LOCAL")), (RewriteBackend::Local, false));
        assert_eq!(
            parse_rewrite_backend(Some("anthropic")),
            (RewriteBackend::Anthropic, false)
        );
        assert_eq!(
            parse_rewrite_backend(Some("  Anthropic  ")),
            (RewriteBackend::Anthropic, false)
        );
    }

    #[test]
    fn rewrite_backend_invalid_falls_back_to_local_with_warn_flag() {
        let (backend, invalid) = parse_rewrite_backend(Some("bogus"));
        assert_eq!(backend, RewriteBackend::Local);
        assert!(invalid);
    }
}

/// Seed the runtime mode from `MUMBLE_MODE`. Unknown values warn and
/// fall back to `Direct` so the user is never surprised by silent typos.
fn initial_mode() -> Mode {
    match std::env::var("MUMBLE_MODE") {
        Ok(raw) => match Mode::parse(&raw) {
            Some(m) => m,
            None => {
                tracing::warn!(value = %raw, "invalid MUMBLE_MODE, falling back to direct");
                Mode::Direct
            }
        },
        Err(_) => Mode::Direct,
    }
}

fn build_hotkey() -> Result<Box<dyn HotkeySource>> {
    if let Ok(path) = std::env::var("MUMBLE_FIFO") {
        return Ok(Box::new(FifoHotkey::new(path)?));
    }
    let mods = Modifiers::CONTROL | Modifiers::SHIFT | Modifiers::ALT | Modifiers::META;
    // Two chords on one source so the orchestrator sees a single
    // intent-tagged event stream.
    let bindings = vec![
        (HotKey::new(Some(mods), TRIGGER_KEY), HotkeyIntent::Polish),
        (HotKey::new(Some(mods), ASSIST_KEY), HotkeyIntent::Assist),
    ];
    Ok(Box::new(GlobalHotkey::new(bindings)?))
}

#[cfg(target_os = "macos")]
fn build_indicator(
    state: Arc<AtomicBool>,
    sound_config: Arc<SoundConfig>,
    sound_override: Arc<SoundOverride>,
) -> Box<dyn RecordingIndicator> {
    use crate::adapters::indicator_menubar::MenuBarIndicator;
    Box::new(CompositeIndicator::new(vec![
        Box::new(AudioCueIndicator::new(sound_config, sound_override)),
        Box::new(MenuBarIndicator::new(state)),
    ]))
}

#[cfg(not(target_os = "macos"))]
fn build_indicator(
    _state: Arc<AtomicBool>,
    sound_config: Arc<SoundConfig>,
    sound_override: Arc<SoundOverride>,
) -> Box<dyn RecordingIndicator> {
    Box::new(CompositeIndicator::new(vec![Box::new(
        AudioCueIndicator::new(sound_config, sound_override),
    )]))
}

#[cfg(target_os = "macos")]
fn run_main_event_loop(
    state: Arc<AtomicBool>,
    sound_config: Arc<SoundConfig>,
    mode: SharedMode,
) -> Result<()> {
    use crate::adapters::indicator_menubar::MenuBar;
    use objc2_foundation::MainThreadMarker;
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| anyhow::anyhow!("must be called from the main thread"))?;
    let menu_bar = MenuBar::install(state, sound_config, mode, mtm)?;
    menu_bar.run();
}

#[cfg(not(target_os = "macos"))]
fn run_main_event_loop(
    _state: Arc<AtomicBool>,
    _sound_config: Arc<SoundConfig>,
    _mode: SharedMode,
) -> Result<()> {
    // No menu bar on non-macOS; just park forever so the worker thread
    // keeps running.
    loop {
        std::thread::park();
    }
}

fn resolve_model_dir() -> Result<PathBuf> {
    if let Ok(env) = std::env::var("MUMBLE_MODEL_DIR") {
        return Ok(PathBuf::from(env));
    }
    let home = std::env::var("HOME").context("$HOME not set")?;
    let path = PathBuf::from(home).join(HANDY_PARAKEET_V3_REL);
    if !path.exists() {
        return Err(anyhow::anyhow!(
            "default Parakeet V3 path not found: {}\n\
             Install handy and download Parakeet V3, or set MUMBLE_MODEL_DIR.",
            path.display()
        ));
    }
    Ok(path)
}

#[cfg(target_os = "macos")]
fn active_context_provider() -> Box<dyn ActiveContextProvider> {
    use crate::adapters::context_project::ProjectAwareContext;
    Box::new(ProjectAwareContext::new())
}

#[cfg(not(target_os = "macos"))]
fn active_context_provider() -> Box<dyn ActiveContextProvider> {
    use crate::ports::ActiveContext;
    struct Null;
    impl ActiveContextProvider for Null {
        fn current(&self) -> anyhow::Result<ActiveContext> {
            Ok(ActiveContext::default())
        }
    }
    Box::new(Null)
}

#[cfg(target_os = "macos")]
fn focused_text_reader() -> Box<dyn FocusedTextReader> {
    use crate::adapters::text_reader_ax::AxFocusedTextReader;
    Box::new(AxFocusedTextReader::new())
}

#[cfg(not(target_os = "macos"))]
fn focused_text_reader() -> Box<dyn FocusedTextReader> {
    struct Null;
    impl FocusedTextReader for Null {
        fn read(&self) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
    }
    Box::new(Null)
}
