//! TOML configuration and credential resolution.
//!
//! The on-disk shape intentionally follows `stonyperms-java` so operators can
//! copy bridge-mode settings between Paper, Fabric, and Pumpkin with minimal
//! edits.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(feature = "sqlite")]
use crate::local::sqlite::SqliteStorage;
use crate::local::storage::{
    DEFAULT_DATABASE_FILE, DEFAULT_TABLE_PREFIX, JsonStorage, StandaloneStore,
};
use crate::{Error, Result};

/// Operating mode for the adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Evaluate a local JSON backend without Gate.
    #[default]
    Standalone,
    /// Mirror Gate over the scoped HTTP + SSE API.
    Bridge,
}

/// API connection and credential settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ApiConfig {
    /// Gate base URL, e.g. `http://127.0.0.1:8737`.
    pub base_url: String,
    /// Read-tier bearer token. Prefer a token file or environment variable.
    pub token: String,
    /// All resolved read tokens in preference order (rotation file lines).
    /// Populated by [`Config::resolve_tokens`]; empty means fall back to
    /// [`Self::token`] alone (inline TOML token or manually built configs).
    #[serde(skip)]
    pub read_tokens: Vec<String>,
    /// Path to a `0600` read-token file (one token per line, comments and
    /// blank lines skipped, at most 4 tokens like Gate's `LoadTokens`).
    pub token_file: String,
    /// Whether the write tier is enabled.
    pub write_enabled: bool,
    /// Write-tier bearer token. Must differ from the read token.
    pub write_token: String,
    /// All resolved write tokens in preference order (rotation file lines).
    #[serde(skip)]
    pub write_tokens: Vec<String>,
    /// Path to a `0600` write-token file (one token per line, at most 4).
    pub write_token_file: String,
    /// Connect timeout in milliseconds.
    pub connect_timeout_ms: u64,
    /// Standard request timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Whether the adapter polls `/v1/events` instead of relying on the refresh cycle alone.
    pub sse_enabled: bool,
    /// Period of the bounded `/v1/events` read. Floored at 1s.
    pub sse_poll_seconds: u64,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8737".to_owned(),
            token: String::new(),
            read_tokens: Vec::new(),
            token_file: String::new(),
            write_enabled: false,
            write_token: String::new(),
            write_tokens: Vec::new(),
            write_token_file: String::new(),
            connect_timeout_ms: 1_500,
            request_timeout_ms: 2_500,
            sse_enabled: false,
            sse_poll_seconds: 5,
        }
    }
}

/// Maximum tokens honored from one rotation file, matching Gate's `LoadTokens`.
pub const MAX_ROTATION_TOKENS: usize = 4;

impl ApiConfig {
    /// Effective tokens for one tier in preference order: the resolved
    /// rotation list when populated, otherwise the single primary token.
    /// Values are trimmed, blanks dropped, duplicates removed.
    #[must_use]
    pub fn tokens(&self, write: bool) -> Vec<String> {
        let (primary, resolved) = if write {
            (&self.write_token, &self.write_tokens)
        } else {
            (&self.token, &self.read_tokens)
        };
        let mut out: Vec<String> = Vec::new();
        let candidates: Vec<&str> = if resolved.is_empty() {
            vec![primary.as_str()]
        } else {
            resolved.iter().map(String::as_str).collect()
        };
        for raw in candidates {
            let token = raw.trim();
            if !token.is_empty() && !out.iter().any(|existing| existing == token) {
                out.push(token.to_owned());
            }
        }
        if out.is_empty() {
            let token = primary.trim();
            if !token.is_empty() {
                out.push(token.to_owned());
            }
        }
        out
    }
}

/// Bridge-mode connection, cache, and failure policy.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct BridgeSettings {
    /// Canonical hub URL (mirrors `api.base_url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Canonical read token (mirrors `api.token`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Canonical read token file (mirrors `api.token_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_file: Option<String>,
    /// Canonical write toggle (mirrors `api.write_enabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_enabled: Option<bool>,
    /// Canonical write token (mirrors `api.write_token`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_token: Option<String>,
    /// Canonical write token file (mirrors `api.write_token_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_token_file: Option<String>,
    /// Canonical connect timeout in milliseconds (mirrors `api.connect_timeout_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_ms: Option<u64>,
    /// Canonical request timeout in milliseconds (mirrors `api.request_timeout_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_timeout_ms: Option<u64>,
    /// Canonical SSE poll toggle (mirrors `api.sse_enabled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sse_enabled: Option<bool>,
    /// Canonical SSE poll period in seconds (mirrors `api.sse_poll_seconds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sse_poll_seconds: Option<u64>,
    /// Deny bridge-managed nodes when no usable snapshot exists.
    pub fail_closed: bool,
    /// Serve a stale snapshot inside the grace window when Gate is unreachable.
    pub use_stale_on_error: bool,
    /// Periodic full refresh interval.
    pub refresh_seconds: u64,
    /// Extra time after the API TTL during which a snapshot remains usable.
    pub stale_grace_seconds: u64,
    /// Allow operators to pass bridge checks even when the snapshot has no node.
    pub apply_to_ops: bool,
    /// Require `stonyperms-pumpkin:write` to be granted before a player may write.
    ///
    /// On by default, matching both Java siblings, which enforce `stonyperms.write`
    /// unconditionally and with no toggle (`CommandHandler.java` gates every mutating
    /// command on `hasAdminPermission || hasWritePermission`). An undefined node therefore
    /// denies a player write, the same as the siblings; set this to `false` for the older
    /// veto-only behaviour, where only an explicit denial stops a player.
    pub require_write_node: bool,
    /// Default `X-StonyPerms-Actor` for programmatic writes.
    pub default_actor: String,
}

impl Default for BridgeSettings {
    fn default() -> Self {
        Self {
            url: None,
            token: None,
            token_file: None,
            write_enabled: None,
            write_token: None,
            write_token_file: None,
            connect_timeout_ms: None,
            request_timeout_ms: None,
            sse_enabled: None,
            sse_poll_seconds: None,
            fail_closed: true,
            use_stale_on_error: true,
            refresh_seconds: 30,
            stale_grace_seconds: 300,
            apply_to_ops: true,
            require_write_node: true,
            default_actor: "pumpkin".to_owned(),
        }
    }
}

/// Prefix/suffix stacking settings for standalone mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct StackConfig {
    /// Enable prefix stacking.
    pub prefix_enabled: bool,
    /// Spacer before the first prefix.
    pub prefix_start_spacer: String,
    /// Spacer between prefixes.
    pub prefix_mid_spacer: String,
    /// Spacer after the last prefix.
    pub prefix_end_spacer: String,
    /// Enable suffix stacking.
    pub suffix_enabled: bool,
    /// Spacer before the first suffix.
    pub suffix_start_spacer: String,
    /// Spacer between suffixes.
    pub suffix_mid_spacer: String,
    /// Spacer after the last suffix.
    pub suffix_end_spacer: String,
    /// Deduplicate identical affixes.
    pub deduplicate: bool,
}

