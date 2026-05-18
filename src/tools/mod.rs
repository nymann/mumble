//! Tool system for the assistant post-processor. Each `Tool` is an
//! OpenAI-style function tool that the local LLM can call; the registry
//! exposes their JSON definitions to the model and dispatches calls back
//! into Rust.
//!
//! Adding a new tool: implement `Tool` in `src/tools/<name>.rs` and
//! register it in the `ToolRegistry` constructed in `main.rs`.

use anyhow::Result;
use serde_json::Value;

use crate::ports::ActiveContext;

pub mod clock;
pub mod read_file;
pub mod weather;
pub mod web_fetch;

#[cfg(target_os = "macos")]
pub mod calendar_today;
#[cfg(target_os = "macos")]
pub mod clipboard;
#[cfg(target_os = "macos")]
pub mod mdfind;
#[cfg(target_os = "macos")]
pub mod open_url;

pub trait Tool: Send + Sync {
    /// Name the model uses when calling this tool. Must match
    /// `definition()["function"]["name"]`.
    fn name(&self) -> &'static str;
    /// OpenAI function-tool definition. Serialized into the `tools`
    /// field of the chat-completions request.
    fn definition(&self) -> Value;
    /// Execute with model-supplied JSON arguments. The returned string
    /// is what the model sees as the tool's output (already truncated /
    /// safe). On error, the dispatcher converts the error into a tool
    /// result message so the model can recover.
    fn execute(&self, args: Value, ctx: &ActiveContext) -> Result<String>;
}

pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new(tools: Vec<Box<dyn Tool>>) -> Self {
        Self { tools }
    }

    pub fn definitions(&self) -> Vec<Value> {
        self.tools.iter().map(|t| t.definition()).collect()
    }

    pub fn execute(&self, name: &str, args: Value, ctx: &ActiveContext) -> Result<String> {
        let tool = self
            .tools
            .iter()
            .find(|t| t.name() == name)
            .ok_or_else(|| anyhow::anyhow!("unknown tool: {name}"))?;
        tool.execute(args, ctx)
    }
}

/// Helper for tool argument parsing: pull a required string field from
/// the JSON arguments. Centralized so each tool gives a consistent error
/// shape.
pub(crate) fn arg_string(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("missing or non-string argument: {key}"))
}

/// Truncate a string to at most `max_bytes` bytes on a UTF-8 boundary.
/// Appends a marker when truncation actually occurred. Used by tools to
/// keep outputs bounded before they feed back into the LLM context.
pub(crate) fn truncate(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 16);
    out.push_str(&s[..end]);
    out.push_str("... [truncated]");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct DummyTool;
    impl Tool for DummyTool {
        fn name(&self) -> &'static str {
            "dummy"
        }
        fn definition(&self) -> Value {
            json!({
                "type": "function",
                "function": {
                    "name": "dummy",
                    "description": "does nothing",
                    "parameters": {"type": "object", "properties": {}, "required": []}
                }
            })
        }
        fn execute(&self, _args: Value, _ctx: &ActiveContext) -> Result<String> {
            Ok("ok".to_string())
        }
    }

    #[test]
    fn definitions_one_per_tool() {
        let r = ToolRegistry::new(vec![Box::new(DummyTool)]);
        let defs = r.definitions();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0]["function"]["name"], "dummy");
        assert_eq!(defs[0]["type"], "function");
    }

    #[test]
    fn execute_known_tool() {
        let r = ToolRegistry::new(vec![Box::new(DummyTool)]);
        let out = r.execute("dummy", json!({}), &ActiveContext::default()).unwrap();
        assert_eq!(out, "ok");
    }

    #[test]
    fn execute_unknown_tool_errors() {
        let r = ToolRegistry::new(vec![Box::new(DummyTool)]);
        assert!(r.execute("nope", json!({}), &ActiveContext::default()).is_err());
    }

    #[test]
    fn truncate_short_unchanged() {
        assert_eq!(truncate("hello", 100), "hello");
    }

    #[test]
    fn truncate_long_gets_marker() {
        let s = "a".repeat(200);
        let out = truncate(&s, 50);
        assert!(out.starts_with(&"a".repeat(50)));
        assert!(out.ends_with("[truncated]"));
    }

    #[test]
    fn truncate_respects_utf8_boundaries() {
        // "é" is 2 bytes; cutting mid-codepoint should pull back.
        let s = "aé".repeat(20);
        let out = truncate(&s, 5);
        assert!(out.is_char_boundary(out.find("...").unwrap_or(out.len())));
    }
}
