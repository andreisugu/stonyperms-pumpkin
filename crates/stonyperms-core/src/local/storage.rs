//! Atomic flat-file storage matching the canonical `stonyperms-gate` JSON layout.
//!
//! Layout (SPEC section 8):
//!
//! ```text
//! <base>/groups.json      map of lowercase group name -> Group
//! <base>/tracks.json      map of lowercase track name -> Track
//! <base>/logs.json        chronological array of LogEntry, capped at 1000
//! <base>/users/<uuid>.json
//! ```
//!
//! Every write serializes the whole document to two-space indented JSON, writes
//! `<path>.tmp`, then renames over the target so readers never observe a partial file.
//! Strings are escaped the way Go's `encoding/json` escapes them (`&`, `<`, `>`,
//! U+2028, U+2029), which keeps the bytes identical to the reference implementation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::local::model::{Affix, Group, Inheritance, LogEntry, Node, Track, User};
use crate::{Error, Result};

/// Maximum number of audit-log records retained in `logs.json`.
pub const MAX_LOG_ENTRIES: usize = 1000;

/// The default group seeded for a new installation.
pub const DEFAULT_GROUP: &str = "default";

/// Every record loaded from a storage directory.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DataBundle {
    /// Users keyed by UUID.
    pub users: BTreeMap<Uuid, User>,
    /// Groups keyed by lowercase name.
    pub groups: BTreeMap<String, Group>,
    /// Tracks keyed by lowercase name.
    pub tracks: BTreeMap<String, Track>,
    /// Audit-log records in chronological order.
    pub logs: Vec<LogEntry>,
}

/// File name Gate and the Java bridge use for `storage_type = "sqlite"`.
pub const DEFAULT_DATABASE_FILE: &str = "stonyperms.db";

/// Table prefix Gate applies to every table when the configuration names none.
pub const DEFAULT_TABLE_PREFIX: &str = "stonyperms_";

/// Multi-entity storage mutation applied as one batch.
///
/// `SqliteStorage` executes every upsert, deletion, and audit log entry inside a single
/// `BEGIN IMMEDIATE ... COMMIT` transaction. `JsonStorage` validates all records up front and
/// writes new/updated files before removing deleted ones so readers never observe missing
/// replacements during renames or `--replace` imports.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BatchChanges {
    /// Users to insert or replace.
    pub save_users: Vec<User>,
    /// User UUIDs to remove.
    pub delete_users: Vec<Uuid>,
    /// Groups to insert or replace.
    pub save_groups: Vec<Group>,
    /// Group names to remove (lowercased).
    pub delete_groups: Vec<String>,
    /// Tracks to insert or replace.
    pub save_tracks: Vec<Track>,
    /// Track names to remove (lowercased).
    pub delete_tracks: Vec<String>,
    /// Audit log entries to append alongside the entity changes.
    pub append_logs: Vec<LogEntry>,
}

impl BatchChanges {
    /// Returns true when the batch contains no mutations or audit entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.save_users.is_empty()
            && self.delete_users.is_empty()
            && self.save_groups.is_empty()
            && self.delete_groups.is_empty()
            && self.save_tracks.is_empty()
            && self.delete_tracks.is_empty()
            && self.append_logs.is_empty()
    }
}

/// The record operations a standalone backend needs from a store.
///
/// [`JsonStorage`] implements the canonical flat-file layout, and `SqliteStorage` implements
/// Gate's relational schema behind the `sqlite` feature. Both produce the same
/// [`DataBundle`] and the same error codes, so
/// [`LocalBackend`](crate::local::backend::LocalBackend) is written once against this trait.
pub trait LocalStorage: std::fmt::Debug {
    /// Seeds the canonical defaults when the store holds no groups yet.
    fn ensure_defaults(&self) -> Result<()>;

    /// Loads every record: users, groups, tracks, and the newest audit entries.
    fn load_all(&self) -> Result<DataBundle>;

    /// Writes one user record together with its parents, nodes, metadata, and affixes.
    fn save_user(&self, user: &User) -> Result<()>;

    /// Deletes one user record and every record that belongs to it.
    fn delete_user(&self, uuid: Uuid) -> Result<()>;

    /// Writes one group together with its parents, nodes, metadata, and affixes.
    fn save_group(&self, group: &Group) -> Result<()>;

    /// Deletes one group and every record that belongs to it.
    fn delete_group(&self, name: &str) -> Result<()>;

    /// Writes one track and its ordered groups.
    fn save_track(&self, track: &Track) -> Result<()>;

