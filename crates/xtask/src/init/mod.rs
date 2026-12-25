//! `just init` orchestrator.
//!
//! Steps: tool detection (`git` required), harness menu, one-time legacy
//! `assistant/` migration, config-file inspection, runtime directory
//! scaffolding, harness config checkouts with SQLite env seeding, and
//! Holocron initialization, all consuming [`InitContext`].

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crate::{Result, step};

mod checkout;
mod detect;
mod harnesses;
mod holocron;
mod prompt;
mod scaffold;

use detect::{Detection, HarnessKind};
use scaffold::{ConfigStatus, LegacyMigration};

/// Usage line printed when `init` arguments are invalid.
pub const INIT_USAGE: &str =
    "usage: just init [--workspace-dir <path>] [--database <path>] [--config <path>]";

/// Parsed `init` arguments; defaults derive from the repository root (P6).
#[derive(Debug, Clone)]
pub struct InitArgs {
    pub workspace_dir: PathBuf,
    pub database: PathBuf,
    pub config: PathBuf,
}

impl InitArgs {
    /// Parse `init` arguments. Unknown arguments or missing values are errors;
    /// the caller prints [`INIT_USAGE`] and exits with code 2.
    pub fn parse(args: &[String]) -> std::result::Result<InitArgs, String> {
        let root = crate::workspace_root().map_err(|error| error.to_string())?;
        let mut workspace_dir = root.join("workspace");
        let mut database = root.join("data").join("scomp.db");
        let mut config = root.join("scomp.toml");
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let slot = match arg.as_str() {
                "--workspace-dir" => &mut workspace_dir,
                "--database" => &mut database,
                "--config" => &mut config,
                other => return Err(format!("unknown argument '{other}'")),
            };
            let value = iter
                .next()
                .ok_or_else(|| format!("missing value for '{arg}'"))?;
            *slot = PathBuf::from(value);
        }
        Ok(InitArgs {
            workspace_dir,
            database,
            config,
        })
    }
}

/// Shared state for the init orchestration, consumed by the later steps
/// (harness checkouts + SQLite seeding, Holocron setup).
#[derive(Debug)]
pub struct InitContext {
    pub workspace_dir: PathBuf,
    pub database: PathBuf,
    pub config_path: PathBuf,
    pub detection: Detection,
    /// Harnesses selected in the menu (installed and confirmed).
    pub selected_harnesses: Vec<HarnessKind>,
}

/// Run `just init` with the parsed arguments.
pub fn run(args: &InitArgs) -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    step("detect required tools");
    let detection = detect::detect()?;
    if detection.bun.is_none() {
        writeln!(
            writer,
            "xtask: warning: bun not found on PATH; the Holocron dependency install will be skipped."
        )?;
    }
    if detection.bash.is_none() {
        writeln!(
            writer,
            "xtask: warning: bash not found on PATH; the agy config linking step will be skipped."
        )?;
    }

    step("harness selection");
    let selected_harnesses = harness_menu(&mut reader, &mut writer, &detection)?;

    step("legacy assistant/ migration check");
    let migration =
        scaffold::migrate_legacy_assistant(&mut reader, &mut writer, &args.workspace_dir)?;

    step("config file check");
    let workdir_value = match migration {
        LegacyMigration::Renamed => Some(resolve_workdir_value(&args.workspace_dir, &args.config)?),
        _ => None,
    };
    let config_status = scaffold::process_config(
        &mut reader,
        &mut writer,
        &args.config,
        workdir_value.as_deref(),
    )?;
    if config_status == ConfigStatus::Missing {
        writeln!(
            writer,
            "xtask: config file '{}' does not exist.",
            args.config.display()
        )?;
        writeln!(writer, "  Create or update it with:")?;
        writeln!(
            writer,
            "    just config-init --config {}",
            args.config.display()
        )?;
        writeln!(
            writer,
            "  (standalone binary without a repo checkout: scomp-core --config {} init)",
            args.config.display()
        )?;
    }

    step("create runtime directories");
    scaffold::create_runtime_dirs(&args.workspace_dir)?;

    let context = InitContext {
        workspace_dir: args.workspace_dir.clone(),
        database: args.database.clone(),
        config_path: args.config.clone(),
        detection,
        selected_harnesses,
    };

    step("harness checkouts and SQLite env seeding");
    harnesses::run(&mut writer, &context)?;

    step("Holocron initialization");
    holocron::run(&mut writer, &context)?;

    print_summary(&mut writer, &context)?;
    Ok(())
}

