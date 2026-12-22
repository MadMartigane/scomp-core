//! Pure SemVer 2.0 parsing, precedence ordering, and bump calculation.

use std::cmp::Ordering;
use std::fmt;

/// A strict SemVer 2.0 version: `MAJOR.MINOR.PATCH` with optional pre-release and build
/// metadata. Core numeric identifiers have no leading zeros; pre-release numeric
/// identifiers have no leading zeros either, while build metadata may.
///
/// Equality follows SemVer precedence (see `Ord`): build metadata is ignored, so two
/// versions that differ only in build metadata compare equal. `PartialEq` is implemented
/// through `Ord::cmp` so equality can never drift out of sync with ordering.
#[derive(Debug, Clone)]
pub(super) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<String>,
    build: Vec<String>,
}

impl Version {
    /// Parses a strict SemVer 2.0 version string.
    pub(super) fn parse(text: &str) -> Result<Version, String> {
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
pub(super) fn next_version(current: &Version, target: BumpTarget) -> Result<Version, String> {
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
pub(super) enum BumpTarget {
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
    pub(super) fn parse(text: &str) -> Result<BumpTarget, String> {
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
    fn rejects_u64_max_overflow() {
        let max_major = Version::parse(&format!("{}.0.0", u64::MAX)).unwrap();
        assert!(next_version(&max_major, BumpTarget::Major).is_err());

        let max_minor = Version::parse(&format!("0.{}.0", u64::MAX)).unwrap();
        assert!(next_version(&max_minor, BumpTarget::Minor).is_err());

        let max_patch = Version::parse(&format!("0.0.{}", u64::MAX)).unwrap();
        assert!(next_version(&max_patch, BumpTarget::Patch).is_err());
    }
}
