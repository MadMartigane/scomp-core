//! Shared git checkout helpers for `just init` (harness configs and Holocron).

use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::Command;

use crate::{Result, run_checked};

/// Git protocols allowed during `git clone` and `git pull`.
const GIT_ALLOW_PROTOCOL: &str = "file:https:ssh:git";

/// Outcome of the checkout step for one repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckoutOutcome {
    /// The directory is a git repo, cloned or fast-forwarded; setup continues.
    Ready,
    /// The directory exists (or is a symlink) but is not a git repository;
    /// setup is skipped.
    Skipped,
}

/// Resolve a repo URL override: returns `override_value` when `Some` and
/// non-empty, else `default`.
///
/// Pure helper so tests can exercise override resolution without mutating
/// environment variables.
pub(super) fn repo_url_from(override_value: Option<String>, default: &str) -> String {
    match override_value {
        Some(url) if !url.is_empty() => url,
        _ => default.to_owned(),
    }
}

/// Allowlist validator for repository URLs.
///
/// Permits `https://`, `ssh://`, `file://`, SCP-style `git@<host>:<path>`, and
/// plain local filesystem paths (without `://` schemes or `::` remote-helper
/// syntax). Rejects empty values, leading `-`, `http://`, `ext::`, `fd::`, and
/// any other transport.
pub(super) fn validate_repo_url(repo_url: &str) -> Result<()> {
    if repo_url.is_empty() {
        return Err("repository URL must not be empty".into());
    }
    if repo_url.starts_with('-') {
        return Err(format!("repository URL '{repo_url}' must not start with '-'").into());
    }
    if repo_url.contains("::") {
        return Err(
            format!("repository URL '{repo_url}' uses disallowed remote-helper syntax").into(),
        );
    }
    if let Some(rest) = repo_url.strip_prefix("https://")
        && !rest.is_empty()
    {
        return Ok(());
    }
    if let Some(rest) = repo_url.strip_prefix("ssh://")
        && !rest.is_empty()
    {
        return Ok(());
    }
    if let Some(rest) = repo_url.strip_prefix("file://")
        && !rest.is_empty()
    {
        return Ok(());
    }
    if let Some(after_at) = repo_url.strip_prefix("git@")
        && let Some((host, path)) = after_at.split_once(':')
        && !host.is_empty()
        && !path.is_empty()
        && !repo_url.chars().any(char::is_whitespace)
    {
        return Ok(());
    }
    if repo_url.contains("://") {
        return Err(
            format!("repository URL '{repo_url}' uses a disallowed protocol scheme").into(),
        );
    }
    Ok(())
}

/// Read and validate the `origin` remote URL of an existing checkout before
/// running `git pull`.
fn validate_origin_remote(git: &Path, dir: &Path) -> Result<()> {
    let output = Command::new(git)
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "failed to read origin remote URL for '{}': {}",
            dir.display(),
            stderr.trim()
        )
        .into());
    }
    let origin_url = String::from_utf8(output.stdout).map_err(|_| {
        format!(
            "origin remote URL for '{}' is not valid UTF-8",
            dir.display()
        )
    })?;
    validate_repo_url(origin_url.trim())
}

