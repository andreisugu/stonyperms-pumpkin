//! Pumpkin event handlers that connect the permission system to StonyPerms.
//!
//! The chat handler is registered as a *blocking* handler so its `set` is accepted; a
//! notification handler would get an `EventAccessError` instead. Display names are updated from
//! the cache only, never with a request, because both run on the hot path.

use std::sync::Arc;

use pumpkin_plugin_api::events::{
    EventHandler, EventRef, PlayerChangeWorldEvent, PlayerChangedWorldEvent, PlayerChatEvent,
    PlayerJoinEvent, PlayerLeaveEvent, PlayerPermissionCheckEvent,
};
use pumpkin_plugin_api::{Server, scheduler};
use tracing::warn;

use crate::runtime::{Runtime, is_operator, uuid_of};
use crate::{ADMIN_PERMISSION, WRITE_PERMISSION};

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
        let config = self.runtime.config();

        // Break-glass: operators always pass the admin and write nodes so a misconfigured snapshot
        // can never lock them out of `/stonyperms`. The Paper/Fabric bridge keeps this independent
        // of `applyToOps` for the same reason.
        if (check.permission == ADMIN_PERMISSION || check.permission == WRITE_PERMISSION)
            && is_operator(&check.player)
        {
            check.permission_result = true;
            let _ = event.set(check);
            return;
        }

        // `apply_to_ops = false` makes operators bypass bridge enforcement, mirroring
        // `FabricBridgeRuntime.isOpBypassed`, which defers to the platform default instead.
        if !config.bridge.apply_to_ops && is_operator(&check.player) {
            return;
        }

        let uuid = uuid_of(&check.player);
        let contexts = self.runtime.contexts_for(&check.player);
        // `admin` implies `write`, matching `commands::write_allowed` and the Java siblings so
        // an admin without an explicit write node can always reach `/stonyperms`.
        if check.permission == WRITE_PERMISSION
            && self
                .runtime
                .check_cached(uuid, ADMIN_PERMISSION, &contexts)
                .value
                .as_bool()
                == Some(true)
        {
            check.permission_result = true;
            let _ = event.set(check);
            return;
        }
        let decision = self
            .runtime
            .check_cached(uuid, &check.permission, &contexts);
        // `undefined` leaves Pumpkin's own default in place rather than guessing a value.
        if let Some(value) = decision.value.as_bool() {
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
        let uuid = uuid_of_id(wit_uuid);
        let username = join.player.get_name();
        let contexts = self.runtime.contexts_for(&join.player);
        let runtime = self.runtime.clone();
        scheduler::schedule_delayed_task(1, move |server| async move {
            // Standalone Java adapters persist a player record on join without appending an audit
            // entry; keep the same behaviour here so user lookups and group listings include online
            // players without evicting admin audit entries from the 1000-entry cap.
            if runtime.is_standalone()
                && let Err(error) = runtime.ensure_online_user(uuid, &username).await
            {
                warn!(%error, %uuid, "stonyperms join ensure-user failed");
            }
            if let Err(error) = runtime.refresh_uuid(uuid, &contexts).await {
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

/// Drops cached snapshots when a player disconnects.
pub struct PlayerLeave {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerLeaveEvent> for PlayerLeave {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(leave) = event.get() else {
            return;
        };
        self.runtime.player_left(uuid_of(&leave.player));
    }
}

/// Prefetches the destination-world snapshot before a world transfer completes.
pub struct PlayerChangeWorld {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerChangeWorldEvent> for PlayerChangeWorld {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerChangeWorldEvent>) {
        let Ok(change) = event.get() else {
            return;
        };
        if change.cancelled {
            return;
        }
        let uuid = uuid_of(&change.player);
        let world = change.new_world.get_name();
        if let Err(error) = self.runtime.refresh_world(uuid, &world).await {
            warn!(%error, "stonyperms world-change refresh failed");
        }
    }
}

/// Refreshes the destination-world snapshot and display name once a world switch completes.
pub struct PlayerChangedWorld {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerChangedWorldEvent> for PlayerChangedWorld {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerChangedWorldEvent>) {
        let Ok(change) = event.get() else {
            return;
        };
        if change.cancelled {
            return;
        }
        let wit_uuid = change.player.get_id();
        let uuid = uuid_of(&change.player);
        let world = change.to_world.get_name();
        if let Err(error) = self.runtime.refresh_world(uuid, &world).await {
            warn!(%error, "stonyperms world-change refresh failed");
        }
        if let Some(player) = server.get_player_by_uuid(wit_uuid) {
            self.runtime.update_display_name(&player);
        }
    }
}

/// Rewrites chat lines with the cached prefix and suffix.
pub struct ChatFormat {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerChatEvent> for ChatFormat {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerChatEvent>) {
        let config = self.runtime.config();
        if !config.chat.enabled {
            return;
        }
        let Ok(mut chat) = event.get() else {
            return;
        };
        if chat.cancelled {
            return;
        }
        let uuid = uuid_of(&chat.player);
        let contexts = self.runtime.contexts_for(&chat.player);
        let Some((prefix, suffix)) = self.runtime.cached_affixes(uuid, &contexts) else {
            return;
        };
        let name = chat.player.get_name();
        let message = chat.message.clone();
        let (before, after) = crate::chat::split_chat_parts(config, &prefix, &name, &suffix);

        // Cancel Pumpkin's default `<player> message` plain-text broadcast (which does not parse
        // legacy `§`/`&` codes and would duplicate the sender name) and send a styled
        // TextComponent directly to recipients. Untrusted player text is appended via
        // `TextComponent::text` so players cannot inject color codes.
        let recipients = std::mem::take(&mut chat.recipients);
        chat.cancelled = true;
        let _ = event.set(chat);

        let targets = if recipients.is_empty() {
            server.get_all_players()
        } else {
            recipients
        };
        for recipient in targets {
            let mut line =
                pumpkin_plugin_api::TextComponent::from_legacy_string_with_code(&before, '&')
                    .add_child(pumpkin_plugin_api::TextComponent::text(&message));
            if !after.is_empty() {
                line = line.add_child(
                    pumpkin_plugin_api::TextComponent::from_legacy_string_with_code(&after, '&'),
                );
            }
            recipient.send_system_message(line, false);
        }
    }
}

fn uuid_of_id(id: pumpkin_plugin_api::uuid::Uuid) -> uuid::Uuid {
    uuid::Uuid::from_u64_pair(id.high, id.low)
}
