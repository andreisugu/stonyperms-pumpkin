//! Supplies the version a build reports, derived from git.
//!
//! Cargo cannot derive a crate version from a tag, so `Cargo.toml` keeps a neutral literal
//! that means nothing and this build script supplies the number instead: `git describe` runs
//! at build time and the result reaches the code as `STONYPERMS_VERSION`, which
//! [`stonyperms_core::VERSION`] reads with `env!`.
//!
//! The tag is the source of truth for the whole StonyPerms family: exactly on `v0.4.0` the
//! version is `0.4.0`, three commits later it is `0.4.0-dev.3+gabc1234`, with no reachable tag
//! it is `0.0.0-dev+gabc1234`, and a tree with uncommitted changes to tracked files ends in
//! `-dirty`. The same rules are implemented in `scripts/git-version.sh`, in Gate's
//! `version.go` and in Java's `build.gradle.kts`; see `docs/versioning.md`.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // The version is a function of git, not of this package's sources, so the script is re-run
    // when the commit, the tags or the index change - and not on every source edit. `--git-path`
    // answers relative to the package root, which is this script's working directory.
    for name in ["HEAD", "index", "packed-refs", "refs"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    println!("cargo:rustc-env=STONYPERMS_VERSION={}", version());
}

/// Runs one git command in the checkout and returns its trimmed stdout, or `None` when git is
/// not there or the command failed - a source tarball has no commits to ask about, and that is
/// an answer rather than an error.
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

/// The version this build is, in the family's three forms plus the dirty marker.
fn version() -> String {
    let Some(short_sha) = git(&["rev-parse", "--short=7", "HEAD"]) else {
        // No git and no commit: there is no tag to name either, and inventing a number would
        // be a release claim about code that is not in a repository.
        return "0.0.0-dev".to_owned();
    };
    let dirty = if git(&["status", "--porcelain", "--untracked-files=no"]).is_some() {
        "-dirty"
    } else {
        ""
    };

    let Some(tag) = git(&["describe", "--tags", "--abbrev=0", "--match", "v[0-9]*"]) else {
        return format!("0.0.0-dev+g{short_sha}{dirty}");
    };
    let base = tag.trim_start_matches('v');

    // `--exact-match` answers only when HEAD is the tag itself, which is the release case.
    let at_tag = git(&[
        "describe",
        "--tags",
        "--abbrev=0",
        "--match",
        "v[0-9]*",
        "--exact-match",
    ])
    .is_some_and(|found| found == tag);
    if at_tag {
        return format!("{base}{dirty}");
    }

    let commits =
        git(&["rev-list", "--count", &format!("{tag}..HEAD")]).unwrap_or_else(|| "0".to_owned());
    format!("{base}-dev.{commits}+g{short_sha}{dirty}")
}
