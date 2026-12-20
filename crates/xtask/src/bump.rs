//! SemVer version inspection and bumping for `cargo xtask version` / `cargo xtask bump`.
//!
//! The implementation is std-only on purpose: the workspace version is the single
//! `version` entry of the root `Cargo.toml` `[workspace.package]` section, inherited by
//! every crate via `version.workspace = true`. `cargo xtask bump` rewrites that one line
//! and lets Cargo regenerate `Cargo.lock` itself; the lockfile is never edited textually
//! because external dependencies can share the same version string.

use std::cmp::Ordering;
use std::fmt;
use std::fs;
use std::ops::Range;
use std::path::Path;

/// Name of the root `Cargo.toml` section holding the centralized workspace version.
const WORKSPACE_PACKAGE_SECTION: &str = "workspace.package";

/// A strict SemVer 2.0 version: `MAJOR.MINOR.PATCH` with optional pre-release and build
/// metadata. Core numeric identifiers have no leading zeros; pre-release numeric
/// identifiers have no leading zeros either, while build metadata may.
///
/// Equality follows SemVer precedence (see `Ord`): build metadata is ignored, so two
/// versions that differ only in build metadata compare equal. `PartialEq` is implemented
/// through `Ord::cmp` so equality can never drift out of sync with ordering.
#[derive(Debug, Clone)]
pub(crate) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<String>,
    build: Vec<String>,
}

impl Version {
    /// Parses a strict SemVer 2.0 version string.
    pub(crate) fn parse(text: &str) -> Result<Version, String> {
        let (head, build) = match text.split_once('+') {
            Some((head, build)) => (head, Some(build)),
            None => (text, None),
        };
        let (core, pre) = match head.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (head, None),
        };
        let mut parts = core.split('.');
        let (Some(major), Some(minor), Some(patch), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(format!(
                "invalid version '{text}': expected MAJOR.MINOR.PATCH"
            ));
        };
        let pre = match pre {
            Some(list) => parse_identifier_list(list, "pre-release", text, true)?,
            None => Vec::new(),
        };
        let build = match build {
            Some(list) => parse_identifier_list(list, "build metadata", text, false)?,
            None => Vec::new(),
        };
        Ok(Version {
            major: parse_core_number(text, major)?,
            minor: parse_core_number(text, minor)?,
            patch: parse_core_number(text, patch)?,
            pre,
            build,
        })
    }

    /// Builds a plain release version without pre-release or build metadata.
    fn release(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
            pre: Vec::new(),
            build: Vec::new(),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        if !self.build.is_empty() {
            write!(f, "+{}", self.build.join("."))?;
        }
        Ok(())
    }
}

/// SemVer 2.0 precedence: core numbers first, then pre-release (a release outranks its
/// pre-releases); build metadata is ignored for precedence.
impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| compare_pre_release(&self.pre, &other.pre))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// SemVer 2.0 equality, consistent with `Ord`: build metadata does not affect precedence,
/// so versions that differ only in build metadata are equal. Delegating to `cmp` keeps
/// equality and ordering consistent by construction (`a == b` exactly when
/// `a.cmp(b) == Ordering::Equal`).
impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

/// Computes the next version for `target`. Explicit targets must be strictly greater
/// than the current version; arithmetic bumps always produce a greater version.
pub(crate) fn next_version(current: &Version, target: BumpTarget) -> Result<Version, String> {
    let bumped = match target {
        BumpTarget::Major => Version::release(
            current
                .major
                .checked_add(1)
                .ok_or_else(|| "major version overflow".to_owned())?,
            0,
            0,
        ),
        BumpTarget::Minor => Version::release(
            current.major,
            current
                .minor
                .checked_add(1)
                .ok_or_else(|| "minor version overflow".to_owned())?,
            0,
        ),
        BumpTarget::Patch => Version::release(
            current.major,
            current.minor,
            current
                .patch
                .checked_add(1)
                .ok_or_else(|| "patch version overflow".to_owned())?,
        ),
        BumpTarget::Explicit(version) => {
            if version <= *current {
                return Err(format!(
                    "target version {version} is not greater than the current version {current}"
                ));
            }
            version
        }
    };
    Ok(bumped)
}

