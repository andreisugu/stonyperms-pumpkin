//! `/spb` command tree for Pumpkin.

use std::sync::Arc;

use pumpkin_plugin_api::command::{
    Arg, ArgumentType, Command, CommandError, CommandNode, CommandSender, ConsumedArgs, StringType,
};
use pumpkin_plugin_api::commands::CommandHandler;
use pumpkin_plugin_api::{Server, TextComponent};

use crate::runtime::Runtime;

/// Root command, shown when `/spb` runs without arguments.
pub struct RootCommand {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl CommandHandler for RootCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
        _args: ConsumedArgs,
    ) -> std::result::Result<i32, CommandError> {
        let config = self.runtime.config();
        send(&sender, "&6StonyPerms &7(Pumpkin) &8- &f/spb status|refresh|check");
        send(
            &sender,
            &format!(
                "&7Mode: &f{:?} &8| &7Server: &f{} &8| &7API: &f{}",
                config.mode, config.server_name, config.api.base_url
            ),
        );
        Ok(1)
    }
}

/// `/spb status`.
pub struct StatusCommand {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl CommandHandler for StatusCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        _server: Server,
        _args: ConsumedArgs,
    ) -> std::result::Result<i32, CommandError> {
        let status = self.runtime.status();
        let config = self.runtime.config();
        send(&sender, "&6StonyPerms status");
        send(
            &sender,
            &format!(
                "&7Mode: &f{:?} &8| &7Server: &f{} &8| &7API: &f{}",
                config.mode, config.server_name, config.api.base_url
            ),
        );
        send(
            &sender,
            &format!(
                "&7Revision: &f{} &8| &7Write: &f{} &8| &7Cached players: &f{}",
                status.revision,
                self.runtime.client().write_enabled(),
                status.last_player_count
            ),
        );
        if let Some(error) = status.last_error {
            send(&sender, &format!("&cLast error: &f{error}"));
        } else {
            send(&sender, "&aLast refresh: ok");
        }
        Ok(1)
    }
}

/// `/spb refresh` (all players).
pub struct RefreshAllCommand {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl CommandHandler for RefreshAllCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        _args: ConsumedArgs,
    ) -> std::result::Result<i32, CommandError> {
        match self.runtime.refresh_all(&server).await {
            Ok(count) => {
                send(&sender, &format!("&aRefreshed &f{count}&a player snapshots"));
                Ok(1)
            }
            Err(error) => Err(failure(format!("refresh failed: {error}"))),
        }
    }
}

/// `/spb refresh <player>`.
pub struct RefreshPlayerCommand {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl CommandHandler for RefreshPlayerCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> std::result::Result<i32, CommandError> {
        let name = string_arg(&args, "player");
        let Some(player) = server.get_player_by_name(&name) else {
            return Err(failure(format!("player not found: {name}")));
        };
        match self.runtime.refresh_player(&player).await {
            Ok(()) => {
                send(&sender, &format!("&aRefreshed snapshot for &f{name}"));
                Ok(1)
            }
            Err(error) => Err(failure(format!("refresh failed: {error}"))),
        }
    }
}

/// `/spb check <player> <permission>`.
pub struct CheckCommand {
    /// Shared adapter state.
    pub runtime: Arc<Runtime>,
}

impl CommandHandler for CheckCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> std::result::Result<i32, CommandError> {
        let name = string_arg(&args, "player");
        let permission = string_arg(&args, "permission");
        let Some(player) = server.get_player_by_name(&name) else {
            return Err(failure(format!("player not found: {name}")));
        };
        let id = player.get_id();
        let uuid = uuid::Uuid::from_u64_pair(id.high, id.low);
        let contexts = self.runtime.contexts_for(&player);
        match self
            .runtime
            .check_authoritative(uuid, &permission, &contexts)
            .await
        {
            Ok(result) => {
                send(
                    &sender,
                    &format!(
                        "&e{permission} &7= &f{} &8({})",
                        result.value, result.source
                    ),
                );
                Ok(1)
            }
            Err(error) => Err(failure(format!("check failed: {error}"))),
        }
    }
}

/// Builds the `/spb` command tree.
#[must_use]
pub fn build(runtime: Arc<Runtime>) -> Command {
    let names = crate::COMMAND_NAMES.map(str::to_owned);
    let root = RootCommand {
        runtime: runtime.clone(),
    };
    let status = StatusCommand {
        runtime: runtime.clone(),
    };
    let refresh_all = RefreshAllCommand {
        runtime: runtime.clone(),
    };
    let refresh_player = RefreshPlayerCommand {
        runtime: runtime.clone(),
    };
    let check = CheckCommand {
        runtime,
    };

    let refresh = CommandNode::literal("refresh")
        .execute(refresh_all)
        .then(
            CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                .execute(refresh_player),
        );

    let check_node = CommandNode::literal("check")
        .then(
            CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                .then(
                    CommandNode::argument(
                        "permission",
                        &ArgumentType::String(StringType::SingleWord),
                    )
                    .execute(check),
                ),
        );

    Command::new(&names, "StonyPerms status, checks, refreshes, and administration")
        .execute(root)
        .then(CommandNode::literal("status").execute(status))
        .then(refresh)
        .then(check_node)
}

fn string_arg(args: &ConsumedArgs, key: &str) -> String {
    match args.get_value(key) {
        Arg::Simple(value) | Arg::Msg(value) => value,
        _ => String::new(),
    }
}

fn send(sender: &CommandSender, legacy: &str) {
    sender.send_message(TextComponent::from_legacy_string(legacy));
}

fn failure(message: impl Into<String>) -> CommandError {
    CommandError::CommandFailed(TextComponent::from_legacy_string(&format!(
        "&c{}",
        message.into()
    )))
}
