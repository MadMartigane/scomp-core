//! Build tooling: `cargo xtask dist` produces the single `scomp-core` binary with the admin UI embedded.
#![forbid(unsafe_code)]

mod bump;
mod ui_guard;

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use wasm_bindgen_cli_support::Bindgen;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const USAGE: &str = "usage: cargo xtask <dist|ui|check-ui|bump|version>";
const UI_PACKAGE: &str = "scomp-admin-ui";
const UI_WASM_NAME: &str = "scomp_admin_ui";
pub(crate) const UI_STATIC_FILES: [&str; 5] = [
    "index.html",
    "bootstrap.js",
    "style.css",
    "favicon.svg",
    "help.svg",
];
const BINARY_NAME: &str = "scomp-core";
const WASM_OPT_FLAGS: [&str; 7] = [
    "-Oz",
    "--enable-bulk-memory",
    "--enable-sign-ext",
    "--enable-mutable-globals",
    "--enable-nontrapping-float-to-int",
    "--enable-reference-types",
    "--enable-multivalue",
];

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let result = match arguments.as_slice() {
        [cmd] if cmd == "dist" => dist(),
        [cmd] if cmd == "ui" => ui(),
        [cmd] if cmd == "check-ui" => check_ui(),
        [cmd] if cmd == "version" => version(),
        [cmd, target] if cmd == "bump" && !matches!(target.as_str(), "-h" | "--help") => {
            bump(target)
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: error: {error}");
            ExitCode::from(1)
        }
    }
}

fn workspace_root() -> Result<PathBuf> {
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?)
}

fn check_ui() -> Result<()> {
    let root = workspace_root()?;
    step("verify admin UI guardrails");
    ui_guard::check_workspace(&root, &UI_STATIC_FILES)
        .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { err.into() })?;
    println!(
        "xtask: check-ui passed ({} static files verified)",
        UI_STATIC_FILES.len()
    );
    Ok(())
}

fn version() -> Result<()> {
    let root = workspace_root()?;
    let current = bump::read_workspace_version(&root)?;
    println!("{current}");
    Ok(())
}

fn bump(target: &str) -> Result<()> {
    let root = workspace_root()?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    bump_in(&root, &cargo, target)
}

fn bump_in(root: &Path, cargo: &OsString, target: &str) -> Result<()> {
    let manifest_path = root.join("Cargo.toml");
    let lock_path = root.join("Cargo.lock");
    // All validation happens before the first write: parse the manifest, resolve the
    // target, and produce the rewritten content while the tree is still untouched.
    let content = bump::read_manifest_content(root)?;
    let current = bump::parse_workspace_version(&content)?;
    let target = bump::BumpTarget::parse(target)?;
    let next = bump::next_version(&current, target)?;
    let rewritten = bump::rewrite_workspace_version(&content, &next)?;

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
fn write_file_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(mut file) => {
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

fn step(description: &str) {
    eprintln!("xtask: {description}");
}

fn ui() -> Result<()> {
    let root = workspace_root()?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let target_dir = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    build_ui(&root, &cargo, &target_dir)
}

fn build_ui(root: &Path, cargo: &OsString, target_dir: &Path) -> Result<()> {
    step("verify admin UI guardrails");
    ui_guard::check_workspace(root, &UI_STATIC_FILES)
        .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { err.into() })?;
    let ui_dist = root.join("target/admin-ui-dist");

    step("build the admin UI wasm module");
    run_checked(
        Command::new(cargo)
            .args(["build", "--package", UI_PACKAGE])
            .args(["--target", "wasm32-unknown-unknown", "--release"]),
    )?;

    step("generate the wasm-bindgen glue");
    generate_bindings(target_dir, &ui_dist)?;

    step("copy the static UI files");
    let static_dir = root.join("crates/admin-ui/static");
    for file_name in UI_STATIC_FILES {
        fs::copy(static_dir.join(file_name), ui_dist.join(file_name))?;
    }

    step("optimize the wasm module");
    optimize_wasm(&ui_dist.join(format!("{UI_WASM_NAME}_bg.wasm")))?;
    Ok(())
}

fn dist() -> Result<()> {
    let root = workspace_root()?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let target_dir = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    build_ui(&root, &cargo, &target_dir)?;

    step("build the server binary");
    run_checked(Command::new(&cargo).args([
        "build",
        "--package",
        BINARY_NAME,
        "--bin",
        BINARY_NAME,
        "--release",
    ]))?;

    step("collect the distributable");
    let dist_dir = root.join("target/dist");
    fs::create_dir_all(&dist_dir)?;
    let destination = dist_dir.join(BINARY_NAME);
    let size = fs::copy(target_dir.join("release").join(BINARY_NAME), &destination)?;
    println!(
        "xtask: dist ready: {} ({size} bytes)",
        destination.display()
    );
    Ok(())
}

fn run_checked(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{command:?} failed with {status}").into())
    }
}

fn generate_bindings(target_dir: &Path, ui_dist: &Path) -> Result<()> {
    if ui_dist.exists() {
        fs::remove_dir_all(ui_dist)?;
    }
    fs::create_dir_all(ui_dist)?;
    let wasm_path = target_dir
        .join("wasm32-unknown-unknown/release")
        .join(format!("{UI_WASM_NAME}.wasm"));
    Bindgen::new()
        .input_path(wasm_path)
        .out_name(UI_WASM_NAME)
        .typescript(false)
        .web(true)?
        .generate(ui_dist)?;
    Ok(())
}

/// Optimization is best effort: a missing or failing `wasm-opt` keeps the unoptimized module.
fn optimize_wasm(wasm_path: &Path) -> Result<()> {
    let optimized_path = wasm_path.with_extension("opt.wasm");
    let output = match Command::new("wasm-opt")
        .args(WASM_OPT_FLAGS)
        .arg("-o")
        .arg(&optimized_path)
        .arg(wasm_path)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("xtask: warning: wasm-opt is not installed; keeping the unoptimized module");
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    if output.status.success() {
        fs::rename(&optimized_path, wasm_path)?;
    } else {
        eprintln!(
            "xtask: warning: wasm-opt exited with {}; keeping the unoptimized module",
            output.status
        );
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        let _ = fs::remove_file(&optimized_path);
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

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

        let fake_cargo = write_fake_cargo(dir.path(), "printf 'new-lock' > Cargo.lock\nexit 0");
        bump_in(dir.path(), &fake_cargo, "minor").unwrap();

        assert_eq!(
            fs::read_to_string(&manifest).unwrap(),
            "[workspace.package]\nversion = \"0.2.0\"\n"
        );
        assert_eq!(fs::read_to_string(&lock).unwrap(), "new-lock");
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
}