/// The kind of version bump requested on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BumpTarget {
    /// `M+1.0.0`
    Major,
    /// `M.m+1.0`
    Minor,
    /// `M.m.p+1`
    Patch,
    /// An explicit strict SemVer version, which must be greater than the current one.
    Explicit(Version),
}

impl BumpTarget {
    /// Parses `major`, `minor`, `patch`, or an explicit strict SemVer version.
    pub(crate) fn parse(text: &str) -> Result<BumpTarget, String> {
        match text {
            "major" => Ok(BumpTarget::Major),
            "minor" => Ok(BumpTarget::Minor),
            "patch" => Ok(BumpTarget::Patch),
            _ => match Version::parse(text) {
                Ok(version) => Ok(BumpTarget::Explicit(version)),
                Err(error) => Err(format!(
                    "invalid bump target '{text}': expected 'major', 'minor', 'patch', or a strict SemVer version such as 1.2.3 ({error})"
                )),
            },
        }
    }
}

/// Reads the raw content of the root `Cargo.toml` manifest. Read errors carry the
/// manifest path as context so every caller reports the same message, whether it only
/// needs the parsed version or the full content needed for rewriting and rollback.
pub(crate) fn read_manifest_content(root: &Path) -> Result<String, String> {
    let manifest_path = root.join("Cargo.toml");
    fs::read_to_string(&manifest_path)
        .map_err(|error| format!("failed to read {}: {error}", manifest_path.display()))
}

/// Reads the current workspace version from the root `Cargo.toml`
/// `[workspace.package]` section.
pub(crate) fn read_workspace_version(root: &Path) -> Result<Version, String> {
    let content = read_manifest_content(root)?;
    parse_workspace_version(&content)
}

/// Extracts and parses the `version` value of the `[workspace.package]` section of a
/// root `Cargo.toml` content.
pub(crate) fn parse_workspace_version(content: &str) -> Result<Version, String> {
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
pub(crate) fn rewrite_workspace_version(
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

/// Parses one numeric core identifier (`MAJOR`, `MINOR`, or `PATCH`).
fn parse_core_number(text: &str, part: &str) -> Result<u64, String> {
    if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "invalid version '{text}': '{part}' is not a non-negative integer"
        ));
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(format!(
            "invalid version '{text}': numeric identifier '{part}' must not have leading zeros"
        ));
    }
    part.parse::<u64>()
        .map_err(|_| format!("invalid version '{text}': numeric identifier '{part}' is too large"))
}

/// Parses a dot-separated identifier list (the pre-release or build metadata section of
/// a version). When `numeric_no_leading_zeros` is set (pre-release), all-digit
/// identifiers must not have leading zeros, per semver.org 2.0.
fn parse_identifier_list(
    list: &str,
    label: &str,
    text: &str,
    numeric_no_leading_zeros: bool,
) -> Result<Vec<String>, String> {
    let mut identifiers = Vec::new();
    for identifier in list.split('.') {
        if identifier.is_empty() {
            return Err(format!(
                "invalid version '{text}': empty {label} identifier"
            ));
        }
        if !identifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(format!(
                "invalid version '{text}': {label} identifier '{identifier}' must contain only ASCII alphanumerics and hyphens"
            ));
        }
        if numeric_no_leading_zeros
            && is_numeric(identifier)
            && identifier.len() > 1
            && identifier.starts_with('0')
        {
            return Err(format!(
                "invalid version '{text}': numeric {label} identifier '{identifier}' must not have leading zeros"
            ));
        }
        identifiers.push(identifier.to_owned());
    }
    Ok(identifiers)
}

fn is_numeric(identifier: &str) -> bool {
    !identifier.is_empty() && identifier.chars().all(|c| c.is_ascii_digit())
}

/// Compares two pre-release identifier lists following semver.org 2.0 section 11.
fn compare_pre_release(left: &[String], right: &[String]) -> Ordering {
    match (left.is_empty(), right.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (left_id, right_id) in left.iter().zip(right.iter()) {
                let ordering = compare_identifier(left_id, right_id);
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            left.len().cmp(&right.len())
        }
    }
}