impl Default for StackConfig {
    fn default() -> Self {
        // Keep these defaults identical to DEFAULT_CONFIG_TEMPLATE and to the Java
        // canonical template: stacking is opt-in, and an existing config without a
        // `[standalone.stack]` section must not silently start concatenating affixes.
        Self {
            prefix_enabled: false,
            prefix_start_spacer: String::new(),
            prefix_mid_spacer: " ".to_owned(),
            prefix_end_spacer: String::new(),
            suffix_enabled: false,
            suffix_start_spacer: String::new(),
            suffix_mid_spacer: " ".to_owned(),
            suffix_end_spacer: String::new(),
            deduplicate: true,
        }
    }
}

/// Storage backend selected by `standalone.storage_type`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StorageType {
    /// The canonical JSON directory, written by this project.
    #[default]
    Json,
    /// A SQLite database file on Gate's relational schema.
    Sqlite,
}

impl StorageType {
    /// Parses a `storage_type` value.
    ///
    /// `json` (or empty) and `sqlite`/`sqlite3` are accepted. `mysql`, `mariadb`, `postgres`
    /// and `postgresql` are rejected with the reason rather than a generic failure: a
    /// `wasm32-wasip3` component imports no `wasi:sockets` interface, so it cannot open a TCP
    /// connection on any host, and no code change here could make those backends work.
    pub fn parse(raw: &str) -> Result<Self> {
        let clean = raw.trim().to_ascii_lowercase();
        match clean.as_str() {
            "" | "json" => Ok(Self::Json),
            "sqlite" | "sqlite3" => Ok(Self::Sqlite),
            "mysql" | "mariadb" | "postgres" | "postgresql" => Err(Error::Unsupported(format!(
                "standalone storage_type '{clean}' needs a TCP connection and this component \
                 imports no wasi:sockets interface, so it cannot be implemented here; run Gate \
                 with that backend and use mode = \"bridge\""
            ))),
            other => Err(Error::Unsupported(format!(
                "unsupported standalone storage_type '{other}' (expected json or sqlite)"
            ))),
        }
    }

    /// Returns the canonical spelling of this backend.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Sqlite => "sqlite",
        }
    }

    /// True when this build can serve the backend.
    ///
    /// The SQLite backend compiles SQLite's C sources, so it lives behind the optional
    /// `sqlite` cargo feature and is reported as unavailable when the feature is off.
    #[must_use]
    pub const fn is_available(self) -> bool {
        match self {
            Self::Json => true,
            Self::Sqlite => cfg!(feature = "sqlite"),
        }
    }
}

/// Canonical `[standalone.database]` settings (mirrors Gate/Java SQLite database config).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct StandaloneDatabaseConfig {
    /// Optional SQLite database path override, relative to `storage_dir` unless absolute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Table prefix for SQLite tables, matching Gate/Java `table_prefix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_prefix: Option<String>,
}

/// Standalone storage settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct StandaloneConfig {
    /// Storage backend: `json` (default) or `sqlite`.
    pub storage_type: String,
    /// Storage directory, relative to the plugin data folder unless absolute.
    pub storage_dir: String,
    /// Legacy alias for `standalone.database.file`.
    pub storage_file: String,
    /// Legacy alias for `standalone.database.table_prefix`.
    pub table_prefix: String,
    /// Canonical `[standalone.database]` section.
    #[serde(default)]
    pub database: StandaloneDatabaseConfig,
    /// Fallback group for synthetic users.
    pub default_group: String,
    /// `stored`, `parents-by-weight`, or `all-parents-by-weight`.
    pub primary_group_calculation: String,
    /// Whether standalone writes are accepted. Set false for read-only standalone.
    pub write_enabled: bool,
    /// Whether standalone administrative mutations append entries to the audit log.
    pub audit_log_enabled: bool,
    /// Fallback StonyPermsWeb origin for portable editor/tree links.
    pub web_base_url: String,
    /// Ephemeral E2E-encrypted paste relay origin (`SP1E`). Set to `""`, `"disabled"`, `"none"`, or `"off"` to disable.
    pub web_paste_url: String,
    /// Interval in seconds between standalone expired-entry cleanup sweeps (`0` disables).
    pub expiry_cleanup_seconds: u64,
    /// Prefix/suffix stacking.
    pub stack: StackConfig,
}

impl Default for StandaloneConfig {
    fn default() -> Self {
        Self {
            storage_type: "json".to_owned(),
            storage_dir: "data".to_owned(),
            storage_file: DEFAULT_DATABASE_FILE.to_owned(),
            table_prefix: DEFAULT_TABLE_PREFIX.to_owned(),
            database: StandaloneDatabaseConfig::default(),
            default_group: "default".to_owned(),
            primary_group_calculation: "stored".to_owned(),
            write_enabled: true,
            audit_log_enabled: true,
            web_base_url: "https://stonyperms.192015145.xyz".to_owned(),
            web_paste_url: crate::local::paste_e2e::DEFAULT_PUBLIC_PASTE_URL.to_owned(),
            expiry_cleanup_seconds: 60,
            stack: StackConfig::default(),
        }
    }
}

/// Canonical `[display]` section (mirrors `chat.display`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct DisplayConfig {
    /// Update the player list display name with the resolved prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Chat and display formatting settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ChatConfig {
    /// Rewrite chat messages with the resolved prefix and suffix.
    pub enabled: bool,
    /// Format string using `{prefix}`, `{name}`, `{suffix}`, and `{message}`.
    pub format: String,
    /// Update the player list display name with the resolved prefix.
    pub display: bool,
    /// Context keys injected into every player evaluation.
    pub contexts: BTreeMap<String, String>,
}

impl Default for ChatConfig {
    // Keep these defaults identical to DEFAULT_CONFIG_TEMPLATE and to the Java
    // canonical template (chat/display default on; an existing config without
    // a `[chat]` section gets Java-backend behaviour instead of silent chat).
    fn default() -> Self {
        Self {
            enabled: true,
            format: "{prefix}{name}{suffix}&r&7: &f{message}".to_owned(),
            display: true,
            contexts: BTreeMap::new(),
        }
    }
}

/// Inter-plugin IPC settings.
///
/// The host delivers an incoming `send-ipc-message` with the sender's plugin id, so consent is a
/// list of names rather than a boolean: a snapshot carries every resolved permission, which makes
/// "allow anyone" impossible to defend. The list is empty by default, and an empty list refuses
/// every caller.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct IpcConfig {
    /// Plugin ids allowed to call the read-only IPC surface.
    pub allowed_plugins: Vec<String>,
    /// Plugin ids allowed to call mutating IPC operations.
    ///
    /// Separate from [`Self::allowed_plugins`] so granting read access never implicitly
    /// grants write access; empty refuses every mutation by default.
    pub write_plugins: Vec<String>,
}

impl IpcConfig {
    /// Returns true when `sender` may call the read-only IPC surface.
    ///
    /// Entries are compared after trimming, because a hand-edited TOML list collects stray spaces,
    /// and blank entries grant nothing. The comparison is otherwise exact: the host reports the
    /// sender's plugin id verbatim, so an entry has to name it exactly.
    #[must_use]
    pub fn allows(&self, sender: &str) -> bool {
        sender_in(&self.allowed_plugins, sender)
    }

    /// Returns true when `sender` may call mutating IPC operations.
    #[must_use]
    pub fn allows_write(&self, sender: &str) -> bool {
        sender_in(&self.write_plugins, sender)
    }
}

