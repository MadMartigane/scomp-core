//! Harness config checkouts and SQLite env seeding for `just init`.
//!
//! The database is opened first: [`Store::open`] applies migrations, including
//! 0004 (which seeds `agy` and `omp`) and 0008 (which seeds the `vibe` harness
//! row, disabled until `just init` replaces the placeholder `VIBE_HOME`). Then,
//! for every selected, installed harness (D7 — one code path, parameterized per
//! harness):
//!
//! 1. the harness config repo is cloned into `<workspace>/harnesses/<name>`;
//!    an existing git repository is fast-forwarded with `git pull --ff-only`,
//!    and an existing non-repo directory is warned about and skipped;
//! 2. when a harness defines an isolated home directory (`agy-home` for `agy`,
//!    `omp-home` for `omp`), that directory is created under `harnesses/`. If a
//!    relative `home_symlink` is configured (`.omp -> ../omp` for `omp`), it is
//!    safely and idempotently linked. If an `install_script` is configured
//!    (`install.sh` for `agy`), it is run with a `HOME` override so its symlink
//!    logic stays versioned in the config repo;
//! 3. the isolation env key (`HOME` for `agy` and `omp`, `VIBE_HOME` for
//!    `vibe`) is atomically upserted into the harness's SQLite row via
//!    [`Store::harness_set_env_key`], leaving all unrelated env keys and
//!    non-env fields untouched.
//!
//! No `model` is ever set on any row (D4 — no model/effort forcing).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use scomp_storage::{Store, StoreError, VIBE_HOME_PLACEHOLDER};

use crate::{Result, run_checked};

use super::InitContext;
use super::checkout::{CheckoutOutcome, ensure_checkout, repo_url_from};
use super::detect::{Detection, HarnessKind};

/// Default repo URL of the agy config checkout (overridable via
/// `SCOMP_INIT_AGY_REPO`, P8).
const AGY_REPO_URL: &str = "git@github.com:MadMartigane/agy-config.git";
/// Default repo URL of the omp config checkout (overridable via
/// `SCOMP_INIT_OMP_REPO`, P8).
const OMP_REPO_URL: &str = "git@github.com:MadMartigane/omp-config.git";
/// Default repo URL of the vibe config checkout (overridable via
/// `SCOMP_INIT_VIBE_REPO`, P8).
const VIBE_REPO_URL: &str = "git@github.com:MadMartigane/vibe-config.git";

/// Static wiring of one harness: where its config repo is cloned, which
/// SQLite row it uses, and which env key isolates it (D7 — one code path,
/// parameterized per harness).
struct HarnessSpec {
    /// Harness kind from the init menu.
    kind: HarnessKind,
    /// Name of the row in `acp_harnesses`.
    row: &'static str,
    /// Environment variable overriding the default repo URL (P8).
    repo_url_override: &'static str,
    /// Default repo URL used when the override is unset or empty.
    default_repo_url: &'static str,
    /// Checkout directory name under `<workspace>/harnesses/`.
    checkout_dir: &'static str,
    /// Env key written on the SQLite row (`HOME` for agy/omp, `VIBE_HOME` for vibe).
    env_key: &'static str,
    /// Placeholder value that triggers auto-enabling the harness row when
    /// replaced by `just init` (`VIBE_HOME_PLACEHOLDER` for vibe; `None` for agy/omp).
    env_placeholder: Option<&'static str>,
    /// Extra home directory under `harnesses/` when the checkout itself is not
    /// the harness home (`agy-home` for agy, `omp-home` for omp). `None` for
    /// vibe, whose checkout directory *is* `VIBE_HOME`.
    home_dir: Option<&'static str>,
    /// Relative symlink `(link_name, target)` created inside `home_dir`
    /// (`(".omp", "../omp")` for omp; `None` for agy and vibe).
    home_symlink: Option<(&'static str, &'static str)>,
    /// Script run inside the checkout with a `HOME` override, when the harness
    /// needs one (`install.sh` for agy; omp and vibe need no equivalent step).
    install_script: Option<&'static str>,
}

impl HarnessSpec {
    fn for_kind(kind: HarnessKind) -> HarnessSpec {
        match kind {
            HarnessKind::Agy => HarnessSpec {
                kind,
                row: "agy",
                repo_url_override: "SCOMP_INIT_AGY_REPO",
                default_repo_url: AGY_REPO_URL,
                checkout_dir: "agy",
                env_key: "HOME",
                env_placeholder: None,
                home_dir: Some("agy-home"),
                home_symlink: None,
                install_script: Some("install.sh"),
            },
            HarnessKind::Omp => HarnessSpec {
                kind,
                row: "omp",
                repo_url_override: "SCOMP_INIT_OMP_REPO",
                default_repo_url: OMP_REPO_URL,
                checkout_dir: "omp",
                env_key: "HOME",
                env_placeholder: None,
                home_dir: Some("omp-home"),
                home_symlink: Some((".omp", "../omp")),
                install_script: None,
            },
            HarnessKind::Vibe => HarnessSpec {
                kind,
                row: "vibe",
                repo_url_override: "SCOMP_INIT_VIBE_REPO",
                default_repo_url: VIBE_REPO_URL,
                checkout_dir: "vibe",
                env_key: "VIBE_HOME",
                env_placeholder: Some(VIBE_HOME_PLACEHOLDER),
                home_dir: None,
                home_symlink: None,
                install_script: None,
            },
        }
    }

