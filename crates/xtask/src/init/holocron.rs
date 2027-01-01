//! Holocron initialization for `just init`.
//!
//! Steps:
//!
//! 1. clone the Holocron repo into `<workspace>/memory/holocron` — an existing
//!    git repository is fast-forwarded with `git pull --ff-only`, an existing
//!    non-repo directory is warned about and skipped. This reuses the shared
//!    clone/pull/skip helper ([`ensure_checkout`]) so both checkout steps
//!    share one discipline: init never deletes or overwrites user content;
//! 2. create `<workspace>/memory/data`, the user-chosen markdown memory
//!    directory for the Holocron adapters;
//! 3. when `bun` is on `PATH`, run `bun install --frozen-lockfile` in the
//!    checkout; when absent, print the exact manual command and continue —
//!    detect-don't-install, a missing `bun` never fails init (D6 spirit);
//! 4. print the wiring note: per-harness plugin registration is versioned in
//!    the harness config repos (omp-config currently registers no Holocron
//!    plugin), and `just init` does not modify harness plugin config (scope
//!    boundary, D10).

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use crate::{Result, run_checked};

use super::InitContext;
use super::checkout::{CheckoutOutcome, ensure_checkout, repo_url_from};

/// Default repo URL of the Holocron checkout (overridable via
/// `SCOMP_INIT_HOLOCRON_REPO`, P8).
const HOLOCRON_REPO_URL: &str = "git@github.com:MadMartigane/holocron.git";
/// Environment variable overriding the default repo URL (P8).
const REPO_URL_OVERRIDE: &str = "SCOMP_INIT_HOLOCRON_REPO";

/// Repo URL to clone: the `SCOMP_INIT_HOLOCRON_REPO` override when set and
/// non-empty (P8), else the default SSH URL.
fn repo_url() -> String {
    repo_url_from(std::env::var(REPO_URL_OVERRIDE).ok(), HOLOCRON_REPO_URL)
}

/// Run `bun install --frozen-lockfile` in `checkout` when `bun` is on `PATH`.
/// When `bun` is absent, print the exact manual command and continue: init
/// detects but never installs the runtime (detect-don't-install).
fn install_dependencies<W: Write>(
    writer: &mut W,
    bun: Option<&Path>,
    checkout: &Path,
) -> Result<()> {
    match bun {
        Some(bun) => {
            writeln!(
                writer,
                "xtask: running bun install --frozen-lockfile in {}",
                checkout.display()
            )?;
            run_checked(
                Command::new(bun)
                    .args(["install", "--frozen-lockfile"])
                    .current_dir(checkout),
            )?;
        }
        None => {
            writeln!(
                writer,
                "xtask: warning: bun not found on PATH; skipping the Holocron dependency install. Run it manually: cd {} && bun install --frozen-lockfile",
                checkout.display()
            )?;
        }
    }
    Ok(())
}

/// Print the plugin wiring note (spec item 4): per-harness plugin registration
/// is versioned in the harness config repos; init does not touch it. The note
/// also states that omp-config currently registers no Holocron plugin (D10).
fn print_wiring_note<W: Write>(writer: &mut W) -> Result<()> {
    writeln!(
        writer,
        "xtask: note: per-harness Holocron plugin registration is versioned in the harness config repos"
    )?;
    writeln!(
        writer,
        "  (vibe-config tracks plugins/holocron; agy-config links config/plugins/ via its install.sh; omp-config exposes agent/extensions/ via the omp-home/.omp symlink but currently registers no Holocron plugin)."
    )?;
    writeln!(
        writer,
        "  `just init` does not modify harness plugin config."
    )?;
    Ok(())
}

/// Run the Holocron initialization step.
///
/// Clones (or fast-forwards) the Holocron repo into
/// `<workspace>/memory/holocron`, creates the `<workspace>/memory/data`
/// markdown memory directory, installs the locked dependencies with
/// `bun install --frozen-lockfile` when `bun` is on `PATH`, and prints the
/// plugin wiring note. Re-running is idempotent.
pub fn run<W: Write>(writer: &mut W, context: &InitContext) -> Result<()> {
    run_with_repo(writer, context, &repo_url())
}

