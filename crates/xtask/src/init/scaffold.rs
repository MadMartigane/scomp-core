//! Filesystem scaffolding for `just init`: runtime directories, the
//! one-time legacy `assistant/` migration, and `scomp.toml` maintenance.

use std::fs;
use std::io::{BufRead, ErrorKind, Write};
use std::path::Path;

use toml::Value;

use crate::Result;

use super::prompt;

/// Runtime directories created under the workspace directory (idempotent).
pub const RUNTIME_DIRS: [&str; 3] = ["projects", "harnesses", "memory"];

/// Idempotently create `<workspace>/{projects,harnesses,memory}`.
pub fn create_runtime_dirs(workspace_dir: &Path) -> Result<()> {
    for name in RUNTIME_DIRS {
        fs::create_dir_all(workspace_dir.join(name))?;
    }
    Ok(())
}

/// Outcome of the legacy `assistant/` migration check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyMigration {
    /// No legacy directory was present.
    NotNeeded,
    /// The user declined the rename; the legacy directory was left untouched.
    Declined,
    /// The legacy directory was renamed to the workspace directory.
    Renamed,
    /// A legacy directory exists but the workspace directory already exists;
    /// the rename was skipped and manual migration steps were printed.
    WorkspaceExists,
}

/// One-time migration from a legacy sibling `assistant/` directory (D8).
///
/// Triggers when `<workspace-dir>/../assistant` exists as a directory.
/// When `<workspace-dir>` does not exist yet, the rename is offered after an
/// explicit confirmation (default: no). When `<workspace-dir>` already exists
/// (e.g. pre-created by `deploy.sh` on the production upgrade path), the
/// rename is skipped and a warning with manual migration steps is printed.
/// The caller updates the config file's `assistant.workdir` via
/// [`process_config`] only when this returns [`LegacyMigration::Renamed`]. On
/// [`LegacyMigration::WorkspaceExists`] the caller leaves `scomp.toml`
/// untouched so the user merges `assistant/` before repointing it.
pub fn migrate_legacy_assistant<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    workspace_dir: &Path,
) -> Result<LegacyMigration> {
    let Some(parent) = workspace_dir.parent() else {
        return Ok(LegacyMigration::NotNeeded);
    };
    let legacy_dir = parent.join("assistant");
    if !legacy_dir.is_dir() {
        return Ok(LegacyMigration::NotNeeded);
    }
    if workspace_dir.exists() {
        writeln!(
            writer,
            "xtask: warning: legacy directory '{}' detected alongside existing workspace '{}'.",
            legacy_dir.display(),
            workspace_dir.display()
        )?;
        writeln!(
            writer,
            "  Manual migration required: review and merge contents, then update assistant.workdir in scomp.toml."
        )?;
        return Ok(LegacyMigration::WorkspaceExists);
    }
    let question = format!(
        "Legacy directory '{}' found. Rename it to '{}'?",
        legacy_dir.display(),
        workspace_dir.display()
    );
    if !prompt::confirm(reader, writer, &question)? {
        writeln!(
            writer,
            "xtask: keeping legacy directory '{}'; migration skipped.",
            legacy_dir.display()
        )?;
        return Ok(LegacyMigration::Declined);
    }
    fs::rename(&legacy_dir, workspace_dir)?;
    writeln!(
        writer,
        "xtask: renamed '{}' -> '{}'.",
        legacy_dir.display(),
        workspace_dir.display()
    )?;
    Ok(LegacyMigration::Renamed)
}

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

