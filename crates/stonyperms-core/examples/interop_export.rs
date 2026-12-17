//! Writes the interop fixture as Gate's export bundle.
//!
//! Argument 1 names the plain file to write; the gzipped sibling is written next to it with
//! `.gz` appended, so `export.json` and `export.json.gz` come out of one run. Both go through
//! [`stonyperms_core::local::bundle::write_export`], which is the same code `/stonyperms export`
//! uses: serializing a bundle, gzip-compressing it, and renaming the result into place.
//!
//! The fixture is seeded into a throwaway JSON store first and read back, so the bundle is
//! built from records that travelled through the storage layer rather than from literals.
//! `exportedAt` and `exportedBy` are fixed so the bytes do not change between runs.
//!
//! Nothing here knows about Gate. `interop/` is the only thing that compiles against it.

#[path = "interop/fixture.rs"]
mod fixture;

use std::error::Error;
use std::path::PathBuf;

use stonyperms_core::local::bundle::{self, ExportBundle};
use stonyperms_core::local::storage::JsonStorage;

/// Fixed `exportedAt`, so the fixture does not change between runs.
const EXPORTED_AT: i64 = 1_765_000_000;

/// Fixed `exportedBy`, for the same reason.
const EXPORTED_BY: &str = "interop-fixture";

fn main() -> Result<(), Box<dyn Error>> {
    let target = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("usage: interop_export <path.json>")?,
    );
    let dir = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = target
        .file_name()
        .ok_or("argument 1 must name a file, not a directory")?
        .to_string_lossy()
        .into_owned();

    let scratch = tempfile::tempdir()?;
    let storage = JsonStorage::open(scratch.path())?;
    fixture::seed(&storage)?;
    let data = storage.load_all()?;

    let mut bundle = ExportBundle::new(EXPORTED_AT, EXPORTED_BY);
    bundle.groups = data.groups.into_values().collect();
    bundle.tracks = data.tracks.into_values().collect();
    bundle.users = data.users.into_values().collect();

    let plain = bundle::write_export(&dir, &name, &bundle)?;
    let plain_name = plain
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the export file name is not valid UTF-8")?;
    let gzipped = bundle::write_export(&dir, &format!("{plain_name}.gz"), &bundle)?;

    println!(
        "export\tplain={}\tgzip={}",
        plain.display(),
        gzipped.display()
    );
    Ok(())
}
