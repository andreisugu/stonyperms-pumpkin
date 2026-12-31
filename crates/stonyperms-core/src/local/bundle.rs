//! Gate's portable export bundle, read and written by `/stonyperms export` and
//! `/stonyperms import`.
//!
//! The document is exactly `manager.ExportBundle` from `stonyperms-gate/manager/bulk_ops.go`,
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

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::local::model::{Affix, Group, Inheritance, MetaEntry, Node, Track, User};
use crate::{Error, Result};

const MAX_EXPANDED_LP_CONTEXTS: usize = 64;

/// Maximum decompressed size of an imported bundle, matching the 16 MiB cap.
pub const MAX_IMPORT_BUNDLE_BYTES: usize = 16 << 20;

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
/// Mirrors `resolveSafeExportPath` in `stonyperms-gate/manager/bulk_ops.go`. Writing appends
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
        match fs::canonicalize(dir) {
            Ok(canonical_dir) => {
                let path = canonical_dir.join(file);
                ensure_no_symlink_escape(&canonical_dir, &path)?;
                return Ok((path, gzip));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((dir.join(file), gzip));
            }
            Err(error) => return Err(storage_error("resolve the export directory", &error)),
        }
    }

    let canonical_dir = fs::canonicalize(dir).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::api(
                404,
                "not_found",
                format!("export file \"{clean}\" not found in {}", dir.display()),
            )
        } else {
            storage_error("resolve the export directory", &error)
        }
    })?;
    let mut candidates = vec![clean.to_owned()];
    if !lower.ends_with(".json") && !lower.ends_with(".json.gz") {
        candidates.push(format!("{clean}.json"));
        candidates.push(format!("{clean}.json.gz"));
    }
    for candidate in candidates {
        let path = canonical_dir.join(&candidate);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(storage_error("inspect the export file", &error)),
        };
        if metadata.file_type().is_symlink() {
            return Err(Error::api(
                400,
                "invalid_request",
                "export path cannot be a symlink",
            ));
        }
        let canonical = fs::canonicalize(&path)
            .map_err(|error| storage_error("resolve the export file", &error))?;
        if !canonical.starts_with(&canonical_dir) {
            return Err(Error::api(
                400,
                "invalid_request",
                "export path escapes the exports directory",
            ));
        }
        if metadata.is_file() {
            let gzip = candidate.to_ascii_lowercase().ends_with(".gz");
            return Ok((canonical, gzip));
        }
    }
    Err(Error::api(
        404,
        "not_found",
        format!("export file \"{clean}\" not found in {}", dir.display()),
    ))
}

