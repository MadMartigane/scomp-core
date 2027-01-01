//! `scomp.toml` inspection, obsolete-config auto-fix, and backup helpers for
//! `just init`.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use toml::Value;

use crate::Result;

use super::prompt;

/// Status of the config file after init inspected it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigStatus {
    /// The config file does not exist.
    Missing,
    /// The config file parsed as a generic TOML table.
    Parsed,
    /// The config file exists but is not valid TOML.
    Unparseable,
}

/// Obsolete config elements detected in `scomp.toml`.
///
/// The current `scomp-core` parser rejects these with `deny_unknown_fields`,
/// so a desynchronized config can block the server from starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ObsoleteConfig {
    /// Top-level `default_harness` key.
    default_harness: bool,
    /// `[harnesses.*]` tables.
    harnesses_tables: bool,
}

impl ObsoleteConfig {
    /// Detect the obsolete elements in a parsed config table.
    fn detect(table: &toml::Table) -> Self {
        Self {
            default_harness: table.contains_key("default_harness"),
            harnesses_tables: matches!(table.get("harnesses"), Some(Value::Table(_))),
        }
    }

    /// Whether any obsolete element was detected.
    fn is_empty(&self) -> bool {
        !self.default_harness && !self.harnesses_tables
    }

    /// Human-readable descriptions of the detected elements, for display.
    fn items(&self) -> Vec<&'static str> {
        let mut items = Vec::new();
        if self.default_harness {
            items.push("top-level 'default_harness'");
        }
        if self.harnesses_tables {
            items.push("'[harnesses.*]' tables");
        }
        items
    }
}

/// Inspect the config file at `config_path`, offering to auto-fix obsolete
/// config and optionally updating `assistant.workdir`.
///
/// * Obsolete config — a top-level `default_harness` or `[harnesses.*]` tables
///   — is listed and the user is asked
///   `Obsolete config detected. Fix automatically? [y/N]` (default: no).
///   When confirmed, [`auto_fix_config`] backs the file up to
///   `<config_path>.bak.<YYYYMMDD_HHMMSS>`, strips the obsolete keys, repoints
///   a legacy or missing `assistant.workdir` only when `workdir_update` is
///   `Some`, writes the config back (preserving file mode on Unix), and prints
///   a summary. When declined, manual instructions are printed and the file is
///   left untouched. A clean config triggers no prompt and no action, so
///   re-running init is idempotent.
/// * When no obsolete config is detected but `workdir_update` is `Some`,
///   `assistant.workdir` is set to that value via a `toml::Table` round-trip —
///   but only when the current value is the legacy `"assistant"` default or
///   missing; a custom value is left untouched.
/// * A missing file yields [`ConfigStatus::Missing`] so the caller can point to
///   the `scomp-core init` CLI; an unparseable file yields
///   [`ConfigStatus::Unparseable`] after printing manual instructions (when an
///   update was requested) or a plain warning, and init continues.
pub fn process_config<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    config_path: &Path,
    workdir_update: Option<&str>,
) -> Result<ConfigStatus> {
    let text = match fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(ConfigStatus::Missing),
        Err(error) => return Err(error.into()),
    };
    let mut table: toml::Table = match toml::from_str(&text) {
        Ok(table) => table,
        Err(_) => {
            match workdir_update {
                Some(workdir) => {
                    writeln!(
                        writer,
                        "xtask: warning: config file '{}' is not valid TOML; could not update assistant.workdir automatically.",
                        config_path.display()
                    )?;
                    writeln!(
                        writer,
                        "  Set it manually: edit '{}' and set workdir = \"{workdir}\" in the [assistant] table.",
                        config_path.display()
                    )?;
                }
                None => {
                    writeln!(
                        writer,
                        "xtask: warning: config file '{}' is not valid TOML; init leaves it untouched.",
                        config_path.display()
                    )?;
                }
            }
            return Ok(ConfigStatus::Unparseable);
        }
    };
    let obsolete = ObsoleteConfig::detect(&table);
    if !obsolete.is_empty() {
        writeln!(
            writer,
            "xtask: warning: config file '{}' contains obsolete config rejected by the current scomp-core parser (deny_unknown_fields):",
            config_path.display()
        )?;
        for item in obsolete.items() {
            writeln!(writer, "  - {item}")?;
        }
        if prompt::confirm(
            reader,
            writer,
            "Obsolete config detected. Fix automatically?",
        )? {
            auto_fix_config(writer, config_path, &text, &mut table, workdir_update)?;
        } else {
            print_manual_instructions(writer, config_path, &obsolete)?;
        }
        return Ok(ConfigStatus::Parsed);
    }
    if let Some(workdir) = workdir_update {
        update_workdir(writer, config_path, &mut table, workdir)?;
    }
    Ok(ConfigStatus::Parsed)
}

