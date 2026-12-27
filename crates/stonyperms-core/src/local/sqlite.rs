//! SQLite storage on Gate's relational schema (`storage_type = "sqlite"`).
//!
//! This is the same database file Gate (`stonyperms-gate/storage/sql.go`) and the Java
//! bridge (`SqlLocalStorage.java`) open: 16 base tables named `schema_meta`, `groups`,
//! `group_*`, `users`, `user_*`, `tracks`, `track_groups`, and `logs`, each behind the same
//! table prefix, with the same columns, keys, and context encoding (`{}` or a compact JSON
//! object keyed by context name). A file written here is meant to be readable by either of
//! them, so nothing in this module invents a table, a column, or a value encoding.
//!
//! Two properties of the layout carry the parity claim:
//!
//! - ordered child records keep their index in a `position` column, so node, parent, affix
//!   and metadata order survives a round trip exactly as the JSON backend preserves it;
//! - `contexts` is `TEXT`, holding `{}` for "applies everywhere" and otherwise the JSON
//!   object Go's `marshalContexts` writes: lowercase/trimmed keys into trimmed values.
//!
//! Writes follow Gate: one transaction per record, children deleted and re-inserted in slice
//! order, and `INSERT ... ON CONFLICT DO UPDATE` for the parent row. Read order is Gate's
//! `ORDER BY ... position ASC`, and `logs` is read newest-first with `LIMIT` and reversed, so
//! the newest [`MAX_LOG_ENTRIES`] arrive chronologically like `GetLogs` returns them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::local::engine::now_unix;
use crate::local::model::{Affix, Group, Inheritance, LogEntry, MetaEntry, Node, Track, User};
use crate::local::storage::{
    BatchChanges, DEFAULT_GROUP, DEFAULT_TABLE_PREFIX, DataBundle, LocalStorage, MAX_LOG_ENTRIES,
};
use crate::{Error, Result};

/// Schema version recorded in `<prefix>schema_meta`, matching Gate's `SchemaVersion`.
pub const SCHEMA_VERSION: i64 = 1;

/// Longest accepted table prefix, matching Gate's `^[a-zA-Z0-9_]{0,32}$`.
const MAX_TABLE_PREFIX_LEN: usize = 32;

/// `kind` column value for a prefix row.
const KIND_PREFIX: &str = "prefix";

/// `kind` column value for a suffix row.
const KIND_SUFFIX: &str = "suffix";

/// Value of `PRAGMA temp_store` that keeps temporary tables in memory.
const TEMP_STORE_MEMORY: i64 = 2;

/// Gate's relational schema over one SQLite database file.
///
/// Construct with [`SqliteStorage::open`] (default `stonyperms_` prefix) or
/// [`SqliteStorage::with_prefix`], then hand it to
/// [`LocalBackend`](crate::local::backend::LocalBackend) through the [`LocalStorage`] trait.
/// Opening creates the directory, applies the schema, records the schema version, and sets
/// the four PRAGMAs below; [`LocalStorage::ensure_defaults`] seeds the canonical rows.
#[derive(Debug)]
pub struct SqliteStorage {
    connection: Mutex<Connection>,
    path: PathBuf,
    table_prefix: String,
}