/// Rejects an existing path that is a symlink or resolves outside `canonical_dir`.
fn ensure_no_symlink_escape(canonical_dir: &Path, path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(Error::api(
                    400,
                    "invalid_request",
                    "export path cannot be a symlink",
                ));
            }
            let canonical = fs::canonicalize(path)
                .map_err(|error| storage_error("resolve the export file", &error))?;
            if !canonical.starts_with(canonical_dir) {
                return Err(Error::api(
                    400,
                    "invalid_request",
                    "export path escapes the exports directory",
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(storage_error("inspect the export path", &error)),
    }
    Ok(())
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

/// Parses a bundle document, automatically converting LuckPerms `/lp export` JSON when detected.
pub fn decode(bytes: &[u8], gzip: bool) -> Result<ExportBundle> {
    let json = decompress_if_gzip(bytes, gzip)?;
    if is_luckperms_export(&json) {
        return convert_luckperms_export(&json);
    }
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

/// Parses an explicit LuckPerms `/lp export` JSON or `.json.gz` document into a canonical bundle.
pub fn decode_luckperms(bytes: &[u8], gzip: bool) -> Result<ExportBundle> {
    let json = decompress_if_gzip(bytes, gzip)?;
    convert_luckperms_export(&json)
}

/// Returns `true` when raw JSON bytes look like a LuckPerms export document (where
/// `groups`, `tracks`, or `users` are JSON objects rather than StonyPerms arrays).
#[must_use]
pub fn is_luckperms_export(json: &[u8]) -> bool {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(json) else {
        return false;
    };
    if map
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .is_some_and(|v| v > 0)
    {
        return false;
    }
    for field in ["groups", "tracks", "users"] {
        if let Some(value) = map.get(field) {
            if value.is_object() {
                return true;
            }
            if value.is_array() {
                return false;
            }
        }
    }
    map.contains_key("metadata")
}

/// Converts a LuckPerms v5 (or legacy v4) JSON export into a canonical [`ExportBundle`].
pub fn convert_luckperms_export(json: &[u8]) -> Result<ExportBundle> {
    if !is_luckperms_export(json) {
        return Err(Error::api(
            400,
            "invalid_bundle",
            "input is not a LuckPerms export JSON document",
        ));
    }
    let root: Value = serde_json::from_slice(json).map_err(|error| {
        Error::api(
            400,
            "invalid_bundle",
            format!("invalid LuckPerms export JSON: {error}"),
        )
    })?;
    let Some(obj) = root.as_object() else {
        return Err(Error::api(
            400,
            "invalid_bundle",
            "LuckPerms export must be a JSON object",
        ));
    };

    let mut bundle = ExportBundle::new(0, "luckperms-import");

    if let Some(groups_obj) = obj.get("groups").and_then(Value::as_object) {
        let mut names: Vec<&String> = groups_obj.keys().collect();
        names.sort();
        for raw_name in names {
            let clean_name = raw_name.trim().to_ascii_lowercase();
            if clean_name.is_empty() {
                continue;
            }
            let Some(group_val) = groups_obj.get(raw_name).and_then(Value::as_object) else {
                continue;
            };
            let mut group = Group::new(&clean_name, 0);
            let mut has_weight = false;
            if let Some(nodes) = group_val.get("nodes").and_then(Value::as_array) {
                for node_val in nodes {
                    apply_lp_node_to_group(&mut group, node_val, &mut has_weight);
                }
            }
            bundle.groups.push(group);
        }
    }

    if let Some(tracks_obj) = obj.get("tracks").and_then(Value::as_object) {
        let mut names: Vec<&String> = tracks_obj.keys().collect();
        names.sort();
        for raw_name in names {
            let clean_name = raw_name.trim().to_ascii_lowercase();
            if clean_name.is_empty() {
                continue;
            }
            let Some(track_val) = tracks_obj.get(raw_name).and_then(Value::as_object) else {
                continue;
            };
            let mut track = Track::new(&clean_name);
            if let Some(groups) = track_val.get("groups").and_then(Value::as_array) {
                for item in groups {
                    if let Some(gn) = item.as_str() {
                        let clean_group = gn.trim().to_ascii_lowercase();
                        if !clean_group.is_empty() && !track.groups.contains(&clean_group) {
                            track.groups.push(clean_group);
                        }
                    }
                }
            }
            bundle.tracks.push(track);
        }
    }

    if let Some(users_obj) = obj.get("users").and_then(Value::as_object) {
        let mut ids: Vec<&String> = users_obj.keys().collect();
        ids.sort();
        for raw_id in ids {
            let Ok(uuid) = Uuid::parse_str(raw_id.trim()) else {
                continue;
            };
            if uuid.is_nil() {
                continue;
            }
            let Some(user_val) = users_obj.get(raw_id).and_then(Value::as_object) else {
                continue;
            };
            let username = user_val
                .get("username")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            let mut user = User::new(uuid, username);
            if let Some(pg) = user_val
                .get("primaryGroup")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                user.primary_group = pg;
            } else {
                // Leave blank so import_bundle defaults it to the configured default_group.
                user.primary_group.clear();
            }
            if let Some(nodes) = user_val.get("nodes").and_then(Value::as_array) {
                for node_val in nodes {
                    apply_lp_node_to_user(&mut user, node_val);
                }
            }
            bundle.users.push(user);
        }
    }

    Ok(bundle)
}

fn decompress_if_gzip(bytes: &[u8], gzip: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    if gzip {
        let decoder = MultiGzDecoder::new(bytes);
        decoder
            .take((MAX_IMPORT_BUNDLE_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .map_err(|error| {
                Error::Storage(format!("failed to decompress the export bundle: {error}"))
            })?;
    } else {
        bytes
            .take((MAX_IMPORT_BUNDLE_BYTES + 1) as u64)
            .read_to_end(&mut out)
            .map_err(|error| storage_error("read the export bundle", &error))?;
    }
    if out.len() > MAX_IMPORT_BUNDLE_BYTES {
        return Err(Error::api(
            400,
            "invalid_bundle",
            format!("decompressed export bundle exceeds {MAX_IMPORT_BUNDLE_BYTES} bytes"),
        ));
    }
    Ok(out)
}

fn classify_lp_node(raw_type: &str, key: &str) -> &'static str {
    match raw_type.trim().to_ascii_lowercase().as_str() {
        "weight" => return "weight",
        "display_name" | "displayname" => return "display_name",
        "inheritance" => return "inheritance",
        "prefix" => return "prefix",
        "suffix" => return "suffix",
        "meta" => return "meta",
        "regex_permission" => return "regex_permission",
        "permission" => return "permission",
        _ => {}
    }
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("weight.") {
        "weight"
    } else if lower.starts_with("displayname.") {
        "display_name"
    } else if lower.starts_with("group.") {
        "inheritance"
    } else if lower.starts_with("prefix.") {
        "prefix"
    } else if lower.starts_with("suffix.") {
        "suffix"
    } else if lower.starts_with("meta.") {
        "meta"
    } else if lower.starts_with("r=") {
        "regex_permission"
    } else {
        "permission"
    }
}

fn normalize_luckperms_regex_key(key: &str) -> String {
    let trimmed = key.trim();
    let pattern = if trimmed
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("r="))
    {
        trimmed.get(2..).unwrap_or(trimmed)
    } else {
        trimmed
    };
    format!("r={}", pattern.trim())
}

fn split_lp_key(input: &str, max_parts: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(max_parts.max(1));
    let mut buf = String::new();
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            buf.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '.' && out.len() + 1 < max_parts {
            out.push(std::mem::take(&mut buf));
            continue;
        }
        buf.push(ch);
    }
    if escaped {
        buf.push('\\');
    }
    out.push(buf);
    out
}

fn expand_lp_contexts(node: &serde_json::Map<String, Value>) -> Vec<BTreeMap<String, String>> {
    let ctx_obj = node
        .get("context")
        .and_then(Value::as_object)
        .or_else(|| node.get("contexts").and_then(Value::as_object));
    let Some(ctx_obj) = ctx_obj else {
        return vec![BTreeMap::new()];
    };
    if ctx_obj.is_empty() {
        return vec![BTreeMap::new()];
    }

    let mut sorted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (raw_key, val) in ctx_obj {
        let ck = raw_key.trim().to_ascii_lowercase();
        if ck.is_empty() {
            continue;
        }
        let mut vals = Vec::new();
        match val {
            Value::String(s) => {
                let t = s.trim();
                if !t.is_empty() {
                    vals.push(t.to_owned());
                }
            }
            Value::Array(items) => {
                for item in items {
                    if let Some(s) = item.as_str() {
                        let t = s.trim();
                        if !t.is_empty() {
                            vals.push(t.to_owned());
                        }
                    }
                }
            }
            _ => {}
        }
        if !vals.is_empty() {
            sorted.insert(ck, vals);
        }
    }
    if sorted.is_empty() {
        return vec![BTreeMap::new()];
    }

    let mut combos = vec![BTreeMap::new()];
    for (ck, vals) in sorted {
        let mut next = Vec::new();
        for base in &combos {
            for v in &vals {
                if next.len() >= MAX_EXPANDED_LP_CONTEXTS {
                    break;
                }
                let mut copy = base.clone();
                copy.insert(ck.clone(), v.clone());
                next.push(copy);
            }
            if next.len() >= MAX_EXPANDED_LP_CONTEXTS {
                break;
            }
        }
        if !next.is_empty() {
            combos = next;
        }
    }
    combos
}

struct ExtractedLpNode {
    key: String,
    kind: &'static str,
    value: bool,
    expiry: i64,
    ctx_sets: Vec<BTreeMap<String, String>>,
}

fn extract_lp_node(node_val: &Value) -> Option<ExtractedLpNode> {
    let map = node_val.as_object()?;
    let key = map
        .get("key")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            map.get("permission")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })?
        .to_owned();
    let raw_type = map.get("type").and_then(Value::as_str).unwrap_or_default();
    let value = map.get("value").and_then(Value::as_bool).unwrap_or(true);
    let expiry = map.get("expiry").and_then(Value::as_i64).unwrap_or(0);
    let kind = classify_lp_node(raw_type, &key);
    let ctx_sets = expand_lp_contexts(map);
    Some(ExtractedLpNode {
        key,
        kind,
        value,
        expiry,
        ctx_sets,
    })
}

