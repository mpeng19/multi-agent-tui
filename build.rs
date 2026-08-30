//! Embed `git describe` into `agentdeck --version` (e.g. "0.1.0 (v0.1.0-3-gabc1234)").

use std::process::Command;

fn main() {
    let pkg = env!("CARGO_PKG_VERSION");
    let git = Command::new("git")
        .args(["describe", "--tags", "--always", "--dirty"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let version = if git.is_empty() || git == format!("v{pkg}") { pkg.to_string() } else { format!("{pkg} ({git})") };
    println!("cargo:rustc-env=AGENTDECK_VERSION={version}");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/tags");
    println!("cargo:rerun-if-changed=build.rs");
}
