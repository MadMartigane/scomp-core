//! Reading, scanning, and rewriting `[workspace.package].version` in the root `Cargo.toml`.

use std::fs;
use std::ops::Range;
use std::path::Path;

use super::semver::Version;

/// Name of the root `Cargo.toml` section holding the centralized workspace version.
const WORKSPACE_PACKAGE_SECTION: &str = "workspace.package";

/// Reads the raw content of the root `Cargo.toml` manifest. Read errors carry the
/// manifest path as context so every caller reports the same message, whether it only
/// needs the parsed version or the full content needed for rewriting and rollback.
pub(super) fn read_manifest_content(root: &Path) -> Result<String, String> {
    let manifest_path = root.join("Cargo.toml");
    fs::read_to_string(&manifest_path)
        .map_err(|error| format!("failed to read {}: {error}", manifest_path.display()))
}

/// Extracts and parses the `version` value of the `[workspace.package]` section of a
/// root `Cargo.toml` content.
pub(super) fn parse_workspace_version(content: &str) -> Result<Version, String> {
    let span = find_workspace_version_span(content)?;
    let value = content
        .get(span)
        .ok_or_else(|| "invalid version span in Cargo.toml".to_owned())?;
    Version::parse(value)
}

/// Rewrites the `version = "..."` line inside the `[workspace.package]` section of a
/// root `Cargo.toml` content, preserving every other byte: line endings, comments, and
/// any `version` entries in other sections such as `[workspace.dependencies]` or
/// `[package]` are left untouched.
pub(super) fn rewrite_workspace_version(
    content: &str,
    new_version: &Version,
) -> Result<String, String> {
    let span = find_workspace_version_span(content)?;
    let prefix = content
        .get(..span.start)
        .ok_or_else(|| "invalid version span start in Cargo.toml".to_owned())?;
    let suffix = content
        .get(span.end..)
        .ok_or_else(|| "invalid version span end in Cargo.toml".to_owned())?;
    Ok(format!("{prefix}{new_version}{suffix}"))
}

enum SectionHeader<'a> {
    Table(&'a str),
    Array(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MultilineString {
    None,
    Basic,
    Literal,
}

/// Locates the byte span of the single `version = "..."` value inside the
/// `[workspace.package]` section, skipping multiline strings and nested arrays/tables.
fn find_workspace_version_span(content: &str) -> Result<Range<usize>, String> {
    let mut in_workspace_package = false;
    let mut multiline = MultilineString::None;
    let mut nesting_depth: usize = 0;
    let mut matches: Vec<Range<usize>> = Vec::new();
    let mut offset: usize = 0;

    for line in content.split_inclusive('\n') {
        let line_offset = offset;
        offset += line.len();

        if multiline == MultilineString::None && nesting_depth == 0 {
            if line.trim_start().starts_with('[') {
                match section_header(line) {
                    Some(SectionHeader::Table(name)) => {
                        in_workspace_package = name.trim() == WORKSPACE_PACKAGE_SECTION;
                        continue;
                    }
                    Some(SectionHeader::Array(name)) => {
                        if name.trim() == WORKSPACE_PACKAGE_SECTION {
                            return Err(format!(
                                "expected table `[{WORKSPACE_PACKAGE_SECTION}]`, found array-of-tables `[[{WORKSPACE_PACKAGE_SECTION}]]`"
                            ));
                        }
                        in_workspace_package = false;
                        continue;
                    }
                    None => {
                        return Err(format!(
                            "invalid section header in Cargo.toml: {}",
                            line.trim()
                        ));
                    }
                }
            }
            if in_workspace_package && let Some(rel) = parse_version_line(line)? {
                matches.push((line_offset + rel.start)..(line_offset + rel.end));
            }
        }

        scan_toml_state(line, &mut multiline, &mut nesting_depth);
    }

    match matches.as_slice() {
        [] => Err(format!(
            "no `version = \"...\"` line found in the `[{WORKSPACE_PACKAGE_SECTION}]` section of Cargo.toml"
        )),
        [span] => Ok(span.clone()),
        _ => Err(format!(
            "found {} `version = ...` lines in the `[{WORKSPACE_PACKAGE_SECTION}]` section of Cargo.toml; expected exactly one",
            matches.len()
        )),
    }
}

/// Returns true if `rest` contains only whitespace or a `#` trailing comment.
fn is_trailing_comment_or_ws(rest: &str) -> bool {
    let trimmed = rest.trim_start();
    trimmed.is_empty() || trimmed.starts_with('#')
}

/// Parses a `[table]` or `[[array-of-tables]]` header line. Rejects trailing content
/// other than whitespace and `#` comments after the closing bracket(s).
fn section_header(line: &str) -> Option<SectionHeader<'_>> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix("[[") {
        let end = rest.find("]]")?;
        let name = rest.get(..end)?;
        let trailing = rest.get(end + 2..)?;
        is_trailing_comment_or_ws(trailing).then_some(SectionHeader::Array(name))
    } else {
        let rest = trimmed.strip_prefix('[')?;
        let end = rest.find(']')?;
        let name = rest.get(..end)?;
        let trailing = rest.get(end + 1..)?;
        is_trailing_comment_or_ws(trailing).then_some(SectionHeader::Table(name))
    }
}

