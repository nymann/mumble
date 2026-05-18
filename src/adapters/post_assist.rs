use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::date_util::ymd;
use crate::ports::{ActiveContext, PostProcessor, Transcript};
use crate::tools::ToolRegistry;

const DEFAULT_URL: &str = "http://127.0.0.1:8080/v1/chat/completions";
const DEFAULT_MODEL: &str = "mlx-community/Qwen3.5-4B-MLX-4bit";
const MAX_TOKENS: u32 = 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Hard cap on the tool-use loop. Each iteration is one round-trip to
/// the model; an iteration either resolves to a final answer or to one
/// or more tool calls that need dispatching before the next iteration.
const MAX_ITERATIONS: usize = 5;

// Per Qwen3.5 model card, non-thinking mode sampling. Matches the
// rewrite adapter — same model, same recommended knobs.
const TEMPERATURE: f32 = 0.7;
const TOP_P: f32 = 0.8;
const TOP_K: u32 = 20;
const PRESENCE_PENALTY: f32 = 1.5;

const SYSTEM_PROMPT_BASE: &str = "You are an assistant. The user has dictated a request. Generate the requested content directly. You have access to tools — call them when they would let you give a better answer (e.g. for current weather, current local time, fetching a web page, reading a file, or reading the clipboard). When the user refers to 'this', 'the clipboard', 'the text', 'the article', or otherwise mentions content without providing it, call `get_clipboard` to fetch the content, then perform the requested operation on it. When you have enough information, output only the requested content — no preamble, no explanation, no markdown formatting, no quotes around it.";

// Few-shot anchors. Without them Qwen3.5-4B in non-thinking mode often
// wraps the response in quotes or adds a "Sure, here's..." preamble.
const FEW_SHOT: &[(&str, &str)] = &[
    (
        "write a quick out of office message I'm gone next week",
        "I'm out of office next week and will respond to your message when I return.",
    ),
    (
        "give me a one line python function that reverses a string",
        "def reverse_string(s): return s[::-1]",
    ),
    (
        "what's the capital of denmark",
        "Copenhagen",
    ),
    // Note: don't add few-shot pairs with placeholder text for clipboard
    // operations ("summarize this" → "[Summary goes here.]"). The model
    // learns the literal placeholder shape and stops calling
    // get_clipboard. The system-prompt instruction above is enough; the
    // tool call lands reliably without text-only few-shot to compete
    // with it.
];

/// LLM-backed post-processor that treats the transcript as a request the
/// model should fulfill. Talks to the same `mlx_lm.server` endpoint as
/// the rewrite adapter; environment knobs (`MUMBLE_LOCAL_URL`,
/// `MUMBLE_LOCAL_MODEL`) are shared.
///
/// Supports OpenAI-style function calling: the registered tools' JSON
/// definitions are sent on every request, and we dispatch any
/// `tool_calls` returned by the model back through `ToolRegistry`. The
/// loop terminates when the model returns a final answer with no tool
/// calls, or hits `MAX_ITERATIONS`.
///
/// Unlike `LocalRewriteProcessor`, this adapter surfaces failures to the
/// orchestrator as `Err`. Assist mode has no useful fallback (the raw
/// dictation isn't what the user wanted typed), so the orchestrator
/// reacts by playing an error cue instead of inserting anything.
pub struct AssistantPostProcessor {
    client: reqwest::blocking::Client,
    url: String,
    model: String,
    tools: Arc<ToolRegistry>,
}