/// Ensure the config checkout at `dir` tracks `repo_url`:
///
/// * existing symlink or non-directory -> warning + skip (never follows
///   symlinks, never deletes or overwrites user content);
/// * existing real git repository (`.git` present) -> validate `origin` remote
///   URL, then `git -C <dir> pull --ff-only`;
/// * existing real non-repo directory -> warning + skip;
/// * missing path -> validate `repo_url`, then `git clone -- <repo_url> <dir>`.
pub(super) fn ensure_checkout<W: Write>(
    writer: &mut W,
    git: &Path,
    repo_url: &str,
    dir: &Path,
) -> Result<CheckoutOutcome> {
    match dir.symlink_metadata() {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                writeln!(
                    writer,
                    "xtask: warning: '{}' exists but is not a git repository; skipping the checkout. Move or remove the directory manually if the initializer should manage it.",
                    dir.display()
                )?;
                return Ok(CheckoutOutcome::Skipped);
            }
            if dir.join(".git").symlink_metadata().is_ok() {
                validate_origin_remote(git, dir)?;
                writeln!(
                    writer,
                    "xtask: updating checkout {} (git pull --ff-only)",
                    dir.display()
                )?;
                run_checked(
                    Command::new(git)
                        .env("GIT_ALLOW_PROTOCOL", GIT_ALLOW_PROTOCOL)
                        .arg("-C")
                        .arg(dir)
                        .args(["pull", "--ff-only"]),
                )?;
                return Ok(CheckoutOutcome::Ready);
            }
            writeln!(
                writer,
                "xtask: warning: '{}' exists but is not a git repository; skipping the checkout. Move or remove the directory manually if the initializer should manage it.",
                dir.display()
            )?;
            return Ok(CheckoutOutcome::Skipped);
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    validate_repo_url(repo_url)?;
    writeln!(writer, "xtask: cloning {repo_url} into {}", dir.display())?;
    run_checked(
        Command::new(git)
            .env("GIT_ALLOW_PROTOCOL", GIT_ALLOW_PROTOCOL)
            .arg("clone")
            .arg("--")
            .arg(repo_url)
            .arg(dir),
    )?;
    Ok(CheckoutOutcome::Ready)
}

