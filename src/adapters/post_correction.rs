use anyhow::Result;

use crate::ports::{ActiveContext, PostProcessor, Transcript};

/// Heuristic self-correction post-processor.
///
/// Walks the transcript left-to-right looking for spoken correction
/// cues (case-insensitive, whitespace-tolerant) and rewrites the text
/// accordingly. No LLM, no external services. Deliberately conservative:
/// when in doubt we leave the text alone rather than mangle it.
///
/// Cue → action:
///   * "scratch that", "ignore that", "no wait", "i didn't mean that",
///     "i didn't mean to say that" → drop the previous clause
///   * "actually i meant X", "i meant X" → replace the previous clause
///     with X (X runs to end-of-sentence or end-of-string)
///   * "actually let me restart", "let me start over",
///     "let me start again" → drop everything before the cue
///
/// A "clause" is the text back to (but not including) the most recent
/// `,` `;` `.` `!` `?` — or the start of the transcript if none is
/// present. The `actually i meant X` form consumes up to end-of-sentence
/// (`.`/`!`/`?`) or end-of-string for X.
pub struct SelfCorrectionPostProcessor;

impl PostProcessor for SelfCorrectionPostProcessor {
    fn process(&mut self, transcript: Transcript, _ctx: &ActiveContext) -> Result<String> {
        Ok(rewrite(&transcript.text))
    }
}

/// Cues that drop the previous clause and themselves.
const DROP_CUES: &[&str] = &[
    "scratch that",
    "ignore that",
    "no wait",
    "i didn't mean that",
    "i didn't mean to say that",
];

/// Cues that discard everything before them.
const RESTART_CUES: &[&str] = &[
    "actually let me restart",
    "actually let me start over",
    "actually let me start again",
    "let me restart",
    "let me start over",
    "let me start again",
];

/// Cues that mean "replace previous clause with what follows". Order
/// matters: longer phrases first so "actually i meant" wins over
/// "i meant".
const REPLACE_CUES: &[&str] = &["actually i meant", "i meant"];

fn rewrite(input: &str) -> String {
    let mut text = input.to_string();
    // Repeatedly scan from the left; each rewrite restarts the walk so
    // chained cues ("a, scratch that, b, scratch that, c") all fire.
    loop {
        let lower = text.to_lowercase();
        let Some(hit) = find_first_cue(&lower) else {
            break;
        };
        text = apply_hit(&text, hit);
    }
    tidy(&text)
}

#[derive(Debug)]
enum CueKind {
    Drop,
    Restart,
    Replace,
}

#[derive(Debug)]
struct Hit {
    kind: CueKind,
    start: usize, // byte offset into the (original-case) text
    end: usize,   // byte offset just past the cue phrase
}

fn find_first_cue(lower: &str) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    let mut consider = |h: Hit| {
        if best.as_ref().is_none_or(|b| h.start < b.start) {
            best = Some(h);
        }
    };

    for cue in RESTART_CUES {
        if let Some(range) = find_phrase(lower, cue) {
            consider(Hit {
                kind: CueKind::Restart,
                start: range.0,
                end: range.1,
            });
        }
    }
    for cue in REPLACE_CUES {
        if let Some(range) = find_phrase(lower, cue) {
            consider(Hit {
                kind: CueKind::Replace,
                start: range.0,
                end: range.1,
            });
        }
    }
    for cue in DROP_CUES {
        if let Some(range) = find_phrase(lower, cue) {
            consider(Hit {
                kind: CueKind::Drop,
                start: range.0,
                end: range.1,
            });
        }
    }
    best
}

/// Word-boundary, whitespace-tolerant phrase search. Treats any run of
/// ASCII whitespace in the needle as `\s+` in the haystack, and refuses
/// matches that abut a letter/digit on either side (so "scratched that"
/// doesn't match "scratch that").
fn find_phrase(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    let needle_tokens: Vec<&str> = needle.split_whitespace().collect();
    if needle_tokens.is_empty() {
        return None;
    }
    let bytes = haystack.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = match_tokens_at(haystack, i, &needle_tokens) {
            let left_ok = i == 0 || !is_word_byte(bytes[i - 1]);
            let right_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
            if left_ok && right_ok {
                return Some((i, end));
            }
        }
        i += 1;
    }
    None
}

fn match_tokens_at(haystack: &str, mut pos: usize, tokens: &[&str]) -> Option<usize> {
    let bytes = haystack.as_bytes();
    for (idx, tok) in tokens.iter().enumerate() {
        if idx > 0 {
            // Require at least one whitespace byte between tokens.
            let start_ws = pos;
            while pos < bytes.len() && is_ascii_space(bytes[pos]) {
                pos += 1;
            }
            if pos == start_ws {
                return None;
            }
        }
        let tb = tok.as_bytes();
        if pos + tb.len() > bytes.len() {
            return None;
        }
        if &bytes[pos..pos + tb.len()] != tb {
            return None;
        }
        pos += tb.len();
    }
    Some(pos)
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'\''
}

fn is_ascii_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn apply_hit(text: &str, hit: Hit) -> String {
    match hit.kind {
        CueKind::Restart => text[hit.end..].to_string(),
        CueKind::Drop => {
            let before = &text[..hit.start];
            let after = &text[hit.end..];
            // Parenthetical cue (sep on both sides) → drop both seps + the
            // preceding clause. Otherwise drop just the preceding clause.
            let parenthetical = ends_with_separator(before) && starts_with_separator(after);
            let (kept_prefix, _) = drop_previous_clause(before, parenthetical);
            let tail = if parenthetical {
                strip_leading_separator(after)
            } else {
                after
            };
            format!("{kept_prefix}{tail}")
        }
        CueKind::Replace => {
            // "i meant X" — X runs from cue-end to end-of-sentence/string.
            let before = &text[..hit.start];
            let (rep, after) = take_until_sentence_end(&text[hit.end..]);
            let (kept_prefix, had_sep) = drop_previous_clause(before, false);
            let rep = rep.trim();
            let glue = if !had_sep
                || kept_prefix.is_empty()
                || kept_prefix.ends_with(|c: char| c.is_whitespace())
            {
                ""
            } else {
                " "
            };
            format!("{kept_prefix}{glue}{rep}{after}")
        }
    }
}