    /// Deletes one track and its ordered groups.
    fn delete_track(&self, name: &str) -> Result<()>;

    /// Appends one audit entry.
    fn append_log(&self, entry: &LogEntry) -> Result<()>;

    /// Applies a multi-entity batch atomically where supported (SQLite transaction), or
    /// saves replacements before removing deleted records (JSON files).
    fn apply_batch(&self, changes: &BatchChanges) -> Result<()>;
}

/// Serializes `.tmp` writes across every storage handle in this process.
fn write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Atomic JSON storage rooted at a directory.
#[derive(Clone, Debug)]
pub struct JsonStorage {
    base_dir: PathBuf,
    users_dir: PathBuf,
}

impl JsonStorage {
    /// Opens an existing layout without seeding anything.
    ///
    /// Creates the base and `users` directories when missing, which makes this the
    /// constructor to use for conformance fixtures and for directories owned by another
    /// StonyPerms implementation.
    pub fn open(base_dir: impl Into<PathBuf>) -> Result<Self> {
        let base_dir = base_dir.into();
        let users_dir = base_dir.join("users");
        fs::create_dir_all(&users_dir)
            .map_err(|error| storage_error("create directories", error))?;
        Ok(Self {
            base_dir,
            users_dir,
        })
    }

    /// Opens a storage directory and seeds the canonical defaults when the files are absent.
    ///
    /// Mirrors `storage.NewJSONStorage`: a fresh directory receives the `default` and `admin`
    /// groups, the `ranks` track, and the initial audit-log entry.
    pub fn new(base_dir: impl Into<PathBuf>) -> Result<Self> {
        let storage = Self::open(base_dir)?;
        storage.ensure_defaults()?;
        Ok(storage)
    }

    /// Returns the storage root directory.
    #[must_use]
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Returns the directory holding `users/<uuid>.json` records.
    #[must_use]
    pub fn users_dir(&self) -> &Path {
        &self.users_dir
    }

    /// Returns the path of `groups.json`.
    #[must_use]
    pub fn groups_path(&self) -> PathBuf {
        self.base_dir.join("groups.json")
    }

    /// Returns the path of `tracks.json`.
    #[must_use]
    pub fn tracks_path(&self) -> PathBuf {
        self.base_dir.join("tracks.json")
    }

    /// Returns the path of `logs.json`.
    #[must_use]
    pub fn logs_path(&self) -> PathBuf {
        self.base_dir.join("logs.json")
    }

    /// Returns the path of a `users/<uuid>.json` record.
    #[must_use]
    pub fn user_path(&self, uuid: Uuid) -> PathBuf {
        self.users_dir.join(format!("{uuid}.json"))
    }

    /// Seeds the default groups, track, and log entry when the files do not exist yet.
    pub fn ensure_defaults(&self) -> Result<()> {
        if !self.groups_path().exists() {
            let mut groups = BTreeMap::new();
            let mut default = Group::new(DEFAULT_GROUP, 0);
            default.display_name = "&7Member".to_owned();
            default.nodes = vec![
                node("gate.command.server"),
                node("gate.command.glist"),
                node("gate.command.ping"),
            ];
            default.prefixes = vec![affix(10, "&7[Member] ")];
            groups.insert(default.name.clone(), default);

            let mut admin = Group::new("admin", 100);
            admin.display_name = "&cAdmin".to_owned();
            admin.parents = vec![parent(DEFAULT_GROUP)];
            admin.nodes = vec![node("*"), node("stonyperms.*")];
            admin.prefixes = vec![affix(100, "&c[Admin] ")];
            groups.insert(admin.name.clone(), admin);

            self.write_json(&self.groups_path(), &groups)?;
        }
        if !self.tracks_path().exists() {
            let mut tracks = BTreeMap::new();
            let mut ranks = Track::new("ranks");
            ranks.groups = vec![DEFAULT_GROUP.to_owned(), "admin".to_owned()];
            tracks.insert(ranks.name.clone(), ranks);
            self.write_json(&self.tracks_path(), &tracks)?;
        }
        if !self.logs_path().exists() {
            let logs = vec![LogEntry::new(
                time::OffsetDateTime::now_utc().unix_timestamp(),
                "System",
                "general",
                "system",
                "Initialized StonyPerms storage",
            )];
            self.write_json(&self.logs_path(), &logs)?;
        }
        Ok(())
    }

