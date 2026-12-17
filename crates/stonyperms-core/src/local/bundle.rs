//! Gate's portable export bundle, read and written by `/stonyperms export` and
//! `/stonyperms import`.
//!
//! The document is exactly `manager.ExportBundle` from `gate-stonyperms/manager/bulk_ops.go`,
//! so a backup moves between Gate, the Java bridge, and this adapter without a conversion
//! step:
//!
//! ```text
//! { "schemaVersion": 1, "exportedAt": <unix seconds>, "exportedBy": "<actor, omitted when empty>",
//!   "groups": [...], "tracks": [...], "users": [...] }
//! ```
//!
//! `groups`, `tracks`, and `users` carry the records of [`model`](crate::local::model), whose
//! field names and omit-empty behaviour already match Gate's `model` package json tags. The
//! file-name rules and the gzip support mirror `resolveSafeExportPath`: a name is a bare file
//! name with no separators and no `..`; on write `.json` is appended unless the name already
//! ends in `.json` or `.gz`; on read the bare name, then `.json`, then `.json.gz` are tried in
//! that order.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};

use crate::local::model::{Group, Track, User};
use crate::{Error, Result};

/// The only bundle version Gate writes (`exportSchemaVersion` in `manager/bulk_ops.go`).
pub const EXPORT_SCHEMA_VERSION: u32 = 1;

/// One portable backup of groups, tracks, and users.
///
/// Field order, names, and omit-empty behaviour mirror `manager.ExportBundle`; `exportedBy`
/// is dropped when empty, exactly like the Go `omitempty` tag, while the three record arrays
/// are always written even when they hold nothing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportBundle {
    /// Bundle version, always [`EXPORT_SCHEMA_VERSION`] for a file this adapter writes.
    #[serde(default)]
    pub schema_version: u32,
    /// Unix timestamp in seconds the bundle was written at.
    #[serde(default)]
    pub exported_at: i64,
    /// Name of whoever ran the export; omitted from the file when empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exported_by: String,
    /// Group records.
    #[serde(default)]
    pub groups: Vec<Group>,
    /// Track records.
    #[serde(default)]
    pub tracks: Vec<Track>,
    /// User records.
    #[serde(default)]
    pub users: Vec<User>,
}

impl ExportBundle {
    /// Creates an empty bundle stamped `exported_at` and attributed to `exported_by`.
    #[must_use]
    pub fn new(exported_at: i64, exported_by: impl Into<String>) -> Self {
        Self {
            schema_version: EXPORT_SCHEMA_VERSION,
            exported_at,
            exported_by: exported_by.into(),
            groups: Vec::new(),
            tracks: Vec::new(),
            users: Vec::new(),
        }
    }

    /// Refuses a document written by a bundle version this adapter cannot read.
    ///
    /// Gate itself installs whatever it is given; this adapter refuses an unknown version
    /// rather than misreading a newer layout.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version == EXPORT_SCHEMA_VERSION {
            return Ok(());
        }
        Err(Error::api(
            400,
            "invalid_bundle",
            format!(
                "unsupported export schemaVersion {} (this adapter reads {EXPORT_SCHEMA_VERSION})",
                self.schema_version
            ),
        ))
    }

    /// Returns the number of groups, tracks, and users the bundle carries.
    #[must_use]
    pub fn counts(&self) -> (usize, usize, usize) {
        (self.groups.len(), self.tracks.len(), self.users.len())
    }
}

/// What one import loaded, in Gate's `ImportSummary` shape.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    /// Groups written from the bundle.
    pub groups: usize,
    /// Tracks written from the bundle.
    pub tracks: usize,
    /// Users written from the bundle.
    pub users: usize,
    /// True when records absent from the bundle were deleted.
    pub replaced: bool,
    /// Store revision after the import.
    pub revision: u64,
}

