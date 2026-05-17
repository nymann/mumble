mod adapters;
mod orchestrator;
mod ports;

use std::path::PathBuf;

use anyhow::{Context, Result};
use rdev::Key;
use tracing_subscriber::EnvFilter;

use crate::adapters::{
    audio_cpal::CpalDefaultMic,
    hotkey_fifo::FifoHotkey,
    hotkey_rdev::{ModRole, RdevPressToTalk},
    insert_enigo::EnigoTyper,
    post_noop::NoOpPostProcessor,
    transcribe_parakeet::ParakeetTranscriber,
};
use crate::orchestrator::Orchestrator;
use crate::ports::{ActiveContextProvider, HotkeySource};

/// Push-to-talk: hold the "hyper" key (Caps Lock remapped to F19 by
/// CAPS/Hyperkey-style tools), release to transcribe. macOS keycode 80
/// is `kVK_F19`; rdev 0.5.x only exposes F1–F12, so F19 surfaces as
/// `Key::Unknown(80)`.
const TRIGGER: Key = Key::Unknown(80);
const REQUIRED_MODS: &[ModRole] = &[];

/// Reuse the Parakeet V3 bundle that `handy` already downloaded.
/// Override with `MUMBLE_MODEL_DIR` if you want a different copy.
const HANDY_PARAKEET_V3_REL: &str =
    "Library/Application Support/com.pais.handy/models/parakeet-tdt-0.6b-v3-int8";

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let model_dir = resolve_model_dir()?;

    let orch = Orchestrator {
        hotkey: build_hotkey()?,
        audio: Box::new(CpalDefaultMic::new()?),
        transcriber: Box::new(ParakeetTranscriber::load(model_dir)?),
        post: Box::new(NoOpPostProcessor),
        context: active_context_provider(),
        inserter: Box::new(EnigoTyper::new()?),
    };
    orch.run()
}

fn build_hotkey() -> Result<Box<dyn HotkeySource>> {
    if let Ok(path) = std::env::var("MUMBLE_FIFO") {
        return Ok(Box::new(FifoHotkey::new(path)?));
    }
    Ok(Box::new(RdevPressToTalk::new(REQUIRED_MODS, TRIGGER)?))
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
    use crate::adapters::context_nsworkspace::NsWorkspaceContext;
    Box::new(NsWorkspaceContext::new())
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