#[cfg(test)]
pub(super) mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    /// Create a local bare git repository containing one commit and return its
    /// path. Used by checkout, harnesses, and holocron tests.
    pub(in crate::init) fn init_bare_repo_with_commit(root: &Path, name: &str) -> PathBuf {
        let bare = root.join(format!("{name}.git"));
        let seed = root.join(format!("{name}-seed"));
        fs::create_dir_all(&seed).expect("mkdir seed");

        let status = Command::new("git")
            .args(["init", "--bare"])
            .arg(&bare)
            .status()
            .expect("git init --bare");
        assert!(status.success(), "git init --bare failed");

        let status = Command::new("git")
            .arg("init")
            .arg(&seed)
            .status()
            .expect("git init seed");
        assert!(status.success(), "git init seed failed");

        for args in [
            ["config", "user.email", "test@example.invalid"],
            ["config", "user.name", "Test User"],
        ] {
            let status = Command::new("git")
                .arg("-C")
                .arg(&seed)
                .args(args)
                .status()
                .expect("git config");
            assert!(status.success(), "git config failed");
        }

        fs::write(seed.join("README.md"), "hello\n").expect("write readme");
        let status = Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(["add", "README.md"])
            .status()
            .expect("git add");
        assert!(status.success(), "git add failed");

        let status = Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(["commit", "-m", "initial"])
            .status()
            .expect("git commit");
        assert!(status.success(), "git commit failed");

        let status = Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(["remote", "add", "origin"])
            .arg(&bare)
            .status()
            .expect("git remote add");
        assert!(status.success(), "git remote add failed");

        let status = Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(["push", "-u", "origin", "HEAD"])
            .status()
            .expect("git push");
        assert!(status.success(), "git push failed");

        // Point the bare repo's HEAD at the pushed branch so `git clone`
        // checks out the commit regardless of the host's default branch name.
        let branch_out = Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .expect("git rev-parse");
        assert!(branch_out.status.success(), "git rev-parse failed");
        let branch = String::from_utf8(branch_out.stdout)
            .expect("utf8 branch")
            .trim()
            .to_owned();
        let status = Command::new("git")
            .arg("-C")
            .arg(&bare)
            .args(["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])
            .status()
            .expect("git symbolic-ref");
        assert!(status.success(), "git symbolic-ref failed");

        bare
    }

    #[test]
    fn repo_url_from_prefers_non_empty_override() {
        assert_eq!(
            repo_url_from(Some("https://example.invalid/repo.git".to_owned()), "def"),
            "https://example.invalid/repo.git"
        );
        assert_eq!(repo_url_from(None, "def"), "def");
        assert_eq!(repo_url_from(Some(String::new()), "def"), "def");
    }

    #[test]
    fn validate_repo_url_enforces_allowlist() {
        assert!(validate_repo_url("").is_err());
        assert!(validate_repo_url("--upload-pack=sh").is_err());
        assert!(validate_repo_url("-c").is_err());
        assert!(validate_repo_url("ext::sh -c id").is_err());
        assert!(validate_repo_url("EXT::sh -c id").is_err());
        assert!(validate_repo_url("Ext::foo").is_err());
        assert!(validate_repo_url("fd::3").is_err());
        assert!(validate_repo_url("http://example.invalid/repo.git").is_err());
        assert!(validate_repo_url("git://example.invalid/repo.git").is_err());
        assert!(validate_repo_url("ftp://example.invalid/repo.git").is_err());

        assert!(validate_repo_url("git@github.com:org/repo.git").is_ok());
        assert!(validate_repo_url("https://example.invalid/repo.git").is_ok());
        assert!(validate_repo_url("ssh://git@example.invalid/org/repo.git").is_ok());
        assert!(validate_repo_url("file:///tmp/repo.git").is_ok());
        assert!(validate_repo_url("/tmp/local-repo.git").is_ok());
    }

    #[test]
    fn ensure_checkout_skips_existing_non_repo_directory() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("agy");
        fs::create_dir(&dir)?;
        fs::write(dir.join("notes.txt"), "keep me")?;
        let mut output = Vec::new();
        let outcome = ensure_checkout(
            &mut output,
            Path::new("git"),
            "https://example.invalid/repo.git",
            &dir,
        )?;
        assert_eq!(outcome, CheckoutOutcome::Skipped);
        assert!(dir.join("notes.txt").is_file(), "directory left untouched");
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("not a git repository"),
            "output: {printed}"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ensure_checkout_skips_dangling_symlink() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("dangling");
        std::os::unix::fs::symlink(temp.path().join("does-not-exist"), &dir)?;
        let mut output = Vec::new();
        let outcome = ensure_checkout(
            &mut output,
            Path::new("git"),
            "https://example.invalid/repo.git",
            &dir,
        )?;
        assert_eq!(outcome, CheckoutOutcome::Skipped);
        assert!(dir.symlink_metadata().is_ok(), "symlink left untouched");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ensure_checkout_skips_symlink_to_git_repo() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = init_bare_repo_with_commit(temp.path(), "real-target");
        let real_checkout = temp.path().join("real-checkout");
        let repo_url = bare.to_str().ok_or("non-utf8 temp path")?;
        let mut setup_out = Vec::new();
        assert_eq!(
            ensure_checkout(&mut setup_out, Path::new("git"), repo_url, &real_checkout)?,
            CheckoutOutcome::Ready
        );

        let link = temp.path().join("linked-checkout");
        std::os::unix::fs::symlink(&real_checkout, &link)?;
        let mut output = Vec::new();
        let outcome = ensure_checkout(&mut output, Path::new("git"), repo_url, &link)?;
        assert_eq!(outcome, CheckoutOutcome::Skipped);
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("not a git repository"),
            "output: {printed}"
        );
        Ok(())
    }

    #[test]
    fn ensure_checkout_clones_and_pulls_ff_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = init_bare_repo_with_commit(temp.path(), "sample");
        let dest = temp.path().join("checkout");
        let repo_url = bare.to_str().ok_or("non-utf8 temp path")?;

        let mut output = Vec::new();
        let first = ensure_checkout(&mut output, Path::new("git"), repo_url, &dest)?;
        assert_eq!(first, CheckoutOutcome::Ready);
        assert!(dest.join("README.md").is_file());

        let mut output2 = Vec::new();
        let second = ensure_checkout(&mut output2, Path::new("git"), repo_url, &dest)?;
        assert_eq!(second, CheckoutOutcome::Ready);
        let printed2 = String::from_utf8(output2)?;
        assert!(
            printed2.contains("git pull --ff-only"),
            "output: {printed2}"
        );
        Ok(())
    }

    #[test]
    fn ensure_checkout_rejects_invalid_repo_url_before_clone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dest = temp.path().join("never-created");
        let mut output = Vec::new();
        let err = ensure_checkout(&mut output, Path::new("git"), "ext::sh -c true", &dest)
            .expect_err("ext:: URL must be rejected");
        assert!(err.to_string().contains("ext::"), "error: {err}");
        assert!(!dest.exists());
    }
}