/// Exact, trimmed sender match against a configured allowlist; blank entries grant nothing.
fn sender_in(allowed: &[String], sender: &str) -> bool {
    let sender = sender.trim();
    if sender.is_empty() {
        return false;
    }
    allowed.iter().any(|entry| entry.trim() == sender)
}

/// Commented canonical TOML template written on fresh installs.
pub const DEFAULT_CONFIG_TEMPLATE: &str = r#"# =============================================================================
#                           StonyPerms Pumpkin
#       Standalone Permissions Engine & Live HTTP/SSE Bridge Plugin
# =============================================================================

# Schema version matching the unified StonyPerms family TOML layout.
config_version = 2

# Mode:
#   "standalone" (default) - self-contained local JSON/SQLite permissions store + /sp.
#   "bridge"               - syncs live over HTTP + SSE with a Gate or Velocity hub.
mode = "standalone"

# Backend server context name (server=<name>).
server_name = "pumpkin"

# Apply StonyPerms checks to operators too. Set false to leave ops vanilla.
apply_to_ops = true

# Default X-StonyPerms-Actor name for programmatic writes.
default_actor = "pumpkin"

# =============================================================================
# Standalone Engine & Storage (used when mode = "standalone")
# =============================================================================
[standalone]
# Storage backend: "json" (default) or "sqlite" (requires the sqlite build feature).
storage_type = "json"
storage_dir = "data"
default_group = "default"
# Primary group calculation: "stored", "parents-by-weight", or "all-parents-by-weight".
primary_group_calculation = "stored"
# Set write_enabled = false to make standalone mode read-only.
write_enabled = true
# Record administrative mutations in the standalone audit log.
audit_log_enabled = true
# Interval in seconds for sweeping expired temporary entries (0 disables).
expiry_cleanup_seconds = 60
# Static StonyPermsWeb origin used for portable editor/tree links.
web_base_url = "https://stonyperms.192015145.xyz"
# Ephemeral E2E-encrypted paste relay (SP1E) for short editor/tree/verbose URLs and
# short /sp applyedits p1_ codes. Plaintext never leaves the server or browser unencrypted;
# the AES-256-GCM key stays in the URL #fragment. Set to "disabled" (or "") to opt out and
# always emit inline #data=sp1_... links.
web_paste_url = "https://stonyperms-paste.192015145.xyz"

[standalone.database]
file = "stonyperms.db"
table_prefix = "stonyperms_"

[standalone.stack]
prefix_enabled = false
prefix_start_spacer = ""
prefix_mid_spacer = " "
prefix_end_spacer = ""
suffix_enabled = false
suffix_start_spacer = ""
suffix_mid_spacer = " "
suffix_end_spacer = ""
deduplicate = true

# =============================================================================
# Bridge Mode (used when mode = "bridge")
# =============================================================================
[bridge]
# Hub API URL (Gate or Velocity). Prefer loopback or a private network + HTTPS.
url = "http://127.0.0.1:8737"
# Read token resolution order: STONYPERMS_TOKEN env var, bridge.token_file, bridge.token.
token = ""
token_file = ""
# Write-tier mutations (fail-closed by default in bridge mode; requires a distinct write token).
write_enabled = false
# Write token resolution order: STONYPERMS_WRITE_TOKEN env var, bridge.write_token_file, bridge.write_token.
write_token = ""
write_token_file = ""
connect_timeout_ms = 1500
request_timeout_ms = 2500
refresh_seconds = 30
stale_grace_seconds = 300
fail_closed = true
use_stale_on_error = true
require_write_node = true
# Bounded /v1/events SSE polling (WASM opt-in).
sse_enabled = false
sse_poll_seconds = 5

# =============================================================================
# Chat, Display & Inter-Plugin IPC
# =============================================================================
[chat]
enabled = true
format = "{prefix}{name}{suffix}&r&7: &f{message}"

[ipc]
# Plugin ids allowed to query the IPC surface (empty denies all callers).
allowed_plugins = []
# Plugin ids allowed to call mutating IPC operations (empty denies all writes).
write_plugins = []
"#;

/// Root plugin configuration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Config {
    /// Schema version (2 = canonical family layout).
    pub config_version: u32,
    /// Operating mode.
    pub mode: Mode,
    /// Backend name used in StonyPerms contexts.
    pub server_name: String,
    /// Canonical top-level `apply_to_ops` override (mirrors `bridge.apply_to_ops`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_to_ops: Option<bool>,
    /// Canonical top-level `default_actor` override (mirrors `bridge.default_actor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_actor: Option<String>,
    /// Legacy `[api]` HTTP settings (still accepted alongside canonical `[bridge]`).
    pub api: ApiConfig,
    /// Bridge-mode settings (accepts both canonical connection fields and cache policy).
    pub bridge: BridgeSettings,
    /// Standalone settings.
    pub standalone: StandaloneConfig,
    /// Chat formatting settings.
    pub chat: ChatConfig,
    /// Canonical `[display]` settings (mirrors `chat.display`).
    #[serde(default)]
    pub display: DisplayConfig,
    /// Inter-plugin IPC settings.
    pub ipc: IpcConfig,
}

