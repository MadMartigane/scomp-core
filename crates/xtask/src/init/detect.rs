//! Detection of external tools on `PATH`.
//!
//! Detect-don't-install (decision D6): this module only checks file existence.
//! It never installs or executes anything.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::Result;

/// A harness known to the init orchestrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessKind {
    Agy,
    Omp,
    Vibe,
}

impl HarnessKind {
    /// Every harness the init menu offers, in display order.
    pub const ALL: [HarnessKind; 3] = [HarnessKind::Agy, HarnessKind::Omp, HarnessKind::Vibe];

    /// Command looked up on `PATH` (and shown in the menu).
    pub fn command(self) -> &'static str {
        match self {
            HarnessKind::Agy => "agy",
            HarnessKind::Omp => "omp",
            HarnessKind::Vibe => "vibe-acp",
        }
    }
}

/// Outcome of the one-shot `PATH` scan.
#[derive(Debug)]
pub struct Detection {
    pub agy: Option<PathBuf>,
    pub omp: Option<PathBuf>,
    pub vibe_acp: Option<PathBuf>,
    /// Required tool: [`detect`] fails when `git` is missing.
    pub git: PathBuf,
    pub bun: Option<PathBuf>,
    pub bash: Option<PathBuf>,
}

impl Detection {
    /// `PATH` location of a harness command, when installed.
    pub fn harness_path(&self, kind: HarnessKind) -> Option<&PathBuf> {
        match kind {
            HarnessKind::Agy => self.agy.as_ref(),
            HarnessKind::Omp => self.omp.as_ref(),
            HarnessKind::Vibe => self.vibe_acp.as_ref(),
        }
    }
}

/// Scan `dirs` for a regular file named `cmd` (executable on Unix); returns
/// the first hit.
///
/// Split out from [`find_on_path`] so tests can use a fabricated search path
/// (environment variables must not be mutated in tests).
pub fn find_in_dirs(cmd: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(cmd))
        .find(|candidate| is_executable_file(candidate))
}

/// Return `true` when `path` is a regular file and, on Unix, has at least one
/// execute bit set.
fn is_executable_file(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Return `true` when the deployed `scomp-core` binary exists at
/// `dest/scomp-core` (a regular file).
///
/// `scripts/deploy.sh` installs the binary at `$DEST/scomp-core`, with `$DEST`
/// defaulting to `/opt/scomp-core`; `init` uses this to detect a deployed
/// instance (priority 2 of the context-aware default chain).
pub fn deployed_binary_exists(dest: &Path) -> bool {
    dest.join(crate::BINARY_NAME).is_file()
}

/// Parse `path_var` into non-empty search directories (empty `PATH` entries
/// resolve relative to the current working directory and are skipped).
fn split_path_var(path_var: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect()
}

/// Find `cmd` on the process `PATH`, or `None` when absent.
pub fn find_on_path(cmd: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let dirs = split_path_var(&path_var);
    find_in_dirs(cmd, &dirs)
}

/// Scan `PATH` once for every tool init needs.
///
/// `git` is required: without it the later checkout steps cannot run, so a
/// missing `git` is a hard error with an install hint. `bun` and `bash` are
/// optional; the caller warns and skips the dependent steps.
pub fn detect() -> Result<Detection> {
    let git = find_on_path("git").ok_or_else(|| -> Box<dyn std::error::Error + Send + Sync> {
        concat!(
            "git was not found on PATH; it is required by `just init`. ",
            "Install git and re-run."
        )
        .into()
    })?;
    Ok(Detection {
        agy: find_on_path("agy"),
        omp: find_on_path("omp"),
        vibe_acp: find_on_path("vibe-acp"),
        git,
        bun: find_on_path("bun"),
        bash: find_on_path("bash"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn write_executable(path: &Path, content: &str) {
        fs::write(path, content).expect("write tool");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).expect("metadata").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).expect("chmod");
        }
    }

    #[test]
    fn find_in_dirs_finds_regular_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = dir.path().join("mytool");
        write_executable(&tool, "#!/bin/sh\n");
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(find_in_dirs("mytool", &dirs), Some(tool));
    }

    #[cfg(unix)]
    #[test]
    fn find_in_dirs_ignores_non_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = dir.path().join("mytool");
        fs::write(&tool, "#!/bin/sh\n").expect("write tool");
        let mut perms = fs::metadata(&tool).expect("metadata").permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&tool, perms).expect("chmod");
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(find_in_dirs("mytool", &dirs), None);
    }

    #[test]
    fn split_path_var_filters_empty_segments() {
        let joined = std::env::join_paths([
            PathBuf::from(""),
            PathBuf::from("/usr/bin"),
            PathBuf::from(""),
            PathBuf::from("/bin"),
        ])
        .expect("join_paths");
        assert_eq!(
            split_path_var(&joined),
            vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")]
        );
    }

    #[test]
    fn find_in_dirs_misses_unknown_tool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(find_in_dirs("definitely-not-on-path", &dirs), None);
    }

    #[test]
    fn find_in_dirs_ignores_directories() {
        // A directory named like the tool is not a match (is_file check).
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir(dir.path().join("mytool")).expect("mkdir");
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(find_in_dirs("mytool", &dirs), None);
    }

    #[test]
    fn find_in_dirs_scans_in_order() {
        let first = tempfile::tempdir().expect("tempdir");
        let second = tempfile::tempdir().expect("tempdir");
        let tool_a = first.path().join("tool");
        let tool_b = second.path().join("tool");
        write_executable(&tool_a, "a");
        write_executable(&tool_b, "b");
        let dirs = vec![first.path().to_path_buf(), second.path().to_path_buf()];
        assert_eq!(find_in_dirs("tool", &dirs), Some(tool_a));
    }

    #[test]
    fn harness_kind_commands_are_stable() {
        assert_eq!(HarnessKind::Agy.command(), "agy");
        assert_eq!(HarnessKind::Omp.command(), "omp");
        assert_eq!(HarnessKind::Vibe.command(), "vibe-acp");
        assert_eq!(HarnessKind::ALL.len(), 3);
    }

    #[test]
    fn deployed_binary_exists_matches_deployed_layout() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!deployed_binary_exists(dir.path()));
        fs::write(dir.path().join(crate::BINARY_NAME), "binary").expect("write binary");
        assert!(deployed_binary_exists(dir.path()));
    }
}
