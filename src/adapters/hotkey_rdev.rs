use std::collections::HashSet;
use std::thread;

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, unbounded};
use rdev::{Event, EventType, Key, listen};
use tracing::warn;

use crate::ports::{HotkeyEvent, HotkeySource};

/// A modifier "role" — collapses left/right variants so the user
/// doesn't have to care which side of the keyboard they're on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModRole {
    Ctrl,
    Shift,
    Alt,
    Meta,
}

fn key_to_role(k: Key) -> Option<ModRole> {
    match k {
        Key::ControlLeft | Key::ControlRight => Some(ModRole::Ctrl),
        Key::ShiftLeft | Key::ShiftRight => Some(ModRole::Shift),
        // On macOS: `Alt` is the left Option key, `AltGr` is the right Option.
        Key::Alt | Key::AltGr => Some(ModRole::Alt),
        // On macOS: `MetaLeft`/`MetaRight` are the Command keys.
        Key::MetaLeft | Key::MetaRight => Some(ModRole::Meta),
        _ => None,
    }
}

/// Push-to-talk via a chord: all `required` modifiers must be held
/// when `trigger` is pressed. Release of `trigger` ends the recording.
///
/// Requires macOS Accessibility permission for the running binary
/// (or its parent terminal).
pub struct RdevPressToTalk {
    rx: Receiver<HotkeyEvent>,
}

impl RdevPressToTalk {
    pub fn new(required: &[ModRole], trigger: Key) -> Result<Self> {
        let required: HashSet<ModRole> = required.iter().copied().collect();
        let (tx, rx) = unbounded::<HotkeyEvent>();
        thread::Builder::new()
            .name("mumble-hotkey".into())
            .spawn(move || run_listener(required, trigger, tx))?;
        Ok(Self { rx })
    }
}

impl HotkeySource for RdevPressToTalk {
    fn events(&self) -> Receiver<HotkeyEvent> {
        self.rx.clone()
    }
}

fn run_listener(required: HashSet<ModRole>, trigger: Key, tx: Sender<HotkeyEvent>) {
    let mut held: HashSet<ModRole> = HashSet::new();
    let mut recording = false;
    let cb = move |event: Event| match event.event_type {
        EventType::KeyPress(k) => {
            if let Some(role) = key_to_role(k) {
                held.insert(role);
            }
            if k == trigger && !recording && required.is_subset(&held) {
                recording = true;
                let _ = tx.send(HotkeyEvent::Pressed);
            }
        }
        EventType::KeyRelease(k) => {
            if let Some(role) = key_to_role(k) {
                held.remove(&role);
            }
            if k == trigger && recording {
                recording = false;
                let _ = tx.send(HotkeyEvent::Released);
            }
        }
        _ => {}
    };
    if let Err(err) = listen(cb) {
        warn!(?err, "rdev listen failed (missing Accessibility permission?)");
    }
}