fn ends_with_separator(s: &str) -> bool {
    s.trim_end()
        .chars()
        .last()
        .is_some_and(|c| matches!(c, ',' | ';' | '.' | '!' | '?'))
}

fn starts_with_separator(s: &str) -> bool {
    s.trim_start()
        .chars()
        .next()
        .is_some_and(|c| matches!(c, ',' | ';' | '.' | '!' | '?'))
}

/// Drop the most recent clause from `before`. Returns the kept prefix
/// (including the boundary separator + trailing space) and a flag for
/// whether a separator was found.
///
/// If `skip_trailing_sep` is true the cue itself was a parenthetical
/// clause, so we step over the trailing separator that bounded it.
fn drop_previous_clause(before: &str, skip_trailing_sep: bool) -> (String, bool) {
    let trimmed = before.trim_end();
    let scan_end = if skip_trailing_sep
        && trimmed
            .chars()
            .last()
            .is_some_and(|c| matches!(c, ',' | ';' | '.' | '!' | '?'))
    {
        trimmed.len() - 1
    } else {
        trimmed.len()
    };
    let head = &trimmed[..scan_end];
    if let Some(idx) = head.rfind([',', ';', '.', '!', '?']) {
        let mut s = head[..=idx].to_string();
        s.push(' ');
        (s, true)
    } else {
        (String::new(), false)
    }
}

fn strip_leading_separator(s: &str) -> &str {
    let trimmed = s.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix(',')
        .or_else(|| trimmed.strip_prefix(';'))
        .or_else(|| trimmed.strip_prefix('.'))
        .or_else(|| trimmed.strip_prefix('!'))
        .or_else(|| trimmed.strip_prefix('?'))
    {
        rest.trim_start()
    } else {
        s
    }
}

/// Returns `(replacement_text, leftover_including_separator)` for the
/// "i meant X" payload.
fn take_until_sentence_end(after: &str) -> (&str, &str) {
    if let Some(idx) = after.find(['.', '!', '?']) {
        (&after[..idx], &after[idx..])
    } else {
        (after, "")
    }
}

/// Collapse the punctuation/whitespace litter left behind by cue
/// removal — e.g. ", , world", "  hello", " ."
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true; // suppress leading whitespace
    let mut prev_punct: Option<char> = None;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if matches!(ch, ',' | ';' | '.' | '!' | '?') {
            // Drop punctuation that comes right after whitespace at the
            // start, or directly after another punctuation mark.
            if out.is_empty() || prev_punct.is_some() {
                continue;
            }
            // Pull punctuation back against the previous word: "foo ," → "foo,".
            if out.ends_with(' ') {
                out.pop();
            }
            out.push(ch);
            prev_punct = Some(ch);
            prev_space = false;
            continue;
        }
        out.push(ch);
        prev_space = false;
        prev_punct = None;
    }
    // Strip trailing whitespace.
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &str) -> String {
        rewrite(s)
    }

    #[test]
    fn scratch_that_drops_previous_word() {
        assert_eq!(run("hello scratch that world"), "world");
    }

    #[test]
    fn scratch_that_with_commas_is_cleaned() {
        assert_eq!(run("hello, scratch that, world"), "world");
    }

    #[test]
    fn no_wait_drops_clause() {
        assert_eq!(
            run("first thought no wait second thought"),
            "second thought"
        );
    }

    #[test]
    fn let_me_start_over_drops_everything_before_cue() {
        assert_eq!(
            run("blah blah actually let me start over the real text"),
            "the real text"
        );
    }

    #[test]
    fn i_meant_replaces_previous_clause() {
        // No clause separator in the prefix, so the entire prefix is the
        // clause: "the cat sat on the mat" gets replaced by "the rug".
        // That matches the spirit of "actually I meant <X>".
        assert_eq!(
            run("the cat sat on the mat actually I meant the rug"),
            "the rug"
        );
    }

    #[test]
    fn i_meant_replaces_only_last_clause_when_separator_present() {
        assert_eq!(
            run("I like apples, actually I meant oranges"),
            "I like apples, oranges"
        );
    }

    #[test]
    fn passthrough_when_no_cues() {
        let s = "the quick brown fox jumps over the lazy dog";
        assert_eq!(run(s), s);
    }

    #[test]
    fn passthrough_preserves_punctuation() {
        let s = "Hello, world. How are you?";
        assert_eq!(run(s), s);
    }

    #[test]
    fn cue_matching_is_case_insensitive() {
        assert_eq!(run("hello SCRATCH THAT world"), "world");
        assert_eq!(run("hello Scratch That world"), "world");
    }

    #[test]
    fn cue_word_boundaries_respected() {
        // "scratched that" must not trigger.
        let s = "he scratched that itch";
        assert_eq!(run(s), s);
    }

    #[test]
    fn chained_cues_all_fire() {
        assert_eq!(
            run("alpha scratch that beta scratch that gamma"),
            "gamma"
        );
    }

    #[test]
    fn ignore_that_behaves_like_scratch_that() {
        assert_eq!(run("hello ignore that world"), "world");
    }

    #[test]
    fn i_didnt_mean_that_drops_clause() {
        assert_eq!(
            run("apples and oranges I didn't mean that bananas"),
            "bananas"
        );
    }
}