    /// Repo URL to clone: the `SCOMP_INIT_*` override when set and non-empty
    /// (P8), else the default SSH URL.
    fn repo_url(&self) -> String {
        repo_url_from(
            std::env::var(self.repo_url_override).ok(),
            self.default_repo_url,
        )
    }

    /// Path written into the SQLite env under [`HarnessSpec::env_key`]: the
    /// dedicated home directory when there is one, else the checkout directory
    /// itself.
    fn env_path(&self, harnesses_dir: &Path) -> PathBuf {
        match self.home_dir {
            Some(name) => harnesses_dir.join(name),
            None => harnesses_dir.join(self.checkout_dir),
        }
    }
}

/// Outcome of ensuring a relative symlink inside an isolated harness home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymlinkOutcome {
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
fn ensure_home_symlink<W: Write>(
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

/// Run the harness config `install.sh` with a `HOME` override so the repo's
/// symlinks land in the isolated home directory. The script's behavior is
/// versioned in the config repo; init only invokes it. A missing script is
/// warned about together with the manual command; a failing script aborts
/// init so the problem stays visible.
fn run_install_script<W: Write>(
    writer: &mut W,
    bash: &Path,
    checkout: &Path,
    script: &str,
    home: &Path,
) -> Result<()> {
    let script_path = checkout.join(script);
    if !script_path.is_file() {
        writeln!(
            writer,
            "xtask: warning: '{}' not found in the checkout; skipping the config linking step. Run it manually: HOME={} bash {}",
            script_path.display(),
            home.display(),
            script_path.display()
        )?;
        return Ok(());
    }
    writeln!(
        writer,
        "xtask: running {} with HOME={}",
        script_path.display(),
        home.display()
    )?;
    run_checked(Command::new(bash).arg(&script_path).env("HOME", home))?;
    Ok(())
}

/// Error message returned when a required harness row is absent from SQLite.
fn missing_harness_error(row: &str) -> Box<dyn std::error::Error + Send + Sync> {
    format!("harness row '{row}' not found in the database; recreate it before re-running init")
        .into()
}

/// Atomically write `spec.env_key = value` on the harness's SQLite row,
/// leaving all other env keys and non-env fields untouched.
///
/// When replacing [`HarnessSpec::env_placeholder`] (migration 0008's
/// `VIBE_HOME` sentinel), also enables the row; subsequent re-runs leave
/// `enabled` untouched so a manual disable in the Admin UI is never undone.
fn write_env(store: &Store, spec: &HarnessSpec, value: &str) -> Result<()> {
    match store.harness_set_env_key(spec.row, spec.env_key, value, spec.env_placeholder) {
        Ok(_) => Ok(()),
        Err(StoreError::NotFound(_)) => Err(missing_harness_error(spec.row)),
        Err(err) => Err(err.into()),
    }
}

/// Resolve `path` to an absolute path for env values and the summary table:
/// relative paths are resolved against the current directory. Symlinks are
/// deliberately not resolved so the written value matches the path the user
/// passed.
fn absolute_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

/// Outcome of the env write for one harness, shown in the summary table.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EnvReport {
    /// Env key/value written to the SQLite row.
    Written { key: String, value: String },
    /// Env write skipped; the reason is user-facing.
    Skipped(String),
}

/// One row of the harness summary table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HarnessReport {
    /// SQLite row name (`agy` / `omp` / `vibe`).
    row: String,
    /// Harness command shown in the menu.
    command: String,
    /// Whether the harness command was found on `PATH`.
    installed: bool,
    /// Checkout directory under `<workspace>/harnesses/` (absolute).
    checkout: PathBuf,
    /// Outcome of the env write.
    env: EnvReport,
}

