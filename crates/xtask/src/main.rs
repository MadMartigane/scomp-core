//! Build tooling: `cargo xtask dist` produces the single `scomp-core` binary with the admin UI embedded.
#![forbid(unsafe_code)]

mod bump;
mod init;
mod ui_guard;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use wasm_bindgen_cli_support::Bindgen;

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const USAGE: &str = "usage: cargo xtask <dist|ui|check-ui|bump|version|init>";
const UI_PACKAGE: &str = "scomp-admin-ui";
const UI_WASM_NAME: &str = "scomp_admin_ui";
pub(crate) const UI_STATIC_FILES: [&str; 5] = [
    "index.html",
    "bootstrap.js",
    "style.css",
    "favicon.svg",
    "help.svg",
];
pub(crate) const BINARY_NAME: &str = "scomp-core";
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
        [cmd, rest @ ..] if cmd == "init" => match init::InitArgs::parse(rest) {
            Ok(args) => init::run(&args),
            Err(message) => {
                eprintln!("xtask: error: {message}");
                eprintln!("{}", init::INIT_USAGE);
                return ExitCode::from(2);
            }
        },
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

pub(crate) fn workspace_root() -> Result<PathBuf> {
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
    bump::bump_in(&root, &cargo, target)
}

pub(crate) fn step(description: &str) {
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
            .args(["build", "--locked", "--package", UI_PACKAGE])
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
        "--locked",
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

pub(crate) fn run_checked(command: &mut Command) -> Result<()> {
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
