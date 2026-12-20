use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());

    let primary = workspace_root
        .join("target")
        .join(&profile)
        .join("civ6_hook.dll");
    let fallback_release = workspace_root
        .join("target")
        .join("release")
        .join("civ6_hook.dll");
    let fallback_debug = workspace_root
        .join("target")
        .join("debug")
        .join("civ6_hook.dll");

    let chosen = if primary.exists() {
        primary
    } else if fallback_release.exists() {
        fallback_release
    } else if fallback_debug.exists() {
        fallback_debug
    } else {
        panic!(
            "civ6_hook.dll not found in target/{}. Build civ6-hook first: cargo build -p civ6-hook --release",
            profile
        );
    };

    println!("cargo:rerun-if-changed={}", chosen.display());
    println!("cargo:rustc-env=CIV6_HOOK_DLL_PATH={}", chosen.display());
}
