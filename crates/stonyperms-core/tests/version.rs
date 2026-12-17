//! The version a build reports is the version git says.
//!
//! Nothing in this repository stores the version: `Cargo.toml` carries a neutral placeholder
//! and `build.rs` derives the real number from the tag, handing it to the code as
//! `STONYPERMS_VERSION`. This test is what keeps that derivation honest - it asks the same
//! checkout with `scripts/git-version.sh`, the reference implementation CI runs, and fails when
//! the compiled-in number and git disagree. See `docs/versioning.md`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate is two levels below the repository root")
        .to_path_buf()
}

#[test]
fn reported_version_matches_git() {
    let root = repo_root();
    let script = root.join("scripts/git-version.sh");
    assert!(script.is_file(), "{} is missing", script.display());

    let output = match Command::new("bash")
        .arg(&script)
        .current_dir(&root)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "skipping: bash is not installed, so {} cannot be asked",
                script.display()
            );
            return;
        }
        Err(error) => panic!("could not run {}: {error}", script.display()),
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A source tarball has no commits and no tags to ask about, which is not a
        // disagreement about a version; there is simply no git to derive one from.
        if stderr.contains("is not a git checkout") {
            eprintln!("skipping: {stderr}");
            return;
        }
        panic!("{} failed: {stderr}", script.display());
    }

    let expected = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    // The `-dirty` marker describes the working tree at the moment the crate was compiled, and
    // build.rs cannot watch every file: editing one after a build leaves the compiled-in marker
    // stale, which says nothing about whether the derivation is correct. So the base version is
    // compared strictly, and the marker is compared in the direction that would be a real bug -
    // a build claiming `-dirty` while the checkout is clean.
    let base = |version: &str| version.trim_end_matches("-dirty").to_owned();
    assert_eq!(
        base(stonyperms_core::VERSION),
        base(&expected),
        "this build reports {} but git says {expected}: build.rs derives the version when the \
         crate is compiled, so a stale build is as wrong as a bad derivation",
        stonyperms_core::VERSION,
    );
    if stonyperms_core::VERSION.ends_with("-dirty") && !expected.ends_with("-dirty") {
        panic!(
            "this build reports {} but the checkout is clean: a dirty marker can only survive \
             into a build that was made before the last commit",
            stonyperms_core::VERSION,
        );
    }
    if expected.ends_with("-dirty") && !stonyperms_core::VERSION.ends_with("-dirty") {
        eprintln!(
            "note: git says {expected} but this build predates the uncommitted change; the base \
             version agrees, so the derivation is correct"
        );
    }
}
