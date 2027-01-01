//! Relative symlink helpers for the isolated harness home directories of
//! `just init` (used by the `harnesses` module): safely and idempotently
//! ensure `home/<link_name>` points at a relative target — create it when
//! missing, keep a matching link untouched, replace a stale link atomically,
//! and leave existing real files or directories untouched (warned about).

use std::io::Write;
use std::path::Path;

#[cfg(unix)]
use std::fs;

use crate::Result;

/// Outcome of ensuring a relative symlink inside an isolated harness home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SymlinkOutcome {
    /// Symlink exists and points to the expected target.
    Ready,
    /// Symlink creation was skipped with a user-facing reason.
    Skipped(&'static str),
}

/// Atomically replace an existing symlink at `link_path` so it points to
/// `target` without leaving a gap where `link_path` is missing.
#[cfg(unix)]
fn replace_symlink_atomic(
    home: &Path,
    link_name: &str,
    link_path: &Path,
    target: &str,
) -> Result<()> {
    use std::io::ErrorKind;
    use std::os::unix::fs::symlink;

    const MAX_ATTEMPTS: u32 = 16;
    let pid = std::process::id();
    let mut tmp_path = None;
    for attempt in 0..MAX_ATTEMPTS {
        let candidate = home.join(format!(".{link_name}.tmp.{pid}.{attempt}"));
        match symlink(target, &candidate) {
            Ok(()) => {
                tmp_path = Some(candidate);
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists && attempt + 1 < MAX_ATTEMPTS => {}
            Err(err) => return Err(err.into()),
        }
    }
    let tmp_path = tmp_path.ok_or_else(|| {
        format!(
            "failed to allocate temporary symlink for '{}'",
            link_path.display()
        )
    })?;
    if let Err(err) = fs::rename(&tmp_path, link_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

/// Safely and idempotently ensure `home/<link_name>` is a symlink to `target`.
///
/// - Missing path: create the relative symlink.
/// - Existing symlink pointing to `target`: keep untouched.
/// - Existing symlink pointing elsewhere (including dangling): replace it
///   atomically via a temporary symlink and rename.
/// - Existing real file or directory: warn clearly, leave user data untouched,
///   and return [`SymlinkOutcome::Skipped`] with the reason.
/// - Non-Unix platforms: warn and return [`SymlinkOutcome::Skipped`] with the
///   reason.
pub(super) fn ensure_home_symlink<W: Write>(
    writer: &mut W,
    home: &Path,
    link_name: &str,
    target: &str,
) -> Result<SymlinkOutcome> {
    #[cfg(unix)]
    {
        use std::io::ErrorKind;
        use std::os::unix::fs::symlink;

        let link_path = home.join(link_name);
        match link_path.symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                symlink(target, &link_path)?;
                writeln!(
                    writer,
                    "xtask: created symlink '{}' -> '{target}'.",
                    link_path.display()
                )?;
                Ok(SymlinkOutcome::Ready)
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                let current = fs::read_link(&link_path)?;
                if current == Path::new(target) {
                    return Ok(SymlinkOutcome::Ready);
                }
                replace_symlink_atomic(home, link_name, &link_path, target)?;
                writeln!(
                    writer,
                    "xtask: updated symlink '{}' -> '{target}' (was '{}').",
                    link_path.display(),
                    current.display()
                )?;
                Ok(SymlinkOutcome::Ready)
            }
            Ok(_) => {
                writeln!(
                    writer,
                    "xtask: warning: '{}' exists and is not a symlink; leaving it untouched.",
                    link_path.display()
                )?;
                Ok(SymlinkOutcome::Skipped(
                    "home symlink path exists and is not a symlink",
                ))
            }
            Err(err) => Err(err.into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (home, link_name, target);
        writeln!(
            writer,
            "xtask: warning: symlinks are not supported on this platform; skipping '{link_name}' symlink."
        )?;
        Ok(SymlinkOutcome::Skipped(
            "symlinks are not supported on this platform",
        ))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::path::PathBuf;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn ensure_home_symlink_handles_missing_matching_wrong_dangling_and_real_paths() -> Result<()> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir()?;
        let home = temp.path().join("omp-home");
        fs::create_dir_all(&home)?;
        let link_path = home.join(".omp");

        // Missing -> created.
        let mut output = Vec::new();
        assert_eq!(
            ensure_home_symlink(&mut output, &home, ".omp", "../omp")?,
            SymlinkOutcome::Ready
        );
        assert_eq!(fs::read_link(&link_path)?, PathBuf::from("../omp"));

        // Matching -> untouched (no output).
        let mut output = Vec::new();
        assert_eq!(
            ensure_home_symlink(&mut output, &home, ".omp", "../omp")?,
            SymlinkOutcome::Ready
        );
        assert!(output.is_empty(), "expected no-op output: {output:?}");
        assert_eq!(fs::read_link(&link_path)?, PathBuf::from("../omp"));

        // Wrong symlink -> replaced atomically (no leftover temp symlink).
        fs::remove_file(&link_path)?;
        symlink("../other", &link_path)?;
        let mut output = Vec::new();
        assert_eq!(
            ensure_home_symlink(&mut output, &home, ".omp", "../omp")?,
            SymlinkOutcome::Ready
        );
        assert_eq!(fs::read_link(&link_path)?, PathBuf::from("../omp"));
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("updated symlink"), "output: {printed}");
        let entries: Vec<_> = fs::read_dir(&home)?.collect::<std::io::Result<_>>()?;
        assert_eq!(entries.len(), 1, "expected no leftover temp symlink");

        // Dangling symlink -> replaced.
        fs::remove_file(&link_path)?;
        symlink("/does/not/exist/anywhere", &link_path)?;
        let mut output = Vec::new();
        assert_eq!(
            ensure_home_symlink(&mut output, &home, ".omp", "../omp")?,
            SymlinkOutcome::Ready
        );
        assert_eq!(fs::read_link(&link_path)?, PathBuf::from("../omp"));

        // Real directory -> warned and skipped without deleting user data.
        fs::remove_file(&link_path)?;
        fs::create_dir_all(&link_path)?;
        let sentinel = link_path.join("user.txt");
        fs::write(&sentinel, "keep")?;
        let mut output = Vec::new();
        assert_eq!(
            ensure_home_symlink(&mut output, &home, ".omp", "../omp")?,
            SymlinkOutcome::Skipped("home symlink path exists and is not a symlink")
        );
        assert_eq!(fs::read_to_string(&sentinel)?, "keep");
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("not a symlink"), "output: {printed}");

        // Real file -> warned and skipped without deleting user data.
        fs::remove_dir_all(&link_path)?;
        fs::write(&link_path, "real file")?;
        let mut output = Vec::new();
        assert_eq!(
            ensure_home_symlink(&mut output, &home, ".omp", "../omp")?,
            SymlinkOutcome::Skipped("home symlink path exists and is not a symlink")
        );
        assert_eq!(fs::read_to_string(&link_path)?, "real file");
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("not a symlink"), "output: {printed}");

        Ok(())
    }
}
