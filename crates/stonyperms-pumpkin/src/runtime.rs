//! Shared runtime state for the Pumpkin adapter.
//!
//! A runtime owns exactly one [`Backend`]: Gate over HTTP in bridge mode, or the configured
//! standalone store — the canonical JSON directory, or Gate's SQLite schema — evaluated
//! in-process. The command surface never branches on the mode itself: it calls the dispatch
//! methods in this module, which forward to whichever backend is active.
//!
//! Cache and status live behind `std::sync::Mutex`. Every method that awaits releases its lock
//! first: the Wasm component may interleave callbacks, so holding a guard across an `.await`
//! would risk a deadlock against the scheduler tick.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use pumpkin_plugin_api::common::GameMode;
use pumpkin_plugin_api::permission::{Permission, PermissionLevel};
use pumpkin_plugin_api::{Context, Player, Server, World};
use stonyperms_core::api::WriteResponse;
use stonyperms_core::config::Mode;
use stonyperms_core::local::paste_e2e::{
    APPLY_CODE_PREFIX, MAX_PASTE_APPLY_JSON_BYTES, MAX_PASTE_CIPHERTEXT_BYTES,
    PURPOSE_EDITOR_APPLY, PURPOSE_EDITOR_SESSION, PURPOSE_TREE_SESSION, PURPOSE_VERBOSE_SESSION,
    build_browser_url, is_valid_paste_id, open_envelope, parse_apply_code, seal_envelope,
};
use stonyperms_core::local::{
    ClearScope, DataBundle, EngineConfig, ExportBundle, Group, ImportSummary, LocalBackend,
    LocalEngine, LogFilters, MAX_PORTABLE_CODE_BYTES, PortableVerboseEntry, StandaloneBackend,
    build_verbose_session_json, encode_portable_json, join_web_path, now_unix, url_escape_simple,
};
use stonyperms_core::model::{
    BulkUpdateRequest, CheckResponse, CreatedSession, GroupRecordResponse, Health,
    MutationResponse, SearchResponse, TrackRecordResponse, UserRecordResponse,
};
use stonyperms_core::resolver::Decision;
use stonyperms_core::sse::{BoundedSseReader, ReadStop};
use stonyperms_core::{
    CachedSnapshot, Config, Error, Lookup, ParentMode, SnapshotCache, SnapshotFetch,
    StonyPermsClient, TempModifier, Transport, Tri,
};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::wasi_http::{
    self, MAX_PASTE_UPLOAD_RESPONSE_BYTES, PASTE_DELETE_TIMEOUT, PASTE_REQUEST_TIMEOUT,
    WasiTransport,
};

/// Source label reported when no usable snapshot could answer a check.
pub(crate) const UNAVAILABLE_SOURCE: &str = "bridge:unavailable";

/// Frames one bounded `/v1/events` read keeps before dropping the body.
///
/// A change burst larger than this is not lost: the read resumes from the last
/// event id it saw on the next tick.
const EVENT_FRAME_CAP: usize = 16;

/// Longest one `/v1/events` read may hold the response body.
///
/// Holding the body blocks this plugin's own command and permission dispatch for
/// as long as the read is pending — measured at 0.74s against a 1s read budget
/// and 2.49s against a 2.5s one — while the server's own commands keep answering.
/// The budget therefore stays well under a tick: `api.sse_poll_seconds` decides
/// how fresh the cache is, this constant decides how long a check can be made to
/// wait. It is deliberately smaller than `api.request_timeout_ms`, which exists
/// for ordinary requests that do not block the plugin's dispatch.
const EVENT_READ_BUDGET: Duration = Duration::from_millis(250);

/// Where permission data comes from.
///
/// Both variants are boxed: a runtime owns exactly one backend for the plugin's lifetime, so
/// the indirection costs one allocation per load and keeps `Runtime` itself small.
enum Backend {
    /// Gate over the scoped HTTP API, with a snapshot cache.
    Bridge(Box<StonyPermsClient>),
    /// A local store — the canonical JSON directory or a SQLite file — evaluated in-process.
    Standalone(Box<StandaloneBackend>),
}

/// Connection and cache status shown by `/stonyperms status`.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// When the last successful refresh completed.
    pub last_refresh: Option<Instant>,
    /// When the last revision poll completed.
    pub last_poll: Option<Instant>,
    /// Last refresh or poll error, if any.
    pub last_error: Option<String>,
    /// Highest revision observed from Gate.
    pub revision: u64,
    /// Revision reported by the last poll.
    pub polled_revision: u64,
    /// Number of players refreshed by the last cycle.
    pub last_player_count: usize,
    /// Number of cached snapshots at the time the status was read.
    pub cache_entries: usize,
    /// When the last change event arrived on the bounded event poll.
    pub last_event: Option<Instant>,
    /// Change events seen by the bounded event poll, excluding the handshake.
    pub events_received: u64,
}

impl Status {
    /// Age of the last successful refresh, used by `/stonyperms status`.
    #[must_use]
    pub fn refresh_age(&self) -> Option<Duration> {
        self.last_refresh.map(|at| at.elapsed())
    }

    /// Age of the last revision poll.
    #[must_use]
    pub fn poll_age(&self) -> Option<Duration> {
        self.last_poll.map(|at| at.elapsed())
    }

    /// Age of the last change event, or `None` when none ever arrived.
    #[must_use]
    pub fn event_age(&self) -> Option<Duration> {
        self.last_event.map(|at| at.elapsed())
    }
}

/// One recorded permission decision, shown by `/stonyperms verbose`.
#[derive(Clone, Debug)]
pub struct VerboseEntry {
    /// Unix timestamp of the check.
    pub at: i64,
    /// Player the check was evaluated for.
    pub uuid: Uuid,
    /// Permission that was asked for.
    pub permission: String,
    /// Resolved value.
    pub value: Tri,
    /// Source label the value came from.
    pub source: String,
    /// Contexts the check ran with.
    pub contexts: BTreeMap<String, String>,
}

/// Most recent decisions kept for `/stonyperms verbose`.
const VERBOSE_LIMIT: usize = 200;

/// Maximum number of concurrent pending `bulkupdate confirm <code>` entries.
const MAX_PENDING_BULK_UPDATES: usize = 256;

/// Lifetime of a pending `bulkupdate confirm <code>` entry in seconds.
const PENDING_BULK_TTL_SECONDS: u64 = 60;

#[derive(Clone, Debug)]
struct PendingBulkUpdate {
    actor: String,
    request: BulkUpdateRequest,
    created_at: Instant,
    expires_at: Instant,
}

/// A resolved subject snapshot plus how current the copy is.
///
/// Only the IPC surface needs the age: a permission check either may answer from an entry or may
/// not, while a reader polling for change is better served by the copy held and its age.
#[derive(Clone, Debug)]
pub(crate) struct SubjectSnapshot {
    /// Resolved snapshot for the subject.
    pub(crate) snapshot: stonyperms_core::Snapshot,
    /// True when the copy is inside its TTL, or when the local engine answered.
    pub(crate) fresh: bool,
    /// Whole seconds since the copy was fetched; `0` for a local answer.
    pub(crate) age_seconds: u64,
}

/// Hot-reloadable standalone web URLs.
#[derive(Clone, Debug, Eq, PartialEq)]
struct WebUrls {
    web_base_url: String,
    web_paste_url: String,
}

/// Summary of a `/stonyperms reloadconfig` run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConfigReloadSummary {
    /// True when `standalone.web_base_url` changed and was hot-swapped.
    pub web_base_url_changed: bool,
    /// True when `standalone.web_paste_url` changed and was hot-swapped.
    pub web_paste_url_changed: bool,
    /// Safe settings that changed and were applied without a restart.
    pub applied_fields: Vec<&'static str>,
    /// True when `chat.contexts` changed and command trees must be resent.
    pub contexts_changed: bool,
    /// True when display formatting transitioned from enabled to disabled.
    pub display_disabled: bool,
    /// Structural fields that changed on disk and still require a plugin restart.
    pub restart_required_fields: Vec<&'static str>,
}

/// Maximum distinct runtime-observed permissions retained for autocomplete and sessions.
const MAX_OBSERVED_PERMISSIONS: usize = 20_000;
/// Maximum permission nodes read from Pumpkin's server registry.
const MAX_REGISTERED_PERMISSIONS: usize = 20_000;
/// Maximum byte length of a single observed or registered permission node.
const MAX_OBSERVED_PERM_LEN: usize = 256;

/// Base extras always preserved for a session plus optional registry additions that fit
/// within the editor's known-permission budget.
struct PermissionExtrasPlan {
    extras: Vec<String>,
    registry: Vec<String>,
}

/// Writes the planned base extras and up to `registry_limit` optional registry additions.
fn apply_permission_extras_plan(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    plan: &PermissionExtrasPlan,
    registry_limit: usize,
) {
    let mut extras = plan.extras.clone();
    extras.extend(plan.registry.iter().take(registry_limit).cloned());
    if !extras.is_empty() {
        obj.insert("extraPermissions".to_owned(), serde_json::json!(extras));
    }
}

/// Returns a trimmed, printable permission node, or `None` when the input is unusable.
fn normalized_permission_node(raw: &str) -> Option<&str> {
    let clean = raw.trim();
    if clean.is_empty()
        || clean.len() > MAX_OBSERVED_PERM_LEN
        || !clean.bytes().all(|byte| byte >= 0x20 && byte != 0x7f)
    {
        return None;
    }
    Some(clean)
}

/// Extracts a sorted, deduplicated permission vocabulary from the server registry.
fn collect_registered_permission_nodes(
    permissions: impl IntoIterator<Item = Permission>,
) -> Vec<String> {
    let mut set = BTreeSet::new();
    for permission in permissions {
        let Some(node) = normalized_permission_node(&permission.node) else {
            continue;
        };
        if set.len() >= MAX_REGISTERED_PERMISSIONS && !set.contains(node) {
            continue;
        }
        set.insert(node.to_owned());
    }
    set.into_iter().collect()
}

/// Shared adapter state.
pub struct Runtime {
    /// Startup configuration, retained as the structural baseline.
    config: Config,
    /// Effective configuration with hot-reloaded safe settings applied.
    active_config: RwLock<Config>,
    /// JSON for the last display component this adapter set per player, used to
    /// restore only StonyPerms-owned names when display formatting is disabled.
    display_names: Mutex<HashMap<Uuid, String>>,
    web_urls: RwLock<WebUrls>,
    data_folder: PathBuf,
    backend: Backend,
    cache: Mutex<SnapshotCache>,
    /// Reader state for the bounded `/v1/events` poll, kept so `Last-Event-ID`
    /// survives between ticks. It is taken out for the duration of a read, so no
    /// lock is ever held across an await.
    event_reader: Mutex<Option<BoundedSseReader>>,
    status: Mutex<Status>,
    observed_permissions: RwLock<BTreeSet<String>>,
    /// Server resource retained so the adapter can read Pumpkin's complete registered
    /// permission vocabulary (including plugin-registered nodes) for suggestions, editor
    /// sessions, and catalog reports.
    server: Option<Server>,
    #[cfg(test)]
    test_registered_permissions: RwLock<BTreeSet<String>>,
    catalog_dirty: AtomicBool,
    verbose_recording: AtomicBool,
    verbose: Mutex<VecDeque<VerboseEntry>>,
    pending_bulk: Mutex<BTreeMap<String, PendingBulkUpdate>>,
    /// Host context retained after `on_load` so snapshot refreshes can resend the
    /// command tree (`reload-commands-for-everyone`). PumpkinMC filters root literals
    /// against permission checks when it sends the one-shot `CCommands` packet at
    /// spawn — before the delayed join refresh lands — so a fail-closed deny at
    /// spawn would hide those roots for the whole session without a resend. This
    /// mirrors the Paper/Fabric adapters calling `updateCommands()`/`sendCommands()`
    /// after a snapshot refresh.
    context: Option<Context>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Runtime")
            .field("config", &self.config())
            .field("data_folder", &self.data_folder)
            .field("mode", &self.mode_name())
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Creates the adapter runtime for the configured mode.
    ///
    /// Bridge mode wires the WASI HTTP transport. Standalone mode opens the store
    /// `[standalone] storage_type` selects, seeds the defaults, and evaluates it in-process.
    pub fn new(
        server: Server,
        config: Config,
        data_folder: PathBuf,
    ) -> stonyperms_core::Result<Self> {
        let mut runtime = match config.mode {
            Mode::Bridge => Self::bridge(config, data_folder),
            Mode::Standalone => Self::standalone(config, data_folder)?,
        };
        runtime.server = Some(server);
        Ok(runtime)
    }

    /// Retains the host context from `on_load` so later snapshot refreshes can
    /// resend command trees. Called once during plugin load, before the runtime
    /// is shared.
    pub fn set_context(&mut self, context: Context) {
        self.context = Some(context);
    }

    /// Returns the retained host context, if `on_load` stored one.
    #[must_use]
    pub fn host_context(&self) -> Option<&Context> {
        self.context.as_ref()
    }

    /// Resends the command tree to every connected player.
    ///
    /// PumpkinMC evaluates root-literal requirements while building the one-shot
    /// `CCommands` packet at spawn, before the join refresh has landed, so a
    /// bridge cache miss there (fail-closed deny) strips those roots from the
    /// client's graph until something resends it. Every refresh that stores a
    /// new or changed snapshot resends, matching the Java adapters'
    /// `updateCommands()` after a snapshot apply. A no-op until `on_load` has
    /// retained the context (unit tests construct runtimes directly).
    pub async fn reload_commands(&self) {
        if let Some(context) = &self.context {
            context.reload_commands_for_everyone().await;
        }
    }

    /// Wires the transport and the empty cache. The server handle is not needed here, which
    /// also keeps the failure policy testable without a live Pumpkin instance.
    pub(crate) fn bridge(config: Config, data_folder: PathBuf) -> Self {
        let transport: Arc<dyn Transport> = Arc::new(WasiTransport::new(
            Duration::from_millis(config.api.connect_timeout_ms.max(250)),
            config.request_timeout(),
        ));
        let client = StonyPermsClient::new(transport, config.clone());
        let web_urls = WebUrls {
            web_base_url: config.standalone.web_base_url.clone(),
            web_paste_url: config.standalone.web_paste_url.clone(),
        };
        Self {
            active_config: RwLock::new(config.clone()),
            config,
            display_names: Mutex::new(HashMap::new()),
            web_urls: RwLock::new(web_urls),
            data_folder,
            backend: Backend::Bridge(Box::new(client)),
            cache: Mutex::new(SnapshotCache::new()),
            event_reader: Mutex::new(None),
            status: Mutex::new(Status::default()),
            observed_permissions: RwLock::new(BTreeSet::new()),
            server: None,
            #[cfg(test)]
            test_registered_permissions: RwLock::new(BTreeSet::new()),
            catalog_dirty: AtomicBool::new(false),
            verbose_recording: AtomicBool::new(false),
            verbose: Mutex::new(VecDeque::new()),
            pending_bulk: Mutex::new(BTreeMap::new()),
            context: None,
        }
    }

    /// Opens the configured store and builds the evaluating engine.
    ///
    /// `standalone.storage_type` decides between the canonical JSON directory and, when the
    /// `sqlite` feature is compiled in, Gate's relational schema on a database file.
    pub(crate) fn standalone(
        config: Config,
        data_folder: PathBuf,
    ) -> stonyperms_core::Result<Self> {
        let storage = config.open_store(&data_folder)?;
        let engine = EngineConfig::from(&config.standalone);
        let backend = LocalBackend::new(storage, engine, config.bridge.default_actor.clone())?;
        let web_urls = WebUrls {
            web_base_url: config.standalone.web_base_url.clone(),
            web_paste_url: config.standalone.web_paste_url.clone(),
        };
        Ok(Self {
            active_config: RwLock::new(config.clone()),
            config,
            display_names: Mutex::new(HashMap::new()),
            web_urls: RwLock::new(web_urls),
            data_folder,
            backend: Backend::Standalone(Box::new(backend)),
            cache: Mutex::new(SnapshotCache::new()),
            event_reader: Mutex::new(None),
            status: Mutex::new(Status::default()),
            observed_permissions: RwLock::new(BTreeSet::new()),
            server: None,
            #[cfg(test)]
            test_registered_permissions: RwLock::new(BTreeSet::new()),
            catalog_dirty: AtomicBool::new(false),
            verbose_recording: AtomicBool::new(false),
            verbose: Mutex::new(VecDeque::new()),
            pending_bulk: Mutex::new(BTreeMap::new()),
            context: None,
        })
    }

    /// Records a permission node checked at runtime by PumpkinMC or an installed plugin.
    pub fn record_observed_permission(&self, permission: &str) {
        let Some(clean) = normalized_permission_node(permission) else {
            return;
        };
        if let Ok(guard) = self.observed_permissions.read()
            && (guard.contains(clean) || guard.len() >= MAX_OBSERVED_PERMISSIONS)
        {
            return;
        }
        if let Ok(mut guard) = self.observed_permissions.write()
            && guard.len() < MAX_OBSERVED_PERMISSIONS
            && guard.insert(clean.to_owned())
        {
            self.catalog_dirty.store(true, Ordering::Release);
        }
    }

    /// Returns the sorted permission nodes registered on the Pumpkin server, including
    /// nodes registered by other plugins. In unit tests the host resource is absent, so
    /// the injected test vocabulary is returned instead.
    fn registered_permissions(&self) -> Vec<String> {
        if let Some(server) = &self.server {
            return collect_registered_permission_nodes(server.get_all_permissions());
        }
        #[cfg(test)]
        {
            self.test_registered_permissions
                .read()
                .map(|guard| guard.iter().cloned().collect())
                .unwrap_or_default()
        }
        #[cfg(not(test))]
        {
            Vec::new()
        }
    }