/// Derive the `assistant.workdir` value to write into `config_path`.
///
/// Relative paths are resolved against the current directory without resolving
/// symlinks. When `workspace_dir` and `config_path` share the same parent
/// directory, returns the workspace directory's basename; otherwise returns
/// the absolute path of `workspace_dir`. Rejects non-UTF-8 paths.
fn resolve_workdir_value(workspace_dir: &Path, config_path: &Path) -> Result<String> {
    let cwd = std::env::current_dir()?;
    resolve_workdir_value_from(&cwd, workspace_dir, config_path)
}

/// Pure implementation of [`resolve_workdir_value`] taking an explicit `cwd`.
fn resolve_workdir_value_from(
    cwd: &Path,
    workspace_dir: &Path,
    config_path: &Path,
) -> Result<String> {
    let abs_workspace = if workspace_dir.is_absolute() {
        workspace_dir.to_path_buf()
    } else {
        cwd.join(workspace_dir)
    };
    let abs_config = if config_path.is_absolute() {
        config_path.to_path_buf()
    } else {
        cwd.join(config_path)
    };
    let candidate = if abs_workspace.parent() == abs_config.parent() {
        abs_workspace
            .file_name()
            .map(Path::new)
            .unwrap_or(&abs_workspace)
    } else {
        &abs_workspace
    };
    let text = candidate.to_str().ok_or_else(|| {
        format!(
            "workspace path '{}' is not valid UTF-8",
            workspace_dir.display()
        )
    })?;
    Ok(text.to_owned())
}

/// Harness menu: list each known harness with its installed status.
///
/// Harnesses whose command is not on `PATH` are shown as
/// `[not installed — skipped]` and are never selectable; init never installs
/// binaries (D6). Installed harnesses are offered with a yes/no prompt that
/// defaults to yes, so piped empty input selects them.
fn harness_menu<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    detection: &Detection,
) -> Result<Vec<HarnessKind>> {
    writeln!(writer, "xtask: harnesses:")?;
    let mut selected = Vec::new();
    for kind in HarnessKind::ALL {
        match detection.harness_path(kind) {
            Some(path) => {
                writeln!(writer, "  {} found at {}", kind.command(), path.display())?;
                let question = format!("Set up harness '{}'?", kind.command());
                if prompt::confirm_with_default(reader, writer, &question, true)? {
                    selected.push(kind);
                }
            }
            None => {
                writeln!(writer, "  {} [not installed — skipped]", kind.command())?;
            }
        }
    }
    Ok(selected)
}