/// Resolves the export file `raw_name` inside `dir`, plus whether it is gzipped.
///
/// Mirrors `resolveSafeExportPath` in `gate-stonyperms/manager/bulk_ops.go`. Writing appends
/// `.json` unless the name already ends in `.json` or `.gz`; reading tries the name itself,
/// then `<name>.json`, then `<name>.json.gz`, and fails when none of them exists.
pub fn resolve_export_path(dir: &Path, raw_name: &str, for_write: bool) -> Result<(PathBuf, bool)> {
    let clean = raw_name.trim();
    if clean.is_empty() || clean.contains("..") || clean.contains('/') || clean.contains('\\') {
        return Err(Error::api(
            400,
            "invalid_request",
            "filename must be a simple name without path separators or '..'",
        ));
    }
    let lower = clean.to_ascii_lowercase();

    if for_write {
        let gzip = lower.ends_with(".gz");
        let file = if gzip || lower.ends_with(".json") {
            clean.to_owned()
        } else {
            format!("{clean}.json")
        };
        return Ok((dir.join(file), gzip));
    }

    let mut candidates = vec![clean.to_owned()];
    if !lower.ends_with(".json") && !lower.ends_with(".json.gz") {
        candidates.push(format!("{clean}.json"));
        candidates.push(format!("{clean}.json.gz"));
    }
    for candidate in candidates {
        let path = dir.join(&candidate);
        if path.is_file() {
            let gzip = candidate.to_ascii_lowercase().ends_with(".gz");
            return Ok((path, gzip));
        }
    }
    Err(Error::api(
        404,
        "not_found",
        format!("export file \"{clean}\" not found in {}", dir.display()),
    ))
}

/// Serializes `bundle` the way Gate writes it, gzip-compressed when `gzip` is set.
pub fn encode(bundle: &ExportBundle, gzip: bool) -> Result<Vec<u8>> {
    let json = serde_json::to_vec_pretty(bundle)
        .map_err(|error| Error::Storage(format!("failed to encode the export bundle: {error}")))?;
    if !gzip {
        return Ok(json);
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json).map_err(|error| {
        Error::Storage(format!("failed to compress the export bundle: {error}"))
    })?;
    encoder
        .finish()
        .map_err(|error| Error::Storage(format!("failed to compress the export bundle: {error}")))
}

/// Parses a bundle document, refusing a version this adapter does not read.
pub fn decode(bytes: &[u8], gzip: bool) -> Result<ExportBundle> {
    let json = if gzip {
        let mut out = Vec::new();
        MultiGzDecoder::new(bytes)
            .read_to_end(&mut out)
            .map_err(|error| {
                Error::Storage(format!("failed to decompress the export bundle: {error}"))
            })?;
        out
    } else {
        bytes.to_vec()
    };
    let bundle: ExportBundle = serde_json::from_slice(&json).map_err(|error| {
        Error::api(
            400,
            "invalid_bundle",
            format!("invalid export file JSON: {error}"),
        )
    })?;
    bundle.validate()?;
    Ok(bundle)
}

/// Writes `bundle` to `raw_name` under `dir` and returns the file it created.
///
/// The bytes land in a `.tmp` neighbour first and are renamed into place, so an interrupted
/// export never leaves a half-written backup behind, exactly like `ExportToFile`.
pub fn write_export(dir: &Path, raw_name: &str, bundle: &ExportBundle) -> Result<PathBuf> {
    let (path, gzip) = resolve_export_path(dir, raw_name, true)?;
    let payload = encode(bundle, gzip)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| storage_error("create the export directory", &error))?;
    }
    let mut temp = path.clone().into_os_string();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    fs::write(&temp, payload).map_err(|error| storage_error("write the export bundle", &error))?;
    fs::rename(&temp, &path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        storage_error("publish the export bundle", &error)
    })?;
    Ok(path)
}

/// Reads the bundle `raw_name` resolves to under `dir`, plus the file it came from.
pub fn read_export(dir: &Path, raw_name: &str) -> Result<(PathBuf, ExportBundle)> {
    let (path, gzip) = resolve_export_path(dir, raw_name, false)?;
    let bytes = fs::read(&path).map_err(|error| storage_error("read the export bundle", &error))?;
    let bundle = decode(&bytes, gzip)?;
    Ok((path, bundle))
}

/// Wraps a filesystem failure the way the rest of the crate reports storage problems.
fn storage_error(action: &str, error: &std::io::Error) -> Error {
    Error::Storage(format!("{action}: {error}"))
}