    /// Returns sorted permission nodes stored on local groups and users, when in standalone mode.
    fn stored_permissions(&self) -> Vec<String> {
        match &self.backend {
            Backend::Standalone(local) => local.stored_permission_keys(),
            Backend::Bridge(_) => Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_registered_permissions_for_test(&self, permissions: &[&str]) {
        let mut guard = self
            .test_registered_permissions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        for permission in permissions {
            let Some(clean) = normalized_permission_node(permission) else {
                continue;
            };
            if guard.len() >= MAX_REGISTERED_PERMISSIONS && !guard.contains(clean) {
                continue;
            }
            guard.insert(clean.to_owned());
        }
    }

    fn merge_observed_permissions(&self, obj: &mut serde_json::Map<String, serde_json::Value>) {
        let plan = self.permission_extras_plan(obj);
        apply_permission_extras_plan(obj, &plan, plan.registry.len());
    }

    /// Splits extra editor vocabulary into always-preserved entries (existing caller extras,
    /// observed nodes, and stored standalone nodes) and optional server-registry additions
    /// that may fill the remaining editor budget.
    fn permission_extras_plan(
        &self,
        obj: &serde_json::Map<String, serde_json::Value>,
    ) -> PermissionExtrasPlan {
        let mut extras: Vec<String> = obj
            .get("extraPermissions")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut seen: BTreeSet<String> = extras.iter().cloned().collect();
        let mut vocabulary: BTreeSet<String> = stonyperms_core::local::DEFAULT_KNOWN_PERMISSIONS
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        vocabulary.extend(extras.iter().cloned());
        let observed = self.observed_permissions();
        let stored = self.stored_permissions();
        for permission in observed.into_iter().chain(stored) {
            if seen.insert(permission.clone()) {
                extras.push(permission.clone());
            }
            vocabulary.insert(permission);
        }

        let mut remaining =
            stonyperms_core::local::MAX_KNOWN_PERMISSIONS.saturating_sub(vocabulary.len());
        let mut registry = Vec::new();
        for permission in self.registered_permissions() {
            if seen.contains(&permission) {
                continue;
            }
            let adds_vocabulary = !vocabulary.contains(&permission);
            if adds_vocabulary {
                if remaining == 0 {
                    continue;
                }
                remaining -= 1;
                vocabulary.insert(permission.clone());
            }
            registry.push(permission);
        }
        PermissionExtrasPlan { extras, registry }
    }

    /// Returns a sorted snapshot of runtime-observed permission nodes only.
    #[must_use]
    pub fn observed_permissions(&self) -> Vec<String> {
        self.observed_permissions
            .read()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns StonyPerms' own nodes merged with runtime-observed, registered, and
    /// standalone-stored permission nodes.
    #[must_use]
    pub fn known_permissions(&self) -> Vec<String> {
        let mut set: BTreeSet<String> = stonyperms_core::local::DEFAULT_KNOWN_PERMISSIONS
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        if let Ok(guard) = self.observed_permissions.read() {
            set.extend(guard.iter().cloned());
        }
        set.extend(self.registered_permissions());
        set.extend(self.stored_permissions());
        set.into_iter().collect()
    }

    /// Returns the active configuration.
    #[must_use]
    pub fn config(&self) -> Config {
        self.active_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the active (possibly hot-reloaded) `standalone.web_base_url`.
    #[must_use]
    pub fn web_base_url(&self) -> String {
        self.web_urls
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .web_base_url
            .clone()
    }

    /// Returns the active (possibly hot-reloaded) `standalone.web_paste_url`.
    #[must_use]
    pub fn web_paste_url(&self) -> String {
        self.web_urls
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .web_paste_url
            .clone()
    }

    /// Re-reads `config.toml` and applies settings that are safe to change live.
    ///
    /// Chat/display formatting, IPC allowlists, and bridge failure/stale/OP
    /// policy are hot-swapped in both modes, as are the web editor/paste URLs.
    /// Connection, credential, storage, mode, actor, and scheduler settings
    /// still require a plugin restart and are reported in the returned summary
    /// instead of being half-applied to the live backend.
    pub fn reload_config(&self) -> stonyperms_core::Result<ConfigReloadSummary> {
        let path = self.data_folder.join("config.toml");
        if !path.exists() {
            return Err(Error::Config(format!("{} does not exist", path.display())));
        }
        let loaded = Config::load(&path)?;
        let current = self.config();
        let contexts_changed = current.chat.contexts != loaded.chat.contexts;
        let display_disabled = current.chat.display && !loaded.chat.display;
        let mut restart_required_fields = Vec::new();
        let mut require_restart = |changed: bool, field: &'static str| {
            if changed {
                restart_required_fields.push(field);
            }
        };
        require_restart(current.mode != loaded.mode, "mode");
        require_restart(current.server_name != loaded.server_name, "server_name");
        require_restart(current.api.base_url != loaded.api.base_url, "api.base_url");
        require_restart(
            current.api.tokens(false) != loaded.api.tokens(false),
            "api read token",
        );
        require_restart(
            current.api.write_enabled != loaded.api.write_enabled,
            "api.write_enabled",
        );
        require_restart(
            current.api.tokens(true) != loaded.api.tokens(true),
            "api write token",
        );
        require_restart(
            current.api.connect_timeout_ms != loaded.api.connect_timeout_ms,
            "api.connect_timeout_ms",
        );
        require_restart(
            current.api.request_timeout_ms != loaded.api.request_timeout_ms,
            "api.request_timeout_ms",
        );
        require_restart(
            current.api.sse_enabled != loaded.api.sse_enabled,
            "api.sse_enabled",
        );
        require_restart(
            current.api.sse_poll_seconds != loaded.api.sse_poll_seconds,
            "api.sse_poll_seconds",
        );
        require_restart(
            current.bridge.refresh_seconds != loaded.bridge.refresh_seconds,
            "bridge.refresh_seconds",
        );
        require_restart(
            current.bridge.default_actor != loaded.bridge.default_actor,
            "bridge.default_actor",
        );
        require_restart(
            current.standalone.storage_type != loaded.standalone.storage_type,
            "standalone.storage_type",
        );
        require_restart(
            current.standalone.storage_dir != loaded.standalone.storage_dir,
            "standalone.storage_dir",
        );
        require_restart(
            current.standalone.storage_file != loaded.standalone.storage_file,
            "standalone.storage_file",
        );
        require_restart(
            current.standalone.table_prefix != loaded.standalone.table_prefix,
            "standalone.table_prefix",
        );
        require_restart(
            current.standalone.database.file != loaded.standalone.database.file,
            "standalone.database.file",
        );
        require_restart(
            current.standalone.database.table_prefix != loaded.standalone.database.table_prefix,
            "standalone.database.table_prefix",
        );
        require_restart(
            current.standalone.default_group != loaded.standalone.default_group,
            "standalone.default_group",
        );
        require_restart(
            current.standalone.primary_group_calculation
                != loaded.standalone.primary_group_calculation,
            "standalone.primary_group_calculation",
        );
        require_restart(
            current.standalone.write_enabled != loaded.standalone.write_enabled,
            "standalone.write_enabled",
        );
        require_restart(
            current.standalone.audit_log_enabled != loaded.standalone.audit_log_enabled,
            "standalone.audit_log_enabled",
        );
        require_restart(
            current.standalone.expiry_cleanup_seconds != loaded.standalone.expiry_cleanup_seconds,
            "standalone.expiry_cleanup_seconds",
        );
        require_restart(
            current.standalone.stack != loaded.standalone.stack,
            "standalone.stack",
        );

        let chat_changed = current.chat.enabled != loaded.chat.enabled
            || current.chat.format != loaded.chat.format
            || current.chat.display != loaded.chat.display
            || current.chat.contexts != loaded.chat.contexts
            || current.display.enabled != loaded.display.enabled;
        let bridge_policy_changed = current.bridge.fail_closed != loaded.bridge.fail_closed
            || current.bridge.use_stale_on_error != loaded.bridge.use_stale_on_error
            || current.bridge.stale_grace_seconds != loaded.bridge.stale_grace_seconds
            || current.bridge.require_write_node != loaded.bridge.require_write_node
            || current.bridge.apply_to_ops != loaded.bridge.apply_to_ops;
        let ipc_changed = current.ipc.allowed_plugins != loaded.ipc.allowed_plugins
            || current.ipc.write_plugins != loaded.ipc.write_plugins;
        let mut applied_fields = Vec::new();
        if chat_changed {
            applied_fields.push("chat/display");
        }
        if bridge_policy_changed {
            applied_fields.push("bridge/policy");
        }
        if current.ipc.allowed_plugins != loaded.ipc.allowed_plugins {
            applied_fields.push("ipc.allowed_plugins");
        }
        if current.ipc.write_plugins != loaded.ipc.write_plugins {
            applied_fields.push("ipc.write_plugins");
        }

        let (web_base_url_changed, web_paste_url_changed) = {
            let mut urls = self
                .web_urls
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let base_changed = urls.web_base_url != loaded.standalone.web_base_url;
            let paste_changed = urls.web_paste_url != loaded.standalone.web_paste_url;
            urls.web_base_url
                .clone_from(&loaded.standalone.web_base_url);
            urls.web_paste_url
                .clone_from(&loaded.standalone.web_paste_url);
            (base_changed, paste_changed)
        };

        let mut effective = current;
        if chat_changed {
            effective.chat = loaded.chat.clone();
            effective.display = loaded.display.clone();
        }
        if bridge_policy_changed {
            effective.bridge.fail_closed = loaded.bridge.fail_closed;
            effective.bridge.use_stale_on_error = loaded.bridge.use_stale_on_error;
            effective.bridge.stale_grace_seconds = loaded.bridge.stale_grace_seconds;
            effective.bridge.require_write_node = loaded.bridge.require_write_node;
            effective.bridge.apply_to_ops = loaded.bridge.apply_to_ops;
        }
        if ipc_changed {
            effective.ipc = loaded.ipc.clone();
        }
        if chat_changed || bridge_policy_changed || ipc_changed {
            let mut active = self
                .active_config
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *active = effective;
        }

        Ok(ConfigReloadSummary {
            web_base_url_changed,
            web_paste_url_changed,
            applied_fields,
            contexts_changed,
            display_disabled,
            restart_required_fields,
        })
    }

    /// True when this runtime evaluates local storage instead of Gate.
    #[must_use]
    pub fn is_standalone(&self) -> bool {
        matches!(self.backend, Backend::Standalone(_))
    }

    /// `standalone` or `bridge`, for `/stonyperms status` and the load log.
    #[must_use]
    pub fn mode_name(&self) -> &'static str {
        if self.is_standalone() {
            "standalone"
        } else {
            "bridge"
        }
    }

    /// True when writes may reach the backend.
    #[must_use]
    pub fn write_enabled(&self) -> bool {
        match &self.backend {
            Backend::Bridge(client) => client.write_enabled(),
            Backend::Standalone(_) => self.config.standalone.write_enabled,
        }
    }

    /// Returns the plugin data folder.
    #[must_use]
    pub fn data_folder(&self) -> &std::path::Path {
        &self.data_folder
    }

    /// Returns a snapshot of connection status, including the current cache size.
    #[must_use]
    pub fn status(&self) -> Status {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        status.cache_entries = self.cache_len();
        if let Backend::Standalone(local) = &self.backend {
            // A local backend is never stale and never polls: the engine is the source of truth.
            status.revision = local.revision().revision;
            status.last_refresh = None;
            status.last_poll = None;
            status.last_error = None;
        }
        status
    }

    /// Number of cached snapshots. The lock is released before returning.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.len()
    }

    /// Builds the context map for an online player: `server` + configured
    /// `chat.contexts`, plus `world`, `dimension-type`, and `gamemode` — the
    /// same per-player set Paper/Fabric/NeoForge send.
    #[must_use]
    pub fn contexts_for(&self, player: &Player) -> BTreeMap<String, String> {
        let world = player.get_world();
        self.contexts_with_parts(
            &world.get_name(),
            &world.get_dimension(),
            Some(player.get_gamemode()),
        )
    }

    /// Builds a player context map for an explicit destination world.
    ///
    /// World-change events can fire before the player's world handle reflects
    /// the destination, so the event's destination `World` is passed in
    /// instead of re-reading the player.
    #[must_use]
    pub fn contexts_for_world(&self, player: &Player, world: &World) -> BTreeMap<String, String> {
        self.contexts_with_parts(
            &world.get_name(),
            &world.get_dimension(),
            Some(player.get_gamemode()),
        )
    }

    /// Builds a player context map using an explicit gamemode.
    ///
    /// Gamemode-change events fire before the player handle reflects the new
    /// mode, so the event's `new_gamemode` is passed in instead of re-reading
    /// the player.
    #[must_use]
    pub fn contexts_with_gamemode(
        &self,
        player: &Player,
        gamemode: GameMode,
    ) -> BTreeMap<String, String> {
        let world = player.get_world();
        self.contexts_with_parts(&world.get_name(), &world.get_dimension(), Some(gamemode))
    }

    fn contexts_with_parts(
        &self,
        world: &str,
        dimension: &str,
        gamemode: Option<GameMode>,
    ) -> BTreeMap<String, String> {
        let mut contexts = self.operator_contexts();
        let world = world.trim();
        if !world.is_empty() {
            contexts.insert("world".to_owned(), world.to_owned());
        }
        if let Some(dimension_type) = dimension_type_name(dimension) {
            contexts.insert("dimension-type".to_owned(), dimension_type);
        }
        if let Some(gamemode) = gamemode {
            contexts.insert("gamemode".to_owned(), game_mode_name(gamemode).to_owned());
        }
        contexts
    }

    /// Drops cached state for a player that disconnected.
    pub fn player_left(&self, uuid: Uuid) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.invalidate_user(uuid);
        self.display_names
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&uuid);
    }

    /// Refreshes a player's snapshot for a destination world.
    pub async fn refresh_world(
        &self,
        uuid: Uuid,
        player: &Player,
        world: &World,
    ) -> stonyperms_core::Result<()> {
        let contexts = self.contexts_for_world(player, world);
        self.refresh_uuid(uuid, &contexts).await
    }

    /// Builds the context map used when no online player is involved, e.g. console writes.
    ///
    /// This mirrors the Paper/Fabric bridge, which sends only the configured defaults plus the
    /// `server` context for operator-issued writes.
    #[must_use]
    pub fn operator_contexts(&self) -> BTreeMap<String, String> {
        let config = self.config();
        let mut contexts = config.chat.contexts.clone();
        let server_name = config.server_name.trim();
        if !server_name.is_empty() {
            contexts.insert("server".to_owned(), server_name.to_owned());
        }
        contexts
    }

    /// Resolves a cached permission, applying the stale-grace and fail-closed policy.
    ///
    /// In bridge mode this follows `BridgeService.resolve` in the Paper/Fabric bridge: an entry
    /// that cannot be served yields an explicit deny when `bridge.fail_closed` is set, and
    /// `undefined` otherwise. Both carry the [`UNAVAILABLE_SOURCE`] label, and `undefined` leaves
    /// Pumpkin's own default in place instead of guessing a value. The cache lock is released
    /// before resolution.
    ///
    /// In standalone mode there is no cache and no staleness: the local engine answers directly.
    #[must_use]
    pub fn check_cached(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> Decision {
        if let Backend::Standalone(local) = &self.backend {
            let result = local.check(uuid, permission, contexts);
            let decision = Decision {
                value: Tri::parse(&result.value),
                source: result.source,
                node: None,
            };
            self.record_verbose(uuid, permission, &decision, contexts);
            return decision;
        }
        let entry = self.usable_entry(uuid, contexts);
        let decision = match entry {
            Some(entry) => decision_for(&entry, permission, contexts),
            None => Decision {
                value: if self.config().bridge.fail_closed {
                    Tri::False
                } else {
                    Tri::Undefined
                },
                source: UNAVAILABLE_SOURCE.to_owned(),
                node: None,
            },
        };
        self.record_verbose(uuid, permission, &decision, contexts);
        decision
    }

    /// Resolves a permission under both of its spellings — the Pumpkin-colon
    /// node and the canonical dot node — and merges the outcomes.
    ///
    /// Pumpkin registration forces the colon spelling (`stonyperms-pumpkin:write`)
    /// for the adapter's own nodes, but hubs and the Java siblings grant the
    /// canonical `stonyperms.write`. Accepting either spelling keeps one hub
    /// grant working on every backend instead of splitting admin grants by
    /// platform. Either spelling granting wins; an explicit deny in one
    /// spelling only denies when the other does not grant.
    pub fn check_aliased(
        &self,
        uuid: Uuid,
        pumpkin_node: &str,
        canonical_node: &str,
        contexts: &BTreeMap<String, String>,
    ) -> Tri {
        merge_alias_tri(
            self.check_cached(uuid, pumpkin_node, contexts).value,
            self.check_cached(uuid, canonical_node, contexts).value,
        )
    }

    /// Returns the cache entry a permission check is allowed to answer from.
    ///
    /// Fresh, or stale inside the grace window when `bridge.use_stale_on_error` is set; anything
    /// else counts as missing. One helper, so a check and an IPC read cannot disagree about
    /// whether an answer exists at all.
    fn usable_entry(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> Option<CachedSnapshot> {
        let config = self.config();
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        match cache.lookup(uuid, contexts, now) {
            Lookup::Fresh(entry) => Some(entry),
            Lookup::Stale(entry) if config.bridge.use_stale_on_error => Some(entry),
            Lookup::Missing => {
                // A world switch produces a new cache key before the destination snapshot has
                // been fetched. Serving the user's newest known snapshot under the same freshness
                // and stale-grace rules avoids a fail-closed deny storm for permissions that do
                // not depend on the world context; the destination refresh then replaces it.
                let fallback = cache.last_known(uuid)?;
                let fresh = fallback.is_fresh(now);
                let stale_allowed = config.bridge.use_stale_on_error && fallback.is_usable(now);
                (fresh || stale_allowed).then_some(fallback)
            }
            Lookup::Stale(_) => None,
        }
    }

    /// Returns the resolved snapshot [`Runtime::check_cached`] would answer from.
    ///
    /// This is the subject-scoped read the IPC surface exposes: bridge mode serves the same entry
    /// a permission check would use, and standalone mode resolves the local engine, which is
    /// always current. `None` means the subject has no usable snapshot, so an IPC reader is told
    /// `unavailable` instead of being handed a snapshot a check would refuse.
    #[must_use]
    pub(crate) fn usable_snapshot(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> Option<stonyperms_core::Snapshot> {
        if let Backend::Standalone(local) = &self.backend {
            return Some(local.snapshot(uuid, contexts));
        }
        self.usable_entry(uuid, contexts)
            .map(|entry| entry.snapshot)
    }

    /// Returns the newest snapshot held for a subject, whatever its age.
    ///
    /// The IPC `fetchSnapshot` operation answers with this. A reply the sender is awaiting cannot
    /// wait for Gate, so the adapter never refreshes inline here: it reports the copy it holds and
    /// how old it is, and the caller decides whether to ask again after the next refresh cycle.
    /// Standalone mode resolves the engine, which is current by construction.
    #[must_use]
    pub(crate) fn newest_snapshot(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> Option<SubjectSnapshot> {
        if let Backend::Standalone(local) = &self.backend {
            return Some(SubjectSnapshot {
                snapshot: local.snapshot(uuid, contexts),
                fresh: true,
                age_seconds: 0,
            });
        }
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        cache
            .lookup_any(uuid, contexts)
            .map(|entry| SubjectSnapshot {
                fresh: entry.is_fresh(now),
                age_seconds: now.saturating_duration_since(entry.fetched_at).as_secs(),
                snapshot: entry.snapshot,
            })
    }

    /// Returns the prefix and suffix for a player.
    ///
    /// Chat and display-name formatting only ever read cached state in bridge mode: a formatting
    /// event must not issue HTTP requests, because it runs inside the chat broadcast path.
    /// Standalone mode evaluates the local engine, which needs no I/O either.
    #[must_use]
    pub fn cached_affixes(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> Option<(String, String)> {
        if let Backend::Standalone(local) = &self.backend {
            let snapshot = local.snapshot(uuid, contexts);
            return Some((snapshot.user.prefix, snapshot.user.suffix));
        }
        let entry = self.usable_entry(uuid, contexts)?;
        Some((entry.snapshot.user.prefix, entry.snapshot.user.suffix))
    }

    /// Refreshes one player's snapshots, using `If-None-Match`.
    pub async fn refresh_player(&self, player: &Player) -> stonyperms_core::Result<()> {
        let contexts = self.contexts_for(player);
        self.refresh_uuid(uuid_of(player), &contexts).await
    }

    /// Refreshes one UUID for a known context set. A local backend has nothing to fetch.
    pub async fn refresh_uuid(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> stonyperms_core::Result<()> {
        let Backend::Bridge(client) = &self.backend else {
            // Standalone answers checks from the local engine, so spawn-time
            // requirements already saw current values; resending still keeps
            // admin writes visible in clients' command graphs without a rejoin.
            self.reload_commands().await;
            return Ok(());
        };
        let etag = {
            let cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.etag(uuid, contexts)
        };
        let fetch = client.snapshot(uuid, contexts, etag.as_deref()).await;
        let reload = match fetch {
            Ok(SnapshotFetch::NotModified { etag }) => {
                // A touch only matters to command graphs when the entry was not
                // usable moments ago (stale beyond grace): becoming fresh again
                // can restore roots the spawn-time packet filtered out.
                let was_unusable = self.usable_entry(uuid, contexts).is_none();
                // The guard is scoped so `record_success` cannot take the cache lock twice.
                let revision = {
                    let mut cache = self
                        .cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    cache.touch(
                        uuid,
                        contexts,
                        self.refresh_ttl(),
                        self.config().stale_grace(),
                        etag,
                    );
                    cache.revision()
                };
                self.record_success(0, revision);
                was_unusable
            }
            Ok(SnapshotFetch::Modified { snapshot, etag }) => {
                self.store_snapshot(uuid, contexts, snapshot, etag)
            }
            Err(error) => {
                self.record_error(&error);
                // Mirror Paper's `applyUnavailable` resync: a failed refresh
                // can leave the player with no usable snapshot (fail-closed
                // deny), so the client graph must be rebuilt against the
                // deny instead of keeping roots the server will refuse.
                self.reload_commands().await;
                return Err(error);
            }
        };
        if reload {
            self.reload_commands().await;
        }
        Ok(())
    }

    /// Stores one snapshot and folds its revision into the status record.
    ///
    /// Returns whether command trees must be resent afterwards: the snapshot
    /// is new or changed for this context set (no prior entry, or the hub
    /// revision moved), or the player had no usable snapshot until now (for
    /// example a respawn during a Gate outage, healed by an unchanged
    /// revision) — the cases where root literals filtered from the client's
    /// graph at spawn need to reappear.
    fn store_snapshot(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        snapshot: stonyperms_core::Snapshot,
        etag: Option<String>,
    ) -> bool {
        let ttl = self.snapshot_ttl(snapshot.ttl_seconds);
        // Checked before taking the cache lock below (`usable_entry` locks it
        // itself): a snapshot that was unusable until this store — missing, or
        // stale beyond grace during a Gate outage — counts as a change even
        // when the hub revision did not move.
        let was_unusable = self.usable_entry(uuid, contexts).is_none();
        let (changed, cache_revision) = {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = was_unusable
                || cache
                    .lookup_any(uuid, contexts)
                    .is_none_or(|previous| previous.snapshot.revision != snapshot.revision);
            cache.put(
                uuid,
                contexts,
                snapshot,
                ttl,
                self.config().stale_grace(),
                etag,
            );
            (changed, cache.revision())
        };
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.revision = cache_revision;
        status.last_refresh = Some(Instant::now());
        status.last_error = None;
        changed
    }

    /// Refreshes every online player, grouped by context set.
    pub async fn refresh_all(&self, server: &Server) -> stonyperms_core::Result<usize> {
        let Backend::Bridge(client) = &self.backend else {
            let players = server.get_all_players();
            for player in &players {
                self.update_display_name(player);
            }
            return Ok(players.len());
        };
        let mut groups: BTreeMap<String, (BTreeMap<String, String>, Vec<Uuid>)> = BTreeMap::new();
        for player in server.get_all_players() {
            let contexts = self.contexts_for(&player);
            let key = stonyperms_core::context::cache_key(&contexts);
            groups
                .entry(key)
                .or_insert_with(|| (contexts, Vec::new()))
                .1
                .push(uuid_of(&player));
        }

        let mut count = 0;
        let mut commands_changed = false;
        let mut revision = self.current_revision();
        for (_, (contexts, uuids)) in groups {
            for chunk in uuids.chunks(100) {
                match client.batch_snapshots(chunk, &contexts).await {
                    Ok(batch) => {
                        revision = revision.max(batch.revision);
                        for (id, snapshot) in batch.players {
                            let Ok(uuid) = Uuid::parse_str(&id) else {
                                continue;
                            };
                            commands_changed |=
                                self.store_snapshot(uuid, &contexts, snapshot, None);
                            count += 1;
                        }
                    }
                    Err(error) => {
                        self.record_error(&error);
                        // Same unavailable-state resync as `refresh_uuid`:
                        // rebuild client command graphs against the deny.
                        self.reload_commands().await;
                        return Err(error);
                    }
                }
            }
        }
        self.record_success(count, revision);
        if commands_changed {
            self.reload_commands().await;
        }
        // Refresh the player-list display names from the snapshots that were just stored, so a
        // prefix change reaches the tab list at the same cadence as permission checks.
        for player in server.get_all_players() {
            self.update_display_name(&player);
        }
        Ok(count)
    }

    /// Periodic refresh invoked by the scheduler.
    ///
    /// The revision poll decides whether Gate moved since the last cycle; the cadence check keeps
    /// snapshot TTLs from lapsing while Gate is idle. Neither step holds a cache lock across the
    /// awaits, and the whole body is one short request pair, so the server tick is never blocked:
    /// the task is scheduled by the host and every call it makes is asynchronous.
    ///
    /// A local backend is always current, so the cycle is a no-op there.
    ///
    /// This is the default refresh path and stays wired whatever `api.sse_enabled` says. With
    /// events enabled, [`Self::poll_events`] additionally narrows propagation to the poll period.
    pub async fn periodic_refresh(&self, server: &Server) -> stonyperms_core::Result<()> {
        let Backend::Bridge(client) = &self.backend else {
            return Ok(());
        };
        let interval = self.config.refresh_interval();
        let due = self
            .status()
            .last_refresh
            .is_none_or(|at| at.elapsed() >= interval / 2);

        let polled = match client.revision().await {
            Ok(revision) => {
                let mut status = self
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                status.last_poll = Some(Instant::now());
                status.polled_revision = revision.revision;
                Some(revision.revision)
            }
            Err(error) => {
                self.record_error(&error);
                None
            }
        };
        let restarted = polled.is_some_and(|rev| {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.observe_hub_state(None, Some(rev))
        });
        let moved = restarted || polled.is_some_and(|revision| revision != self.current_revision());
        if due || moved {
            self.refresh_all(server).await?;
        }
        Ok(())
    }

    /// Performs one bounded `GET /v1/events` read and refreshes when Gate moved.
    ///
    /// The read takes whatever frames arrive until the deadline or the frame cap and then drops
    /// the response body. A body that is still being read blocks this plugin's own command and
    /// permission dispatch for as long as it is pending, so a poll is only ever one bounded
    /// request (`docs/upstream/sse-stalls-tick-loop.md`).
    ///
    /// A read that ends without data — an idle stream, a dropped connection, a timeout — is not a
    /// failure: the next tick retries, and the revision poll reports a genuinely unavailable Gate.
    /// The read budget is capped at [`EVENT_READ_BUDGET`] so a poll can never overlap the next one
    /// and can never keep the plugin's own dispatch waiting for a whole tick.
    ///
    /// Returns the number of snapshots refreshed, which is zero when Gate had not moved.
    pub async fn poll_events(&self, server: &Server) -> stonyperms_core::Result<usize> {
        let Backend::Bridge(client) = &self.backend else {
            return Ok(0);
        };
        let deadline = self
            .config
            .request_timeout()
            .min(self.config.sse_poll_interval())
            .min(EVENT_READ_BUDGET);
        let slot = self
            .event_reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let mut reader = slot.unwrap_or_else(|| BoundedSseReader::from_client(client));
        // No lock is held across the await: the reader is out of the mutex.
        let outcome = reader.read_once(deadline, EVENT_FRAME_CAP).await;
        {
            let mut slot = self
                .event_reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(reader);
        }
        let read = match outcome {
            Ok(read) => read,
            Err(error) => {
                self.reload_commands().await;
                return Err(error);
            }
        };
        let revision = read.max_revision();
        let connected_gen = read.connected_generation();
        let changes = read.change_frames().count();
        let restarted = {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.observe_hub_state(connected_gen.as_deref(), revision)
        };
        {
            let mut status = self
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if changes > 0 {
                status.events_received += changes as u64;
                status.last_event = Some(Instant::now());
            }
            if let Some(revision) = revision {
                status.polled_revision = if restarted {
                    revision
                } else {
                    status.polled_revision.max(revision)
                };
                status.last_poll = Some(Instant::now());
            }
        }
        if let Some(error) = &read.error {
            // Expected for a quiet stream: the read stopped at its deadline. The frames that did
            // arrive are still applied, so a change event that landed just before the stop is not
            // thrown away with the body.
            debug!(%error, stop = read.stop.as_str(), "stonyperms event read stopped early");
        }
        let moved =
            restarted || revision.is_some_and(|revision| revision > self.current_revision());
        let refreshed = if moved {
            self.refresh_all(server).await?
        } else {
            0
        };
        // Transport failures and unexpected hub disconnects usually arrive as a
        // completed BoundedRead rather than Err. Resync after applying any frames
        // so fail-closed command graphs cannot remain stale until the next refresh.
        if event_read_needs_resync(read.stop) {
            self.reload_commands().await;
        }
        Ok(refreshed)
    }

    /// Starts recording permission decisions for `/stonyperms verbose`.
    pub fn start_verbose(&self) {
        self.verbose_recording.store(true, Ordering::Relaxed);
    }

    /// Stops recording and returns how many decisions are held.
    pub fn stop_verbose(&self) -> usize {
        self.verbose_recording.store(false, Ordering::Relaxed);
        self.verbose
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// True while decisions are being recorded.
    #[must_use]
    pub fn is_verbose(&self) -> bool {
        self.verbose_recording.load(Ordering::Relaxed)
    }

    /// Drops every recorded decision.
    pub fn clear_verbose(&self) {
        self.verbose
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Most recent decisions, oldest first, capped at `limit`.
    #[must_use]
    pub fn verbose_entries(&self, limit: usize) -> Vec<VerboseEntry> {
        let log = self
            .verbose
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let skip = log.len().saturating_sub(limit);
        log.iter().skip(skip).cloned().collect()
    }

    /// Stops active verbose recording and encodes buffered checks into a short `SP1E`
    /// encrypted paste URL when `standalone.web_paste_url` is enabled, falling back
    /// cleanly to a portable `/verbose#data=sp1_...` link. Returns `Ok(None)` when empty.
    pub async fn verbose_paste_url(
        &self,
        actor: &str,
        command_alias: &str,
    ) -> stonyperms_core::Result<Option<(String, usize)>> {
        self.verbose_recording.store(false, Ordering::Relaxed);
        let entries = self.verbose_entries(VERBOSE_LIMIT);
        if entries.is_empty() {
            return Ok(None);
        }
        let portable: Vec<PortableVerboseEntry> = entries
            .iter()
            .map(|entry| {
                let origin = entry
                    .contexts
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                PortableVerboseEntry {
                    subject: entry.uuid.to_string(),
                    permission: entry.permission.clone(),
                    result: entry.value.wire().to_owned(),
                    source: entry.source.clone(),
                    origin,
                    timestamp: entry.at.saturating_mul(1000),
                }
            })
            .collect();
        let json_bytes = build_verbose_session_json(actor, command_alias, &portable)?;
        let web_base_url = self.web_base_url();
        let paste_url = if self.is_standalone() {
            self.web_paste_url()
        } else {
            String::new()
        };
        let url = build_session_url(
            &web_base_url,
            &paste_url,
            "/verbose",
            PURPOSE_VERBOSE_SESSION,
            &json_bytes,
        )
        .await?;
        Ok(Some((url, portable.len())))
    }

    /// Stores a dry-run bulk update request behind a short-lived (60s), actor-bound,
    /// one-time confirmation code, enforcing a bounded cap of [`MAX_PENDING_BULK_UPDATES`].
    pub fn store_pending_bulk(&self, actor: &str, request: BulkUpdateRequest) -> String {
        let now = Instant::now();
        let expires_at = now
            .checked_add(Duration::from_secs(PENDING_BULK_TTL_SECONDS))
            .unwrap_or(now);
        let mut pending = self
            .pending_bulk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, entry| now < entry.expires_at);
        while pending.len() >= MAX_PENDING_BULK_UPDATES {
            let Some(oldest) = pending
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(code, _)| code.clone())
            else {
                break;
            };
            pending.remove(&oldest);
        }
        let mut code = Uuid::new_v4().simple().to_string();
        code.truncate(8);
        pending.insert(
            code.clone(),
            PendingBulkUpdate {
                actor: actor.trim().to_ascii_lowercase(),
                request,
                created_at: now,
                expires_at,
            },
        );
        code
    }

    /// Consumes a pending bulk update confirmation code if it exists, is unexpired,
    /// and belongs to `actor`.
    pub fn take_pending_bulk(
        &self,
        actor: &str,
        code: &str,
    ) -> std::result::Result<BulkUpdateRequest, &'static str> {
        let now = Instant::now();
        let normalized_code = code.trim().to_ascii_lowercase();
        let normalized_actor = actor.trim().to_ascii_lowercase();
        let mut pending = self
            .pending_bulk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, entry| now < entry.expires_at);
        let Some(entry) = pending.get(&normalized_code) else {
            return Err("confirmation code not found or expired");
        };
        if entry.actor != normalized_actor {
            return Err("confirmation code belongs to another actor");
        }
        pending
            .remove(&normalized_code)
            .map(|entry| entry.request)
            .ok_or("confirmation code not found or expired")
    }

    /// Records one decision when recording is on. The flag is checked before taking the lock, so
    /// an idle server pays one relaxed load per check.
    fn record_verbose(
        &self,
        uuid: Uuid,
        permission: &str,
        decision: &Decision,
        contexts: &BTreeMap<String, String>,
    ) {
        if !self.is_verbose() {
            return;
        }
        let mut log = self
            .verbose
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if log.len() == VERBOSE_LIMIT {
            log.pop_front();
        }
        log.push_back(VerboseEntry {
            at: time::OffsetDateTime::now_utc().unix_timestamp(),
            uuid,
            permission: permission.to_owned(),
            value: decision.value,
            source: decision.source.clone(),
            contexts: contexts.clone(),
        });
    }

    /// Records the highest hub revision observed by any operation.
    pub fn observe_revision(&self, revision: u64) {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.revision = status.revision.max(revision);
    }

    /// Invalidates or refreshes the cache/display state affected by a user write.
    pub async fn sync_after_user_write(&self, target: &str) {
        if let Some(player) = self.online_player_for_target(target) {
            if let Err(error) = self.refresh_player(&player).await {
                warn!(%error, %target, "stonyperms refresh after IPC write failed");
                return;
            }
            self.update_display_name(&player);
            return;
        }
        if let Ok(uuid) = Uuid::parse_str(target.trim()) {
            self.invalidate_user(uuid);
        }
    }

    /// Invalidates the cache and rebuilds it for online players after a global write.
    pub async fn sync_after_global_write(&self) -> stonyperms_core::Result<()> {
        self.invalidate_all();
        if let Some(server) = &self.server {
            self.refresh_all(server).await?;
        }
        Ok(())
    }

    fn online_player_for_target(&self, target: &str) -> Option<Player> {
        let server = self.server.as_ref()?;
        let target = target.trim();
        if let Ok(uuid) = Uuid::parse_str(target) {
            server
                .get_all_players()
                .into_iter()
                .find(|player| uuid_of(player) == uuid)
        } else {
            server.get_player_by_name(target)
        }
    }

    /// Invalidates one user's cache, used after a user write.
    pub fn invalidate_user(&self, uuid: Uuid) {
        if self.is_standalone() {
            return;
        }
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.invalidate_user(uuid);
    }

    /// Invalidates the whole cache, used after a group or track write.
    pub fn invalidate_all(&self) {
        if self.is_standalone() {
            return;
        }
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.clear();
    }

    /// Refreshes the display name of one online player when `chat.display` is enabled.
    pub fn update_display_name(&self, player: &Player) {
        let contexts = self.contexts_for(player);
        self.update_display_name_with_contexts(player, &contexts);
    }

    /// Refreshes a display name using an explicit context set, for events whose
    /// destination world or gamemode is not yet visible on the player handle.
    pub fn update_display_name_with_contexts(
        &self,
        player: &Player,
        contexts: &BTreeMap<String, String>,
    ) {
        let config = self.config();
        if !config.chat.display {
            return;
        }
        let Some((prefix, suffix)) = self.cached_affixes(uuid_of(player), contexts) else {
            return;
        };
        let name = player.get_name();
        let display = crate::chat::format_display_name(&config, &prefix, &name, &suffix);
        let component =
            pumpkin_plugin_api::TextComponent::from_legacy_string_with_code(&display, '&');
        let json = component.to_json();
        player.set_display_name(component);
        self.display_names
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(uuid_of(player), json);
    }

    /// Restores default names only where the current component is still the exact
    /// JSON this adapter last wrote. Names changed by another plugin are left alone.
    pub fn restore_display_names(&self, server: &Server) {
        let tracked = std::mem::take(
            &mut *self
                .display_names
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (uuid, json) in tracked {
            let (high, low) = uuid.as_u64_pair();
            let Some(player) =
                server.get_player_by_uuid(pumpkin_plugin_api::uuid::Uuid { high, low })
            else {
                continue;
            };
            if player.get_display_name().to_json() == json {
                player.clear_display_name();
            }
        }
    }

    /// Highest revision the cache has accepted.
    fn current_revision(&self) -> u64 {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.revision()
    }

    /// TTL applied when a snapshot does not carry its own, or carries a non-positive one.
    fn refresh_ttl(&self) -> Duration {
        self.config.refresh_interval()
    }

    /// Honours the TTL Gate recommends, falling back to the configured refresh interval.
    ///
    /// Gate's `ttlSeconds` is authoritative when present, because it already reflects
    /// `api_snapshot_ttl_seconds`; the local interval only covers a snapshot without one.
    fn snapshot_ttl(&self, ttl_seconds: i64) -> Duration {
        if ttl_seconds <= 0 {
            return self.refresh_ttl();
        }
        let seconds = u64::try_from(ttl_seconds).unwrap_or(0).max(5);
        Duration::from_secs(seconds)
    }

    fn record_success(&self, refreshed: usize, revision: u64) {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.last_refresh = Some(Instant::now());
        status.last_error = None;
        status.revision = revision;
        if refreshed > 0 {
            status.last_player_count = refreshed;
        }
    }

    fn record_error(&self, error: &Error) {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.last_error = Some(error.to_string());
    }
}

/// Backend dispatch used by the command surface.
///
/// Every method answers with the same typed value the HTTP client would return, so a command
/// handler never branches on the mode. Writes that a local backend cannot represent faithfully
/// return [`Error::Unsupported`] instead of silently storing something different.
impl Runtime {
    /// Fetches `GET /v1/health`, or the local equivalent.
    pub async fn health(&self) -> stonyperms_core::Result<Health> {
        match &self.backend {
            Backend::Bridge(client) => {
                let health = client.health().await?;
                self.observe_revision(health.revision);
                Ok(health)
            }
            Backend::Standalone(local) => Ok(Health {
                status: "ok".to_owned(),
                schema_version: 1,
                revision: local.revision().revision,
                write_enabled: self.config.standalone.write_enabled,
                sse_enabled: false,
            }),
        }
    }

    /// Fetches one page of stored users.
    pub async fn list_users(
        &self,
        group: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> stonyperms_core::Result<stonyperms_core::model::UsersPage> {
        match &self.backend {
            Backend::Bridge(client) => client.list_users(group, limit, offset).await,
            Backend::Standalone(local) => Ok(local.users_page(limit, offset, group)),
        }
    }

    /// Deletes one user record.
    pub async fn delete_user(
        &self,
        id: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.delete_user(id, actor).await.map(mutation),
            Backend::Standalone(local) => local.delete_user(id, actor),
        }
    }

    /// Resolves one user record by UUID or username.
    pub async fn user(&self, id: &str) -> stonyperms_core::Result<UserRecordResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.user(id).await,
            Backend::Standalone(local) => local.user_record(id),
        }
    }

    /// Resolves one user record by username.
    pub async fn user_by_name(
        &self,
        username: &str,
    ) -> stonyperms_core::Result<UserRecordResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.user_by_name(username).await,
            Backend::Standalone(local) => local.user_record(username),
        }
    }

    /// Lists every group.
    pub async fn groups(&self) -> stonyperms_core::Result<serde_json::Value> {
        match &self.backend {
            Backend::Bridge(client) => client.groups().await,
            Backend::Standalone(local) => Ok(local.groups()),
        }
    }

    /// Resolves one group record.
    pub async fn group(&self, name: &str) -> stonyperms_core::Result<GroupRecordResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.group(name).await,
            Backend::Standalone(local) => local.group_record(name),
        }
    }

    /// Lists the members of one group.
    pub async fn group_members(&self, name: &str) -> stonyperms_core::Result<serde_json::Value> {
        match &self.backend {
            Backend::Bridge(client) => client.group_members(name).await,
            Backend::Standalone(local) => local.group_members(name),
        }
    }

    /// Lists every track.
    pub async fn tracks(&self) -> stonyperms_core::Result<serde_json::Value> {
        match &self.backend {
            Backend::Bridge(client) => client.tracks().await,
            Backend::Standalone(local) => Ok(local.tracks()),
        }
    }

    /// Resolves one track record.
    pub async fn track(&self, name: &str) -> stonyperms_core::Result<TrackRecordResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.track(name).await,
            Backend::Standalone(local) => local.track_record(name),
        }
    }

    /// Fetches audit log entries.
    pub async fn logs(&self, query: &str) -> stonyperms_core::Result<serde_json::Value> {
        match &self.backend {
            Backend::Bridge(client) => client.logs(query).await,
            Backend::Standalone(local) => Ok(local.logs(&log_filters(query))),
        }
    }

    /// Searches groups and users for matching nodes.
    pub async fn search(&self, query: &str) -> stonyperms_core::Result<SearchResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.search(query).await,
            Backend::Standalone(local) => Ok(local.search(query)),
        }
    }

    /// Fetches an authoritative check for `/stonyperms check`.
    pub async fn check_authoritative(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> stonyperms_core::Result<CheckResponse> {
        let response = match &self.backend {
            Backend::Bridge(client) => client.check(uuid, permission, contexts).await?,
            Backend::Standalone(local) => local.check(uuid, permission, contexts),
        };
        // A diagnostic check is a check, so it belongs in the verbose buffer too.
        let decision = Decision {
            value: Tri::parse(&response.value),
            source: response.source.clone(),
            node: None,
        };
        self.record_verbose(uuid, permission, &decision, contexts);
        Ok(response)
    }

    /// Fetches an authoritative check for a group through the full engine.
    pub async fn group_check(
        &self,
        name: &str,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> stonyperms_core::Result<CheckResponse> {
        match &self.backend {
            Backend::Standalone(local) => local.group_check(name, permission, contexts),
            Backend::Bridge(client) => {
                let listing = client.groups().await?;
                let revision = listing
                    .get("revision")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let mut groups = BTreeMap::new();
                for value in listing
                    .get("groups")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let group: Group = serde_json::from_value(value.clone()).map_err(|error| {
                        Error::Decode(format!("failed to decode group record: {error}"))
                    })?;
                    let key = group.name.trim().to_ascii_lowercase();
                    if !key.is_empty() {
                        groups.insert(key, group);
                    }
                }
                let engine = LocalEngine::new(
                    DataBundle {
                        groups,
                        ..DataBundle::default()
                    },
                    EngineConfig::from(&self.config.standalone),
                );
                let target = name.trim().to_ascii_lowercase();
                let group = engine
                    .data()
                    .groups
                    .get(&target)
                    .ok_or_else(|| Error::api(404, "group_not_found", "group not found"))?
                    .clone();
                let result = engine.group_permission_value_at(
                    Some(&group),
                    permission,
                    contexts,
                    now_unix(),
                );
                Ok(CheckResponse {
                    value: result.value.wire().to_owned(),
                    source: result.source,
                    revision,
                })
            }
        }
    }

    /// Reloads the backend. A local backend reloads storage; Gate reloads its own state.
    pub async fn reload(&self, actor: Option<&str>) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.reload(actor).await.map(mutation),
            Backend::Standalone(local) => local.reload_from_storage(actor),
        }
    }

    /// Builds the sorted, deduplicated permission vocabulary sent to `POST /v1/backends/catalog`.
    #[must_use]
    pub fn catalog_permissions(&self) -> Vec<String> {
        let mut set = std::collections::BTreeSet::new();
        set.insert(crate::ADMIN_PERMISSION.to_owned());
        set.insert(crate::WRITE_PERMISSION.to_owned());
        set.extend(
            crate::COMMAND_PERMISSIONS
                .iter()
                .map(|node| (*node).to_owned()),
        );
        if let Ok(guard) = self.observed_permissions.read() {
            set.extend(guard.iter().cloned());
        }
        set.extend(self.registered_permissions());
        set.extend(self.stored_permissions());
        set.into_iter().collect()
    }

    /// Reports this adapter's node and context vocabulary so Gate/Velocity can suggest it.
    ///
    /// The push only widens autocomplete and the tree viewer, so a local backend skips it and a
    /// failure is logged rather than fatal.
    pub async fn report_catalog(&self) -> stonyperms_core::Result<serde_json::Value> {
        let Backend::Bridge(client) = &self.backend else {
            return Ok(serde_json::Value::Null);
        };
        self.catalog_dirty.store(false, Ordering::Release);
        let permissions = self.catalog_permissions();
        let config = self.config();
        let mut contexts: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let server_name = config.server_name.trim();
        if !server_name.is_empty() {
            contexts.insert("server".to_owned(), vec![server_name.to_owned()]);
        }
        for (key, value) in &config.chat.contexts {
            contexts.entry(key.clone()).or_default().push(value.clone());
        }
        contexts.insert(
            "dimension-type".to_owned(),
            vec![
                "overworld".to_owned(),
                "the_nether".to_owned(),
                "the_end".to_owned(),
            ],
        );
        contexts.insert(
            "gamemode".to_owned(),
            vec![
                "survival".to_owned(),
                "creative".to_owned(),
                "adventure".to_owned(),
                "spectator".to_owned(),
            ],
        );
        let result = client
            .report_catalog(&config.server_name, &permissions, &contexts)
            .await;
        if result.is_err() {
            self.catalog_dirty.store(true, Ordering::Release);
        }
        result
    }

    /// Pushes the catalog immediately when a newly observed permission has arrived since the last push.
    pub async fn report_catalog_if_dirty(&self) -> stonyperms_core::Result<serde_json::Value> {
        if !self.catalog_dirty.swap(false, Ordering::AcqRel) {
            return Ok(serde_json::Value::Null);
        }
        let result = self.report_catalog().await;
        if result.is_err() {
            self.catalog_dirty.store(true, Ordering::Release);
        }
        result
    }

    /// Moves a user onto `group` through `track`.
    pub async fn set_track(
        &self,
        id: &str,
        track: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .set_user_track(id, track, group, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.set_track(id, track, group, contexts, actor),
        }
    }

    /// Removes a user's track assignment.
    pub async fn clear_track(
        &self,
        id: &str,
        track: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.clear_track_with_contexts(id, track, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a user's track assignment scoped to contexts.
    pub async fn clear_track_with_contexts(
        &self,
        id: &str,
        track: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .clear_user_track_with_contexts(id, track, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.clear_track(id, track, contexts, actor),
        }
    }

    /// Moves a group onto `group` through `track`.
    pub async fn set_group_track(
        &self,
        name: &str,
        track: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .set_group_track(name, track, group, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.set_group_track(name, track, group, contexts, actor)
            }
        }
    }

    /// Removes a group's track assignment.
    pub async fn clear_group_track(
        &self,
        name: &str,
        track: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.clear_group_track_with_contexts(name, track, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a group's track assignment scoped to contexts.
    pub async fn clear_group_track_with_contexts(
        &self,
        name: &str,
        track: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .clear_group_track_with_contexts(name, track, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.clear_group_track(name, track, contexts, actor),
        }
    }

    /// Serializes the local store as Gate's export bundle, for `/stonyperms export`.
    pub fn export_bundle(
        &self,
        exported_by: Option<&str>,
    ) -> stonyperms_core::Result<ExportBundle> {
        match &self.backend {
            Backend::Standalone(local) => local.export_bundle(exported_by),
            Backend::Bridge(_) => Err(Error::Unsupported(bundle_message())),
        }
    }

    /// Loads Gate's export bundle into the local store, for `/stonyperms import`.
    pub fn import_bundle(
        &self,
        bundle: &ExportBundle,
        replace: bool,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<ImportSummary> {
        match &self.backend {
            Backend::Standalone(local) => local.import_bundle(bundle, replace, actor),
            Backend::Bridge(_) => Err(Error::Unsupported(bundle_message())),
        }
    }

    /// Runs a mass update or delete across users and groups.
    pub async fn bulk_update(
        &self,
        request: &BulkUpdateRequest,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<WriteResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.bulk_update(request, actor).await,
            Backend::Standalone(local) => {
                let summary = local.bulk_update(request, actor)?;
                let body = serde_json::to_value(&summary).map_err(|error| {
                    Error::Storage(format!("failed to encode the bulk summary: {error}"))
                })?;
                Ok(WriteResponse {
                    body,
                    revision: summary.revision,
                    replayed: false,
                })
            }
        }
    }

    /// Opens a StonyPermsWeb editor session.
    ///
    /// Bridge mode asks Gate or Velocity for a live session. Standalone mode uploads an
    /// `SP1E` encrypted snapshot to `standalone.web_paste_url` when enabled and falls back
    /// cleanly to a portable `sp1_` snapshot link on any error or when disabled.
    pub async fn create_editor_session(
        &self,
        mut request: serde_json::Value,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<CreatedSession> {
        match &self.backend {
            Backend::Bridge(client) => {
                if let Some(obj) = request.as_object_mut() {
                    self.merge_observed_permissions(obj);
                }
                client.create_editor_session(request, actor).await
            }
            Backend::Standalone(local) => {
                let config = self.config();
                if !config.standalone.write_enabled {
                    return Err(Error::WriteDisabled);
                }
                if let Some(obj) = request.as_object_mut() {
                    let server_name = config.server_name.trim();
                    if !server_name.is_empty() && !obj.contains_key("servers") {
                        obj.insert("servers".to_owned(), serde_json::json!([server_name]));
                    }
                    if !config.chat.contexts.is_empty() && !obj.contains_key("extraContexts") {
                        let extras: BTreeMap<String, Vec<String>> = config
                            .chat
                            .contexts
                            .iter()
                            .map(|(k, v)| (k.clone(), vec![v.clone()]))
                            .collect();
                        obj.insert("extraContexts".to_owned(), serde_json::json!(extras));
                    }
                }
                let plan = request.as_object().map_or_else(
                    || PermissionExtrasPlan {
                        extras: Vec::new(),
                        registry: Vec::new(),
                    },
                    |obj| self.permission_extras_plan(obj),
                );
                let make_request = |registry_limit: usize| {
                    let mut candidate = request.clone();
                    if let Some(obj) = candidate.as_object_mut() {
                        apply_permission_extras_plan(obj, &plan, registry_limit);
                    }
                    candidate
                };
                let prepare =
                    |candidate: &serde_json::Value| local.prepare_editor_session(candidate, actor);
                let mut prepared = prepare(&make_request(plan.registry.len()))?;
                let web_base_url = self.web_base_url();
                let web_paste_url = self.web_paste_url();
                let inline_only = web_paste_url.trim().is_empty();
                if inline_only
                    && prepared.payload_json.len() > MAX_PORTABLE_CODE_BYTES
                    && let Some(fitted) = fit_inline_registry_budget(
                        &request,
                        &plan,
                        prepare,
                        |candidate: &stonyperms_core::local::PreparedEditorSession| {
                            candidate.payload_json.len()
                        },
                    )?
                {
                    prepared = fitted;
                }
                let route = if prepared.target_query.is_empty() {
                    "/editor".to_owned()
                } else {
                    format!(
                        "/editor?target={}",
                        url_escape_simple(&prepared.target_query)
                    )
                };
                let url = match build_session_url(
                    &web_base_url,
                    &web_paste_url,
                    &route,
                    PURPOSE_EDITOR_SESSION,
                    &prepared.payload_json,
                )
                .await
                {
                    Ok(url) => url,
                    Err(error) => {
                        let inline_too_large = matches!(
                            &error,
                            Error::Api { status: 413, code, .. } if code == "payload_too_large"
                        );
                        if !inline_only
                            && inline_too_large
                            && !plan.registry.is_empty()
                            && let Some(fitted) = fit_inline_registry_budget(
                                &request,
                                &plan,
                                prepare,
                                |candidate: &stonyperms_core::local::PreparedEditorSession| {
                                    candidate.payload_json.len()
                                },
                            )?
                        {
                            let route = if fitted.target_query.is_empty() {
                                "/editor".to_owned()
                            } else {
                                format!(
                                    "/editor?target={}",
                                    url_escape_simple(&fitted.target_query)
                                )
                            };
                            let url = encode_inline_fallback_url(
                                &web_base_url,
                                &route,
                                &fitted.payload_json,
                            )?;
                            return Ok(CreatedSession {
                                token: fitted.token,
                                url,
                                apply_code: String::new(),
                                expires_at: fitted.expires_at,
                                live_save: false,
                                count: 0,
                            });
                        }
                        return Err(error);
                    }
                };
                Ok(CreatedSession {
                    token: prepared.token,
                    url,
                    apply_code: String::new(),
                    expires_at: prepared.expires_at,
                    live_save: false,
                    count: 0,
                })
            }
        }
    }

    /// Opens a permission-tree viewer session.
    ///
    /// Standalone mode uploads an `SP1E` encrypted payload when `standalone.web_paste_url`
    /// is enabled and falls back cleanly to a portable `sp1_` link without mutating storage,
    /// so it remains available when `standalone.write_enabled = false`.
    pub async fn create_tree_session(
        &self,
        mut request: serde_json::Value,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<CreatedSession> {
        match &self.backend {
            Backend::Bridge(client) => {
                if let Some(obj) = request.as_object_mut() {
                    self.merge_observed_permissions(obj);
                }
                client.create_tree_session(request, actor).await
            }
            Backend::Standalone(local) => {
                let plan = request.as_object().map_or_else(
                    || PermissionExtrasPlan {
                        extras: Vec::new(),
                        registry: Vec::new(),
                    },
                    |obj| self.permission_extras_plan(obj),
                );
                let make_request = |registry_limit: usize| {
                    let mut candidate = request.clone();
                    if let Some(obj) = candidate.as_object_mut() {
                        apply_permission_extras_plan(obj, &plan, registry_limit);
                    }
                    candidate
                };
                let prepare =
                    |candidate: &serde_json::Value| local.prepare_tree_session(candidate, actor);
                let mut prepared = prepare(&make_request(plan.registry.len()))?;
                let web_base_url = self.web_base_url();
                let web_paste_url = self.web_paste_url();
                let inline_only = web_paste_url.trim().is_empty();
                if inline_only
                    && prepared.payload_json.len() > MAX_PORTABLE_CODE_BYTES
                    && let Some(fitted) = fit_inline_registry_budget(
                        &request,
                        &plan,
                        prepare,
                        |candidate: &stonyperms_core::local::PreparedTreeSession| {
                            candidate.payload_json.len()
                        },
                    )?
                {
                    prepared = fitted;
                }
                let url = match build_session_url(
                    &web_base_url,
                    &web_paste_url,
                    "/tree",
                    PURPOSE_TREE_SESSION,
                    &prepared.payload_json,
                )
                .await
                {
                    Ok(url) => url,
                    Err(error) => {
                        let inline_too_large = matches!(
                            &error,
                            Error::Api { status: 413, code, .. } if code == "payload_too_large"
                        );
                        if !inline_only
                            && inline_too_large
                            && !plan.registry.is_empty()
                            && let Some(fitted) = fit_inline_registry_budget(
                                &request,
                                &plan,
                                prepare,
                                |candidate: &stonyperms_core::local::PreparedTreeSession| {
                                    candidate.payload_json.len()
                                },
                            )?
                        {
                            let url = encode_inline_fallback_url(
                                &web_base_url,
                                "/tree",
                                &fitted.payload_json,
                            )?;
                            return Ok(CreatedSession {
                                token: fitted.token,
                                url,
                                apply_code: String::new(),
                                expires_at: fitted.expires_at,
                                live_save: false,
                                count: fitted.count,
                            });
                        }
                        return Err(error);
                    }
                };
                Ok(CreatedSession {
                    token: prepared.token,
                    url,
                    apply_code: String::new(),
                    expires_at: prepared.expires_at,
                    live_save: false,
                    count: prepared.count,
                })
            }
        }
    }

    /// Applies an encrypted `p1_` paste code or portable `sp1_`/`sp2_` edit code locally or through the hub.
    pub async fn apply_edits(
        &self,
        code: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<WriteResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.apply_edits(code, actor).await,
            Backend::Standalone(local) => {
                if !self.config.standalone.write_enabled {
                    return Err(Error::WriteDisabled);
                }
                let trimmed = code.trim();
                if trimmed.starts_with(APPLY_CODE_PREFIX) {
                    let (id, key) = parse_apply_code(trimmed).ok_or_else(|| {
                        Error::api(
                            400,
                            "invalid_apply_code",
                            "invalid p1_ encrypted apply code",
                        )
                    })?;
                    let raw_paste_url = self.web_paste_url();
                    let paste_url = raw_paste_url.trim().trim_end_matches('/');
                    if paste_url.is_empty() {
                        return Err(Error::api(
                            400,
                            "paste_relay_disabled",
                            "cannot resolve p1_ apply code because standalone.web_paste_url is disabled",
                        ));
                    }
                    let url = format!("{paste_url}/v1/pastes/{id}");
                    let (status, body) = wasi_http::get_binary_capped(
                        &url,
                        PASTE_REQUEST_TIMEOUT,
                        MAX_PASTE_CIPHERTEXT_BYTES,
                    )
                    .await?;
                    let json_bytes = decode_paste_apply_response(status, &body, &key)?;
                    let response = local.apply_editor_json(&json_bytes, actor)?;
                    if let Err(error) =
                        wasi_http::delete_best_effort(&url, PASTE_DELETE_TIMEOUT).await
                    {
                        debug!(%error, paste_id = %id, "best-effort delete of applied paste failed");
                    }
                    return Ok(response);
                }
                local.apply_editor_code(code, actor)
            }
        }
    }

    /// Creates or updates a user record.
    pub async fn ensure_user(
        &self,
        uuid: Option<Uuid>,
        username: &str,
        create_offline: bool,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .ensure_user(uuid, username, create_offline, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.ensure_user(uuid, username, None, create_offline, actor)
            }
        }
    }

    /// Creates or renames an online player record without appending an audit-log entry.
    pub async fn ensure_online_user(
        &self,
        uuid: Uuid,
        username: &str,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .ensure_user(Some(uuid), username, false, None)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.ensure_online_user(uuid, username),
        }
    }

    /// Removes expired temporary entries in standalone mode, returning how many entities changed.
    #[allow(dead_code)]
    pub fn cleanup_expired(&self) -> stonyperms_core::Result<usize> {
        match &self.backend {
            Backend::Bridge(_) => Ok(0),
            Backend::Standalone(local) => local.cleanup_expired(),
        }
    }

    /// Sets or clears one user permission node.
    #[allow(dead_code)]
    pub async fn set_permission(
        &self,
        id: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.set_permission_with_modifier(
            id,
            key,
            value,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
        .await
    }

    /// Sets or clears one user permission node with an explicit temporary collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_permission_with_modifier(
        &self,
        id: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .set_permission_with_modifier(
                    id,
                    key,
                    value,
                    duration_seconds,
                    modifier,
                    contexts,
                    actor,
                )
                .await
                .map(mutation),
            Backend::Standalone(local) => local.set_permission_with_modifier(
                id,
                key,
                value,
                duration_seconds,
                modifier,
                contexts,
                actor,
            ),
        }
    }

    /// Removes one user permission node.
    pub async fn unset_permission(
        &self,
        id: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .unset_permission(id, key, temp_only, contexts, actor)
                .await
                .map(mutation),
            // The local store deletes the matching entry either way; a temp-only delete removes a
            // temporary node and leaves a permanent one alone.
            Backend::Standalone(local) => {
                local.unset_permission_if(id, key, temp_only, contexts, actor)
            }
        }
    }

    /// Adds a parent group to a user.
    // The signature mirrors `StonyPermsClient::add_parent`, minus the idempotency key the
    // console never sets.
    #[allow(clippy::too_many_arguments)]
    pub async fn add_parent(
        &self,
        id: &str,
        group: &str,
        mode: ParentMode,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        set_primary: bool,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .add_parent(
                    id,
                    group,
                    mode,
                    duration_seconds,
                    contexts,
                    set_primary,
                    actor,
                    None,
                )
                .await
                .map(mutation),
            Backend::Standalone(local) => local.add_parent(
                id,
                group,
                mode,
                duration_seconds,
                contexts,
                set_primary,
                actor,
            ),
        }
    }

    /// Removes a parent group from a user.
    #[allow(dead_code)]
    pub async fn remove_parent(
        &self,
        id: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.remove_parent_if(id, group, false, contexts, actor)
            .await
    }

    /// Removes a parent group from a user with optional `tempOnly` filtering.
    pub async fn remove_parent_if(
        &self,
        id: &str,
        group: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .remove_parent_if(id, group, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.remove_parent_if(id, group, temp_only, contexts, actor)
            }
        }
    }

    /// Stores the primary group of a user.
    pub async fn set_primary_group(
        &self,
        id: &str,
        group: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .set_primary_group(id, group, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.set_primary_group(id, group, actor),
        }
    }

    /// Sets one user metadata entry.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_meta(
        &self,
        id: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .set_meta(id, key, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.set_meta(id, key, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Removes user metadata entries.
    pub async fn unset_meta(
        &self,
        id: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .unset_meta(id, key, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.unset_meta_if(id, key, temp_only, contexts, actor),
        }
    }

    /// Adds a user prefix.
    pub async fn add_prefix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .add_prefix(id, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.add_prefix(id, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Sets a user prefix in replace mode, replacing every prefix sharing its contexts.
    pub async fn set_prefix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .set_prefix(id, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.set_prefix(id, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Removes a user prefix at the given priority.
    pub async fn remove_prefix(
        &self,
        id: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.remove_prefix_with_contexts(id, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a user prefix by priority with optional contexts and temporary-only filtering.
    pub async fn remove_prefix_with_contexts(
        &self,
        id: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .remove_prefix_with_contexts(id, priority, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.remove_prefix_match(id, priority, None, temp_only, contexts, actor)
            }
        }
    }

    /// Adds a user suffix.
    pub async fn add_suffix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .add_suffix(id, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.add_suffix(id, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Sets a user suffix in replace mode, replacing every suffix sharing its contexts.
    pub async fn set_suffix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .set_suffix(id, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.set_suffix(id, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Removes a user suffix at the given priority.
    pub async fn remove_suffix(
        &self,
        id: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.remove_suffix_with_contexts(id, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a user suffix by priority with optional contexts and temporary-only filtering.
    pub async fn remove_suffix_with_contexts(
        &self,
        id: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .remove_suffix_with_contexts(id, priority, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.remove_suffix_match(id, priority, None, temp_only, contexts, actor)
            }
        }
    }

    /// Moves a user forward in a track.
    pub async fn promote(
        &self,
        id: &str,
        track: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.promote(id, track, actor).await.map(mutation),
            Backend::Standalone(local) => local.promote(id, track, actor),
        }
    }

    /// Moves a user back in a track.
    pub async fn demote(
        &self,
        id: &str,
        track: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.demote(id, track, actor).await.map(mutation),
            Backend::Standalone(local) => local.demote(id, track, actor),
        }
    }

    /// Clears part of a user record.
    pub async fn clear_user(
        &self,
        id: &str,
        scope: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.clear_user(id, scope, actor).await.map(mutation),
            Backend::Standalone(local) => {
                let scope = ClearScope::parse(scope)?;
                local.clear_user(id, scope, actor)
            }
        }
    }

    /// Creates a group.
    pub async fn create_group(
        &self,
        name: &str,
        weight: i32,
        display_name: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .create_group(name, weight, display_name, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.create_group(name, weight, display_name, actor),
        }
    }

    /// Updates the weight or display name of a group.
    pub async fn patch_group(
        &self,
        name: &str,
        weight: Option<i32>,
        display_name: Option<&str>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .patch_group(name, weight, display_name, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.patch_group(name, weight, display_name, actor),
        }
    }

    /// Deletes a group.
    pub async fn delete_group(
        &self,
        name: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.delete_group(name, actor).await.map(mutation),
            Backend::Standalone(local) => local.delete_group(name, actor),
        }
    }

    /// Renames a group, cascading parent, track, and user references in standalone mode.
    pub async fn rename_group(
        &self,
        old_name: &str,
        new_name: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(_) => Err(Error::Unsupported(
                "renaming a group needs a local store; in bridge mode run /spg group <name> rename on Gate (or /spv on Velocity)"
                    .to_owned(),
            )),
            Backend::Standalone(local) => local.rename_group(old_name, new_name, actor),
        }
    }

    /// Sets or clears one group permission node.
    #[allow(dead_code)]
    pub async fn group_set_permission(
        &self,
        name: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.group_set_permission_with_modifier(
            name,
            key,
            value,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
        .await
    }

    /// Sets or clears one group permission node with an explicit temporary collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub async fn group_set_permission_with_modifier(
        &self,
        name: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_set_permission_with_modifier(
                    name,
                    key,
                    value,
                    duration_seconds,
                    modifier,
                    contexts,
                    actor,
                )
                .await
                .map(mutation),
            Backend::Standalone(local) => local.group_set_permission_with_modifier(
                name,
                key,
                value,
                duration_seconds,
                modifier,
                contexts,
                actor,
            ),
        }
    }

    /// Removes one group permission node.
    pub async fn group_unset_permission(
        &self,
        name: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_unset_permission(name, key, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_unset_permission_if(name, key, temp_only, contexts, actor)
            }
        }
    }

    /// Adds an inheritance link between two groups.
    #[allow(dead_code)]
    pub async fn group_add_parent(
        &self,
        name: &str,
        parent: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.group_add_parent_with_mode(name, parent, ParentMode::Add, 0, contexts, actor)
            .await
    }

    /// Adds an inheritance link between two groups with mode and optional duration.
    #[allow(clippy::too_many_arguments)]
    pub async fn group_add_parent_with_mode(
        &self,
        name: &str,
        parent: &str,
        mode: ParentMode,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_add_parent_with_mode(name, parent, mode, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => local.group_add_parent_with_mode(
                name,
                parent,
                mode,
                duration_seconds,
                contexts,
                actor,
            ),
        }
    }

    /// Removes an inheritance link between two groups.
    #[allow(dead_code)]
    pub async fn group_remove_parent(
        &self,
        name: &str,
        parent: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.group_remove_parent_if(name, parent, false, contexts, actor)
            .await
    }

    /// Removes an inheritance link between two groups with optional `tempOnly` filtering.
    pub async fn group_remove_parent_if(
        &self,
        name: &str,
        parent: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_remove_parent_if(name, parent, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_remove_parent_if(name, parent, temp_only, contexts, actor)
            }
        }
    }

    /// Sets one group metadata entry.
    #[allow(clippy::too_many_arguments)]
    pub async fn group_set_meta(
        &self,
        name: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_set_meta(
                    name,
                    key,
                    value,
                    priority,
                    duration_seconds,
                    contexts,
                    actor,
                )
                .await
                .map(mutation),
            Backend::Standalone(local) => local.group_set_meta(
                name,
                key,
                value,
                priority,
                duration_seconds,
                contexts,
                actor,
            ),
        }
    }

    /// Removes group metadata entries.
    pub async fn group_unset_meta(
        &self,
        name: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_unset_meta(name, key, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_unset_meta_if(name, key, temp_only, contexts, actor)
            }
        }
    }

    /// Adds a group prefix.
    pub async fn group_add_prefix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_add_prefix(name, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_add_prefix(name, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Sets a group prefix in replace mode, replacing every prefix sharing its contexts.
    pub async fn group_set_prefix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_set_prefix(name, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_set_prefix(name, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Removes a group prefix at the given priority.
    pub async fn group_remove_prefix(
        &self,
        name: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.group_remove_prefix_with_contexts(name, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a group prefix by priority with optional contexts and temporary-only filtering.
    pub async fn group_remove_prefix_with_contexts(
        &self,
        name: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_remove_prefix_with_contexts(name, priority, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_remove_prefix_match(name, priority, None, temp_only, contexts, actor)
            }
        }
    }

    /// Adds a group suffix.
    pub async fn group_add_suffix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_add_suffix(name, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_add_suffix(name, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Sets a group suffix in replace mode, replacing every suffix sharing its contexts.
    pub async fn group_set_suffix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_set_suffix(name, value, priority, duration_seconds, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_set_suffix(name, value, priority, duration_seconds, contexts, actor)
            }
        }
    }

    /// Removes a group suffix at the given priority.
    pub async fn group_remove_suffix(
        &self,
        name: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        self.group_remove_suffix_with_contexts(name, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a group suffix by priority with optional contexts and temporary-only filtering.
    pub async fn group_remove_suffix_with_contexts(
        &self,
        name: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client
                .group_remove_suffix_with_contexts(name, priority, temp_only, contexts, actor)
                .await
                .map(mutation),
            Backend::Standalone(local) => {
                local.group_remove_suffix_match(name, priority, None, temp_only, contexts, actor)
            }
        }
    }

    /// Creates a track.
    pub async fn create_track(
        &self,
        name: &str,
        groups: &[String],
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.create_track(name, groups, actor).await.map(mutation),
            Backend::Standalone(local) => local.create_track(name, groups, actor),
        }
    }

    /// Replaces the group list of a track.
    pub async fn put_track(
        &self,
        name: &str,
        groups: &[String],
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.put_track(name, groups, actor).await.map(mutation),
            Backend::Standalone(local) => local.put_track(name, groups, actor),
        }
    }

    /// Renames a track in standalone mode.
    pub async fn rename_track(
        &self,
        old_name: &str,
        new_name: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(_) => Err(Error::Unsupported(
                "renaming a track needs a local store; in bridge mode run /spg track <name> rename on Gate (or /spv on Velocity)"
                    .to_owned(),
            )),
            Backend::Standalone(local) => local.rename_track(old_name, new_name, actor),
        }
    }

    /// Deletes a track.
    pub async fn delete_track(
        &self,
        name: &str,
        actor: Option<&str>,
    ) -> stonyperms_core::Result<MutationResponse> {
        match &self.backend {
            Backend::Bridge(client) => client.delete_track(name, actor).await.map(mutation),
            Backend::Standalone(local) => local.delete_track(name, actor),
        }
    }
}

/// Narrows a write response to the fields the command surface reads.
fn mutation(response: WriteResponse) -> MutationResponse {
    MutationResponse {
        revision: response.revision,
        replayed: response.replayed,
    }
}

/// Message used by the export/import routes, which only a local store can serve.
fn bundle_message() -> String {
    "export and import need a local store; Gate exposes them as file operations on its own host"
        .to_owned()
}

/// Parses the `/v1/logs` query string the command surface builds into local filters.
fn log_filters(query: &str) -> LogFilters {
    let mut filters = LogFilters::default();
    for pair in query.trim().trim_start_matches('?').split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let value = percent_decode(value);
        match key.to_ascii_lowercase().as_str() {
            "limit" => {
                if let Ok(limit) = value.parse::<usize>() {
                    filters.limit = limit;
                }
            }
            "targettype" => filters.target_type = Some(value),
            "target" => filters.target = Some(value),
            "actor" => filters.actor = Some(value),
            _ => {}
        }
    }
    filters
}

/// Decodes `%XX` escapes and `+` separators, matching how `/v1/logs` is encoded.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            out.push(high * 16 + low);
            index += 3;
            continue;
        }
        out.push(if bytes[index] == b'+' {
            b' '
        } else {
            bytes[index]
        });
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_owned())
}