impl AssistantPostProcessor {
    pub fn new(tools: Arc<ToolRegistry>) -> Self {
        let url = std::env::var("MUMBLE_LOCAL_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_URL.to_string());
        let model = std::env::var("MUMBLE_LOCAL_MODEL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self { client, url, model, tools }
    }

    fn assist(&self, text: &str, system_prompt: &str, ctx: &ActiveContext) -> Result<String> {
        let tool_defs = self.tools.definitions();
        let mut messages: Vec<Value> = Vec::with_capacity(2 + 2 * FEW_SHOT.len());
        messages.push(json!({"role": "system", "content": system_prompt}));
        for (q, a) in FEW_SHOT {
            messages.push(json!({"role": "user", "content": q}));
            messages.push(json!({"role": "assistant", "content": a}));
        }
        let user_content = inject_clipboard_if_referenced(text);
        messages.push(json!({"role": "user", "content": user_content}));

        for iteration in 0..MAX_ITERATIONS {
            let body = build_request(&self.model, &messages, &tool_defs);
            let resp = self
                .client
                .post(&self.url)
                .header("content-type", "application/json")
                .json(&body)
                .send()?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().unwrap_or_default();
                anyhow::bail!("local llm api error: status={status} body={body}");
            }

            let parsed: ChatResponse = resp.json()?;
            let choice = parsed
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| anyhow::anyhow!("response has no choices"))?;
            let message = choice.message;

            let has_tool_calls = message
                .tool_calls
                .as_ref()
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            let content = message.content.clone().unwrap_or_default();

            if !has_tool_calls {
                let trimmed = content.trim();
                if trimmed.is_empty() {
                    anyhow::bail!("empty assistant response");
                }
                debug!(iteration, "tool loop converged");
                return Ok(trimmed.to_string());
            }

            // Push the assistant message verbatim (content + tool_calls)
            // so the model sees the same history it generated. OpenAI /
            // Qwen chat templates require this for the follow-up to
            // resolve the `tool_call_id` references.
            let calls = message.tool_calls.clone().unwrap_or_default();
            messages.push(assistant_tool_call_message(&content, &calls));

            for call in &calls {
                let result = dispatch_tool(&self.tools, call, ctx);
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": result,
                }));
            }
        }

        anyhow::bail!("tool loop did not converge after {MAX_ITERATIONS} iterations");
    }
}

impl PostProcessor for AssistantPostProcessor {
    fn process(&mut self, transcript: Transcript, ctx: &ActiveContext) -> Result<String> {
        if transcript.text.trim().is_empty() {
            anyhow::bail!("assistant input was empty");
        }
        let system_prompt = build_system_prompt(SystemTime::now(), ctx);
        self.assist(&transcript.text, &system_prompt, ctx)
    }
}

/// Execute one tool call. Errors are flattened into a string the model
/// can read so it can recover; we never bubble a tool failure out of the
/// loop. The "Error: " prefix is a hint to the model.
fn dispatch_tool(registry: &ToolRegistry, call: &ToolCall, ctx: &ActiveContext) -> String {
    let args: Value = if call.function.arguments.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        match serde_json::from_str(&call.function.arguments) {
            Ok(v) => v,
            Err(e) => {
                warn!(tool = %call.function.name, ?e, "tool arguments not valid JSON");
                return format!("Error: invalid JSON arguments: {e}");
            }
        }
    };
    match registry.execute(&call.function.name, args, ctx) {
        Ok(s) => s,
        Err(e) => {
            warn!(tool = %call.function.name, ?e, "tool execution failed");
            format!("Error: {e}")
        }
    }
}

fn assistant_tool_call_message(content: &str, calls: &[ToolCall]) -> Value {
    let calls_json: Vec<Value> = calls
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                "type": "function",
                "function": {
                    "name": c.function.name,
                    "arguments": c.function.arguments,
                }
            })
        })
        .collect();
    let content_value: Value = if content.is_empty() {
        Value::Null
    } else {
        Value::String(content.to_string())
    };
    json!({
        "role": "assistant",
        "content": content_value,
        "tool_calls": calls_json,
    })
}

/// Trigger phrases that mean "operate on the clipboard." Word-boundary
/// matched in `inject_clipboard_if_referenced`. Kept narrow to avoid
/// false positives — bare "this" is intentionally NOT a trigger; we
/// only fire on the explicit phrasings users actually dictate.
const CLIPBOARD_TRIGGERS: &[&str] = &[
    "this",
    "the clipboard",
    "the text",
    "the article",
    "the snippet",
    "the content",
    "what i copied",
    "what's in the clipboard",
];

