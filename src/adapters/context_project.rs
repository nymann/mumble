use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;

use anyhow::Result;
use objc2_app_kit::NSWorkspace;
use tracing::debug;

use crate::adapters::context_nsworkspace::NsWorkspaceContext;
use crate::ports::{ActiveContext, ActiveContextProvider, ProjectProfile};

/// Filename mumble looks for at or above the frontmost app's cwd.
const PROFILE_FILE: &str = ".mumble.toml";

/// Don't walk forever if the cwd points somewhere weird.
const MAX_PARENTS: usize = 16;

/// Wraps `NsWorkspaceContext` with a best-effort project-profile lookup:
///
/// 1. Ask AX for the focused app's `kAXDocumentAttribute` (file URL).
/// 2. Fall back to libproc's `PROC_PIDVNODEPATHINFO` cwd.
/// 3. Walk upward from there looking for `.mumble.toml`.
///
/// Any error path silently sets `project = None`. The cached profile is
/// keyed by `(pid, root)` so we don't re-walk and re-parse on every press.
pub struct ProjectAwareContext {
    inner: NsWorkspaceContext,
    cache: Mutex<Option<CacheEntry>>,
}

struct CacheEntry {
    pid: i32,
    root: PathBuf,
    profile: ProjectProfile,
}

impl ProjectAwareContext {
    pub fn new() -> Self {
        Self {
            inner: NsWorkspaceContext::new(),
            cache: Mutex::new(None),
        }
    }

    fn resolve_project(&self, pid: i32) -> Option<ProjectProfile> {
        let working_dir = working_dir_for_pid(pid)?;
        let profile_path = find_profile_upward(&working_dir)?;
        let root = profile_path.parent()?.to_path_buf();

        if let Ok(guard) = self.cache.lock()
            && let Some(entry) = guard.as_ref()
            && entry.pid == pid
            && entry.root == root
        {
            return Some(entry.profile.clone());
        }

        let profile = load_profile(&profile_path, &root)?;
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some(CacheEntry {
                pid,
                root,
                profile: profile.clone(),
            });
        }
        Some(profile)
    }
}

impl ActiveContextProvider for ProjectAwareContext {
    fn current(&self) -> Result<ActiveContext> {
        let mut ctx = self.inner.current()?;
        let Some(pid) = frontmost_pid() else {
            return Ok(ctx);
        };
        ctx.project = self.resolve_project(pid);
        Ok(ctx)
    }
}

fn frontmost_pid() -> Option<i32> {
    let ws = unsafe { NSWorkspace::sharedWorkspace() };
    let app = unsafe { ws.frontmostApplication() }?;
    Some(unsafe { app.processIdentifier() })
}

fn working_dir_for_pid(pid: i32) -> Option<PathBuf> {
    if let Some(dir) = ax_document_dir(pid) {
        return Some(dir);
    }
    libproc_cwd(pid)
}

fn find_profile_upward(start: &Path) -> Option<PathBuf> {
    let mut current = Some(start);
    for _ in 0..MAX_PARENTS {
        let dir = current?;
        let candidate = dir.join(PROFILE_FILE);
        if candidate.is_file() {
            return Some(candidate);
        }
        current = dir.parent();
    }
    None
}

fn load_profile(path: &Path, root: &Path) -> Option<ProjectProfile> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| debug!(?err, path = %path.display(), "read .mumble.toml failed"))
        .ok()?;
    let mut profile: ProjectProfile = toml::from_str(&raw)
        .map_err(|err| debug!(?err, path = %path.display(), "parse .mumble.toml failed"))
        .ok()?;
    profile.root = root.to_path_buf();
    Some(profile)
}

// ---------------------------------------------------------------------------
// AX kAXDocumentAttribute: gives a file:// URL for apps like Xcode, TextEdit.
// ---------------------------------------------------------------------------