/// Hex digit value, or `None` for anything else.
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Converts a Pumpkin player handle into the UUID used by the Gate API.
#[must_use]
pub(crate) fn uuid_of(player: &Player) -> Uuid {
    let id = player.get_id();
    Uuid::from_u64_pair(id.high, id.low)
}

/// True for Pumpkin operators at permission level 3 or 4.
///
/// Operators are the platform's break-glass authority, matching the admin-node fallback
/// in `PermissionCheck` and the Java siblings' `isOp` checks.
#[must_use]
pub(crate) fn is_operator(player: &Player) -> bool {
    matches!(
        player.get_permission_level(),
        PermissionLevel::Three | PermissionLevel::Four
    )
}

fn decision_for(
    entry: &CachedSnapshot,
    permission: &str,
    contexts: &BTreeMap<String, String>,
) -> Decision {
    stonyperms_core::resolver::resolve(&entry.snapshot, permission, contexts)
}

/// Whether an SSE read ended in a way that can leave command graphs stale.
/// Deadlines and frame caps are intentional bounded reads, not outages.
#[must_use]
pub(crate) const fn event_read_needs_resync(stop: ReadStop) -> bool {
    matches!(stop, ReadStop::Transport | ReadStop::EndOfStream)
}

/// Human-readable Minecraft dimension type for the `dimension-type` context.
///
/// Pumpkin reports namespaced dimension identifiers (`minecraft:the_nether`);
/// Paper and Fabric send the path (`the_nether`, `overworld`, `the_end`), so
/// strip the namespace and normalize the legacy short forms.
#[must_use]
pub(crate) fn dimension_type_name(dimension: &str) -> Option<String> {
    let trimmed = dimension.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = trimmed
        .rsplit_once(':')
        .map(|(_, path)| path)
        .unwrap_or(trimmed);
    let normalized = path.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    Some(match normalized.as_str() {
        "nether" => "the_nether".to_owned(),
        "end" => "the_end".to_owned(),
        other => other.to_owned(),
    })
}