    /// Loads every record, returning an error for corrupt JSON so it is never overwritten
    /// with empty state.
    ///
    /// Missing files are treated as empty. Group and track map keys win over the embedded
    /// `name`, matching `JSONStorage.LoadAll`, so a document keyed by `vip` always yields
    /// the `vip` group.
    pub fn load_all(&self) -> Result<DataBundle> {
        Ok(DataBundle {
            users: self.load_users()?,
            groups: self.load_groups()?,
            tracks: self.load_tracks()?,
            logs: self.load_logs()?,
        })
    }

    /// Loads `groups.json` keyed by lowercase name.
    pub fn load_groups(&self) -> Result<BTreeMap<String, Group>> {
        let mut groups = BTreeMap::new();
        if let Some(stored) = read_json::<BTreeMap<String, Group>>(&self.groups_path())? {
            for (key, mut group) in stored {
                group.name = key.trim().to_ascii_lowercase();
                groups.insert(group.name.clone(), group);
            }
        }
        Ok(groups)
    }

    /// Loads `tracks.json` keyed by lowercase name.
    pub fn load_tracks(&self) -> Result<BTreeMap<String, Track>> {
        let mut tracks = BTreeMap::new();
        if let Some(stored) = read_json::<BTreeMap<String, Track>>(&self.tracks_path())? {
            for (key, mut track) in stored {
                track.name = key.trim().to_ascii_lowercase();
                tracks.insert(track.name.clone(), track);
            }
        }
        Ok(tracks)
    }

    /// Loads `logs.json` in stored chronological order.
    pub fn load_logs(&self) -> Result<Vec<LogEntry>> {
        Ok(read_json::<Vec<LogEntry>>(&self.logs_path())?.unwrap_or_default())
    }