impl SqliteStorage {
    /// Opens a database file with Gate's default table prefix.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        Self::with_prefix(path, DEFAULT_TABLE_PREFIX)
    }

    /// Opens a database file with an explicit table prefix.
    ///
    /// The prefix is validated before the file is touched, so a mistyped prefix cannot
    /// produce a second, differently named schema. The schema is applied with
    /// `CREATE TABLE IF NOT EXISTS`, which makes this safe to call against a file Gate
    /// already created.
    pub fn with_prefix(path: impl Into<PathBuf>, table_prefix: &str) -> Result<Self> {
        let path = path.into();
        let table_prefix = validate_table_prefix(table_prefix)?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                Error::Storage(format!("failed to create {}: {error}", parent.display()))
            })?;
        }
        let connection = Connection::open(&path)
            .map_err(|error| storage_error(&format!("open {}", path.display()), error))?;
        let storage = Self {
            connection: Mutex::new(connection),
            path,
            table_prefix,
        };
        if let Err(error) = storage.apply_pragmas() {
            // Converting a WAL file to the rollback journal works where SQLite has `mmap`,
            // which is every native host, so this path is only reached in the WASI guest.
            // There the failure arrives as SQLite's opaque "unable to open database file"
            // and reads like a permissions problem, so name the real cause.
            if Self::is_wal_file(storage.path()) {
                return Err(Error::Storage(format!(
                    "{} is in WAL journal mode, and a WASI component cannot open a WAL \
                     database: SQLite reaches its -shm index through mmap, which a guest \
                     does not have. Convert the file first with `PRAGMA \
                     journal_mode=DELETE` (a sqlite3 client, or Gate's SQL backend before \
                     it is switched over), then restart. SQLite reported: {error}",
                    storage.path().display()
                )));
            }
            return Err(error);
        }
        storage.apply_schema()?;
        storage.check_schema_version()?;
        storage.record_schema_version()?;
        Ok(storage)
    }

    /// Reports whether a database file was last written in WAL mode.
    ///
    /// SQLite records the journal mode in header bytes 18 and 19: 1 is the rollback
    /// journal, 2 is WAL. A WAL file cannot be opened in a WASI guest at all, because
    /// `sqlite3_open` reaches the `-shm` index through `mmap` and the guest has none. This
    /// was reached in practice: a database written by Gate's Go backend is left in WAL mode
    /// by default, and pointing this plugin at it produced the misleading
    /// `unable to open database file` from the first pragma. Native hosts convert such a
    /// file happily, so this only ever explains a failure — it never refuses one.
    fn is_wal_file(path: &Path) -> bool {
        use std::io::Read;

        // A missing file is the ordinary first-run case, and a short or unreadable header
        // is not worth failing over: SQLite diagnoses those precisely enough on open.
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let mut header = [0_u8; 20];
        if file.read_exact(&mut header).is_err() {
            return false;
        }
        header[18] == 2 || header[19] == 2
    }

    /// Returns the database file this store reads and writes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the table prefix every statement uses.
    #[must_use]
    pub fn table_prefix(&self) -> &str {
        &self.table_prefix
    }

    /// Returns the full name of a schema table, for example `stonyperms_groups`.
    #[must_use]
    pub fn table_name(&self, name: &str) -> String {
        format!("{}{name}", self.table_prefix)
    }

    /// Applies the PRAGMAs this component needs to run inside a WASI guest.
    ///
    /// `journal_mode=DELETE` is not a preference: WAL keeps its write-ahead index in a
    /// `-shm` file that is reached through `mmap`, and a WASI guest has no `mmap`, so WAL
    /// cannot work at all. The rollback journal is a plain file and does.
    /// `locking_mode=NORMAL` (rather than `EXCLUSIVE`) keeps SQLite's per-statement lock
    /// protocol, so a second connection in the same process — a test harness, or a later
    /// reopen — still opens the database.
    ///
    /// In a WASI guest the `fcntl` locks `NORMAL` relies on are no-ops that report success
    /// (wasi-libc cannot hand a lock to another process because there are none). That is
    /// safe only because the plugin is one instance in one process and holds the single
    /// connection this store owns: nothing else can observe a half-written transaction
    /// through this process, and a *different* process writing concurrently is exactly the
    /// configuration this mode does not support.
    ///
    /// `temp_store=MEMORY` keeps sorter and temporary tables off the filesystem, which a
    /// read-only or preopen-limited guest may not have; `foreign_keys=ON` makes the
    /// declared `ON DELETE CASCADE` constraints real, matching Gate.
    fn apply_pragmas(&self) -> Result<()> {
        let connection = self.connection();
        // Every pragma is read back rather than assumed: `libsqlite3-sys` builds SQLite with
        // `SQLITE_DEFAULT_FOREIGN_KEYS=1` and `SQLITE_TEMP_STORE=2`, so in this artifact all
        // four values already coincide with the defaults and only a read-back shows that the
        // pragma was accepted. Other builds default differently, and Gate sets them too.
        let journal_mode = pragma_text(&connection, "journal_mode", "DELETE")?;
        if !journal_mode.eq_ignore_ascii_case("delete") {
            return Err(Error::Storage(format!(
                "failed to set journal_mode: SQLite kept '{journal_mode}', and this store \
                 cannot use WAL"
            )));
        }
        let locking_mode = pragma_text(&connection, "locking_mode", "NORMAL")?;
        if !locking_mode.eq_ignore_ascii_case("normal") {
            return Err(Error::Storage(format!(
                "failed to set locking_mode: SQLite kept '{locking_mode}'"
            )));
        }
        pragma_set(&connection, "temp_store", "MEMORY")?;
        let temp_store = pragma_read_int(&connection, "temp_store")?;
        if temp_store != TEMP_STORE_MEMORY {
            return Err(Error::Storage(format!(
                "failed to set temp_store: SQLite kept {temp_store}"
            )));
        }
        pragma_set(&connection, "foreign_keys", "ON")?;
        let foreign_keys = pragma_read_int(&connection, "foreign_keys")?;
        if foreign_keys != 1 {
            return Err(Error::Storage(
                "failed to set foreign_keys: SQLite kept it off".to_owned(),
            ));
        }
        Ok(())
    }

    /// Applies Gate's 20 `CREATE TABLE` / `CREATE INDEX` statements.
    fn apply_schema(&self) -> Result<()> {
        let connection = self.connection();
        for statement in ddl_statements(&self.table_prefix) {
            connection
                .execute_batch(&statement)
                .map_err(|error| storage_error("apply schema DDL", error))?;
        }
        Ok(())
    }

    /// Fails loudly when `<prefix>schema_meta` records a version newer than this build supports.
    fn check_schema_version(&self) -> Result<()> {
        let sql = format!(
            "SELECT MAX(version) FROM {}",
            self.table_name("schema_meta")
        );
        let connection = self.connection();
        let version: Option<i64> = connection
            .query_row(&sql, [], |row| row.get(0))
            .map_err(|error| storage_error("read schema version", error))?;
        if let Some(version) = version
            && version > SCHEMA_VERSION
        {
            return Err(Error::Storage(format!(
                "unsupported schema version {version} in {} (this build supports up to {SCHEMA_VERSION})",
                self.path.display()
            )));
        }
        Ok(())
    }

    /// Records schema version 1 in `<prefix>schema_meta`, like `initSchemaAndSeed`.
    fn record_schema_version(&self) -> Result<()> {
        let sql = format!(
            "INSERT INTO {} (version, applied_at) VALUES (?, ?) ON CONFLICT(version) DO NOTHING",
            self.table_name("schema_meta")
        );
        let connection = self.connection();
        connection
            .execute(&sql, params![SCHEMA_VERSION, now_unix()])
            .map_err(|error| storage_error("record schema version", error))?;
        Ok(())
    }

    /// Takes the connection guard, recovering from a poisoned writer.
    fn connection(&self) -> MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs one read on `connection` and collects every row, naming the read that failed.
    fn collect_on<T, F>(connection: &Connection, sql: &str, action: &str, map: F) -> Result<Vec<T>>
    where
        F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        let mut statement = connection
            .prepare(sql)
            .map_err(|error| storage_error(action, error))?;
        let rows = statement
            .query_map([], map)
            .map_err(|error| storage_error(action, error))?;
        rows.collect::<rusqlite::Result<Vec<T>>>()
            .map_err(|error| storage_error(action, error))
    }

    /// Loads `<prefix>groups` and every child table into groups keyed by lowercase name.
    fn load_groups_on(&self, connection: &Connection) -> Result<BTreeMap<String, Group>> {
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT name, display_name, weight FROM {} ORDER BY name ASC",
                self.table_name("groups")
            ),
            "read groups",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i32>(2)?,
                ))
            },
        )?;
        for (name, display_name, weight) in rows {
            let name = normalize_key(&name);
            let mut group = Group::new(&name, weight);
            group.display_name = display_name;
            groups.insert(name, group);
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT group_name, perm_key, value, expiry, contexts FROM {} \
                 ORDER BY group_name ASC, position ASC",
                self.table_name("group_nodes")
            ),
            "read group nodes",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Node {
                        key: row.get(1)?,
                        value: row.get(2)?,
                        expiry: row.get(3)?,
                        contexts: decode_contexts(row.get::<_, String>(4)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, node) in rows {
            if let Some(group) = groups.get_mut(&normalize_key(&owner)) {
                group.nodes.push(node);
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT group_name, parent_group, expiry, contexts FROM {} \
                 ORDER BY group_name ASC, position ASC",
                self.table_name("group_parents")
            ),
            "read group parents",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Inheritance {
                        group: normalize_key(&row.get::<_, String>(1)?),
                        expiry: row.get(2)?,
                        contexts: decode_contexts(row.get::<_, String>(3)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, parent) in rows {
            if let Some(group) = groups.get_mut(&normalize_key(&owner)) {
                group.parents.push(parent);
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT group_name, kind, priority, value, expiry, contexts FROM {} \
                 ORDER BY group_name ASC, kind ASC, position ASC",
                self.table_name("group_affixes")
            ),
            "read group affixes",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    Affix {
                        priority: row.get(2)?,
                        value: row.get(3)?,
                        expiry: row.get(4)?,
                        contexts: decode_contexts(row.get::<_, String>(5)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, kind, affix) in rows {
            if let Some(group) = groups.get_mut(&normalize_key(&owner)) {
                if kind.eq_ignore_ascii_case(KIND_SUFFIX) {
                    group.suffixes.push(affix);
                } else {
                    group.prefixes.push(affix);
                }
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT group_name, meta_key, meta_value FROM {}",
                self.table_name("group_meta")
            ),
            "read group metadata",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        for (owner, key, value) in rows {
            if let Some(group) = groups.get_mut(&normalize_key(&owner)) {
                group.meta.insert(key, value);
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT group_name, meta_key, meta_value, priority, expiry, contexts FROM {} \
                 ORDER BY group_name ASC, position ASC",
                self.table_name("group_meta_entries")
            ),
            "read group metadata entries",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    MetaEntry {
                        key: row.get(1)?,
                        value: row.get(2)?,
                        priority: row.get(3)?,
                        expiry: row.get(4)?,
                        contexts: decode_contexts(row.get::<_, String>(5)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, entry) in rows {
            if let Some(group) = groups.get_mut(&normalize_key(&owner)) {
                group.meta_entries.push(entry);
            }
        }
        Ok(groups)
    }

    /// Loads `<prefix>tracks` with their ordered groups.
    fn load_tracks_on(&self, connection: &Connection) -> Result<BTreeMap<String, Track>> {
        let mut tracks: BTreeMap<String, Track> = BTreeMap::new();
        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT name FROM {} ORDER BY name ASC",
                self.table_name("tracks")
            ),
            "read tracks",
            |row| row.get::<_, String>(0),
        )?;
        for name in rows {
            let name = normalize_key(&name);
            tracks.insert(name.clone(), Track::new(name));
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT track_name, group_name FROM {} ORDER BY track_name ASC, position ASC",
                self.table_name("track_groups")
            ),
            "read track groups",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        for (owner, group) in rows {
            if let Some(track) = tracks.get_mut(&normalize_key(&owner)) {
                track.groups.push(normalize_key(&group));
            }
        }
        Ok(tracks)
    }

    /// Loads `<prefix>users` and every child table into users keyed by UUID.
    fn load_users_on(&self, connection: &Connection) -> Result<BTreeMap<Uuid, User>> {
        let mut users: BTreeMap<Uuid, User> = BTreeMap::new();
        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT uuid, username, primary_group FROM {}",
                self.table_name("users")
            ),
            "read users",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        for (raw, username, primary) in rows {
            let Ok(uuid) = Uuid::parse_str(raw.trim()) else {
                continue;
            };
            let mut user = User::new(uuid, username);
            let primary = normalize_key(&primary);
            if !primary.is_empty() {
                user.primary_group = primary;
            }
            users.insert(uuid, user);
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT user_uuid, perm_key, value, expiry, contexts FROM {} \
                 ORDER BY user_uuid ASC, position ASC",
                self.table_name("user_nodes")
            ),
            "read user nodes",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Node {
                        key: row.get(1)?,
                        value: row.get(2)?,
                        expiry: row.get(3)?,
                        contexts: decode_contexts(row.get::<_, String>(4)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, node) in rows {
            if let Some(user) = user_mut(&mut users, &owner) {
                user.nodes.push(node);
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT user_uuid, parent_group, expiry, contexts FROM {} \
                 ORDER BY user_uuid ASC, position ASC",
                self.table_name("user_parents")
            ),
            "read user parents",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Inheritance {
                        group: normalize_key(&row.get::<_, String>(1)?),
                        expiry: row.get(2)?,
                        contexts: decode_contexts(row.get::<_, String>(3)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, parent) in rows {
            if let Some(user) = user_mut(&mut users, &owner) {
                user.parents.push(parent);
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT user_uuid, kind, priority, value, expiry, contexts FROM {} \
                 ORDER BY user_uuid ASC, kind ASC, position ASC",
                self.table_name("user_affixes")
            ),
            "read user affixes",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    Affix {
                        priority: row.get(2)?,
                        value: row.get(3)?,
                        expiry: row.get(4)?,
                        contexts: decode_contexts(row.get::<_, String>(5)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, kind, affix) in rows {
            if let Some(user) = user_mut(&mut users, &owner) {
                if kind.eq_ignore_ascii_case(KIND_SUFFIX) {
                    user.suffixes.push(affix);
                } else {
                    user.prefixes.push(affix);
                }
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT user_uuid, meta_key, meta_value FROM {}",
                self.table_name("user_meta")
            ),
            "read user metadata",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?;
        for (owner, key, value) in rows {
            if let Some(user) = user_mut(&mut users, &owner) {
                user.meta.insert(key, value);
            }
        }

        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT user_uuid, meta_key, meta_value, priority, expiry, contexts FROM {} \
                 ORDER BY user_uuid ASC, position ASC",
                self.table_name("user_meta_entries")
            ),
            "read user metadata entries",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    MetaEntry {
                        key: row.get(1)?,
                        value: row.get(2)?,
                        priority: row.get(3)?,
                        expiry: row.get(4)?,
                        contexts: decode_contexts(row.get::<_, String>(5)?.as_str()),
                    },
                ))
            },
        )?;
        for (owner, entry) in rows {
            if let Some(user) = user_mut(&mut users, &owner) {
                user.meta_entries.push(entry);
            }
        }
        Ok(users)
    }

    /// Loads the newest [`MAX_LOG_ENTRIES`] audit rows in chronological order.
    ///
    /// The table keeps every row: like Gate, this store only bounds what it *reads*, so the
    /// audit trail on disk stays complete.
    fn load_logs_on(&self, connection: &Connection) -> Result<Vec<LogEntry>> {
        let rows = Self::collect_on(
            connection,
            &format!(
                "SELECT timestamp, actor, target_type, target, action FROM {} \
                 ORDER BY id DESC LIMIT {MAX_LOG_ENTRIES}",
                self.table_name("logs")
            ),
            "read logs",
            |row| {
                Ok(LogEntry {
                    timestamp: row.get(0)?,
                    actor: row.get(1)?,
                    target_type: row.get(2)?,
                    target: row.get(3)?,
                    action: row.get(4)?,
                })
            },
        )?;
        let mut logs = rows;
        logs.reverse();
        Ok(logs)
    }

    /// Writes one user row and replaces every child row in the same transaction.
    fn write_user(&self, transaction: &Transaction<'_>, user: &User) -> Result<()> {
        let uuid = user.uuid.to_string();
        let normalized_primary = normalize_key(&user.primary_group);
        let primary = if normalized_primary.is_empty() {
            DEFAULT_GROUP
        } else {
            normalized_primary.as_str()
        };
        transaction
            .execute(
                &format!(
                    "INSERT INTO {} (uuid, username, primary_group) VALUES (?, ?, ?) \
                     ON CONFLICT(uuid) DO UPDATE SET username = excluded.username, \
                     primary_group = excluded.primary_group",
                    self.table_name("users")
                ),
                params![uuid, user.username, primary],
            )
            .map_err(|error| storage_error("write user", error))?;
        for table in [
            "user_nodes",
            "user_parents",
            "user_affixes",
            "user_meta",
            "user_meta_entries",
        ] {
            transaction
                .execute(
                    &format!("DELETE FROM {} WHERE user_uuid = ?", self.table_name(table)),
                    params![uuid],
                )
                .map_err(|error| storage_error("clear user children", error))?;
        }
        self.write_nodes(transaction, "user_nodes", "user_uuid", &uuid, &user.nodes)?;
        self.write_parents(
            transaction,
            "user_parents",
            "user_uuid",
            &uuid,
            &user.parents,
        )?;
        self.write_affixes(
            transaction,
            "user_affixes",
            "user_uuid",
            &uuid,
            &user.prefixes,
            &user.suffixes,
        )?;
        self.write_meta(transaction, "user_meta", "user_uuid", &uuid, &user.meta)?;
        self.write_meta_entries(
            transaction,
            "user_meta_entries",
            "user_uuid",
            &uuid,
            &user.meta_entries,
        )
    }

    /// Writes one group row and replaces every child row in the same transaction.
    fn write_group(&self, transaction: &Transaction<'_>, group: &Group) -> Result<()> {
        let name = normalize_key(&group.name);
        if name.is_empty() {
            return Err(Error::Storage("invalid group for save".to_owned()));
        }
        transaction
            .execute(
                &format!(
                    "INSERT INTO {} (name, display_name, weight) VALUES (?, ?, ?) \
                     ON CONFLICT(name) DO UPDATE SET display_name = excluded.display_name, \
                     weight = excluded.weight",
                    self.table_name("groups")
                ),
                params![name, group.display_name, group.weight],
            )
            .map_err(|error| storage_error("write group", error))?;
        for table in [
            "group_nodes",
            "group_parents",
            "group_affixes",
            "group_meta",
            "group_meta_entries",
        ] {
            transaction
                .execute(
                    &format!(
                        "DELETE FROM {} WHERE group_name = ?",
                        self.table_name(table)
                    ),
                    params![name],
                )
                .map_err(|error| storage_error("clear group children", error))?;
        }
        self.write_nodes(
            transaction,
            "group_nodes",
            "group_name",
            &name,
            &group.nodes,
        )?;
        self.write_parents(
            transaction,
            "group_parents",
            "group_name",
            &name,
            &group.parents,
        )?;
        self.write_affixes(
            transaction,
            "group_affixes",
            "group_name",
            &name,
            &group.prefixes,
            &group.suffixes,
        )?;
        self.write_meta(transaction, "group_meta", "group_name", &name, &group.meta)?;
        self.write_meta_entries(
            transaction,
            "group_meta_entries",
            "group_name",
            &name,
            &group.meta_entries,
        )
    }

    /// Writes one track row and replaces its ordered group list.
    fn write_track(&self, transaction: &Transaction<'_>, track: &Track) -> Result<()> {
        let name = normalize_key(&track.name);
        if name.is_empty() {
            return Err(Error::Storage("invalid track for save".to_owned()));
        }
        transaction
            .execute(
                &format!(
                    "INSERT INTO {} (name) VALUES (?) ON CONFLICT(name) DO NOTHING",
                    self.table_name("tracks")
                ),
                params![name],
            )
            .map_err(|error| storage_error("write track", error))?;
        transaction
            .execute(
                &format!(
                    "DELETE FROM {} WHERE track_name = ?",
                    self.table_name("track_groups")
                ),
                params![name],
            )
            .map_err(|error| storage_error("clear track groups", error))?;
        for (position, group) in track.groups.iter().enumerate() {
            transaction
                .execute(
                    &format!(
                        "INSERT INTO {} (track_name, position, group_name) VALUES (?, ?, ?)",
                        self.table_name("track_groups")
                    ),
                    params![name, position as i64, normalize_key(group)],
                )
                .map_err(|error| storage_error("write track group", error))?;
        }
        Ok(())
    }

    /// Inserts a node list, numbering `position` from zero in slice order.
    fn write_nodes(
        &self,
        transaction: &Transaction<'_>,
        table: &str,
        owner_column: &str,
        owner: &str,
        nodes: &[Node],
    ) -> Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "INSERT INTO {} ({owner_column}, position, perm_key, value, expiry, contexts) \
             VALUES (?, ?, ?, ?, ?, ?)",
            self.table_name(table)
        );
        for (position, node) in nodes.iter().enumerate() {
            transaction
                .execute(
                    &sql,
                    params![
                        owner,
                        position as i64,
                        node.key,
                        node.value,
                        node.expiry,
                        encode_contexts(&node.contexts),
                    ],
                )
                .map_err(|error| storage_error("write node", error))?;
        }
        Ok(())
    }

    /// Inserts a parent list, numbering `position` from zero in slice order.
    fn write_parents(
        &self,
        transaction: &Transaction<'_>,
        table: &str,
        owner_column: &str,
        owner: &str,
        parents: &[Inheritance],
    ) -> Result<()> {
        if parents.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "INSERT INTO {} ({owner_column}, position, parent_group, expiry, contexts) \
             VALUES (?, ?, ?, ?, ?)",
            self.table_name(table)
        );
        for (position, parent) in parents.iter().enumerate() {
            transaction
                .execute(
                    &sql,
                    params![
                        owner,
                        position as i64,
                        normalize_key(&parent.group),
                        parent.expiry,
                        encode_contexts(&parent.contexts),
                    ],
                )
                .map_err(|error| storage_error("write parent", error))?;
        }
        Ok(())
    }

    /// Inserts prefixes and suffixes, numbering each list from zero in slice order.
    fn write_affixes(
        &self,
        transaction: &Transaction<'_>,
        table: &str,
        owner_column: &str,
        owner: &str,
        prefixes: &[Affix],
        suffixes: &[Affix],
    ) -> Result<()> {
        if prefixes.is_empty() && suffixes.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "INSERT INTO {} ({owner_column}, kind, position, priority, value, expiry, contexts) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            self.table_name(table)
        );
        for (kind, affixes) in [(KIND_PREFIX, prefixes), (KIND_SUFFIX, suffixes)] {
            for (position, affix) in affixes.iter().enumerate() {
                transaction
                    .execute(
                        &sql,
                        params![
                            owner,
                            kind,
                            position as i64,
                            affix.priority,
                            affix.value,
                            affix.expiry,
                            encode_contexts(&affix.contexts),
                        ],
                    )
                    .map_err(|error| storage_error("write affix", error))?;
            }
        }
        Ok(())
    }

    /// Inserts the static metadata map, in ascending key order like Gate.
    fn write_meta(
        &self,
        transaction: &Transaction<'_>,
        table: &str,
        owner_column: &str,
        owner: &str,
        meta: &BTreeMap<String, String>,
    ) -> Result<()> {
        if meta.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "INSERT INTO {} ({owner_column}, meta_key, meta_value) VALUES (?, ?, ?)",
            self.table_name(table)
        );
        for (key, value) in meta {
            transaction
                .execute(&sql, params![owner, key, value])
                .map_err(|error| storage_error("write metadata", error))?;
        }
        Ok(())
    }

    /// Inserts contextual metadata entries, numbering `position` from zero in slice order.
    fn write_meta_entries(
        &self,
        transaction: &Transaction<'_>,
        table: &str,
        owner_column: &str,
        owner: &str,
        entries: &[MetaEntry],
    ) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "INSERT INTO {} ({owner_column}, position, meta_key, meta_value, priority, expiry, \
             contexts) VALUES (?, ?, ?, ?, ?, ?, ?)",
            self.table_name(table)
        );
        for (position, entry) in entries.iter().enumerate() {
            transaction
                .execute(
                    &sql,
                    params![
                        owner,
                        position as i64,
                        entry.key,
                        entry.value,
                        entry.priority,
                        entry.expiry,
                        encode_contexts(&entry.contexts),
                    ],
                )
                .map_err(|error| storage_error("write metadata entry", error))?;
        }
        Ok(())
    }

    /// Deletes every child row of one owner.
    fn delete_children(
        &self,
        transaction: &Transaction<'_>,
        tables: &[&str],
        owner_column: &str,
        owner: &str,
    ) -> Result<()> {
        for table in tables {
            transaction
                .execute(
                    &format!(
                        "DELETE FROM {} WHERE {owner_column} = ?",
                        self.table_name(table)
                    ),
                    params![owner],
                )
                .map_err(|error| storage_error("delete child rows", error))?;
        }
        Ok(())
    }

    /// Runs `body` inside one `BEGIN IMMEDIATE ... COMMIT` write transaction.
    fn in_transaction<F>(&self, action: &str, body: F) -> Result<()>
    where
        F: FnOnce(&Transaction<'_>) -> Result<()>,
    {
        let mut connection = self.connection();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| storage_error(action, error))?;
        body(&transaction)?;
        transaction
            .commit()
            .map_err(|error| storage_error(action, error))
    }

    /// Inserts one audit log row inside an existing transaction.
    fn insert_log(&self, transaction: &Transaction<'_>, entry: &LogEntry) -> Result<()> {
        transaction
            .execute(
                &format!(
                    "INSERT INTO {} (timestamp, actor, target_type, target, action) \
                     VALUES (?, ?, ?, ?, ?)",
                    self.table_name("logs")
                ),
                params![
                    entry.timestamp,
                    entry.actor,
                    entry.target_type,
                    entry.target,
                    entry.action
                ],
            )
            .map_err(|error| storage_error("append log", error))?;
        Ok(())
    }
}