/// Lowercase gamemode name matching Paper/Fabric `gamemode` contexts.
#[must_use]
pub(crate) const fn game_mode_name(mode: GameMode) -> &'static str {
    match mode {
        GameMode::Survival => "survival",
        GameMode::Creative => "creative",
        GameMode::Adventure => "adventure",
        GameMode::Spectator => "spectator",
    }
}

/// Merges the outcomes of the two spellings of one aliased node: a grant in
/// either spelling wins, an explicit deny stands only when neither grants.
pub(crate) fn merge_alias_tri(a: Tri, b: Tri) -> Tri {
    if a == Tri::True || b == Tri::True {
        Tri::True
    } else if a == Tri::False || b == Tri::False {
        Tri::False
    } else {
        Tri::Undefined
    }
}

/// Validates a `POST /v1/pastes` response and returns the relay-assigned paste ID.
fn parse_paste_upload_response(status: u16, body: &[u8]) -> stonyperms_core::Result<String> {
    if (300..400).contains(&status) {
        return Err(Error::api(
            status,
            "paste_redirect_rejected",
            format!("paste relay returned redirect HTTP {status}; redirects are not followed"),
        ));
    }
    if status != 201 {
        return Err(Error::api(
            status,
            "paste_upload_failed",
            format!("paste relay upload returned HTTP {status} (expected 201 Created)"),
        ));
    }
    let parsed: serde_json::Value = serde_json::from_slice(body)
        .map_err(|error| Error::Decode(format!("invalid JSON from paste relay upload: {error}")))?;
    let id = parsed
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    if !is_valid_paste_id(id) {
        return Err(Error::Decode(
            "paste relay returned an invalid paste id".to_owned(),
        ));
    }
    Ok(id.to_owned())
}