    /// Loads every `users/<uuid>.json` record, rejecting corrupt JSON files.
    pub fn load_users(&self) -> Result<BTreeMap<Uuid, User>> {
        let mut users = BTreeMap::new();
        let entries = match fs::read_dir(&self.users_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(users),
            Err(error) => return Err(storage_error("read users directory", error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| storage_error("read users directory", error))?;
            let path = entry.path();
            if path.is_dir() || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Some(user) = read_json::<User>(&path)?
                && !user.uuid.is_nil()
            {
                users.insert(user.uuid, user);
            }
        }
        Ok(users)
    }

    /// Loads a single user record, if present.
    pub fn load_user(&self, uuid: Uuid) -> Result<Option<User>> {
        Ok(read_json::<User>(&self.user_path(uuid))?.filter(|user| !user.uuid.is_nil()))
    }

    /// Loads at most `limit` of the newest log entries, or all of them when `limit` is 0.
    pub fn logs(&self, limit: usize) -> Result<Vec<LogEntry>> {
        let logs = self.load_logs()?;
        if limit == 0 || logs.len() <= limit {
            return Ok(logs);
        }
        Ok(logs[logs.len() - limit..].to_vec())
    }

    /// Writes one user record to `users/<uuid>.json`.
    pub fn save_user(&self, user: &User) -> Result<()> {
        if user.uuid.is_nil() {
            return Err(Error::Storage("invalid user for save".to_owned()));
        }
        self.write_json(&self.user_path(user.uuid), user)
    }

    /// Deletes one user record; a missing file is not an error.
    pub fn delete_user(&self, uuid: Uuid) -> Result<()> {
        remove_file(&self.user_path(uuid))
    }

    /// Inserts or replaces one group in `groups.json`, keyed by lowercase name.
    pub fn save_group(&self, group: &Group) -> Result<()> {
        let name = group.name.trim().to_ascii_lowercase();
        if name.is_empty() {
            return Err(Error::Storage("invalid group for save".to_owned()));
        }
        let mut groups = self.load_groups()?;
        let mut stored = group.clone();
        stored.name = name.clone();
        groups.insert(name, stored);
        self.write_json(&self.groups_path(), &groups)
    }

    /// Removes one group from `groups.json`.
    pub fn delete_group(&self, name: &str) -> Result<()> {
        let mut groups = self.load_groups()?;
        groups.remove(&name.trim().to_ascii_lowercase());
        self.write_json(&self.groups_path(), &groups)
    }

    /// Inserts or replaces one track in `tracks.json`, keyed by lowercase name.
    pub fn save_track(&self, track: &Track) -> Result<()> {
        let name = track.name.trim().to_ascii_lowercase();
        if name.is_empty() {
            return Err(Error::Storage("invalid track for save".to_owned()));
        }
        let mut tracks = self.load_tracks()?;
        let mut stored = track.clone();
        stored.name = name.clone();
        tracks.insert(name, stored);
        self.write_json(&self.tracks_path(), &tracks)
    }

    /// Removes one track from `tracks.json`.
    pub fn delete_track(&self, name: &str) -> Result<()> {
        let mut tracks = self.load_tracks()?;
        tracks.remove(&name.trim().to_ascii_lowercase());
        self.write_json(&self.tracks_path(), &tracks)
    }

    /// Appends one audit-log entry and trims `logs.json` to [`MAX_LOG_ENTRIES`].
    pub fn append_log(&self, entry: &LogEntry) -> Result<()> {
        let mut logs = self.load_logs()?;
        logs.push(entry.clone());
        if logs.len() > MAX_LOG_ENTRIES {
            logs.drain(..logs.len() - MAX_LOG_ENTRIES);
        }
        self.write_json(&self.logs_path(), &logs)
    }

    /// Applies a multi-entity batch by validating every upsert up front, writing all new/updated
    /// records before removing deleted ones, and rewriting `groups.json`, `tracks.json`, and
    /// `logs.json` once each.
    pub fn apply_batch(&self, changes: &BatchChanges) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        for user in &changes.save_users {
            if user.uuid.is_nil() {
                return Err(Error::Storage("invalid user for save".to_owned()));
            }
        }
        for group in &changes.save_groups {
            if group.name.trim().is_empty() {
                return Err(Error::Storage("invalid group for save".to_owned()));
            }
        }
        for track in &changes.save_tracks {
            if track.name.trim().is_empty() {
                return Err(Error::Storage("invalid track for save".to_owned()));
            }
        }

        // Write updated/new user records before removing deleted records or updating maps.
        for user in &changes.save_users {
            self.write_json(&self.user_path(user.uuid), user)?;
        }

        if !changes.save_groups.is_empty() || !changes.delete_groups.is_empty() {
            let mut groups = self.load_groups()?;
            for group in &changes.save_groups {
                let name = group.name.trim().to_ascii_lowercase();
                let mut stored = group.clone();
                stored.name.clone_from(&name);
                groups.insert(name, stored);
            }
            for name in &changes.delete_groups {
                groups.remove(&name.trim().to_ascii_lowercase());
            }
            self.write_json(&self.groups_path(), &groups)?;
        }

        if !changes.save_tracks.is_empty() || !changes.delete_tracks.is_empty() {
            let mut tracks = self.load_tracks()?;
            for track in &changes.save_tracks {
                let name = track.name.trim().to_ascii_lowercase();
                let mut stored = track.clone();
                stored.name.clone_from(&name);
                tracks.insert(name, stored);
            }
            for name in &changes.delete_tracks {
                tracks.remove(&name.trim().to_ascii_lowercase());
            }
            self.write_json(&self.tracks_path(), &tracks)?;
        }

        for uuid in &changes.delete_users {
            remove_file(&self.user_path(*uuid))?;
        }

        if !changes.append_logs.is_empty() {
            let mut logs = self.load_logs()?;
            logs.extend(changes.append_logs.iter().cloned());
            if logs.len() > MAX_LOG_ENTRIES {
                logs.drain(..logs.len() - MAX_LOG_ENTRIES);
            }
            self.write_json(&self.logs_path(), &logs)?;
        }
        Ok(())
    }

    /// Serializes `value` with the canonical layout and writes it atomically.
    fn write_json<T: Serialize>(&self, path: &Path, value: &T) -> Result<()> {
        let json = to_canonical_json(value)?;
        let _guard = write_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| storage_error("create directories", error))?;
        }
        let tmp = tmp_path(path);
        fs::write(&tmp, json.as_bytes()).map_err(|error| storage_error("write tmp file", error))?;
        if let Err(error) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(storage_error("rename atomic file", error));
        }
        Ok(())
    }
}

impl LocalStorage for JsonStorage {
    fn ensure_defaults(&self) -> Result<()> {
        JsonStorage::ensure_defaults(self)
    }

    fn load_all(&self) -> Result<DataBundle> {
        JsonStorage::load_all(self)
    }

    fn save_user(&self, user: &User) -> Result<()> {
        JsonStorage::save_user(self, user)
    }

    fn delete_user(&self, uuid: Uuid) -> Result<()> {
        JsonStorage::delete_user(self, uuid)
    }

    fn save_group(&self, group: &Group) -> Result<()> {
        JsonStorage::save_group(self, group)
    }

    fn delete_group(&self, name: &str) -> Result<()> {
        JsonStorage::delete_group(self, name)
    }

