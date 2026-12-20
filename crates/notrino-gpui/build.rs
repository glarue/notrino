//! Reads the Slint app's version for `NOTRINO_VERSION` (the updater compares versions; this crate's own stays 0.0.0
//! until it takes the app's name at cut-over).
fn main() {
    let path = "../notrino/Cargo.toml";
    println!("cargo:rerun-if-changed={path}");
    let toml = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("can't read {path}: {e}"));
    let version = toml
        .lines()
        .find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"'))
        .unwrap_or_else(|| panic!("no `version = \"…\"` line in {path}"));
    println!("cargo:rustc-env=NOTRINO_VERSION={version}");
}