/// Inspect the config file at `config_path`, optionally updating
/// `assistant.workdir`.
///
/// * When `workdir_update` is `Some`, `assistant.workdir` is set to that value
///   via a `toml::Table` round-trip — but only when the current value is the
///   legacy `"assistant"` default or missing; a custom value is left untouched.
/// * Top-level `default_harness` and `[harnesses.*]` tables are reported with a
///   warning: the current `scomp-core` parser rejects them
///   (`deny_unknown_fields`), and init must not delete them silently.
/// * A missing file yields [`ConfigStatus::Missing`] so the caller can point to
///   the `scomp-core init` CLI; an unparseable file yields
///   [`ConfigStatus::Unparseable`] after printing manual instructions (when an
///   update was requested) or a plain warning, and init continues.
pub fn process_config<W: Write>(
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
    warn_unsupported_keys(writer, config_path, &table)?;
    if let Some(workdir) = workdir_update {
        update_workdir(writer, config_path, &mut table, workdir)?;
    }
    Ok(ConfigStatus::Parsed)
}

/// Warn about config keys the current `scomp-core` parser rejects.
fn warn_unsupported_keys<W: Write>(
    writer: &mut W,
    config_path: &Path,
    table: &toml::Table,
) -> Result<()> {
    if table.contains_key("default_harness") {
        writeln!(
            writer,
            "xtask: warning: config file '{}' contains top-level 'default_harness', which the current scomp-core parser rejects (deny_unknown_fields). Remove it manually; init does not delete it.",
            config_path.display()
        )?;
    }
    if matches!(table.get("harnesses"), Some(Value::Table(_))) {
        writeln!(
            writer,
            "xtask: warning: config file '{}' contains '[harnesses.*]' tables, which the current scomp-core parser rejects (deny_unknown_fields). Remove them manually; init does not delete them.",
            config_path.display()
        )?;
    }
    Ok(())
}