/// Core implementation of [`run`] taking an explicit `repo_url` so tests can
/// use local bare repositories without mutating environment variables.
fn run_with_repo<W: Write>(writer: &mut W, context: &InitContext, repo_url: &str) -> Result<()> {
    let memory_dir = context.workspace_dir.join("memory");
    let checkout = memory_dir.join("holocron");
    let data_dir = memory_dir.join("data");

    // 1. Checkout with the same clone/pull/skip discipline as the harness
    // repos. A non-repo directory is left untouched (init never overwrites
    // user content), so the dependency install is skipped for it as well.
    let outcome = ensure_checkout(writer, &context.detection.git, repo_url, &checkout)?;

    // 2. The user-chosen markdown memory directory (unconditional, idempotent).
    if !data_dir.is_dir() {
        fs::create_dir_all(&data_dir)?;
        writeln!(
            writer,
            "xtask: created Holocron memory directory '{}'.",
            data_dir.display()
        )?;
    }

    // 3. Locked dependency install, only when init manages the checkout.
    if matches!(outcome, CheckoutOutcome::Skipped) {
        writeln!(
            writer,
            "xtask: note: skipping 'bun install' in '{}' because init does not manage this directory.",
            checkout.display()
        )?;
    } else {
        install_dependencies(writer, context.detection.bun.as_deref(), &checkout)?;
    }

    // 4. Wiring note (scope boundary).
    print_wiring_note(writer)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::detect::Detection;
    use super::*;

    /// Build an init context for a temp workspace; `git` is a placeholder
    /// never invoked on the skip paths under test.
    fn context_for(workspace: &Path, bun: Option<PathBuf>) -> InitContext {
        InitContext {
            workspace_dir: workspace.to_path_buf(),
            database: workspace.join("scomp.db"),
            config_path: workspace.join("scomp.toml"),
            detection: Detection {
                agy: None,
                omp: None,
                vibe_acp: None,
                git: PathBuf::from("git"),
                bun,
                bash: None,
            },
            selected_harnesses: Vec::new(),
        }
    }

    #[test]
    fn install_dependencies_warns_with_manual_command_when_bun_missing() -> Result<()> {
        let mut output = Vec::new();
        install_dependencies(&mut output, None, Path::new("/ws/memory/holocron"))?;
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("bun install --frozen-lockfile"),
            "output: {printed}"
        );
        assert!(printed.contains("/ws/memory/holocron"), "output: {printed}");
        Ok(())
    }

    #[cfg(unix)]
    fn write_recording_bun(dir: &Path, name: &str, record: &Path, exit_code: i32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join(name);
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" > '{}'\nexit {exit_code}\n",
                record.display()
            ),
        )
        .expect("write fake bun");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod fake bun");
        script
    }

    #[cfg(unix)]
    #[test]
    fn install_dependencies_runs_bun_and_propagates_failure() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let checkout = temp.path().join("holocron");
        fs::create_dir_all(&checkout)?;

        let record = temp.path().join("bun-ok-record.txt");
        let ok_bun = write_recording_bun(temp.path(), "bun-ok", &record, 0);
        let mut output = Vec::new();
        install_dependencies(&mut output, Some(&ok_bun), &checkout)?;
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("bun install --frozen-lockfile"),
            "output: {printed}"
        );
        let recorded = fs::read_to_string(&record)?;
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(
            lines,
            vec![
                checkout.to_str().ok_or("non-utf8 checkout")?,
                "install",
                "--frozen-lockfile"
            ]
        );

        let err_record = temp.path().join("bun-err-record.txt");
        let err_bun = write_recording_bun(temp.path(), "bun-err", &err_record, 5);
        let mut output = Vec::new();
        assert!(install_dependencies(&mut output, Some(&err_bun), &checkout).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn run_with_repo_clones_and_runs_bun_on_ready_checkout() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare =
            super::super::checkout::tests::init_bare_repo_with_commit(temp.path(), "holocron");
        let record = temp.path().join("bun-run-record.txt");
        let ok_bun = write_recording_bun(temp.path(), "bun-ok", &record, 0);

        let workspace = temp.path().join("workspace");
        let checkout = workspace.join("memory").join("holocron");
        let context = context_for(&workspace, Some(ok_bun));
        let repo_url = bare.to_str().ok_or("non-utf8 temp path")?;
        let mut output = Vec::new();
        run_with_repo(&mut output, &context, repo_url)?;

        assert!(checkout.join("README.md").is_file());
        assert!(workspace.join("memory").join("data").is_dir());
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("bun install --frozen-lockfile"),
            "output: {printed}"
        );
        let recorded = fs::read_to_string(&record)?;
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(
            lines,
            vec![
                checkout.to_str().ok_or("non-utf8 checkout")?,
                "install",
                "--frozen-lockfile"
            ]
        );
        Ok(())
    }

    #[test]
    fn wiring_note_covers_scope_boundary() -> Result<()> {
        let mut output = Vec::new();
        print_wiring_note(&mut output)?;
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("versioned in the harness config repos"),
            "output: {printed}"
        );
        assert!(
            printed.contains("does not modify harness plugin config"),
            "output: {printed}"
        );
        assert!(
            printed.contains(
                "omp-config exposes agent/extensions/ via the omp-home/.omp symlink but currently registers no Holocron plugin"
            ),
            "output: {printed}"
        );
        Ok(())
    }

    #[test]
    fn run_skips_non_repo_checkout_and_creates_data_dir() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = temp.path().join("workspace");
        let checkout = workspace.join("memory").join("holocron");
        fs::create_dir_all(&checkout)?;
        fs::write(checkout.join("notes.txt"), "keep me")?;

        let context = context_for(&workspace, None);
        // The git binary is never invoked on the skip path.
        let mut output = Vec::new();
        run(&mut output, &context)?;

        assert!(
            checkout.join("notes.txt").is_file(),
            "directory left untouched"
        );
        assert!(
            workspace.join("memory").join("data").is_dir(),
            "memory/data created despite the skipped checkout"
        );
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("not a git repository"),
            "output: {printed}"
        );
        assert!(
            printed.contains("does not modify harness plugin config"),
            "output: {printed}"
        );

        // Re-run is idempotent: same skip outcome, no error, content intact.
        let mut output2 = Vec::new();
        run(&mut output2, &context)?;
        assert!(checkout.join("notes.txt").is_file());
        Ok(())
    }
}
