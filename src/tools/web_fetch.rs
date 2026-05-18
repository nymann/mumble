//! Generic web fetch tool. Pulls an http/https URL, optionally strips
//! HTML tags, truncates to a small body so the LLM context stays bounded.

use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use super::{Tool, arg_string, truncate};
use crate::ports::ActiveContext;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FETCH_BYTES: u64 = 64 * 1024;
const MAX_RETURN_BYTES: usize = 4 * 1024;
const USER_AGENT: &str = "mumble";

pub struct WebFetch {
    client: reqwest::blocking::Client,
}

impl WebFetch {
    pub fn new() -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self { client }
    }
}

impl Default for WebFetch {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for WebFetch {
    fn name(&self) -> &'static str {
        "web_fetch"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "web_fetch",
                "description": "Fetch the contents of an HTTPS URL. Returns the body as text, truncated to 4 KB. Useful for reading articles, docs, or APIs.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": {
                            "type": "string",
                            "description": "Full http:// or https:// URL to fetch."
                        }
                    },
                    "required": ["url"]
                }
            }
        })
    }

    fn execute(&self, args: Value, _ctx: &ActiveContext) -> Result<String> {
        let url = arg_string(&args, "url")?;
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            anyhow::bail!("only http/https URLs are allowed");
        }

        let resp = self.client.get(&url).send()?;
        if !resp.status().is_success() {
            anyhow::bail!("fetch failed: status {}", resp.status());
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        // Refuse to slurp giant bodies. content-length is advisory only,
        // so we also cap by bytes read below.
        if let Some(len) = resp.content_length()
            && len > MAX_FETCH_BYTES
        {
            anyhow::bail!("body too large: {len} bytes");
        }

        let raw_bytes = read_capped(resp, MAX_FETCH_BYTES as usize)?;
        let text = String::from_utf8_lossy(&raw_bytes).to_string();

        let stripped = if content_type.starts_with("text/html") {
            strip_html(&text)
        } else {
            text
        };

        Ok(truncate(stripped.trim(), MAX_RETURN_BYTES))
    }
}

fn read_capped(mut resp: reqwest::blocking::Response, cap: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::with_capacity(cap.min(8 * 1024));
    let mut chunk = [0u8; 4096];
    let mut total = 0usize;
    loop {
        let n = resp.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        total += n;
        if total > cap {
            anyhow::bail!("body too large: exceeded {cap} bytes");
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

/// Naive HTML-to-text: strip `<...>` runs and collapse whitespace. Not
/// HTML-spec correct (won't decode entities, won't handle CDATA, etc.)
/// but good enough to give the model readable text from most pages.
fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if in_tag => {}
            _ => out.push(ch),
        }
    }
    collapse_whitespace(&out)
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_html_and_collapses_whitespace() {
        let html = "<html><body><p>Hello   <b>world</b></p>\n\n<p>foo</p></body></html>";
        let out = strip_html(html);
        assert_eq!(out, " Hello world foo ");
    }

    #[test]
    fn rejects_non_http_schemes() {
        let t = WebFetch::new();
        let r = t.execute(json!({"url": "file:///etc/passwd"}), &ActiveContext::default());
        assert!(r.is_err());
        let r = t.execute(json!({"url": "ftp://example.com"}), &ActiveContext::default());
        assert!(r.is_err());
    }

    #[test]
    fn definition_shape() {
        let t = WebFetch::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "web_fetch");
        assert_eq!(d["function"]["parameters"]["required"][0], "url");
    }
}