/// If the user's dictation references clipboard content (e.g. "summarize
/// this", "translate the clipboard"), shell out to `pbpaste` and prepend
/// the contents to the user message. Skipping the tool-call round-trip
/// for this case is faster *and* more reliable than asking a 4B model to
/// decide whether to fetch the clipboard — few-shot examples that
/// answer directly tend to drown out the tool-call instruction.
fn inject_clipboard_if_referenced(text: &str) -> String {
    if !references_clipboard(text) {
        return text.to_string();
    }
    match read_clipboard() {
        Some(clip) if !clip.trim().is_empty() => {
            let truncated = if clip.len() > 4096 {
                format!("{}\n…[truncated]", &clip[..4096])
            } else {
                clip
            };
            format!(
                "Clipboard contents:\n---\n{}\n---\n\nRequest: {}",
                truncated, text
            )
        }
        _ => text.to_string(),
    }
}

fn references_clipboard(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    CLIPBOARD_TRIGGERS.iter().any(|trigger| {
        // Word-bounded match for single-word triggers ("this"), substring
        // match for multi-word triggers (already context-rich).
        if trigger.contains(' ') {
            lower.contains(trigger)
        } else {
            lower.split(|c: char| !c.is_alphanumeric())
                .any(|w| w == *trigger)
        }
    })
}

fn read_clipboard() -> Option<String> {
    let out = std::process::Command::new("/usr/bin/pbpaste")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Compose the runtime system prompt: the static instruction plus a
/// freshly-built context line (today's UTC date + active app/project)
/// so the model can ground time-sensitive requests in the current day.
/// Timezone is auto-detected from `/etc/localtime` (no permission needed).
/// Location defaults to the timezone's implied city ("Europe/Copenhagen"
/// → "Copenhagen, Europe"); `$MUMBLE_LOCATION` overrides if the user
/// wants something more specific.
fn build_system_prompt(now: SystemTime, ctx: &ActiveContext) -> String {
    let date = ymd(now);
    let app = ctx.bundle_id.as_deref().unwrap_or("unknown");
    let project = ctx
        .project
        .as_ref()
        .and_then(|p| p.name.as_deref())
        .unwrap_or("none");
    let timezone = system_timezone().unwrap_or_else(|| "UTC".into());
    let location = std::env::var("MUMBLE_LOCATION")
        .ok()
        .or_else(|| location_from_timezone(&timezone))
        .unwrap_or_else(|| "unknown".into());
    format!(
        "{SYSTEM_PROMPT_BASE}\nToday is {date}. Active app: {app}. Project: {project}. User location: {location}. Timezone: {timezone}."
    )
}

/// Read the system timezone from the `/etc/localtime` symlink target,
/// stripping the zoneinfo prefix. Returns `None` if the symlink can't
/// be read or the path doesn't match the expected shape.
fn system_timezone() -> Option<String> {
    let path = std::fs::read_link("/etc/localtime").ok()?;
    let s = path.to_string_lossy();
    let idx = s.find("/zoneinfo/")?;
    Some(s[idx + "/zoneinfo/".len()..].to_string())
}

/// Best-effort city guess from an IANA timezone: "Europe/Copenhagen"
/// → "Copenhagen, Europe". Returns `None` for region-less zones like
/// "UTC" so the caller can fall back to a more useful default.
fn location_from_timezone(tz: &str) -> Option<String> {
    let (region, city) = tz.split_once('/')?;
    let city = city.replace('_', " ");
    Some(format!("{city}, {region}"))
}

fn build_request<'a>(
    model: &'a str,
    messages: &'a [Value],
    tools: &'a [Value],
) -> ChatRequest<'a> {
    ChatRequest {
        model,
        max_tokens: MAX_TOKENS,
        temperature: TEMPERATURE,
        top_p: TOP_P,
        top_k: TOP_K,
        presence_penalty: PRESENCE_PENALTY,
        messages,
        tools,
        // Qwen3.5 defaults to thinking mode (chain-of-thought into
        // message.reasoning). Without this flag the model burns the
        // entire max_tokens budget on thinking and message.content
        // comes back empty. mlx-lm forwards chat_template_kwargs to
        // the tokenizer chat template, which honors enable_thinking.
        chat_template_kwargs: ChatTemplateKwargs {
            enable_thinking: false,
        },
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    temperature: f32,
    top_p: f32,
    top_k: u32,
    presence_penalty: f32,
    messages: &'a [Value],
    tools: &'a [Value],
    chat_template_kwargs: ChatTemplateKwargs,
}

