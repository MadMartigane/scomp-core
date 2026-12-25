use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

pub const SUPPORTED_HARNESS_COMMANDS: &[&str] = &["agy", "omp", "vibe-acp"];
pub const DEFAULT_HARNESS_WORKDIR: &str = ".";

const WORKDIR_MAX_CHARS: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum WorkdirError {
    #[error("workdir must not contain NUL bytes")]
    NulByte,
    #[error("workdir must be at most {max} characters")]
    TooLong { max: usize },
    #[error("workdir must be a relative path under the assistant workdir")]
    AbsoluteOrPrefixed,
    #[error("workdir must not contain parent directory traversal ('..')")]
    ParentTraversal,
    #[error("workdir '{0}' is not a directory")]
    NotADirectory(String),
    #[error("workdir '{0}' escapes the assistant workdir via symlink")]
    SymlinkEscape(String),
    #[error("invalid workdir path encoding")]
    InvalidUtf8,
    #[error("failed to access workdir: {0}")]
    Io(#[from] std::io::Error),
}

/// Validates and resolves an optional harness `workdir` relative to `base_workdir`.
///
/// Empty, whitespace-only, or `.` inputs normalize to `None` and resolve to the
/// canonical `base_workdir`. Relative subpaths are normalized with `/` separators
/// and checked against symlink escapes up to the deepest existing ancestor.
pub fn resolve_jailed_workdir(
    base_workdir: &Path,
    raw: Option<&str>,
) -> Result<(Option<String>, PathBuf), WorkdirError> {
    let canonical_base = std::fs::canonicalize(base_workdir)?;
    if !canonical_base.is_dir() {
        return Err(WorkdirError::NotADirectory(
            canonical_base.display().to_string(),
        ));
    }

    let Some(raw) = raw else {
        return Ok((None, canonical_base));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((None, canonical_base));
    }
    if trimmed.contains('\0') {
        return Err(WorkdirError::NulByte);
    }
    if trimmed.chars().count() > WORKDIR_MAX_CHARS {
        return Err(WorkdirError::TooLong {
            max: WORKDIR_MAX_CHARS,
        });
    }

    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(WorkdirError::AbsoluteOrPrefixed);
    }

    let mut segments = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(seg) => {
                let seg_str = seg.to_str().ok_or(WorkdirError::InvalidUtf8)?;
                segments.push(seg_str);
            }
            Component::CurDir => {}
            Component::ParentDir => return Err(WorkdirError::ParentTraversal),
            Component::RootDir | Component::Prefix(_) => {
                return Err(WorkdirError::AbsoluteOrPrefixed);
            }
        }
    }

    if segments.is_empty() {
        return Ok((None, canonical_base));
    }

    let normalized = segments.join("/");
    let mut candidate = canonical_base.clone();
    for seg in &segments {
        candidate.push(seg);
    }

    let mut suffix = Vec::<OsString>::new();
    let mut cursor = Some(candidate.as_path());
    let ancestor = loop {
        let Some(current) = cursor else {
            return Err(WorkdirError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "base workdir no longer exists",
            )));
        };
        if current.symlink_metadata().is_ok() {
            break current;
        }
        if current == canonical_base.as_path() {
            return Err(WorkdirError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "base workdir no longer exists",
            )));
        }
        if let Some(name) = current.file_name() {
            suffix.push(name.to_os_string());
        }
        cursor = current.parent();
    };

    let canonical_ancestor = std::fs::canonicalize(ancestor)?;
    if !canonical_ancestor.starts_with(&canonical_base) {
        return Err(WorkdirError::SymlinkEscape(normalized));
    }
    if !canonical_ancestor.is_dir() {
        return Err(WorkdirError::NotADirectory(normalized));
    }

    let mut resolved = canonical_ancestor;
    for segment in suffix.iter().rev() {
        resolved.push(segment);
    }
    Ok((Some(normalized), resolved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_jailed_workdir_normalizes_empty_and_dot_to_base() {
        let base = tempfile::tempdir().unwrap();
        let canonical_base = std::fs::canonicalize(base.path()).unwrap();

        for input in [None, Some(""), Some("   "), Some("."), Some("./.")] {
            let (norm, resolved) = resolve_jailed_workdir(base.path(), input).unwrap();
            assert_eq!(norm, None, "input={input:?}");
            assert_eq!(resolved, canonical_base, "input={input:?}");
        }
    }

    #[test]
    fn resolve_jailed_workdir_normalizes_relative_subpaths() {
        let base = tempfile::tempdir().unwrap();
        let canonical_base = std::fs::canonicalize(base.path()).unwrap();

        let (norm, resolved) = resolve_jailed_workdir(base.path(), Some("./sub/dir")).unwrap();
        assert_eq!(norm.as_deref(), Some("sub/dir"));
        assert_eq!(resolved, canonical_base.join("sub/dir"));
    }

    #[test]
    fn resolve_jailed_workdir_rejects_invalid_paths_and_files() {
        let base = tempfile::tempdir().unwrap();
        let file_path = base.path().join("regular.txt");
        std::fs::write(&file_path, b"hello").unwrap();

        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("/etc")),
            Err(WorkdirError::AbsoluteOrPrefixed)
        ));
        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("../outside")),
            Err(WorkdirError::ParentTraversal)
        ));
        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("sub/../../outside")),
            Err(WorkdirError::ParentTraversal)
        ));
        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("sub\0bad")),
            Err(WorkdirError::NulByte)
        ));
        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("regular.txt")),
            Err(WorkdirError::NotADirectory(_))
        ));
        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("regular.txt/nested")),
            Err(WorkdirError::NotADirectory(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_jailed_workdir_rejects_symlink_escapes() {
        let base = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = base.path().join("escape_link");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();

        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("escape_link")),
            Err(WorkdirError::SymlinkEscape(_))
        ));
        assert!(matches!(
            resolve_jailed_workdir(base.path(), Some("escape_link/nonexistent")),
            Err(WorkdirError::SymlinkEscape(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_jailed_workdir_returns_canonical_paths_inside_the_jail() {
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let canonical_real = std::fs::canonicalize(&real).unwrap();

        let (_, resolved) = resolve_jailed_workdir(base.path(), Some("link")).unwrap();
        assert_eq!(resolved, canonical_real);
        let (_, resolved) = resolve_jailed_workdir(base.path(), Some("link/child")).unwrap();
        assert_eq!(resolved, canonical_real.join("child"));
    }
}
