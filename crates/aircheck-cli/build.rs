use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=AIRCHECK_GIT_SHA");
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    if let Ok(head) = std::fs::read_to_string("../../.git/HEAD") {
        if let Some(ref_path) = head.trim().strip_prefix("ref: ") {
            println!("cargo:rerun-if-changed=../../.git/{ref_path}");
            println!("cargo:rerun-if-changed=../../.git/packed-refs");
        }
    }

    let pkg_ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".to_string());
    let sha = std::env::var("AIRCHECK_GIT_SHA")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "unknown")
        .or_else(git_short_sha);

    let full = match sha {
        Some(s) => format!("{pkg_ver}+{s}"),
        None => pkg_ver,
    };
    println!("cargo:rustc-env=AIRCHECK_BUILD_VERSION={full}");
}

fn git_short_sha() -> Option<String> {
    let out = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}