fn apply_lp_node_to_group(group: &mut Group, node_val: &Value, has_weight: &mut bool) {
    let Some(ExtractedLpNode {
        key,
        kind,
        value,
        expiry,
        ctx_sets,
    }) = extract_lp_node(node_val)
    else {
        return;
    };
    match kind {
        "weight" if value => {
            let parts = split_lp_key(&key, 2);
            if parts.len() == 2
                && let Ok(w) = parts[1].trim().parse::<i32>()
                && (!*has_weight || w > group.weight)
            {
                group.weight = w;
                *has_weight = true;
            }
        }
        "display_name" if value => {
            let parts = split_lp_key(&key, 2);
            if parts.len() == 2 && !parts[1].trim().is_empty() {
                group.display_name = parts[1].clone();
            }
        }
        "inheritance" if value => {
            let parts = split_lp_key(&key, 2);
            if parts.len() == 2 {
                let parent = parts[1].trim().to_ascii_lowercase();
                if !parent.is_empty() && parent != group.name {
                    for contexts in ctx_sets {
                        group.parents.push(Inheritance {
                            group: parent.clone(),
                            expiry,
                            contexts,
                        });
                    }
                }
            }
        }
        "prefix" if value => {
            let parts = split_lp_key(&key, 3);
            if parts.len() >= 3
                && let Ok(priority) = parts[1].trim().parse::<i32>()
            {
                for contexts in ctx_sets {
                    group.prefixes.push(Affix {
                        priority,
                        value: parts[2].clone(),
                        expiry,
                        contexts,
                    });
                }
            }
        }
        "suffix" if value => {
            let parts = split_lp_key(&key, 3);
            if parts.len() >= 3
                && let Ok(priority) = parts[1].trim().parse::<i32>()
            {
                for contexts in ctx_sets {
                    group.suffixes.push(Affix {
                        priority,
                        value: parts[2].clone(),
                        expiry,
                        contexts,
                    });
                }
            }
        }
        "meta" if value => {
            let parts = split_lp_key(&key, 3);
            if parts.len() >= 3 && !parts[1].trim().is_empty() {
                let mk = parts[1].trim().to_owned();
                let mv = parts[2].clone();
                for contexts in ctx_sets {
                    if contexts.is_empty() && expiry <= 0 {
                        group.meta.insert(mk.clone(), mv.clone());
                    } else {
                        group.meta_entries.push(MetaEntry {
                            key: mk.clone(),
                            value: mv.clone(),
                            priority: 0,
                            expiry,
                            contexts,
                        });
                    }
                }
            }
        }
        "regex_permission" => {
            let rk = normalize_luckperms_regex_key(&key);
            for contexts in ctx_sets {
                group.nodes.push(Node {
                    key: rk.clone(),
                    value,
                    expiry,
                    contexts,
                });
            }
        }
        "permission" => {
            let lower = key.trim().to_ascii_lowercase();
            for contexts in ctx_sets {
                group.nodes.push(Node {
                    key: lower.clone(),
                    value,
                    expiry,
                    contexts,
                });
            }
        }
        _ => {}
    }
}

