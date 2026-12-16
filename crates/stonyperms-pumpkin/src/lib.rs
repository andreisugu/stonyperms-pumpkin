//! StonyPerms adapter for PumpkinMC.
//!
//! The adapter has two jobs:
//!
//! 1. Answer Pumpkin permission checks from a cached Gate snapshot.
//! 2. Expose a `/spb` command tree for diagnostics and opt-in writes.
//!
//! Gate remains the single writer in bridge mode. Standalone mode loads the
//! canonical JSON storage format through `stonyperms-core`.

#![deny(missing_docs)]

mod commands;
mod events;
mod runtime;
mod wasi_http;

use std::path::PathBuf;
use std::sync::Arc;

use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata, Result, register_plugin,
    permission::{Permission, PermissionDefault},
    scheduler,
};
use tracing::{error, info};

use crate::runtime::Runtime;

const ADMIN_PERMISSION: &str = "stonyperms.bridge.admin";
const COMMAND_NAMES: [&str; 2] = ["spb", "stonyperms"];

/// Pumpkin plugin entry point.
struct StonyPermsPlugin {
    runtime: std::sync::OnceLock<Arc<Runtime>>,
}

impl Plugin for StonyPermsPlugin {
    fn new() -> Self {
        Self {
            runtime: std::sync::OnceLock::new(),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "stonyperms-pumpkin".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            authors: vec!["ChaoniusMC".to_owned()],
            description: "StonyPerms bridge and standalone permission adapter for PumpkinMC".to_owned(),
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
        let config = stonyperms_core::Config::ensure_file(&config_path)
            .map_err(|error| format!("{}: {error}", config_path.display()))?;

        let runtime = Arc::new(
            Runtime::new(context.get_server(), config, data_folder)
                .map_err(|error| error.to_string())?,
        );
        let _ = self.runtime.set(runtime.clone());

        context
            .register_permission(&Permission {
                node: ADMIN_PERMISSION.to_owned(),
                description: "Administrative access to /spb".to_owned(),
                default: PermissionDefault::Op(pumpkin_plugin_api::permission::PermissionLevel::Three),
                children: Vec::new(),
            })
            .map_err(|error| error.to_string())?;

        let command = commands::build(runtime.clone());
        context
            .register_command(command, ADMIN_PERMISSION.to_owned())
            .await;

        context.register_event_handler::<pumpkin_plugin_api::events::PlayerPermissionCheckEvent, _>(
            events::PermissionCheck {
                runtime: runtime.clone(),
            },
            pumpkin_plugin_api::events::EventPriority::High,
            true,
        );

        context.register_event_handler::<pumpkin_plugin_api::events::PlayerJoinEvent, _>(
            events::PlayerJoin {
                runtime: runtime.clone(),
            },
            pumpkin_plugin_api::events::EventPriority::Normal,
            false,
        );

        // A short repeating task keeps the snapshot cache warm without holding
        // the component store across an await.
        let refresh = runtime.clone();
        scheduler::schedule_repeating_task(20 * 5, 20 * 30, move |server| {
            let refresh = refresh.clone();
            async move {
                if let Err(error) = refresh.periodic_refresh(&server).await {
                    error!(%error, "stonyperms periodic refresh failed");
                }
            }
        });

        info!(
            server = %runtime.config().server_name,
            mode = ?runtime.config().mode,
            "StonyPerms Pumpkin adapter loaded"
        );
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> Result<()> {
        info!("StonyPerms Pumpkin adapter unloading");
        Ok(())
    }
}

register_plugin!(StonyPermsPlugin);