    fn save_track(&self, track: &Track) -> Result<()> {
        JsonStorage::save_track(self, track)
    }

    fn delete_track(&self, name: &str) -> Result<()> {
        JsonStorage::delete_track(self, name)
    }

    fn append_log(&self, entry: &LogEntry) -> Result<()> {
        JsonStorage::append_log(self, entry)
    }

    fn apply_batch(&self, changes: &BatchChanges) -> Result<()> {
        JsonStorage::apply_batch(self, changes)
    }
}

/// The store a standalone backend reads and writes.
///
/// [`LocalBackend`](crate::local::backend::LocalBackend) is generic over its store, and
/// `standalone.storage_type` chooses one of these variants at load time. The delegating
/// [`LocalStorage`] implementation keeps the backend identical for both: same engine, same
/// validation, same audit entries, same revision counter.
#[derive(Debug)]
pub enum StandaloneStore {
    /// The canonical JSON directory, this project's own format.
    Json(JsonStorage),
    /// A SQLite database file using Gate's relational schema.
    #[cfg(feature = "sqlite")]
    Sqlite(crate::local::sqlite::SqliteStorage),
}

impl LocalStorage for StandaloneStore {
    fn ensure_defaults(&self) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::ensure_defaults(store),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::ensure_defaults(store),
        }
    }

    fn load_all(&self) -> Result<DataBundle> {
        match self {
            Self::Json(store) => LocalStorage::load_all(store),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::load_all(store),
        }
    }

    fn save_user(&self, user: &User) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::save_user(store, user),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::save_user(store, user),
        }
    }

    fn delete_user(&self, uuid: Uuid) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::delete_user(store, uuid),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::delete_user(store, uuid),
        }
    }

    fn save_group(&self, group: &Group) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::save_group(store, group),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::save_group(store, group),
        }
    }

    fn delete_group(&self, name: &str) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::delete_group(store, name),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::delete_group(store, name),
        }
    }

    fn save_track(&self, track: &Track) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::save_track(store, track),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::save_track(store, track),
        }
    }

    fn delete_track(&self, name: &str) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::delete_track(store, name),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::delete_track(store, name),
        }
    }

    fn append_log(&self, entry: &LogEntry) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::append_log(store, entry),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::append_log(store, entry),
        }
    }

    fn apply_batch(&self, changes: &BatchChanges) -> Result<()> {
        match self {
            Self::Json(store) => LocalStorage::apply_batch(store, changes),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(store) => LocalStorage::apply_batch(store, changes),
        }
    }
}

/// Serializes a record exactly like Go's `json.MarshalIndent(value, "", "  ")`.
///
/// Go escapes `<`, `>`, `&`, U+2028, and U+2029 by default; `serde_json` does not, so the
/// pretty output gets one string-aware escaping pass to stay byte-compatible.
pub fn to_canonical_json<T: Serialize + ?Sized>(value: &T) -> Result<String> {
    let pretty = serde_json::to_string_pretty(value)
        .map_err(|error| Error::Storage(format!("failed to encode json: {error}")))?;
    Ok(escape_like_go(&pretty))
}

/// Applies Go `encoding/json` string escaping to already-serialized JSON text.
fn escape_like_go(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut in_string = false;
    let mut chars = json.chars().peekable();
    while let Some(ch) = chars.next() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        match ch {
            '"' => {
                in_string = false;
                out.push(ch);
            }
            '\\' => match chars.next() {
                Some('b') => out.push_str("\\u0008"),
                Some('f') => out.push_str("\\u000c"),
                Some(escaped) => {
                    out.push('\\');
                    out.push(escaped);
                }
                None => out.push('\\'),
            },
            '&' => out.push_str("\\u0026"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}

fn node(key: &str) -> Node {
    Node {
        key: key.to_owned(),
        value: true,
        ..Node::default()
    }
}

fn parent(group: &str) -> Inheritance {
    Inheritance {
        group: group.to_owned(),
        ..Inheritance::default()
    }
}

fn affix(priority: i32, value: &str) -> Affix {
    Affix {
        priority,
        value: value.to_owned(),
        ..Affix::default()
    }
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    PathBuf::from(tmp)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error("read file", error)),
    };
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(|error| Error::Storage(format!("failed to parse {}: {error}", path.display())))
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(storage_error("delete file", error)),
    }
}

fn storage_error(action: &str, error: std::io::Error) -> Error {
    Error::Storage(format!("failed to {action}: {error}"))
}
