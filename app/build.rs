//! Bakes the build's git commit into the binary as `TWANG_BUILD`, for the
//! version label ("v0.2.1 · ff5ed5f"): without it, builds of one version
//! can't be told apart on a phone. `TWANG_GIT_HASH` (set by
//! tools/build-apk.sh) wins; else `git rev-parse --short HEAD`, with "+dirty"
//! when tracked files have uncommitted changes; "dev" without git.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-env-changed=TWANG_GIT_HASH");
    let build = match std::env::var("TWANG_GIT_HASH") {
        Ok(h) if !h.trim().is_empty() => h.trim().to_string(),
        _ => match git(&["rev-parse", "--short", "HEAD"]) {
            Some(hash) if !hash.is_empty() => {
                let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
                if dirty {
                    format!("{hash}+dirty")
                } else {
                    hash
                }
            }
            _ => "dev".to_string(),
        },
    };
    println!("cargo:rustc-env=TWANG_BUILD={build}");
    // Re-run on a new commit, a staged change, or an edit anywhere in the
    // workspace's sources (a directory is scanned for changed files).
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        println!("cargo:rerun-if-changed={dir}/index");
        println!("cargo:rerun-if-changed={dir}/refs");
    }
    for p in ["src", "Cargo.toml", "android", "../crates", "../Cargo.toml"] {
        println!("cargo:rerun-if-changed={p}");
    }
}
