//! `just init` orchestrator.
//!
//! Steps: context-aware default paths (deploy destination detection), tool
//! detection (`git` required), harness menu, one-time legacy `assistant/`
//! migration, config-file inspection, runtime directory scaffolding, harness
//! config checkouts with SQLite env seeding, and Holocron initialization, all
//! consuming [`InitContext`].

use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crate::{Result, step};

mod checkout;
mod config;
mod detect;
mod harnesses;
mod holocron;
mod prompt;
mod scaffold;
mod symlink;

use config::ConfigStatus;
use detect::{Detection, HarnessKind};
use scaffold::LegacyMigration;

/// Usage line printed when `init` arguments are invalid.
pub const INIT_USAGE: &str =
    "usage: just init [--workspace-dir <path>] [--database <path>] [--config <path>]";

/// Default deploy destination of `scripts/deploy.sh` (`DEFAULT_DEST`).
/// `init` probes `<DEFAULT_DEPLOY_DEST>/scomp-core` to detect a deployed
/// instance (priority 2 of the context-aware default chain).
pub const DEFAULT_DEPLOY_DEST: &str = "/opt/scomp-core";

/// Environment variable overriding the deploy destination; the same variable
/// `scripts/deploy.sh` honors (priority 1 of the context-aware default chain).
pub const DEPLOY_DEST_ENV: &str = "SCOMP_DEPLOY_DEST";

/// Which `init` paths were given explicitly on the command line.
///
/// Explicit flags always win over context-aware defaults: a path given
/// explicitly is never replaced by a detected default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExplicitPaths {
    pub workspace_dir: bool,
    pub database: bool,
    pub config: bool,
}

impl ExplicitPaths {
    /// `true` when every path was given explicitly; no default is left to
    /// resolve, so detection and prompting are skipped entirely.
    fn is_fully_explicit(&self) -> bool {
        self.workspace_dir && self.database && self.config
    }
}

/// Parsed `init` arguments; defaults derive from the repository root (P6).
#[derive(Debug, Clone)]
pub struct InitArgs {
    pub workspace_dir: PathBuf,
    pub database: PathBuf,
    pub config: PathBuf,
    /// Paths given explicitly on the command line (see [`ExplicitPaths`]).
    pub explicit: ExplicitPaths,
}

impl InitArgs {
    /// Parse `init` arguments. Unknown arguments or missing values are errors;
    /// the caller prints [`INIT_USAGE`] and exits with code 2.
    ///
    /// Paths not given explicitly default to the repository root; the
    /// context-aware priority chain (see [`InitArgs::with_context_defaults`])
    /// may replace those defaults later, but explicit flags always win.
    pub fn parse(args: &[String]) -> std::result::Result<InitArgs, String> {
        let root = crate::workspace_root().map_err(|error| error.to_string())?;
        let mut workspace_dir = root.join("workspace");
        let mut database = root.join("data").join("scomp.db");
        let mut config = root.join("scomp.toml");
        let mut explicit = ExplicitPaths::default();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let (slot, explicit_flag) = match arg.as_str() {
                "--workspace-dir" => (&mut workspace_dir, &mut explicit.workspace_dir),
                "--database" => (&mut database, &mut explicit.database),
                "--config" => (&mut config, &mut explicit.config),
                other => return Err(format!("unknown argument '{other}'")),
            };
            let value = iter
                .next()
                .ok_or_else(|| format!("missing value for '{arg}'"))?;
            *slot = PathBuf::from(value);
            *explicit_flag = true;
        }
        Ok(InitArgs {
            workspace_dir,
            database,
            config,
            explicit,
        })
    }

    /// Return a copy of these arguments with context-aware defaults applied to
    /// every path that was NOT given explicitly on the command line.
    ///
    /// Priority chain (explicit flags always win):
    /// 1. [`DEPLOY_DEST_ENV`] is set: all defaults derive from it and no
    ///    prompt is shown — an explicit environment variable means explicit
    ///    intent.
    /// 2. Otherwise, when the deployed `scomp-core` binary exists at
    ///    [`DEFAULT_DEPLOY_DEST`], ask whether to target `/opt/scomp-core`
    ///    (default yes: detection is strong evidence).
    /// 3. Otherwise keep the repo-local defaults from `workspace_root()`.
    ///
    /// When every path was given explicitly there is nothing to resolve, so
    /// no detection and no prompt happens at all.
    pub fn with_context_defaults<R: BufRead, W: Write>(
        &self,
        reader: &mut R,
        writer: &mut W,
    ) -> Result<InitArgs> {
        let deploy_dest = deploy_dest_from_env(std::env::var_os(DEPLOY_DEST_ENV));
        let deployed_binary = detect::deployed_binary_exists(Path::new(DEFAULT_DEPLOY_DEST));
        Ok(resolve_context_defaults(
            reader,
            writer,
            self,
            deploy_dest.as_deref(),
            deployed_binary,
        )?)
    }
}

