//! Pumpkin event handlers that connect the permission system to StonyPerms.
//!
//! The chat handler is registered as a *blocking* handler so its `set` is accepted; a
//! notification handler would get an `EventAccessError` instead. Display names are updated from
//! the cache only, never with a request, because both run on the hot path.

use std::sync::Arc;

use pumpkin_plugin_api::events::{
    EventHandler, EventRef, PlayerChangeWorldEvent, PlayerChangedWorldEvent, PlayerChatEvent,
    PlayerGamemodeChangeEvent, PlayerJoinEvent, PlayerLeaveEvent, PlayerPermissionCheckEvent,
};
use pumpkin_plugin_api::{Server, scheduler};
use tracing::warn;

use crate::runtime::{Runtime, is_operator, uuid_of};
use crate::{
    ADMIN_PERMISSION, CANONICAL_ADMIN_PERMISSION, CANONICAL_WRITE_PERMISSION, COMMAND_PERMISSIONS,
    TREE_PERMISSION, WRITE_PERMISSION,
};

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
        // Record every permission PumpkinMC or an installed plugin actually asks about,
        // before break-glass / OP bypass returns, so autocomplete mirrors real runtime checks.
        self.runtime.record_observed_permission(&check.permission);
        let config = self.runtime.config();

        // Break-glass: operators always pass the admin and write nodes (either spelling)
        // so a misconfigured snapshot can never lock them out of `/stonyperms`. The
        // Paper/Fabric bridge keeps this independent of `applyToOps` for the same reason.
        if (check.permission == TREE_PERMISSION || alias_pair(&check.permission).is_some())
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
        // The command-tree requirement node passes when the sender holds any
        // Gate-compatible command permission; individual subcommands enforce
        // their own fine-grained node in `commands`.
        if check.permission == TREE_PERMISSION {
            let allowed = COMMAND_PERMISSIONS.iter().any(|node| {
                let allowed = match *node {
                    "stonyperms.admin" => self.runtime.check_aliased(
                        uuid,
                        ADMIN_PERMISSION,
                        CANONICAL_ADMIN_PERMISSION,
                        &contexts,
                    ),
                    "stonyperms.write" => self.runtime.check_aliased(
                        uuid,
                        WRITE_PERMISSION,
                        CANONICAL_WRITE_PERMISSION,
                        &contexts,
                    ),
                    other => self.runtime.check_cached(uuid, other, &contexts).value,
                };
                allowed == stonyperms_core::Tri::True
            });
            check.permission_result = allowed;
            let _ = event.set(check);
            return;
        }
        // `admin` implies `write` (either spelling), matching `commands::write_allowed`
        // and the Java siblings so an admin without an explicit write node can always
        // reach `/stonyperms`.
        if (check.permission == WRITE_PERMISSION || check.permission == CANONICAL_WRITE_PERMISSION)
            && self.runtime.check_aliased(
                uuid,
                ADMIN_PERMISSION,
                CANONICAL_ADMIN_PERMISSION,
                &contexts,
            ) == stonyperms_core::Tri::True
        {
            check.permission_result = true;
            let _ = event.set(check);
            return;
        }
        // The adapter's own admin/write nodes resolve under both spellings, so a hub
        // grant of `stonyperms.write` satisfies a `stonyperms-pumpkin:write` query
        // (and vice versa) instead of splitting grants by backend.
        let resolved = if let Some((pumpkin_node, canonical_node)) = alias_pair(&check.permission) {
            self.runtime
                .check_aliased(uuid, pumpkin_node, canonical_node, &contexts)
                .as_bool()
        } else {
            resolve_event_permission(&check.permission, |node| {
                self.runtime
                    .check_cached(uuid, node, &contexts)
                    .value
                    .as_bool()
            })
        };
        // `undefined` leaves Pumpkin's own default in place rather than guessing a value.
        if let Some(value) = resolved {
            check.permission_result = value;
            let _ = event.set(check);
        }
    }
}