/// Run the harness checkout + SQLite env seeding step.
///
/// Opens the database (applying migration 0008, the vibe seed), then sets up
/// every selected, installed harness. Prints the per-harness summary table:
/// harness, command, installed status, checkout path, and env key/value
/// written.
pub fn run<W: Write>(writer: &mut W, context: &InitContext) -> Result<()> {
    // Open the DB first: Store::open applies migration 0008 (the vibe seed).
    let store = Store::open(&context.database)?;

    let workspace = absolute_path(&context.workspace_dir)?;
    let harnesses_dir = workspace.join("harnesses");

    let mut reports = Vec::new();
    for kind in HarnessKind::ALL {
        let spec = HarnessSpec::for_kind(kind);
        let installed = context.detection.harness_path(kind).is_some();
        let selected = context.selected_harnesses.contains(&kind);
        let checkout = harnesses_dir.join(spec.checkout_dir);
        let env = if !installed {
            EnvReport::Skipped("command not found on PATH".to_owned())
        } else if !selected {
            EnvReport::Skipped("not selected in the harness menu".to_owned())
        } else {
            setup_harness(
                writer,
                &store,
                &spec,
                &context.detection,
                &harnesses_dir,
                &checkout,
                &spec.repo_url(),
            )?
        };
        reports.push(HarnessReport {
            row: spec.row.to_owned(),
            command: spec.kind.command().to_owned(),
            installed,
            checkout,
            env,
        });
    }
    print_summary_table(writer, &reports)?;
    Ok(())
}

/// Set up one selected, installed harness: verify the SQLite row exists,
/// checkout the config repo, prepare the isolated home dir (symlink and/or
/// install script when configured), then merge the isolation env key into
/// SQLite. Returns the env outcome for the summary table.
fn setup_harness<W: Write>(
    writer: &mut W,
    store: &Store,
    spec: &HarnessSpec,
    detection: &Detection,
    harnesses_dir: &Path,
    checkout: &Path,
    repo_url: &str,
) -> Result<EnvReport> {
    if store.harness_get(spec.row)?.is_none() {
        return Err(missing_harness_error(spec.row));
    }
    if let CheckoutOutcome::Skipped = ensure_checkout(writer, &detection.git, repo_url, checkout)? {
        return Ok(EnvReport::Skipped(
            "checkout directory exists but is not a git repository".to_owned(),
        ));
    }
    if let Some(home_dir) = spec.home_dir {
        let home = harnesses_dir.join(home_dir);
        fs::create_dir_all(&home)?;
        if let Some((link_name, target)) = spec.home_symlink
            && let SymlinkOutcome::Skipped(reason) =
                ensure_home_symlink(writer, &home, link_name, target)?
        {
            return Ok(EnvReport::Skipped(reason.to_owned()));
        }
        if let Some(script) = spec.install_script {
            match &detection.bash {
                Some(bash) => run_install_script(writer, bash, checkout, script, &home)?,
                None => {
                    writeln!(
                        writer,
                        "xtask: warning: bash not found on PATH; skipping {script}. Run it manually: HOME={} bash {}",
                        home.display(),
                        checkout.join(script).display()
                    )?;
                }
            }
        }
    }
    let env_path = spec.env_path(harnesses_dir);
    let env_value = env_path
        .to_str()
        .ok_or_else(|| format!("path '{}' is not valid UTF-8", env_path.display()))?
        .to_owned();
    write_env(store, spec, &env_value)?;
    Ok(EnvReport::Written {
        key: spec.env_key.to_owned(),
        value: env_value,
    })
}

/// Print the summary table: harness, command, installed status, checkout
/// path, and env key/value written (spec item 5).
fn print_summary_table<W: Write>(writer: &mut W, reports: &[HarnessReport]) -> Result<()> {
    let header: [String; 5] = [
        "harness".to_owned(),
        "command".to_owned(),
        "installed".to_owned(),
        "checkout".to_owned(),
        "env".to_owned(),
    ];
    let rows: Vec<[String; 5]> = reports
        .iter()
        .map(|report| {
            let env = match &report.env {
                EnvReport::Written { key, value } => format!("{key}={value}"),
                EnvReport::Skipped(reason) => format!("skipped: {reason}"),
            };
            [
                report.row.clone(),
                report.command.clone(),
                if report.installed {
                    "yes".to_owned()
                } else {
                    "no".to_owned()
                },
                report.checkout.display().to_string(),
                env,
            ]
        })
        .collect();
    // Column widths cover the header and every row; the last column (env) is
    // unpadded because it always comes last.
    let mut widths = [
        header[0].len(),
        header[1].len(),
        header[2].len(),
        header[3].len(),
    ];
    for row in &rows {
        for (index, width) in widths.iter_mut().enumerate() {
            *width = (*width).max(row[index].len());
        }
    }
    writeln!(writer, "xtask: harness summary:")?;
    writeln!(writer, "{}", format_row(&header, &widths))?;
    for row in &rows {
        writeln!(writer, "{}", format_row(row, &widths))?;
    }
    Ok(())
}

