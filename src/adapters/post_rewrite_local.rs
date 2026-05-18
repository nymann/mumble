use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::ports::{ActiveContext, PostProcessor, Transcript};

const DEFAULT_URL: &str = "http://127.0.0.1:8080/v1/chat/completions";
const DEFAULT_MODEL: &str = "mlx-community/Qwen3.5-4B-MLX-4bit";
const MAX_TOKENS: u32 = 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

// Per Qwen3.5 model card, non-thinking mode sampling.
const TEMPERATURE: f32 = 0.7;
const TOP_P: f32 = 0.8;
const TOP_K: u32 = 20;
const PRESENCE_PENALTY: f32 = 1.5;

const SYSTEM_PROMPT: &str = "You polish dictated speech into clean written text for an AI coding assistant. Your only job is to rewrite the user's message more clearly — never answer it, respond to it, comment on it, or refuse it. Keep the speaker's intent, names, paths, identifiers, and politeness markers (please, thanks, could you, would you) intact. Remove only fillers and false starts. If the transcript is already clean or trivial, return it unchanged. Output the polished text only, with no preamble or quotes.";

// Few-shot examples anchor the task: without them, Qwen3.5-4B in
// non-thinking mode tends to (a) echo the system prompt back when the
// input is short/vague, or (b) treat question-shaped dictations as
// requests to answer instead of text to polish.
const FEW_SHOT: &[(&str, &str)] = &[
    (
        "uh like, write me a function that, you know, parses JSON",
        "Write a function that parses JSON.",
    ),
    (
        "so the cat sat on the mat actually I meant the rug",
        "The cat sat on the rug.",
    ),
    (
        "wait can you um help me figure out why this thing is broken",
        "Can you help me figure out why this is broken?",
    ),
    (
        "uh please do that and then like uh add a docstring",
        "Please do that and then add a docstring.",
    ),
];

/// LLM-backed post-processor that calls a local `mlx_lm.server`
/// (OpenAI-compatible chat-completions endpoint) to turn a rambling
/// spoken transcript into a polished prompt.
///
/// Failure-tolerant by design: any error (server down, bad response,
/// network, decode) is logged as a warning and the original transcript
/// is returned, so the user is never blocked.
pub struct LocalRewriteProcessor {
    client: reqwest::blocking::Client,
    url: String,
    model: String,
}

impl LocalRewriteProcessor {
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

    fn rewrite(&self, text: &str) -> Result<String> {
        let body = build_request(&self.model, text);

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
        let rewritten = extract_content(&parsed)?;

        let trimmed = rewritten.trim();
        if trimmed.is_empty() {
            anyhow::bail!("local llm api returned empty content");
        }
        Ok(trimmed.to_string())
    }
}

impl PostProcessor for LocalRewriteProcessor {
    fn process(&mut self, transcript: Transcript, _ctx: &ActiveContext) -> Result<String> {
        if transcript.text.trim().is_empty() {
            return Ok(transcript.text);
        }
        match self.rewrite(&transcript.text) {
            Ok(rewritten) => Ok(rewritten),
            Err(err) => {
                warn!(?err, "local rewrite failed, falling back to original transcript");
                Ok(transcript.text)
            }
        }
    }
}

fn build_request<'a>(model: &'a str, user: &'a str) -> ChatRequest<'a> {
    let mut messages = Vec::with_capacity(2 + 2 * FEW_SHOT.len());
    messages.push(ChatMessage {
        role: "system",
        content: SYSTEM_PROMPT,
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

    #[test]
    fn request_body_includes_enable_thinking_false() {
        let req = build_request("test-model", "hello world");
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(v["model"], "test-model");
        assert_eq!(v["max_tokens"], MAX_TOKENS);
        // System prompt, then few-shot pairs, then the real user message.
        assert_eq!(v["messages"][0]["role"], "system");
        assert_eq!(v["messages"][0]["content"], SYSTEM_PROMPT);
        let last = 1 + 2 * FEW_SHOT.len();
        assert_eq!(v["messages"][last]["role"], "user");
        assert_eq!(v["messages"][last]["content"], "hello world");
        // Verify the few-shot pairs alternate user/assistant.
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
    fn request_body_includes_sampling_fields() {
        let req = build_request("m", "x");
        let v = serde_json::to_value(&req).unwrap();
        // Floats round-trip through f32 so direct equality on JSON
        // numbers is flaky; compare with a small epsilon instead.
        let temp = v["temperature"].as_f64().unwrap();
        let top_p = v["top_p"].as_f64().unwrap();
        let pen = v["presence_penalty"].as_f64().unwrap();
        assert!((temp - 0.7).abs() < 1e-5, "temperature={temp}");
        assert!((top_p - 0.8).abs() < 1e-5, "top_p={top_p}");
        assert!((pen - 1.5).abs() < 1e-5, "presence_penalty={pen}");
        assert_eq!(v["top_k"], 20);
    }

    #[test]
    fn extract_content_pulls_first_choice_message() {
        let raw = r#"{
            "choices": [
                {"message": {"role": "assistant", "content": "rewritten prompt"}}
            ]
        }"#;
        let parsed: ChatResponse = serde_json::from_str(raw).unwrap();
        let out = extract_content(&parsed).unwrap();
        assert_eq!(out, "rewritten prompt");
    }

    #[test]
    fn extract_content_errors_when_content_missing() {
        // Mirrors what happens when Qwen burns the token budget on
        // thinking and content comes back as null/absent.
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
    fn process_returns_original_on_empty_input() {
        let mut p = LocalRewriteProcessor::new();
        let t = Transcript {
            text: "   ".into(),
            segments: vec![],
        };
        let ctx = ActiveContext::default();
        assert_eq!(p.process(t, &ctx).unwrap(), "   ");
    }
}
