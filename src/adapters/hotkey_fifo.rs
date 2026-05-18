use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, unbounded};
use tracing::{info, warn};

use crate::ports::{HotkeyEvent, HotkeyIntent, HotkeySource};

/// Debug/headless hotkey source: reads `press` / `release` lines from
/// a named pipe (FIFO). Useful when the real hotkey path is broken
/// (e.g. macOS TCC won't deliver events to rdev).
///
/// Recognized commands (lowercased, trimmed):
///
/// | Line | Intent |
/// |---|---|
/// | `press`, `down`, `p`, `press:polish` | `HotkeyIntent::Polish` press |
/// | `release`, `up`, `r`, `release:polish` | `HotkeyIntent::Polish` release |
/// | `press:assist` | `HotkeyIntent::Assist` press |
/// | `release:assist` | `HotkeyIntent::Assist` release |
///
/// Bare `press` / `release` default to Polish so existing scripts keep
/// working. The `:polish` aliases exist for symmetry with `:assist`.
///
/// Usage from a shell:
/// ```sh
/// echo press         > /tmp/mumble.fifo      # polish press
/// echo release       > /tmp/mumble.fifo      # polish release
/// echo press:assist  > /tmp/mumble.fifo      # assist press
/// echo release:assist > /tmp/mumble.fifo     # assist release
/// ```
pub struct FifoHotkey {
    rx: Receiver<HotkeyEvent>,
}

impl FifoHotkey {
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path: PathBuf = path.as_ref().to_path_buf();
        ensure_fifo(&path)?;
        let (tx, rx) = unbounded::<HotkeyEvent>();
        let p = path.clone();
        thread::Builder::new()
            .name("mumble-hotkey-fifo".into())
            .spawn(move || run_reader(p, tx))?;
        info!(path = %path.display(), "fifo hotkey: write 'press' / 'release' lines");
        Ok(Self { rx })
    }
}

impl HotkeySource for FifoHotkey {
    fn events(&self) -> Receiver<HotkeyEvent> {
        self.rx.clone()
    }
}

fn ensure_fifo(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::metadata(path) {
        if meta.file_type().is_fifo() {
            return Ok(());
        }
        anyhow::bail!(
            "{} exists but is not a FIFO; remove it or pick another path",
            path.display()
        );
    }
    mkfifo(path).with_context(|| format!("mkfifo {}", path.display()))
}

#[cfg(unix)]
fn mkfifo(path: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes())?;
    // 0o600: only the current user can read/write.
    let rc = unsafe { libc_mkfifo(c.as_ptr(), 0o600) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

unsafe extern "C" {
    #[link_name = "mkfifo"]
    fn libc_mkfifo(path: *const std::os::raw::c_char, mode: u32) -> i32;
}

#[cfg(unix)]
trait FileTypeFifo {
    fn is_fifo(&self) -> bool;
}
#[cfg(unix)]
impl FileTypeFifo for std::fs::FileType {
    fn is_fifo(&self) -> bool {
        std::os::unix::fs::FileTypeExt::is_fifo(self)
    }
}

fn run_reader(path: PathBuf, tx: Sender<HotkeyEvent>) {
    // Reopen on every writer-closed (EOF). A FIFO returns EOF when the
    // last writer closes; opening again blocks until a new writer arrives.
    loop {
        let file = match fs::File::open(&path) {
            Ok(f) => f,
            Err(err) => {
                warn!(?err, "fifo open failed");
                return;
            }
        };
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(err) => {
                    warn!(?err, "fifo read failed");
                    break;
                }
            };
            let cmd = line.trim().to_ascii_lowercase();
            if cmd.is_empty() {
                continue;
            }
            let evt = match parse_command(&cmd) {
                Some(e) => e,
                None => {
                    warn!(
                        cmd = %cmd,
                        "fifo: unknown command (expected press[:polish|:assist] / release[:polish|:assist])"
                    );
                    continue;
                }
            };
            if tx.send(evt).is_err() {
                return;
            }
        }
    }
}

/// Map a normalized (trimmed + lowercased) FIFO line to a `HotkeyEvent`.
/// Returns `None` for unknown commands so the reader can warn and skip.
fn parse_command(cmd: &str) -> Option<HotkeyEvent> {
    match cmd {
        "press" | "down" | "p" | "press:polish" => {
            Some(HotkeyEvent::Pressed { intent: HotkeyIntent::Polish })
        }
        "release" | "up" | "r" | "release:polish" => {
            Some(HotkeyEvent::Released { intent: HotkeyIntent::Polish })
        }
        "press:assist" => Some(HotkeyEvent::Pressed { intent: HotkeyIntent::Assist }),
        "release:assist" => Some(HotkeyEvent::Released { intent: HotkeyIntent::Assist }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent_of(evt: HotkeyEvent) -> (bool, HotkeyIntent) {
        match evt {
            HotkeyEvent::Pressed { intent } => (true, intent),
            HotkeyEvent::Released { intent } => (false, intent),
        }
    }

    #[test]
    fn bare_press_release_default_to_polish() {
        assert_eq!(intent_of(parse_command("press").unwrap()), (true, HotkeyIntent::Polish));
        assert_eq!(intent_of(parse_command("release").unwrap()), (false, HotkeyIntent::Polish));
        assert_eq!(intent_of(parse_command("down").unwrap()), (true, HotkeyIntent::Polish));
        assert_eq!(intent_of(parse_command("up").unwrap()), (false, HotkeyIntent::Polish));
        assert_eq!(intent_of(parse_command("p").unwrap()), (true, HotkeyIntent::Polish));
        assert_eq!(intent_of(parse_command("r").unwrap()), (false, HotkeyIntent::Polish));
    }

    #[test]
    fn explicit_polish_aliases() {
        assert_eq!(
            intent_of(parse_command("press:polish").unwrap()),
            (true, HotkeyIntent::Polish)
        );
        assert_eq!(
            intent_of(parse_command("release:polish").unwrap()),
            (false, HotkeyIntent::Polish)
        );
    }

    #[test]
    fn assist_commands_tag_assist_intent() {
        assert_eq!(
            intent_of(parse_command("press:assist").unwrap()),
            (true, HotkeyIntent::Assist)
        );
        assert_eq!(
            intent_of(parse_command("release:assist").unwrap()),
            (false, HotkeyIntent::Assist)
        );
    }

    #[test]
    fn unknown_command_returns_none() {
        assert!(parse_command("bogus").is_none());
        assert!(parse_command("press:weird").is_none());
        assert!(parse_command("PRESS").is_none()); // caller is responsible for lowercasing
    }
}
