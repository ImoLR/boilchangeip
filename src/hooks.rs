//! Optional external commands: after the daemon changes IPs, and for Telegram `/checkip`.
//!
//! boil only starts the configured command (no shell, stdin null, not awaited) and logs failures;
//! it knows nothing about what the command does. Unset = nothing runs. Only the daemon loads these
//! settings (`config::load_daemon_config`); CLI commands such as `boil change` never carry them, so
//! an external tool may call `boil change` without triggering a hook again.

use std::{
    io::{Error, ErrorKind},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    config::AppConfig,
    reconnect::{ReconnectResult, ReconnectStatus},
};

pub const HOOK_AFTER_TIMER_ENV: &str = "BOIL_HOOK_AFTER_TIMER";
pub const HOOK_AFTER_CHANGE_ENV: &str = "BOIL_HOOK_AFTER_CHANGE";
pub const CHECKIP_COMMAND_ENV: &str = "BOIL_CHECKIP_COMMAND";

const SERVER_ID: &str = "{server_id}";
const CHAT_ID: &str = "{chat_id}";
const TS: &str = "{ts}";

/// Each command is argv (JSON array of strings in config.env).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookConfig {
    pub after_timer: Option<Vec<String>>,
    pub after_change: Option<Vec<String>>,
    pub checkip: Option<Vec<String>>,
}

impl HookConfig {
    /// Invalid values are logged and ignored: a hook typo must never stop the daemon.
    pub fn from_env_vars(vars: &[(&str, &str)]) -> Self {
        Self {
            after_timer: parse_command(vars, HOOK_AFTER_TIMER_ENV),
            after_change: parse_command(vars, HOOK_AFTER_CHANGE_ENV),
            checkip: parse_command(vars, CHECKIP_COMMAND_ENV),
        }
    }
}

fn parse_command(vars: &[(&str, &str)], key: &str) -> Option<Vec<String>> {
    let raw = vars
        .iter()
        .find_map(|(candidate, value)| (*candidate == key).then_some(*value))?;
    if raw.trim().is_empty() {
        return None;
    }
    match serde_json::from_str::<Vec<String>>(raw) {
        Ok(argv)
            if argv
                .first()
                .is_some_and(|program| !program.trim().is_empty()) =>
        {
            Some(argv)
        }
        Ok(_) => {
            log::warn!("{key} 为空数组或程序名为空，已忽略");
            None
        }
        Err(error) => {
            log::warn!("{key} 不是 JSON 字符串数组，已忽略: {error}");
            None
        }
    }
}

/// Starts a command without waiting for it. Behind a trait so tests never spawn anything.
pub trait HookSpawner: Send + Sync {
    fn spawn(&self, label: &str, argv: &[String]) -> std::io::Result<()>;
}

pub struct SystemSpawner;

impl HookSpawner for SystemSpawner {
    fn spawn(&self, label: &str, argv: &[String]) -> std::io::Result<()> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "命令为空"))?;
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        log::info!("{label} 已启动: {program}");
        // Reaped in a plain thread: never blocks the async runtime, no zombie left behind.
        let thread_label = label.to_string();
        let reaper = std::thread::Builder::new()
            .name("boil-hook".to_string())
            .spawn(move || {
                let label = thread_label;
                match child.wait_with_output() {
                    Ok(output) if output.status.success() => log::info!("{label} 已结束"),
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let stderr: String = stderr.trim().chars().take(500).collect();
                        log::warn!("{label} 退出异常: {}: {stderr}", output.status);
                    }
                    Err(error) => log::warn!("{label} 等待结束失败: {error}"),
                }
            });
        if let Err(error) = reaper {
            log::warn!("{label} 无法创建等待线程: {error}");
        }
        Ok(())
    }
}

/// Global timer round finished (all servers of the round processed).
pub fn after_timer_round(config: &AppConfig) {
    after_timer_round_with(config, &SystemSpawner);
}

/// A single server changed outside the global round; only a confirmed success fires.
pub fn after_change(config: &AppConfig, result: &ReconnectResult) {
    after_change_with(config, result, &SystemSpawner);
}