#[derive(Serialize)]
struct ChatTemplateKwargs {
    enable_thinking: bool,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatResponseMessage,
}

#[derive(Deserialize, Clone)]
struct ChatResponseMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Deserialize, Clone)]
struct ToolCall {
    id: String,
    #[serde(rename = "type", default)]
    #[allow(dead_code)]
    kind: Option<String>,
    function: ToolCallFunction,
}

#[derive(Deserialize, Clone)]
struct ToolCallFunction {
    name: String,
    arguments: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::ProjectProfile;
    use crate::tools::Tool;
    use std::sync::Mutex;
    use std::time::{Duration, UNIX_EPOCH};

    fn fixed_time() -> SystemTime {
        // 2026-05-17 00:00:00 UTC (matches the date helper's known case).
        UNIX_EPOCH + Duration::from_secs(20590 * 86_400)
    }

    fn empty_registry() -> Arc<ToolRegistry> {
        Arc::new(ToolRegistry::new(vec![]))
    }

    #[test]
    fn references_clipboard_fires_on_known_phrases() {
        assert!(references_clipboard("summarize this"));
        assert!(references_clipboard("Summarize This."));
        assert!(references_clipboard("translate the clipboard to Danish"));
        assert!(references_clipboard("rewrite the text"));
        assert!(references_clipboard("explain the snippet"));
        assert!(references_clipboard("what i copied just now"));
    }

    #[test]
    fn references_clipboard_does_not_fire_on_unrelated() {
        assert!(!references_clipboard("what is the weather in copenhagen"));
        assert!(!references_clipboard("write an out of office message for next week"));
        // 'this' as a substring inside another word shouldn't match.
        assert!(!references_clipboard("thistle is a plant"));
    }

    #[test]
    fn system_prompt_includes_date_app_and_project() {
        let ctx = ActiveContext {
            bundle_id: Some("com.example.app".into()),
            app_name: Some("Example".into()),
            project: Some(ProjectProfile {
                name: Some("mumble".into()),
                ..ProjectProfile::default()
            }),
            ..ActiveContext::default()
        };
        let prompt = build_system_prompt(fixed_time(), &ctx);
        assert!(prompt.starts_with(SYSTEM_PROMPT_BASE));
        assert!(prompt.contains("Today is 2026-05-17."));
        assert!(prompt.contains("Active app: com.example.app."));
        assert!(prompt.contains("Project: mumble."));
    }

    #[test]
    fn system_prompt_uses_unknown_and_none_when_ctx_empty() {
        let ctx = ActiveContext::default();
        let prompt = build_system_prompt(fixed_time(), &ctx);
        assert!(prompt.contains("Active app: unknown."));
        assert!(prompt.contains("Project: none."));
    }

    #[test]
    fn request_body_includes_dynamic_system_prompt_and_thinking_false() {
        let ctx = ActiveContext {
            bundle_id: Some("com.example.app".into()),
            project: Some(ProjectProfile {
                name: Some("mumble".into()),
                ..ProjectProfile::default()
            }),
            ..ActiveContext::default()
        };
        let prompt = build_system_prompt(fixed_time(), &ctx);
        let mut messages: Vec<Value> = Vec::new();
        messages.push(json!({"role": "system", "content": prompt}));
        for (q, a) in FEW_SHOT {
            messages.push(json!({"role": "user", "content": q}));
            messages.push(json!({"role": "assistant", "content": a}));
        }
        messages.push(json!({"role": "user", "content": "write a haiku"}));
        let tools: Vec<Value> = vec![];
        let req = build_request("test-model", &messages, &tools);
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(v["model"], "test-model");
        assert_eq!(v["max_tokens"], MAX_TOKENS);
        assert!(v["tools"].is_array());

        // System message includes the dynamic context line.
        let sys = v["messages"][0]["content"].as_str().unwrap();
        assert!(sys.contains("Today is 2026-05-17."));
        assert!(sys.contains("Active app: com.example.app."));
        assert!(sys.contains("Project: mumble."));

        // Final user message is the dictation.
        let last = 1 + 2 * FEW_SHOT.len();
        assert_eq!(v["messages"][last]["role"], "user");
        assert_eq!(v["messages"][last]["content"], "write a haiku");
    }

