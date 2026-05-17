use anyhow::Result;

use crate::ports::{ActiveContext, PostProcessor, Transcript};

/// V1 post-processor: identity. Future adapters will:
///   * fold "scratch that" / "I didn't mean that" corrections
///   * apply project-specific vocabulary fixups
///   * rewrite into prompt form when the focused app is, e.g., a terminal
pub struct NoOpPostProcessor;

impl PostProcessor for NoOpPostProcessor {
    fn process(&mut self, transcript: Transcript, _ctx: &ActiveContext) -> Result<String> {
        Ok(transcript.text)
    }
}
