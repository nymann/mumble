use anyhow::{Context, Result};
use enigo::{Enigo, Keyboard, Settings};

use crate::ports::TextInserter;

/// Types text at the current cursor using synthetic key events.
///
/// On macOS this maps to `CGEventKeyboardSetUnicodeString` under the
/// hood, so it does not touch the pasteboard.
///
/// We don't cache the `Enigo` handle because it holds a
/// `CGEventSource` (`NonNull` pointer) and isn't `Send` — the
/// orchestrator that owns this adapter runs on a worker thread.
/// Constructing it per call is a few microseconds.
pub struct EnigoTyper;

impl EnigoTyper {
    pub fn new() -> Result<Self> {
        // Probe once at startup to surface missing permissions early.
        Enigo::new(&Settings::default()).context("init enigo")?;
        Ok(Self)
    }
}

impl TextInserter for EnigoTyper {
    fn insert(&mut self, text: &str) -> Result<()> {
        let mut enigo = Enigo::new(&Settings::default()).context("init enigo")?;
        enigo.text(text).context("enigo text input")?;
        Ok(())
    }
}