    #[test]
    fn request_body_serializes_tools_array() {
        let tools = vec![json!({
            "type": "function",
            "function": {
                "name": "x",
                "description": "y",
                "parameters": {"type": "object", "properties": {}, "required": []}
            }
        })];
        let messages: Vec<Value> = vec![json!({"role": "user", "content": "hi"})];
        let req = build_request("m", &messages, &tools);
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["tools"][0]["function"]["name"], "x");
        assert_eq!(v["chat_template_kwargs"]["enable_thinking"], false);
    }

    #[test]
    fn process_errors_on_empty_input() {
        let mut p = AssistantPostProcessor::new(empty_registry());
        let t = Transcript {
            text: "   ".into(),
            segments: vec![],
        };
        let ctx = ActiveContext::default();
        assert!(p.process(t, &ctx).is_err());
    }

    /// Counts how many times `execute` has been called. Used to assert
    /// the loop dispatches the right tool the right number of times.
    struct CallCounterTool {
        count: Mutex<usize>,
    }

    impl Tool for CallCounterTool {
        fn name(&self) -> &'static str {
            "counter"
        }
        fn definition(&self) -> Value {
            json!({
                "type": "function",
                "function": {
                    "name": "counter",
                    "description": "increment a counter",
                    "parameters": {"type": "object", "properties": {}, "required": []}
                }
            })
        }
        fn execute(&self, _args: Value, _ctx: &ActiveContext) -> Result<String> {
            let mut g = self.count.lock().unwrap();
            *g += 1;
            Ok(format!("count={}", *g))
        }
    }

    #[test]
    fn dispatch_tool_returns_error_string_on_unknown() {
        let r = ToolRegistry::new(vec![]);
        let call = ToolCall {
            id: "x".into(),
            kind: None,
            function: ToolCallFunction {
                name: "nope".into(),
                arguments: "{}".into(),
            },
        };
        let out = dispatch_tool(&r, &call, &ActiveContext::default());
        assert!(out.starts_with("Error:"), "got: {out}");
    }

    #[test]
    fn dispatch_tool_returns_error_string_on_bad_json() {
        let r = ToolRegistry::new(vec![Box::new(CallCounterTool {
            count: Mutex::new(0),
        })]);
        let call = ToolCall {
            id: "x".into(),
            kind: None,
            function: ToolCallFunction {
                name: "counter".into(),
                arguments: "{not json".into(),
            },
        };
        let out = dispatch_tool(&r, &call, &ActiveContext::default());
        assert!(out.starts_with("Error:"), "got: {out}");
    }

    #[test]
    fn dispatch_tool_calls_registry_on_happy_path() {
        let r = ToolRegistry::new(vec![Box::new(CallCounterTool {
            count: Mutex::new(0),
        })]);
        let call = ToolCall {
            id: "x".into(),
            kind: None,
            function: ToolCallFunction {
                name: "counter".into(),
                arguments: "{}".into(),
            },
        };
        let out = dispatch_tool(&r, &call, &ActiveContext::default());
        assert_eq!(out, "count=1");
    }

    #[test]
    fn assistant_tool_call_message_shape() {
        let calls = vec![ToolCall {
            id: "abc".into(),
            kind: Some("function".into()),
            function: ToolCallFunction {
                name: "get_weather".into(),
                arguments: r#"{"location":"Copenhagen"}"#.into(),
            },
        }];
        let msg = assistant_tool_call_message("", &calls);
        assert_eq!(msg["role"], "assistant");
        assert!(msg["content"].is_null());
        assert_eq!(msg["tool_calls"][0]["id"], "abc");
        assert_eq!(msg["tool_calls"][0]["function"]["name"], "get_weather");
        assert_eq!(
            msg["tool_calls"][0]["function"]["arguments"],
            r#"{"location":"Copenhagen"}"#
        );
    }
}
