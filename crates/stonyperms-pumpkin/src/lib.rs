//! StonyPerms adapter for PumpkinMC.
//!
//! The adapter has three jobs:
//!
//! 1. Answer Pumpkin permission checks from a cached Gate snapshot.
//! 2. Keep that cache fresh from `bridge.refresh_seconds` and Gate's revision counter.
//! 3. Expose the `/stonyperms` command tree for diagnostics and opt-in writes.
//!
//! Gate remains the single writer in bridge mode. Standalone mode loads the canonical JSON
//! storage format through `stonyperms-core`.

#![deny(missing_docs)]
#![deny(clippy::panic)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]

mod chat;
mod commands;
mod events;
mod ipc;
mod runtime;
mod wasi_http;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Result,
    permission::{Permission, PermissionChild, PermissionDefault},
    register_plugin, scheduler,
};
use tracing::{error, info, warn};

use crate::runtime::Runtime;

/// Node that gates the whole command tree.
const ADMIN_PERMISSION: &str = "stonyperms-pumpkin:admin";
/// Node that can veto one sender's writes while the write tier stays on.
pub(crate) const WRITE_PERMISSION: &str = "stonyperms-pumpkin:write";
/// Canonical dot-style admin node honored alongside [`ADMIN_PERMISSION`], so a
/// hub grant of `stonyperms.admin` works on Pumpkin backends too. The colon
/// spelling is forced by Pumpkin's plugin-namespace rule for registered nodes;
/// evaluation accepts either spelling (see `Runtime::check_aliased`).
pub(crate) const CANONICAL_ADMIN_PERMISSION: &str = "stonyperms.admin";
/// Canonical dot-style write node honored alongside [`WRITE_PERMISSION`].
pub(crate) const CANONICAL_WRITE_PERMISSION: &str = "stonyperms.write";
/// Host requirement node attached to the `/stonyperms` command tree. Resolved
/// as true when the sender holds any Gate-compatible command permission node
/// (see `events::PermissionCheck`), so fine-grained read-only helpers can run
/// `/sp info` without holding the write node.
pub(crate) const TREE_PERMISSION: &str = "stonyperms-pumpkin:use";
/// Gate's command permission nodes, matching the hub's root requirement list.
pub(crate) const COMMAND_PERMISSIONS: [&str; 25] = [
    "stonyperms.write",
    "stonyperms.admin",
    "stonyperms.use",
    "stonyperms.info",
    "stonyperms.sync",
    "stonyperms.check",
    "stonyperms.verbose",
    "stonyperms.user",
    "stonyperms.group",
    "stonyperms.track",
    "stonyperms.log",
    "stonyperms.log.notify",
    "stonyperms.listgroups",
    "stonyperms.creategroup",
    "stonyperms.deletegroup",
    "stonyperms.listtracks",
    "stonyperms.createtrack",
    "stonyperms.deletetrack",
    "stonyperms.editor",
    "stonyperms.applyedits",
    "stonyperms.tree",
    "stonyperms.search",
    "stonyperms.bulkupdate",
    "stonyperms.export",
    "stonyperms.import",
];
/// Names the command tree answers to in both standalone and bridge modes.
/// Gate uses `/spg` and Velocity uses `/spv`, so game servers always own `/stonyperms` and `/sp`.
const COMMAND_NAMES: [&str; 2] = ["stonyperms", "sp"];
/// Server ticks per second, used to convert the configured interval.
const TICKS_PER_SECOND: u64 = 20;

/// Pumpkin plugin entry point.
struct StonyPermsPlugin {
    runtime: OnceLock<Arc<Runtime>>,
}

impl Plugin for StonyPermsPlugin {
    fn new() -> Self {
        Self {
            runtime: OnceLock::new(),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "stonyperms-pumpkin".to_owned(),
            version: stonyperms_core::VERSION.to_owned(),
            authors: vec!["ChaoniusMC".to_owned()],
            description: "StonyPerms bridge and standalone permission adapter for PumpkinMC"
                .to_owned(),
            dependencies: Vec::new(),
            permissions: vec![
                "http.outbound".to_owned(),
                "fs.read.data".to_owned(),
                "fs.write.data".to_owned(),
            ],
        }
    }