fn apply_lp_node_to_user(user: &mut User, node_val: &Value) {
    let Some(ExtractedLpNode {
        key,
        kind,
        value,
        expiry,
        ctx_sets,
    }) = extract_lp_node(node_val)
    else {
        return;
    };
    match kind {
        "inheritance" if value => {
            let parts = split_lp_key(&key, 2);
            if parts.len() == 2 {
                let parent = parts[1].trim().to_ascii_lowercase();
                if !parent.is_empty() {
                    for contexts in ctx_sets {
                        user.parents.push(Inheritance {
                            group: parent.clone(),
                            expiry,
                            contexts,
                        });
                    }
                }
            }
        }
        "prefix" if value => {
            let parts = split_lp_key(&key, 3);
            if parts.len() >= 3
                && let Ok(priority) = parts[1].trim().parse::<i32>()
            {
                for contexts in ctx_sets {
                    user.prefixes.push(Affix {
                        priority,
                        value: parts[2].clone(),
                        expiry,
                        contexts,
                    });
                }
            }
        }
        "suffix" if value => {
            let parts = split_lp_key(&key, 3);
            if parts.len() >= 3
                && let Ok(priority) = parts[1].trim().parse::<i32>()
            {
                for contexts in ctx_sets {
                    user.suffixes.push(Affix {
                        priority,
                        value: parts[2].clone(),
                        expiry,
                        contexts,
                    });
                }
            }
        }
        "meta" if value => {
            let parts = split_lp_key(&key, 3);
            if parts.len() >= 3 && !parts[1].trim().is_empty() {
                let mk = parts[1].trim().to_owned();
                let mv = parts[2].clone();
                for contexts in ctx_sets {
                    if contexts.is_empty() && expiry <= 0 {
                        user.meta.insert(mk.clone(), mv.clone());
                    } else {
                        user.meta_entries.push(MetaEntry {
                            key: mk.clone(),
                            value: mv.clone(),
                            priority: 0,
                            expiry,
                            contexts,
                        });
                    }
                }
            }
        }
        "regex_permission" => {
            let rk = normalize_luckperms_regex_key(&key);
            for contexts in ctx_sets {
                user.nodes.push(Node {
                    key: rk.clone(),
                    value,
                    expiry,
                    contexts,
                });
            }
        }
        "permission" => {
            let lower = key.trim().to_ascii_lowercase();
            for contexts in ctx_sets {
                user.nodes.push(Node {
                    key: lower.clone(),
                    value,
                    expiry,
                    contexts,
                });
            }
        }
        _ => {}
    }
}