/// Compares two pre-release identifiers: numeric identifiers compare numerically (they
/// have no leading zeros, so length then lexical order matches numeric order), numeric
/// identifiers rank below alphanumeric ones, and alphanumeric identifiers compare
/// lexically in ASCII order.
fn compare_identifier(left: &str, right: &str) -> Ordering {
    match (is_numeric(left), is_numeric(right)) {
        (true, true) => left.len().cmp(&right.len()).then_with(|| left.cmp(right)),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => left.cmp(right),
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
    fn parses_valid_semver() {
        assert_eq!(Version::parse("0.1.0").unwrap().to_string(), "0.1.0");
        assert_eq!(Version::parse("10.20.30").unwrap().to_string(), "10.20.30");
        assert_eq!(
            Version::parse("1.2.3-alpha.1+build.5").unwrap().to_string(),
            "1.2.3-alpha.1+build.5"
        );
        assert_eq!(
            Version::parse("1.0.0-x-y-z.-").unwrap().to_string(),
            "1.0.0-x-y-z.-"
        );
        // Build metadata may carry leading zeros; pre-release numeric identifiers may not.
        assert_eq!(
            Version::parse("1.0.0+001").unwrap().to_string(),
            "1.0.0+001"
        );
        assert_eq!(
            Version::parse("1.0.0-alpha.0").unwrap().to_string(),
            "1.0.0-alpha.0"
        );
    }

    #[test]
    fn rejects_invalid_semver() {
        for invalid in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "1.2.a",
            "1.2.3-",
            "1.2.3+",
            "1.2.3-alpha..1",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-01",
            "1.2.3-alpha_1",
            "1.2.3+build_1",
            " 1.2.3",
            "1.2.3 ",
            "1.2.3 alpha",
        ] {
            assert!(
                Version::parse(invalid).is_err(),
                "expected '{invalid}' to be rejected"
            );
        }
    }

    #[test]
    fn bumps_major_minor_patch() {
        let current = Version::parse("1.2.3").unwrap();
        assert_eq!(
            next_version(&current, BumpTarget::Major)
                .unwrap()
                .to_string(),
            "2.0.0"
        );
        assert_eq!(
            next_version(&current, BumpTarget::Minor)
                .unwrap()
                .to_string(),
            "1.3.0"
        );
        assert_eq!(
            next_version(&current, BumpTarget::Patch)
                .unwrap()
                .to_string(),
            "1.2.4"
        );
        let current = Version::parse("0.1.0").unwrap();
        assert_eq!(
            next_version(&current, BumpTarget::Major)
                .unwrap()
                .to_string(),
            "1.0.0"
        );
        assert_eq!(
            next_version(&current, BumpTarget::Minor)
                .unwrap()
                .to_string(),
            "0.2.0"
        );
        assert_eq!(
            next_version(&current, BumpTarget::Patch)
                .unwrap()
                .to_string(),
            "0.1.1"
        );
    }

    #[test]
    fn arithmetic_bump_drops_prerelease_and_build() {
        let current = Version::parse("1.2.3-rc.1+build.7").unwrap();
        assert_eq!(
            next_version(&current, BumpTarget::Patch)
                .unwrap()
                .to_string(),
            "1.2.4"
        );
        assert_eq!(
            next_version(&current, BumpTarget::Minor)
                .unwrap()
                .to_string(),
            "1.3.0"
        );
        assert_eq!(
            next_version(&current, BumpTarget::Major)
                .unwrap()
                .to_string(),
            "2.0.0"
        );
    }

    #[test]
    fn parses_bump_targets() {
        assert_eq!(BumpTarget::parse("major").unwrap(), BumpTarget::Major);
        assert_eq!(BumpTarget::parse("minor").unwrap(), BumpTarget::Minor);
        assert_eq!(BumpTarget::parse("patch").unwrap(), BumpTarget::Patch);
        assert_eq!(
            BumpTarget::parse("1.2.3").unwrap(),
            BumpTarget::Explicit(Version::parse("1.2.3").unwrap())
        );
        assert!(BumpTarget::parse("foo").is_err());
        assert!(BumpTarget::parse("1.2").is_err());
        assert!(BumpTarget::parse("Major").is_err());
    }

    #[test]
    fn explicit_version_must_be_strictly_greater() {
        let current = Version::parse("0.1.0").unwrap();
        let bumped = next_version(
            &current,
            BumpTarget::Explicit(Version::parse("0.2.0").unwrap()),
        )
        .unwrap();
        assert_eq!(bumped.to_string(), "0.2.0");
        // Equal and lower explicit versions are rejected.
        assert!(
            next_version(
                &current,
                BumpTarget::Explicit(Version::parse("0.1.0").unwrap())
            )
            .is_err()
        );
        assert!(
            next_version(
                &current,
                BumpTarget::Explicit(Version::parse("0.0.9").unwrap())
            )
            .is_err()
        );
        // A pre-release ranks below its release, and build metadata is ignored.
        let release = Version::parse("1.0.0").unwrap();
        assert!(
            next_version(
                &release,
                BumpTarget::Explicit(Version::parse("1.0.0-rc.1").unwrap())
            )
            .is_err()
        );
        let prerelease = Version::parse("1.0.0-rc.1").unwrap();
        assert!(
            next_version(
                &prerelease,
                BumpTarget::Explicit(Version::parse("1.0.0").unwrap())
            )
            .is_ok()
        );
        let with_build = Version::parse("1.0.0+build.1").unwrap();
        assert!(
            next_version(
                &with_build,
                BumpTarget::Explicit(Version::parse("1.0.0").unwrap())
            )
            .is_err()
        );
    }

    #[test]
    fn semver_precedence_ordering() {
        // Ordering chain from semver.org 2.0 section 11.
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
        ];
        for pair in ordered.windows(2) {
            let (lower, higher) = (&pair[0], &pair[1]);
            assert!(
                Version::parse(lower).unwrap() < Version::parse(higher).unwrap(),
                "expected {lower} < {higher}"
            );
        }
        // Numeric identifiers compare numerically, not lexically.
        assert!(Version::parse("1.0.0-beta.2").unwrap() < Version::parse("1.0.0-beta.11").unwrap());
        // Numeric identifiers rank below alphanumeric ones.
        assert!(Version::parse("1.0.0-1").unwrap() < Version::parse("1.0.0-alpha").unwrap());
    }

    #[test]
    fn equality_is_consistent_with_ordering() {
        // SemVer precedence ignores build metadata, so equality must ignore it too:
        // `a == b` holds exactly when `a.cmp(&b) == Ordering::Equal`.
        let samples = [
            "1.0.0",
            "1.0.0+build.1",
            "1.0.0+build.2",
            "1.0.0-rc.1",
            "1.0.0-rc.1+build.9",
            "1.0.0-rc.2",
            "2.0.0",
        ];
        for left in &samples {
            for right in &samples {
                let a = Version::parse(left).unwrap();
                let b = Version::parse(right).unwrap();
                assert_eq!(
                    a == b,
                    a.cmp(&b) == Ordering::Equal,
                    "equality/ordering mismatch for '{left}' vs '{right}'"
                );
            }
        }
        // Build metadata alone never affects equality.
        assert_eq!(
            Version::parse("1.0.0+build.1").unwrap(),
            Version::parse("1.0.0+build.2").unwrap()
        );
        assert_eq!(
            Version::parse("1.0.0-rc.1+build.1").unwrap(),
            Version::parse("1.0.0-rc.1+build.2").unwrap()
        );
        // Pre-release differences still do.
        assert_ne!(
            Version::parse("1.0.0+build.1").unwrap(),
            Version::parse("1.0.0-rc.1+build.1").unwrap()
        );
    }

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
    fn rejects_u64_max_overflow() {
        let max_major = Version::parse(&format!("{}.0.0", u64::MAX)).unwrap();
        assert!(next_version(&max_major, BumpTarget::Major).is_err());

        let max_minor = Version::parse(&format!("0.{}.0", u64::MAX)).unwrap();
        assert!(next_version(&max_minor, BumpTarget::Minor).is_err());

        let max_patch = Version::parse(&format!("0.0.{}", u64::MAX)).unwrap();
        assert!(next_version(&max_patch, BumpTarget::Patch).is_err());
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