    async fn on_load(&self, context: Context) -> Result<()> {
        let data_folder = PathBuf::from(context.get_data_folder());
        let config_path = data_folder.join("config.toml");
        // A missing or unreadable token, an unparsable file, or an invalid `base_url` must surface
        // as a load error with a clear message: the plugin never panics on bad credentials.
        let config = match stonyperms_core::Config::ensure_file(&config_path) {
            Ok(config) => config,
            Err(error) => {
                error!(
                    path = %config_path.display(),
                    %error,
                    "stonyperms adapter could not load its configuration or credentials"
                );
                return Err(format!("{}: {error}", config_path.display()));
            }
        };

        if config.mode == stonyperms_core::config::Mode::Bridge
            && stonyperms_core::config::is_non_loopback_plain_http(&config.api.base_url)
        {
            warn!(
                base_url = %config.api.base_url,
                "bridge api.base_url uses plain HTTP to a non-loopback host; bearer tokens will traverse the network unencrypted — prefer HTTPS or a loopback/tunnel endpoint"
            );
        }

        let mut runtime = match Runtime::new(context.get_server(), config, data_folder) {
            Ok(runtime) => runtime,
            Err(error) => {
                error!(%error, "stonyperms adapter could not start");
                return Err(error.to_string());
            }
        };
        // Retained so snapshot refreshes can resend command trees: PumpkinMC
        // builds the spawn-time `CCommands` packet before the join refresh
        // lands, and a fail-closed miss there would otherwise hide permitted
        // roots (e.g. `/sws`) for the whole session.
        runtime.set_context(context);
        let runtime = Arc::new(runtime);
        let Some(host_context) = runtime.host_context() else {
            error!("stonyperms host context was not retained");
            return Err("stonyperms host context was not retained".to_owned());
        };
        if self.runtime.set(runtime.clone()).is_err() {
            error!("stonyperms adapter was loaded twice; keeping the first runtime");
            return Err("stonyperms-pumpkin is already loaded".to_owned());
        }

        for (node, description, children) in [
            (
                ADMIN_PERMISSION,
                "Administrative access to /stonyperms",
                vec![PermissionChild {
                    node: WRITE_PERMISSION.to_owned(),
                    value: true,
                }],
            ),
            (
                WRITE_PERMISSION,
                "StonyPerms writes issued from /stonyperms",
                Vec::new(),
            ),
            (
                TREE_PERMISSION,
                "Access the /stonyperms command tree",
                Vec::new(),
            ),
        ] {
            host_context
                .register_permission(&Permission {
                    node: node.to_owned(),
                    description: description.to_owned(),
                    default: PermissionDefault::Op(
                        pumpkin_plugin_api::permission::PermissionLevel::Three,
                    ),
                    children,
                })
                .map_err(|error| error.to_string())?;
        }

        let command = commands::build(runtime.clone());
        host_context
            .register_command(command, TREE_PERMISSION.to_owned())
            .await;

        host_context
            .register_event_handler::<pumpkin_plugin_api::events::PlayerPermissionCheckEvent, _>(
                events::PermissionCheck {
                    runtime: runtime.clone(),
                },
                pumpkin_plugin_api::events::EventPriority::High,
                true,
            );

        host_context.register_event_handler::<pumpkin_plugin_api::events::PlayerJoinEvent, _>(
            events::PlayerJoin {
                runtime: runtime.clone(),
            },
            pumpkin_plugin_api::events::EventPriority::Normal,
            false,
        );

        host_context.register_event_handler::<pumpkin_plugin_api::events::PlayerLeaveEvent, _>(
            events::PlayerLeave {
                runtime: runtime.clone(),
            },
            pumpkin_plugin_api::events::EventPriority::Normal,
            false,
        );

        host_context
            .register_event_handler::<pumpkin_plugin_api::events::PlayerChangeWorldEvent, _>(
                events::PlayerChangeWorld {
                    runtime: runtime.clone(),
                },
                pumpkin_plugin_api::events::EventPriority::Normal,
                false,
            );

        host_context
            .register_event_handler::<pumpkin_plugin_api::events::PlayerChangedWorldEvent, _>(
                events::PlayerChangedWorld {
                    runtime: runtime.clone(),
                },
                pumpkin_plugin_api::events::EventPriority::Normal,
                false,
            );

        host_context
            .register_event_handler::<pumpkin_plugin_api::events::PlayerGamemodeChangeEvent, _>(
                events::PlayerGamemodeChange {
                    runtime: runtime.clone(),
                },
                pumpkin_plugin_api::events::EventPriority::Normal,
                false,
            );

        // Chat rewriting needs a blocking handler: a notification handler cannot call `set`.
        host_context.register_event_handler::<pumpkin_plugin_api::events::PlayerChatEvent, _>(
            events::ChatFormat {
                runtime: runtime.clone(),
            },
            pumpkin_plugin_api::events::EventPriority::Normal,
            true,
        );

        // One scheduled task keeps the cache warm. Its period is the configured refresh interval,
        // not a hard-coded 30s, and every call inside it is asynchronous so a slow Gate never
        // blocks the server tick.
        let period = runtime.config().bridge.refresh_seconds.max(5) * TICKS_PER_SECOND;
        let refresh = runtime.clone();
        scheduler::schedule_repeating_task(1, period, move |server| {
            let refresh = refresh.clone();
            async move {
                if let Err(error) = refresh.periodic_refresh(&server).await {
                    error!(%error, "stonyperms periodic refresh failed");
                }
            }
        });

        // A bounded `/v1/events` read per tick narrows propagation from one refresh cycle to the
        // poll period. Each run is a single short request whose body is dropped before the task
        // returns: a body that is still being read blocks this plugin's own command and permission
        // dispatch for as long as it is pending, which is why there is no long-lived subscription
        // here (docs/upstream/sse-stalls-tick-loop.md). Off by default, so the polling path above
        // stays the whole story for an install that never sets `api.sse_enabled`.
        if !runtime.is_standalone() && runtime.config().api.sse_enabled {
            let events = runtime.clone();
            let period = runtime.config().sse_poll_interval().as_secs() * TICKS_PER_SECOND;
            scheduler::schedule_repeating_task(1, period, move |server| {
                let events = events.clone();
                async move {
                    match events.poll_events(&server).await {
                        Ok(refreshed) => {
                            if refreshed > 0 {
                                info!(
                                    snapshots = refreshed,
                                    "stonyperms event poll refreshed the cache"
                                );
                            }
                        }
                        Err(error) => error!(%error, "stonyperms event poll failed"),
                    }
                }
            });
        }

        // Periodically report this backend's node and context vocabulary so StonyPermsWeb's
        // autocomplete and tree viewer stay warm (the hub's catalog TTL is 30 minutes).
        if !runtime.is_standalone() {
            let catalog = runtime.clone();
            let catalog_period = 5 * 60 * TICKS_PER_SECOND;
            scheduler::schedule_repeating_task(TICKS_PER_SECOND, catalog_period, move |_server| {
                let catalog = catalog.clone();
                async move {
                    if let Err(error) = catalog.report_catalog().await {
                        warn!(%error, "stonyperms catalog report failed");
                    }
                }
            });
            let dirty_catalog = runtime.clone();
            let dirty_period = 30 * TICKS_PER_SECOND;
            scheduler::schedule_repeating_task(dirty_period, dirty_period, move |_server| {
                let dirty_catalog = dirty_catalog.clone();
                async move {
                    if let Err(error) = dirty_catalog.report_catalog_if_dirty().await {
                        warn!(%error, "stonyperms dirty catalog report failed");
                    }
                }
            });
        } else if runtime.config().standalone.expiry_cleanup_seconds > 0 {
            let cleanup = runtime.clone();
            let cleanup_period = runtime
                .config()
                .standalone
                .expiry_cleanup_seconds
                .saturating_mul(TICKS_PER_SECOND);
            scheduler::schedule_repeating_task(cleanup_period, cleanup_period, move |_server| {
                let cleanup = cleanup.clone();
                async move {
                    match cleanup.cleanup_expired() {
                        Ok(cleaned) if cleaned > 0 => {
                            info!(
                                entities = cleaned,
                                "stonyperms expired temporary entries cleaned up"
                            );
                        }
                        Ok(_) => {}
                        Err(error) => warn!(%error, "stonyperms expiry cleanup failed"),
                    }
                }
            });
        }

        let config = runtime.config();
        info!(
            server = %config.server_name,
            mode = runtime.mode_name(),
            refresh_seconds = config.bridge.refresh_seconds,
            sse_enabled = config.api.sse_enabled,
            sse_poll_seconds = config.api.sse_poll_seconds.max(1),
            write_enabled = runtime.write_enabled(),
            apply_to_ops = config.bridge.apply_to_ops,
            chat = config.chat.enabled,
            display = config.chat.display,
            "StonyPerms Pumpkin adapter loaded"
        );
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> Result<()> {
        info!("StonyPerms Pumpkin adapter unloading");
        Ok(())
    }

    async fn handle_ipc_message(
        &self,
        sender: pumpkin_plugin_api::PluginId,
        message: pumpkin_plugin_api::IpcMessage,
    ) -> Result<pumpkin_plugin_api::IpcMessage, String> {
        let Some(runtime) = self.runtime.get() else {
            return Err("stonyperms-pumpkin is not loaded".to_owned());
        };
        Ok(ipc::handle(runtime, &sender, &message).await)
    }
}

register_plugin!(StonyPermsPlugin);
