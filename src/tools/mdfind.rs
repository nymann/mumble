//! `mdfind` tool. Wraps macOS Spotlight metadata search and returns a
//! bounded list of matching paths under `$HOME`.

use std::path::PathBuf;
use std::process::Command;

use anyhow::Result;
use serde_json::{Value, json};

use super::{Tool, arg_string, truncate};
use crate::ports::ActiveContext;

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;
const MAX_BYTES: usize = 8 * 1024;

pub struct MdFind;

impl MdFind {
    pub fn new() -> Self {
        Self
    }
}

impl Default for MdFind {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for MdFind {
    fn name(&self) -> &'static str {
        "mdfind"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "mdfind",
                "description": "Search the user's Mac via Spotlight metadata. Returns up to 20 matching file paths. Useful for finding files by name or content.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Spotlight query string, e.g. 'invoice' or 'kMDItemContentType == public.png'."
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum number of results to return (default 20, max 100)."
                        }
                    },
                    "required": ["query"]
                }
            }
        })
    }

    fn execute(&self, args: Value, _ctx: &ActiveContext) -> Result<String> {
        let query = arg_string(&args, "query")?;
        if query.trim().is_empty() {
            anyhow::bail!("query must not be empty");
        }
        let limit = parse_limit(args.get("limit"))?;

        let output = Command::new("/usr/bin/mdfind").arg(&query).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("mdfind failed: {}", stderr.trim());
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        let filtered = filter_lines(&stdout, home.as_deref(), limit);
        if filtered.is_empty() {
            return Ok(String::new());
        }
        Ok(truncate(&filtered.join("\n"), MAX_BYTES))
    }
}

/// Parse the optional `limit` argument. Accepts a JSON integer in
/// `1..=MAX_LIMIT`; rejects floats, negatives, and other types so the
/// model gets a clear error instead of silent clamping.
fn parse_limit(v: Option<&Value>) -> Result<usize> {
    match v {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(Value::Number(n)) => {
            let i = n
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("limit must be a non-negative integer"))?;
            if i < 1 {
                anyhow::bail!("limit must be >= 1");
            }
            let i = i as usize;
            if i > MAX_LIMIT {
                anyhow::bail!("limit must be <= {MAX_LIMIT}");
            }
            Ok(i)
        }
        _ => anyhow::bail!("limit must be an integer"),
    }
}

/// Drop any result outside the user's home directory. Spotlight indexes
/// system locations (`/Applications`, `/Library`, `/System`) and we don't
/// want a search for "private" to leak `/System` paths into the model's
/// context — `$HOME` keeps things to "the user's stuff".
fn filter_lines(stdout: &str, home: Option<&std::path::Path>, limit: usize) -> Vec<String> {
    stdout
        .lines()
        .filter(|line| !line.is_empty())
        .filter(|line| match home {
            Some(h) => std::path::Path::new(line).starts_with(h),
            None => false,
        })
        .take(limit)
        .map(|s| s.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn parse_limit_defaults_when_missing() {
        assert_eq!(parse_limit(None).unwrap(), DEFAULT_LIMIT);
        assert_eq!(parse_limit(Some(&Value::Null)).unwrap(), DEFAULT_LIMIT);
    }

    #[test]
    fn parse_limit_accepts_valid_integer() {
        assert_eq!(parse_limit(Some(&json!(5))).unwrap(), 5);
        assert_eq!(parse_limit(Some(&json!(100))).unwrap(), 100);
    }

    #[test]
    fn parse_limit_rejects_out_of_range() {
        assert!(parse_limit(Some(&json!(0))).is_err());
        assert!(parse_limit(Some(&json!(-1))).is_err());
        assert!(parse_limit(Some(&json!(101))).is_err());
    }

    #[test]
    fn parse_limit_rejects_wrong_type() {
        assert!(parse_limit(Some(&json!("ten"))).is_err());
        assert!(parse_limit(Some(&json!(1.5))).is_err());
        assert!(parse_limit(Some(&json!(true))).is_err());
    }

    #[test]
    fn filter_keeps_only_home_paths() {
        let home = Path::new("/Users/alice");
        let stdout = "\
/Users/alice/Documents/foo.txt
/System/Library/Frameworks/Foundation.framework
/Users/alice/Code/bar.rs
/Library/Caches/blah
/Applications/Mail.app
";
        let got = filter_lines(stdout, Some(home), 20);
        assert_eq!(
            got,
            vec![
                "/Users/alice/Documents/foo.txt".to_string(),
                "/Users/alice/Code/bar.rs".to_string(),
            ]
        );
    }

    #[test]
    fn filter_respects_limit() {
        let home = Path::new("/Users/alice");
        let stdout = "\
/Users/alice/a
/Users/alice/b
/Users/alice/c
/Users/alice/d
";
        let got = filter_lines(stdout, Some(home), 2);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], "/Users/alice/a");
        assert_eq!(got[1], "/Users/alice/b");
    }

    #[test]
    fn filter_drops_everything_when_home_unset() {
        let stdout = "/Users/alice/foo\n/tmp/bar\n";
        let got = filter_lines(stdout, None, 20);
        assert!(got.is_empty());
    }

    #[test]
    fn filter_skips_blank_lines() {
        let home = Path::new("/Users/alice");
        let stdout = "/Users/alice/a\n\n/Users/alice/b\n";
        let got = filter_lines(stdout, Some(home), 20);
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn execute_rejects_missing_query() {
        let t = MdFind::new();
        let r = t.execute(json!({}), &ActiveContext::default());
        assert!(r.is_err());
    }

    #[test]
    fn execute_rejects_wrong_query_type() {
        let t = MdFind::new();
        let r = t.execute(json!({"query": 5}), &ActiveContext::default());
        assert!(r.is_err());
    }

    #[test]
    fn execute_rejects_empty_query() {
        let t = MdFind::new();
        let r = t.execute(json!({"query": "   "}), &ActiveContext::default());
        assert!(r.is_err());
    }

    #[test]
    fn definition_shape() {
        let t = MdFind::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "mdfind");
        assert_eq!(d["function"]["parameters"]["required"][0], "query");
        assert!(
            d["function"]["parameters"]["properties"]
                .as_object()
                .unwrap()
                .contains_key("limit")
        );
    }
}