/// Render one table row with the first four columns padded to `widths`.
fn format_row(cells: &[String; 5], widths: &[usize; 4]) -> String {
    format!(
        "  {:<w0$} {:<w1$} {:<w2$} {:<w3$} {}",
        cells[0],
        cells[1],
        cells[2],
        cells[3],
        cells[4],
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2],
        w3 = widths[3],
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use scomp_storage::{HarnessInput, HarnessRecord};

    use super::*;

    fn record_to_input(record: &HarnessRecord) -> HarnessInput {
        HarnessInput {
            command: record.command.clone(),
            args: record.args.clone(),
            env: record.env.clone(),
            model: record.model.clone(),
            enabled: record.enabled,
            workdir: record.workdir.clone(),
            turn_timeout_secs: record.turn_timeout_secs,
            permission_default: record.permission_default,
            capabilities: record.capabilities.clone(),
            health_check: record.health_check.clone(),
        }
    }

    fn agy_spec() -> HarnessSpec {
        HarnessSpec::for_kind(HarnessKind::Agy)
    }

    fn omp_spec() -> HarnessSpec {
        HarnessSpec::for_kind(HarnessKind::Omp)
    }

    fn vibe_spec() -> HarnessSpec {
        HarnessSpec::for_kind(HarnessKind::Vibe)
    }

    #[test]
    fn spec_wiring_is_stable() {
        let agy = agy_spec();
        assert_eq!(agy.kind.command(), "agy");
        assert_eq!(agy.row, "agy");
        assert_eq!(agy.repo_url_override, "SCOMP_INIT_AGY_REPO");
        assert_eq!(agy.checkout_dir, "agy");
        assert_eq!(agy.env_key, "HOME");
        assert_eq!(agy.env_placeholder, None);
        assert_eq!(agy.home_dir, Some("agy-home"));
        assert_eq!(agy.home_symlink, None);
        assert_eq!(agy.install_script, Some("install.sh"));

        let omp = omp_spec();
        assert_eq!(omp.kind.command(), "omp");
        assert_eq!(omp.row, "omp");
        assert_eq!(omp.repo_url_override, "SCOMP_INIT_OMP_REPO");
        assert_eq!(omp.default_repo_url, OMP_REPO_URL);
        assert_eq!(omp.checkout_dir, "omp");
        assert_eq!(omp.env_key, "HOME");
        assert_eq!(omp.env_placeholder, None);
        assert_eq!(omp.home_dir, Some("omp-home"));
        assert_eq!(omp.home_symlink, Some((".omp", "../omp")));
        assert_eq!(omp.install_script, None);

        let vibe = vibe_spec();
        assert_eq!(vibe.kind.command(), "vibe-acp");
        assert_eq!(vibe.row, "vibe");
        assert_eq!(vibe.repo_url_override, "SCOMP_INIT_VIBE_REPO");
        assert_eq!(vibe.checkout_dir, "vibe");
        assert_eq!(vibe.env_key, "VIBE_HOME");
        assert_eq!(vibe.env_placeholder, Some(VIBE_HOME_PLACEHOLDER));
        assert_eq!(vibe.home_dir, None);
        assert_eq!(vibe.home_symlink, None);
        assert_eq!(vibe.install_script, None);
    }

    #[test]
    fn env_path_uses_home_dir_or_checkout() {
        let harnesses = Path::new("/ws/harnesses");
        assert_eq!(
            agy_spec().env_path(harnesses),
            PathBuf::from("/ws/harnesses/agy-home")
        );
        assert_eq!(
            omp_spec().env_path(harnesses),
            PathBuf::from("/ws/harnesses/omp-home")
        );
        assert_eq!(
            vibe_spec().env_path(harnesses),
            PathBuf::from("/ws/harnesses/vibe")
        );
    }

    #[test]
    fn absolute_path_keeps_absolute_paths() -> Result<()> {
        assert_eq!(
            absolute_path(Path::new("/abs/ws"))?,
            PathBuf::from("/abs/ws")
        );
        Ok(())
    }

    #[test]
    fn write_env_preserves_unrelated_keys_and_overwrites_target() -> Result<()> {
        let store = Store::open_in_memory()?;
        // The 0004 seed created the agy row with an empty env; give it an
        // unrelated key plus a stale HOME to prove both merge behaviors.
        let record = store.harness_get("agy")?.ok_or("agy row must be seeded")?;
        let mut input = record_to_input(&record);
        input.env = BTreeMap::from([
            ("API_KEY".to_owned(), "secret".to_owned()),
            ("HOME".to_owned(), "/old".to_owned()),
        ]);
        store.harness_update("agy", &input)?;

        write_env(&store, &agy_spec(), "/new/home")?;

        let env = &store.harness_get("agy")?.ok_or("agy row must exist")?.env;
        assert_eq!(
            env,
            &BTreeMap::from([
                ("API_KEY".to_owned(), "secret".to_owned()),
                ("HOME".to_owned(), "/new/home".to_owned()),
            ]),
            "unrelated key preserved, HOME overwritten: {env:?}"
        );
        Ok(())
    }

    #[test]
    fn write_env_replaces_vibe_placeholder_and_enables_only_once() -> Result<()> {
        // Store::open_in_memory applies migration 0008, seeding the vibe row
        // disabled with the placeholder VIBE_HOME.
        let store = Store::open_in_memory()?;
        let seeded = store
            .harness_get("vibe")?
            .ok_or("vibe row must be seeded by migration 0008")?;
        assert!(!seeded.enabled);
        assert_eq!(
            seeded.env.get("VIBE_HOME"),
            Some(&VIBE_HOME_PLACEHOLDER.to_owned())
        );

        write_env(&store, &vibe_spec(), "/abs/ws/harnesses/vibe")?;

        let updated = store.harness_get("vibe")?.ok_or("vibe row must exist")?;
        assert!(updated.enabled, "enabled once placeholder is replaced");
        assert_eq!(
            updated.env,
            BTreeMap::from([("VIBE_HOME".to_owned(), "/abs/ws/harnesses/vibe".to_owned())]),
            "placeholder replaced, no other keys"
        );

        // Manually disable vibe; a subsequent re-run must not re-enable it.
        let mut disabled_input = record_to_input(&updated);
        disabled_input.enabled = false;
        store.harness_update("vibe", &disabled_input)?;
        write_env(&store, &vibe_spec(), "/abs/ws/harnesses/vibe")?;
        let after = store.harness_get("vibe")?.ok_or("vibe row must exist")?;
        assert!(!after.enabled, "manual disable preserved on re-run");
        Ok(())
    }

    #[test]
    fn write_env_fails_when_row_missing() -> Result<()> {
        let store = Store::open_in_memory()?;
        store.harness_delete("vibe")?;
        let err = write_env(&store, &vibe_spec(), "/abs/vibe").expect_err("missing row must fail");
        assert!(err.to_string().contains("vibe"), "error: {err}");
        Ok(())
    }

    #[test]
    fn setup_harness_fails_before_checkout_when_row_missing() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::open_in_memory()?;
        store.harness_delete("vibe")?;
        let checkout = temp.path().join("harnesses").join("vibe");
        let detection = Detection {
            agy: None,
            omp: None,
            vibe_acp: Some(PathBuf::from("/bin/vibe-acp")),
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };
        let mut output = Vec::new();
        let err = setup_harness(
            &mut output,
            &store,
            &vibe_spec(),
            &detection,
            &temp.path().join("harnesses"),
            &checkout,
            "ext::should-never-run",
        )
        .expect_err("missing row must fail before checkout");
        assert!(err.to_string().contains("not found"), "error: {err}");
        assert!(!checkout.exists(), "checkout must not be created");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn run_install_script_handles_missing_ok_and_error() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let checkout = temp.path().join("checkout");
        let home = temp.path().join("home");
        fs::create_dir_all(&checkout)?;
        fs::create_dir_all(&home)?;

        // Missing script -> warning + ok.
        let mut output = Vec::new();
        run_install_script(
            &mut output,
            Path::new("/bin/false"),
            &checkout,
            "install.sh",
            &home,
        )?;
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("not found"), "output: {printed}");

        // Present script + fake bash recording $HOME and $1 -> ok.
        let script = checkout.join("install.sh");
        fs::write(&script, "#!/bin/sh\n")?;
        let record = temp.path().join("bash-record.txt");
        let ok_bash = temp.path().join("fake-bash-ok");
        fs::write(
            &ok_bash,
            format!(
                "#!/bin/sh\nprintf '%s\\n%s\\n' \"$HOME\" \"$1\" > '{}'\nexit 0\n",
                record.display()
            ),
        )?;
        fs::set_permissions(&ok_bash, fs::Permissions::from_mode(0o755))?;
        let mut output = Vec::new();
        run_install_script(&mut output, &ok_bash, &checkout, "install.sh", &home)?;
        let recorded = fs::read_to_string(&record)?;
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(
            lines,
            vec![
                home.to_str().ok_or("non-utf8 home")?,
                script.to_str().ok_or("non-utf8 script")?
            ]
        );

        // Fake bash returning non-zero -> error.
        let err_bash = temp.path().join("fake-bash-err");
        fs::write(&err_bash, "#!/bin/sh\nexit 7\n")?;
        fs::set_permissions(&err_bash, fs::Permissions::from_mode(0o755))?;
        let mut output = Vec::new();
        assert!(
            run_install_script(&mut output, &err_bash, &checkout, "install.sh", &home).is_err()
        );
        Ok(())
    }

    #[test]
    fn run_skips_unselected_and_prints_summary_table() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let context = InitContext {
            workspace_dir: temp.path().join("workspace"),
            database: temp.path().join("scomp.db"),
            config_path: temp.path().join("scomp.toml"),
            detection: Detection {
                agy: Some(PathBuf::from("/bin/agy")),
                omp: None,
                vibe_acp: None,
                git: PathBuf::from("git"),
                bun: None,
                bash: None,
            },
            selected_harnesses: Vec::new(),
        };
        let mut output = Vec::new();
        run(&mut output, &context)?;
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("harness summary:"), "output: {printed}");
        assert!(printed.contains("omp"), "output: {printed}");
        assert!(printed.contains("not selected"), "output: {printed}");
        assert!(printed.contains("not found on PATH"), "output: {printed}");
        Ok(())
    }

    #[test]
    fn print_summary_table_formats_written_and_skipped_rows() -> Result<()> {
        let reports = vec![
            HarnessReport {
                row: "agy".to_owned(),
                command: "agy".to_owned(),
                installed: true,
                checkout: PathBuf::from("/ws/harnesses/agy"),
                env: EnvReport::Written {
                    key: "HOME".to_owned(),
                    value: "/ws/harnesses/agy-home".to_owned(),
                },
            },
            HarnessReport {
                row: "vibe".to_owned(),
                command: "vibe-acp".to_owned(),
                installed: false,
                checkout: PathBuf::from("/ws/harnesses/vibe"),
                env: EnvReport::Skipped("command not found on PATH".to_owned()),
            },
        ];
        let mut output = Vec::new();
        print_summary_table(&mut output, &reports)?;
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("HOME=/ws/harnesses/agy-home"));
        assert!(printed.contains("skipped: command not found on PATH"));
        Ok(())
    }

    #[test]
    fn write_env_is_idempotent() -> Result<()> {
        let store = Store::open_in_memory()?;
        write_env(&store, &vibe_spec(), "/abs/vibe")?;
        let first = store.harness_get("vibe")?.ok_or("vibe row must exist")?.env;
        write_env(&store, &vibe_spec(), "/abs/vibe")?;
        let second = store.harness_get("vibe")?.ok_or("vibe row must exist")?.env;
        assert_eq!(first, second, "re-running writes the same env map");
        Ok(())
    }

    #[test]
    fn setup_harness_clones_and_pulls_vibe_replacing_placeholder() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = super::super::checkout::tests::init_bare_repo_with_commit(temp.path(), "vibe");
        let repo_url = bare.to_str().ok_or("non-utf8 repo url")?;
        let store = Store::open_in_memory()?;
        let harnesses_dir = temp.path().join("harnesses");
        let checkout = harnesses_dir.join("vibe");
        let detection = Detection {
            agy: None,
            omp: None,
            vibe_acp: Some(PathBuf::from("/bin/vibe-acp")),
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };

        let mut output = Vec::new();
        let report = setup_harness(
            &mut output,
            &store,
            &vibe_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            repo_url,
        )?;
        assert_eq!(
            report,
            EnvReport::Written {
                key: "VIBE_HOME".to_owned(),
                value: checkout.to_str().ok_or("non-utf8 checkout")?.to_owned(),
            }
        );
        assert!(checkout.join("README.md").is_file());
        let vibe = store.harness_get("vibe")?.ok_or("vibe row must exist")?;
        assert!(vibe.enabled);
        assert_eq!(
            vibe.env.get("VIBE_HOME").map(String::as_str),
            checkout.to_str()
        );

        // Second run pulls cleanly.
        let mut output2 = Vec::new();
        let report2 = setup_harness(
            &mut output2,
            &store,
            &vibe_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            repo_url,
        )?;
        assert!(matches!(report2, EnvReport::Written { .. }));
        let printed2 = String::from_utf8(output2)?;
        assert!(
            printed2.contains("git pull --ff-only"),
            "output: {printed2}"
        );
        Ok(())
    }

    #[test]
    fn setup_harness_skips_non_repo_directory() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::open_in_memory()?;
        let harnesses_dir = temp.path().join("harnesses");
        let checkout = harnesses_dir.join("vibe");
        fs::create_dir_all(&checkout)?;
        let detection = Detection {
            agy: None,
            omp: None,
            vibe_acp: Some(PathBuf::from("/bin/vibe-acp")),
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };

        let mut output = Vec::new();
        let report = setup_harness(
            &mut output,
            &store,
            &vibe_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            "https://example.invalid/repo.git",
        )?;
        assert!(matches!(report, EnvReport::Skipped(_)));
        let vibe = store.harness_get("vibe")?.ok_or("vibe row must exist")?;
        assert!(!vibe.enabled);
        assert_eq!(
            vibe.env.get("VIBE_HOME").map(String::as_str),
            Some(VIBE_HOME_PLACEHOLDER)
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn setup_harness_agy_creates_home_and_runs_install_script() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let bare = super::super::checkout::tests::init_bare_repo_with_commit(temp.path(), "agy");
        let repo_url = bare.to_str().ok_or("non-utf8 repo url")?;
        let store = Store::open_in_memory()?;
        let harnesses_dir = temp.path().join("harnesses");
        let checkout = harnesses_dir.join("agy");
        let agy_home = harnesses_dir.join("agy-home");

        let record = temp.path().join("agy-bash-record.txt");
        let ok_bash = temp.path().join("fake-bash");
        fs::write(
            &ok_bash,
            format!(
                "#!/bin/sh\nprintf '%s\\n%s\\n' \"$HOME\" \"$1\" > '{}'\nexit 0\n",
                record.display()
            ),
        )?;
        fs::set_permissions(&ok_bash, fs::Permissions::from_mode(0o755))?;
        let detection = Detection {
            agy: Some(PathBuf::from("/bin/agy")),
            omp: None,
            vibe_acp: None,
            git: PathBuf::from("git"),
            bun: None,
            bash: Some(ok_bash),
        };

        // Pre-clone so we can place install.sh inside the checkout.
        let mut init_out = Vec::new();
        ensure_checkout(&mut init_out, Path::new("git"), repo_url, &checkout)?;
        let script = checkout.join("install.sh");
        fs::write(&script, "#!/bin/sh\nexit 0\n")?;

        let mut output = Vec::new();
        let report = setup_harness(
            &mut output,
            &store,
            &agy_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            repo_url,
        )?;
        assert_eq!(
            report,
            EnvReport::Written {
                key: "HOME".to_owned(),
                value: agy_home.to_str().ok_or("non-utf8 agy_home")?.to_owned(),
            }
        );
        assert!(agy_home.is_dir());
        let recorded = fs::read_to_string(&record)?;
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(
            lines,
            vec![
                agy_home.to_str().ok_or("non-utf8 agy_home")?,
                script.to_str().ok_or("non-utf8 script")?
            ]
        );
        Ok(())
    }

    #[test]
    fn setup_harness_agy_warns_when_bash_missing() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare =
            super::super::checkout::tests::init_bare_repo_with_commit(temp.path(), "agy-nobash");
        let repo_url = bare.to_str().ok_or("non-utf8 repo url")?;
        let store = Store::open_in_memory()?;
        let harnesses_dir = temp.path().join("harnesses");
        let checkout = harnesses_dir.join("agy");
        let detection = Detection {
            agy: Some(PathBuf::from("/bin/agy")),
            omp: None,
            vibe_acp: None,
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };

        let mut output = Vec::new();
        let report = setup_harness(
            &mut output,
            &store,
            &agy_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            repo_url,
        )?;
        assert!(matches!(report, EnvReport::Written { .. }));
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("bash not found on PATH; skipping install.sh"),
            "output: {printed}"
        );
        Ok(())
    }

    #[test]
    fn write_env_omp_preserves_unrelated_keys_and_enabled_state() -> Result<()> {
        let store = Store::open_in_memory()?;
        let seeded = store.harness_get("omp")?.ok_or("omp row must be seeded")?;
        assert!(seeded.enabled);
        let mut input = record_to_input(&seeded);
        input.env = BTreeMap::from([("CUSTOM_KEY".to_owned(), "keep-me".to_owned())]);
        store.harness_update("omp", &input)?;

        write_env(&store, &omp_spec(), "/abs/ws/harnesses/omp-home")?;

        let updated = store.harness_get("omp")?.ok_or("omp row must exist")?;
        assert!(updated.enabled, "enabled remains true");
        assert_eq!(
            updated.env,
            BTreeMap::from([
                ("CUSTOM_KEY".to_owned(), "keep-me".to_owned()),
                ("HOME".to_owned(), "/abs/ws/harnesses/omp-home".to_owned()),
            ])
        );

        // Manually disable omp; a subsequent re-run must not re-enable it.
        let mut disabled_input = record_to_input(&updated);
        disabled_input.enabled = false;
        store.harness_update("omp", &disabled_input)?;
        write_env(&store, &omp_spec(), "/abs/ws/harnesses/omp-home-2")?;
        let after = store.harness_get("omp")?.ok_or("omp row must exist")?;
        assert!(!after.enabled, "manual disable preserved on re-run");
        assert_eq!(
            after.env.get("HOME").map(String::as_str),
            Some("/abs/ws/harnesses/omp-home-2")
        );
        Ok(())
    }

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

    #[cfg(unix)]
    #[test]
    fn setup_harness_omp_clones_links_sets_home_and_pulls() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare = super::super::checkout::tests::init_bare_repo_with_commit(temp.path(), "omp");
        let repo_url = bare.to_str().ok_or("non-utf8 repo url")?;
        let store = Store::open_in_memory()?;
        let harnesses_dir = temp.path().join("harnesses");
        let checkout = harnesses_dir.join("omp");
        let omp_home = harnesses_dir.join("omp-home");
        let detection = Detection {
            agy: None,
            omp: Some(PathBuf::from("/bin/omp")),
            vibe_acp: None,
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };

        let mut output = Vec::new();
        let report = setup_harness(
            &mut output,
            &store,
            &omp_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            repo_url,
        )?;
        assert_eq!(
            report,
            EnvReport::Written {
                key: "HOME".to_owned(),
                value: omp_home.to_str().ok_or("non-utf8 omp_home")?.to_owned(),
            }
        );
        assert!(checkout.join("README.md").is_file());
        assert_eq!(
            fs::read_link(omp_home.join(".omp"))?,
            PathBuf::from("../omp")
        );
        assert!(omp_home.join(".omp").join("README.md").is_file());
        let omp = store.harness_get("omp")?.ok_or("omp row must exist")?;
        assert!(omp.enabled);
        assert_eq!(omp.env.get("HOME").map(String::as_str), omp_home.to_str());

        // Second run pulls cleanly and keeps the symlink intact.
        let mut output2 = Vec::new();
        let report2 = setup_harness(
            &mut output2,
            &store,
            &omp_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            repo_url,
        )?;
        assert!(matches!(report2, EnvReport::Written { .. }));
        assert_eq!(
            fs::read_link(omp_home.join(".omp"))?,
            PathBuf::from("../omp")
        );
        let printed2 = String::from_utf8(output2)?;
        assert!(
            printed2.contains("git pull --ff-only"),
            "output: {printed2}"
        );
        Ok(())
    }

    #[test]
    fn setup_harness_omp_skips_non_repo_directory() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::open_in_memory()?;
        let harnesses_dir = temp.path().join("harnesses");
        let checkout = harnesses_dir.join("omp");
        fs::create_dir_all(&checkout)?;
        let detection = Detection {
            agy: None,
            omp: Some(PathBuf::from("/bin/omp")),
            vibe_acp: None,
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };

        let mut output = Vec::new();
        let report = setup_harness(
            &mut output,
            &store,
            &omp_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            "https://example.invalid/repo.git",
        )?;
        assert!(matches!(report, EnvReport::Skipped(_)));
        let omp = store.harness_get("omp")?.ok_or("omp row must exist")?;
        assert!(omp.enabled);
        assert!(omp.env.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn setup_harness_omp_skips_env_write_when_symlink_is_real_dir() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bare =
            super::super::checkout::tests::init_bare_repo_with_commit(temp.path(), "omp-realdir");
        let repo_url = bare.to_str().ok_or("non-utf8 repo url")?;
        let store = Store::open_in_memory()?;
        let harnesses_dir = temp.path().join("harnesses");
        let checkout = harnesses_dir.join("omp");
        let real_dot_omp = harnesses_dir.join("omp-home").join(".omp");
        fs::create_dir_all(&real_dot_omp)?;
        let sentinel = real_dot_omp.join("keep.txt");
        fs::write(&sentinel, "user data")?;
        let detection = Detection {
            agy: None,
            omp: Some(PathBuf::from("/bin/omp")),
            vibe_acp: None,
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };

        let mut output = Vec::new();
        let report = setup_harness(
            &mut output,
            &store,
            &omp_spec(),
            &detection,
            &harnesses_dir,
            &checkout,
            repo_url,
        )?;
        assert_eq!(
            report,
            EnvReport::Skipped("home symlink path exists and is not a symlink".to_owned())
        );
        assert_eq!(fs::read_to_string(&sentinel)?, "user data");
        let omp = store.harness_get("omp")?.ok_or("omp row must exist")?;
        assert!(omp.env.is_empty(), "HOME must not be written when skipped");
        Ok(())
    }

    #[test]
    fn setup_harness_omp_fails_before_checkout_when_row_missing() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::open_in_memory()?;
        store.harness_delete("omp")?;
        let checkout = temp.path().join("harnesses").join("omp");
        let detection = Detection {
            agy: None,
            omp: Some(PathBuf::from("/bin/omp")),
            vibe_acp: None,
            git: PathBuf::from("git"),
            bun: None,
            bash: None,
        };
        let mut output = Vec::new();
        let err = setup_harness(
            &mut output,
            &store,
            &omp_spec(),
            &detection,
            &temp.path().join("harnesses"),
            &checkout,
            "ext::should-never-run",
        )
        .expect_err("missing row must fail before checkout");
        assert!(err.to_string().contains("not found"), "error: {err}");
        assert!(!checkout.exists(), "checkout must not be created");
        Ok(())
    }
}
