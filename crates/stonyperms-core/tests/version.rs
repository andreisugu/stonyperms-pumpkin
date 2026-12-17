//! The workspace version and `VERSION` are one number.
//!
//! Both crates inherit `version` from `[workspace.package]`, so the manifest at the
//! repository root is what names a build. `VERSION` is what `scripts/check-version.sh`
//! compares across `gate-stonyperms`, `stonyperms-pumpkin` and `stonyperms-java`. If the
//! two disagreed, a release would carry one number in Cargo and another everywhere else,
//! so this test reads both and compares them.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Deserialize)]
struct Manifest {
    workspace: Workspace,
}

#[derive(Deserialize)]
struct Workspace {
    package: Package,
}

#[derive(Deserialize)]
struct Package {
    version: String,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate is two levels below the repository root")
        .to_path_buf()
}

#[test]
fn workspace_version_matches_version_file() {
    let root = repo_root();

    let manifest_path = root.join("Cargo.toml");
    let manifest_text = fs::read_to_string(&manifest_path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", manifest_path.display()));
    let manifest: Manifest = toml::from_str(&manifest_text)
        .unwrap_or_else(|error| panic!("{} does not parse: {error}", manifest_path.display()));

    let version_path = root.join("VERSION");
    let version_text = fs::read_to_string(&version_path)
        .unwrap_or_else(|error| panic!("could not read {}: {error}", version_path.display()));
    let file_version = version_text.trim();

    assert_eq!(
        manifest.workspace.package.version, file_version,
        "Cargo.toml names version {}, VERSION names {file_version}; edit both in one change set",
        manifest.workspace.package.version,
    );

    // The manifest is only the source of truth if the compiler read it: this is the version
    // the crate was actually built as.
    assert_eq!(
        env!("CARGO_PKG_VERSION"),
        file_version,
        "this crate compiled as version {} but VERSION names {file_version}",
        env!("CARGO_PKG_VERSION"),
    );
}
