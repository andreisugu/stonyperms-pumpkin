//! TOML configuration and credential resolution.
//!
//! The on-disk shape intentionally follows `stonyperms-bridge` so operators can
//! copy bridge-mode settings between Paper, Fabric, and Pumpkin with minimal
//! edits.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Operating mode for the adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Mirror Gate over the scoped HTTP + SSE API.
    #[default]
    Bridge,
    /// Evaluate a local JSON backend without Gate.
    Standalone,
}

/// API connection and credential settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ApiConfig {
    /// Gate base URL, e.g. `http://127.0.0.1:8737`.
    pub base_url: String,
    /// Read-tier bearer token. Prefer a token file or environment variable.
    pub token: String,
    /// Path to a single-line `0600` read-token file.
    pub token_file: String,
    /// Whether the write tier is enabled.
    pub write_enabled: bool,
    /// Write-tier bearer token. Must differ from the read token.
    pub write_token: String,
    /// Path to a single-line `0600` write-token file.
    pub write_token_file: String,
    /// Connect timeout in milliseconds.
    pub connect_timeout_ms: u64,
    /// Standard request timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Whether the adapter attempts SSE subscriptions.
    pub sse_enabled: bool,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8737".to_owned(),
            token: String::new(),
            token_file: String::new(),
            write_enabled: false,
            write_token: String::new(),
            write_token_file: String::new(),
            connect_timeout_ms: 1_500,
            request_timeout_ms: 2_500,
            sse_enabled: true,
        }
    }
}

/// Bridge-mode cache and failure policy.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct BridgeSettings {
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
    /// Off by default: an explicit denial still vetoes, but an undefined node leaves the
    /// server-wide gate in charge, which is what an existing install expects.
    pub require_write_node: bool,
    /// Default `X-StonyPerms-Actor` for programmatic writes.
    pub default_actor: String,
}

impl Default for BridgeSettings {
    fn default() -> Self {
        Self {
            fail_closed: true,
            use_stale_on_error: true,
            refresh_seconds: 30,
            stale_grace_seconds: 300,
            apply_to_ops: true,
            require_write_node: false,
            default_actor: "pumpkin".to_owned(),
        }
    }
}

/// Prefix/suffix stacking settings for standalone mode.
#[derive(Clone, Debug, Serialize, Deserialize)]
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
        Self {
            prefix_enabled: true,
            prefix_start_spacer: String::new(),
            prefix_mid_spacer: String::new(),
            prefix_end_spacer: String::new(),
            suffix_enabled: true,
            suffix_start_spacer: " ".to_owned(),
            suffix_mid_spacer: " ".to_owned(),
            suffix_end_spacer: String::new(),
            deduplicate: true,
        }
    }
}

/// Standalone storage settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct StandaloneConfig {
    /// Storage backend. `json` is the only backend in this release.
    pub storage_type: String,
    /// Storage directory, relative to the plugin data folder unless absolute.
    pub storage_dir: String,
    /// Fallback group for synthetic users.
    pub default_group: String,
    /// `stored`, `parents-by-weight`, or `all-parents-by-weight`.
    pub primary_group_calculation: String,
    /// Prefix/suffix stacking.
    pub stack: StackConfig,
}

impl Default for StandaloneConfig {
    fn default() -> Self {
        Self {
            storage_type: "json".to_owned(),
            storage_dir: "data".to_owned(),
            default_group: "default".to_owned(),
            primary_group_calculation: "stored".to_owned(),
            stack: StackConfig::default(),
        }
    }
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
    fn default() -> Self {
        Self {
            enabled: false,
            format: "{prefix}{name}{suffix}".to_owned(),
            display: false,
            contexts: BTreeMap::new(),
        }
    }
}

