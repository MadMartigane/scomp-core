//! Makes sure the embedded UI folder exists and is re-embedded when `cargo xtask dist` rewrites it.

const UI_DIST_DIR: &str = "../../target/admin-ui-dist";

fn main() {
    // A missing folder only means the UI is served as "not built", so a failure is harmless.
    let _ = std::fs::create_dir_all(UI_DIST_DIR);
    println!("cargo:rerun-if-changed={UI_DIST_DIR}");
}