impl Config {
    /// Loads configuration from a TOML file, creating defaults when absent.
    ///
    /// Credentials are resolved after parsing. Token files are resolved relative
    /// to the configuration file's directory.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut config = if path.exists() {
            let text = std::fs::read_to_string(path)
                .map_err(|error| Error::Config(format!("{}: {error}", path.display())))?;
            toml::from_str::<Self>(&text)
                .map_err(|error| Error::Config(format!("{}: {error}", path.display())))?
        } else {
            Self::default()
        };
        config.normalize_canonical();
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        config.resolve_tokens(base)?;
        config.validate()?;
        Ok(config)
    }

    /// Applies canonical family TOML sections (`[bridge]`, `[standalone.database]`, `[display]`,
    /// top-level `apply_to_ops` / `default_actor`) onto the legacy internal fields so both
    /// canonical and legacy config files behave identically at runtime.
    pub fn normalize_canonical(&mut self) {
        if let Some(apply) = self.apply_to_ops {
            self.bridge.apply_to_ops = apply;
        }
        if let Some(ref actor) = self.default_actor {
            let trimmed = actor.trim();
            if !trimmed.is_empty() {
                self.bridge.default_actor = trimmed.to_owned();
            }
        }
        if let Some(ref url) = self.bridge.url {
            self.api.base_url.clone_from(url);
        }
        if let Some(ref token) = self.bridge.token
            && !token.trim().is_empty()
        {
            self.api.token.clone_from(token);
        }
        if let Some(ref token_file) = self.bridge.token_file
            && !token_file.trim().is_empty()
        {
            self.api.token_file.clone_from(token_file);
        }
        if let Some(write_enabled) = self.bridge.write_enabled {
            self.api.write_enabled = write_enabled;
        }
        if let Some(ref write_token) = self.bridge.write_token
            && !write_token.trim().is_empty()
        {
            self.api.write_token.clone_from(write_token);
        }
        if let Some(ref write_token_file) = self.bridge.write_token_file
            && !write_token_file.trim().is_empty()
        {
            self.api.write_token_file.clone_from(write_token_file);
        }
        if let Some(ms) = self.bridge.connect_timeout_ms {
            self.api.connect_timeout_ms = ms;
        }
        if let Some(ms) = self.bridge.request_timeout_ms {
            self.api.request_timeout_ms = ms;
        }
        if let Some(enabled) = self.bridge.sse_enabled {
            self.api.sse_enabled = enabled;
        }
        if let Some(secs) = self.bridge.sse_poll_seconds {
            self.api.sse_poll_seconds = secs;
        }
        if let Some(ref file) = self.standalone.database.file {
            self.standalone.storage_file.clone_from(file);
        }
        if let Some(ref prefix) = self.standalone.database.table_prefix
            && !prefix.trim().is_empty()
        {
            self.standalone.table_prefix.clone_from(prefix);
        }
        if let Some(enabled) = self.display.enabled {
            self.chat.display = enabled;
        }
    }

    /// Writes the commented canonical configuration to a file if it does not exist.
    pub fn ensure_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| Error::Config(error.to_string()))?;
            }
            std::fs::write(path, DEFAULT_CONFIG_TEMPLATE)
                .map_err(|error| Error::Config(format!("{}: {error}", path.display())))?;
        }
        Self::load(path)
    }

    /// Returns a configuration with the Pumpkin defaults populated.
    ///
    /// Fresh installs and existing config files that omit `mode` both default to
    /// `Mode::Standalone` so the plugin loads cleanly without a proxy hub or API token.
    #[must_use]
    pub fn with_defaults() -> Self {
        Self {
            config_version: 2,
            mode: Mode::Standalone,
            server_name: "pumpkin".to_owned(),
            apply_to_ops: None,
            default_actor: None,
            api: ApiConfig::default(),
            bridge: BridgeSettings::default(),
            standalone: StandaloneConfig::default(),
            chat: ChatConfig::default(),
            display: DisplayConfig::default(),
            ipc: IpcConfig::default(),
        }
    }

    /// Resolves credentials in Gate's canonical precedence order: env -> token_file -> inline.
    ///
    /// An explicitly configured token file is authoritative and fails closed when it cannot be
    /// read, even if an inline token is also present.
    pub fn resolve_tokens(&mut self, base_dir: &Path) -> Result<()> {
        if self.mode != Mode::Bridge {
            return Ok(());
        }
        let env_read = env_secret(&[
            "STONYPERMS_TOKEN",
            "STONYPERMS_PUMPKIN_TOKEN",
            "STONYPERMS_BRIDGE_TOKEN",
        ]);
        if !env_read.is_empty() {
            self.api.token = env_read;
            self.api.read_tokens = vec![self.api.token.clone()];
        } else if !self.api.token_file.trim().is_empty() {
            self.api.read_tokens = read_secrets(base_dir, &self.api.token_file)?;
            self.api.token = self.api.read_tokens.first().cloned().unwrap_or_default();
        }

        if self.api.write_enabled {
            let env_write = env_secret(&[
                "STONYPERMS_WRITE_TOKEN",
                "STONYPERMS_PUMPKIN_WRITE_TOKEN",
                "STONYPERMS_BRIDGE_WRITE_TOKEN",
            ]);
            if !env_write.is_empty() {
                self.api.write_token = env_write;
                self.api.write_tokens = vec![self.api.write_token.clone()];
            } else if !self.api.write_token_file.trim().is_empty() {
                self.api.write_tokens = read_secrets(base_dir, &self.api.write_token_file)?;
                self.api.write_token = self.api.write_tokens.first().cloned().unwrap_or_default();
            }
        }
        Ok(())
    }

    /// Validates the configuration and normalizes the base URL.
    pub fn validate(&mut self) -> Result<()> {
        self.api.base_url = self.api.base_url.trim().trim_end_matches('/').to_owned();
        if self.server_name.trim().is_empty() {
            return Err(Error::Config("server_name must not be empty".to_owned()));
        }
        let static_contexts = self
            .chat
            .contexts
            .keys()
            .filter(|key| {
                !matches!(
                    key.as_str(),
                    "server" | "world" | "dimension-type" | "gamemode"
                )
            })
            .count();
        if static_contexts > 12 {
            return Err(Error::Config(format!(
                "chat.contexts accepts at most 12 distinct non-built-in keys (found {static_contexts}); the Gate context budget is 16 entries including server, world, dimension-type, and gamemode"
            )));
        }
        if self.mode == Mode::Bridge {
            validate_base_url(&self.api.base_url)?;
            validate_token(&self.api.token, "bridge read token")?;
            for token in &self.api.read_tokens {
                validate_token(token, "bridge read token")?;
            }
            if self.api.write_enabled {
                validate_token(&self.api.write_token, "bridge write token")?;
                for token in &self.api.write_tokens {
                    validate_token(token, "bridge write token")?;
                }
                let read_tokens = self.api.tokens(false);
                let overlap = self
                    .api
                    .tokens(true)
                    .iter()
                    .any(|token| read_tokens.contains(token));
                if overlap {
                    return Err(Error::Config(
                        "read and write tokens must be distinct".to_owned(),
                    ));
                }
            }
        }
        if self.standalone.default_group.trim().is_empty() {
            return Err(Error::Config(
                "standalone.default_group must not be empty".to_owned(),
            ));
        }
        self.standalone.default_group = self.standalone.default_group.trim().to_ascii_lowercase();
        let primary_calc = self
            .standalone
            .primary_group_calculation
            .trim()
            .to_ascii_lowercase();
        self.standalone.primary_group_calculation = match primary_calc.as_str() {
            "" | "stored" => "stored".to_owned(),
            "parents-by-weight" | "all-parents-by-weight" => primary_calc,
            other => {
                return Err(Error::Config(format!(
                    "standalone.primary_group_calculation '{other}' must be stored, parents-by-weight, or all-parents-by-weight"
                )));
            }
        };
        self.standalone.web_base_url = self
            .standalone
            .web_base_url
            .trim()
            .trim_end_matches('/')
            .to_owned();
        if self.standalone.web_base_url.is_empty() {
            self.standalone.web_base_url = "https://stonyperms.192015145.xyz".to_owned();
        }
        if self.standalone.web_base_url.contains(['?', '#']) {
            return Err(Error::Config(
                "standalone.web_base_url must not contain a query or fragment".to_owned(),
            ));
        }
        validate_base_url_named(&self.standalone.web_base_url, "standalone.web_base_url")?;
        self.standalone.web_paste_url =
            crate::local::paste_e2e::normalize_paste_url(&self.standalone.web_paste_url)?;
        let storage_type = StorageType::parse(&self.standalone.storage_type)?;
        if !storage_type.is_available() {
            return Err(Error::Unsupported(format!(
                "standalone storage_type '{}' is not available in this build: rebuild with the \
                 `sqlite` cargo feature",
                storage_type.as_str()
            )));
        }
        if storage_type == StorageType::Sqlite {
            // The prefix is validated here as well so a typo fails at load, not on the first
            // write, and so two components cannot silently disagree about the schema name.
            #[cfg(feature = "sqlite")]
            crate::local::sqlite::validate_table_prefix(&self.standalone.table_prefix)?;
        }
        self.standalone.storage_type = storage_type.as_str().to_owned();
        Ok(())
    }

    /// Returns the configured read timeout.
    #[must_use]
    pub fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.api.request_timeout_ms.max(250))
    }

    /// Returns the configured refresh interval.
    #[must_use]
    pub fn refresh_interval(&self) -> Duration {
        Duration::from_secs(self.bridge.refresh_seconds.max(5))
    }

    /// Returns the configured bounded event-poll interval, floored at 1s.
    ///
    /// This is also the read deadline: a poll must finish before the next one
    /// starts, or the plugin would hold two response bodies at once.
    #[must_use]
    pub fn sse_poll_interval(&self) -> Duration {
        Duration::from_secs(self.api.sse_poll_seconds.max(1))
    }

    /// Returns the configured stale grace window.
    #[must_use]
    pub fn stale_grace(&self) -> Duration {
        Duration::from_secs(self.bridge.stale_grace_seconds)
    }

    /// Resolves the standalone storage directory against the plugin data folder.
    #[must_use]
    pub fn storage_dir(&self, data_folder: &Path) -> PathBuf {
        let path = Path::new(&self.standalone.storage_dir);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            data_folder.join(path)
        }
    }

    /// Resolves the SQLite database file against the storage directory.
    ///
    /// An empty `standalone.storage_file` falls back to [`DEFAULT_DATABASE_FILE`], the name
    /// Gate uses, so pointing both components at the same `storage_dir` opens the same file.
    #[must_use]
    pub fn storage_file(&self, data_folder: &Path) -> PathBuf {
        let directory = self.storage_dir(data_folder);
        let file = self.standalone.storage_file.trim();
        if file.is_empty() {
            return directory.join(DEFAULT_DATABASE_FILE);
        }
        let path = Path::new(file);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            directory.join(path)
        }
    }

    /// Opens the standalone store `storage_type` selects.
    ///
    /// `json` opens (and creates) the storage directory; `sqlite` opens the database file,
    /// applies Gate's schema, and records the schema version. Seeding the canonical defaults
    /// stays with the backend, so opening a store never writes records by itself.
    pub fn open_store(&self, data_folder: &Path) -> Result<StandaloneStore> {
        match StorageType::parse(&self.standalone.storage_type)? {
            StorageType::Json => Ok(StandaloneStore::Json(JsonStorage::open(
                self.storage_dir(data_folder),
            )?)),
            StorageType::Sqlite => self.open_sqlite_store(data_folder),
        }
    }

    /// Opens the SQLite database Gate and the Java bridge also read.
    #[cfg(feature = "sqlite")]
    fn open_sqlite_store(&self, data_folder: &Path) -> Result<StandaloneStore> {
        Ok(StandaloneStore::Sqlite(SqliteStorage::with_prefix(
            self.storage_file(data_folder),
            &self.standalone.table_prefix,
        )?))
    }

    /// Reports the missing feature instead of failing at a `cfg`-less call site.
    #[cfg(not(feature = "sqlite"))]
    fn open_sqlite_store(&self, _data_folder: &Path) -> Result<StandaloneStore> {
        Err(Error::Unsupported(
            "standalone storage_type 'sqlite' requires a build with the `sqlite` cargo feature"
                .to_owned(),
        ))
    }

    /// Returns the path a standalone store occupies, for `/stonyperms status`.
    ///
    /// The database file for `storage_type = "sqlite"`, otherwise the JSON directory.
    #[must_use]
    pub fn storage_source(&self, data_folder: &Path) -> PathBuf {
        match StorageType::parse(&self.standalone.storage_type) {
            Ok(StorageType::Sqlite) => self.storage_file(data_folder),
            _ => self.storage_dir(data_folder),
        }
    }
}

