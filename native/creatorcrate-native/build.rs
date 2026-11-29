// Embeds the exact target triple, Cargo build profile and compiler identity so
// a shipped executable can report what it was built as. `std::env::consts`
// cannot distinguish, for example, the gnu and musl Linux targets, and
// `cfg!(debug_assertions)` is a profile setting that can be overridden, not the
// profile itself.
use std::env;
use std::process::Command;

fn main() {
    let target = env::var("TARGET").expect("cargo sets TARGET for build scripts");
    let profile = env::var("PROFILE").expect("cargo sets PROFILE for build scripts");
    let rustc = env::var("RUSTC").expect("cargo sets RUSTC for build scripts");
    let output = Command::new(&rustc)
        .arg("--version")
        .output()
        .expect("failed to run rustc --version");
    assert!(output.status.success(), "rustc --version failed");
    let rustc_version = String::from_utf8(output.stdout).expect("rustc --version is UTF-8");

    println!("cargo::rustc-env=CREATORCRATE_NATIVE_TARGET={target}");
    println!("cargo::rustc-env=CREATORCRATE_NATIVE_PROFILE={profile}");
    println!(
        "cargo::rustc-env=CREATORCRATE_NATIVE_RUSTC={}",
        rustc_version.trim()
    );
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=RUSTC");
}
