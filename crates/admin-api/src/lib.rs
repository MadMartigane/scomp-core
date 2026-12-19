//! Admin HTTP API of Scomp Core: login, API tokens, memory and conversations, plus the embedded UI.
#![forbid(unsafe_code)]

mod assets;
mod auth;
mod router_routes;
mod routes;

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use argon2::Argon2;
use argon2::password_hash::PasswordHasher;
use argon2::password_hash::phc::PasswordHash;
use scomp_storage::Store;

/// Supported ACP harness commands exposed to the Admin UI and enforced by the API.
pub const SUPPORTED_HARNESS_COMMANDS: &[&str] = &["agy", "omp"];

/// Default relative working directory displayed for jailed harnesses.
pub const DEFAULT_HARNESS_WORKDIR: &str = ".";

const WORKDIR_MAX_CHARS: usize = 4096;

/// Errors raised while preparing the admin state or password.
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("password hashing failed: {0}")]
    Hash(String),
    #[error("admin.password_hash is not a valid Argon2 PHC string: {0}")]
    InvalidHash(String),
    #[error("invalid assistant workdir: {0}")]
    InvalidWorkdir(String),
}

/// Errors raised when validating or resolving a jailed harness working directory.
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

    let mut existing_ancestor = None;
    let mut cursor = Some(candidate.as_path());
    while let Some(ancestor) = cursor {
        if ancestor.symlink_metadata().is_ok() {
            existing_ancestor = Some(ancestor);
            break;
        }
        if ancestor == canonical_base.as_path() {
            break;
        }
        cursor = ancestor.parent();
    }

    let ancestor = existing_ancestor.ok_or_else(|| {
        WorkdirError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "base workdir no longer exists",
        ))
    })?;
    let canonical_ancestor = std::fs::canonicalize(ancestor)?;
    if !canonical_ancestor.starts_with(&canonical_base) {
        return Err(WorkdirError::SymlinkEscape(normalized));
    }
    if !canonical_ancestor.is_dir() {
        return Err(WorkdirError::NotADirectory(normalized));
    }

    Ok((Some(normalized), candidate))
}

/// Shared state of the admin API; cheap to clone.
#[derive(Clone)]
pub struct AdminState {
    store: Store,
    password_hash: Option<Arc<str>>,
    sessions: Arc<Mutex<HashMap<String, Instant>>>,
    base_workdir: Arc<PathBuf>,
    harness: Option<(Arc<str>, Arc<dyn scomp_acp_bridge::Harness>)>,
}

impl AdminState {
    /// Builds the state; a configured hash must be a valid PHC string and `base_workdir` must be an existing directory.
    pub fn new(
        store: Store,
        password_hash: Option<String>,
        base_workdir: PathBuf,
    ) -> Result<AdminState, AdminError> {
        if let Some(hash) = &password_hash {
            PasswordHash::new(hash).map_err(|error| AdminError::InvalidHash(error.to_string()))?;
        }
        let canonical_workdir = std::fs::canonicalize(&base_workdir).map_err(|error| {
            AdminError::InvalidWorkdir(format!("{}: {error}", base_workdir.display()))
        })?;
        if !canonical_workdir.is_dir() {
            return Err(AdminError::InvalidWorkdir(format!(
                "{} is not a directory",
                canonical_workdir.display()
            )));
        }
        Ok(AdminState {
            store,
            password_hash: password_hash.map(Arc::from),
            sessions: Arc::default(),
            base_workdir: Arc::new(canonical_workdir),
            harness: None,
        })
    }

    /// Attaches the active ACP harness so conversation history can be replayed via `session/load`.
    #[must_use]
    pub fn with_harness(
        mut self,
        harness_name: Arc<str>,
        harness: Arc<dyn scomp_acp_bridge::Harness>,
    ) -> Self {
        self.harness = Some((harness_name, harness));
        self
    }
}

/// Hashes an admin password into an Argon2id PHC string.
pub fn hash_password(password: &str) -> Result<String, AdminError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|error| AdminError::Hash(error.to_string()))
}

/// Builds the admin router: the JSON API and the embedded UI.
pub fn router(state: AdminState) -> axum::Router {
    axum::Router::new()
        .merge(routes::api(state))
        .merge(assets::router())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("scomp-{prefix}-{}-{id}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn resolve_jailed_workdir_normalizes_empty_and_dot_to_base() {
        let base = TempDir::new("workdir-base");
        let canonical_base = std::fs::canonicalize(&base.path).unwrap();

        for input in [None, Some(""), Some("   "), Some("."), Some("./.")] {
            let (norm, resolved) = resolve_jailed_workdir(&base.path, input).unwrap();
            assert_eq!(norm, None, "input={input:?}");
            assert_eq!(resolved, canonical_base, "input={input:?}");
        }
    }

    #[test]
    fn resolve_jailed_workdir_normalizes_relative_subpaths() {
        let base = TempDir::new("workdir-sub");
        let canonical_base = std::fs::canonicalize(&base.path).unwrap();

        let (norm, resolved) = resolve_jailed_workdir(&base.path, Some("./sub/dir")).unwrap();
        assert_eq!(norm.as_deref(), Some("sub/dir"));
        assert_eq!(resolved, canonical_base.join("sub/dir"));
    }

    #[test]
    fn resolve_jailed_workdir_rejects_invalid_paths_and_files() {
        let base = TempDir::new("workdir-invalid");
        let file_path = base.path.join("regular.txt");
        std::fs::write(&file_path, b"hello").unwrap();

        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("/etc")),
            Err(WorkdirError::AbsoluteOrPrefixed)
        ));
        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("../outside")),
            Err(WorkdirError::ParentTraversal)
        ));
        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("sub/../../outside")),
            Err(WorkdirError::ParentTraversal)
        ));
        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("sub\0bad")),
            Err(WorkdirError::NulByte)
        ));
        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("regular.txt")),
            Err(WorkdirError::NotADirectory(_))
        ));
        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("regular.txt/nested")),
            Err(WorkdirError::NotADirectory(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_jailed_workdir_rejects_symlink_escapes() {
        let base = TempDir::new("workdir-jail");
        let outside = TempDir::new("workdir-outside");
        let link = base.path.join("escape_link");
        std::os::unix::fs::symlink(&outside.path, &link).unwrap();

        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("escape_link")),
            Err(WorkdirError::SymlinkEscape(_))
        ));
        assert!(matches!(
            resolve_jailed_workdir(&base.path, Some("escape_link/nonexistent")),
            Err(WorkdirError::SymlinkEscape(_))
        ));
    }
}
