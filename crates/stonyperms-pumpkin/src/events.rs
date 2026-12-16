//! Pumpkin event handlers that connect the permission system to StonyPerms.

use std::sync::Arc;

use pumpkin_plugin_api::events::{
    EventHandler, EventRef, PlayerJoinEvent, PlayerPermissionCheckEvent,
};
use pumpkin_plugin_api::permission::PermissionLevel;
use pumpkin_plugin_api::{Player, Server, scheduler};

use crate::ADMIN_PERMISSION;
use crate::runtime::Runtime;

/// Answers Pumpkin permission checks from cached Gate snapshots.
pub struct PermissionCheck {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerPermissionCheckEvent> for PermissionCheck {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerPermissionCheckEvent>) {
        let Ok(mut check) = event.get() else {
            return;
        };

        // Break-glass operator path mirrors the Paper/Fabric `apply-to-ops` behavior.
        if check.permission == ADMIN_PERMISSION
            && self.runtime.config().bridge.apply_to_ops
            && matches!(
                check.player.get_permission_level(),
                PermissionLevel::Three | PermissionLevel::Four
            )
        {
            check.permission_result = true;
            let _ = event.set(check);
            return;
        }

        let uuid = player_uuid(&check.player);
        let contexts = self.runtime.contexts_for(&check.player);
        let Some((value, _source)) =
            self.runtime
                .check_cached(uuid, &check.permission, &contexts)
        else {
            return;
        };
        if let Some(value) = value.as_bool() {
            check.permission_result = value;
            let _ = event.set(check);
        }
    }
}

/// Warms the snapshot cache shortly after a player joins.
pub struct PlayerJoin {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerJoinEvent> for PlayerJoin {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerJoinEvent>) {
        let Ok(join) = event.get() else {
            return;
        };
        let uuid = player_uuid(&join.player);
        let contexts = self.runtime.contexts_for(&join.player);
        let runtime = self.runtime.clone();
        scheduler::schedule_delayed_task(1, move |_server| async move {
            if let Err(error) = runtime.refresh_uuid(uuid, &contexts).await {
                tracing::warn!(%error, %uuid, "stonyperms join refresh failed");
            }
        });
    }
}

fn player_uuid(player: &Player) -> uuid::Uuid {
    let id = player.get_id();
    uuid::Uuid::from_u64_pair(id.high, id.low)
}