pub(crate) fn after_timer_round_with(config: &AppConfig, spawner: &dyn HookSpawner) -> bool {
    fire(
        HOOK_AFTER_TIMER_ENV,
        config.hooks.after_timer.as_deref(),
        None,
        config.tg_chat_id.as_deref(),
        spawner,
    )
}

pub(crate) fn after_change_with(
    config: &AppConfig,
    result: &ReconnectResult,
    spawner: &dyn HookSpawner,
) -> bool {
    if result.status != ReconnectStatus::Success {
        return false;
    }
    fire(
        HOOK_AFTER_CHANGE_ENV,
        config.hooks.after_change.as_deref(),
        Some(&result.server_id),
        config.tg_chat_id.as_deref(),
        spawner,
    )
}

/// Telegram `/checkip`. `None` = not configured, `Some(started)` otherwise.
pub(crate) fn start_checkip_with(
    config: &AppConfig,
    server_id: Option<&str>,
    chat_id: &str,
    spawner: &dyn HookSpawner,
) -> Option<bool> {
    let template = config.hooks.checkip.as_deref()?;
    Some(fire(
        CHECKIP_COMMAND_ENV,
        Some(template),
        server_id,
        Some(chat_id),
        spawner,
    ))
}

fn fire(
    label: &str,
    template: Option<&[String]>,
    server_id: Option<&str>,
    chat_id: Option<&str>,
    spawner: &dyn HookSpawner,
) -> bool {
    let Some(template) = template else {
        return false;
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
        .to_string();
    let argv = render(template, server_id, chat_id, &ts);
    if argv.is_empty() {
        log::warn!("{label} 替换占位符后为空，跳过");
        return false;
    }
    match spawner.spawn(label, &argv) {
        Ok(()) => true,
        Err(error) => {
            log::warn!("{label} 启动失败: {error}");
            false
        }
    }
}

/// Fills `{server_id}` / `{chat_id}` / `{ts}`. A whole-argument placeholder without a value is
/// dropped together with the flag right before it (`--server {server_id}`), `--flag={x}` without a
/// value is dropped, and values embedded in a longer argument keep only `[A-Za-z0-9_-]` (other
/// characters become `_`) so e.g. a systemd unit name stays valid.
fn render(
    template: &[String],
    server_id: Option<&str>,
    chat_id: Option<&str>,
    ts: &str,
) -> Vec<String> {
    let value_of = |placeholder: &str| -> Option<&str> {
        match placeholder {
            SERVER_ID => server_id,
            CHAT_ID => chat_id,
            TS => Some(ts),
            _ => None,
        }
        .filter(|value| !value.is_empty())
    };

    let mut argv: Vec<String> = Vec::with_capacity(template.len());
    let mut last_is_flag = false;
    for arg in template {
        if [SERVER_ID, CHAT_ID, TS].contains(&arg.as_str()) {
            match value_of(arg) {
                Some(value) => argv.push(value.to_string()),
                None if last_is_flag => {
                    argv.pop();
                }
                None => {}
            }
            last_is_flag = false;
            continue;
        }
        if let Some((flag, placeholder)) = arg.split_once('=') {
            if flag.starts_with('-') && [SERVER_ID, CHAT_ID, TS].contains(&placeholder) {
                if let Some(value) = value_of(placeholder) {
                    argv.push(format!("{flag}={value}"));
                }
                last_is_flag = false;
                continue;
            }
        }
        let mut rendered = arg.clone();
        for placeholder in [SERVER_ID, CHAT_ID, TS] {
            if rendered.contains(placeholder) {
                let value = value_of(placeholder).map(unit_safe).unwrap_or_default();
                rendered = rendered.replace(placeholder, &value);
            }
        }
        last_is_flag = rendered.starts_with('-') && !rendered.contains('=') && rendered == *arg;
        argv.push(rendered);
    }
    argv
}

fn unit_safe(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Records argv instead of starting anything.
    #[derive(Default)]
    pub(crate) struct RecordingSpawner {
        pub(crate) calls: Mutex<Vec<(String, Vec<String>)>>,
        pub(crate) fail: bool,
    }

    impl RecordingSpawner {
        pub(crate) fn argvs(&self) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, argv)| argv.clone())
                .collect()
        }
    }

    impl HookSpawner for RecordingSpawner {
        fn spawn(&self, label: &str, argv: &[String]) -> std::io::Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push((label.to_string(), argv.to_vec()));
            if self.fail {
                return Err(Error::new(ErrorKind::NotFound, "mock spawn failure"));
            }
            Ok(())
        }
    }

    // The exact production values (interface contract with ip-check).
    pub(crate) const PROD_AFTER_TIMER: &str = r#"["systemd-run","--no-block","--collect","--unit=ip-check-timer-{ts}","/usr/local/bin/ip-check","run","--trigger","boil-timer"]"#;
    pub(crate) const PROD_AFTER_CHANGE: &str = r#"["systemd-run","--no-block","--collect","--unit=ip-check-change-{server_id}-{ts}","/usr/local/bin/ip-check","run","--trigger","boil-change","--server","{server_id}"]"#;
    pub(crate) const PROD_CHECKIP: &str = r#"["systemd-run","--no-block","--collect","--unit=ip-check-tg-{ts}","/usr/local/bin/ip-check","check","--server","{server_id}","--chat","{chat_id}"]"#;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn base_config() -> AppConfig {
        AppConfig {
            servers: Vec::new(),
            global_timer: None,
            change_ip_cooldown: None,
            tg_token: None,
            tg_chat_id: Some("5746613245".to_string()),
            tg_pair_code: None,
            tg_pair_expires_at: None,
            migration_notice: None,
            hooks: HookConfig::default(),
        }
    }

    fn prod_config() -> AppConfig {
        let mut config = base_config();
        config.hooks = HookConfig::from_env_vars(&[
            (HOOK_AFTER_TIMER_ENV, PROD_AFTER_TIMER),
            (HOOK_AFTER_CHANGE_ENV, PROD_AFTER_CHANGE),
            (CHECKIP_COMMAND_ENV, PROD_CHECKIP),
        ]);
        config
    }

    fn result(server_id: &str, status: ReconnectStatus) -> ReconnectResult {
        ReconnectResult {
            server_id: server_id.to_string(),
            server_name: server_id.to_string(),
            old_ip: None,
            new_ip: None,
            changed: status == ReconnectStatus::Success,
            uses_left: None,
            next_allowed_at: None,
            status,
            message: None,
            poll_attempts: 0,
            dial_attempts: 0,
            provider_dial_count: None,
            follow_up: None,
        }
    }

    /// Replaces the varying unix timestamp so argv can be compared exactly.
    fn without_ts(argv: Vec<String>) -> Vec<String> {
        argv.into_iter()
            .map(|arg| match arg.rsplit_once('-') {
                Some((head, tail))
                    if tail.len() >= 10 && tail.chars().all(|ch| ch.is_ascii_digit()) =>
                {
                    format!("{head}-TS")
                }
                _ => arg,
            })
            .collect()
    }

    #[test]
    fn absent_or_invalid_config_runs_nothing() {
        assert_eq!(HookConfig::from_env_vars(&[]), HookConfig::default());
        let invalid = HookConfig::from_env_vars(&[
            (HOOK_AFTER_TIMER_ENV, "not-json"),
            (HOOK_AFTER_CHANGE_ENV, "[]"),
            (CHECKIP_COMMAND_ENV, r#"["", "x"]"#),
        ]);
        assert_eq!(invalid, HookConfig::default());

        let config = base_config();
        let spawner = RecordingSpawner::default();
        assert!(!after_timer_round_with(&config, &spawner));
        assert!(!after_change_with(
            &config,
            &result("hk-01", ReconnectStatus::Success),
            &spawner
        ));
        assert_eq!(start_checkip_with(&config, None, "12345", &spawner), None);
        assert!(spawner.argvs().is_empty());
    }

    #[test]
    fn after_timer_uses_prod_command() {
        let spawner = RecordingSpawner::default();
        assert!(after_timer_round_with(&prod_config(), &spawner));
        assert_eq!(
            spawner
                .argvs()
                .into_iter()
                .map(without_ts)
                .collect::<Vec<_>>(),
            vec![strings(&[
                "systemd-run",
                "--no-block",
                "--collect",
                "--unit=ip-check-timer-TS",
                "/usr/local/bin/ip-check",
                "run",
                "--trigger",
                "boil-timer",
            ])]
        );
    }

    #[test]
    fn after_change_fires_only_on_confirmed_success() {
        let config = prod_config();
        let spawner = RecordingSpawner::default();
        for status in [
            ReconnectStatus::Disabled,
            ReconnectStatus::PreflightFailed,
            ReconnectStatus::RateLimited,
            ReconnectStatus::ApiRejected,
            ReconnectStatus::ChangeAcceptedButUnconfirmed,
            ReconnectStatus::InvalidResponse,
            ReconnectStatus::ProviderFailed,
        ] {
            assert!(!after_change_with(
                &config,
                &result("hk-01", status),
                &spawner
            ));
        }
        assert!(spawner.argvs().is_empty());

        assert!(after_change_with(
            &config,
            &result("server-1", ReconnectStatus::Success),
            &spawner
        ));
        assert_eq!(
            spawner
                .argvs()
                .into_iter()
                .map(without_ts)
                .collect::<Vec<_>>(),
            vec![strings(&[
                "systemd-run",
                "--no-block",
                "--collect",
                "--unit=ip-check-change-server-1-TS",
                "/usr/local/bin/ip-check",
                "run",
                "--trigger",
                "boil-change",
                "--server",
                "server-1",
            ])]
        );
    }

    #[test]
    fn checkip_without_server_drops_the_server_flag() {
        let spawner = RecordingSpawner::default();
        assert_eq!(
            start_checkip_with(&prod_config(), None, "5746613245", &spawner),
            Some(true)
        );
        assert_eq!(
            spawner
                .argvs()
                .into_iter()
                .map(without_ts)
                .collect::<Vec<_>>(),
            vec![strings(&[
                "systemd-run",
                "--no-block",
                "--collect",
                "--unit=ip-check-tg-TS",
                "/usr/local/bin/ip-check",
                "check",
                "--chat",
                "5746613245",
            ])]
        );
    }

    #[test]
    fn checkip_with_server_passes_it() {
        let spawner = RecordingSpawner::default();
        assert_eq!(
            start_checkip_with(&prod_config(), Some("server-4"), "-1001", &spawner),
            Some(true)
        );
        let argv = spawner.argvs().remove(0);
        assert_eq!(
            argv[5..],
            strings(&["check", "--server", "server-4", "--chat", "-1001"])[..]
        );
    }

    #[test]
    fn spawn_failure_is_reported_not_raised() {
        let spawner = RecordingSpawner {
            fail: true,
            ..Default::default()
        };
        assert_eq!(
            start_checkip_with(&prod_config(), None, "1", &spawner),
            Some(false)
        );
        assert!(!after_timer_round_with(&prod_config(), &spawner));
    }

    #[test]
    fn system_spawner_reports_missing_program_and_does_not_wait() {
        let missing = strings(&["/nonexistent/boil-hook-test"]);
        assert!(SystemSpawner.spawn("test", &missing).is_err());
        assert!(SystemSpawner.spawn("test", &[]).is_err());
        // `sleep 5` would block if the spawner waited for the child.
        let started = std::time::Instant::now();
        assert!(SystemSpawner
            .spawn("test", &strings(&["sleep", "5"]))
            .is_ok());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn render_handles_flag_forms_and_sanitizes_embedded_values() {
        let template = strings(&[
            "tool",
            "--server={server_id}",
            "-s",
            "{server_id}",
            "--unit=x-{server_id}-{chat_id}",
            "{chat_id}",
            "--ts",
            "{ts}",
        ]);
        assert_eq!(
            render(&template, None, None, "100"),
            strings(&["tool", "--unit=x--", "--ts", "100"])
        );
        assert_eq!(
            render(&template, Some("a b"), Some("-1/2"), "100"),
            strings(&[
                "tool",
                "--server=a b",
                "-s",
                "a b",
                "--unit=x-a_b--1_2",
                "-1/2",
                "--ts",
                "100",
            ])
        );
        // A positional placeholder without a flag before it is just dropped.
        assert_eq!(
            render(&strings(&["tool", "run", "{server_id}"]), None, None, "1"),
            strings(&["tool", "run"])
        );
    }
}