/// If `line` is a `version = <string>` assignment, returns the byte range of the string
/// contents (without quotes) within `line`. Both basic (`"..."`) and literal (`'...'`)
/// single-line TOML strings are accepted; `version.workspace = true` style keys are
/// ignored. Triple-quoted strings, unterminated/mismatched quotes, and trailing
/// non-comment content are rejected.
fn parse_version_line(line: &str) -> Result<Option<Range<usize>>, String> {
    let Some(after_key) = line.trim_start().strip_prefix("version") else {
        return Ok(None);
    };
    let Some(after_eq) = after_key.trim_start().strip_prefix('=') else {
        return Ok(None);
    };
    let after_eq_ws = after_eq.trim_start();
    if after_eq_ws.starts_with("\"\"\"") || after_eq_ws.starts_with("'''") {
        return Err(format!(
            "multiline string is not supported for `version` in `[{WORKSPACE_PACKAGE_SECTION}]`"
        ));
    }
    let Some(quote) = after_eq_ws
        .as_bytes()
        .first()
        .copied()
        .filter(|&b| b == b'"' || b == b'\'')
    else {
        return Ok(None);
    };
    let quote_char = char::from(quote);
    let after_open = after_eq_ws.get(1..).unwrap_or("");
    let Some(close_rel) = after_open.find(quote_char) else {
        return Err(format!(
            "unterminated string in `version` line of `[{WORKSPACE_PACKAGE_SECTION}]`"
        ));
    };
    let trailing = after_open.get(close_rel + 1..).unwrap_or("");
    if !is_trailing_comment_or_ws(trailing) {
        return Err(format!(
            "unexpected trailing content after `version` value in `[{WORKSPACE_PACKAGE_SECTION}]`"
        ));
    }
    let start = line.len() - after_open.len();
    let end = start + close_rel;
    Ok(Some(start..end))
}