/// Returns the dot-notation fallback node for a PumpkinMC vanilla command permission.
///
/// PumpkinMC checks built-in command permissions with a colon (`minecraft:command.<name>`),
/// and omits hyphens on `banip`/`pardonip`, whereas Paper and Fabric `VanillaPermissions`
/// use dots (`minecraft.command.<name>`, `ban-ip`, `pardon-ip`).
pub(crate) fn vanilla_command_fallback(permission: &str) -> Option<String> {
    let lower = permission.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("minecraft:command.")?;
    if rest.is_empty() {
        return None;
    }
    let mapped = match rest {
        "banip" => "ban-ip",
        "pardonip" => "pardon-ip",
        other => other,
    };
    Some(format!("minecraft.command.{mapped}"))
}

/// Returns the `(pumpkin, canonical)` spelling pair for the adapter's own
/// admin/write nodes, or `None` for every other permission.
///
/// Pumpkin registration forces the colon spelling, but hubs grant the canonical
/// dot spelling; resolving both spellings together keeps one grant working on
/// every backend.
fn alias_pair(permission: &str) -> Option<(&'static str, &'static str)> {
    match permission {
        ADMIN_PERMISSION | CANONICAL_ADMIN_PERMISSION => {
            Some((ADMIN_PERMISSION, CANONICAL_ADMIN_PERMISSION))
        }
        WRITE_PERMISSION | CANONICAL_WRITE_PERMISSION => {
            Some((WRITE_PERMISSION, CANONICAL_WRITE_PERMISSION))
        }
        _ => None,
    }
}

/// Evaluates `permission` first, falling back to `minecraft.command.<name>` only when an
/// exact PumpkinMC `minecraft:command.<name>` query evaluates to `None` (`Undefined`).
pub(crate) fn resolve_event_permission(
    permission: &str,
    mut check: impl FnMut(&str) -> Option<bool>,
) -> Option<bool> {
    if let Some(value) = check(permission) {
        return Some(value);
    }
    if let Some(fallback) = vanilla_command_fallback(permission) {
        return check(&fallback);
    }
    None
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
        if let Err(error) = self
            .runtime
            .refresh_world(uuid, &change.player, &change.new_world)
            .await
        {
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
        if let Err(error) = self
            .runtime
            .refresh_world(uuid, &change.player, &change.to_world)
            .await
        {
            warn!(%error, "stonyperms world-change refresh failed");
        }
        if let Some(player) = server.get_player_by_uuid(wit_uuid) {
            self.runtime.update_display_name(&player);
        }
    }
}

/// Refreshes the player's snapshot for the new gamemode context.
pub struct PlayerGamemodeChange {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl EventHandler<PlayerGamemodeChangeEvent> for PlayerGamemodeChange {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerGamemodeChangeEvent>) {
        let Ok(change) = event.get() else {
            return;
        };
        if change.cancelled {
            return;
        }
        let uuid = uuid_of(&change.player);
        // The event fires before the player handle reflects the new mode, so
        // build the destination contexts from the event's new_gamemode.
        let contexts = self
            .runtime
            .contexts_with_gamemode(&change.player, change.new_gamemode);
        if let Err(error) = self.runtime.refresh_uuid(uuid, &contexts).await {
            warn!(%error, "stonyperms gamemode-change refresh failed");
        }
        self.runtime.update_display_name(&change.player);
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
        let (before, after) = crate::chat::split_chat_parts(&config, &prefix, &name, &suffix);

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

#[cfg(test)]
mod tests {
    use super::{alias_pair, resolve_event_permission, vanilla_command_fallback};
    use crate::COMMAND_PERMISSIONS;
    use std::collections::BTreeMap;
    use stonyperms_core::local::{DataBundle, EngineConfig, Group, LocalEngine, Node, User};
    use uuid::Uuid;

    fn node(key: &str, value: bool) -> Node {
        Node {
            key: key.to_owned(),
            value,
            ..Node::default()
        }
    }

    fn eval(groups: Vec<Group>, user_nodes: Vec<Node>, perm: &str) -> Option<bool> {
        let user = User {
            uuid: Uuid::from_u128(1),
            username: "Steve".to_owned(),
            primary_group: "default".to_owned(),
            nodes: user_nodes,
            ..User::default()
        };
        let bundle = DataBundle {
            groups: groups.into_iter().map(|g| (g.name.clone(), g)).collect(),
            ..DataBundle::default()
        };
        let engine = LocalEngine::new(bundle, EngineConfig::default());
        resolve_event_permission(perm, |n| {
            engine
                .evaluate_at(Some(&user), n, &BTreeMap::new(), 1_000)
                .value
                .as_bool()
        })
    }