/// Writes `bundle` to `raw_name` under `dir` and returns the file it created.
///
/// The bytes land in a `.tmp` neighbour first and are renamed into place, so an interrupted
/// export never leaves a half-written backup behind, exactly like `ExportToFile`.
pub fn write_export(dir: &Path, raw_name: &str, bundle: &ExportBundle) -> Result<PathBuf> {
    let (path, gzip) = resolve_export_path(dir, raw_name, true)?;
    let payload = encode(bundle, gzip)?;
    let parent = path
        .parent()
        .ok_or_else(|| Error::Storage("export path is missing a parent directory".to_owned()))?;
    fs::create_dir_all(parent)
        .map_err(|error| storage_error("create the export directory", &error))?;
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|error| storage_error("resolve the export directory", &error))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| Error::Storage("export path is missing a file name".to_owned()))?;
    let target = canonical_parent.join(file_name);
    ensure_no_symlink_escape(&canonical_parent, &target)?;
    let mut temp = target.clone().into_os_string();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    ensure_no_symlink_escape(&canonical_parent, &temp)?;
    fs::write(&temp, payload).map_err(|error| storage_error("write the export bundle", &error))?;
    fs::rename(&temp, &target).map_err(|error| {
        let _ = fs::remove_file(&temp);
        storage_error("publish the export bundle", &error)
    })?;
    Ok(target)
}

