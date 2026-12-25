//! Detection of external tools on `PATH`.
//!
//! Detect-don't-install (decision D6): this module only checks file existence.
//! It never installs or executes anything.

use std::path::PathBuf;

use crate::Result;

/// A harness known to the init orchestrator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessKind {
    Agy,
    Vibe,
}

impl HarnessKind {
    /// Every harness the init menu offers, in display order.
    pub const ALL: [HarnessKind; 2] = [HarnessKind::Agy, HarnessKind::Vibe];

    /// Command looked up on `PATH` (and shown in the menu).
    pub fn command(self) -> &'static str {
        match self {
            HarnessKind::Agy => "agy",
            HarnessKind::Vibe => "vibe-acp",
        }
    }
}

/// Outcome of the one-shot `PATH` scan.
#[derive(Debug)]
pub struct Detection {
    pub agy: Option<PathBuf>,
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
            HarnessKind::Vibe => self.vibe_acp.as_ref(),
        }
    }
}

/// Scan `dirs` for a regular file named `cmd`; returns the first hit.
///
/// Split out from [`find_on_path`] so tests can use a fabricated search path
/// (environment variables must not be mutated in tests).
pub fn find_in_dirs(cmd: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(cmd))
        .find(|candidate| candidate.is_file())
}

/// Find `cmd` on the process `PATH`, or `None` when absent.
pub fn find_on_path(cmd: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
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
            "git was not found on PATH; it is required by `cargo xtask init`. ",
            "Install git and re-run."
        )
        .into()
    })?;
    Ok(Detection {
        agy: find_on_path("agy"),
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

    #[test]
    fn find_in_dirs_finds_regular_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = dir.path().join("mytool");
        fs::write(&tool, "#!/bin/sh\n").expect("write tool");
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(find_in_dirs("mytool", &dirs), Some(tool));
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
        fs::write(&tool_a, "a").expect("write a");
        fs::write(&tool_b, "b").expect("write b");
        let dirs = vec![first.path().to_path_buf(), second.path().to_path_buf()];
        assert_eq!(find_in_dirs("tool", &dirs), Some(tool_a));
    }

    #[test]
    fn harness_kind_commands_are_stable() {
        assert_eq!(HarnessKind::Agy.command(), "agy");
        assert_eq!(HarnessKind::Vibe.command(), "vibe-acp");
        assert_eq!(HarnessKind::ALL.len(), 2);
    }
}
