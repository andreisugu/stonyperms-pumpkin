//! Seeds the interop fixture into Gate's SQLite relational schema.
//!
//! Argument 1 is the database file to create or overwrite. The schema, the `stonyperms_`
//! table prefix, and every record come from the same code `storage_type = "sqlite"` runs on
//! a Pumpkin server, and `interop/` then opens the file with Gate's `storage.NewSQLStorage`.
//!
//! The `sqlite` feature is not enabled by default because it compiles SQLite's C sources, so
//! this example is built either way and explains itself when the feature is missing.

#[cfg(feature = "sqlite")]
#[path = "interop/fixture.rs"]
mod fixture;

#[cfg(feature = "sqlite")]
fn main() {
    if let Err(error) = run() {
        eprintln!("interop_sqlite: {error}");
        std::process::exit(1);
    }
}

#[cfg(feature = "sqlite")]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let target = std::env::args()
        .nth(1)
        .ok_or("usage: interop_sqlite <database>")?;
    let storage = stonyperms_core::local::SqliteStorage::open(&target)?;
    // Deliberately no `ensure_defaults`: the database must hold the fixture and nothing else,
    // so every row Gate reads back is a row this fixture wrote.
    fixture::seed(&storage)?;
    println!("database\tpath={target}\tprefix={}", storage.table_prefix());
    Ok(())
}

#[cfg(not(feature = "sqlite"))]
fn main() {
    eprintln!(
        "interop_sqlite: the sqlite feature is off; run \
         `cargo run -p stonyperms-core --features sqlite --example interop_sqlite -- <database>`"
    );
    std::process::exit(1);
}
