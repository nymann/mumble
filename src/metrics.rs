use std::time::SystemTime;

use crate::ports::{ActiveContext, AudioFrame, Metrics, Transcript};

/// Canonical filler list. Multi-word entries are matched as phrases on a
/// normalized (lowercased, punctuation-stripped) word stream.
const FILLERS: &[&str] = &[
    "um",
    "uh",
    "like",
    "you know",
    "i mean",
    "basically",
    "actually",
    "literally",
    "sort of",
    "kind of",
];

/// Derive metrics from a finished transcription. Returns `None` when
/// the transcript has no segments — without timestamps we can't compute
/// any of the time-based metrics, so there's nothing useful to log.
pub fn compute_metrics(
    transcript: &Transcript,
    audio: &AudioFrame,
    ctx: &ActiveContext,
    timestamp: SystemTime,
) -> Option<Metrics> {
    if transcript.segments.is_empty() {
        return None;
    }

    let audio_duration_sec = if audio.sample_rate == 0 {
        0.0
    } else {
        audio.samples.len() as f32 / audio.sample_rate as f32
    };

    let speech_duration_sec: f32 = transcript
        .segments
        .iter()
        .map(|s| (s.end_sec - s.start_sec).max(0.0))
        .sum();

    let pause_ratio = if audio_duration_sec > 0.0 {
        (1.0 - speech_duration_sec / audio_duration_sec).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let segment_count = transcript.segments.len();

    // Fall back to concatenated segment text if the top-level text is
    // empty — Parakeet occasionally leaves the aggregate empty even when
    // segments have content.
    let owned_fallback;
    let text: &str = if transcript.text.trim().is_empty() {
        owned_fallback = transcript
            .segments
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        &owned_fallback
    } else {
        &transcript.text
    };
    let total_words = text.split_whitespace().count();

    // Skip wpm when speech is effectively silent — dividing by ~0 explodes.
    let wpm = if speech_duration_sec > 0.05 {
        Some(total_words as f32 / (speech_duration_sec / 60.0))
    } else {
        None
    };

    let normalized = normalize_words(text);
    let filler_count = count_fillers(&normalized);
    let restart_count = count_restarts(&normalized);

    let filler_density = if total_words > 0 {
        Some(filler_count as f32 / total_words as f32)
    } else {
        None
    };

    Some(Metrics {
        timestamp,
        audio_duration_sec,
        speech_duration_sec,
        pause_ratio,
        segment_count,
        total_words,
        wpm,
        filler_count,
        filler_density,
        restart_count,
        app_bundle_id: ctx.bundle_id.clone(),
        app_name: ctx.app_name.clone(),
    })
}

/// Lowercase the text and split into tokens with surrounding punctuation
/// stripped. Empty tokens (pure punctuation) are dropped.
fn normalize_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric() || *c == '\'')
                .flat_map(|c| c.to_lowercase())
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

fn count_fillers(words: &[String]) -> usize {
    let mut count = 0;
    for filler in FILLERS {
        let parts: Vec<&str> = filler.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }
        if parts.len() == 1 {
            count += words.iter().filter(|w| w.as_str() == parts[0]).count();
        } else if words.len() >= parts.len() {
            for window in words.windows(parts.len()) {
                if window.iter().zip(parts.iter()).all(|(w, p)| w.as_str() == *p) {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Count consecutive identical-token pairs ("the the cat" -> 1). Bounded
/// by `words.len()`, so it's safe on arbitrary input.
fn count_restarts(words: &[String]) -> usize {
    words.windows(2).filter(|w| w[0] == w[1]).count()
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;
    use crate::ports::Segment;

    fn audio(secs: f32) -> AudioFrame {
        let sr = 16_000;
        AudioFrame {
            samples: vec![0.0; (secs * sr as f32) as usize],
            sample_rate: sr,
        }
    }

    #[test]
    fn empty_segments_returns_none() {
        let t = Transcript::default();
        let a = audio(1.0);
        let ctx = ActiveContext::default();
        assert!(compute_metrics(&t, &a, &ctx, UNIX_EPOCH).is_none());
    }

    #[test]
    fn fillers_and_restarts() {
        let t = Transcript {
            text: "Um, so I I mean basically the the cat, you know, like sat down.".into(),
            segments: vec![Segment {
                text: "Um, so I I mean basically the the cat, you know, like sat down.".into(),
                start_sec: 0.0,
                end_sec: 4.0,
            }],
        };
        let a = audio(5.0);
        let ctx = ActiveContext::default();
        let m = compute_metrics(&t, &a, &ctx, UNIX_EPOCH).expect("some");
        assert_eq!(m.segment_count, 1);
        // "um", "i mean", "basically", "you know", "like" => 5
        assert_eq!(m.filler_count, 5);
        // "I I" and "the the" => 2 restarts
        assert_eq!(m.restart_count, 2);
        assert!(m.total_words > 0);
        assert!(m.wpm.is_some());
        assert!(m.filler_density.is_some());
        assert!(m.pause_ratio >= 0.0 && m.pause_ratio <= 1.0);
    }

    #[test]
    fn pause_ratio_and_wpm() {
        let t = Transcript {
            text: "hello world this is a test".into(),
            segments: vec![Segment {
                text: "hello world this is a test".into(),
                start_sec: 0.0,
                end_sec: 2.0,
            }],
        };
        let a = audio(4.0);
        let ctx = ActiveContext::default();
        let m = compute_metrics(&t, &a, &ctx, UNIX_EPOCH).expect("some");
        assert_eq!(m.total_words, 6);
        assert!((m.audio_duration_sec - 4.0).abs() < 0.01);
        assert!((m.speech_duration_sec - 2.0).abs() < 0.01);
        assert!((m.pause_ratio - 0.5).abs() < 0.01);
        let wpm = m.wpm.unwrap();
        // 6 words over 2s -> 180 wpm
        assert!((wpm - 180.0).abs() < 0.5);
        assert_eq!(m.filler_count, 0);
        assert_eq!(m.restart_count, 0);
    }
}
