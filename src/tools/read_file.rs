//! Sandboxed file reader. Limits which paths the model can pull from
//! disk — `$HOME`, `$TMPDIR`, and the focused project root (if known).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use super::{Tool, arg_string, truncate};
use crate::ports::ActiveContext;

const MAX_FILE_BYTES: u64 = 256 * 1024;

pub struct ReadFile;

impl ReadFile {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ReadFile {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a UTF-8 text file from disk. Returns up to 256 KB of contents.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Absolute or ~-relative path to a UTF-8 text file."
                        }
                    },
                    "required": ["path"]
                }
            }
        })
    }

    fn execute(&self, args: Value, ctx: &ActiveContext) -> Result<String> {
        let raw = arg_string(&args, "path")?;
        let expanded = expand_tilde(&raw);
        let resolved = fs::canonicalize(&expanded)
            .map_err(|e| anyhow::anyhow!("cannot resolve path {raw}: {e}"))?;

        let allowed = sandbox_roots(ctx);
        if !path_inside_any(&resolved, &allowed) {
            anyhow::bail!("file not in sandbox: {}", resolved.display());
        }

        let meta = fs::metadata(&resolved)?;
        if !meta.is_file() {
            anyhow::bail!("not a regular file: {}", resolved.display());
        }
        if meta.len() > MAX_FILE_BYTES {
            anyhow::bail!(
                "file too large: {} bytes (limit {})",
                meta.len(),
                MAX_FILE_BYTES
            );
        }

        let contents = fs::read_to_string(&resolved)?;
        Ok(truncate(&contents, MAX_FILE_BYTES as usize))
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if raw == "~"
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(raw)
}

/// Allowed roots for `read_file`. Each is canonicalized so the sandbox
/// check below compares apples to apples (e.g. macOS's `/tmp` →
/// `/private/tmp`).
fn sandbox_roots(ctx: &ActiveContext) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        push_canonical(&mut roots, PathBuf::from(home));
    }
    push_canonical(&mut roots, std::env::temp_dir());
    if let Some(proj) = ctx.project.as_ref() {
        push_canonical(&mut roots, proj.root.clone());
    }
    roots
}

fn push_canonical(out: &mut Vec<PathBuf>, p: PathBuf) {
    if let Ok(c) = fs::canonicalize(&p) {
        out.push(c);
    } else if !p.as_os_str().is_empty() {
        out.push(p);
    }
}

fn path_inside_any(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| path.starts_with(r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_temp_file() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("mumble-readfile-test-{}.txt", std::process::id()));
        let mut f = fs::File::create(&path).unwrap();
        writeln!(f, "hello from mumble").unwrap();
        drop(f);

        let t = ReadFile::new();
        let out = t
            .execute(
                json!({"path": path.to_string_lossy()}),
                &ActiveContext::default(),
            )
            .unwrap();
        assert!(out.contains("hello from mumble"));

        fs::remove_file(&path).ok();
    }

    #[test]
    fn rejects_path_outside_sandbox() {
        // `/etc/hosts` is outside $HOME / $TMPDIR / any project root.
        let t = ReadFile::new();
        let r = t.execute(json!({"path": "/etc/hosts"}), &ActiveContext::default());
        match r {
            Err(e) => assert!(
                e.to_string().contains("sandbox"),
                "unexpected error: {e}"
            ),
            Ok(_) => panic!("expected sandbox rejection"),
        }
    }

    #[test]
    fn rejects_file_larger_than_limit() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("mumble-big-test-{}.bin", std::process::id()));
        let mut f = fs::File::create(&path).unwrap();
        // 257 KB of zeros — comfortably over the 256 KB limit, but
        // creating doesn't read it back.
        f.write_all(&vec![0u8; 257 * 1024]).unwrap();
        drop(f);

        let t = ReadFile::new();
        let r = t.execute(
            json!({"path": path.to_string_lossy()}),
            &ActiveContext::default(),
        );
        assert!(r.is_err());
        // Confirm we rejected on size, not on actually reading the
        // file. (The error string carries the limit reason.)
        let msg = r.err().unwrap().to_string();
        assert!(msg.contains("too large"), "unexpected: {msg}");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn definition_shape() {
        let t = ReadFile::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "read_file");
        assert_eq!(d["function"]["parameters"]["required"][0], "path");
    }
}