/// Set `assistant.workdir` in `table` and write the config back when changed.
fn update_workdir<W: Write>(
    writer: &mut W,
    config_path: &Path,
    table: &mut toml::Table,
    workdir: &str,
) -> Result<()> {
    let entry = table
        .entry("assistant")
        .or_insert_with(|| Value::Table(toml::Table::new()));
    let Some(assistant) = entry.as_table_mut() else {
        writeln!(
            writer,
            "xtask: warning: config file '{}' has a non-table 'assistant' key; leaving it untouched.",
            config_path.display()
        )?;
        return Ok(());
    };
    if let Some(current) = assistant.get("workdir").and_then(Value::as_str)
        && current != "assistant"
    {
        // Already "workspace" (idempotent re-run) or a custom value the
        // migration must not clobber.
        writeln!(
            writer,
            "xtask: note: config file '{}' already sets assistant.workdir = \"{current}\"; leaving it unchanged.",
            config_path.display()
        )?;
        return Ok(());
    }
    assistant.insert("workdir".to_owned(), Value::String(workdir.to_owned()));
    let rendered = toml::to_string_pretty(table)?;
    crate::bump::write_file_atomic(config_path, rendered.as_bytes())?;
    writeln!(
        writer,
        "xtask: updated assistant.workdir = \"{workdir}\" in '{}'.",
        config_path.display()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_config(dir: &Path, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).expect("write config");
        path
    }

    #[test]
    fn create_runtime_dirs_is_idempotent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        create_runtime_dirs(&workspace).expect("first run");
        create_runtime_dirs(&workspace).expect("second run");
        for name in RUNTIME_DIRS {
            assert!(workspace.join(name).is_dir(), "missing directory {name}");
        }
    }

    #[test]
    fn legacy_migration_renames_after_explicit_yes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy = temp.path().join("assistant");
        fs::create_dir(&legacy).expect("mkdir legacy");
        fs::write(legacy.join("marker.txt"), "keep me").expect("marker");
        let workspace = temp.path().join("workspace");

        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        let outcome =
            migrate_legacy_assistant(&mut reader, &mut output, &workspace).expect("migrate");
        assert_eq!(outcome, LegacyMigration::Renamed);
        assert!(workspace.join("marker.txt").is_file(), "marker preserved");
        assert!(!legacy.exists(), "legacy directory renamed away");
    }

    #[test]
    fn legacy_migration_declined_by_default_leaves_everything() {
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy = temp.path().join("assistant");
        fs::create_dir(&legacy).expect("mkdir legacy");
        let workspace = temp.path().join("workspace");

        // Empty line (and EOF) default to "no" for destructive steps.
        for input in [&b"\n"[..], &b""[..], &b"no\n"[..]] {
            let mut reader = input;
            let mut output = Vec::new();
            let outcome =
                migrate_legacy_assistant(&mut reader, &mut output, &workspace).expect("migrate");
            assert_eq!(outcome, LegacyMigration::Declined, "input: {input:?}");
            assert!(legacy.is_dir(), "legacy directory kept");
            assert!(!workspace.exists(), "workspace not created");
        }
    }

    #[test]
    fn legacy_migration_warns_when_workspace_already_exists() {
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy = temp.path().join("assistant");
        fs::create_dir(&legacy).expect("mkdir legacy");
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).expect("mkdir workspace");

        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        let outcome =
            migrate_legacy_assistant(&mut reader, &mut output, &workspace).expect("migrate");
        assert_eq!(outcome, LegacyMigration::WorkspaceExists);
        assert!(legacy.is_dir(), "legacy directory untouched");
        assert!(workspace.is_dir(), "existing workspace untouched");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("Manual migration required"),
            "output: {printed}"
        );
        assert!(printed.contains("assistant.workdir"), "output: {printed}");
    }

    #[test]
    fn legacy_migration_skips_without_legacy_directory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");

        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        let outcome =
            migrate_legacy_assistant(&mut reader, &mut output, &workspace).expect("migrate");
        assert_eq!(outcome, LegacyMigration::NotNeeded);
        assert!(!workspace.exists());
    }

    #[test]
    fn legacy_migration_then_config_update_full_flow() {
        // Fake assistant/ plus a parseable scomp.toml whose workdir still
        // points at the legacy directory.
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy = temp.path().join("assistant");
        fs::create_dir(&legacy).expect("mkdir legacy");
        fs::write(legacy.join("marker.txt"), "keep me").expect("marker");
        let workspace = temp.path().join("workspace");
        let config = write_config(
            temp.path(),
            "scomp.toml",
            "[assistant]\nworkdir = \"assistant\"\n",
        );

        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        let migration =
            migrate_legacy_assistant(&mut reader, &mut output, &workspace).expect("migrate");
        assert_eq!(migration, LegacyMigration::Renamed);
        let status = process_config(&mut output, &config, Some("workspace")).expect("config");
        assert_eq!(status, ConfigStatus::Parsed);

        assert!(workspace.join("marker.txt").is_file(), "marker preserved");
        assert!(!legacy.exists(), "legacy directory renamed away");
        let text = fs::read_to_string(&config).expect("read config");
        assert!(text.contains("workdir = \"workspace\""), "config: {text}");
    }

    #[test]
    fn legacy_migration_workspace_exists_leaves_config_untouched() {
        // Production upgrade path: deploy.sh pre-creates $DEST/workspace while
        // a legacy assistant/ sibling still exists. The rename is skipped with
        // manual migration instructions, and scomp.toml is not repointed yet.
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy = temp.path().join("assistant");
        fs::create_dir(&legacy).expect("mkdir legacy");
        fs::write(legacy.join("marker.txt"), "keep me").expect("marker");
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).expect("mkdir workspace");
        let original = "[assistant]\nworkdir = \"assistant\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);

        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        let migration =
            migrate_legacy_assistant(&mut reader, &mut output, &workspace).expect("migrate");
        assert_eq!(migration, LegacyMigration::WorkspaceExists);
        let status = process_config(&mut output, &config, None).expect("config");
        assert_eq!(status, ConfigStatus::Parsed);

        assert!(legacy.is_dir(), "legacy directory untouched");
        assert!(workspace.is_dir(), "existing workspace untouched");
        let text = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, original, "config left untouched until manual merge");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("Manual migration required"),
            "output: {printed}"
        );
        assert!(
            !printed.contains("updated assistant.workdir"),
            "output: {printed}"
        );
    }

    #[test]
    fn legacy_migration_warns_and_continues_on_unparseable_config() {
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy = temp.path().join("assistant");
        fs::create_dir(&legacy).expect("mkdir legacy");
        let workspace = temp.path().join("workspace");
        let config = write_config(temp.path(), "scomp.toml", "this is [ not toml");

        let mut reader = &b"yes\n"[..];
        let mut output = Vec::new();
        let migration =
            migrate_legacy_assistant(&mut reader, &mut output, &workspace).expect("migrate");
        assert_eq!(migration, LegacyMigration::Renamed);
        let status = process_config(&mut output, &config, Some("workspace")).expect("config");
        assert_eq!(status, ConfigStatus::Unparseable);

        assert!(workspace.is_dir(), "rename still happened");
        let text = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, "this is [ not toml", "config left untouched");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(printed.contains("manually"), "output: {printed}");
    }

    #[test]
    fn process_config_missing_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = temp.path().join("scomp.toml");
        let mut output = Vec::new();
        let status = process_config(&mut output, &config, None).expect("inspect");
        assert_eq!(status, ConfigStatus::Missing);
        assert!(output.is_empty(), "no output for a missing file");
    }

    #[test]
    fn process_config_warns_on_unsupported_keys_without_touching_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let original = "default_harness = \"agy\"\n\n[harnesses.vibe]\ncommand = \"vibe-acp\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);
        let mut output = Vec::new();
        let status = process_config(&mut output, &config, None).expect("inspect");
        assert_eq!(status, ConfigStatus::Parsed);

        let printed = String::from_utf8(output).expect("utf8");
        assert!(printed.contains("default_harness"), "output: {printed}");
        assert!(printed.contains("[harnesses.*]"), "output: {printed}");
        let text = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, original, "config not modified");
    }

    #[test]
    fn process_config_updates_workdir_and_is_idempotent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = write_config(
            temp.path(),
            "scomp.toml",
            "[assistant]\nworkdir = \"assistant\"\n",
        );

        let mut output = Vec::new();
        let status = process_config(&mut output, &config, Some("workspace")).expect("update");
        assert_eq!(status, ConfigStatus::Parsed);
        let text = fs::read_to_string(&config).expect("read config");
        assert!(text.contains("workdir = \"workspace\""), "config: {text}");
        let printed = String::from_utf8(output).expect("utf8");
        assert!(
            printed.contains("updated assistant.workdir"),
            "output: {printed}"
        );

        // Second run: already "workspace" -> no rewrite, no update message.
        let mut output2 = Vec::new();
        process_config(&mut output2, &config, Some("workspace")).expect("update again");
        let printed2 = String::from_utf8(output2).expect("utf8");
        assert!(
            !printed2.contains("updated assistant.workdir"),
            "output: {printed2}"
        );
        let text2 = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, text2, "config unchanged on re-run");
    }

    #[test]
    fn process_config_creates_missing_assistant_table() {
        let temp = tempfile::tempdir().expect("tempdir");
        let original = "database = \"data/scomp.db\"\n\n[http]\nbind = \"127.0.0.1:8787\"\n";
        let config = write_config(temp.path(), "scomp.toml", original);
        let mut output = Vec::new();
        process_config(&mut output, &config, Some("workspace")).expect("update");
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
        let mut output = Vec::new();
        let status = process_config(&mut output, &config, Some("workspace")).expect("inspect");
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
        let mut output = Vec::new();
        process_config(&mut output, &config, Some("workspace")).expect("inspect");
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
        let mut output = Vec::new();
        let status = process_config(&mut output, &config, None).expect("inspect");
        assert_eq!(status, ConfigStatus::Unparseable);
        let printed = String::from_utf8(output).expect("utf8");
        assert!(printed.contains("leaves it untouched"), "output: {printed}");
        let text = fs::read_to_string(&config).expect("read config");
        assert_eq!(text, "this is [ not toml");
    }
}