/// Print manual fix instructions for the detected obsolete config elements
/// (the user declined the automatic fix).
fn print_manual_instructions<W: Write>(
    writer: &mut W,
    config_path: &Path,
    obsolete: &ObsoleteConfig,
) -> Result<()> {
    if obsolete.default_harness {
        writeln!(
            writer,
            "xtask: warning: config file '{}' contains top-level 'default_harness', which the current scomp-core parser rejects (deny_unknown_fields). Remove it manually; init does not delete it.",
            config_path.display()
        )?;
    }
    if obsolete.harnesses_tables {
        writeln!(
            writer,
            "xtask: warning: config file '{}' contains '[harnesses.*]' tables, which the current scomp-core parser rejects (deny_unknown_fields). Remove them manually; init does not delete them.",
            config_path.display()
        )?;
    }
    Ok(())
}

/// Write a backup of `config_path` to `backup_path` without overwriting an
/// existing file or following symlinks. On Unix, restricts permissions to
/// `source_mode & 0o600`.
fn write_backup_file(config_path: &Path, backup_path: &Path, original_text: &str) -> Result<()> {
    #[cfg(unix)]
    let backup_mode = {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(config_path)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(format!(
                "refusing to back up non-regular config file '{}'",
                config_path.display()
            )
            .into());
        }
        meta.permissions().mode() & 0o600
    };

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(backup_mode);
    }
    let mut file = options.open(backup_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(backup_mode))?;
    }
    file.write_all(original_text.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// Auto-fix obsolete config: back up the original file, strip the obsolete
/// keys, optionally repoint a legacy or missing `assistant.workdir`, and write
/// the config back.
///
/// * The backup is written to `<config_path>.bak.<YYYYMMDD_HHMMSS>` (UTC)
///   before any modification; a backup failure aborts the fix and leaves the
///   config untouched.
/// * Only `default_harness` and the `[harnesses.*]` tables are removed; every
///   other key is preserved.
/// * When `workdir_update` is `Some(target)`, `assistant.workdir` is set to
///   `target` only when it is currently `"assistant"` or missing; a custom
///   value is never overridden.
fn auto_fix_config<W: Write>(
    writer: &mut W,
    config_path: &Path,
    original_text: &str,
    table: &mut toml::Table,
    workdir_update: Option<&str>,
) -> Result<()> {
    let backup_path = backup_path(config_path)?;
    write_backup_file(config_path, &backup_path, original_text)?;
    let mut changes = vec![format!("backup written to '{}'", backup_path.display())];

    if table.remove("default_harness").is_some() {
        changes.push("removed top-level 'default_harness'".to_owned());
    }
    if matches!(table.get("harnesses"), Some(Value::Table(_))) {
        let _ = table.remove("harnesses");
        changes.push("removed '[harnesses.*]' tables".to_owned());
    }
    if let Some(workdir_target) = workdir_update {
        match set_workdir_if_legacy(table, workdir_target) {
            WorkdirOutcome::Updated(value) => {
                changes.push(format!("set assistant.workdir = \"{value}\""));
            }
            WorkdirOutcome::Kept(current) => {
                changes.push(format!("kept custom assistant.workdir = \"{current}\""));
            }
            WorkdirOutcome::NotATable => {
                changes.push("left the non-table 'assistant' key untouched".to_owned());
            }
        }
    }

    let rendered = toml::to_string_pretty(table)?;
    crate::bump::write_file_atomic(config_path, rendered.as_bytes())?;

    writeln!(
        writer,
        "xtask: fixed obsolete config in '{}'.",
        config_path.display()
    )?;
    for change in &changes {
        writeln!(writer, "  - {change}")?;
    }
    Ok(())
}

/// Outcome of inspecting and possibly updating `assistant.workdir`.
enum WorkdirOutcome {
    /// `assistant.workdir` was set to the contained value.
    Updated(String),
    /// A custom or already-updated value was kept: the contained value.
    Kept(String),
    /// The `[assistant]` key exists but is not a table.
    NotATable,
}

/// Set `assistant.workdir` to `target` when it is currently `"assistant"` or
/// missing; a custom value is kept and a non-table `[assistant]` key is left
/// untouched. Creates the `[assistant]` table when it is missing.
fn set_workdir_if_legacy(table: &mut toml::Table, target: &str) -> WorkdirOutcome {
    let entry = table
        .entry("assistant")
        .or_insert_with(|| Value::Table(toml::Table::new()));
    let Some(assistant) = entry.as_table_mut() else {
        return WorkdirOutcome::NotATable;
    };
    let current = assistant
        .get("workdir")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match current.as_deref() {
        Some("assistant") | None => {
            assistant.insert("workdir".to_owned(), Value::String(target.to_owned()));
            WorkdirOutcome::Updated(target.to_owned())
        }
        Some(kept) => WorkdirOutcome::Kept(kept.to_owned()),
    }
}

/// Set `assistant.workdir` in `table` and write the config back when changed.
fn update_workdir<W: Write>(
    writer: &mut W,
    config_path: &Path,
    table: &mut toml::Table,
    workdir: &str,
) -> Result<()> {
    match set_workdir_if_legacy(table, workdir) {
        WorkdirOutcome::Updated(value) => {
            let rendered = toml::to_string_pretty(table)?;
            crate::bump::write_file_atomic(config_path, rendered.as_bytes())?;
            writeln!(
                writer,
                "xtask: updated assistant.workdir = \"{value}\" in '{}'.",
                config_path.display()
            )?;
        }
        WorkdirOutcome::Kept(current) => {
            // Already the target value (idempotent re-run) or a custom value
            // the migration must not clobber.
            writeln!(
                writer,
                "xtask: note: config file '{}' already sets assistant.workdir = \"{current}\"; leaving it unchanged.",
                config_path.display()
            )?;
        }
        WorkdirOutcome::NotATable => {
            writeln!(
                writer,
                "xtask: warning: config file '{}' has a non-table 'assistant' key; leaving it untouched.",
                config_path.display()
            )?;
        }
    }
    Ok(())
}

/// Build the backup path `<config_path>.bak.<YYYYMMDD_HHMMSS>` from the
/// current UTC time.
fn backup_path(config_path: &Path) -> Result<PathBuf> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("system clock is before the UNIX epoch: {error}"))?
        .as_secs();
    Ok(backup_path_with_stamp(config_path, &format_utc_stamp(secs)))
}