impl LocalStorage for SqliteStorage {
    fn ensure_defaults(&self) -> Result<()> {
        let connection = self.connection();
        let groups: i64 = connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {}", self.table_name("groups")),
                [],
                |row| row.get(0),
            )
            .map_err(|error| storage_error("count groups", error))?;
        if groups != 0 {
            return Ok(());
        }
        drop(connection);
        self.in_transaction("seed defaults", |transaction| {
            let mut default = Group::new(DEFAULT_GROUP, 0);
            default.display_name = "&7Member".to_owned();
            default.nodes = vec![
                granted("gate.command.server"),
                granted("gate.command.glist"),
                granted("gate.command.ping"),
            ];
            default.prefixes = vec![affix(10, "&7[Member] ")];
            self.write_group(transaction, &default)?;

            let mut admin = Group::new("admin", 100);
            admin.display_name = "&cAdmin".to_owned();
            admin.parents = vec![parent(DEFAULT_GROUP)];
            admin.nodes = vec![granted("*"), granted("stonyperms.*")];
            admin.prefixes = vec![affix(100, "&c[Admin] ")];
            self.write_group(transaction, &admin)?;

            let tracks: i64 = transaction
                .query_row(
                    &format!("SELECT COUNT(*) FROM {}", self.table_name("tracks")),
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| storage_error("count tracks", error))?;
            if tracks == 0 {
                let mut ranks = Track::new("ranks");
                ranks.groups = vec![DEFAULT_GROUP.to_owned(), "admin".to_owned()];
                self.write_track(transaction, &ranks)?;
            }

            let logs: i64 = transaction
                .query_row(
                    &format!("SELECT COUNT(*) FROM {}", self.table_name("logs")),
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| storage_error("count logs", error))?;
            if logs == 0 {
                transaction
                    .execute(
                        &format!(
                            "INSERT INTO {} (timestamp, actor, target_type, target, action) \
                             VALUES (?, ?, ?, ?, ?)",
                            self.table_name("logs")
                        ),
                        params![
                            now_unix(),
                            "System",
                            "general",
                            "system",
                            "Initialized StonyPerms storage"
                        ],
                    )
                    .map_err(|error| storage_error("seed log", error))?;
            }
            Ok(())
        })
    }

    fn load_all(&self) -> Result<DataBundle> {
        let mut connection = self.connection();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(|error| storage_error("begin read transaction", error))?;
        let bundle = DataBundle {
            users: self.load_users_on(&transaction)?,
            groups: self.load_groups_on(&transaction)?,
            tracks: self.load_tracks_on(&transaction)?,
            logs: self.load_logs_on(&transaction)?,
        };
        transaction
            .commit()
            .map_err(|error| storage_error("commit read transaction", error))?;
        Ok(bundle)
    }

    fn save_user(&self, user: &User) -> Result<()> {
        if user.uuid.is_nil() {
            return Err(Error::Storage("invalid user for save".to_owned()));
        }
        self.in_transaction("write user", |transaction| {
            self.write_user(transaction, user)
        })
    }

    fn delete_user(&self, uuid: Uuid) -> Result<()> {
        if uuid.is_nil() {
            return Err(Error::Storage("invalid user for delete".to_owned()));
        }
        let id = uuid.to_string();
        self.in_transaction("delete user", |transaction| {
            self.delete_children(
                transaction,
                &[
                    "user_nodes",
                    "user_parents",
                    "user_affixes",
                    "user_meta",
                    "user_meta_entries",
                ],
                "user_uuid",
                &id,
            )?;
            transaction
                .execute(
                    &format!("DELETE FROM {} WHERE uuid = ?", self.table_name("users")),
                    params![id],
                )
                .map_err(|error| storage_error("delete user", error))?;
            Ok(())
        })
    }

    fn save_group(&self, group: &Group) -> Result<()> {
        self.in_transaction("write group", |transaction| {
            self.write_group(transaction, group)
        })
    }

    fn delete_group(&self, name: &str) -> Result<()> {
        let name = normalize_key(name);
        self.in_transaction("delete group", |transaction| {
            self.delete_children(
                transaction,
                &[
                    "group_nodes",
                    "group_parents",
                    "group_affixes",
                    "group_meta",
                    "group_meta_entries",
                ],
                "group_name",
                &name,
            )?;
            transaction
                .execute(
                    &format!("DELETE FROM {} WHERE name = ?", self.table_name("groups")),
                    params![name],
                )
                .map_err(|error| storage_error("delete group", error))?;
            Ok(())
        })
    }

    fn save_track(&self, track: &Track) -> Result<()> {
        self.in_transaction("write track", |transaction| {
            self.write_track(transaction, track)
        })
    }

    fn delete_track(&self, name: &str) -> Result<()> {
        let name = normalize_key(name);
        self.in_transaction("delete track", |transaction| {
            transaction
                .execute(
                    &format!(
                        "DELETE FROM {} WHERE track_name = ?",
                        self.table_name("track_groups")
                    ),
                    params![name],
                )
                .map_err(|error| storage_error("delete track groups", error))?;
            transaction
                .execute(
                    &format!("DELETE FROM {} WHERE name = ?", self.table_name("tracks")),
                    params![name],
                )
                .map_err(|error| storage_error("delete track", error))?;
            Ok(())
        })
    }

    fn append_log(&self, entry: &LogEntry) -> Result<()> {
        let connection = self.connection();
        connection
            .execute(
                &format!(
                    "INSERT INTO {} (timestamp, actor, target_type, target, action) \
                     VALUES (?, ?, ?, ?, ?)",
                    self.table_name("logs")
                ),
                params![
                    entry.timestamp,
                    entry.actor,
                    entry.target_type,
                    entry.target,
                    entry.action
                ],
            )
            .map_err(|error| storage_error("append log", error))?;
        Ok(())
    }

    fn apply_batch(&self, changes: &BatchChanges) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        for user in &changes.save_users {
            if user.uuid.is_nil() {
                return Err(Error::Storage("invalid user for save".to_owned()));
            }
        }
        for uuid in &changes.delete_users {
            if uuid.is_nil() {
                return Err(Error::Storage("invalid user for delete".to_owned()));
            }
        }
        self.in_transaction("apply batch", |transaction| {
            for group in &changes.save_groups {
                self.write_group(transaction, group)?;
            }
            for track in &changes.save_tracks {
                self.write_track(transaction, track)?;
            }
            for user in &changes.save_users {
                self.write_user(transaction, user)?;
            }
            for name in &changes.delete_groups {
                let name = normalize_key(name);
                self.delete_children(
                    transaction,
                    &[
                        "group_nodes",
                        "group_parents",
                        "group_affixes",
                        "group_meta",
                        "group_meta_entries",
                    ],
                    "group_name",
                    &name,
                )?;
                transaction
                    .execute(
                        &format!("DELETE FROM {} WHERE name = ?", self.table_name("groups")),
                        params![name],
                    )
                    .map_err(|error| storage_error("delete group", error))?;
            }
            for name in &changes.delete_tracks {
                let name = normalize_key(name);
                transaction
                    .execute(
                        &format!(
                            "DELETE FROM {} WHERE track_name = ?",
                            self.table_name("track_groups")
                        ),
                        params![name],
                    )
                    .map_err(|error| storage_error("delete track groups", error))?;
                transaction
                    .execute(
                        &format!("DELETE FROM {} WHERE name = ?", self.table_name("tracks")),
                        params![name],
                    )
                    .map_err(|error| storage_error("delete track", error))?;
            }
            for uuid in &changes.delete_users {
                let id = uuid.to_string();
                self.delete_children(
                    transaction,
                    &[
                        "user_nodes",
                        "user_parents",
                        "user_affixes",
                        "user_meta",
                        "user_meta_entries",
                    ],
                    "user_uuid",
                    &id,
                )?;
                transaction
                    .execute(
                        &format!("DELETE FROM {} WHERE uuid = ?", self.table_name("users")),
                        params![id],
                    )
                    .map_err(|error| storage_error("delete user", error))?;
            }
            for entry in &changes.append_logs {
                self.insert_log(transaction, entry)?;
            }
            Ok(())
        })
    }
}