fn validate_base_url(url: &str) -> Result<()> {
    validate_base_url_named(url, "api.base_url")
}

/// Returns true when `url` uses plain `http://` to a host outside loopback
/// (`localhost`, `127.0.0.0/8`, or `::1`).
#[must_use]
pub fn is_non_loopback_plain_http(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(rest) = trimmed.strip_prefix("http://").or_else(|| {
        trimmed
            .get(..7)
            .filter(|prefix| prefix.eq_ignore_ascii_case("http://"))
            .and_then(|_| trimmed.get(7..))
    }) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_part)| host_part);
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket
            .split_once(']')
            .map_or(after_bracket, |(h, _)| h)
    } else if let Some((h, _)) = authority.rsplit_once(':') {
        h
    } else {
        authority
    };
    let lower = host.trim().to_ascii_lowercase();
    if lower == "localhost" {
        return false;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        return !ip.is_loopback();
    }
    true
}

fn validate_base_url_named(url: &str, label: &str) -> Result<()> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| Error::Config(format!("{label} must start with http:// or https://")))?;
    if url.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err(Error::Config(format!(
            "{label} must not contain whitespace or control characters"
        )));
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err(Error::Config(format!("{label} must include a host")));
    }
    let (host, port_opt) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((h, tail)) = after_bracket.split_once(']') else {
            return Err(Error::Config(format!("{label} has unclosed IPv6 bracket")));
        };
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return Err(Error::Config(format!("{label} has invalid IPv6 authority")));
        };
        (h, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    if host.is_empty() {
        return Err(Error::Config(format!("{label} must include a host")));
    }
    if let Some(port_str) = port_opt {
        let port: u16 = port_str
            .parse()
            .map_err(|_| Error::Config(format!("{label} has invalid port '{port_str}'")))?;
        if port == 0 {
            return Err(Error::Config(format!("{label} port must be 1..=65535")));
        }
    }
    Ok(())
}

fn validate_token(raw: &str, label: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.len() < 16 {
        return Err(Error::Config(format!(
            "{label} must be at least 16 characters"
        )));
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err(Error::Config(format!(
            "{label} must not contain whitespace or control characters"
        )));
    }
    Ok(())
}

/// Reads a rotation token file: every non-blank, non-comment line is one
/// token, in file order, capped at [`MAX_ROTATION_TOKENS`] like Gate.
fn read_secrets(base_dir: &Path, configured: &str) -> Result<Vec<String>> {
    let path = Path::new(configured);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|error| Error::Config(format!("{}: {error}", path.display())))?;
    let mut tokens: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !tokens.iter().any(|existing| existing == line) {
            tokens.push(line.to_owned());
        }
        if tokens.len() >= MAX_ROTATION_TOKENS {
            break;
        }
    }
    if tokens.is_empty() {
        return Err(Error::Config(format!(
            "{} does not contain a token",
            path.display()
        )));
    }
    Ok(tokens)
}