/// Reads an export bundle file while enforcing [`MAX_IMPORT_BUNDLE_BYTES`] before buffering it.
fn read_bounded_file(path: &Path) -> Result<Vec<u8>> {
    let file =
        fs::File::open(path).map_err(|error| storage_error("open the export bundle", &error))?;
    let metadata = file
        .metadata()
        .map_err(|error| storage_error("inspect the export bundle", &error))?;
    if metadata.len() > MAX_IMPORT_BUNDLE_BYTES as u64 {
        return Err(Error::api(
            400,
            "invalid_bundle",
            format!("export bundle exceeds {MAX_IMPORT_BUNDLE_BYTES} bytes"),
        ));
    }
    let mut bytes = Vec::new();
    file.take((MAX_IMPORT_BUNDLE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| storage_error("read the export bundle", &error))?;
    if bytes.len() > MAX_IMPORT_BUNDLE_BYTES {
        return Err(Error::api(
            400,
            "invalid_bundle",
            format!("export bundle exceeds {MAX_IMPORT_BUNDLE_BYTES} bytes"),
        ));
    }
    Ok(bytes)
}

/// Reads the bundle `raw_name` resolves to under `dir`, plus the file it came from.
pub fn read_export(dir: &Path, raw_name: &str) -> Result<(PathBuf, ExportBundle)> {
    let (path, gzip) = resolve_export_path(dir, raw_name, false)?;
    let bytes = read_bounded_file(&path)?;
    let bundle = decode(&bytes, gzip)?;
    Ok((path, bundle))
}

/// Reads an explicit LuckPerms export file under `dir` and converts it into a canonical bundle.
pub fn read_luckperms_export(dir: &Path, raw_name: &str) -> Result<(PathBuf, ExportBundle)> {
    let (path, gzip) = resolve_export_path(dir, raw_name, false)?;
    let bytes = read_bounded_file(&path)?;
    let bundle = decode_luckperms(&bytes, gzip)?;
    Ok((path, bundle))
}

/// Wraps a filesystem failure the way the rest of the crate reports storage problems.
fn storage_error(action: &str, error: &std::io::Error) -> Error {
    Error::Storage(format!("{action}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_LP: &str = r#"{
      "metadata": { "generatedBy": "Console" },
      "groups": {
        "default": {
          "nodes": [
            { "type": "weight", "key": "weight.10", "value": true },
            { "type": "permission", "key": "essentials.spawn", "value": true }
          ]
        },
        "vip": {
          "nodes": [
            { "type": "weight", "key": "weight.50", "value": true },
            { "type": "display_name", "key": "displayname.VIP+", "value": true },
            { "type": "inheritance", "key": "group.default", "value": true },
            { "type": "prefix", "key": "prefix.50.&6[VIP\\.] ", "value": true },
            { "type": "meta", "key": "meta.chat\\.color.&a", "value": true },
            { "type": "permission", "key": "essentials.fly", "value": true, "context": { "server": ["hub", "lobby"] } },
            { "type": "regex_permission", "key": "r=essentials\\.home\\..*", "value": true }
          ]
        }
      },
      "tracks": { "donors": { "groups": ["default", "vip"] } },
      "users": {
        "e6b5c088-0680-44df-9e1b-9bf9dc792290": {
          "username": "Alex",
          "primaryGroup": "vip",
          "nodes": [
            { "type": "inheritance", "key": "group.vip", "value": true, "expiry": 1999999999 },
            { "type": "permission", "key": "worldedit.wand", "value": true }
          ]
        }
      }
    }"#;

    #[test]
    fn decodes_uppercase_regex_prefix_and_preserves_pattern_case()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let raw = br#"{"groups":{"vip":{"nodes":[{"type":"regex_permission","key":"R=kit\\D","value":true}]}}}"#;
        let bundle = decode_luckperms(raw, false)?;
        let node = bundle
            .groups
            .first()
            .and_then(|group| group.nodes.first())
            .ok_or("converted regex node missing")?;
        assert_eq!(node.key, r"r=kit\D");
        Ok(())
    }

    #[test]
    fn decodes_luckperms_gzip_export_automatically()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(SAMPLE_LP.as_bytes())?;
        let gz = encoder.finish()?;

        let bundle = decode(&gz, true)?;
        assert_eq!(bundle.groups.len(), 2);
        assert_eq!(bundle.tracks.len(), 1);
        assert_eq!(bundle.users.len(), 1);

        let vip = bundle
            .groups
            .iter()
            .find(|g| g.name == "vip")
            .ok_or("vip group missing")?;
        assert_eq!(vip.weight, 50);
        assert_eq!(vip.display_name, "VIP+");
        assert_eq!(vip.prefixes[0].value, "&6[VIP.] ");
        assert_eq!(vip.meta.get("chat.color").map(String::as_str), Some("&a"));
        // 2 expanded server contexts + 1 regex node = 3 permission nodes
        assert_eq!(vip.nodes.len(), 3);
        assert_eq!(bundle.users[0].username, "Alex");
        assert_eq!(bundle.users[0].primary_group, "vip");
        Ok(())
    }

    #[test]
    fn oversized_export_file_is_rejected_before_loading()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("huge.json");
        let file = fs::File::create(&path)?;
        file.set_len((MAX_IMPORT_BUNDLE_BYTES as u64) + 1)?;
        let err = read_export(dir.path(), "huge.json");
        assert!(matches!(err, Err(Error::Api { status: 400, .. })));
        Ok(())
    }
}
