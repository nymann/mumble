use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::ports::{ActiveContext, PostProcessor, Transcript};

const ANTHROPIC_API_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const MODEL: &str = "claude-sonnet-4-6";
const MAX_TOKENS: u32 = 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const SYSTEM_PROMPT: &str = "You rewrite spoken transcripts into polished prompts for an AI coding assistant. Preserve the user's intent and any specific names/paths/identifiers they mentioned. Remove fillers, false starts, and dictation artifacts. Output only the rewritten prompt — no preamble, no markdown formatting, no quotation marks around it.";

/// LLM-backed post-processor that turns a rambling spoken transcript
/// into a polished prompt via the Anthropic Messages API.
///
/// Failure-tolerant by design: any error (missing key, network, decode)
/// is logged as a warning and the original transcript is returned, so
/// the user is never blocked on a flaky network.
pub struct AnthropicRewriteProcessor {
    client: reqwest::blocking::Client,
    api_key: Option<String>,
}

impl AnthropicRewriteProcessor {
    pub fn new() -> Self {
        let api_key = std::env::var("ANTHROPIC_API_KEY").ok().filter(|k| !k.is_empty());
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self { client, api_key }
    }

    fn rewrite(&self, text: &str) -> Result<String> {
        let Some(api_key) = self.api_key.as_deref() else {
            anyhow::bail!("ANTHROPIC_API_KEY not set");
        };

        let body = MessagesRequest {
            model: MODEL,
            max_tokens: MAX_TOKENS,
            system: SYSTEM_PROMPT,
            messages: vec![Message {
                role: "user",
                content: text,
            }],
        };

        let resp = self
            .client
            .post(ANTHROPIC_API_URL)
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_VERSION)
            .header("content-type", "application/json")
            .json(&body)
            .send()?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().unwrap_or_default();
            anyhow::bail!("anthropic api error: status={status} body={body}");
        }

        let parsed: MessagesResponse = resp.json()?;
        let rewritten = parsed
            .content
            .into_iter()
            .filter(|b| b.block_type == "text")
            .map(|b| b.text)
            .collect::<Vec<_>>()
            .join("");

        let trimmed = rewritten.trim();
        if trimmed.is_empty() {
            anyhow::bail!("anthropic api returned empty content");
        }
        Ok(trimmed.to_string())
    }
}

impl PostProcessor for AnthropicRewriteProcessor {
    fn process(&mut self, transcript: Transcript, _ctx: &ActiveContext) -> Result<String> {
        if transcript.text.trim().is_empty() {
            return Ok(transcript.text);
        }
        match self.rewrite(&transcript.text) {
            Ok(rewritten) => Ok(rewritten),
            Err(err) => {
                warn!(?err, "rewrite failed, falling back to original transcript");
                Ok(transcript.text)
            }
        }
    }
}

#[derive(Serialize)]
struct MessagesRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    system: &'a str,
    messages: Vec<Message<'a>>,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct MessagesResponse {
    content: Vec<ContentBlock>,
}

#[derive(Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default)]
    text: String,
}
