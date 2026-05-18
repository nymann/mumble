//! Weather tool backed by wttr.in. Tries the structured `?format=j1`
//! response first for a clean one-line summary; falls back to the
//! plain-text `?format=4` if parsing fails.

use std::time::Duration;

use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Tool, arg_string, truncate};
use crate::ports::ActiveContext;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 512;
const USER_AGENT: &str = "mumble";

pub struct GetWeather {
    client: reqwest::blocking::Client,
}

impl GetWeather {
    pub fn new() -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self { client }
    }
}

impl Default for GetWeather {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for GetWeather {
    fn name(&self) -> &'static str {
        "get_weather"
    }

    fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "Get current weather conditions for a city.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "location": {
                            "type": "string",
                            "description": "City name, e.g. 'Copenhagen' or 'San Francisco'."
                        }
                    },
                    "required": ["location"]
                }
            }
        })
    }

    fn execute(&self, args: Value, _ctx: &ActiveContext) -> Result<String> {
        let location = arg_string(&args, "location")?;
        if location.trim().is_empty() {
            anyhow::bail!("location must not be empty");
        }

        let j1_url = format!("https://wttr.in/{}?format=j1", encode_segment(&location));
        let parsed = self
            .client
            .get(&j1_url)
            .send()
            .ok()
            .and_then(|r| if r.status().is_success() { r.text().ok() } else { None });

        if let Some(body) = parsed
            && let Ok(summary) = parse_j1(&location, &body)
        {
            return Ok(truncate(&summary, MAX_BYTES));
        }

        // Fallback: wttr.in's `?format=4` returns a one-line summary.
        let fallback_url = format!("https://wttr.in/{}?format=4", encode_segment(&location));
        let resp = self.client.get(&fallback_url).send()?;
        if !resp.status().is_success() {
            anyhow::bail!("wttr.in returned status {}", resp.status());
        }
        let text = resp.text()?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            anyhow::bail!("weather response empty");
        }
        Ok(truncate(trimmed, MAX_BYTES))
    }
}

/// Percent-encode characters that would break a URL path segment. Kept
/// minimal — wttr.in tolerates most city names verbatim, but spaces and
/// non-ASCII characters need encoding.
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Deserialize)]
struct J1 {
    current_condition: Vec<J1Current>,
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct J1Current {
    #[serde(rename = "temp_C")]
    temp_c: Option<String>,
    weatherDesc: Option<Vec<J1Desc>>,
    #[serde(rename = "windspeedKmph")]
    windspeed_kmph: Option<String>,
}

#[allow(non_snake_case)]
#[derive(Deserialize)]
struct J1Desc {
    value: Option<String>,
}

fn parse_j1(location: &str, body: &str) -> Result<String> {
    let parsed: J1 = serde_json::from_str(body)?;
    let cur = parsed
        .current_condition
        .first()
        .ok_or_else(|| anyhow::anyhow!("no current_condition"))?;
    let temp = cur.temp_c.as_deref().unwrap_or("?");
    let desc = cur
        .weatherDesc
        .as_ref()
        .and_then(|v| v.first())
        .and_then(|d| d.value.as_deref())
        .unwrap_or("?")
        .trim();
    let wind_kmph: f32 = cur
        .windspeed_kmph
        .as_deref()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0);
    // wttr's j1 reports km/h; convert to m/s for the summary (closer to
    // how Europeans report wind, and one decimal is fine).
    let wind_ms = wind_kmph / 3.6;
    Ok(format!(
        "{location}: {temp}°C, {desc}, wind {wind_ms:.0} m/s"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_j1_builds_one_line_summary() {
        let body = r#"{
            "current_condition": [{
                "temp_C": "12",
                "weatherDesc": [{"value": "Partly cloudy"}],
                "windspeedKmph": "14"
            }]
        }"#;
        let out = parse_j1("Copenhagen", body).unwrap();
        // 14 km/h ≈ 3.9 m/s → rounds to 4.
        assert_eq!(out, "Copenhagen: 12°C, Partly cloudy, wind 4 m/s");
    }

    #[test]
    fn parse_j1_missing_fields_fall_back_to_placeholders() {
        let body = r#"{"current_condition": [{}]}"#;
        let out = parse_j1("X", body).unwrap();
        assert!(out.contains("?°C"));
        assert!(out.contains("wind 0 m/s"));
    }

    #[test]
    fn parse_j1_errors_on_empty_array() {
        let body = r#"{"current_condition": []}"#;
        assert!(parse_j1("X", body).is_err());
    }

    #[test]
    fn encode_segment_handles_spaces_and_ascii() {
        assert_eq!(encode_segment("New York"), "New%20York");
        assert_eq!(encode_segment("Copenhagen"), "Copenhagen");
    }

    #[test]
    fn definition_shape() {
        let t = GetWeather::new();
        let d = t.definition();
        assert_eq!(d["function"]["name"], "get_weather");
        assert_eq!(d["function"]["parameters"]["required"][0], "location");
    }
}
