use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use anyhow::Result;

use crate::ports::{ActiveContext, PostProcessor, Transcript};

/// Operating mode for the post-processing stage.
///
/// `Direct`: pass through the wrapped direct adapter (e.g. self-correction).
/// `Rewrite`: pass through the LLM-backed rewrite adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    Direct = 0,
    Rewrite = 1,
}

impl Mode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Mode::Rewrite,
            _ => Mode::Direct,
        }
    }

    /// Parse `MUMBLE_MODE` style strings. Invalid values fall back to
    /// `Direct` (callers decide whether to warn).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "direct" => Some(Mode::Direct),
            "rewrite" => Some(Mode::Rewrite),
            _ => None,
        }
    }
}

/// Shared atomic the menu writes and the post-processor reads. Kept as
/// an `Arc<AtomicU8>` so it can be cloned cheaply across the worker
/// thread (orchestrator) and the main thread (menu bar).
pub type SharedMode = Arc<AtomicU8>;

pub fn shared_mode(initial: Mode) -> SharedMode {
    Arc::new(AtomicU8::new(initial as u8))
}

/// `PostProcessor` that dispatches to one of two inner adapters based
/// on a runtime-toggleable mode flag. Keeps the trait simple and lets
/// each adapter stay focused on its own concern.
pub struct ModePostProcessor {
    mode: SharedMode,
    direct: Box<dyn PostProcessor>,
    rewrite: Box<dyn PostProcessor>,
}

impl ModePostProcessor {
    pub fn new(
        mode: SharedMode,
        direct: Box<dyn PostProcessor>,
        rewrite: Box<dyn PostProcessor>,
    ) -> Self {
        Self {
            mode,
            direct,
            rewrite,
        }
    }
}

impl PostProcessor for ModePostProcessor {
    fn process(&mut self, transcript: Transcript, ctx: &ActiveContext) -> Result<String> {
        // Effective-mode rule: a per-recording override on the context wins,
        // otherwise fall back to the global menu toggle. The orchestrator
        // populates `effective_mode` only when the active project specified
        // a valid mode value.
        let mode = ctx
            .effective_mode
            .map(Mode::from_u8)
            .unwrap_or_else(|| Mode::from_u8(self.mode.load(Ordering::Acquire)));
        match mode {
            Mode::Direct => self.direct.process(transcript, ctx),
            Mode::Rewrite => self.rewrite.process(transcript, ctx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tag(&'static str);
    impl PostProcessor for Tag {
        fn process(&mut self, t: Transcript, _ctx: &ActiveContext) -> Result<String> {
            Ok(format!("{}:{}", self.0, t.text))
        }
    }

    #[test]
    fn parse_known_values() {
        assert_eq!(Mode::parse("direct"), Some(Mode::Direct));
        assert_eq!(Mode::parse("Rewrite"), Some(Mode::Rewrite));
        assert_eq!(Mode::parse("  REWRITE  "), Some(Mode::Rewrite));
    }

    #[test]
    fn parse_rejects_unknown() {
        assert_eq!(Mode::parse("bogus"), None);
        assert_eq!(Mode::parse(""), None);
    }

    #[test]
    fn dispatches_to_correct_adapter() {
        let mode = shared_mode(Mode::Direct);
        let mut p = ModePostProcessor::new(
            mode.clone(),
            Box::new(Tag("direct")),
            Box::new(Tag("rewrite")),
        );
        let ctx = ActiveContext::default();

        let t = Transcript {
            text: "hi".into(),
            segments: vec![],
        };
        assert_eq!(p.process(t, &ctx).unwrap(), "direct:hi");

        mode.store(Mode::Rewrite as u8, Ordering::Release);
        let t = Transcript {
            text: "hi".into(),
            segments: vec![],
        };
        assert_eq!(p.process(t, &ctx).unwrap(), "rewrite:hi");
    }

    #[test]
    fn effective_mode_override_wins_over_global() {
        // Global says Direct, but the active context carries a Rewrite
        // override — the project must beat the menu toggle.
        let mode = shared_mode(Mode::Direct);
        let mut p = ModePostProcessor::new(
            mode.clone(),
            Box::new(Tag("direct")),
            Box::new(Tag("rewrite")),
        );
        let ctx = ActiveContext {
            effective_mode: Some(Mode::Rewrite as u8),
            ..ActiveContext::default()
        };
        let t = Transcript {
            text: "hi".into(),
            segments: vec![],
        };
        assert_eq!(p.process(t, &ctx).unwrap(), "rewrite:hi");

        // And the reverse: global Rewrite, override Direct.
        mode.store(Mode::Rewrite as u8, Ordering::Release);
        let ctx = ActiveContext {
            effective_mode: Some(Mode::Direct as u8),
            ..ActiveContext::default()
        };
        let t = Transcript {
            text: "hi".into(),
            segments: vec![],
        };
        assert_eq!(p.process(t, &ctx).unwrap(), "direct:hi");
    }

    #[test]
    fn missing_effective_mode_falls_back_to_global() {
        let mode = shared_mode(Mode::Rewrite);
        let mut p = ModePostProcessor::new(
            mode,
            Box::new(Tag("direct")),
            Box::new(Tag("rewrite")),
        );
        let ctx = ActiveContext::default(); // effective_mode = None
        let t = Transcript {
            text: "hi".into(),
            segments: vec![],
        };
        assert_eq!(p.process(t, &ctx).unwrap(), "rewrite:hi");
    }
}
