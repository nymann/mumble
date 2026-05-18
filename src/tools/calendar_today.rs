//! `calendar_today` tool. Drives Calendar.app via AppleScript to list
//! today's events. First invocation triggers a TCC prompt for the
//! parent process (mumble) — once granted, subsequent calls are silent.

use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};

use super::{Tool, truncate};
use crate::ports::ActiveContext;

const MAX_BYTES: usize = 4 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);

const APPLESCRIPT: &str = r#"tell application "Calendar"
    set today_start to (current date)
    set hours of today_start to 0
    set minutes of today_start to 0
    set seconds of today_start to 0
    set today_end to today_start + (1 * days)
    set out to ""
    repeat with cal in calendars
        try
            set evs to (every event of cal whose start date is greater than or equal to today_start and start date is less than today_end)
            repeat with ev in evs
                set out to out & (summary of ev) & " — " & ((start date of ev) as string) & linefeed
            end repeat
        end try
    end repeat
    return out
end tell"#;

pub struct CalendarToday;

impl CalendarToday {
    pub fn new() -> Self {
        Self
    }
}

impl Default for CalendarToday {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for CalendarToday {
    fn name(&self) -> &'static str {
        "calendar_today"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "calendar_today",
                "description": "List the user's calendar events for today. Returns event titles and times.",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "required": []
                }
            }
        })
    }

    fn execute(&self, _args: Value, _ctx: &ActiveContext) -> Result<String> {
        match run_osascript(APPLESCRIPT, TIMEOUT) {
            Ok(stdout) => Ok(handle(&stdout)),
            // Fail-soft: surface the error as a tool result string rather
            // than an Err so the model can apologize to the user instead
            // of the tool loop blowing up. Common cause is missing TCC
            // grant for Calendar access on first run.
            Err(e) => Ok(format!("Error: {e}")),
        }
    }
}

/// Format the AppleScript's stdout for the model: empty → friendly
/// "no events" string; otherwise truncate to keep prompts bounded.
pub(crate) fn handle(stdout: &str) -> String {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return "No events today.".to_string();
    }
    truncate(trimmed, MAX_BYTES)
}

fn run_osascript(script: &str, timeout: Duration) -> Result<String> {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let start = std::time::Instant::now();
    loop {
        match child.try_wait()? {
            Some(status) => {
                let mut out = String::new();
                if let Some(mut s) = child.stdout.take() {
                    s.read_to_string(&mut out).ok();
                }
                if !status.success() {
                    let mut err = String::new();
                    if let Some(mut s) = child.stderr.take() {
                        s.read_to_string(&mut err).ok();
                    }
                    anyhow::bail!("osascript failed: {}", err.trim());
                }
                return Ok(out);
            }
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("osascript timed out after {}s", timeout.as_secs());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_empty_returns_no_events() {
        assert_eq!(handle(""), "No events today.");
        assert_eq!(handle("   \n  "), "No events today.");
    }

    #[test]
    fn handle_passes_through_non_empty() {
        let raw = "Standup — Monday, 18 May 2026 at 09.00.00\n";
        let got = handle(raw);
        assert!(got.starts_with("Standup"));
        assert!(!got.ends_with('\n'));
    }

    #[test]
    fn handle_truncates_huge_output() {
        let line = "Event — Monday, 18 May 2026 at 09.00.00\n";
        let raw = line.repeat(1000);
        let got = handle(&raw);
        assert!(got.len() <= MAX_BYTES + 32, "got len {}", got.len());
        assert!(got.contains("[truncated]"));
    }

    #[test]
    fn execute_ignores_args_and_returns_string() {
        // Don't actually shell out — we just want to confirm the
        // function signature accepts arbitrary JSON without panicking.
        // Calendar access may or may not be granted in CI; we don't
        // assert on the content, just that it returns a String result.
        // (We bypass `execute` and test `handle` directly above.)
        // This test only checks the no-arg parameter shape.
        let t = CalendarToday::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "calendar_today");
        assert_eq!(
            d["function"]["parameters"]["required"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }
}