/// Root plugin configuration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Config {
    /// Operating mode.
    pub mode: Mode,
    /// Backend name used in StonyPerms contexts.
    pub server_name: String,
    /// HTTP API settings.
    pub api: ApiConfig,
    /// Bridge-mode settings.
    pub bridge: BridgeSettings,
    /// Standalone settings.
    pub standalone: StandaloneConfig,
    /// Chat and display settings.
    pub chat: ChatConfig,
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
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        config.resolve_tokens(base)?;
        config.validate()?;
        Ok(config)
    }

    /// Writes the default configuration to a file if it does not exist.
    pub fn ensure_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| Error::Config(error.to_string()))?;
            }
            let config = Self::with_defaults();
            let text = toml::to_string_pretty(&config)
                .map_err(|error| Error::Config(error.to_string()))?;
            std::fs::write(path, text)
                .map_err(|error| Error::Config(format!("{}: {error}", path.display())))?;
        }
        Self::load(path)
    }

    /// Returns a configuration with the Pumpkin defaults populated.
    #[must_use]
    pub fn with_defaults() -> Self {
        Self {
            mode: Mode::Bridge,
            server_name: "pumpkin".to_owned(),
            api: ApiConfig::default(),
            bridge: BridgeSettings::default(),
            standalone: StandaloneConfig::default(),
            chat: ChatConfig::default(),
        }
    }

    /// Resolves inline, file, and environment credentials.
    pub fn resolve_tokens(&mut self, base_dir: &Path) -> Result<()> {
        if self.api.token.trim().is_empty() && !self.api.token_file.trim().is_empty() {
            self.api.token = read_secret(base_dir, &self.api.token_file)?;
        }
        if self.api.token.trim().is_empty() {
            self.api.token = env_secret(&["STONYPERMS_PUMPKIN_TOKEN", "STONYPERMS_BRIDGE_TOKEN"]);
        }
        if self.api.write_enabled
            && self.api.write_token.trim().is_empty()
            && !self.api.write_token_file.trim().is_empty()
        {
            self.api.write_token = read_secret(base_dir, &self.api.write_token_file)?;
        }
        if self.api.write_enabled && self.api.write_token.trim().is_empty() {
            self.api.write_token = env_secret(&[
                "STONYPERMS_PUMPKIN_WRITE_TOKEN",
                "STONYPERMS_BRIDGE_WRITE_TOKEN",
            ]);
        }
        Ok(())
    }

    /// Validates the configuration and normalizes the base URL.
    pub fn validate(&mut self) -> Result<()> {
        self.api.base_url = self.api.base_url.trim().trim_end_matches('/').to_owned();
        if !self.api.base_url.starts_with("http://") && !self.api.base_url.starts_with("https://") {
            return Err(Error::Config(
                "api.base_url must start with http:// or https://".to_owned(),
            ));
        }
        if self.server_name.trim().is_empty() {
            return Err(Error::Config("server_name must not be empty".to_owned()));
        }
        if self.mode == Mode::Bridge {
            if self.api.token.trim().len() < 16 {
                return Err(Error::Config(
                    "bridge mode requires a read token of at least 16 characters".to_owned(),
                ));
            }
            if self.api.write_enabled {
                if self.api.write_token.trim().len() < 16 {
                    return Err(Error::Config(
                        "write_enabled requires a write token of at least 16 characters".to_owned(),
                    ));
                }
                if self.api.write_token.trim() == self.api.token.trim() {
                    return Err(Error::Config(
                        "read and write tokens must be distinct".to_owned(),
                    ));
                }
            }
        }
        if self.standalone.storage_type != "json" {
            return Err(Error::Unsupported(format!(
                "standalone storage_type '{}' is not supported in this release",
                self.standalone.storage_type
            )));
        }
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
}

fn read_secret(base_dir: &Path, configured: &str) -> Result<String> {
    let path = Path::new(configured);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|error| Error::Config(format!("{}: {error}", path.display())))?;
    let token = text.trim().to_owned();
    if token.is_empty() {
        return Err(Error::Config(format!(
            "{} does not contain a token",
            path.display()
        )));
    }
    Ok(token)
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
    fn rejects_write_without_distinct_token() {
        let mut config = Config::with_defaults();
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
}
