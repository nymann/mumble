//! macOS clipboard reader. Shells out to `/usr/bin/pbpaste` instead of
//! going through NSPasteboard so we don't need to be on the main thread.

use std::process::Command;

use anyhow::Result;
use serde_json::{Value, json};

use super::{Tool, truncate};
use crate::ports::ActiveContext;

const MAX_BYTES: usize = 4 * 1024;

pub struct GetClipboard;

impl GetClipboard {
    pub fn new() -> Self {
        Self
    }
}

impl Default for GetClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for GetClipboard {
    fn name(&self) -> &'static str {
        "get_clipboard"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "get_clipboard",
                "description": "Read the contents of the system clipboard as text.",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "required": []
                }
            }
        })
    }

    fn execute(&self, _args: Value, _ctx: &ActiveContext) -> Result<String> {
        let output = Command::new("/usr/bin/pbpaste").output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("pbpaste failed: {}", stderr.trim());
        }
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        Ok(truncate(&text, MAX_BYTES))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_shape() {
        let t = GetClipboard::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "get_clipboard");
        assert_eq!(d["function"]["parameters"]["required"].as_array().unwrap().len(), 0);
    }
}
