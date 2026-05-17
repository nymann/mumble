use anyhow::{Context, Result};
use enigo::{Enigo, Keyboard, Settings};

use crate::ports::TextInserter;

/// Types text at the current cursor using synthetic key events.
///
/// On macOS this maps to `CGEventKeyboardSetUnicodeString` under the
/// hood, so it does not touch the pasteboard.
pub struct EnigoTyper {
    enigo: Enigo,
}

impl EnigoTyper {
    pub fn new() -> Result<Self> {
        let enigo = Enigo::new(&Settings::default()).context("init enigo")?;
        Ok(Self { enigo })
    }
}

impl TextInserter for EnigoTyper {
    fn insert(&mut self, text: &str) -> Result<()> {
        self.enigo.text(text).context("enigo text input")?;
        Ok(())
    }
}