fn env_secret(names: &[&str]) -> String {
    for name in names {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim().to_owned();
            if !value.is_empty() {
                return value;
            }
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_context_budget_preserves_four_builtin_entries() {
        let mut config = Config::with_defaults();
        for index in 0..12 {
            config
                .chat
                .contexts
                .insert(format!("custom{index}"), "value".to_owned());
        }
        for builtin in ["server", "world", "dimension-type", "gamemode"] {
            config
                .chat
                .contexts
                .insert(builtin.to_owned(), "builtin".to_owned());
        }
        assert!(config.validate().is_ok());

        config
            .chat
            .contexts
            .insert("custom12".to_owned(), "value".to_owned());
        let result = config.validate();
        assert!(
            result.is_err(),
            "13 static keys plus four built-ins exceeds 16"
        );
        let Err(error) = result else {
            return;
        };
        assert!(error.to_string().contains("12"), "{error}");
    }

    #[test]
    fn generated_template_does_not_override_chat_display_precedence() {
        let parsed = toml::from_str::<Config>(DEFAULT_CONFIG_TEMPLATE);
        assert!(parsed.is_ok());
        let Ok(parsed) = parsed else {
            return;
        };
        assert!(parsed.chat.display, "chat/display defaults remain enabled");
        assert!(
            parsed.display.enabled.is_none(),
            "the generated file must not override an explicit chat.display edit"
        );
    }

    #[test]
    fn the_event_poll_is_opt_in_with_a_floored_interval() {
        let config = Config::default();
        assert!(
            !config.api.sse_enabled,
            "the polling refresh is the default path"
        );
        assert_eq!(config.api.sse_poll_seconds, 5);
        assert_eq!(config.sse_poll_interval(), Duration::from_secs(5));

        let mut config = Config::default();
        config.api.sse_poll_seconds = 0;
        assert_eq!(
            config.sse_poll_interval(),
            Duration::from_secs(1),
            "an event poll faster than one second cannot finish before the next starts"
        );
    }

    #[test]
    fn a_config_file_without_the_event_keys_still_loads() {
        let mut config: Config = toml::from_str(
            r#"
            server_name = "pumpkin-test"

            [api]
            base_url = "http://127.0.0.1:8737"
            token = "0123456789abcdef"
            "#,
        )
        .unwrap_or_default();

        assert!(config.validate().is_ok());
        assert_eq!(config.mode, Mode::Standalone);
        assert!(!config.api.sse_enabled);
        assert_eq!(config.api.sse_poll_seconds, 5);
    }

    #[test]
    fn ensure_file_creates_standalone_config_that_loads_without_tokens()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");

        let cfg = Config::ensure_file(&path)?;
        assert_eq!(cfg.mode, Mode::Standalone);
        assert_eq!(cfg.server_name, "pumpkin");
        assert!(path.exists());
        let written = std::fs::read_to_string(&path)?;
        assert!(written.contains("mode = \"standalone\""));
        Ok(())
    }

    #[test]
    fn rejects_write_without_distinct_token() {
        let mut config = Config::with_defaults();
        config.mode = Mode::Bridge;
        config.api.token = "0123456789abcdef".to_owned();
        config.api.write_enabled = true;
        config.api.write_token = "0123456789abcdef".to_owned();
        assert!(config.validate().is_err());
    }

    #[test]
    fn normalizes_base_url() {
        let mut config = Config::with_defaults();
        config.api.token = "0123456789abcdef".to_owned();
        config.api.base_url = "http://127.0.0.1:8737/".to_owned();
        assert!(config.validate().is_ok());
        assert_eq!(config.api.base_url, "http://127.0.0.1:8737");
    }

    #[test]
    fn json_and_sqlite_are_the_only_supported_storage_types() {
        assert_eq!(StorageType::parse("").ok(), Some(StorageType::Json));
        assert_eq!(StorageType::parse(" JSON ").ok(), Some(StorageType::Json));
        assert_eq!(
            StorageType::parse("sqlite3").ok(),
            Some(StorageType::Sqlite)
        );
        assert_eq!(StorageType::Json.as_str(), "json");
        assert_eq!(StorageType::Sqlite.as_str(), "sqlite");

        for rejected in ["mysql", "mariadb", "postgres", "postgresql"] {
            assert!(
                StorageType::parse(rejected).is_err(),
                "{rejected} must not parse"
            );
            let message = StorageType::parse(rejected)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(
                message.contains("wasi:sockets"),
                "{rejected} must name the missing primitive: {message}"
            );
        }
        assert!(StorageType::parse("postgis").is_err());
    }

    #[test]
    fn sqlite_is_only_accepted_by_a_build_that_has_it() {
        let mut config = Config::with_defaults();
        config.mode = Mode::Standalone;
        config.standalone.storage_type = " SQLite ".to_owned();
        match config.validate() {
            Ok(()) => {
                assert_eq!(
                    config.standalone.storage_type, "sqlite",
                    "validation must canonicalize the spelling"
                );
            }
            Err(error) => {
                assert!(
                    error.to_string().contains("`sqlite` cargo feature"),
                    "the rejection must name the feature: {error}"
                );
            }
        }
        assert_eq!(
            StorageType::Sqlite.is_available(),
            cfg!(feature = "sqlite"),
            "availability must follow the feature"
        );
    }

    #[test]
    fn a_sqlite_file_resolves_against_the_storage_directory() {
        let base = Path::new("/srv/pumpkin");
        let mut config = Config::with_defaults();
        assert_eq!(
            config.storage_file(base),
            PathBuf::from("/srv/pumpkin/data/stonyperms.db")
        );
        assert_eq!(
            config.storage_source(base),
            PathBuf::from("/srv/pumpkin/data")
        );

        config.standalone.storage_dir = "/var/lib/stonyperms".to_owned();
        assert_eq!(
            config.storage_file(base),
            PathBuf::from("/var/lib/stonyperms/stonyperms.db")
        );
        config.standalone.storage_file = "guilds.db".to_owned();
        assert_eq!(
            config.storage_file(base),
            PathBuf::from("/var/lib/stonyperms/guilds.db")
        );
        config.standalone.storage_file = "/srv/db/shared.db".to_owned();
        assert_eq!(
            config.storage_file(base),
            PathBuf::from("/srv/db/shared.db")
        );

        config.standalone.storage_file = String::new();
        config.standalone.storage_type = "sqlite".to_owned();
        assert_eq!(
            config.storage_source(base),
            PathBuf::from("/var/lib/stonyperms/stonyperms.db"),
            "the status source must point at the database file"
        );
    }

    #[test]
    fn a_config_file_without_an_ipc_section_gets_the_empty_allowlist() {
        let parsed = toml::from_str::<Config>("mode = \"standalone\"\nserver_name = \"pumpkin\"\n");
        assert!(
            parsed.is_ok(),
            "the minimum config must parse: {:?}",
            parsed.as_ref().err()
        );
        let Ok(config) = parsed else {
            return;
        };
        assert!(
            config.ipc.allowed_plugins.is_empty(),
            "an absent [ipc] section must refuse every caller"
        );
        assert!(
            config.ipc.write_plugins.is_empty(),
            "an absent [ipc] section must refuse every write"
        );
    }

    #[test]
    fn the_ipc_allowlist_grants_nothing_when_empty_and_names_callers_exactly() {
        let mut config = Config::with_defaults();
        assert!(config.ipc.allowed_plugins.is_empty());
        assert!(config.ipc.write_plugins.is_empty());
        assert!(!config.ipc.allows("stonyperms-web"));
        assert!(!config.ipc.allows_write("stonyperms-web"));

        config.ipc.allowed_plugins = vec![" stonyperms-web ".to_owned(), String::new()];
        config.ipc.write_plugins = vec![" stonyperms-admin ".to_owned(), String::new()];
        assert!(
            config.ipc.allows("stonyperms-web"),
            "a trimmed entry matches"
        );
        assert!(
            config.ipc.allows("  stonyperms-web  "),
            "the sender is trimmed too"
        );
        assert!(
            !config.ipc.allows("stonyperms-webshop"),
            "an entry must be the whole plugin id"
        );
        assert!(
            !config.ipc.allows("StonyPerms-Web"),
            "the host reports the id verbatim, so the match is case-sensitive"
        );
        assert!(!config.ipc.allows(""), "a blank entry grants nothing");
        assert!(
            config.ipc.allows_write("stonyperms-admin"),
            "a trimmed write allowlist entry matches"
        );
        assert!(
            !config.ipc.allows_write("stonyperms-web"),
            "read consent must never imply write consent"
        );
        assert!(
            !config.ipc.allows_write(""),
            "a blank write entry grants nothing"
        );
    }

    #[test]
    fn rotation_token_file_skips_comments_and_blank_lines()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("read.token"),
            "# Primary + rotation read tokens\n\nread-token-0123456789abcdef\nsecond-token-0123456789\n",
        )?;
        std::fs::write(
            dir.path().join("write.token"),
            "# Write tier\nwrite-token-fedcba9876543210\n",
        )?;
        std::fs::write(
            dir.path().join("config.toml"),
            r#"
mode = "bridge"
server_name = "pumpkin-rot"

[api]
base_url = "https://[::1]:8737/"
token_file = "read.token"
write_enabled = true
write_token_file = "write.token"
request_timeout_ms = 50
sse_enabled = true
sse_poll_seconds = 0

[bridge]
fail_closed = false
use_stale_on_error = false
refresh_seconds = 1
stale_grace_seconds = 0
apply_to_ops = false
require_write_node = false
default_actor = "pumpkin-custom"

[chat]
enabled = true
format = "[{prefix}{name}] {message}"
display = true

[ipc]
allowed_plugins = ["speedcontrol"]
"#,
        )?;

        let cfg = Config::load(dir.path().join("config.toml"))?;
        assert_eq!(cfg.api.base_url, "https://[::1]:8737");
        assert_eq!(cfg.api.token, "read-token-0123456789abcdef");
        assert_eq!(
            cfg.api.read_tokens,
            vec![
                "read-token-0123456789abcdef".to_owned(),
                "second-token-0123456789".to_owned()
            ]
        );
        assert_eq!(cfg.api.tokens(false), cfg.api.read_tokens);
        assert_eq!(cfg.api.write_token, "write-token-fedcba9876543210");
        assert_eq!(
            cfg.api.write_tokens,
            vec!["write-token-fedcba9876543210".to_owned()]
        );
        assert_eq!(cfg.request_timeout(), Duration::from_millis(250));
        assert_eq!(cfg.refresh_interval(), Duration::from_secs(5));
        assert_eq!(cfg.sse_poll_interval(), Duration::from_secs(1));
        assert_eq!(cfg.stale_grace(), Duration::from_secs(0));
        assert!(!cfg.bridge.fail_closed);
        assert!(!cfg.bridge.use_stale_on_error);
        assert!(!cfg.bridge.apply_to_ops);
        assert!(!cfg.bridge.require_write_node);
        assert_eq!(cfg.bridge.default_actor, "pumpkin-custom");
        assert!(cfg.chat.enabled);
        assert!(cfg.chat.display);
        assert!(cfg.ipc.allows("speedcontrol"));
        Ok(())
    }

    #[test]
    fn rotation_token_file_caps_at_four_tokens()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let mut lines = String::new();
        for i in 0..6 {
            lines.push_str(&format!("token-{i}-0123456789abcdef\n"));
        }
        std::fs::write(dir.path().join("read.token"), lines)?;
        std::fs::write(
            dir.path().join("config.toml"),
            "mode = \"bridge\"\nserver_name = \"p\"\n[api]\nbase_url = \"http://127.0.0.1:8737\"\ntoken_file = \"read.token\"\n",
        )?;
        let cfg = Config::load(dir.path().join("config.toml"))?;
        assert_eq!(cfg.api.read_tokens.len(), MAX_ROTATION_TOKENS);
        assert_eq!(cfg.api.token, "token-0-0123456789abcdef");
        assert_eq!(cfg.api.tokens(false).len(), MAX_ROTATION_TOKENS);
        Ok(())
    }

    #[test]
    fn rejects_malformed_toml_bad_urls_bad_tokens_and_typos()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;

        // Malformed TOML, unknown mode enum, wrong field types
        for bad_toml in [
            "mode = \"bridge\n[broken",
            "mode = \"cluster\"\nserver_name = \"p\"\n",
            "mode = \"standalone\"\nserver_name = \"p\"\n[bridge]\nrefresh_seconds = \"thirty\"\n",
            "mode = \"standalone\"\nserver_name = \"p\"\n[bridge]\nfail_closed = \"yes\"\n",
        ] {
            let p = dir.path().join("bad.toml");
            std::fs::write(&p, bad_toml)?;
            assert!(
                Config::load(&p).is_err(),
                "expected TOML error for:\n{bad_toml}"
            );
        }

        // Comment-only and missing token files
        let comment_only = dir.path().join("comment.token");
        std::fs::write(&comment_only, "# only comment\n   \n")?;
        let cfg_comment = dir.path().join("comment_cfg.toml");
        std::fs::write(
            &cfg_comment,
            "mode = \"bridge\"\nserver_name = \"p\"\n[api]\ntoken_file = \"comment.token\"\n",
        )?;
        assert!(Config::load(&cfg_comment).is_err());

        let cfg_missing = dir.path().join("missing_cfg.toml");
        std::fs::write(
            &cfg_missing,
            "mode = \"bridge\"\nserver_name = \"p\"\n[api]\ntoken_file = \"no-such-file.token\"\n",
        )?;
        assert!(Config::load(&cfg_missing).is_err());

        // Invalid base_url variants
        for bad_url in [
            "",
            "ftp://127.0.0.1:8737",
            "http://",
            "https://",
            "http://:8737",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:8737 bad",
            "http://[::1",
        ] {
            let mut cfg = Config::with_defaults();
            cfg.mode = Mode::Bridge;
            cfg.api.token = "0123456789abcdef".to_owned();
            cfg.api.base_url = bad_url.to_owned();
            assert!(
                cfg.validate().is_err(),
                "expected base_url rejection for '{bad_url}'"
            );
        }

        // Empty server_name, blank default_group, typo in primary_group_calculation
        let mut empty_srv = Config::with_defaults();
        empty_srv.mode = Mode::Standalone;
        empty_srv.server_name = "   ".to_owned();
        assert!(empty_srv.validate().is_err());

        let mut blank_grp = Config::with_defaults();
        blank_grp.mode = Mode::Standalone;
        blank_grp.standalone.default_group = "   ".to_owned();
        assert!(blank_grp.validate().is_err());

        let mut bad_calc = Config::with_defaults();
        bad_calc.mode = Mode::Standalone;
        bad_calc.standalone.primary_group_calculation = "parents_by_weight".to_owned();
        assert!(bad_calc.validate().is_err());

        for valid_calc in ["stored", "parents-by-weight", "all-parents-by-weight"] {
            let mut ok = Config::with_defaults();
            ok.mode = Mode::Standalone;
            ok.standalone.primary_group_calculation = valid_calc.to_owned();
            assert!(ok.validate().is_ok(), "expected '{valid_calc}' to pass");
        }

        // Short token & token with whitespace/CRLF control characters
        let mut short_tok = Config::with_defaults();
        short_tok.mode = Mode::Bridge;
        short_tok.api.token = "too-short".to_owned();
        assert!(short_tok.validate().is_err());

        let mut crlf_tok = Config::with_defaults();
        crlf_tok.mode = Mode::Bridge;
        crlf_tok.api.token = "0123456789abcdef\r\nX-Inject: 1".to_owned();
        assert!(crlf_tok.validate().is_err());

        let mut space_tok = Config::with_defaults();
        space_tok.mode = Mode::Bridge;
        space_tok.api.token = "0123456789 abcdef".to_owned();
        assert!(space_tok.validate().is_err());
        Ok(())
    }

    #[test]
    fn canonical_family_toml_loads_and_matches_legacy_runtime_fields()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("token"),
            "canonical-read-token-0123456789\n",
        )?;
        std::fs::write(
            dir.path().join("write.token"),
            "canonical-write-token-9876543210\n",
        )?;
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
config_version = 2
mode = "bridge"
server_name = "pumpkin-canonical"
apply_to_ops = false
default_actor = "pumpkin-hub-actor"