/// Resolve the [`DEPLOY_DEST_ENV`] override to a path; an empty value counts
/// as unset, matching the `:-` fallback of `scripts/deploy.sh`.
///
/// Pure helper so tests can exercise it without mutating environment
/// variables.
fn deploy_dest_from_env(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Default paths derived from a deploy destination (priorities 1 and 2 of the
/// context-aware default chain).
#[derive(Debug)]
struct DefaultPaths {
    workspace_dir: PathBuf,
    database: PathBuf,
    config: PathBuf,
}

impl DefaultPaths {
    fn from_deploy_dest(dest: &Path) -> DefaultPaths {
        DefaultPaths {
            workspace_dir: dest.join("workspace"),
            database: dest.join("data").join("scomp.db"),
            config: dest.join("scomp.toml"),
        }
    }
}

/// Pure core of [`InitArgs::with_context_defaults`]: pick the default paths
/// from the execution context and apply them to `parsed`.
///
/// * `deploy_dest` is the [`DEPLOY_DEST_ENV`] value when set (priority 1).
/// * `deployed_binary` reports whether the `scomp-core` binary exists at
///   [`DEFAULT_DEPLOY_DEST`] (priority 2 detection).
/// * `parsed` carries the explicit flags and values plus the repo-local
///   defaults that `parse` filled in for the other paths (priority 3).
///
/// Split from [`InitArgs::with_context_defaults`] so tests can inject the
/// environment and filesystem facts; environment variables must not be
/// mutated in tests.
fn resolve_context_defaults<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    parsed: &InitArgs,
    deploy_dest: Option<&Path>,
    deployed_binary: bool,
) -> std::io::Result<InitArgs> {
    if parsed.explicit.is_fully_explicit() {
        // Every path is explicit: no default is left to resolve, so skip
        // detection and prompting entirely (piped stdin stays untouched).
        return Ok(parsed.clone());
    }
    let dest = match deploy_dest {
        // Priority 1: an explicit environment variable means explicit intent.
        Some(dest) => {
            writeln!(
                writer,
                "xtask: {}={}; defaulting to the deploy destination",
                DEPLOY_DEST_ENV,
                dest.display()
            )?;
            Some(dest)
        }
        // Priority 2: a deployed instance at the default destination.
        None if deployed_binary => {
            let dest = Path::new(DEFAULT_DEPLOY_DEST);
            let question = format!(
                "Deployed instance detected at {}. Target it?",
                dest.display()
            );
            if prompt::confirm_with_default(reader, writer, &question, true)? {
                Some(dest)
            } else {
                None
            }
        }
        // Priority 3: no deployment context; keep the repo-local defaults.
        None => None,
    };
    let Some(dest) = dest else {
        return Ok(parsed.clone());
    };
    let defaults = DefaultPaths::from_deploy_dest(dest);
    Ok(InitArgs {
        workspace_dir: if parsed.explicit.workspace_dir {
            parsed.workspace_dir.clone()
        } else {
            defaults.workspace_dir
        },
        database: if parsed.explicit.database {
            parsed.database.clone()
        } else {
            defaults.database
        },
        config: if parsed.explicit.config {
            parsed.config.clone()
        } else {
            defaults.config
        },
        explicit: parsed.explicit,
    })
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

    step("resolve context-aware default paths");
    let args = args.with_context_defaults(&mut reader, &mut writer)?;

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
    let config_status = config::process_config(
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
    fn deploy_dest_env_empty_counts_as_unset() {
        assert_eq!(deploy_dest_from_env(None), None);
        assert_eq!(deploy_dest_from_env(Some(OsString::new())), None);
        assert_eq!(
            deploy_dest_from_env(Some(OsString::from("/tmp/prod"))),
            Some(PathBuf::from("/tmp/prod"))
        );
    }

    #[test]
    fn context_defaults_env_var_derives_deploy_paths_without_prompt() -> Result<()> {
        // Priority 1: SCOMP_DEPLOY_DEST set -> every default derives from it,
        // no prompt is shown.
        let parsed = InitArgs::parse(&[]).expect("parse");
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let resolved = resolve_context_defaults(
            &mut reader,
            &mut output,
            &parsed,
            Some(Path::new("/tmp/prod")),
            false,
        )?;
        assert_eq!(resolved.workspace_dir, PathBuf::from("/tmp/prod/workspace"));
        assert_eq!(resolved.database, PathBuf::from("/tmp/prod/data/scomp.db"));
        assert_eq!(resolved.config, PathBuf::from("/tmp/prod/scomp.toml"));
        let printed = String::from_utf8(output)?;
        assert!(
            printed.contains("SCOMP_DEPLOY_DEST=/tmp/prod"),
            "output: {printed}"
        );
        assert!(!printed.contains("Target it?"), "output: {printed}");
        Ok(())
    }

    #[test]
    fn context_defaults_explicit_flags_win_over_env_var() -> Result<()> {
        let parsed = InitArgs::parse(&[
            "--workspace-dir".to_owned(),
            "/tmp/ws".to_owned(),
            "--database".to_owned(),
            "/tmp/db.sqlite".to_owned(),
        ])
        .expect("parse");
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let resolved = resolve_context_defaults(
            &mut reader,
            &mut output,
            &parsed,
            Some(Path::new("/tmp/prod")),
            false,
        )?;
        assert_eq!(resolved.workspace_dir, PathBuf::from("/tmp/ws"));
        assert_eq!(resolved.database, PathBuf::from("/tmp/db.sqlite"));
        assert_eq!(resolved.config, PathBuf::from("/tmp/prod/scomp.toml"));
        Ok(())
    }

    #[test]
    fn context_defaults_detected_binary_defaults_to_yes_on_eof() -> Result<()> {
        // Priority 2: the deployed binary is detected; EOF answers the prompt
        // with the default: yes.
        let parsed = InitArgs::parse(&[]).expect("parse");
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let resolved = resolve_context_defaults(&mut reader, &mut output, &parsed, None, true)?;
        let dest = Path::new(DEFAULT_DEPLOY_DEST);
        assert_eq!(resolved.workspace_dir, dest.join("workspace"));
        assert_eq!(resolved.database, dest.join("data").join("scomp.db"));
        assert_eq!(resolved.config, dest.join("scomp.toml"));
        let printed = String::from_utf8(output)?;
        let expected = format!(
            "Deployed instance detected at {}. Target it? [Y/n]",
            DEFAULT_DEPLOY_DEST
        );
        assert!(printed.contains(&expected), "output: {printed}");
        Ok(())
    }

    #[test]
    fn context_defaults_detected_binary_declined_keeps_repo_local() -> Result<()> {
        // Priority 2 declined: fall through to the repo-local defaults.
        let parsed = InitArgs::parse(&[]).expect("parse");
        let mut reader = &b"no\n"[..];
        let mut output = Vec::new();
        let resolved = resolve_context_defaults(&mut reader, &mut output, &parsed, None, true)?;
        assert_eq!(resolved.workspace_dir, parsed.workspace_dir);
        assert_eq!(resolved.database, parsed.database);
        assert_eq!(resolved.config, parsed.config);
        let root = crate::workspace_root().expect("workspace root");
        assert_eq!(resolved.workspace_dir, root.join("workspace"));
        assert_eq!(resolved.database, root.join("data").join("scomp.db"));
        assert_eq!(resolved.config, root.join("scomp.toml"));
        Ok(())
    }

    #[test]
    fn context_defaults_no_context_keeps_repo_local_without_output() -> Result<()> {
        // Priority 3: no env var, no deployed binary -> repo-local defaults,
        // no prompt and no output.
        let parsed = InitArgs::parse(&[]).expect("parse");
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let resolved = resolve_context_defaults(&mut reader, &mut output, &parsed, None, false)?;
        assert_eq!(resolved.workspace_dir, parsed.workspace_dir);
        assert_eq!(resolved.database, parsed.database);
        assert_eq!(resolved.config, parsed.config);
        assert!(output.is_empty(), "expected no output: {output:?}");
        Ok(())
    }

    #[test]
    fn context_defaults_fully_explicit_skips_detection_and_prompt() -> Result<()> {
        // Every path explicit: no default is left to resolve, so neither the
        // env var nor a detected binary triggers output or consumes input.
        let parsed = InitArgs::parse(&[
            "--workspace-dir".to_owned(),
            "/tmp/ws".to_owned(),
            "--database".to_owned(),
            "/tmp/db.sqlite".to_owned(),
            "--config".to_owned(),
            "/tmp/scomp.toml".to_owned(),
        ])
        .expect("parse");
        let mut reader = &b"no\n"[..];
        let mut output = Vec::new();
        let resolved = resolve_context_defaults(
            &mut reader,
            &mut output,
            &parsed,
            Some(Path::new("/tmp/prod")),
            true,
        )?;
        assert_eq!(resolved.workspace_dir, parsed.workspace_dir);
        assert_eq!(resolved.database, parsed.database);
        assert_eq!(resolved.config, parsed.config);
        assert!(output.is_empty(), "expected no output: {output:?}");
        Ok(())
    }

    #[test]
    fn context_defaults_are_idempotent() -> Result<()> {
        let parsed = InitArgs::parse(&[]).expect("parse");
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let once = resolve_context_defaults(
            &mut reader,
            &mut output,
            &parsed,
            Some(Path::new("/tmp/prod")),
            false,
        )?;
        let mut reader2 = &b""[..];
        let mut output2 = Vec::new();
        let twice = resolve_context_defaults(
            &mut reader2,
            &mut output2,
            &once,
            Some(Path::new("/tmp/prod")),
            false,
        )?;
        assert_eq!(once.workspace_dir, twice.workspace_dir);
        assert_eq!(once.database, twice.database);
        assert_eq!(once.config, twice.config);
        Ok(())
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

    fn detection_with(agy: Option<&str>, omp: Option<&str>, vibe: Option<&str>) -> Detection {
        Detection {
            agy: agy.map(PathBuf::from),
            omp: omp.map(PathBuf::from),
            vibe_acp: vibe.map(PathBuf::from),
            git: PathBuf::from("/usr/bin/git"),
            bun: None,
            bash: None,
        }
    }

    #[test]
    fn harness_menu_skips_when_none_installed() -> Result<()> {
        let detection = detection_with(None, None, None);
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let selected = harness_menu(&mut reader, &mut output, &detection)?;
        assert!(selected.is_empty());
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("agy [not installed"));
        assert!(printed.contains("omp [not installed"));
        assert!(printed.contains("vibe-acp [not installed"));
        Ok(())
    }

    #[test]
    fn harness_menu_handles_yes_no_and_default_yes() -> Result<()> {
        let detection = detection_with(Some("/bin/agy"), Some("/bin/omp"), Some("/bin/vibe-acp"));

        let mut reader = &b"yes\nyes\nyes\n"[..];
        let mut output = Vec::new();
        assert_eq!(
            harness_menu(&mut reader, &mut output, &detection)?,
            vec![HarnessKind::Agy, HarnessKind::Omp, HarnessKind::Vibe]
        );

        let mut reader = &b"no\nno\nno\n"[..];
        let mut output = Vec::new();
        assert!(harness_menu(&mut reader, &mut output, &detection)?.is_empty());

        // Empty / EOF defaults to yes.
        let mut reader = &b""[..];
        let mut output = Vec::new();
        assert_eq!(
            harness_menu(&mut reader, &mut output, &detection)?,
            vec![HarnessKind::Agy, HarnessKind::Omp, HarnessKind::Vibe]
        );
        Ok(())
    }

    #[test]
    fn harness_menu_handles_mixed_installed_and_missing() -> Result<()> {
        let detection = detection_with(None, Some("/bin/omp"), Some("/bin/vibe-acp"));
        let mut reader = &b"no\nyes\n"[..];
        let mut output = Vec::new();
        let selected = harness_menu(&mut reader, &mut output, &detection)?;
        assert_eq!(selected, vec![HarnessKind::Vibe]);
        let printed = String::from_utf8(output)?;
        assert!(printed.contains("agy [not installed"));
        assert!(printed.contains("omp found at /bin/omp"));
        assert!(printed.contains("vibe-acp found at /bin/vibe-acp"));
        Ok(())
    }
}