    #[test]
    fn command_permission_list_covers_gate_read_nodes_uniquely() {
        let mut unique = std::collections::BTreeSet::new();
        for node in COMMAND_PERMISSIONS {
            assert!(unique.insert(node), "duplicate node {node}");
        }
        for required in [
            "stonyperms.info",
            "stonyperms.check",
            "stonyperms.search",
            "stonyperms.sync",
            "stonyperms.log",
            "stonyperms.verbose",
            "stonyperms.tree",
            "stonyperms.export",
            "stonyperms.import",
            "stonyperms.user",
            "stonyperms.group",
            "stonyperms.track",
            "stonyperms.listgroups",
            "stonyperms.listtracks",
        ] {
            assert!(unique.contains(required), "missing {required}");
        }
    }

    #[test]
    fn alias_pairs_cover_both_admin_and_write_spellings() {
        assert_eq!(
            alias_pair("stonyperms-pumpkin:admin"),
            Some(("stonyperms-pumpkin:admin", "stonyperms.admin"))
        );
        assert_eq!(
            alias_pair("stonyperms.admin"),
            Some(("stonyperms-pumpkin:admin", "stonyperms.admin"))
        );
        assert_eq!(
            alias_pair("stonyperms-pumpkin:write"),
            Some(("stonyperms-pumpkin:write", "stonyperms.write"))
        );
        assert_eq!(
            alias_pair("stonyperms.write"),
            Some(("stonyperms-pumpkin:write", "stonyperms.write"))
        );
        assert_eq!(alias_pair("stonyperms.info"), None);
        assert_eq!(alias_pair("minecraft:command.gamemode"), None);
    }

    #[test]
    fn vanilla_command_fallback_only_maps_colon_command_nodes() {
        assert_eq!(
            vanilla_command_fallback("minecraft:command.gamemode"),
            Some("minecraft.command.gamemode".to_owned())
        );
        assert_eq!(
            vanilla_command_fallback("  Minecraft:Command.BanIP "),
            Some("minecraft.command.ban-ip".to_owned())
        );
        assert_eq!(
            vanilla_command_fallback("minecraft:command.pardonip"),
            Some("minecraft.command.pardon-ip".to_owned())
        );
        assert_eq!(vanilla_command_fallback("minecraft:command."), None);
        assert_eq!(vanilla_command_fallback("minecraft.command.gamemode"), None);
        assert_eq!(vanilla_command_fallback("stonyperms-pumpkin:admin"), None);
    }

    #[test]
    fn pumpkin_colon_node_falls_back_to_dot_node_and_wildcard() {
        let groups = vec![Group {
            name: "default".to_owned(),
            nodes: vec![node("minecraft.command.gamemode", true)],
            ..Group::default()
        }];
        assert_eq!(
            eval(groups, vec![], "minecraft:command.gamemode"),
            Some(true)
        );

        let wildcard_groups = vec![Group {
            name: "default".to_owned(),
            nodes: vec![node("minecraft.command.*", true)],
            ..Group::default()
        }];
        assert_eq!(
            eval(wildcard_groups, vec![], "minecraft:command.teleport"),
            Some(true)
        );
    }

    #[test]
    fn explicit_pumpkin_colon_node_overrides_dot_fallback() {
        let deny_exact = vec![Group {
            name: "default".to_owned(),
            nodes: vec![
                node("minecraft.command.*", true),
                node("minecraft:command.gamemode", false),
            ],
            ..Group::default()
        }];
        assert_eq!(
            eval(deny_exact, vec![], "minecraft:command.gamemode"),
            Some(false)
        );

        let allow_exact = vec![Group {
            name: "default".to_owned(),
            nodes: vec![
                node("minecraft.command.gamemode", false),
                node("minecraft:command.gamemode", true),
            ],
            ..Group::default()
        }];
        assert_eq!(
            eval(allow_exact, vec![], "minecraft:command.gamemode"),
            Some(true)
        );
    }

    #[test]
    fn undefined_when_neither_colon_nor_dot_node_matches() {
        let groups = vec![Group {
            name: "default".to_owned(),
            nodes: vec![node("minecraft.command.kick", true)],
            ..Group::default()
        }];
        assert_eq!(eval(groups, vec![], "minecraft:command.ban"), None);
    }
}
