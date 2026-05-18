use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::adapters::indicator_audio::SOUNDS;

/// Default sound names. Must exist in `SOUNDS`; checked by `defaults_resolve`
/// in tests.
const DEFAULT_START: &str = "Tink";
const DEFAULT_STOP: &str = "Pop";

/// On-disk user preferences. Stored under
/// `~/Library/Application Support/mumble/config.json`. Sound names
/// (not indices) survive future reorderings of `SOUNDS`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub start_sound: String,
    pub stop_sound: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            start_sound: DEFAULT_START.to_string(),
            stop_sound: DEFAULT_STOP.to_string(),
        }
    }
}

impl Config {
    /// Best-effort load. Any failure (missing file, bad JSON, no $HOME)
    /// is logged at debug level and replaced with defaults.
    pub fn load() -> Self {
        let Some(path) = config_path() else {
            tracing::debug!("no $HOME; using default sound config");
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(cfg) => cfg,
                Err(err) => {
                    tracing::debug!(?err, path = %path.display(), "malformed config, using defaults");
                    Self::default()
                }
            },
            Err(err) => {
                tracing::debug!(?err, path = %path.display(), "no config file, using defaults");
                Self::default()
            }
        }
    }

    /// Translate a stored name into an index into `SOUNDS`. Unknown
    /// name falls back to `fallback_idx`.
    pub fn resolve_index(name: &str, fallback_idx: usize) -> usize {
        name_to_index(name).unwrap_or(fallback_idx)
    }

    /// Best-effort save. Errors are logged and swallowed so the
    /// press/record/insert path is never affected by disk failures.
    pub fn save(start_name: &str, stop_name: &str) {
        let Some(path) = config_path() else {
            tracing::warn!("no $HOME; cannot persist sound config");
            return;
        };
        let cfg = Config {
            start_sound: start_name.to_string(),
            stop_sound: stop_name.to_string(),
        };
        if let Some(parent) = path.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                tracing::warn!(?err, dir = %parent.display(), "create config dir failed");
                return;
            }
        }
        match serde_json::to_string_pretty(&cfg) {
            Ok(s) => {
                if let Err(err) = fs::write(&path, s) {
                    tracing::warn!(?err, path = %path.display(), "write config failed");
                }
            }
            Err(err) => tracing::warn!(?err, "serialize config failed"),
        }
    }
}

fn config_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(PathBuf::from(home).join("Library/Application Support/mumble/config.json"))
}

pub fn name_to_index(name: &str) -> Option<usize> {
    SOUNDS.iter().position(|(n, _)| *n == name)
}

pub fn index_to_name(idx: usize) -> Option<&'static str> {
    SOUNDS.get(idx).map(|(n, _)| *n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_resolve() {
        assert!(name_to_index(DEFAULT_START).is_some());
        assert!(name_to_index(DEFAULT_STOP).is_some());
    }

    #[test]
    fn name_index_round_trip() {
        for (i, (name, _)) in SOUNDS.iter().enumerate() {
            assert_eq!(name_to_index(name), Some(i));
            assert_eq!(index_to_name(i), Some(*name));
        }
    }

    #[test]
    fn unknown_name_falls_back() {
        assert_eq!(Config::resolve_index("Nope", 7), 7);
        assert_eq!(Config::resolve_index("Tink", 7), 0);
    }
}
