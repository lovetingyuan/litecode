use std::fs;
use std::path::Path;

fn main() {
    let config_path = Path::new("../tauri.conf.json");
    println!("cargo:rerun-if-changed={}", config_path.display());
    let contents = fs::read_to_string(config_path)
        .expect("failed to read ../tauri.conf.json to determine LiteCode version");
    let version = extract_version(&contents)
        .expect("failed to locate \"version\" in ../tauri.conf.json");
    println!("cargo:rustc-env=LITECODE_VERSION={version}");
}

fn extract_version(json: &str) -> Option<&str> {
    let needle = "\"version\"";
    let start = json.find(needle)? + needle.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(&rest[..end])
}