/// Validates a `GET /v1/pastes/{id}` response and decrypts an `editor-apply` (`0x02`) envelope.
fn decode_paste_apply_response(
    status: u16,
    body: &[u8],
    key: &[u8; 32],
) -> stonyperms_core::Result<Vec<u8>> {
    if (300..400).contains(&status) {
        return Err(Error::api(
            status,
            "paste_redirect_rejected",
            format!("paste relay returned redirect HTTP {status}; redirects are not followed"),
        ));
    }
    if status == 404 {
        return Err(Error::api(
            404,
            "paste_not_found",
            "encrypted paste not found or expired",
        ));
    }
    if status != 200 {
        return Err(Error::api(
            status,
            "paste_fetch_failed",
            format!("paste relay returned HTTP {status}"),
        ));
    }
    open_envelope(body, key, PURPOSE_EDITOR_APPLY, MAX_PASTE_APPLY_JSON_BYTES)
}

/// Finds the largest optional registry-extra count whose serialized session still fits the
/// inline `#data=sp1_` byte limit. Returns `None` when even the base session (without optional
/// registry additions) is over budget.
fn fit_inline_registry_budget<T>(
    base_request: &serde_json::Value,
    plan: &PermissionExtrasPlan,
    prepare: impl Fn(&serde_json::Value) -> stonyperms_core::Result<T>,
    payload_len: impl Fn(&T) -> usize,
) -> stonyperms_core::Result<Option<T>> {
    if plan.registry.is_empty() {
        return Ok(None);
    }
    let make_request = |registry_limit: usize| {
        let mut candidate = base_request.clone();
        if let Some(obj) = candidate.as_object_mut() {
            apply_permission_extras_plan(obj, plan, registry_limit);
        }
        candidate
    };
    let base = prepare(&make_request(0))?;
    if payload_len(&base) > MAX_PORTABLE_CODE_BYTES {
        return Ok(None);
    }
    let mut low = 0usize;
    let mut high = plan.registry.len();
    let mut best = base;
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let candidate = prepare(&make_request(mid))?;
        if payload_len(&candidate) <= MAX_PORTABLE_CODE_BYTES {
            best = candidate;
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    Ok(Some(best))
}

/// Encodes a session payload as an inline `#data=sp1_...` fallback URL, rejecting payloads
/// that exceed [`MAX_PORTABLE_CODE_BYTES`] so callers never receive a link the browser rejects.
fn encode_inline_fallback_url(
    web_base_url: &str,
    route: &str,
    json_bytes: &[u8],
) -> stonyperms_core::Result<String> {
    if json_bytes.len() > MAX_PORTABLE_CODE_BYTES {
        return Err(Error::api(
            413,
            "payload_too_large",
            format!(
                "session payload ({} bytes) exceeds the {MAX_PORTABLE_CODE_BYTES}-byte inline #data=sp1_ limit; check standalone.web_paste_url, narrow with a filter, or use bridge mode",
                json_bytes.len()
            ),
        ));
    }
    let code = encode_portable_json(json_bytes)?;
    Ok(join_web_path(web_base_url, &format!("{route}#data={code}")))
}

/// Seals and uploads a session payload to `paste_url`, falling back cleanly to `#data=sp1_...` on any error.
async fn build_session_url(
    web_base_url: &str,
    paste_url: &str,
    route: &str,
    purpose: u8,
    json_bytes: &[u8],
) -> stonyperms_core::Result<String> {
    let clean_paste = paste_url.trim().trim_end_matches('/');
    if !clean_paste.is_empty() {
        let uploaded = async {
            let (envelope, key_b64) = seal_envelope(purpose, json_bytes)?;
            let endpoint = format!("{clean_paste}/v1/pastes");
            let (status, body) = wasi_http::post_binary(
                &endpoint,
                envelope,
                "application/octet-stream",
                PASTE_REQUEST_TIMEOUT,
                MAX_PASTE_UPLOAD_RESPONSE_BYTES,
            )
            .await?;
            let id = parse_paste_upload_response(status, &body)?;
            Ok::<String, Error>(build_browser_url(
                web_base_url,
                route,
                &id,
                &key_b64,
                clean_paste,
            ))
        }
        .await;
        match uploaded {
            Ok(url) => return Ok(url),
            Err(error) => {
                warn!(
                    %error,
                    paste_url = %clean_paste,
                    route,
                    "failed to upload SP1E session to paste relay; falling back to inline #data=sp1_ URL"
                );
            }
        }
    }
    encode_inline_fallback_url(web_base_url, route, json_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use stonyperms_core::Transport;
    use stonyperms_core::api::{BoxFuture, HttpRequest, HttpResponse};
    use stonyperms_core::local::bundle as export_file;
    use stonyperms_core::model::{Node, Snapshot, UserInfo};

    const NODE: &str = "test.allow";

    fn config(fail_closed: bool, use_stale: bool) -> Config {
        let mut config = Config::with_defaults();
        config.mode = Mode::Bridge;
        config.bridge.fail_closed = fail_closed;
        config.bridge.use_stale_on_error = use_stale;
        config
    }

    fn snapshot(granted: bool) -> Snapshot {
        Snapshot {
            schema_version: 1,
            revision: 1,
            ttl_seconds: 30,
            user: UserInfo {
                username: "Tester".to_owned(),
                primary_group: "default".to_owned(),
                ..UserInfo::default()
            },
            nodes: if granted {
                vec![Node {
                    key: NODE.to_owned(),
                    value: true,
                    source: "user".to_owned(),
                    user: true,
                    ..Node::default()
                }]
            } else {
                Vec::new()
            },
            ..Snapshot::default()
        }
    }

    /// Builds a runtime whose cache already holds one snapshot for a fixed UUID.
    fn cached(
        config: Config,
        ttl: Duration,
        grace: Duration,
        granted: bool,
    ) -> (Runtime, Uuid, BTreeMap<String, String>) {
        let runtime = Runtime::bridge(config, PathBuf::from("/tmp/stonyperms-test"));
        let uuid = Uuid::from_u64_pair(7, 9);
        let contexts = BTreeMap::new();
        runtime
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .put(uuid, &contexts, snapshot(granted), ttl, grace, None);
        (runtime, uuid, contexts)
    }

    #[test]
    fn fresh_snapshot_answers_from_cache() {
        let (runtime, uuid, contexts) = cached(
            config(true, true),
            Duration::from_secs(60),
            Duration::from_secs(60),
            true,
        );
        let decision = runtime.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::True);
        assert_eq!(decision.source, "user:direct");
    }

    #[test]
    fn a_snapshot_without_the_node_stays_undefined() {
        let (runtime, uuid, contexts) = cached(
            config(true, true),
            Duration::from_secs(60),
            Duration::from_secs(60),
            false,
        );
        let decision = runtime.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::Undefined);
        assert!(!decision.defined());
    }

    #[test]
    fn an_empty_cache_fails_closed() {
        let runtime = Runtime::bridge(config(true, true), PathBuf::from("/tmp/stonyperms-test"));
        let decision = runtime.check_cached(Uuid::from_u64_pair(1, 2), NODE, &BTreeMap::new());
        assert_eq!(decision.value, Tri::False);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }

    #[test]
    fn an_empty_cache_stays_undefined_when_open() {
        let runtime = Runtime::bridge(config(false, true), PathBuf::from("/tmp/stonyperms-test"));
        let decision = runtime.check_cached(Uuid::from_u64_pair(1, 2), NODE, &BTreeMap::new());
        assert_eq!(decision.value, Tri::Undefined);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }

    #[test]
    fn only_interrupted_event_reads_require_command_resync() {
        assert!(event_read_needs_resync(ReadStop::Transport));
        assert!(event_read_needs_resync(ReadStop::EndOfStream));
        assert!(!event_read_needs_resync(ReadStop::Deadline));
        assert!(!event_read_needs_resync(ReadStop::FrameCap));
    }

    #[test]
    fn dimension_and_gamemode_contexts_match_java_spelling() {
        assert_eq!(
            dimension_type_name("minecraft:overworld"),
            Some("overworld".to_owned())
        );
        assert_eq!(
            dimension_type_name("minecraft:the_nether"),
            Some("the_nether".to_owned())
        );
        assert_eq!(
            dimension_type_name("minecraft:the_end"),
            Some("the_end".to_owned())
        );
        assert_eq!(
            dimension_type_name("  Minecraft:Nether "),
            Some("the_nether".to_owned())
        );
        assert_eq!(dimension_type_name("custom:sky"), Some("sky".to_owned()));
        assert_eq!(dimension_type_name("   "), None);
        assert_eq!(dimension_type_name("minecraft:"), None);
        assert_eq!(game_mode_name(GameMode::Survival), "survival");
        assert_eq!(game_mode_name(GameMode::Creative), "creative");
        assert_eq!(game_mode_name(GameMode::Adventure), "adventure");
        assert_eq!(game_mode_name(GameMode::Spectator), "spectator");
    }

    #[test]
    fn player_context_map_includes_server_world_dimension_and_gamemode() {
        let mut settings = config(false, true);
        settings
            .chat
            .contexts
            .insert("region".to_owned(), "eu".to_owned());
        let runtime = Runtime::bridge(settings, PathBuf::from("/tmp/stonyperms-test"));
        let contexts = runtime.contexts_with_parts(
            "world_the_nether",
            "minecraft:the_nether",
            Some(GameMode::Creative),
        );
        assert_eq!(contexts.get("server").map(String::as_str), Some("pumpkin"));
        assert_eq!(contexts.get("region").map(String::as_str), Some("eu"));
        assert_eq!(
            contexts.get("world").map(String::as_str),
            Some("world_the_nether")
        );
        assert_eq!(
            contexts.get("dimension-type").map(String::as_str),
            Some("the_nether")
        );
        assert_eq!(
            contexts.get("gamemode").map(String::as_str),
            Some("creative")
        );
        // Blank world/dimension names are omitted instead of emitting empty contexts.
        let empty = runtime.contexts_with_parts("", "minecraft:", Some(GameMode::Survival));
        assert!(!empty.contains_key("world"));
        assert!(!empty.contains_key("dimension-type"));
        assert_eq!(empty.get("gamemode").map(String::as_str), Some("survival"));
    }

    #[test]
    fn alias_spellings_merge_with_grant_winning() {
        // Either spelling granting wins, whichever side it is on.
        assert_eq!(merge_alias_tri(Tri::True, Tri::Undefined), Tri::True);
        assert_eq!(merge_alias_tri(Tri::Undefined, Tri::True), Tri::True);
        assert_eq!(merge_alias_tri(Tri::True, Tri::False), Tri::True);
        assert_eq!(merge_alias_tri(Tri::False, Tri::True), Tri::True);
        // Without a grant, an explicit deny in either spelling denies.
        assert_eq!(merge_alias_tri(Tri::False, Tri::Undefined), Tri::False);
        assert_eq!(merge_alias_tri(Tri::Undefined, Tri::False), Tri::False);
        assert_eq!(merge_alias_tri(Tri::False, Tri::False), Tri::False);
        // Neither spelling decided stays undefined (host default applies).
        assert_eq!(
            merge_alias_tri(Tri::Undefined, Tri::Undefined),
            Tri::Undefined
        );
    }

    #[test]
    fn a_stale_entry_is_served_only_with_the_stale_policy() {
        let ttl = Duration::ZERO;
        let grace = Duration::from_secs(60);
        let (allowed, uuid, contexts) = cached(config(true, true), ttl, grace, true);
        assert_eq!(allowed.check_cached(uuid, NODE, &contexts).value, Tri::True);

        let (denied, uuid, contexts) = cached(config(true, false), ttl, grace, true);
        let decision = denied.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::False);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }

    #[test]
    fn an_entry_past_the_grace_window_is_unavailable() {
        let (runtime, uuid, contexts) =
            cached(config(true, true), Duration::ZERO, Duration::ZERO, true);
        let decision = runtime.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::False);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }

    /// Polls a future to completion. The standalone dispatch never awaits anything, so the
    /// first poll is always ready.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => unreachable!("the local backend never pends"),
        }
    }

    /// Reads the stored user record, failing the test instead of unwrapping the result.
    fn stored_user(runtime: &Runtime, id: &str) -> serde_json::Value {
        let found = block_on(runtime.user(id));
        assert!(
            found.is_ok(),
            "user record failed: {:?}",
            found.as_ref().err()
        );
        match found {
            Ok(response) => response.user,
            Err(_) => unreachable!("the record was just asserted to resolve"),
        }
    }

    #[test]
    fn standalone_write_toggle_controls_runtime_write_enabled() {
        let directory = std::env::temp_dir().join(format!("stonyperms-runtime-{}", Uuid::new_v4()));
        let mut config = config(false, true);
        config.mode = Mode::Standalone;
        config.standalone.write_enabled = false;
        let runtime = Runtime::standalone(config, directory);
        assert!(
            runtime.is_ok(),
            "standalone runtime failed: {:?}",
            runtime.as_ref().err()
        );
        let Ok(runtime) = runtime else {
            return;
        };
        assert!(!runtime.write_enabled());
        let health = block_on(runtime.health());
        assert!(
            health.is_ok(),
            "standalone health failed: {:?}",
            health.as_ref().err()
        );
        if let Ok(health) = health {
            assert!(!health.write_enabled);
        }
    }

    #[test]
    fn standalone_web_sessions_and_applyedits_work_locally() {
        let directory = std::env::temp_dir().join(format!("stonyperms-runtime-{}", Uuid::new_v4()));
        let mut settings = config(false, true);
        settings.mode = Mode::Standalone;
        settings.standalone.web_base_url = "https://editor.example.com/".to_owned();
        let standalone = Runtime::standalone(settings, directory.clone());
        assert!(
            standalone.is_ok(),
            "standalone runtime failed: {:?}",
            standalone.as_ref().err()
        );
        let Ok(runtime) = standalone else {
            return;
        };

        let created = block_on(runtime.create_group("vip", 50, "", Some("tester")));
        assert!(
            created.is_ok(),
            "creating a group failed: {:?}",
            created.as_ref().err()
        );

        let session = block_on(runtime.create_editor_session(
            serde_json::json!({
                "actor": "Console",
                "commandAlias": "stonyperms",
                "targetType": "all"
            }),
            Some("Console"),
        ));
        assert!(
            session.is_ok(),
            "standalone editor session failed: {:?}",
            session.as_ref().err()
        );
        let Ok(session) = session else {
            return;
        };
        assert!(!session.live_save);
        assert!(
            session
                .url
                .starts_with("https://editor.example.com/editor#data=sp1_")
        );
        let code = session
            .url
            .split_once("#data=")
            .map(|(_, code)| code.to_owned());
        assert!(code.is_some(), "editor URL must carry a portable code");
        let Some(code) = code else {
            return;
        };
        let applied = block_on(runtime.apply_edits(&code, Some("Console")));
        assert!(
            applied.is_ok(),
            "standalone applyedits failed: {:?}",
            applied.as_ref().err()
        );
        if let Ok(applied) = applied {
            assert_eq!(applied.body["applied"], true);
            assert_eq!(applied.body["groupsUpdated"], 0);
        }

        let tree = block_on(runtime.create_tree_session(
            serde_json::json!({
                "actor": "Console",
                "commandAlias": "stonyperms",
                "root": "stonyperms"
            }),
            Some("Console"),
        ));
        assert!(
            tree.is_ok(),
            "standalone tree session failed: {:?}",
            tree.as_ref().err()
        );
        if let Ok(tree) = tree {
            assert!(!tree.live_save);
            assert!(tree.count > 0);
            assert!(
                tree.url
                    .starts_with("https://editor.example.com/tree#data=sp1_")
            );
        }

        let mut readonly = config(false, true);
        readonly.mode = Mode::Standalone;
        readonly.standalone.write_enabled = false;
        let readonly_dir =
            std::env::temp_dir().join(format!("stonyperms-runtime-{}", Uuid::new_v4()));
        let readonly_runtime = Runtime::standalone(readonly, readonly_dir.clone());
        assert!(readonly_runtime.is_ok());
        if let Ok(readonly_runtime) = readonly_runtime {
            assert!(matches!(
                block_on(readonly_runtime.create_editor_session(
                    serde_json::json!({"actor": "Console"}),
                    Some("Console")
                )),
                Err(Error::WriteDisabled)
            ));
            assert!(matches!(
                block_on(readonly_runtime.apply_edits("sp1_abc", Some("Console"))),
                Err(Error::WriteDisabled)
            ));
            let readonly_tree = block_on(
                readonly_runtime
                    .create_tree_session(serde_json::json!({"actor": "Console"}), Some("Console")),
            );
            assert!(
                readonly_tree.is_ok(),
                "read-only standalone tree session should succeed: {:?}",
                readonly_tree.as_ref().err()
            );
        }

        std::fs::remove_dir_all(&directory).ok();
        std::fs::remove_dir_all(&readonly_dir).ok();
    }

    #[test]
    fn standalone_accepts_temporary_parents_and_meta_priority() {
        let directory = std::env::temp_dir().join(format!("stonyperms-runtime-{}", Uuid::new_v4()));
        let mut config = config(false, true);
        config.mode = Mode::Standalone;
        let standalone = Runtime::standalone(config, directory.clone());
        assert!(
            standalone.is_ok(),
            "standalone runtime failed: {:?}",
            standalone.as_ref().err()
        );
        let Ok(runtime) = standalone else {
            return;
        };
        assert!(runtime.is_standalone());

        let uuid = Uuid::from_u64_pair(11, 12);
        let id = uuid.to_string();
        let contexts = BTreeMap::new();
        assert!(block_on(runtime.create_group("vip", 50, "", Some("tester"))).is_ok());

        // A temporary parent used to be refused with `Unsupported` in standalone mode.
        let parent = block_on(runtime.add_parent(
            &id,
            "vip",
            ParentMode::Accumulate,
            3_600,
            &contexts,
            false,
            Some("tester"),
        ));
        assert!(
            parent.is_ok(),
            "a temporary parent must be storable: {:?}",
            parent.as_ref().err()
        );
        let record = stored_user(&runtime, &id);
        assert_eq!(record["parents"][0]["group"], "vip");
        assert!(
            record["parents"][0]["expiry"].as_i64().unwrap_or(0) > 0,
            "the parent link must carry an expiry: {record}"
        );

        // A non-zero metadata priority used to be refused as well.
        let meta =
            block_on(runtime.set_meta(&id, "rank", "gold", Some(9), 0, &contexts, Some("tester")));
        assert!(
            meta.is_ok(),
            "a metadata priority must be storable: {:?}",
            meta.as_ref().err()
        );
        let record = stored_user(&runtime, &id);
        assert_eq!(
            record["metaEntries"][0]["priority"].as_i64().unwrap_or(0),
            9
        );

        let group_meta = block_on(runtime.group_set_meta(
            "vip",
            "tier",
            "gold",
            Some(4),
            0,
            &contexts,
            Some("tester"),
        ));
        assert!(
            group_meta.is_ok(),
            "a group metadata priority must be storable: {:?}",
            group_meta.as_ref().err()
        );

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn standalone_bulk_update_reports_the_gate_shape() {
        let directory = std::env::temp_dir().join(format!("stonyperms-runtime-{}", Uuid::new_v4()));
        let mut config = config(false, true);
        config.mode = Mode::Standalone;
        let standalone = Runtime::standalone(config, directory.clone());
        assert!(
            standalone.is_ok(),
            "standalone runtime failed: {:?}",
            standalone.as_ref().err()
        );
        let Ok(runtime) = standalone else {
            return;
        };

        let uuid = Uuid::from_u64_pair(21, 22);
        let id = uuid.to_string();
        let contexts = BTreeMap::new();
        let set =
            block_on(runtime.set_permission(&id, "kit.old", true, 0, &contexts, Some("tester")));
        assert!(
            set.is_ok(),
            "seeding a node failed: {:?}",
            set.as_ref().err()
        );

        let request = BulkUpdateRequest {
            scope: "users".to_owned(),
            action: "update".to_owned(),
            field: "permission".to_owned(),
            value: "kit.new".to_owned(),
            constraints: Vec::new(),
            dry_run: true,
        };
        let preview = block_on(runtime.bulk_update(&request, Some("tester")));
        assert!(
            preview.is_ok(),
            "a standalone bulk preview must be served locally: {:?}",
            preview.as_ref().err()
        );
        let Ok(preview) = preview else {
            return;
        };
        assert_eq!(preview.body["dryRun"], true);
        assert_eq!(preview.body["groupsChanged"], 0);
        assert_eq!(preview.body["usersChanged"], 1);
        assert_eq!(preview.body["nodesAffected"], 1);
        assert_eq!(preview.revision, preview.body["revision"]);
        assert!(!preview.replayed);
        assert_eq!(
            stored_user(&runtime, &id)["nodes"][0]["key"],
            "kit.old",
            "a preview must not write"
        );

        std::fs::remove_dir_all(&directory).ok();
    }

    /// Walks the sequence `/stonyperms export` and `/stonyperms import` perform: export the
    /// store, write
    /// Gate's bundle under `exports/`, undo a write, then restore it from the file.
    #[test]
    fn standalone_export_and_import_share_gates_bundle() {
        let directory = std::env::temp_dir().join(format!("stonyperms-runtime-{}", Uuid::new_v4()));
        let mut config = config(false, true);
        config.mode = Mode::Standalone;
        let standalone = Runtime::standalone(config, directory.clone());
        assert!(
            standalone.is_ok(),
            "standalone runtime failed: {:?}",
            standalone.as_ref().err()
        );
        let Ok(runtime) = standalone else {
            return;
        };

        let uuid = Uuid::from_u64_pair(31, 32);
        let id = uuid.to_string();
        let contexts = BTreeMap::new();
        let set =
            block_on(runtime.set_permission(&id, "kit.keep", true, 0, &contexts, Some("tester")));
        assert!(
            set.is_ok(),
            "seeding a node failed: {:?}",
            set.as_ref().err()
        );

        let bundle = runtime.export_bundle(Some("Console"));
        assert!(
            bundle.is_ok(),
            "a standalone export must be served locally: {:?}",
            bundle.as_ref().err()
        );
        let Ok(bundle) = bundle else {
            return;
        };
        assert_eq!(bundle.schema_version, 1);
        assert_eq!(bundle.exported_by, "Console");

        let exports = directory.join("exports");
        let written = export_file::write_export(&exports, "backup", &bundle);
        assert!(
            written.is_ok(),
            "writing the bundle failed: {:?}",
            written.as_ref().err()
        );
        let Ok(written) = written else {
            return;
        };
        assert_eq!(written, exports.join("backup.json"));
        let read_back = std::fs::read(&written);
        assert!(
            read_back.is_ok(),
            "reading the bundle back failed: {:?}",
            read_back.as_ref().err()
        );
        let Ok(bytes) = read_back else {
            return;
        };
        let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        assert_eq!(document["schemaVersion"], 1);
        assert_eq!(document["exportedBy"], "Console");
        assert!(document["groups"].is_array());
        assert!(document["logs"].is_null(), "Gate's bundle carries no log");

        // Undo the write, then restore it from the file the way `/stonyperms import` does.
        let unset =
            block_on(runtime.unset_permission(&id, "kit.keep", false, &contexts, Some("tester")));
        assert!(
            unset.is_ok(),
            "unsetting failed: {:?}",
            unset.as_ref().err()
        );
        assert!(stored_user(&runtime, &id)["nodes"].is_null());

        let restored = export_file::read_export(&exports, "backup");
        assert!(
            restored.is_ok(),
            "reading the bundle failed: {:?}",
            restored.as_ref().err()
        );
        let Ok((_, reread)) = restored else {
            return;
        };
        let summary = runtime.import_bundle(&reread, true, Some("Console"));
        assert!(
            summary.is_ok(),
            "importing the bundle failed: {:?}",
            summary.as_ref().err()
        );
        let Ok(summary) = summary else {
            return;
        };
        assert!(summary.replaced);
        assert_eq!(summary.users, 1);
        assert_eq!(stored_user(&runtime, &id)["nodes"][0]["key"], "kit.keep");

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn pending_bulk_codes_are_actor_bound_one_time_and_capped() {
        let directory = std::env::temp_dir().join(format!("stonyperms-pending-{}", Uuid::new_v4()));
        let mut settings = Config {
            mode: Mode::Standalone,
            ..Config::default()
        };
        settings.standalone.storage_dir = directory.join("data").display().to_string();
        let runtime = Runtime::standalone(settings, directory.clone());
        assert!(
            runtime.is_ok(),
            "standalone runtime failed: {:?}",
            runtime.err()
        );
        let Ok(runtime) = runtime else {
            return;
        };

        let req = BulkUpdateRequest {
            scope: "groups".to_owned(),
            action: "delete".to_owned(),
            field: String::new(),
            value: String::new(),
            constraints: Vec::new(),
            dry_run: true,
        };
        let code = runtime.store_pending_bulk("AdminA", req.clone());
        assert!(runtime.take_pending_bulk("AdminB", &code).is_err());
        assert!(runtime.take_pending_bulk("AdminA", &code).is_ok());
        assert!(runtime.take_pending_bulk("AdminA", &code).is_err());

        for i in 0..(MAX_PENDING_BULK_UPDATES + 20) {
            runtime.store_pending_bulk(&format!("actor-{i}"), req.clone());
        }
        let held = runtime
            .pending_bulk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        assert!(held <= MAX_PENDING_BULK_UPDATES);

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn verbose_paste_stops_recording_and_builds_portable_link() {
        let directory = std::env::temp_dir().join(format!("stonyperms-verbose-{}", Uuid::new_v4()));
        let mut settings = Config {
            mode: Mode::Standalone,
            ..Config::default()
        };
        settings.standalone.storage_dir = directory.join("data").display().to_string();
        settings.standalone.web_base_url = "https://editor.example.com".to_owned();
        let runtime = Runtime::standalone(settings, directory.clone());
        assert!(
            runtime.is_ok(),
            "standalone runtime failed: {:?}",
            runtime.err()
        );
        let Ok(runtime) = runtime else {
            return;
        };

        runtime.start_verbose();
        assert!(runtime.is_verbose());
        let uid = Uuid::new_v4();
        let _ = runtime.check_cached(uid, "demo.fly", &BTreeMap::new());
        let pasted = block_on(runtime.verbose_paste_url("Console", "sp"));
        assert!(
            pasted.as_ref().is_ok_and(Option::is_some),
            "expected recorded verbose entries: {:?}",
            pasted
        );
        let Ok(Some(pasted)) = pasted else {
            return;
        };
        assert!(!runtime.is_verbose(), "paste must stop active recording");
        assert_eq!(pasted.1, 1);
        assert!(
            pasted
                .0
                .starts_with("https://editor.example.com/verbose#data=sp1_"),
            "unexpected verbose URL: {}",
            pasted.0
        );

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn paste_upload_response_validates_status_and_id() {
        assert_eq!(
            parse_paste_upload_response(201, br#"{"id":"Ab3xK9mQ2pLw","ttlSeconds":3600}"#).ok(),
            Some("Ab3xK9mQ2pLw".to_owned())
        );
        for (status, body) in [
            (200, br#"{"id":"12345678"}"#.as_slice()),
            (302, br#"{"id":"Ab3xK9mQ2pLw"}"#.as_slice()),
            (307, br#"{"id":"Ab3xK9mQ2pLw"}"#.as_slice()),
            (204, b"".as_slice()),
            (500, br#"{"error":"boom"}"#.as_slice()),
            (201, br#"{"id":"short"}"#.as_slice()),
            (201, br#"{"id":"bad/../id!!"}"#.as_slice()),
            (201, b"not-json".as_slice()),
        ] {
            assert!(
                parse_paste_upload_response(status, body).is_err(),
                "expected rejection for HTTP {status}"
            );
        }
    }

    #[test]
    fn paste_apply_response_validates_status_and_decrypts_sp1e() {
        let json = br#"{"groups":[],"tracks":[],"users":[],"deletedGroups":[],"deletedTracks":[],"deletedUsers":[]}"#;
        let sealed = seal_envelope(PURPOSE_EDITOR_APPLY, json);
        assert!(sealed.is_ok());
        let Ok((envelope, key_b64)) = sealed else {
            return;
        };
        let key = stonyperms_core::local::paste_e2e::decode_base64url_key(&key_b64);
        assert!(key.is_some());
        let Some(key) = key else {
            return;
        };

        assert_eq!(
            decode_paste_apply_response(200, &envelope, &key).ok(),
            Some(json.to_vec())
        );
        assert!(decode_paste_apply_response(404, &envelope, &key).is_err());
        assert!(decode_paste_apply_response(302, &envelope, &key).is_err());
        assert!(decode_paste_apply_response(503, &envelope, &key).is_err());

        // Session envelope (0x01) must fail to decrypt as editor-apply (0x02).
        let session_sealed = seal_envelope(PURPOSE_EDITOR_SESSION, json);
        assert!(session_sealed.is_ok());
        let Ok((session_env, session_key_b64)) = session_sealed else {
            return;
        };
        if let Some(session_key) =
            stonyperms_core::local::paste_e2e::decode_base64url_key(&session_key_b64)
        {
            assert!(decode_paste_apply_response(200, &session_env, &session_key).is_err());
        }
    }

    #[test]
    fn standalone_paste_disabled_and_fallback_paths_work() {
        let directory = std::env::temp_dir().join(format!("stonyperms-paste-{}", Uuid::new_v4()));
        let mut settings = Config {
            mode: Mode::Standalone,
            ..Config::default()
        };
        settings.standalone.storage_dir = directory.join("data").display().to_string();
        settings.standalone.web_base_url = "https://web.example.com".to_owned();
        settings.standalone.web_paste_url = String::new();
        let runtime = Runtime::standalone(settings, directory.clone());
        assert!(runtime.is_ok());
        let Ok(runtime) = runtime else {
            return;
        };

        let editor = block_on(runtime.create_editor_session(serde_json::json!({}), Some("Tester")));
        assert!(editor.is_ok());
        if let Ok(session) = editor {
            assert!(
                session
                    .url
                    .starts_with("https://web.example.com/editor#data=sp1_")
            );
        }

        let tree = block_on(runtime.create_tree_session(serde_json::json!({}), Some("Tester")));
        assert!(tree.is_ok());
        if let Ok(session) = tree {
            assert!(
                session
                    .url
                    .starts_with("https://web.example.com/tree#data=sp1_")
            );
        }

        // Valid p1_ code must fail explicitly when web_paste_url is disabled.
        let valid_p1 = "p1_z4Rm9kLp2Q8v.pa6zhImS5-j9xsvcISo_ABUeY3R5QldYrba7jJGa7_A";
        let disabled_err = block_on(runtime.apply_edits(valid_p1, Some("Tester")));
        assert!(matches!(
            disabled_err,
            Err(Error::Api {
                status: 400,
                ref code,
                ..
            }) if code == "paste_relay_disabled"
        ));

        // Malformed p1_ code must fail with invalid_apply_code.
        let bad_p1 = block_on(runtime.apply_edits("p1_bad.key", Some("Tester")));
        assert!(matches!(
            bad_p1,
            Err(Error::Api {
                status: 400,
                ref code,
                ..
            }) if code == "invalid_apply_code"
        ));

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn inline_fallback_rejects_payloads_over_64_kib() {
        let oversized = vec![b'x'; MAX_PORTABLE_CODE_BYTES + 1];
        let err = encode_inline_fallback_url("https://web.example.com", "/editor", &oversized);
        assert!(matches!(
            err,
            Err(Error::Api {
                status: 413,
                ref code,
                ref message,
            }) if code == "payload_too_large"
                && message.contains("standalone.web_paste_url")
                && message.contains("filter")
                && message.contains("bridge mode")
        ));

        let within = br#"{"groups":[],"tracks":[],"users":[]}"#;
        let ok_url = encode_inline_fallback_url("https://web.example.com", "/editor", within);
        assert!(
            ok_url
                .as_ref()
                .is_ok_and(|u| u.starts_with("https://web.example.com/editor#data=sp1_"))
        );
    }

    #[test]
    fn reload_standalone_config_hot_swaps_web_urls_and_reports_structural_changes() {
        let directory =
            std::env::temp_dir().join(format!("stonyperms-reloadcfg-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).ok();
        let config_path = directory.join("config.toml");
        let initial_toml = r#"
mode = "standalone"
server_name = "pumpkin"

[standalone]
storage_type = "json"
storage_dir = "data"
web_base_url = "https://web-one.example.com"
web_paste_url = "https://paste-one.example.com"
"#;
        assert!(std::fs::write(&config_path, initial_toml).is_ok());
        let loaded = Config::load(&config_path);
        assert!(loaded.is_ok());
        let Ok(loaded) = loaded else {
            return;
        };
        let runtime = Runtime::standalone(loaded, directory.clone());
        assert!(runtime.is_ok());
        let Ok(runtime) = runtime else {
            return;
        };

        assert_eq!(runtime.web_base_url(), "https://web-one.example.com");
        assert_eq!(runtime.web_paste_url(), "https://paste-one.example.com");

        let updated_toml = r#"
mode = "standalone"
server_name = "pumpkin"

[standalone]
storage_type = "json"
storage_dir = "data"
default_group = "member"
web_base_url = "https://web-two.example.com/"
web_paste_url = "https://paste-two.example.com/"
"#;
        assert!(std::fs::write(&config_path, updated_toml).is_ok());
        let summary = runtime.reload_config();
        assert!(summary.is_ok());
        if let Ok(summary) = summary {
            assert!(summary.web_base_url_changed);
            assert!(summary.web_paste_url_changed);
            assert!(
                summary
                    .restart_required_fields
                    .contains(&"standalone.default_group")
            );
        }
        assert_eq!(runtime.web_base_url(), "https://web-two.example.com");
        assert_eq!(runtime.web_paste_url(), "https://paste-two.example.com");

        // Invalid URL must fail reload without clobbering active URLs.
        let invalid_toml = r#"
mode = "standalone"
server_name = "pumpkin"

[standalone]
storage_type = "json"
storage_dir = "data"
web_base_url = "https://web-two.example.com"
web_paste_url = "http://insecure.example.com"
"#;
        assert!(std::fs::write(&config_path, invalid_toml).is_ok());
        assert!(runtime.reload_config().is_err());
        assert_eq!(runtime.web_paste_url(), "https://paste-two.example.com");

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn reload_config_hot_swaps_safe_bridge_settings_and_reports_structural_changes() {
        let directory =
            std::env::temp_dir().join(format!("stonyperms-reloadcfg-bridge-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).ok();
        let config_path = directory.join("config.toml");
        let initial_toml = r#"
mode = "bridge"
server_name = "pumpkin"

[api]
base_url = "http://127.0.0.1:8737"
token = "read-token-0123456789abcdef"

[bridge]
refresh_seconds = 30
fail_closed = true
use_stale_on_error = true
stale_grace_seconds = 300
require_write_node = true
apply_to_ops = true

[standalone]
web_base_url = "https://web-one.example.com"
web_paste_url = "https://paste-one.example.com"

[chat]
enabled = false
format = "{prefix}{name}: {message}"
display = false

[chat.contexts]
region = "old"

[ipc]
allowed_plugins = ["old-plugin"]
write_plugins = ["old-writer"]
"#;
        assert!(std::fs::write(&config_path, initial_toml).is_ok());
        let loaded = Config::load(&config_path);
        assert!(loaded.is_ok());
        let Ok(loaded) = loaded else {
            return;
        };
        let runtime = Runtime::bridge(loaded, directory.clone());

        let updated_toml = r#"
mode = "bridge"
server_name = "pumpkin"

[api]
base_url = "http://127.0.0.1:9999"
token = "read-token-0123456789abcdef"

[bridge]
refresh_seconds = 60
fail_closed = false
use_stale_on_error = false
stale_grace_seconds = 60
require_write_node = false
apply_to_ops = false

[standalone]
web_base_url = "https://web-two.example.com"
web_paste_url = "https://paste-two.example.com"

[chat]
enabled = true
format = "{prefix}<{name}> {message}{suffix}"
display = true

[chat.contexts]
region = "new"

[ipc]
allowed_plugins = ["new-plugin"]
write_plugins = ["new-writer"]
"#;
        assert!(std::fs::write(&config_path, updated_toml).is_ok());
        let summary = runtime.reload_config();
        assert!(summary.is_ok());
        let Ok(summary) = summary else {
            return;
        };
        assert!(summary.web_base_url_changed);
        assert!(summary.web_paste_url_changed);
        assert!(summary.contexts_changed);
        assert!(!summary.display_disabled);
        assert!(summary.applied_fields.contains(&"chat/display"));
        assert!(summary.applied_fields.contains(&"bridge/policy"));
        assert!(summary.applied_fields.contains(&"ipc.allowed_plugins"));
        assert!(summary.applied_fields.contains(&"ipc.write_plugins"));
        assert!(summary.restart_required_fields.contains(&"api.base_url"));
        assert!(
            summary
                .restart_required_fields
                .contains(&"bridge.refresh_seconds")
        );

        let active = runtime.config();
        assert!(active.chat.enabled);
        assert!(active.chat.display);
        assert_eq!(active.chat.format, "{prefix}<{name}> {message}{suffix}");
        assert_eq!(
            active.chat.contexts.get("region").map(String::as_str),
            Some("new")
        );
        assert!(!active.bridge.fail_closed);
        assert!(!active.bridge.use_stale_on_error);
        assert_eq!(active.bridge.stale_grace_seconds, 60);
        assert!(!active.bridge.require_write_node);
        assert!(!active.bridge.apply_to_ops);
        assert!(active.ipc.allows("new-plugin"));
        assert!(!active.ipc.allows("old-plugin"));
        assert!(active.ipc.allows_write("new-writer"));
        assert!(!active.ipc.allows_write("old-writer"));
        // Structural changes are reported, not half-applied to the live client/schedulers.
        assert_eq!(active.api.base_url, "http://127.0.0.1:8737");
        assert_eq!(active.bridge.refresh_seconds, 30);
        assert_eq!(runtime.web_base_url(), "https://web-two.example.com");
        assert_eq!(runtime.web_paste_url(), "https://paste-two.example.com");

        let disabled_toml = updated_toml.replace("display = true", "display = false");
        assert!(std::fs::write(&config_path, disabled_toml).is_ok());
        let disabled_summary = runtime.reload_config();
        assert!(disabled_summary.is_ok());
        let Ok(disabled_summary) = disabled_summary else {
            return;
        };
        assert!(disabled_summary.display_disabled);
        assert!(!runtime.config().chat.display);

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn observed_permissions_flow_into_editor_and_tree_sessions_without_foreign_defaults() {
        let directory =
            std::env::temp_dir().join(format!("sp-obs-sessions-{}", uuid::Uuid::new_v4()));
        assert!(std::fs::create_dir_all(&directory).is_ok());
        let mut config = Config {
            mode: stonyperms_core::config::Mode::Standalone,
            ..Config::default()
        };
        config.standalone.storage_type = "json".to_owned();
        config.standalone.storage_dir = "data".to_owned();
        config.standalone.web_base_url = "https://editor.example.com".to_owned();
        config.standalone.web_paste_url = String::new();
        let runtime = Runtime::standalone(config, directory.clone());
        assert!(runtime.is_ok(), "standalone runtime init failed");
        let Ok(runtime) = runtime else {
            return;
        };
        runtime.record_observed_permission("minecraft:command.teleport");
        runtime.record_observed_permission("myplugin:fly");
        runtime.set_registered_permissions_for_test(&[
            "stonyobelisks:command.menu",
            "stonyobelisks:command.warp",
        ]);
        let stored = block_on(runtime.group_set_permission(
            "default",
            "stored.group.node",
            true,
            0,
            &BTreeMap::new(),
            Some("Tester"),
        ));
        assert!(stored.is_ok(), "stored permission setup failed: {stored:?}");
        assert!(
            runtime
                .known_permissions()
                .contains(&"stored.group.node".to_owned())
        );
        assert!(
            runtime
                .catalog_permissions()
                .contains(&"stonyobelisks:command.menu".to_owned())
        );

        let mut editor_req = serde_json::json!({"extraPermissions": ["declared.node"]});
        if let Some(obj) = editor_req.as_object_mut() {
            runtime.merge_observed_permissions(obj);
        }
        let mut tree_req = serde_json::json!({"root": "."});
        if let Some(obj) = tree_req.as_object_mut() {
            runtime.merge_observed_permissions(obj);
        }
        let Backend::Standalone(local) = &runtime.backend else {
            assert!(matches!(runtime.backend, Backend::Standalone(_)));
            return;
        };
        let prepared_editor = local.prepare_editor_session(&editor_req, Some("Tester"));
        assert!(prepared_editor.is_ok(), "prepare_editor_session failed");
        let Ok(prepared_editor) = prepared_editor else {
            return;
        };
        let editor_json: Result<serde_json::Value, _> =
            serde_json::from_slice(&prepared_editor.payload_json);
        assert!(editor_json.is_ok(), "editor payload json invalid");
        let Ok(editor_json) = editor_json else {
            return;
        };
        let Some(known_arr) = editor_json["knownPermissions"].as_array() else {
            assert!(editor_json["knownPermissions"].is_array());
            return;
        };
        let known: Vec<&str> = known_arr
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        for want in [
            "declared.node",
            "minecraft:command.teleport",
            "myplugin:fly",
            "stonyobelisks:command.menu",
            "stonyobelisks:command.warp",
            "stored.group.node",
            "stonyperms-pumpkin:admin",
        ] {
            assert!(known.contains(&want), "missing {want} in {known:?}");
        }
        for forbidden in [
            "gate.*",
            "gate.command.server",
            "gate.command.ping",
            "minecraft.command.gamemode",
        ] {
            assert!(
                !known.contains(&forbidden),
                "unexpected {forbidden} in {known:?}"
            );
        }

        let prepared_tree = local.prepare_tree_session(&tree_req, Some("Tester"));
        assert!(prepared_tree.is_ok(), "prepare_tree_session failed");
        let Ok(prepared_tree) = prepared_tree else {
            return;
        };
        let tree_json: Result<serde_json::Value, _> =
            serde_json::from_slice(&prepared_tree.payload_json);
        assert!(tree_json.is_ok(), "tree payload json invalid");
        let Ok(tree_json) = tree_json else {
            return;
        };
        let Some(perms_arr) = tree_json["permissions"].as_array() else {
            assert!(tree_json["permissions"].is_array());
            return;
        };
        let perms: Vec<&str> = perms_arr
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        assert!(perms.contains(&"minecraft:command.teleport"));
        assert!(perms.contains(&"myplugin:fly"));
        assert!(perms.contains(&"stonyobelisks:command.menu"));
        assert!(perms.contains(&"stonyobelisks:command.warp"));
        assert!(perms.contains(&"stored.group.node"));
        assert!(!perms.contains(&"gate.command.server"));
        assert!(!perms.contains(&"minecraft.command.gamemode"));

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn catalog_permissions_include_observed_nodes_and_dirty_flag() {
        let config = Config {
            mode: stonyperms_core::config::Mode::Bridge,
            ..Config::default()
        };
        let runtime = Runtime::bridge(config, PathBuf::from("/tmp/sp-catalog-test"));
        runtime.set_registered_permissions_for_test(&[
            "stonyobelisks:command.menu",
            "stonyobelisks:command.warp",
        ]);
        assert!(!runtime.catalog_dirty.load(Ordering::Acquire));
        let initial = runtime.catalog_permissions();
        assert!(initial.contains(&crate::ADMIN_PERMISSION.to_owned()));
        assert!(initial.contains(&crate::WRITE_PERMISSION.to_owned()));
        assert!(initial.contains(&"stonyperms.info".to_owned()));
        assert!(initial.contains(&"stonyperms.check".to_owned()));
        assert!(initial.contains(&"stonyobelisks:command.menu".to_owned()));
        assert!(initial.contains(&"stonyobelisks:command.warp".to_owned()));
        assert!(
            runtime
                .known_permissions()
                .contains(&"stonyobelisks:command.menu".to_owned())
        );

        runtime.record_observed_permission("minecraft:command.advancement");
        runtime.record_observed_permission("myplugin:fly");
        assert!(runtime.catalog_dirty.load(Ordering::Acquire));
        let catalog = runtime.catalog_permissions();
        assert!(catalog.contains(&"minecraft:command.advancement".to_owned()));
        assert!(catalog.contains(&"myplugin:fly".to_owned()));
        assert!(catalog.contains(&crate::ADMIN_PERMISSION.to_owned()));
        assert!(catalog.contains(&"stonyobelisks:command.menu".to_owned()));
    }

    #[test]
    fn registered_permission_nodes_are_sanitized_deduplicated_and_sorted() {
        let permission = |node: &str| Permission {
            node: node.to_owned(),
            description: String::new(),
            default: pumpkin_plugin_api::permission::PermissionDefault::Deny,
            children: Vec::new(),
        };
        let nodes = collect_registered_permission_nodes(vec![
            permission(" stonyobelisks:command.warp "),
            permission("stonyobelisks:command.menu"),
            permission("stonyobelisks:command.menu"),
            permission("   "),
            permission(&"x".repeat(257)),
            permission("bad\nnode"),
        ]);
        assert_eq!(
            nodes,
            vec![
                "stonyobelisks:command.menu".to_owned(),
                "stonyobelisks:command.warp".to_owned(),
            ]
        );
    }

    struct CaptureTransport {
        requests: Mutex<Vec<HttpRequest>>,
        response: Vec<u8>,
    }

    impl Default for CaptureTransport {
        fn default() -> Self {
            Self {
                requests: Mutex::new(Vec::new()),
                response: b"{}".to_vec(),
            }
        }
    }

    impl CaptureTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn responding(body: &str) -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
                response: body.as_bytes().to_vec(),
            })
        }

        fn requests(&self) -> Vec<HttpRequest> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    impl Transport for CaptureTransport {
        fn send<'a>(
            &'a self,
            request: HttpRequest,
        ) -> BoxFuture<'a, stonyperms_core::Result<HttpResponse>> {
            Box::pin(async move {
                self.requests
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(request);
                Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: self.response.clone(),
                })
            })
        }
    }

    #[test]
    fn ipc_revision_tracks_health_and_survives_in_status_and_refusals() {
        let transport = CaptureTransport::responding(
            r#"{"status":"ok","schemaVersion":1,"revision":42,"writeEnabled":false,"sseEnabled":false}"#,
        );
        let mut settings = Config::with_defaults();
        settings.mode = Mode::Bridge;
        settings.api.base_url = "http://127.0.0.1:8737".to_owned();
        settings.api.token = "read-token-0123456789abcdef".to_owned();
        settings.ipc.allowed_plugins = vec!["ipc-probe".to_owned()];
        let mut runtime =
            Runtime::bridge(settings.clone(), PathBuf::from("/tmp/sp-ipc-revision-test"));
        runtime.backend =
            Backend::Bridge(Box::new(StonyPermsClient::new(transport.clone(), settings)));

        let health = block_on(crate::ipc::handle(
            &runtime,
            "ipc-probe",
            br#"{"v":1,"op":"health"}"#,
        ));
        let health: serde_json::Value =
            serde_json::from_slice(&health).unwrap_or(serde_json::Value::Null);
        assert_eq!(health["result"]["revision"], 42);
        assert_eq!(runtime.status().revision, 42);

        let status = block_on(crate::ipc::handle(
            &runtime,
            "ipc-probe",
            br#"{"v":1,"op":"status"}"#,
        ));
        let status: serde_json::Value =
            serde_json::from_slice(&status).unwrap_or(serde_json::Value::Null);
        assert_eq!(status["result"]["revision"], 42);
        assert_eq!(status["revision"], 42);

        let refused = block_on(crate::ipc::handle(
            &runtime,
            "not-allowed",
            br#"{"v":1,"op":"status"}"#,
        ));
        let refused: serde_json::Value =
            serde_json::from_slice(&refused).unwrap_or(serde_json::Value::Null);
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["revision"], 42);
    }

    #[test]
    fn ipc_user_write_invalidates_cached_snapshot() {
        let transport = CaptureTransport::new();
        let mut settings = Config::with_defaults();
        settings.mode = Mode::Bridge;
        settings.api.base_url = "http://127.0.0.1:8737".to_owned();
        settings.api.token = "read-token-0123456789abcdef".to_owned();
        settings.api.write_enabled = true;
        settings.api.write_token = "write-token-0123456789abcdef".to_owned();
        settings.ipc.allowed_plugins = vec!["ipc-probe".to_owned()];
        settings.ipc.write_plugins = vec!["ipc-probe".to_owned()];
        let mut runtime = Runtime::bridge(settings.clone(), PathBuf::from("/tmp/sp-ipc-sync-test"));
        runtime.backend =
            Backend::Bridge(Box::new(StonyPermsClient::new(transport.clone(), settings)));
        let uuid = Uuid::from_u64_pair(0x1234, 0x5678);
        let contexts = BTreeMap::new();
        runtime
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .put(
                uuid,
                &contexts,
                snapshot(true),
                Duration::from_secs(60),
                Duration::from_secs(60),
                None,
            );
        assert_eq!(runtime.cache_len(), 1);
        let request = serde_json::to_vec(&serde_json::json!({
            "v": 1,
            "op": "setPermission",
            "id": uuid.to_string(),
            "key": NODE,
            "value": false,
        }))
        .unwrap_or_default();
        let reply = block_on(crate::ipc::handle(&runtime, "ipc-probe", &request));
        let reply: serde_json::Value =
            serde_json::from_slice(&reply).unwrap_or(serde_json::Value::Null);
        assert_eq!(reply["ok"], true, "IPC write failed: {reply}");
        assert_eq!(
            runtime.cache_len(),
            0,
            "a successful user write must invalidate the cached snapshot"
        );
    }

    fn request_json_strings(request: &HttpRequest, field: &str) -> Option<Vec<String>> {
        let body = request.body.as_ref()?;
        let parsed: serde_json::Value = serde_json::from_slice(body).ok()?;
        Some(
            parsed
                .get(field)?
                .as_array()?
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
                .collect(),
        )
    }

    #[test]
    fn registry_permissions_flow_into_bridge_sessions_catalog_and_suggestions() {
        let transport = CaptureTransport::new();
        let mut settings = Config::with_defaults();
        settings.mode = Mode::Bridge;
        settings.api.base_url = "http://127.0.0.1:8737".to_owned();
        settings.api.token = "read-token-0123456789abcdef".to_owned();
        settings.api.write_enabled = true;
        settings.api.write_token = "write-token-0123456789abcdef".to_owned();
        let mut runtime = Runtime::bridge(settings.clone(), PathBuf::from("/tmp/sp-registry-test"));
        runtime.backend =
            Backend::Bridge(Box::new(StonyPermsClient::new(transport.clone(), settings)));
        runtime.set_registered_permissions_for_test(&[
            "stonyobelisks:command.menu",
            "stonyobelisks:command.warp",
        ]);
        runtime.record_observed_permission("observed.node");

        let editor = block_on(runtime.create_editor_session(
            serde_json::json!({"extraPermissions": ["existing.node"]}),
            Some("Tester"),
        ));
        assert!(
            editor.is_ok(),
            "bridge editor session failed: {:?}",
            editor.as_ref().err()
        );
        let tree =
            block_on(runtime.create_tree_session(serde_json::json!({"root": "."}), Some("Tester")));
        assert!(
            tree.is_ok(),
            "bridge tree session failed: {:?}",
            tree.as_ref().err()
        );
        let catalog = block_on(runtime.report_catalog());
        assert!(
            catalog.is_ok(),
            "bridge catalog report failed: {:?}",
            catalog.as_ref().err()
        );

        let requests = transport.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].url.ends_with("/v1/editor/sessions"));
        let editor_extras = request_json_strings(&requests[0], "extraPermissions");
        assert!(
            editor_extras.is_some(),
            "editor request missing JSON extraPermissions"
        );
        let Some(editor_extras) = editor_extras else {
            return;
        };
        for expected in [
            "existing.node",
            "observed.node",
            "stonyobelisks:command.menu",
            "stonyobelisks:command.warp",
        ] {
            assert!(
                editor_extras.iter().any(|node| node == expected),
                "editor request missing {expected}: {editor_extras:?}"
            );
        }
        let mut unique = editor_extras.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            editor_extras.len(),
            "editor extras duplicated"
        );

        assert!(requests[1].url.ends_with("/v1/tree/sessions"));
        let tree_extras = request_json_strings(&requests[1], "extraPermissions");
        assert!(
            tree_extras.is_some(),
            "tree request missing JSON extraPermissions"
        );
        let Some(tree_extras) = tree_extras else {
            return;
        };
        for expected in [
            "observed.node",
            "stonyobelisks:command.menu",
            "stonyobelisks:command.warp",
        ] {
            assert!(
                tree_extras.iter().any(|node| node == expected),
                "tree request missing {expected}: {tree_extras:?}"
            );
        }

        assert!(requests[2].url.ends_with("/v1/backends/catalog"));
        let reported = request_json_strings(&requests[2], "permissions");
        assert!(
            reported.is_some(),
            "catalog request missing JSON permissions"
        );
        let Some(reported) = reported else {
            return;
        };
        for expected in [
            "observed.node",
            "stonyobelisks:command.menu",
            "stonyobelisks:command.warp",
            crate::ADMIN_PERMISSION,
        ] {
            assert!(
                reported.iter().any(|node| node == expected),
                "catalog report missing {expected}: {reported:?}"
            );
        }
        let suggestions = crate::commands::suggest_permissions_from(
            &runtime.known_permissions(),
            "stonyobelisks:command.",
        );
        assert!(suggestions.contains(&"stonyobelisks:command.menu".to_owned()));
        assert!(suggestions.contains(&"stonyobelisks:command.warp".to_owned()));
    }

    #[test]
    fn registry_fill_preserves_existing_editor_suggestions_before_budget() {
        let directory =
            std::env::temp_dir().join(format!("sp-registry-budget-{}", uuid::Uuid::new_v4()));
        assert!(std::fs::create_dir_all(&directory).is_ok());
        let mut config = Config {
            mode: Mode::Standalone,
            ..Config::default()
        };
        config.standalone.storage_type = "json".to_owned();
        config.standalone.storage_dir = "data".to_owned();
        config.standalone.web_base_url = "https://editor.example.com".to_owned();
        config.standalone.web_paste_url = String::new();
        let runtime = Runtime::standalone(config, directory.clone());
        assert!(runtime.is_ok(), "standalone runtime init failed");
        let Ok(runtime) = runtime else {
            return;
        };
        let registry: Vec<String> = (0..5000)
            .map(|index| format!("aaa:node.{index:04}"))
            .collect();
        let registry_refs: Vec<&str> = registry.iter().map(String::as_str).collect();
        runtime.set_registered_permissions_for_test(&registry_refs);
        runtime.record_observed_permission("zzz.observed.node");
        let stored = block_on(runtime.group_set_permission(
            "default",
            "zzz.stored.node",
            true,
            0,
            &BTreeMap::new(),
            Some("Tester"),
        ));
        assert!(stored.is_ok(), "stored permission setup failed: {stored:?}");

        let mut editor_req = serde_json::json!({"extraPermissions": ["zzz.explicit.node"]});
        if let Some(obj) = editor_req.as_object_mut() {
            runtime.merge_observed_permissions(obj);
        }
        let Backend::Standalone(local) = &runtime.backend else {
            assert!(matches!(runtime.backend, Backend::Standalone(_)));
            return;
        };
        let prepared = local.prepare_editor_session(&editor_req, Some("Tester"));
        assert!(
            prepared.is_ok(),
            "prepare_editor_session failed: {prepared:?}"
        );
        let Ok(prepared) = prepared else {
            return;
        };
        let decoded: Result<serde_json::Value, _> = serde_json::from_slice(&prepared.payload_json);
        assert!(decoded.is_ok(), "editor payload JSON invalid");
        let Ok(decoded) = decoded else {
            return;
        };
        let known: Vec<&str> = decoded["knownPermissions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        for expected in [
            "stonyperms.admin",
            "stonyperms-pumpkin:admin",
            "zzz.stored.node",
            "zzz.explicit.node",
            "zzz.observed.node",
            "aaa:node.0000",
        ] {
            assert!(
                known.contains(&expected),
                "missing preserved suggestion {expected} in {known:?}"
            );
        }
        assert!(
            known.len() <= 5000,
            "knownPermissions exceeded budget: {}",
            known.len()
        );
        assert!(
            !known.contains(&"aaa:node.4999"),
            "registry overflow should be truncated, not displace existing suggestions"
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn large_registry_fits_inline_editor_and_tree_sessions() {
        let directory =
            std::env::temp_dir().join(format!("sp-registry-inline-{}", uuid::Uuid::new_v4()));
        assert!(std::fs::create_dir_all(&directory).is_ok());
        let mut config = Config {
            mode: Mode::Standalone,
            ..Config::default()
        };
        config.standalone.storage_type = "json".to_owned();
        config.standalone.storage_dir = "data".to_owned();
        config.standalone.web_base_url = "https://editor.example.com".to_owned();
        config.standalone.web_paste_url = String::new();
        let runtime = Runtime::standalone(config, directory.clone());
        assert!(runtime.is_ok(), "standalone runtime init failed");
        let Ok(runtime) = runtime else {
            return;
        };
        let registry: Vec<String> = (0..2500)
            .map(|index| format!("demo:command.generated.{index:04}"))
            .collect();
        let registry_refs: Vec<&str> = registry.iter().map(String::as_str).collect();
        runtime.set_registered_permissions_for_test(&registry_refs);

        let editor = block_on(runtime.create_editor_session(
            serde_json::json!({"actor": "Tester", "extraPermissions": ["keep.node"]}),
            Some("Tester"),
        ));
        assert!(
            editor.is_ok(),
            "inline editor session should fit optional registry extras: {:?}",
            editor.as_ref().err()
        );
        if let Ok(session) = editor {
            assert!(!session.token.is_empty());
            assert!(
                session
                    .url
                    .starts_with("https://editor.example.com/editor#data=sp1_")
            );
        }

        let tree = block_on(runtime.create_tree_session(
            serde_json::json!({"actor": "Tester", "root": "."}),
            Some("Tester"),
        ));
        assert!(
            tree.is_ok(),
            "inline tree session should fit optional registry extras: {:?}",
            tree.as_ref().err()
        );
        if let Ok(tree) = tree {
            assert!(!tree.token.is_empty());
            assert!(tree.count > 0);
            assert!(
                tree.url
                    .starts_with("https://editor.example.com/tree#data=sp1_")
            );
        }
        std::fs::remove_dir_all(&directory).ok();
    }
}
