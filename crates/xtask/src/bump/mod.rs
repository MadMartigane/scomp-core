//! SemVer version inspection and bumping for `cargo xtask version` / `cargo xtask bump`.
//!
//! The implementation is std-only on purpose: the workspace version is the single
//! `version` entry of the root `Cargo.toml` `[workspace.package]` section, inherited by
//! every crate via `version.workspace = true`. `cargo xtask bump` rewrites that one line
//! and lets Cargo regenerate `Cargo.lock` itself; the lockfile is never edited textually
//! because external dependencies can share the same version string.

mod manifest;
mod semver;

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Result, run_checked, step};
use manifest::{parse_workspace_version, read_manifest_content, rewrite_workspace_version};
use semver::{BumpTarget, next_version};

/// Reads the current workspace version from the root `Cargo.toml`
/// `[workspace.package]` section.
pub(crate) fn read_workspace_version(root: &Path) -> std::result::Result<String, String> {
    let content = read_manifest_content(root)?;
    Ok(parse_workspace_version(&content)?.to_string())
}

/// Validates `target`, atomically updates `[workspace.package].version` in `Cargo.toml`,
/// regenerates `Cargo.lock` via `cargo metadata`, and rolls both files back on failure.
pub(crate) fn bump_in(root: &Path, cargo: &OsString, target: &str) -> Result<()> {
    let manifest_path = root.join("Cargo.toml");
    let lock_path = root.join("Cargo.lock");
    // All validation happens before the first write: parse the manifest, resolve the
    // target, and produce the rewritten content while the tree is still untouched.
    let content = read_manifest_content(root)?;
    let current = parse_workspace_version(&content)?;
    let target = BumpTarget::parse(target)?;
    let next = next_version(&current, target)?;
    let rewritten = rewrite_workspace_version(&content, &next)?;

    // Snapshot the lockfile so a failed regeneration can roll both files back.
    // Any read error other than NotFound aborts before modifying Cargo.toml.
    let lock_snapshot = match fs::read(&lock_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!("failed to read {}: {error}", lock_path.display()).into());
        }
    };

    step(&format!("bump workspace version {current} -> {next}"));
    write_file_atomic(&manifest_path, rewritten.as_bytes())?;

    step("regenerate Cargo.lock via cargo metadata");
    let mut metadata = Command::new(cargo);
    metadata
        .args(["metadata", "--format-version", "1"])
        .current_dir(root)
        .stdout(Stdio::null());
    if let Err(error) = run_checked(&mut metadata) {
        let mut rollback_errors: Vec<String> = Vec::new();
        if let Err(restore_err) = write_file_atomic(&manifest_path, content.as_bytes()) {
            rollback_errors.push(format!(
                "failed to restore {}: {restore_err}",
                manifest_path.display()
            ));
        }
        match lock_snapshot {
            Some(snapshot) => {
                if let Err(restore_err) = write_file_atomic(&lock_path, &snapshot) {
                    rollback_errors.push(format!(
                        "failed to restore {}: {restore_err}",
                        lock_path.display()
                    ));
                }
            }
            None => {
                if let Err(remove_err) = fs::remove_file(&lock_path)
                    && remove_err.kind() != ErrorKind::NotFound
                {
                    rollback_errors.push(format!(
                        "failed to remove {}: {remove_err}",
                        lock_path.display()
                    ));
                }
            }
        }
        if rollback_errors.is_empty() {
            return Err(error);
        }
        return Err(format!("{error}; rollback errors: {}", rollback_errors.join("; ")).into());
    }

    println!("xtask: bumped workspace version {current} -> {next}");
    println!(
        "xtask: next steps: update CHANGELOG.md, commit the change, run `git tag v{next}`, then push"
    );
    Ok(())
}

