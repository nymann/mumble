use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use crate::ports::RecordingIndicator;

/// The fixed catalog of system sounds the menu offers. Order matters
/// only for the default indices in `SoundConfig::default`.
pub const SOUNDS: &[(&str, &str)] = &[
    ("Tink", "/System/Library/Sounds/Tink.aiff"),
    ("Pop", "/System/Library/Sounds/Pop.aiff"),
    ("Glass", "/System/Library/Sounds/Glass.aiff"),
    ("Ping", "/System/Library/Sounds/Ping.aiff"),
    ("Bottle", "/System/Library/Sounds/Bottle.aiff"),
    ("Frog", "/System/Library/Sounds/Frog.aiff"),
    ("Hero", "/System/Library/Sounds/Hero.aiff"),
    ("Morse", "/System/Library/Sounds/Morse.aiff"),
    ("Sosumi", "/System/Library/Sounds/Sosumi.aiff"),
    ("Funk", "/System/Library/Sounds/Funk.aiff"),
    ("Submarine", "/System/Library/Sounds/Submarine.aiff"),
    ("Purr", "/System/Library/Sounds/Purr.aiff"),
    ("Blow", "/System/Library/Sounds/Blow.aiff"),
];

/// Atomic indices into `SOUNDS`. Written by the menu (main thread),
/// read by the indicator (orchestrator thread).
pub struct SoundConfig {
    pub start_index: AtomicUsize,
    pub stop_index: AtomicUsize,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            start_index: AtomicUsize::new(0), // Tink
            stop_index: AtomicUsize::new(1),  // Pop
        }
    }
}

/// Plays short macOS system sounds on start/stop via `/usr/bin/afplay`.
/// Each cue runs in a detached thread so we never block the orchestrator
/// and never leave zombies.
pub struct AudioCueIndicator {
    config: Arc<SoundConfig>,
}

impl AudioCueIndicator {
    pub fn new(config: Arc<SoundConfig>) -> Self {
        Self { config }
    }
}

impl RecordingIndicator for AudioCueIndicator {
    fn start(&self) {
        play_index(self.config.start_index.load(Ordering::Acquire));
    }
    fn stop(&self) {
        play_index(self.config.stop_index.load(Ordering::Acquire));
    }
}

/// Spawn afplay for the given sound index. Used both by the indicator
/// (real recording cues) and by the menu (click preview).
pub fn play_index(i: usize) {
    let Some(&(_, path)) = SOUNDS.get(i) else {
        return;
    };
    thread::spawn(move || {
        let _ = Command::new("/usr/bin/afplay")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}