[standalone]
storage_type = "json"
storage_dir = "custom-data"

[standalone.database]
file = "custom.db"
table_prefix = "sp_canon_"

[bridge]
url = "https://hub.example.com:8737/"
token_file = "token"
write_enabled = true
write_token_file = "write.token"
connect_timeout_ms = 2000
request_timeout_ms = 3000
refresh_seconds = 15
stale_grace_seconds = 120
fail_closed = false
use_stale_on_error = false
sse_enabled = true
sse_poll_seconds = 3

[chat]
enabled = true
format = "{prefix}{name}{suffix}&r&7: &f{message}"

[display]
enabled = true
"#,
        )?;

        let cfg = Config::load(&path)?;
        assert_eq!(cfg.config_version, 2);
        assert_eq!(cfg.mode, Mode::Bridge);
        assert_eq!(cfg.server_name, "pumpkin-canonical");
        assert!(!cfg.bridge.apply_to_ops);
        assert_eq!(cfg.bridge.default_actor, "pumpkin-hub-actor");
        assert_eq!(cfg.api.base_url, "https://hub.example.com:8737");
        assert_eq!(cfg.api.token, "canonical-read-token-0123456789");
        assert_eq!(cfg.api.write_token, "canonical-write-token-9876543210");
        assert!(cfg.api.write_enabled);
        assert_eq!(cfg.api.connect_timeout_ms, 2000);
        assert_eq!(cfg.api.request_timeout_ms, 3000);
        assert!(cfg.api.sse_enabled);
        assert_eq!(cfg.api.sse_poll_seconds, 3);
        assert!(!cfg.bridge.fail_closed);
        assert!(!cfg.bridge.use_stale_on_error);
        assert_eq!(cfg.bridge.refresh_seconds, 15);
        assert_eq!(cfg.bridge.stale_grace_seconds, 120);
        assert_eq!(cfg.standalone.storage_file, "custom.db");
        assert_eq!(cfg.standalone.table_prefix, "sp_canon_");
        assert!(cfg.chat.enabled);
        assert!(cfg.chat.display);
        Ok(())
    }
    #[test]
    fn standalone_web_base_url_normalizes_and_rejects_bad_urls() {
        let mut config = Config::with_defaults();
        assert_eq!(
            config.standalone.web_base_url,
            "https://stonyperms.192015145.xyz"
        );
        config.standalone.web_base_url = "https://editor.example.com///".to_owned();
        assert!(config.validate().is_ok());
        assert_eq!(config.standalone.web_base_url, "https://editor.example.com");
        config.standalone.web_base_url = "  ".to_owned();
        assert!(config.validate().is_ok());
        assert_eq!(
            config.standalone.web_base_url,
            "https://stonyperms.192015145.xyz"
        );

        for bad in [
            "javascript:alert(1)",
            "https://editor.example.com?token=1",
            "https://editor.example.com#fragment",
            "https://",
            "ftp://editor.example.com",
        ] {
            let mut invalid = Config::with_defaults();
            invalid.standalone.web_base_url = bad.to_owned();
            assert!(
                invalid.validate().is_err(),
                "expected web_base_url rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn template_stack_defaults_match_serde_defaults() {
        let parsed = toml::from_str::<Config>(DEFAULT_CONFIG_TEMPLATE);
        assert!(parsed.is_ok());
        if let Ok(parsed) = parsed {
            let defaults = Config::with_defaults();
            assert_eq!(parsed.standalone.stack, defaults.standalone.stack);
            assert!(!defaults.standalone.stack.prefix_enabled);
            assert!(!defaults.standalone.stack.suffix_enabled);
            assert!(defaults.standalone.write_enabled);
            assert_eq!(
                parsed.standalone.write_enabled,
                defaults.standalone.write_enabled
            );
            assert_eq!(parsed.standalone.expiry_cleanup_seconds, 60);
            assert_eq!(
                parsed.standalone.web_paste_url,
                crate::local::paste_e2e::DEFAULT_PUBLIC_PASTE_URL
            );
            assert_eq!(
                defaults.standalone.web_paste_url,
                crate::local::paste_e2e::DEFAULT_PUBLIC_PASTE_URL
            );
        }
    }

    #[test]
    fn standalone_web_paste_url_normalizes_opt_outs_and_rejects_bad_urls() {
        let mut config = Config::with_defaults();
        assert_eq!(
            config.standalone.web_paste_url,
            "https://stonyperms-paste.192015145.xyz"
        );
        for off in ["", "disabled", "NONE", "off"] {
            config.standalone.web_paste_url = off.to_owned();
            assert!(config.validate().is_ok(), "expected {off:?} to disable");
            assert_eq!(config.standalone.web_paste_url, "");
        }
        config.standalone.web_paste_url = "http://127.0.0.1:8787/".to_owned();
        assert!(config.validate().is_ok());
        assert_eq!(config.standalone.web_paste_url, "http://127.0.0.1:8787");

        for bad in [
            "http://paste.example.com",
            "https://user:pass@paste.example.com",
            "https://paste.example.com?a=1",
            "https://paste.example.com#frag",
        ] {
            config.standalone.web_paste_url = bad.to_owned();
            assert!(
                config.validate().is_err(),
                "expected web_paste_url rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn standalone_ignores_unused_bridge_token_file_and_base_url()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
mode = "standalone"
server_name = "pumpkin"
[api]
base_url = "not-a-url"
token_file = "missing-read.token"
"#,
        )?;
        let cfg = Config::load(&path)?;
        assert_eq!(cfg.mode, Mode::Standalone);
        assert_eq!(cfg.standalone.expiry_cleanup_seconds, 60);
        Ok(())
    }

    #[test]
    fn detects_non_loopback_plain_http_urls() {
        assert!(!is_non_loopback_plain_http("http://localhost:8737"));
        assert!(!is_non_loopback_plain_http("http://127.0.0.1:8737"));
        assert!(!is_non_loopback_plain_http("http://127.1.2.3:8737"));
        assert!(!is_non_loopback_plain_http("http://[::1]:8737"));
        assert!(!is_non_loopback_plain_http("https://perms.example.com"));
        assert!(is_non_loopback_plain_http("http://perms.example.com:8737"));
        assert!(is_non_loopback_plain_http("http://10.0.0.5:8737"));
        assert!(is_non_loopback_plain_http("HTTP://192.168.1.10:8737"));
    }
}
