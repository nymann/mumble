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

/// Per-recording sound override. The orchestrator sets this just before
/// calling `indicator.start()` and clears it just after `indicator.stop()`,
/// so a project's `start_sound` / `stop_sound` only applies for the press
/// that runs while that project is active.
///
/// `usize::MAX` is the "no override" sentinel — it can never be a valid
/// index into `SOUNDS`. Atomics let `RecordingIndicator::start` keep its
/// `&self` signature without forcing a mutex on the hot path.
pub struct SoundOverride {
    pub start_index: AtomicUsize,
    pub stop_index: AtomicUsize,
}

pub const NO_OVERRIDE: usize = usize::MAX;

impl Default for SoundOverride {
    fn default() -> Self {
        Self {
            start_index: AtomicUsize::new(NO_OVERRIDE),
            stop_index: AtomicUsize::new(NO_OVERRIDE),
        }
    }
}

impl SoundOverride {
    pub fn clear(&self) {
        self.start_index.store(NO_OVERRIDE, Ordering::Release);
        self.stop_index.store(NO_OVERRIDE, Ordering::Release);
    }
}

/// Plays short macOS system sounds on start/stop via `/usr/bin/afplay`.
/// Each cue runs in a detached thread so we never block the orchestrator
/// and never leave zombies.
pub struct AudioCueIndicator {
    config: Arc<SoundConfig>,
    // Read first; falls through to `config` when set to `NO_OVERRIDE`.
    overrides: Arc<SoundOverride>,
}

impl AudioCueIndicator {
    pub fn new(config: Arc<SoundConfig>, overrides: Arc<SoundOverride>) -> Self {
        Self { config, overrides }
    }

    fn resolve(&self, override_idx: usize, fallback: &AtomicUsize) -> usize {
        if override_idx == NO_OVERRIDE {
            fallback.load(Ordering::Acquire)
        } else {
            override_idx
        }
    }
}

impl RecordingIndicator for AudioCueIndicator {
    fn start(&self) {
        let idx = self.resolve(
            self.overrides.start_index.load(Ordering::Acquire),
            &self.config.start_index,
        );
        play_index(idx);
    }
    fn stop(&self) {
        let idx = self.resolve(
            self.overrides.stop_index.load(Ordering::Acquire),
            &self.config.stop_index,
        );
        play_index(idx);
    }
}

/// Spawn afplay for the given sound index. Used both by the indicator
/// (real recording cues) and by the menu (click preview).
pub fn play_index(i: usize) {
    let Some(&(_, path)) = SOUNDS.get(i) else {
        return;
    };
    play_path(path);
}

/// Play the macOS "Basso" sound to cue an assistant-mode failure (server
/// down, empty response, etc.). Same detached-afplay shape as `play_index`.
pub fn play_error() {
    play_path("/System/Library/Sounds/Basso.aiff");
}

/// Shared afplay spawner. Detached so we never block the orchestrator
/// hot path; ignores all exit/IO errors (the cue is best-effort).
fn play_path(path: &'static str) {
    thread::spawn(move || {
        let _ = Command::new("/usr/bin/afplay")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::name_to_index;

    /// Resolve a project-supplied sound name to an index the way the
    /// orchestrator does, then verify the indicator picks the override
    /// over the global config. Mirrors the real call sites without
    /// actually shelling out to `afplay`.
    fn resolve_idx(
        cfg: &SoundConfig,
        ov: &SoundOverride,
        start: bool,
    ) -> usize {
        let (override_atomic, fallback_atomic) = if start {
            (&ov.start_index, &cfg.start_index)
        } else {
            (&ov.stop_index, &cfg.stop_index)
        };
        let o = override_atomic.load(Ordering::Acquire);
        if o == NO_OVERRIDE {
            fallback_atomic.load(Ordering::Acquire)
        } else {
            o
        }
    }

    #[test]
    fn override_unset_falls_back_to_config() {
        let cfg = SoundConfig::default(); // Tink=0, Pop=1
        let ov = SoundOverride::default();
        assert_eq!(resolve_idx(&cfg, &ov, true), 0);
        assert_eq!(resolve_idx(&cfg, &ov, false), 1);
    }

    #[test]
    fn override_wins_when_set() {
        let cfg = SoundConfig::default();
        let ov = SoundOverride::default();
        let glass = name_to_index("Glass").expect("Glass exists in SOUNDS");
        let bottle = name_to_index("Bottle").expect("Bottle exists in SOUNDS");
        ov.start_index.store(glass, Ordering::Release);
        ov.stop_index.store(bottle, Ordering::Release);
        assert_eq!(resolve_idx(&cfg, &ov, true), glass);
        assert_eq!(resolve_idx(&cfg, &ov, false), bottle);
    }

    #[test]
    fn unknown_sound_name_yields_none_for_caller() {
        // The orchestrator uses `name_to_index` for resolution; unknown
        // names must return None so the override stays unset and the
        // fallback path applies.
        assert!(name_to_index("DoesNotExist").is_none());
    }

    #[test]
    fn clear_resets_both_slots() {
        let ov = SoundOverride::default();
        ov.start_index.store(3, Ordering::Release);
        ov.stop_index.store(4, Ordering::Release);
        ov.clear();
        assert_eq!(ov.start_index.load(Ordering::Acquire), NO_OVERRIDE);
        assert_eq!(ov.stop_index.load(Ordering::Acquire), NO_OVERRIDE);
    }
}
