use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, unbounded};
use tracing::{info, warn};

use crate::ports::{HotkeyEvent, HotkeySource};

/// Debug/headless hotkey source: reads `press` / `release` lines from
/// a named pipe (FIFO). Useful when the real hotkey path is broken
/// (e.g. macOS TCC won't deliver events to rdev).
///
/// Usage from a shell:
/// ```sh
/// echo press   > /tmp/mumble.fifo
/// echo release > /tmp/mumble.fifo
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
            let evt = match cmd.as_str() {
                "press" | "down" | "p" => HotkeyEvent::Pressed,
                "release" | "up" | "r" => HotkeyEvent::Released,
                "" => continue,
                other => {
                    warn!(cmd = %other, "fifo: unknown command (expected press/release)");
                    continue;
                }
            };
            if tx.send(evt).is_err() {
                return;
            }
        }
    }
}