/// Writes `contents` to `path` atomically by creating a unique sibling temp file,
/// syncing its contents, and renaming it over the target.
///
/// On Unix, when `path` already exists as a regular file, its permission mode is
/// preserved on the replacement file.
pub(crate) fn write_file_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[cfg(unix)]
    let existing_mode = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            use std::os::unix::fs::PermissionsExt;
            Some(meta.permissions().mode() & 0o7777)
        }
        _ => None,
    };

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let pid = std::process::id();

    let mut last_error = None;
    for _ in 0..32 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(mode) = existing_mode {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        match options.open(&temp_path) {
            Ok(mut file) => {
                #[cfg(unix)]
                let write_result = if let Some(mode) = existing_mode {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(fs::Permissions::from_mode(mode))
                        .and_then(|()| file.write_all(contents))
                        .and_then(|()| file.sync_all())
                } else {
                    file.write_all(contents).and_then(|()| file.sync_all())
                };
                #[cfg(not(unix))]
                let write_result = file.write_all(contents).and_then(|()| file.sync_all());
                drop(file);
                if let Err(error) = write_result {
                    let _ = fs::remove_file(&temp_path);
                    return Err(format!("failed to write {}: {error}", temp_path.display()).into());
                }
                if let Err(error) = fs::rename(&temp_path, path) {
                    let _ = fs::remove_file(&temp_path);
                    return Err(format!(
                        "failed to rename {} to {}: {error}",
                        temp_path.display(),
                        path.display()
                    )
                    .into());
                }
                return Ok(());
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => {
                return Err(format!(
                    "failed to create temp file {}: {error}",
                    temp_path.display()
                )
                .into());
            }
        }
    }

    Err(format!(
        "failed to create unique temp file for {}: {last_error:?}",
        path.display()
    )
    .into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::env;
    use std::path::PathBuf;

    const TEST_MANIFEST: &str = "[workspace.package]\nversion = \"0.1.0\"\n";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "scomp-xtask-test-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn write_fake_cargo(dir: &Path, body: &str) -> OsString {
        use std::os::unix::fs::PermissionsExt;

        let script_path = dir.join("fake-cargo.sh");
        fs::write(&script_path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).unwrap();
        script_path.into_os_string()
    }

    #[cfg(unix)]
    #[test]
    fn bump_in_succeeds_and_runs_cargo() {
        let dir = TempDir::new("bump-ok");
        let manifest = dir.path().join("Cargo.toml");
        let lock = dir.path().join("Cargo.lock");
        fs::write(&manifest, TEST_MANIFEST).unwrap();
        fs::write(&lock, "old-lock").unwrap();

        let fake_cargo = write_fake_cargo(
            dir.path(),
            "printf '%s\\n' \"$@\" > cargo-args\nprintf 'new-lock' > Cargo.lock\nexit 0",
        );
        bump_in(dir.path(), &fake_cargo, "minor").unwrap();

        assert_eq!(
            fs::read_to_string(&manifest).unwrap(),
            "[workspace.package]\nversion = \"0.2.0\"\n"
        );
        assert_eq!(fs::read_to_string(&lock).unwrap(), "new-lock");
        assert_eq!(
            fs::read_to_string(dir.path().join("cargo-args")).unwrap(),
            "metadata\n--format-version\n1\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn bump_in_rolls_back_manifest_and_existing_lock_on_failure() {
        let dir = TempDir::new("bump-rollback-with-lock");
        let manifest = dir.path().join("Cargo.toml");
        let lock = dir.path().join("Cargo.lock");
        fs::write(&manifest, TEST_MANIFEST).unwrap();
        fs::write(&lock, "original-lock").unwrap();

        let fake_cargo = write_fake_cargo(dir.path(), "printf 'partial-lock' > Cargo.lock\nexit 1");
        let err = bump_in(dir.path(), &fake_cargo, "patch").unwrap_err();
        assert!(err.to_string().contains("failed"));

        assert_eq!(fs::read_to_string(&manifest).unwrap(), TEST_MANIFEST);
        assert_eq!(fs::read_to_string(&lock).unwrap(), "original-lock");
    }

    #[cfg(unix)]
    #[test]
    fn bump_in_rolls_back_manifest_and_removes_created_lock_on_failure() {
        let dir = TempDir::new("bump-rollback-no-lock");
        let manifest = dir.path().join("Cargo.toml");
        let lock = dir.path().join("Cargo.lock");
        fs::write(&manifest, TEST_MANIFEST).unwrap();

        let fake_cargo = write_fake_cargo(dir.path(), "printf 'created-lock' > Cargo.lock\nexit 1");
        let err = bump_in(dir.path(), &fake_cargo, "patch").unwrap_err();
        assert!(err.to_string().contains("failed"));

        assert_eq!(fs::read_to_string(&manifest).unwrap(), TEST_MANIFEST);
        assert!(!lock.exists());
    }

    #[cfg(unix)]
    #[test]
    fn bump_in_aggregates_rollback_errors_when_lock_restore_fails() {
        let dir = TempDir::new("bump-rollback-error");
        let manifest = dir.path().join("Cargo.toml");
        let lock = dir.path().join("Cargo.lock");
        fs::write(&manifest, TEST_MANIFEST).unwrap();
        fs::write(&lock, "original-lock").unwrap();

        let fake_cargo =
            write_fake_cargo(dir.path(), "rm Cargo.lock && mkdir Cargo.lock && exit 1");
        let err = bump_in(dir.path(), &fake_cargo, "patch").unwrap_err();
        let message = err.to_string();
        assert!(message.contains("failed"), "unexpected error: {message}");
        assert!(
            message.contains("; rollback errors:"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains("failed to restore"),
            "unexpected error: {message}"
        );

        assert_eq!(fs::read_to_string(&manifest).unwrap(), TEST_MANIFEST);
        assert!(lock.is_dir());
    }

    #[test]
    fn bump_in_aborts_on_non_not_found_lock_read_error() {
        let dir = TempDir::new("bump-lock-dir");
        let manifest = dir.path().join("Cargo.toml");
        let lock = dir.path().join("Cargo.lock");
        fs::write(&manifest, TEST_MANIFEST).unwrap();
        fs::create_dir(&lock).unwrap();

        let cargo = OsString::from("false");
        let err = bump_in(dir.path(), &cargo, "minor").unwrap_err();
        assert!(err.to_string().contains("failed to read"));
        assert_eq!(fs::read_to_string(&manifest).unwrap(), TEST_MANIFEST);
        assert!(lock.is_dir());
    }

    #[test]
    fn bump_in_validation_error_leaves_manifest_untouched() {
        let dir = TempDir::new("bump-validation-error");
        let manifest = dir.path().join("Cargo.toml");
        fs::write(&manifest, TEST_MANIFEST).unwrap();

        let cargo = OsString::from("false");
        let err = bump_in(dir.path(), &cargo, "0.0.1").unwrap_err();
        assert!(err.to_string().contains("not greater"));
        assert_eq!(fs::read_to_string(&manifest).unwrap(), TEST_MANIFEST);
    }

    #[cfg(unix)]
    #[test]
    fn write_file_atomic_preserves_existing_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("atomic-mode");
        let target = dir.path().join("scomp.toml");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();

        write_file_atomic(&target, b"new").unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        let mode = fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o640, "expected mode 0640, got {mode:o}");
    }
}