/// Print the final summary of the init run.
fn print_summary<W: Write>(writer: &mut W, context: &InitContext) -> Result<()> {
    writeln!(writer, "xtask: init summary")?;
    writeln!(
        writer,
        "  workspace dir: {}",
        context.workspace_dir.display()
    )?;
    writeln!(writer, "  database:      {}", context.database.display())?;
    writeln!(writer, "  config file:   {}", context.config_path.display())?;
    writeln!(
        writer,
        "  git:           {}",
        context.detection.git.display()
    )?;
    if context.selected_harnesses.is_empty() {
        writeln!(writer, "  harnesses:     none selected")?;
    } else {
        let commands: Vec<&str> = context
            .selected_harnesses
            .iter()
            .map(|kind| kind.command())
            .collect();
        writeln!(writer, "  harnesses:     {}", commands.join(", "))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rejects_unknown_argument() {
        let args = vec!["--bogus".to_owned()];
        let error = InitArgs::parse(&args).expect_err("unknown argument must fail");
        assert!(error.contains("--bogus"), "error: {error}");
    }

    #[test]
    fn parse_rejects_missing_value() {
        let args = vec!["--workspace-dir".to_owned()];
        let error = InitArgs::parse(&args).expect_err("missing value must fail");
        assert!(error.contains("--workspace-dir"), "error: {error}");
    }

    #[test]
    fn parse_accepts_all_flags() {
        let args = vec![
            "--workspace-dir".to_owned(),
            "/tmp/ws".to_owned(),
            "--database".to_owned(),
            "/tmp/db.sqlite".to_owned(),
            "--config".to_owned(),
            "/tmp/scomp.toml".to_owned(),
        ];
        let parsed = InitArgs::parse(&args).expect("valid args");
        assert_eq!(parsed.workspace_dir, PathBuf::from("/tmp/ws"));
        assert_eq!(parsed.database, PathBuf::from("/tmp/db.sqlite"));
        assert_eq!(parsed.config, PathBuf::from("/tmp/scomp.toml"));
    }

    #[test]
    fn parse_defaults_derive_from_workspace_root() {
        let parsed = InitArgs::parse(&[]).expect("defaults");
        let root = crate::workspace_root().expect("workspace root");
        assert_eq!(parsed.workspace_dir, root.join("workspace"));
        assert_eq!(parsed.database, root.join("data").join("scomp.db"));
        assert_eq!(parsed.config, root.join("scomp.toml"));
    }

    #[test]
    fn resolve_workdir_value_colocated_and_separate() -> Result<()> {
        let cwd = Path::new("/repo");
        assert_eq!(
            resolve_workdir_value_from(cwd, Path::new("workspace"), Path::new("scomp.toml"),)?,
            "workspace"
        );
        assert_eq!(
            resolve_workdir_value_from(
                cwd,
                Path::new("/opt/scomp/custom-ws"),
                Path::new("/opt/scomp/scomp.toml"),
            )?,
            "custom-ws"
        );
        assert_eq!(
            resolve_workdir_value_from(
                cwd,
                Path::new("/opt/scomp/workspace"),
                Path::new("/etc/scomp/scomp.toml"),
            )?,
            "/opt/scomp/workspace"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn resolve_workdir_value_rejects_non_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad = Path::new(OsStr::from_bytes(b"/tmp/ws-\xff"));
        let err = resolve_workdir_value_from(Path::new("/repo"), bad, Path::new("/etc/scomp.toml"))
            .expect_err("non-utf8 must fail");
        assert!(err.to_string().contains("not valid UTF-8"), "error: {err}");
    }

    fn detection_with(agy: Option<&str>, vibe: Option<&str>) -> Detection {
        Detection {
            agy: agy.map(PathBuf::from),
            vibe_acp: vibe.map(PathBuf::from),
            git: PathBuf::from("/usr/bin/git"),
            bun: None,
            bash: None,
        }
    }

    #[test]
    fn harness_menu_skips_when_neither_installed() -> Result<()> {
        let detection = detection_with(None, None);
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let selected = harness_menu(&mut reader, &mut output, &detection)?;
        assert!(selected.is_empty());
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("agy [not installed"));
        assert!(printed.contains("vibe-acp [not installed"));
        Ok(())
    }

    #[test]
    fn harness_menu_handles_yes_no_and_default_yes() -> Result<()> {
        let detection = detection_with(Some("/bin/agy"), Some("/bin/vibe-acp"));

        let mut reader = &b"yes\nyes\n"[..];
        let mut output = Vec::new();
        assert_eq!(
            harness_menu(&mut reader, &mut output, &detection)?,
            vec![HarnessKind::Agy, HarnessKind::Vibe]
        );

        let mut reader = &b"no\nno\n"[..];
        let mut output = Vec::new();
        assert!(harness_menu(&mut reader, &mut output, &detection)?.is_empty());

        // Empty / EOF defaults to yes.
        let mut reader = &b""[..];
        let mut output = Vec::new();
        assert_eq!(
            harness_menu(&mut reader, &mut output, &detection)?,
            vec![HarnessKind::Agy, HarnessKind::Vibe]
        );
        Ok(())
    }

    #[test]
    fn harness_menu_handles_mixed_installed_and_missing() -> Result<()> {
        let detection = detection_with(None, Some("/bin/vibe-acp"));
        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        let selected = harness_menu(&mut reader, &mut output, &detection)?;
        assert_eq!(selected, vec![HarnessKind::Vibe]);
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("agy [not installed"));
        assert!(printed.contains("vibe-acp found at /bin/vibe-acp"));
        Ok(())
    }
}
