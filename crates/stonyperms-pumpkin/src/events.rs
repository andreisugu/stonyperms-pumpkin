//! Pumpkin event handlers that connect the permission system to StonyPerms.
//!
//! The chat handler is registered as a *blocking* handler so its `set` is accepted; a
//! notification handler would get an `EventAccessError` instead. Display names are updated from
//! the cache only, never with a request, because both run on the hot path.

use std::sync::Arc;

use pumpkin_plugin_api::events::{
    EventHandler, EventRef, PlayerChatEvent, PlayerJoinEvent, PlayerPermissionCheckEvent,
};
use pumpkin_plugin_api::permission::PermissionLevel;
use pumpkin_plugin_api::{Player, Server, scheduler};
use tracing::warn;

use crate::runtime::{Runtime, uuid_of};
use crate::{ADMIN_PERMISSION, LEGACY_ADMIN_PERMISSION};

/// Answers Pumpkin permission checks from cached Gate snapshots.
pub struct PermissionCheck {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl PermissionCheck {
    /// True for server operators at permission level 3 or higher.
    fn is_operator(player: &Player) -> bool {
        matches!(
            player.get_permission_level(),
            PermissionLevel::Three | PermissionLevel::Four
        )
    }
}

impl EventHandler<PlayerPermissionCheckEvent> for PermissionCheck {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerPermissionCheckEvent>) {
        let Ok(mut check) = event.get() else {
            return;
        };
        let config = self.runtime.config();

        // Break-glass: operators always pass the admin node so a misconfigured snapshot can never
        // lock them out of `/spb`. The Paper/Fabric bridge keeps this independent of `applyToOps`
        // for the same reason.
        if check.permission == ADMIN_PERMISSION && Self::is_operator(&check.player) {
            check.permission_result = true;
            let _ = event.set(check);
            return;
        }

        // `apply_to_ops = false` makes operators bypass bridge enforcement, mirroring
        // `FabricBridgeRuntime.isOpBypassed`, which defers to the platform default instead.
        if !config.bridge.apply_to_ops && Self::is_operator(&check.player) {
            return;
        }

        let uuid = uuid_of(&check.player);
        let contexts = self.runtime.contexts_for(&check.player);
        let cached = self
            .runtime
            .check_cached(uuid, &check.permission, &contexts)
            .or_else(|| {
                // Gate operators may still grant the legacy Paper/Fabric node.
                (check.permission == ADMIN_PERMISSION)
                    .then(|| {
                        self.runtime
                            .check_cached(uuid, LEGACY_ADMIN_PERMISSION, &contexts)
                    })
                    .flatten()
            });
        let Some((value, _source)) = cached else {
            // No usable snapshot or no matching node: leave Pumpkin's own default in place.
            return;
        };
        if let Some(value) = value.as_bool() {
            check.permission_result = value;
            let _ = event.set(check);
        }
    }
}

/// Warms the snapshot cache shortly after a player joins, then applies the display name.
pub struct PlayerJoin {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerJoinEvent> for PlayerJoin {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerJoinEvent>) {
        let Ok(join) = event.get() else {
            return;
        };
        let wit_uuid = join.player.get_id();
        let contexts = self.runtime.contexts_for(&join.player);
        let runtime = self.runtime.clone();
        scheduler::schedule_delayed_task(1, move |server| async move {
            if let Err(error) = runtime.refresh_uuid(uuid_of_id(wit_uuid), &contexts).await {
                warn!(%error, "stonyperms join refresh failed");
                return;
            }
            // The handle from the event is not kept past the callback, so look the player up again
            // before formatting its display name.
            if let Some(player) = server.get_player_by_uuid(wit_uuid) {
                runtime.update_display_name(&player);
            }
        });
    }
}

/// Rewrites chat lines with the cached prefix and suffix.
pub struct ChatFormat {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerChatEvent> for ChatFormat {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerChatEvent>) {
        let config = self.runtime.config();
        if !config.chat.enabled {
            return;
        }
        let Ok(mut chat) = event.get() else {
            return;
        };
        let uuid = uuid_of(&chat.player);
        let contexts = self.runtime.contexts_for(&chat.player);
        let Some((prefix, suffix)) = self.runtime.cached_affixes(uuid, &contexts) else {
            return;
        };
        let name = chat.player.get_name();
        let message = chat.message.clone();
        // The host re-broadcasts `message` as written, so the formatted line replaces it wholesale.
        chat.message = crate::chat::section_codes(&crate::chat::format_line(
            config, &prefix, &name, &suffix, &message,
        ));
        let _ = event.set(chat);
    }
}

fn uuid_of_id(id: pumpkin_plugin_api::uuid::Uuid) -> uuid::Uuid {
    uuid::Uuid::from_u64_pair(id.high, id.low)
}
