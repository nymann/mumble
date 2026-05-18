//! `open_url` tool. Shells out to `/usr/bin/open` to launch a URL in the
//! user's default browser.

use std::process::Command;

use anyhow::Result;
use serde_json::{Value, json};

use super::{Tool, arg_string};
use crate::ports::ActiveContext;

pub struct OpenUrl;

impl OpenUrl {
    pub fn new() -> Self {
        Self
    }
}

impl Default for OpenUrl {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for OpenUrl {
    fn name(&self) -> &'static str {
        "open_url"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "open_url",
                "description": "Open a URL in the user's default browser. Use this when the user asks you to 'open' a website, 'go to' a URL, 'show me' something on the web, or visit a page in their browser.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": {
                            "type": "string",
                            "description": "Full http:// or https:// URL to open."
                        }
                    },
                    "required": ["url"]
                }
            }
        })
    }

    fn execute(&self, args: Value, _ctx: &ActiveContext) -> Result<String> {
        let url = arg_string(&args, "url")?;
        handle(&url)?;
        let output = Command::new("/usr/bin/open").arg(&url).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("open failed: {}", stderr.trim());
        }
        Ok(format!("Opened {url}"))
    }
}

/// Scheme allowlist for `open_url`. `/usr/bin/open` happily launches
/// arbitrary URL handlers (custom schemes, `file://` paths, AppleScript
/// `tel:`/`facetime:` etc.), so we restrict to plain web URLs to keep
/// the model from triggering side effects the user didn't ask for.
fn handle(url: &str) -> Result<()> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        anyhow::bail!("only http/https URLs are allowed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_http_and_https() {
        assert!(handle("http://example.com").is_ok());
        assert!(handle("https://example.com/foo").is_ok());
        assert!(handle("HTTPS://EXAMPLE.COM").is_ok());
    }

    #[test]
    fn rejects_file_scheme() {
        let err = handle("file:///etc/passwd").unwrap_err().to_string();
        assert!(err.contains("http/https"), "unexpected: {err}");
    }

    #[test]
    fn rejects_javascript_scheme() {
        assert!(handle("javascript:alert(1)").is_err());
    }

    #[test]
    fn rejects_custom_schemes() {
        assert!(handle("slack://open").is_err());
        assert!(handle("tel:+15551234").is_err());
        assert!(handle("mailto:a@b.com").is_err());
    }

    #[test]
    fn rejects_empty_and_bare_strings() {
        assert!(handle("").is_err());
        assert!(handle("example.com").is_err());
    }

    #[test]
    fn execute_rejects_missing_url_field() {
        let t = OpenUrl::new();
        let r = t.execute(json!({}), &ActiveContext::default());
        assert!(r.is_err());
    }

    #[test]
    fn execute_rejects_wrong_type() {
        let t = OpenUrl::new();
        let r = t.execute(json!({"url": 42}), &ActiveContext::default());
        assert!(r.is_err());
    }

    #[test]
    fn execute_rejects_bad_scheme_before_shelling_out() {
        // file:// would otherwise be passed to /usr/bin/open. The scheme
        // check fires first, so this never touches the user's system.
        let t = OpenUrl::new();
        let r = t.execute(
            json!({"url": "file:///etc/passwd"}),
            &ActiveContext::default(),
        );
        assert!(r.is_err());
    }

    #[test]
    fn definition_shape() {
        let t = OpenUrl::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "open_url");
        assert_eq!(d["function"]["parameters"]["required"][0], "url");
    }
}
