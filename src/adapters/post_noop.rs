use anyhow::Result;

use crate::ports::{ActiveContext, PostProcessor, Transcript};

/// Identity post-processor. Kept as a fallback / testing stub now that
/// `SelfCorrectionPostProcessor` is wired in by default.
#[allow(dead_code)]
pub struct NoOpPostProcessor;

impl PostProcessor for NoOpPostProcessor {
    fn process(&mut self, transcript: Transcript, _ctx: &ActiveContext) -> Result<String> {
        Ok(transcript.text)
    }
}