/// Updates multiline-string and bracket/brace nesting state after scanning `line`.
fn scan_toml_state(line: &str, multiline: &mut MultilineString, nesting_depth: &mut usize) {
    let bytes = line.as_bytes();
    let mut i: usize = 0;

    while i < bytes.len() {
        match *multiline {
            MultilineString::Basic => {
                if bytes.get(i) == Some(&b'\\') {
                    i += 2;
                    continue;
                }
                if bytes.get(i..i + 3) == Some(b"\"\"\"") {
                    *multiline = MultilineString::None;
                    i += 3;
                    continue;
                }
                i += 1;
            }
            MultilineString::Literal => {
                if bytes.get(i..i + 3) == Some(b"'''") {
                    *multiline = MultilineString::None;
                    i += 3;
                    continue;
                }
                i += 1;
            }
            MultilineString::None => match bytes.get(i) {
                Some(b'#') => break,
                Some(b'"') if bytes.get(i..i + 3) == Some(b"\"\"\"") => {
                    *multiline = MultilineString::Basic;
                    i += 3;
                }
                Some(b'\'') if bytes.get(i..i + 3) == Some(b"'''") => {
                    *multiline = MultilineString::Literal;
                    i += 3;
                }
                Some(b'"') => {
                    i += 1;
                    while i < bytes.len() {
                        match bytes.get(i) {
                            Some(b'\\') => i += 2,
                            Some(b'"') => {
                                i += 1;
                                break;
                            }
                            _ => i += 1,
                        }
                    }
                }
                Some(b'\'') => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes.get(i) == Some(&b'\'') {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                }
                Some(b'[' | b'{') => {
                    *nesting_depth += 1;
                    i += 1;
                }
                Some(b']' | b'}') => {
                    *nesting_depth = nesting_depth.saturating_sub(1);
                    i += 1;
                }
                _ => i += 1,
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const SAMPLE_MANIFEST: &str = r#"[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "MIT"

[workspace.dependencies]
serde = { version = "1.0.230", features = ["derive"] }
tokio = { version = "1.54.1" }
toml = "1.2.3"

[package]
name = "example"
version = "9.9.9"
"#;

    const SAMPLE_MANIFEST_BUMPED: &str = r#"[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
version = "0.2.0"
edition = "2024"
license = "MIT"

[workspace.dependencies]
serde = { version = "1.0.230", features = ["derive"] }
tokio = { version = "1.54.1" }
toml = "1.2.3"

[package]
name = "example"
version = "9.9.9"
"#;

    #[test]
    fn rewrites_only_workspace_package_version() {
        let rewritten =
            rewrite_workspace_version(SAMPLE_MANIFEST, &Version::parse("0.2.0").unwrap()).unwrap();
        assert_eq!(rewritten, SAMPLE_MANIFEST_BUMPED);
    }

    #[test]
    fn rewrite_preserves_crlf_line_endings() {
        let content = "[workspace.package]\r\nversion = \"0.1.0\"\r\nedition = \"2024\"\r\n";
        let rewritten =
            rewrite_workspace_version(content, &Version::parse("0.2.0").unwrap()).unwrap();
        assert_eq!(
            rewritten,
            "[workspace.package]\r\nversion = \"0.2.0\"\r\nedition = \"2024\"\r\n"
        );
    }

    #[test]
    fn rewrite_preserves_trailing_comment_and_single_quotes() {
        let content = "[workspace.package]\nversion = '0.1.0' # workspace version\n";
        let rewritten =
            rewrite_workspace_version(content, &Version::parse("0.2.0").unwrap()).unwrap();
        assert_eq!(
            rewritten,
            "[workspace.package]\nversion = '0.2.0' # workspace version\n"
        );
    }

    #[test]
    fn rewrite_requires_exactly_one_version_line_in_workspace_package() {
        let missing = "[workspace]\nmembers = []\n\n[workspace.dependencies]\nserde = \"1.0.0\"\n";
        assert!(rewrite_workspace_version(missing, &Version::parse("1.0.0").unwrap()).is_err());
        let ambiguous = "[workspace.package]\nversion = \"0.1.0\"\nversion = \"0.1.1\"\n";
        assert!(rewrite_workspace_version(ambiguous, &Version::parse("1.0.0").unwrap()).is_err());
    }

    #[test]
    fn parses_workspace_version_from_manifest() {
        let version = parse_workspace_version(SAMPLE_MANIFEST).unwrap();
        assert_eq!(version.to_string(), "0.1.0");
        assert!(parse_workspace_version("[workspace]\nmembers = []\n").is_err());
    }

    #[test]
    fn rejects_array_of_tables_workspace_package() {
        let content = "[[workspace.package]]\nversion = \"0.1.0\"\n";
        assert!(parse_workspace_version(content).is_err());
    }

    #[test]
    fn accepts_section_header_with_trailing_comment() {
        let content = "[workspace.package] # comment\nversion = \"0.1.0\"\n";
        assert_eq!(
            parse_workspace_version(content).unwrap().to_string(),
            "0.1.0"
        );
    }

    #[test]
    fn ignores_version_workspace_true() {
        let content = "[workspace.package]\nversion.workspace = true\n";
        assert!(parse_workspace_version(content).is_err());
    }

    #[test]
    fn rejects_unterminated_and_mismatched_quotes() {
        let unterminated = "[workspace.package]\nversion = \"0.1.0\n";
        assert!(parse_workspace_version(unterminated).is_err());
        let mismatched = "[workspace.package]\nversion = \"0.1.0'\n";
        assert!(parse_workspace_version(mismatched).is_err());
    }

    #[test]
    fn handles_manifest_without_trailing_newline() {
        let content = "[workspace.package]\nversion = \"0.1.0\"";
        let rewritten =
            rewrite_workspace_version(content, &Version::parse("0.2.0").unwrap()).unwrap();
        assert_eq!(rewritten, "[workspace.package]\nversion = \"0.2.0\"");
    }

    #[test]
    fn reports_missing_manifest_file_error() {
        let missing = Path::new("/nonexistent-scomp-xtask-bump-dir");
        let err = read_manifest_content(missing).unwrap_err();
        assert!(err.contains("failed to read"));
    }

    #[test]
    fn ignores_section_header_inside_multiline_string() {
        let content = r#"[workspace]
description = """
[workspace.package]
version = "9.9.9"
"""

[workspace.package]
version = "0.1.0"
"#;
        assert_eq!(
            parse_workspace_version(content).unwrap().to_string(),
            "0.1.0"
        );
    }

    #[test]
    fn ignores_nested_brackets_inside_multiline_array() {
        let content = r#"[workspace]
matrix = [
  ["nested"],
]

[workspace.package]
version = "0.1.0"
"#;
        assert_eq!(
            parse_workspace_version(content).unwrap().to_string(),
            "0.1.0"
        );
    }

    #[test]
    fn rejects_trailing_garbage_after_header_and_version() {
        let bad_header = "[workspace.package] trailing\nversion = \"0.1.0\"\n";
        assert!(parse_workspace_version(bad_header).is_err());

        let bad_value = "[workspace.package]\nversion = \"0.1.0\" trailing\n";
        assert!(parse_workspace_version(bad_value).is_err());
    }

    #[test]
    fn rejects_triple_quoted_version_value() {
        let basic = "[workspace.package]\nversion = \"\"\"0.1.0\"\"\"\n";
        assert!(parse_workspace_version(basic).is_err());

        let literal = "[workspace.package]\nversion = '''0.1.0'''\n";
        assert!(parse_workspace_version(literal).is_err());
    }
}
