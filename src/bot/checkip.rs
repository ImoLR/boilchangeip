use teloxide::prelude::*;

use crate::{
    config::{AppConfig, ResolvedSelection, ServerSelection},
    hooks::{start_checkip_with, HookSpawner, SystemSpawner},
};

/// `/checkip` (all) or `/checkip <server id>`: starts BOIL_CHECKIP_COMMAND and returns at once;
/// the external command reports its result itself.
pub(super) async fn tg_checkip(bot: &Bot, chat_id: ChatId, config: &AppConfig, arg: &str) {
    let reply = checkip_reply(config, chat_id, arg, &SystemSpawner);
    let _ = bot.send_message(chat_id, reply).await;
}

fn checkip_reply(
    config: &AppConfig,
    chat_id: ChatId,
    arg: &str,
    spawner: &dyn HookSpawner,
) -> String {
    if config.hooks.checkip.is_none() {
        return "未配置 IP 检测".to_string();
    }
    let arg = arg.trim();
    let server_id = if arg.is_empty() {
        None
    } else {
        match config.resolve_servers(ServerSelection::Id(arg)) {
            Ok(ResolvedSelection::One(server)) => Some(server.id.as_str()),
            Ok(ResolvedSelection::All(_)) => None,
            Err(error) => return format!("❌ {error}"),
        }
    };
    match start_checkip_with(config, server_id, &chat_id.to_string(), spawner) {
        Some(true) => "🔍 已开始检测，结果稍后发送".to_string(),
        Some(false) => "❌ IP 检测启动失败，请查看日志".to_string(),
        None => "未配置 IP 检测".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bot::test_support::app_config,
        hooks::{tests::RecordingSpawner, HookConfig},
    };

    fn configured() -> AppConfig {
        let mut config = app_config();
        config.hooks = HookConfig {
            checkip: Some(
                [
                    "tool",
                    "check",
                    "--server",
                    "{server_id}",
                    "--chat",
                    "{chat_id}",
                ]
                .map(String::from)
                .to_vec(),
            ),
            ..Default::default()
        };
        config
    }

    #[test]
    fn not_configured_replies_and_spawns_nothing() {
        let spawner = RecordingSpawner::default();
        assert_eq!(
            checkip_reply(&app_config(), ChatId(12345), "", &spawner),
            "未配置 IP 检测"
        );
        assert!(spawner.argvs().is_empty());
    }

    #[test]
    fn all_servers_omit_the_server_flag() {
        let spawner = RecordingSpawner::default();
        assert_eq!(
            checkip_reply(&configured(), ChatId(12345), "  ", &spawner),
            "🔍 已开始检测，结果稍后发送"
        );
        assert_eq!(
            spawner.argvs(),
            vec![["tool", "check", "--chat", "12345"]
                .map(String::from)
                .to_vec()]
        );
    }

    #[test]
    fn one_server_is_validated_and_passed() {
        let spawner = RecordingSpawner::default();
        checkip_reply(&configured(), ChatId(12345), "jp_02", &spawner);
        assert_eq!(
            spawner.argvs(),
            vec![["tool", "check", "--server", "jp_02", "--chat", "12345"]
                .map(String::from)
                .to_vec()]
        );

        let reply = checkip_reply(&configured(), ChatId(12345), "nope", &spawner);
        assert!(reply.starts_with('❌'), "{reply}");
        assert_eq!(spawner.argvs().len(), 1);
    }

    #[test]
    fn spawn_failure_is_reported() {
        let spawner = RecordingSpawner {
            fail: true,
            ..Default::default()
        };
        assert_eq!(
            checkip_reply(&configured(), ChatId(1), "", &spawner),
            "❌ IP 检测启动失败，请查看日志"
        );
    }
}