fn ax_document_dir(pid: i32) -> Option<PathBuf> {
    unsafe {
        let app = AXUIElementCreateApplication(pid);
        if app.is_null() {
            return None;
        }
        let _app_guard = CfReleaseGuard(app);

        let focused_window_key = cfstr("AXFocusedWindow");
        let document_key = cfstr("AXDocument");
        let _fw_key_guard = CfReleaseGuard(focused_window_key);
        let _doc_key_guard = CfReleaseGuard(document_key);

        let mut window: CFTypeRef = ptr::null();
        if AXUIElementCopyAttributeValue(app, focused_window_key, &mut window) != 0
            || window.is_null()
        {
            return None;
        }
        let _window_guard = CfReleaseGuard(window);

        let mut doc: CFTypeRef = ptr::null();
        if AXUIElementCopyAttributeValue(window, document_key, &mut doc) != 0 || doc.is_null() {
            return None;
        }
        let _doc_guard = CfReleaseGuard(doc);

        if CFGetTypeID(doc) != CFStringGetTypeID() {
            return None;
        }
        let url = cf_string_to_rust(doc)?;
        path_from_file_url(&url)
    }
}

fn path_from_file_url(url: &str) -> Option<PathBuf> {
    let stripped = url.strip_prefix("file://")?;
    let decoded = percent_decode(stripped);
    let path = PathBuf::from(decoded);
    // We want the directory, not the file itself.
    if path.is_dir() {
        Some(path)
    } else {
        path.parent().map(PathBuf::from)
    }
}

/// Minimal percent-decoder. URLs from AX use UTF-8 percent encoding.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex(bytes[i + 1]);
            let lo = hex(bytes[i + 2]);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// libproc: PROC_PIDVNODEPATHINFO gives the process's current working dir.
// Used as a fallback for terminals (Ghostty, iTerm) and CLI-launched apps.
// ---------------------------------------------------------------------------

const PROC_PIDVNODEPATHINFO: i32 = 9;
const MAXPATHLEN: usize = 1024;

#[repr(C)]
struct VInfoStat {
    _pad: [u8; 168],
}

#[repr(C)]
struct VnodeInfo {
    vi_stat: VInfoStat,
    vi_type: i32,
    vi_pad: i32,
    vi_fsid: [i32; 2],
}

#[repr(C)]
struct VnodeInfoPath {
    vip_vi: VnodeInfo,
    vip_path: [u8; MAXPATHLEN],
}

#[repr(C)]
struct ProcVnodePathInfo {
    pvi_cdir: VnodeInfoPath,
    pvi_rdir: VnodeInfoPath,
}

#[link(name = "proc", kind = "dylib")]
unsafe extern "C" {
    fn proc_pidinfo(
        pid: i32,
        flavor: i32,
        arg: u64,
        buffer: *mut c_void,
        buffersize: i32,
    ) -> i32;
}

fn libproc_cwd(pid: i32) -> Option<PathBuf> {
    let mut info: ProcVnodePathInfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<ProcVnodePathInfo>() as i32;
    let ret = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDVNODEPATHINFO,
            0,
            &mut info as *mut _ as *mut c_void,
            size,
        )
    };
    if ret <= 0 {
        return None;
    }
    let path = &info.pvi_cdir.vip_path;
    let nul = path.iter().position(|&b| b == 0).unwrap_or(path.len());
    if nul == 0 {
        return None;
    }
    let s = std::str::from_utf8(&path[..nul]).ok()?;
    Some(PathBuf::from(s))
}

// ---------------------------------------------------------------------------
// Tiny CF / AX FFI subset, matching the pattern in text_reader_ax.rs.
// ---------------------------------------------------------------------------

#[allow(non_camel_case_types)]
type CFTypeRef = *const c_void;
#[allow(non_camel_case_types)]
type CFStringRef = *const c_void;
#[allow(non_camel_case_types)]
type AXUIElementRef = *const c_void;
#[allow(non_camel_case_types)]
type CFAllocatorRef = *const c_void;
#[allow(non_camel_case_types)]
type CFTypeID = usize;
#[allow(non_camel_case_types)]
type CFIndex = isize;
#[allow(non_camel_case_types)]
type Boolean = u8;

const UTF8: u32 = 0x0800_0100;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: Boolean,
    ) -> CFStringRef;
    fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        s: CFStringRef,
        buffer: *mut u8,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> Boolean;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
}

struct CfReleaseGuard(CFTypeRef);
impl Drop for CfReleaseGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

unsafe fn cfstr(s: &str) -> CFStringRef {
    unsafe {
        CFStringCreateWithBytes(ptr::null(), s.as_ptr(), s.len() as CFIndex, UTF8, 0)
    }
}

