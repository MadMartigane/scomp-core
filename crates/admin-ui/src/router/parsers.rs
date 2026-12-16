//! Pure parsing, formatting, and validation helpers for the router Admin UI panels.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde_json::{Map, Value};
use wasm_bindgen::prelude::*;

/// Display sentinel shown in `#harness-env` for existing masked environment secrets.
pub(crate) const MASKED_ENV_DISPLAY: &str = "[REDACTED]";

/// Splits a comma-separated string into trimmed, non-empty items.
pub(crate) fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Splits a multi-line string into trimmed, non-empty lines.
pub(crate) fn parse_lines_list(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parses `KEY=VALUE` lines from a textarea into a sorted map.
pub(crate) fn parse_env_lines(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            return Err(format!(
                "Environment line {} must use KEY=VALUE format",
                idx + 1
            ));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!(
                "Environment line {} has an empty variable name",
                idx + 1
            ));
        }
        env.insert(key.to_owned(), value.to_owned());
    }
    Ok(env)
}

/// Formats redacted `env` entries returned by the API as `KEY=[REDACTED]` lines and collects
/// the keys that are currently set on the server.
pub(crate) fn format_masked_env_lines(env: &Map<String, Value>) -> (String, BTreeSet<String>) {
    let mut lines = Vec::new();
    let mut masked_keys = BTreeSet::new();
    for (key, value) in env {
        if value.get("set").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        masked_keys.insert(key.clone());
        lines.push(format!("{key}={MASKED_ENV_DISPLAY}"));
    }
    (lines.join("\n"), masked_keys)
}

/// Parses an optional non-negative unsigned integer (`None` when blank).
pub(crate) fn parse_optional_uint<T: FromStr>(raw: &str, label: &str) -> Result<Option<T>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<T>()
        .map(Some)
        .map_err(|_| format!("{label} must be a non-negative integer"))
}

/// Parses a required strictly positive unsigned integer (`>= 1`).
pub(crate) fn parse_required_uint<T: FromStr + Default + PartialEq>(
    raw: &str,
    label: &str,
) -> Result<T, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} is required"));
    }
    let value = trimmed
        .parse::<T>()
        .map_err(|_| format!("{label} must be a positive integer"))?;
    if value == T::default() {
        return Err(format!("{label} must be a positive integer"));
    }
    Ok(value)
}

/// Parses a signed integer, defaulting to `0` when the input is blank.
pub(crate) fn parse_signed_or_zero<T: FromStr + Default>(
    raw: &str,
    label: &str,
) -> Result<T, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(T::default());
    }
    trimmed
        .parse::<T>()
        .map_err(|_| format!("{label} must be a signed integer"))
}

/// Trims a form string and converts blank text into `None`.
pub(crate) fn opt_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Extracts a `Vec<String>` from a JSON array value, skipping non-string entries.
pub(crate) fn json_string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Maps a human-readable validation error string into a `JsValue`.
pub(crate) fn parse_err<T>(result: Result<T, String>) -> Result<T, JsValue> {
    result.map_err(|msg| JsValue::from_str(&msg))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parse_csv_list_trims_and_skips_empty_entries() {
        assert_eq!(
            parse_csv_list(" rust, , python ,ts , "),
            vec!["rust", "python", "ts"]
        );
        assert!(parse_csv_list(" , , ").is_empty());
        assert!(parse_csv_list("").is_empty());
    }

    #[test]
    fn parse_lines_list_trims_and_skips_blank_lines() {
        assert_eq!(
            parse_lines_list(" --stdio \n\n --model \n  \n opus "),
            vec!["--stdio", "--model", "opus"]
        );
        assert!(parse_lines_list("\n  \n").is_empty());
    }

    #[test]
    fn parse_env_lines_parses_valid_pairs_and_rejects_malformed() {
        let parsed = parse_env_lines("RUST_LOG=info\n\nTOKEN=abc=123\n").expect("valid env");
        assert_eq!(parsed.get("RUST_LOG").map(String::as_str), Some("info"));
        assert_eq!(parsed.get("TOKEN").map(String::as_str), Some("abc=123"));

        assert!(parse_env_lines("MISSING_EQUALS").is_err());
        assert!(parse_env_lines("=value").is_err());
        assert!(parse_env_lines("   =value").is_err());
    }

    #[test]
    fn format_masked_env_lines_masks_entries_and_tracks_keys() {
        let mut map = Map::new();
        map.insert("API_KEY".to_owned(), json!({ "set": true }));
        map.insert("UNSET".to_owned(), json!({ "set": false }));
        map.insert(
            "UNEXPECTED_RAW".to_owned(),
            Value::String("secret".to_owned()),
        );

        let (text, keys) = format_masked_env_lines(&map);
        assert_eq!(text, "API_KEY=[REDACTED]\nUNEXPECTED_RAW=[REDACTED]");
        assert_eq!(
            keys,
            BTreeSet::from(["API_KEY".to_owned(), "UNEXPECTED_RAW".to_owned()])
        );

        let (empty_text, empty_keys) = format_masked_env_lines(&Map::new());
        assert_eq!(empty_text, "");
        assert!(empty_keys.is_empty());
    }

    #[test]
    fn numeric_parsers_handle_empty_zero_valid_and_invalid_inputs() {
        assert_eq!(parse_optional_uint::<u64>("", "Timeout"), Ok(None));
        assert_eq!(parse_optional_uint::<u64>("0", "Timeout"), Ok(Some(0)));
        assert_eq!(parse_optional_uint::<u64>(" 42 ", "Timeout"), Ok(Some(42)));
        assert!(parse_optional_uint::<u64>("-1", "Timeout").is_err());

        assert_eq!(parse_optional_uint::<u32>("", "Max"), Ok(None));
        assert_eq!(parse_optional_uint::<u32>("7", "Max"), Ok(Some(7)));
        assert!(parse_optional_uint::<u32>("abc", "Max").is_err());

        assert_eq!(parse_required_uint::<u64>(" 30 ", "Interval"), Ok(30));
        assert!(parse_required_uint::<u64>("", "Interval").is_err());
        assert_eq!(
            parse_required_uint::<u64>("0", "Interval"),
            Err("Interval must be a positive integer".to_owned())
        );
        assert!(parse_required_uint::<u64>("xyz", "Interval").is_err());

        assert_eq!(parse_required_uint::<u32>("64", "Batch"), Ok(64));
        assert!(parse_required_uint::<u32>("  ", "Batch").is_err());
        assert_eq!(
            parse_required_uint::<u32>("0", "Batch"),
            Err("Batch must be a positive integer".to_owned())
        );

        assert_eq!(parse_signed_or_zero::<i32>("", "Priority"), Ok(0));
        assert_eq!(parse_signed_or_zero::<i32>(" -5 ", "Priority"), Ok(-5));
        assert!(parse_signed_or_zero::<i32>("1.5", "Priority").is_err());

        assert_eq!(parse_signed_or_zero::<i64>("", "Position"), Ok(0));
        assert_eq!(parse_signed_or_zero::<i64>(" 12 ", "Position"), Ok(12));
        assert_eq!(parse_signed_or_zero::<i64>("-99", "Position"), Ok(-99));
        assert!(parse_signed_or_zero::<i64>("not-int", "Position").is_err());
    }
}
