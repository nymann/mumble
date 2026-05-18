use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::date_util::ymd;
use crate::ports::{ActiveContext, PostProcessor, Transcript};

const DEFAULT_URL: &str = "http://127.0.0.1:8080/v1/chat/completions";
const DEFAULT_MODEL: &str = "mlx-community/Qwen3.5-4B-MLX-4bit";
const MAX_TOKENS: u32 = 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

// Per Qwen3.5 model card, non-thinking mode sampling. Matches the
// rewrite adapter — same model, same recommended knobs.
const TEMPERATURE: f32 = 0.7;
const TOP_P: f32 = 0.8;
const TOP_K: u32 = 20;
const PRESENCE_PENALTY: f32 = 1.5;

const SYSTEM_PROMPT_BASE: &str = "You are an assistant. The user has dictated a request. Generate the requested content directly. Output only the requested content — no preamble, no explanation, no markdown formatting, no quotes around it.";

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
];

/// LLM-backed post-processor that treats the transcript as a request the
/// model should fulfill. Talks to the same `mlx_lm.server` endpoint as
/// the rewrite adapter; environment knobs (`MUMBLE_LOCAL_URL`,
/// `MUMBLE_LOCAL_MODEL`) are shared.
///
/// Unlike `LocalRewriteProcessor`, this adapter surfaces failures to the
/// orchestrator as `Err`. Assist mode has no useful fallback (the raw
/// dictation isn't what the user wanted typed), so the orchestrator
/// reacts by playing an error cue instead of inserting anything.
pub struct AssistantPostProcessor {
    client: reqwest::blocking::Client,
    url: String,
    model: String,
}

impl AssistantPostProcessor {
    pub fn new() -> Self {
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
        Self { client, url, model }
    }

    fn assist(&self, text: &str, system_prompt: &str) -> Result<String> {
        let body = build_request(&self.model, text, system_prompt);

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
        let response = extract_content(&parsed)?;

        let trimmed = response.trim();
        if trimmed.is_empty() {
            anyhow::bail!("local llm api returned empty content");
        }
        Ok(trimmed.to_string())
    }
}

impl PostProcessor for AssistantPostProcessor {
    fn process(&mut self, transcript: Transcript, ctx: &ActiveContext) -> Result<String> {
        if transcript.text.trim().is_empty() {
            anyhow::bail!("assistant input was empty");
        }
        let system_prompt = build_system_prompt(SystemTime::now(), ctx);
        self.assist(&transcript.text, &system_prompt)
    }
}

/// Compose the runtime system prompt: the static instruction plus a
/// freshly-built context line (today's UTC date + active app/project)
/// so the model can ground time-sensitive requests in the current day.
fn build_system_prompt(now: SystemTime, ctx: &ActiveContext) -> String {
    let date = ymd(now);
    let app = ctx.bundle_id.as_deref().unwrap_or("unknown");
    let project = ctx
        .project
        .as_ref()
        .and_then(|p| p.name.as_deref())
        .unwrap_or("none");
    format!(
        "{SYSTEM_PROMPT_BASE}\nToday is {date}. Active app: {app}. Project: {project}."
    )
}

fn build_request<'a>(model: &'a str, user: &'a str, system_prompt: &'a str) -> ChatRequest<'a> {
    let mut messages = Vec::with_capacity(2 + 2 * FEW_SHOT.len());
    messages.push(ChatMessage {
        role: "system",
        content: system_prompt,
    });
    for (q, a) in FEW_SHOT {
        messages.push(ChatMessage {
            role: "user",
            content: q,
        });
        messages.push(ChatMessage {
            role: "assistant",
            content: a,
        });
    }
    messages.push(ChatMessage {
        role: "user",
        content: user,
    });
    ChatRequest {
        model,
        max_tokens: MAX_TOKENS,
        temperature: TEMPERATURE,
        top_p: TOP_P,
        top_k: TOP_K,
        presence_penalty: PRESENCE_PENALTY,
        messages,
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

fn extract_content(resp: &ChatResponse) -> Result<String> {
    let choice = resp
        .choices
        .first()
        .ok_or_else(|| anyhow::anyhow!("response has no choices"))?;
    let content = choice
        .message
        .content
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("response choice has no content"))?;
    Ok(content.clone())
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    temperature: f32,
    top_p: f32,
    top_k: u32,
    presence_penalty: f32,
    messages: Vec<ChatMessage<'a>>,
    chat_template_kwargs: ChatTemplateKwargs,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: &'a str,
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

#[derive(Deserialize)]
struct ChatResponseMessage {
    #[serde(default)]
    content: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::ProjectProfile;
    use std::time::{Duration, UNIX_EPOCH};

    fn fixed_time() -> SystemTime {
        // 2026-05-17 00:00:00 UTC (matches the date helper's known case).
        UNIX_EPOCH + Duration::from_secs(20590 * 86_400)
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
        let req = build_request("test-model", "write a haiku", &prompt);
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(v["model"], "test-model");
        assert_eq!(v["max_tokens"], MAX_TOKENS);

        // System message is the freshly-built prompt with the dynamic line.
        assert_eq!(v["messages"][0]["role"], "system");
        let sys = v["messages"][0]["content"].as_str().unwrap();
        assert!(sys.contains("Today is 2026-05-17."));
        assert!(sys.contains("Active app: com.example.app."));
        assert!(sys.contains("Project: mumble."));

        // Final user message is the dictation.
        let last = 1 + 2 * FEW_SHOT.len();
        assert_eq!(v["messages"][last]["role"], "user");
        assert_eq!(v["messages"][last]["content"], "write a haiku");

        // Few-shot pairs alternate user/assistant.
        for (i, (q, a)) in FEW_SHOT.iter().enumerate() {
            let user_idx = 1 + 2 * i;
            let asst_idx = user_idx + 1;
            assert_eq!(v["messages"][user_idx]["role"], "user");
            assert_eq!(v["messages"][user_idx]["content"], *q);
            assert_eq!(v["messages"][asst_idx]["role"], "assistant");
            assert_eq!(v["messages"][asst_idx]["content"], *a);
        }
    }

    #[test]
    fn extract_content_pulls_first_choice_message() {
        let raw = r#"{
            "choices": [
                {"message": {"role": "assistant", "content": "I'm out of office..."}}
            ]
        }"#;
        let parsed: ChatResponse = serde_json::from_str(raw).unwrap();
        let out = extract_content(&parsed).unwrap();
        assert_eq!(out, "I'm out of office...");
    }

    #[test]
    fn extract_content_errors_when_content_missing() {
        let raw = r#"{
            "choices": [
                {"message": {"role": "assistant"}}
            ]
        }"#;
        let parsed: ChatResponse = serde_json::from_str(raw).unwrap();
        assert!(extract_content(&parsed).is_err());
    }

    #[test]
    fn extract_content_errors_when_choices_empty() {
        let raw = r#"{"choices": []}"#;
        let parsed: ChatResponse = serde_json::from_str(raw).unwrap();
        assert!(extract_content(&parsed).is_err());
    }

    #[test]
    fn process_errors_on_empty_input() {
        // No useful request to send; surface as Err so the orchestrator
        // plays the error cue instead of inserting nothing silently.
        let mut p = AssistantPostProcessor::new();
        let t = Transcript {
            text: "   ".into(),
            segments: vec![],
        };
        let ctx = ActiveContext::default();
        assert!(p.process(t, &ctx).is_err());
    }
}