unsafe fn cf_string_to_rust(s: CFStringRef) -> Option<String> {
    unsafe {
        let len = CFStringGetLength(s);
        let cap = CFStringGetMaximumSizeForEncoding(len, UTF8) + 1;
        if cap <= 0 {
            return Some(String::new());
        }
        let mut buf = vec![0u8; cap as usize];
        if CFStringGetCString(s, buf.as_mut_ptr(), cap, UTF8) == 0 {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        buf.truncate(nul);
        String::from_utf8(buf).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_valid_profile() {
        let dir = tempdir();
        let path = dir.join(".mumble.toml");
        fs::write(
            &path,
            r#"
name = "mumble"
vocabulary = ["rdev", "objc2", "Parakeet"]
rewrite_hint = "Code for a Rust + macOS tool."
"#,
        )
        .unwrap();
        let profile = load_profile(&path, &dir).expect("profile loads");
        assert_eq!(profile.name.as_deref(), Some("mumble"));
        assert_eq!(profile.vocabulary, vec!["rdev", "objc2", "Parakeet"]);
        assert_eq!(
            profile.rewrite_hint.as_deref(),
            Some("Code for a Rust + macOS tool.")
        );
        assert_eq!(profile.root, dir);
        cleanup(&dir);
    }

    #[test]
    fn parses_override_keys() {
        let dir = tempdir();
        let path = dir.join(".mumble.toml");
        fs::write(
            &path,
            r#"
name = "mumble"
mode = "rewrite"
start_sound = "Glass"
stop_sound = "Bottle"
"#,
        )
        .unwrap();
        let profile = load_profile(&path, &dir).expect("profile loads");
        assert_eq!(profile.mode.as_deref(), Some("rewrite"));
        assert_eq!(profile.start_sound.as_deref(), Some("Glass"));
        assert_eq!(profile.stop_sound.as_deref(), Some("Bottle"));
        cleanup(&dir);
    }

    #[test]
    fn invalid_mode_is_carried_through_for_caller_to_reject() {
        // TOML parsing accepts any string; validation happens at the
        // orchestrator. The profile loads cleanly so the rest of the
        // settings still apply.
        let dir = tempdir();
        let path = dir.join(".mumble.toml");
        fs::write(
            &path,
            r#"
mode = "bogus"
start_sound = "Glass"
"#,
        )
        .unwrap();
        let profile = load_profile(&path, &dir).expect("profile loads");
        assert_eq!(profile.mode.as_deref(), Some("bogus"));
        assert_eq!(profile.start_sound.as_deref(), Some("Glass"));
        cleanup(&dir);
    }

    #[test]
    fn empty_profile_is_valid() {
        let dir = tempdir();
        let path = dir.join(".mumble.toml");
        fs::write(&path, "").unwrap();
        let profile = load_profile(&path, &dir).expect("empty profile loads");
        assert!(profile.name.is_none());
        assert!(profile.vocabulary.is_empty());
        assert!(profile.rewrite_hint.is_none());
        assert!(profile.mode.is_none());
        assert!(profile.start_sound.is_none());
        assert!(profile.stop_sound.is_none());
        cleanup(&dir);
    }

    #[test]
    fn rejects_invalid_toml() {
        let dir = tempdir();
        let path = dir.join(".mumble.toml");
        fs::write(&path, "name = ===broken").unwrap();
        assert!(load_profile(&path, &dir).is_none());
        cleanup(&dir);
    }

    #[test]
    fn walks_up_to_profile() {
        let dir = tempdir();
        let nested = dir.join("a").join("b").join("c");
        fs::create_dir_all(&nested).unwrap();
        let profile_path = dir.join(".mumble.toml");
        fs::write(&profile_path, "name = \"root\"\n").unwrap();

        let found = find_profile_upward(&nested).expect("walk finds profile");
        assert_eq!(found, profile_path);
        cleanup(&dir);
    }

    #[test]
    fn walk_returns_none_when_absent() {
        let dir = tempdir();
        let nested = dir.join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        // Nothing written.
        assert!(find_profile_upward(&nested).is_none());
        cleanup(&dir);
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("hello%20world"), "hello world");
        assert_eq!(percent_decode("plain/path"), "plain/path");
        assert_eq!(percent_decode("%2Ftmp%2Ffoo"), "/tmp/foo");
    }

    /// Tiny temp-dir helper. We avoid pulling in `tempfile` just for tests.
    fn tempdir() -> PathBuf {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = base.join(format!("mumble-test-{pid}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = fs::remove_dir_all(dir);
    }
}