/// Returns the seeded node granting `key` permanently and globally.
fn granted(key: &str) -> Node {
    Node {
        key: key.to_owned(),
        value: true,
        ..Node::default()
    }
}

/// Returns the seeded permanent, global parent link to `group`.
fn parent(group: &str) -> Inheritance {
    Inheritance {
        group: group.to_owned(),
        ..Inheritance::default()
    }
}

/// Returns the seeded permanent, global affix at `priority`.
fn affix(priority: i32, value: &str) -> Affix {
    Affix {
        priority,
        value: value.to_owned(),
        ..Affix::default()
    }
}

/// Looks up the user a child row belongs to, ignoring rows for absent owners.
fn user_mut<'a>(users: &'a mut BTreeMap<Uuid, User>, owner: &str) -> Option<&'a mut User> {
    let uuid = Uuid::parse_str(owner.trim()).ok()?;
    users.get_mut(&uuid)
}

/// Trims and lowercases an owner, group, or track name, matching Gate's normalization.
fn normalize_key(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Serializes a context map the way Gate's `marshalContexts` does.
///
/// Keys are lowercased and trimmed, empty keys are dropped, values are trimmed, and an empty
/// map is `{}`. `serde_json` writes a `BTreeMap` with sorted keys and no spaces, which is
/// byte-identical to Go's `json.Marshal` of a map and to the Java bridge's compact Gson
/// output, so all three implementations agree on the stored text.
fn encode_contexts(contexts: &BTreeMap<String, String>) -> String {
    let normalized: BTreeMap<String, String> = contexts
        .iter()
        .filter_map(|(key, value)| {
            let key = normalize_key(key);
            if key.is_empty() {
                None
            } else {
                Some((key, value.trim().to_owned()))
            }
        })
        .collect();
    if normalized.is_empty() {
        return "{}".to_owned();
    }
    serde_json::to_string(&normalized).unwrap_or_else(|_| "{}".to_owned())
}

/// Parses a `contexts` column, treating anything unusable as "applies everywhere".
fn decode_contexts(raw: &str) -> BTreeMap<String, String> {
    let clean = raw.trim();
    if clean.is_empty() || clean == "{}" || clean == "null" {
        return BTreeMap::new();
    }
    serde_json::from_str(clean).unwrap_or_default()
}

/// Validates a table prefix against Gate's `^[a-zA-Z0-9_]{0,32}$`.
pub fn validate_table_prefix(raw: &str) -> Result<String> {
    let prefix = raw.trim().to_owned();
    let valid = prefix.len() <= MAX_TABLE_PREFIX_LEN
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !valid {
        return Err(Error::Config(format!(
            "invalid table_prefix '{raw}': must match ^[a-zA-Z0-9_]{{0,{MAX_TABLE_PREFIX_LEN}}}$"
        )));
    }
    Ok(prefix)
}

/// Sets a pragma that reports the value it kept, and returns that value.
///
/// `journal_mode` and `locking_mode` answer with the resulting mode, which is the only way to
/// notice that SQLite refused one.
fn pragma_text(connection: &Connection, name: &str, value: &str) -> Result<String> {
    connection
        .pragma_update_and_check(None, name, value, |row| row.get::<_, String>(0))
        .map_err(|error| storage_error(&format!("set {name}"), error))
}

/// Sets a pragma that reports nothing, using `execute_batch` rather than a row query.
fn pragma_set(connection: &Connection, name: &str, value: &str) -> Result<()> {
    connection
        .pragma_update(None, name, value)
        .map_err(|error| storage_error(&format!("set {name}"), error))
}

/// Reads a pragma back as an integer, to confirm a setter took effect.
fn pragma_read_int(connection: &Connection, name: &str) -> Result<i64> {
    connection
        .pragma_query_value(None, name, |row| row.get::<_, i64>(0))
        .map_err(|error| storage_error(&format!("read {name}"), error))
}

/// Wraps a `rusqlite` failure with the operation that produced it.
fn storage_error(action: &str, error: rusqlite::Error) -> Error {
    Error::Storage(format!("failed to {action}: {error}"))
}

/// Returns Gate's 20 schema statements for SQLite, with `prefix` substituted.
///
/// The text is `ddlStatements` from `stonyperms-gate/storage/sql.go` for `DialectSQLite`,
/// copied statement for statement: `BOOLEAN` values, `INTEGER PRIMARY KEY AUTOINCREMENT`
/// log ids, no per-column collation, no table suffix, and the four indexes emitted by the
/// non-MySQL branch.
fn ddl_statements(prefix: &str) -> Vec<String> {
    let p = prefix;
    vec![
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}schema_meta (
			version INTEGER PRIMARY KEY,
			applied_at BIGINT NOT NULL
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}groups (
			name VARCHAR(64) PRIMARY KEY,
			display_name VARCHAR(255) NOT NULL DEFAULT '',
			weight INTEGER NOT NULL DEFAULT 0
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}group_nodes (
			group_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			perm_key VARCHAR(255) NOT NULL,
			value BOOLEAN NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, position),
			FOREIGN KEY (group_name) REFERENCES {p}groups(name) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}group_parents (
			group_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			parent_group VARCHAR(64) NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, position),
			FOREIGN KEY (group_name) REFERENCES {p}groups(name) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}group_affixes (
			group_name VARCHAR(64) NOT NULL,
			kind VARCHAR(8) NOT NULL,
			position INTEGER NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			value TEXT NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, kind, position),
			FOREIGN KEY (group_name) REFERENCES {p}groups(name) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}group_meta (
			group_name VARCHAR(64) NOT NULL,
			meta_key VARCHAR(128) NOT NULL,
			meta_value TEXT NOT NULL,
			PRIMARY KEY (group_name, meta_key),
			FOREIGN KEY (group_name) REFERENCES {p}groups(name) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}group_meta_entries (
			group_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			meta_key VARCHAR(128) NOT NULL,
			meta_value TEXT NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (group_name, position),
			FOREIGN KEY (group_name) REFERENCES {p}groups(name) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}users (
			uuid CHAR(36) PRIMARY KEY,
			username VARCHAR(64) NOT NULL DEFAULT '',
			primary_group VARCHAR(64) NOT NULL DEFAULT 'default'
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}user_nodes (
			user_uuid CHAR(36) NOT NULL,
			position INTEGER NOT NULL,
			perm_key VARCHAR(255) NOT NULL,
			value BOOLEAN NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, position),
			FOREIGN KEY (user_uuid) REFERENCES {p}users(uuid) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}user_parents (
			user_uuid CHAR(36) NOT NULL,
			position INTEGER NOT NULL,
			parent_group VARCHAR(64) NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, position),
			FOREIGN KEY (user_uuid) REFERENCES {p}users(uuid) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}user_affixes (
			user_uuid CHAR(36) NOT NULL,
			kind VARCHAR(8) NOT NULL,
			position INTEGER NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			value TEXT NOT NULL,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, kind, position),
			FOREIGN KEY (user_uuid) REFERENCES {p}users(uuid) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}user_meta (
			user_uuid CHAR(36) NOT NULL,
			meta_key VARCHAR(128) NOT NULL,
			meta_value TEXT NOT NULL,
			PRIMARY KEY (user_uuid, meta_key),
			FOREIGN KEY (user_uuid) REFERENCES {p}users(uuid) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}user_meta_entries (
			user_uuid CHAR(36) NOT NULL,
			position INTEGER NOT NULL,
			meta_key VARCHAR(128) NOT NULL,
			meta_value TEXT NOT NULL,
			priority INTEGER NOT NULL DEFAULT 0,
			expiry BIGINT NOT NULL DEFAULT 0,
			contexts TEXT NOT NULL,
			PRIMARY KEY (user_uuid, position),
			FOREIGN KEY (user_uuid) REFERENCES {p}users(uuid) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}tracks (
			name VARCHAR(64) PRIMARY KEY
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}track_groups (
			track_name VARCHAR(64) NOT NULL,
			position INTEGER NOT NULL,
			group_name VARCHAR(64) NOT NULL,
			PRIMARY KEY (track_name, position),
			FOREIGN KEY (track_name) REFERENCES {p}tracks(name) ON DELETE CASCADE
		)"#,
        ),
        format!(
            r#"
CREATE TABLE IF NOT EXISTS {p}logs (
			id INTEGER PRIMARY KEY AUTOINCREMENT,
			timestamp BIGINT NOT NULL,
			actor VARCHAR(128) NOT NULL,
			target_type VARCHAR(32) NOT NULL,
			target VARCHAR(128) NOT NULL,
			action TEXT NOT NULL
		)"#,
        ),
        format!(
            r#"
CREATE INDEX IF NOT EXISTS idx_{p}group_nodes_key ON {p}group_nodes (perm_key)"#,
        ),
        format!(
            r#"
CREATE INDEX IF NOT EXISTS idx_{p}user_nodes_key ON {p}user_nodes (perm_key)"#,
        ),
        format!(
            r#"
CREATE INDEX IF NOT EXISTS idx_{p}users_username ON {p}users (username)"#,
        ),
        format!(
            r#"
CREATE INDEX IF NOT EXISTS idx_{p}logs_ts_id ON {p}logs (timestamp, id)"#,
        ),
    ]
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::SqliteStorage;

    /// A file is only treated as WAL when its header says so, because the check exists to
    /// explain a failure and must never invent one.
    #[test]
    fn wal_detection_reads_the_header() {
        let dir = std::env::temp_dir().join(format!("sp-wal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        let plain = dir.join("plain.db");
        let connection = rusqlite::Connection::open(&plain).unwrap();
        connection
            .execute_batch("CREATE TABLE t(x INTEGER)")
            .unwrap();
        drop(connection);
        assert!(!SqliteStorage::is_wal_file(&plain));

        let wal = dir.join("wal.db");
        let connection = rusqlite::Connection::open(&wal).unwrap();
        connection
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x INTEGER)")
            .unwrap();
        drop(connection);
        assert!(SqliteStorage::is_wal_file(&wal));

        // A missing file, or one too short to carry a header, is not WAL.
        assert!(!SqliteStorage::is_wal_file(&dir.join("absent.db")));
        let stub = dir.join("stub.db");
        std::fs::write(&stub, b"SQLite").unwrap();
        assert!(!SqliteStorage::is_wal_file(&stub));

        std::fs::remove_dir_all(&dir).ok();
    }

    use super::{decode_contexts, encode_contexts, validate_table_prefix};
    use std::collections::BTreeMap;

    #[test]
    fn contexts_round_trip_the_way_gate_writes_them() {
        let mut contexts = BTreeMap::new();
        contexts.insert("World".to_owned(), " lobby ".to_owned());
        contexts.insert(String::new(), "dropped".to_owned());
        assert_eq!(encode_contexts(&contexts), r#"{"world":"lobby"}"#);
        assert_eq!(encode_contexts(&BTreeMap::new()), "{}");
        assert_eq!(decode_contexts("{}"), BTreeMap::new());
        assert_eq!(decode_contexts("null"), BTreeMap::new());
        assert_eq!(decode_contexts("  "), BTreeMap::new());
        assert_eq!(decode_contexts("not json"), BTreeMap::new());
        assert_eq!(
            decode_contexts(r#"{"world":"lobby"}"#)
                .get("world")
                .map(String::as_str),
            Some("lobby")
        );
    }

    #[test]
    fn table_prefixes_follow_gates_pattern() {
        assert_eq!(
            validate_table_prefix("stonyperms_").ok().as_deref(),
            Some("stonyperms_")
        );
        assert_eq!(validate_table_prefix("").ok().as_deref(), Some(""));
        assert!(validate_table_prefix("bad-prefix").is_err());
        assert!(validate_table_prefix("bad prefix").is_err());
        assert!(validate_table_prefix(&"a".repeat(33)).is_err());
    }
}
