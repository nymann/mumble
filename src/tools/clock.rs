//! `current_time` tool. Shells out to `/bin/date` with a `TZ` env var so
//! we get correct local time for an arbitrary IANA timezone without
//! pulling in `chrono`/`time`.

use std::process::Command;

use anyhow::Result;
use serde_json::{Value, json};

use super::{Tool, arg_string};
use crate::ports::ActiveContext;

pub struct CurrentTime;

impl CurrentTime {
    pub fn new() -> Self {
        Self
    }
}

impl Default for CurrentTime {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for CurrentTime {
    fn name(&self) -> &'static str {
        "current_time"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "current_time",
                "description": "Get the current time in a given IANA timezone (e.g. 'Europe/Copenhagen', 'America/Los_Angeles', 'UTC').",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "timezone": {
                            "type": "string",
                            "description": "IANA timezone name like 'Europe/Copenhagen' or 'UTC'."
                        }
                    },
                    "required": ["timezone"]
                }
            }
        })
    }

    fn execute(&self, args: Value, _ctx: &ActiveContext) -> Result<String> {
        let tz = arg_string(&args, "timezone")?;
        if !is_valid_tz(&tz) {
            anyhow::bail!("invalid timezone: {tz}");
        }
        run_date(&tz)
    }
}

/// Cheap validity check on the `TZ` argument: only allow tokens we'd
/// expect in an IANA timezone (letters, digits, `_`, `-`, `+`, `/`). This
/// keeps us from injecting shell-meta characters via the env var.
fn is_valid_tz(tz: &str) -> bool {
    !tz.is_empty()
        && tz.len() <= 64
        && tz.chars().all(|c| {
            c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '+' || c == '/'
        })
}

fn run_date(tz: &str) -> Result<String> {
    let output = Command::new("/bin/date")
        .env("TZ", tz)
        .arg("+%Y-%m-%d %H:%M %Z")
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("date failed: {}", stderr.trim());
    }
    let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if s.is_empty() {
        anyhow::bail!("date returned empty output");
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_simple_tz() {
        assert!(is_valid_tz("UTC"));
        assert!(is_valid_tz("Europe/Copenhagen"));
        assert!(is_valid_tz("America/Los_Angeles"));
        assert!(is_valid_tz("Etc/GMT+5"));
    }

    #[test]
    fn rejects_injection_attempts() {
        assert!(!is_valid_tz(""));
        assert!(!is_valid_tz("a; rm -rf /"));
        assert!(!is_valid_tz("foo bar"));
        assert!(!is_valid_tz("foo$(bar)"));
    }

    #[test]
    fn definition_shape() {
        let t = CurrentTime::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "current_time");
        assert_eq!(d["function"]["parameters"]["required"][0], "timezone");
    }

    #[test]
    fn execute_utc_returns_formatted_string() {
        // /bin/date is present on macOS and Linux. The output format we
        // request is fixed, so we can sanity-check the shape.
        let t = CurrentTime::new();
        let out = t.execute(json!({"timezone": "UTC"}), &ActiveContext::default()).unwrap();
        // Looks like "YYYY-MM-DD HH:MM UTC" (timezone abbreviation may
        // vary in length but is present).
        assert!(out.len() >= 17, "got: {out}");
        assert!(out.chars().nth(4) == Some('-'));
        assert!(out.chars().nth(7) == Some('-'));
    }

    #[test]
    fn execute_invalid_tz_errors() {
        let t = CurrentTime::new();
        assert!(
            t.execute(json!({"timezone": "; rm -rf /"}), &ActiveContext::default())
                .is_err()
        );
    }
}