/// Build the backup path for an explicit `YYYYMMDD_HHMMSS` stamp.
fn backup_path_with_stamp(config_path: &Path, stamp: &str) -> PathBuf {
    let mut backup = config_path.as_os_str().to_os_string();
    backup.push(format!(".bak.{stamp}"));
    PathBuf::from(backup)
}

/// Format Unix time `secs` (UTC) as `YYYYMMDD_HHMMSS`.
///
/// Std-only on purpose: xtask does not add a date/time crate just for backup
/// file names. Uses Howard Hinnant's `civil_from_days` algorithm.
fn format_utc_stamp(secs: u64) -> String {
    let days = secs / 86_400;
    let secs_of_day = secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    // `z` is always positive for `u64` input, so plain division floors.
    let z = days as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097; // day of era: [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // year of era: [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year: [0, 365]
    let mp = (5 * doy + 2) / 153; // shifted month: [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // day of month: [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_config(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).expect("write config");
        path
    }

    /// List the `scomp.toml.bak.*` backup files in `dir`, sorted by name.
    fn backup_files(dir: &Path) -> Vec<PathBuf> {
        let mut backups: Vec<PathBuf> = fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("dir entry").path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("scomp.toml.bak."))
            })
            .collect();
        backups.sort();
        backups
    }

    #[test]
    fn process_config_missing_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = temp.path().join("scomp.toml");
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let status = process_config(&mut reader, &mut output, &config, None).expect("inspect");
        assert_eq!(status, ConfigStatus::Missing);
        assert!(output.is_empty(), "no output for a missing file");
    }

    #[test]
    fn process_config_warns_on_unsupported_keys_without_touching_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let original = "default_harness = \"agy\"\n\n[harnesses.vibe]\ncommand = \"vibe-acp\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);
        // EOF on the auto-fix prompt defaults to "no": manual instructions
        // are printed and the file is not modified.
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let status = process_config(&mut reader, &mut output, &config, None).expect("inspect");
        assert_eq!(status, ConfigStatus::Parsed);

        let printed = String::from_utf8(output).expect("utf8");
        assert!(printed.contains("default_harness"), "output: {printed}");
        assert!(printed.contains("[harnesses.*]"), "output: {printed}");
        assert!(
            printed.contains("Fix automatically? [y/N]"),
            "output: {printed}"
        );
        let text = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, original, "config not modified");
        assert!(
            backup_files(temp.path()).is_empty(),
            "no backup when declined"
        );
    }

    #[test]
    fn process_config_legacy_workdir_alone_is_not_obsolete() {
        let temp = tempfile::tempdir().expect("tempdir");
        let original = "[assistant]\nworkdir = \"assistant\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);

        // Without workdir_update, legacy workdir triggers no prompt and no rewrite.
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let status = process_config(&mut reader, &mut output, &config, None).expect("inspect");
        assert_eq!(status, ConfigStatus::Parsed);
        assert!(output.is_empty(), "output: {:?}", String::from_utf8(output));
        assert_eq!(fs::read_to_string(&config).expect("read"), original);
        assert!(backup_files(temp.path()).is_empty());

        // With workdir_update = Some("workspace"), it updates directly without prompting.
        let mut reader2 = &b""[..];
        let mut output2 = Vec::new();
        let status2 =
            process_config(&mut reader2, &mut output2, &config, Some("workspace")).expect("update");
        assert_eq!(status2, ConfigStatus::Parsed);
        let printed2 = String::from_utf8(output2).expect("utf8");
        assert!(
            !printed2.contains("Fix automatically?"),
            "output: {printed2}"
        );
        assert!(
            printed2.contains("updated assistant.workdir = \"workspace\""),
            "output: {printed2}"
        );
        let text = fs::read_to_string(&config).expect("read config");
        assert!(text.contains("workdir = \"workspace\""), "config: {text}");
        assert!(backup_files(temp.path()).is_empty());
    }

    #[test]
    fn process_config_auto_fixes_obsolete_config_without_touching_workdir_when_none() {
        let temp = tempfile::tempdir().expect("tempdir");
        // Fixture carries both timeout keys (cap 3600 >= idle default 600, so the pair passes
        // server-core load validation; a legacy cap < 600 with no idle key is rejected — pinned in
        // server-core config::tests::legacy_cap_only_config_is_rejected_with_pinned_message).
        let original = "default_harness = \"agy\"\ndatabase = \"data/scomp.db\"\n\n[harnesses.vibe]\ncommand = \"vibe-acp\"\n\n[assistant]\nworkdir = \"assistant\"\nturn_timeout_secs = 3600\nturn_idle_timeout_secs = 600\n";
        let config = write_config(temp.path(), "scomp.toml", original);

        let mut reader = &b"y\n"[..];
        let mut output = Vec::new();
        let status = process_config(&mut reader, &mut output, &config, None).expect("fix");
        assert_eq!(status, ConfigStatus::Parsed);

        // The original file is preserved in a timestamped backup.
        let backups = backup_files(temp.path());
        assert_eq!(backups.len(), 1, "backups: {backups:?}");
        let backup_name = backups[0]
            .file_name()
            .and_then(|name| name.to_str())
            .expect("utf8 name");
        assert!(
            backup_name.starts_with("scomp.toml.bak.")
                && backup_name.len() == "scomp.toml.bak.".len() + "YYYYMMDD_HHMMSS".len(),
            "backup name: {backup_name}"
        );
        let backup_text = fs::read_to_string(&backups[0]).expect("read backup");
        assert_eq!(backup_text, original, "backup holds the original content");

        // Obsolete keys are dropped; assistant.workdir is untouched because
        // workdir_update was None.
        let text = fs::read_to_string(&config).expect("read config");
        let parsed: toml::Table = toml::from_str(&text).expect("valid toml");
        assert!(!parsed.contains_key("default_harness"), "config: {text}");
        assert!(!parsed.contains_key("harnesses"), "config: {text}");
        assert_eq!(
            parsed.get("database").and_then(Value::as_str),
            Some("data/scomp.db")
        );
        let assistant = parsed
            .get("assistant")
            .and_then(Value::as_table)
            .expect("table");
        assert_eq!(
            assistant.get("workdir").and_then(Value::as_str),
            Some("assistant")
        );
        assert_eq!(
            assistant
                .get("turn_timeout_secs")
                .and_then(Value::as_integer),
            Some(3600)
        );
        assert_eq!(
            assistant
                .get("turn_idle_timeout_secs")
                .and_then(Value::as_integer),
            Some(600),
            "turn_idle_timeout_secs preserved through the auto-fix rewrite: {text}"
        );

        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("Obsolete config detected. Fix automatically? [y/N]"),
            "output: {printed}"
        );
        assert!(
            printed.contains("fixed obsolete config"),
            "output: {printed}"
        );
        assert!(
            printed.contains("removed top-level 'default_harness'"),
            "output: {printed}"
        );
        assert!(
            printed.contains("removed '[harnesses.*]' tables"),
            "output: {printed}"
        );
        assert!(
            !printed.contains("set assistant.workdir"),
            "output: {printed}"
        );
    }

    #[test]
    fn process_config_auto_fix_declined_keeps_file_and_prints_instructions() {
        let temp = tempfile::tempdir().expect("tempdir");
        // The fixture carries both timeout keys (cap 3600 >= idle default
        // 600, so the pair passes server-core load validation); when the
        // fix is declined the file stays byte-identical, so
        // turn_idle_timeout_secs is preserved verbatim.
        let original = "default_harness = \"agy\"\n\n[harnesses.vibe]\ncommand = \"vibe-acp\"\n\n[assistant]\nworkdir = \"assistant\"\nturn_timeout_secs = 3600\nturn_idle_timeout_secs = 600\n";
        let config = write_config(temp.path(), "scomp.toml", original);

        // "n", an empty line, and EOF all decline the fix (default: no).
        for input in [&b"n\n"[..], &b"\n"[..], &b""[..]] {
            let mut reader = input;
            let mut output = Vec::new();
            let status = process_config(&mut reader, &mut output, &config, None).expect("inspect");
            assert_eq!(status, ConfigStatus::Parsed, "input: {input:?}");
            let text = fs::read_to_string(&config).expect("read config");
            assert_eq!(text, original, "config untouched, input: {input:?}");
            let printed = String::from_utf8(output).expect("utf8");
            assert!(
                printed.contains("Fix automatically? [y/N]"),
                "output: {printed}"
            );
            assert!(printed.contains("Remove it manually"), "output: {printed}");
            assert!(
                printed.contains("Remove them manually"),
                "output: {printed}"
            );
            assert!(
                !printed.contains("assistant.workdir"),
                "legacy workdir must not be blamed on deny_unknown_fields: {printed}"
            );
        }
        assert!(
            backup_files(temp.path()).is_empty(),
            "no backup when declined"
        );
    }

    #[test]
    fn process_config_clean_config_is_untouched_and_silent() {
        // Variant (b) (explicit cap, NO `turn_idle_timeout_secs` key) satisfies the server-core
        // global idle<=cap constraint (3600 >= idle default 600); load-time idle-default/rejection
        // is pinned in server-core config::tests::legacy_cap_only_config_is_rejected_with_pinned_message.
        // process_config never reads the timeout keys, so this test cannot exercise server-core load behavior.
        let fixtures = [
            (
                "no timeout keys",
                "database = \"data/scomp.db\"\n\n[assistant]\nworkdir = \"workspace\"\n\n[http]\nbind = \"127.0.0.1:8787\"\n",
            ),
            (
                "cap 3600 without idle key",
                "database = \"data/scomp.db\"\n\n[assistant]\nworkdir = \"workspace\"\nturn_timeout_secs = 3600\n\n[http]\nbind = \"127.0.0.1:8787\"\n",
            ),
        ];
        for (name, original) in fixtures {
            let temp = tempfile::tempdir().expect("tempdir");
            let config = write_config(temp.path(), "scomp.toml", original);

            let mut reader = &b""[..];
            let mut output = Vec::new();
            let status = process_config(&mut reader, &mut output, &config, None).expect("inspect");
            assert_eq!(status, ConfigStatus::Parsed, "fixture: {name}");
            assert!(
                output.is_empty(),
                "clean config: no prompt, no output; fixture: {name}"
            );
            let text = fs::read_to_string(&config).expect("read config");
            assert_eq!(text, original, "clean config unchanged; fixture: {name}");
            assert!(
                backup_files(temp.path()).is_empty(),
                "no backup for a clean config; fixture: {name}"
            );
        }
    }

    #[test]
    fn process_config_auto_fix_keeps_custom_workdir() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = write_config(
            temp.path(),
            "scomp.toml",
            "default_harness = \"agy\"\n\n[assistant]\nworkdir = \"/custom/path\"\n",
        );

        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        process_config(&mut reader, &mut output, &config, Some("workspace")).expect("fix");

        let text = fs::read_to_string(&config).expect("read config");
        assert!(!text.contains("default_harness"), "config: {text}");
        assert!(text.contains("/custom/path"), "custom workdir kept: {text}");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("kept custom assistant.workdir = \"/custom/path\""),
            "output: {printed}"
        );
        assert_eq!(backup_files(temp.path()).len(), 1, "one backup expected");
    }

    #[test]
    fn process_config_auto_fix_uses_requested_workdir_target() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = write_config(
            temp.path(),
            "scomp.toml",
            "default_harness = \"agy\"\n\n[assistant]\nworkdir = \"assistant\"\n",
        );

        let mut reader = &b"y\n"[..];
        let mut output = Vec::new();
        process_config(&mut reader, &mut output, &config, Some("custom-ws")).expect("fix");

        let text = fs::read_to_string(&config).expect("read config");
        assert!(text.contains("workdir = \"custom-ws\""), "config: {text}");
    }

    #[test]
    fn process_config_creates_missing_assistant_table() {
        let temp = tempfile::tempdir().expect("tempdir");
        let original = "database = \"data/scomp.db\"\n\n[http]\nbind = \"127.0.0.1:8787\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);
        let mut reader = &b""[..];
        let mut output = Vec::new();
        process_config(&mut reader, &mut output, &config, Some("workspace")).expect("update");
        let text = fs::read_to_string(&config).expect("read config");
        let parsed: toml::Table = toml::from_str(&text).expect("valid toml");
        assert_eq!(
            parsed.get("database").and_then(Value::as_str),
            Some("data/scomp.db")
        );
        assert_eq!(
            parsed
                .get("http")
                .and_then(Value::as_table)
                .and_then(|t| t.get("bind"))
                .and_then(Value::as_str),
            Some("127.0.0.1:8787")
        );
        assert_eq!(
            parsed
                .get("assistant")
                .and_then(Value::as_table)
                .and_then(|t| t.get("workdir"))
                .and_then(Value::as_str),
            Some("workspace")
        );
    }

    #[test]
    fn process_config_warns_on_non_table_assistant_key() {
        let temp = tempfile::tempdir().expect("tempdir");
        let original = "assistant = \"scalar\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let status =
            process_config(&mut reader, &mut output, &config, Some("workspace")).expect("inspect");
        assert_eq!(status, ConfigStatus::Parsed);
        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("non-table 'assistant'"),
            "output: {printed}"
        );
        let text = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, original, "config left untouched");
    }

    #[test]
    fn process_config_keeps_custom_workdir() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = write_config(
            temp.path(),
            "scomp.toml",
            "[assistant]\nworkdir = \"/custom/path\"\n",
        );
        let mut reader = &b""[..];
        let mut output = Vec::new();
        process_config(&mut reader, &mut output, &config, Some("workspace")).expect("inspect");
        let text = fs::read_to_string(&config).expect("read config");
        assert!(text.contains("/custom/path"), "config: {text}");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("leaving it unchanged"),
            "output: {printed}"
        );
    }

    #[test]
    fn process_config_unparseable_without_update_warns() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = write_config(temp.path(), "scomp.toml", "this is [ not toml");
        let mut reader = &b""[..];
        let mut output = Vec::new();
        let status = process_config(&mut reader, &mut output, &config, None).expect("inspect");
        assert_eq!(status, ConfigStatus::Unparseable);
        let printed = String::from_utf8(output).expect("utf8");
        assert!(printed.contains("leaves it untouched"), "output: {printed}");
        let text = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, "this is [ not toml");
    }

    #[cfg(unix)]
    #[test]
    fn auto_fix_preserves_config_mode_and_restricts_backup_mode() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let original = "default_harness = \"agy\"\ndatabase = \"data/scomp.db\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);
        fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).expect("chmod 0640");

        let mut reader = &b"y\n"[..];
        let mut output = Vec::new();
        process_config(&mut reader, &mut output, &config, None).expect("fix");

        let config_mode = fs::symlink_metadata(&config)
            .expect("config metadata")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(config_mode, 0o640, "config mode must remain 0640");

        let backups = backup_files(temp.path());
        assert_eq!(backups.len(), 1);
        let backup_mode = fs::symlink_metadata(&backups[0])
            .expect("backup metadata")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(backup_mode, 0o600, "backup mode must be 0600");
    }

    #[cfg(unix)]
    #[test]
    fn write_backup_file_refuses_to_follow_symlink() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = write_config(temp.path(), "scomp.toml", "database = \"data/scomp.db\"\n");
        let victim = write_config(temp.path(), "victim.txt", "do not touch");
        let backup = temp.path().join("scomp.toml.bak.20250101_000000");
        std::os::unix::fs::symlink(&victim, &backup).expect("create symlink");

        let err = write_backup_file(&config, &backup, "overwritten")
            .expect_err("must reject pre-existing symlink at backup path");
        assert!(err.to_string().contains("exists") || !err.to_string().is_empty());
        assert_eq!(
            fs::read_to_string(&victim).expect("read victim"),
            "do not touch"
        );
    }

    #[test]
    fn format_utc_stamp_known_values() {
        assert_eq!(format_utc_stamp(0), "19700101_000000");
        assert_eq!(format_utc_stamp(86_400), "19700102_000000");
        assert_eq!(format_utc_stamp(1_700_000_000), "20231114_221320");
        assert_eq!(format_utc_stamp(1_735_689_600), "20250101_000000");
    }

    #[test]
    fn backup_path_with_stamp_appends_suffix() {
        let path = backup_path_with_stamp(Path::new("/tmp/scomp.toml"), "20250101_000000");
        assert_eq!(path, PathBuf::from("/tmp/scomp.toml.bak.20250101_000000"));
    }
}
