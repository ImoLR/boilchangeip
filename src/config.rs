use anyhow::Context as _;
use dialoguer::{Confirm, Input};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use teloxide::prelude::*;

use crate::hooks::HookConfig;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const BOIL_SERVERS_ENV: &str = "BOIL_SERVERS";
const BOIL_GLOBAL_TIMER_ENV: &str = "BOIL_GLOBAL_TIMER";
const BOIL_CHANGEIP_COOLDOWN_ENV: &str = "BOIL_CHANGEIP_COOLDOWN";
const TG_PAIR_CODE_ENV: &str = "TG_PAIR_CODE";
const TG_PAIR_EXPIRES_AT_ENV: &str = "TG_PAIR_EXPIRES_AT";
const TG_PAIR_TTL_SECONDS: u64 = 300;

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(value: String) -> anyhow::Result<Self> {
        anyhow::ensure!(!value.trim().is_empty(), "Token 不能为空");
        Ok(Self(value))
    }

    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    #[cfg(test)]
    pub(crate) fn from_test_value(value: &str) -> Self {
        Self(value.to_string())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct PairingCode(String);

impl PairingCode {
    pub fn new(value: String) -> anyhow::Result<Self> {
        let trimmed = value.trim().to_ascii_uppercase();
        anyhow::ensure!(!trimmed.is_empty(), "配对码不能为空");
        Ok(Self(trimmed))
    }

    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ServerTimerConfig {
    pub enabled: bool,
    pub cron: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerProvider {
    #[default]
    Boil,
    FachostSeednet,
    Pqs,
    TcscloudSeednet,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct FacHostSeednetConfig {
    pub ssh_host: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub ssh_key_path: PathBuf,
    /// Optional dedicated known_hosts file with the pinned host key. When set, SSH uses strict
    /// checking (a mismatch = "not ready yet"); when unset the legacy accept-new behaviour stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts_path: Option<PathBuf>,
    /// Name the pinned key is stored under; defaults to `ssh_host`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_alias: Option<String>,
}

impl FacHostSeednetConfig {
    pub fn host_key_alias(&self) -> &str {
        self.host_key_alias
            .as_deref()
            .filter(|alias| !alias.trim().is_empty())
            .unwrap_or(&self.ssh_host)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct TcscloudSeednetConfig {
    pub ssh_host: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub ssh_key_path: PathBuf,
    /// Dedicated known_hosts file with the pinned host key (strict checking, never accept-new).
    pub known_hosts_path: PathBuf,
    /// Name the pinned key is stored under; defaults to `ssh_host`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_alias: Option<String>,
}

impl TcscloudSeednetConfig {
    pub fn host_key_alias(&self) -> &str {
        self.host_key_alias
            .as_deref()
            .filter(|alias| !alias.trim().is_empty())
            .unwrap_or(&self.ssh_host)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct PqsConfig {
    pub token: SecretToken,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_changeip_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_changeip_available_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_old_ip: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_attempts: Option<u8>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ChangeIpCooldownConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_changeip_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_changeip_available_at: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ServerConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provider: ServerProvider,
    #[serde(default, skip_serializing_if = "SecretToken::is_empty")]
    pub token: SecretToken,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fachost_seednet: Option<FacHostSeednetConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pqs: Option<PqsConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcscloud_seednet: Option<TcscloudSeednetConfig>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<ServerTimerConfig>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub servers: Vec<ServerConfig>,
    pub global_timer: Option<ServerTimerConfig>,
    pub change_ip_cooldown: Option<ChangeIpCooldownConfig>,
    pub tg_token: Option<String>,
    pub tg_chat_id: Option<String>,
    pub tg_pair_code: Option<PairingCode>,
    pub tg_pair_expires_at: Option<u64>,
    pub migration_notice: Option<String>,
    /// External commands; only the daemon loads them (`load_daemon_config`), the CLI never does.
    pub hooks: HookConfig,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("servers", &self.servers)
            .field("global_timer", &self.global_timer)
            .field("change_ip_cooldown", &self.change_ip_cooldown)
            .field("tg_token", &self.tg_token.as_ref().map(|_| "<redacted>"))
            .field("tg_chat_id", &self.tg_chat_id)
            .field(
                "tg_pair_code",
                &self.tg_pair_code.as_ref().map(|_| "<redacted>"),
            )
            .field("tg_pair_expires_at", &self.tg_pair_expires_at)
            .field("migration_notice", &self.migration_notice)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerSelection<'a> {
    Unspecified,
    Id(&'a str),
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedSelection<'a> {
    One(&'a ServerConfig),
    All(Vec<&'a ServerConfig>),
}

impl AppConfig {
    pub fn from_env_vars<'a, I>(vars: I) -> anyhow::Result<Self>
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let vars: Vec<(&str, &str)> = vars.into_iter().collect();
        let servers_json = vars
            .iter()
            .find_map(|(key, value)| (*key == BOIL_SERVERS_ENV).then_some(*value));

        let Some(servers_json) = servers_json else {
            if has_legacy_boil_config(&vars) {
                return Ok(Self {
                    servers: Vec::new(),
                    global_timer: parse_global_timer(&vars)?,
                    change_ip_cooldown: parse_change_ip_cooldown(&vars)?,
                    tg_token: find_var(&vars, "TG_TOKEN").map(str::to_string),
                    tg_chat_id: find_var(&vars, "TG_CHAT_ID").map(str::to_string),
                    tg_pair_code: parse_pairing_code(&vars)?,
                    tg_pair_expires_at: parse_pair_expires_at(&vars)?,
                    migration_notice: Some(legacy_config_migration_notice().to_string()),
                    hooks: HookConfig::default(),
                });
            }
            anyhow::bail!("缺少 BOIL_SERVERS 配置");
        };

        let servers: Vec<ServerConfig> = serde_json::from_str(servers_json)
            .context("BOIL_SERVERS JSON 解析失败，请检查多 VPS 配置格式")?;
        validate_servers(&servers)?;

        Ok(Self {
            servers,
            global_timer: parse_global_timer(&vars)?,
            change_ip_cooldown: parse_change_ip_cooldown(&vars)?,
            tg_token: find_var(&vars, "TG_TOKEN").map(str::to_string),
            tg_chat_id: find_var(&vars, "TG_CHAT_ID").map(str::to_string),
            tg_pair_code: parse_pairing_code(&vars)?,
            tg_pair_expires_at: parse_pair_expires_at(&vars)?,
            migration_notice: None,
            hooks: HookConfig::default(),
        })
    }

    pub fn resolve_servers<'a>(
        &'a self,
        selection: ServerSelection<'_>,
    ) -> anyhow::Result<ResolvedSelection<'a>> {
        resolve_servers(&self.servers, selection)
    }

    pub fn has_tg(&self) -> bool {
        self.tg_token.is_some()
    }
}

/// Config for CLI commands: never carries hooks, so e.g. `boil change` cannot fire one.
pub fn load_app_config() -> anyhow::Result<AppConfig> {
    app_config_from_owned_vars(&load_config_vars()?, false)
}

/// Config for the daemon / bot: same as `load_app_config` plus the optional hook commands.
pub fn load_daemon_config() -> anyhow::Result<AppConfig> {
    app_config_from_owned_vars(&load_config_vars()?, true)
}

fn load_config_vars() -> anyhow::Result<Vec<(String, String)>> {
    let path = config_path();
    let mut owned_vars: Vec<(String, String)> = Vec::new();
    if path.exists() {
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("无法读取配置文件: {}", path.display()))?;
        owned_vars.extend(parse_config_env_content(&content)?);
    } else {
        dotenvy::dotenv().ok();
    }
    owned_vars.extend(std::env::vars());
    Ok(owned_vars)
}

fn app_config_from_owned_vars(
    owned_vars: &[(String, String)],
    with_hooks: bool,
) -> anyhow::Result<AppConfig> {
    let borrowed_vars: Vec<(&str, &str)> = owned_vars
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let mut config = AppConfig::from_env_vars(borrowed_vars.iter().copied())?;
    if with_hooks {
        config.hooks = HookConfig::from_env_vars(&borrowed_vars);
    }
    Ok(config)
}

pub fn save_app_config(config: &AppConfig) -> anyhow::Result<()> {
    save_app_config_to_path(config, &config_path())
}

#[cfg(not(test))]
pub fn persist_change_ip_cooldown(cooldown: &ChangeIpCooldownConfig) -> anyhow::Result<()> {
    let mut config = load_app_config()?;
    config.change_ip_cooldown = Some(cooldown.clone());
    save_app_config(&config)
}

#[cfg(not(test))]
pub fn persist_pqs_reconnect_state(
    server_id: &str,
    last_changeip_at: Option<i64>,
    next_changeip_available_at: Option<i64>,
    pending_old_ip: Option<IpAddr>,
    pending_attempts: Option<u8>,
) -> anyhow::Result<()> {
    let mut config = load_app_config()?;
    let server = config
        .servers
        .iter_mut()
        .find(|server| server.id == server_id)
        .with_context(|| format!("未找到 PQS server id: {server_id}"))?;
    anyhow::ensure!(
        server.provider == ServerProvider::Pqs,
        "server id '{server_id}' 不是 PQS Provider"
    );
    let pqs = server
        .pqs
        .as_mut()
        .with_context(|| format!("server id '{server_id}' 缺少 pqs 配置"))?;
    pqs.last_changeip_at = last_changeip_at;
    pqs.next_changeip_available_at = next_changeip_available_at;
    pqs.pending_old_ip = pending_old_ip;
    pqs.pending_attempts = pending_attempts;
    save_app_config_to_path_inner(&config, &config_path(), false)
}

pub(crate) fn save_app_config_to_path(
    config: &AppConfig,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    save_app_config_to_path_inner(config, path, true)
}

fn save_app_config_to_path_inner(
    config: &AppConfig,
    path: &std::path::Path,
    preserve_existing_pqs_state: bool,
) -> anyhow::Result<()> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let mut servers = config.servers.clone();
    if preserve_existing_pqs_state {
        merge_existing_pqs_runtime_state(&existing, &mut servers);
    }
    validate_servers(&servers)?;
    if let Some(timer) = &config.global_timer {
        validate_timer_config(timer).context("BOIL_GLOBAL_TIMER 配置无效")?;
    }
    if let Some(cooldown) = &config.change_ip_cooldown {
        validate_change_ip_cooldown(cooldown).context("BOIL_CHANGEIP_COOLDOWN 配置无效")?;
    }

    let servers_json = serde_json::to_string_pretty(&servers)?;
    let servers_line = format!("{BOIL_SERVERS_ENV}={}", shell_single_quote(&servers_json));
    let global_timer_line = match &config.global_timer {
        Some(timer) => {
            let timer_json = serde_json::to_string_pretty(timer)?;
            Some(format!(
                "{BOIL_GLOBAL_TIMER_ENV}={}",
                shell_single_quote(&timer_json)
            ))
        }
        None => None,
    };
    let change_ip_cooldown_line = match &config.change_ip_cooldown {
        Some(cooldown) => {
            let cooldown_json = serde_json::to_string_pretty(cooldown)?;
            Some(format!(
                "{BOIL_CHANGEIP_COOLDOWN_ENV}={}",
                shell_single_quote(&cooldown_json)
            ))
        }
        None => None,
    };
    let tg_chat_id_line = config
        .tg_chat_id
        .as_ref()
        .map(|chat_id| format!("TG_CHAT_ID={}", shell_single_quote(chat_id)));
    let tg_pair_code_line = config.tg_pair_code.as_ref().map(|code| {
        format!(
            "{TG_PAIR_CODE_ENV}={}",
            shell_single_quote(code.expose_secret())
        )
    });
    let tg_pair_expires_at_line = config
        .tg_pair_expires_at
        .map(|expires_at| format!("{TG_PAIR_EXPIRES_AT_ENV}={expires_at}"));
    let mut replaced = false;
    let mut global_replaced = false;
    let mut cooldown_replaced = false;
    let mut tg_chat_id_replaced = false;
    let mut tg_pair_code_replaced = false;
    let mut tg_pair_expires_at_replaced = false;
    let mut lines = Vec::new();

    let mut existing_lines = existing.lines().peekable();
    while let Some(line) = existing_lines.next() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(&format!("{BOIL_SERVERS_ENV}=")) {
            lines.push(servers_line.clone());
            skip_multiline_single_quoted_value(trimmed, &mut existing_lines);
            replaced = true;
        } else if trimmed.starts_with(&format!("{BOIL_GLOBAL_TIMER_ENV}=")) {
            if let Some(line) = &global_timer_line {
                lines.push(line.clone());
            }
            skip_multiline_single_quoted_value(trimmed, &mut existing_lines);
            global_replaced = true;
        } else if trimmed.starts_with(&format!("{BOIL_CHANGEIP_COOLDOWN_ENV}=")) {
            if let Some(line) = &change_ip_cooldown_line {
                lines.push(line.clone());
                skip_multiline_single_quoted_value(trimmed, &mut existing_lines);
            } else {
                lines.push(line.to_string());
            }
            cooldown_replaced = true;
        } else if trimmed.starts_with("TG_CHAT_ID=") {
            if let Some(line) = &tg_chat_id_line {
                lines.push(line.clone());
            } else {
                lines.push(line.to_string());
            }
            tg_chat_id_replaced = true;
        } else if trimmed.starts_with(&format!("{TG_PAIR_CODE_ENV}=")) {
            if let Some(line) = &tg_pair_code_line {
                lines.push(line.clone());
            }
            tg_pair_code_replaced = true;
        } else if trimmed.starts_with(&format!("{TG_PAIR_EXPIRES_AT_ENV}=")) {
            if let Some(line) = &tg_pair_expires_at_line {
                lines.push(line.clone());
            }
            tg_pair_expires_at_replaced = true;
        } else {
            lines.push(line.to_string());
        }
    }

    if !replaced {
        lines.insert(0, servers_line);
    }
    if !global_replaced {
        if let Some(line) = global_timer_line {
            lines.insert(1.min(lines.len()), line);
        }
    }
    if !cooldown_replaced {
        if let Some(line) = change_ip_cooldown_line {
            lines.insert(2.min(lines.len()), line);
        }
    }
    if !tg_chat_id_replaced {
        if let Some(line) = tg_chat_id_line {
            lines.push(line);
        }
    }
    if !tg_pair_code_replaced {
        if let Some(line) = tg_pair_code_line {
            lines.push(line);
        }
    }
    if !tg_pair_expires_at_replaced {
        if let Some(line) = tg_pair_expires_at_line {
            lines.push(line);
        }
    }

    let mut content = lines.join("\n");
    content.push('\n');

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录: {}", parent.display()))?;
    }

    let temp_path = path.with_extension("env.tmp");
    std::fs::write(&temp_path, content)
        .with_context(|| format!("无法写入临时配置文件: {}", temp_path.display()))?;
    set_private_file_permissions(&temp_path)?;
    std::fs::rename(&temp_path, path)
        .with_context(|| format!("无法更新配置文件: {}", path.display()))?;
    set_private_file_permissions(path)?;

    Ok(())
}

fn merge_existing_pqs_runtime_state(existing: &str, servers: &mut [ServerConfig]) {
    let Ok(vars) = parse_config_env_content(existing) else {
        return;
    };
    let Some(existing_servers_json) = vars
        .iter()
        .find_map(|(key, value)| (key.as_str() == BOIL_SERVERS_ENV).then_some(value))
    else {
        return;
    };
    let Ok(existing_servers) = serde_json::from_str::<Vec<ServerConfig>>(existing_servers_json)
    else {
        return;
    };

    for server in servers {
        if server.provider != ServerProvider::Pqs {
            continue;
        }
        let Some(pqs) = server.pqs.as_mut() else {
            continue;
        };
        let Some(existing_pqs) = existing_servers
            .iter()
            .find(|existing_server| {
                existing_server.id == server.id && existing_server.provider == ServerProvider::Pqs
            })
            .and_then(|existing_server| existing_server.pqs.as_ref())
            .filter(|existing_pqs| existing_pqs.token == pqs.token)
        else {
            continue;
        };
        pqs.last_changeip_at = existing_pqs.last_changeip_at;
        pqs.next_changeip_available_at = existing_pqs.next_changeip_available_at;
        pqs.pending_old_ip = existing_pqs.pending_old_ip;
        pqs.pending_attempts = existing_pqs.pending_attempts;
    }
}

#[cfg(unix)]
fn set_private_file_permissions(path: &std::path::Path) -> anyhow::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("无法设置配置文件权限: {}", path.display()))
}

#[cfg(not(unix))]
fn set_private_file_permissions(_path: &std::path::Path) -> anyhow::Result<()> {
    Ok(())
}

pub fn resolve_servers<'a>(
    servers: &'a [ServerConfig],
    selection: ServerSelection<'_>,
) -> anyhow::Result<ResolvedSelection<'a>> {
    match selection {
        ServerSelection::Id(id) => {
            let server = servers
                .iter()
                .find(|server| server.id == id)
                .with_context(|| format!("未找到 server id: {id}"))?;
            anyhow::ensure!(server.enabled, "server id '{id}' 已禁用");
            Ok(ResolvedSelection::One(server))
        }
        ServerSelection::All => {
            let enabled = enabled_servers(servers);
            anyhow::ensure!(!enabled.is_empty(), "没有已启用的 VPS");
            Ok(ResolvedSelection::All(enabled))
        }
        ServerSelection::Unspecified => {
            let enabled = enabled_servers(servers);
            match enabled.as_slice() {
                [] => anyhow::bail!("没有已启用的 VPS"),
                [server] => Ok(ResolvedSelection::One(server)),
                [_, _, ..] => {
                    anyhow::bail!("检测到多台已启用 VPS，必须明确指定 server id 或使用 --all")
                }
            }
        }
    }
}

fn enabled_servers(servers: &[ServerConfig]) -> Vec<&ServerConfig> {
    servers.iter().filter(|server| server.enabled).collect()
}

fn validate_servers(servers: &[ServerConfig]) -> anyhow::Result<()> {
    let mut ids = HashSet::new();

    for server in servers {
        validate_server_id(&server.id)?;
        anyhow::ensure!(
            !server.name.trim().is_empty(),
            "server id '{}' 的 name 不能为空",
            server.id
        );
        match server.provider {
            ServerProvider::Boil => {
                anyhow::ensure!(
                    !server.token.is_empty(),
                    "server id '{}' 的 token 不能为空",
                    server.id
                );
                anyhow::ensure!(
                    !server.id.contains(server.token.expose_secret()),
                    "server id '{}' 不得包含 token",
                    server.id
                );
                anyhow::ensure!(
                    server.pqs.is_none(),
                    "server id '{}' 的 Boil 配置不得包含 pqs 配置",
                    server.id
                );
                ensure_no_tcscloud_config(server)?;
            }
            ServerProvider::FachostSeednet => {
                anyhow::ensure!(
                    server.token.is_empty(),
                    "server id '{}' 的 fachost_seednet 配置不得包含 Boil token",
                    server.id
                );
                let fachost = server.fachost_seednet.as_ref().with_context(|| {
                    format!("server id '{}' 缺少 fachost_seednet 配置", server.id)
                })?;
                anyhow::ensure!(
                    !fachost.ssh_host.trim().is_empty(),
                    "server id '{}' 的 SSH host 不能为空",
                    server.id
                );
                anyhow::ensure!(
                    fachost.ssh_host.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' || byte == b':'
                    }),
                    "server id '{}' 的 SSH host 含非法字符",
                    server.id
                );
                anyhow::ensure!(
                    fachost.ssh_port > 0,
                    "server id '{}' 的 SSH port 无效",
                    server.id
                );
                anyhow::ensure!(
                    !fachost.ssh_user.trim().is_empty(),
                    "server id '{}' 的 SSH user 不能为空",
                    server.id
                );
                anyhow::ensure!(
                    fachost
                        .ssh_user
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'),
                    "server id '{}' 的 SSH user 含非法字符",
                    server.id
                );
                anyhow::ensure!(
                    fachost.ssh_key_path.is_absolute(),
                    "server id '{}' 的 SSH key path 必须是绝对路径",
                    server.id
                );
                if let Some(known_hosts_path) = &fachost.known_hosts_path {
                    anyhow::ensure!(
                        known_hosts_path.is_absolute(),
                        "server id '{}' 的 known_hosts path 必须是绝对路径",
                        server.id
                    );
                    // ssh splits UserKnownHostsFile on whitespace and expands `%` tokens.
                    anyhow::ensure!(
                        [&fachost.ssh_key_path, known_hosts_path]
                            .iter()
                            .all(|path| {
                                path.to_str().is_some_and(|value| {
                                    !value.contains(char::is_whitespace) && !value.contains('%')
                                })
                            }),
                        "server id '{}' 的 SSH key / known_hosts path 不得包含空白或 %",
                        server.id
                    );
                }
                if let Some(alias) = &fachost.host_key_alias {
                    anyhow::ensure!(
                        is_safe_ssh_host(alias),
                        "server id '{}' 的 host_key_alias 为空或含非法字符",
                        server.id
                    );
                }
                anyhow::ensure!(
                    server.pqs.is_none(),
                    "server id '{}' 的 fachost_seednet 配置不得包含 pqs 配置",
                    server.id
                );
                ensure_no_tcscloud_config(server)?;
            }
            ServerProvider::Pqs => {
                anyhow::ensure!(
                    server.token.is_empty(),
                    "server id '{}' 的 pqs 配置不得包含 Boil token",
                    server.id
                );
                anyhow::ensure!(
                    server.fachost_seednet.is_none(),
                    "server id '{}' 的 pqs 配置不得包含 fachost_seednet 配置",
                    server.id
                );
                let pqs = server
                    .pqs
                    .as_ref()
                    .with_context(|| format!("server id '{}' 缺少 pqs 配置", server.id))?;
                anyhow::ensure!(
                    !pqs.token.is_empty(),
                    "server id '{}' 的 PQS token 不能为空",
                    server.id
                );
                anyhow::ensure!(
                    !server.id.contains(pqs.token.expose_secret())
                        && !server.name.contains(pqs.token.expose_secret()),
                    "server id '{}' 的 id/name 不得包含 PQS token",
                    server.id
                );
                if let Some(attempts) = pqs.pending_attempts {
                    anyhow::ensure!(
                        (1..=2).contains(&attempts),
                        "server id '{}' 的 PQS pending_attempts 无效",
                        server.id
                    );
                }
                anyhow::ensure!(
                    pqs.pending_old_ip.is_some() == pqs.pending_attempts.is_some(),
                    "server id '{}' 的 PQS pending 状态不完整",
                    server.id
                );
                ensure_no_tcscloud_config(server)?;
            }
            ServerProvider::TcscloudSeednet => validate_tcscloud_server(server)?,
        }
        if let Some(timer) = &server.timer {
            validate_timer_config(timer)
                .with_context(|| format!("server id '{}' 的 timer 配置无效", server.id))?;
        }
        anyhow::ensure!(ids.insert(&server.id), "server id '{}' 重复", server.id);
    }

    Ok(())
}

fn ensure_no_tcscloud_config(server: &ServerConfig) -> anyhow::Result<()> {
    anyhow::ensure!(
        server.tcscloud_seednet.is_none(),
        "server id '{}' 只有 tcscloud_seednet Provider 可以包含 tcscloud_seednet 配置",
        server.id
    );
    Ok(())
}

fn is_safe_ssh_host(value: &str) -> bool {
    !value.trim().is_empty()
        && !value.starts_with('-')
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' || byte == b':'
        })
}

fn validate_tcscloud_server(server: &ServerConfig) -> anyhow::Result<()> {
    anyhow::ensure!(
        server.token.is_empty(),
        "server id '{}' 的 tcscloud_seednet 配置不得包含 Boil token",
        server.id
    );
    anyhow::ensure!(
        server.fachost_seednet.is_none() && server.pqs.is_none(),
        "server id '{}' 的 tcscloud_seednet 配置不得包含其他 Provider 配置",
        server.id
    );
    let tcs = server
        .tcscloud_seednet
        .as_ref()
        .with_context(|| format!("server id '{}' 缺少 tcscloud_seednet 配置", server.id))?;
    anyhow::ensure!(
        is_safe_ssh_host(&tcs.ssh_host),
        "server id '{}' 的 SSH host 为空或含非法字符",
        server.id
    );
    anyhow::ensure!(
        tcs.ssh_port > 0,
        "server id '{}' 的 SSH port 无效",
        server.id
    );
    anyhow::ensure!(
        !tcs.ssh_user.trim().is_empty()
            && !tcs.ssh_user.starts_with('-')
            && tcs
                .ssh_user
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'),
        "server id '{}' 的 SSH user 为空或含非法字符",
        server.id
    );
    anyhow::ensure!(
        tcs.ssh_key_path.is_absolute(),
        "server id '{}' 的 SSH key path 必须是绝对路径",
        server.id
    );
    anyhow::ensure!(
        tcs.known_hosts_path.is_absolute(),
        "server id '{}' 的 known_hosts path 必须是绝对路径",
        server.id
    );
    // ssh splits UserKnownHostsFile on whitespace and expands `%` tokens in both paths.
    anyhow::ensure!(
        [&tcs.ssh_key_path, &tcs.known_hosts_path]
            .iter()
            .all(|path| {
                path.to_str().is_some_and(|value| {
                    !value.contains(char::is_whitespace) && !value.contains('%')
                })
            }),
        "server id '{}' 的 SSH key / known_hosts path 不得包含空白或 %",
        server.id
    );
    if let Some(alias) = &tcs.host_key_alias {
        anyhow::ensure!(
            is_safe_ssh_host(alias),
            "server id '{}' 的 host_key_alias 为空或含非法字符",
            server.id
        );
    }
    Ok(())
}

fn validate_server_id(id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(!id.is_empty(), "server id 不能为空");
    anyhow::ensure!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "server id '{id}' 含非法字符，只允许字母、数字、短横线、下划线"
    );
    Ok(())
}

fn has_legacy_boil_config(vars: &[(&str, &str)]) -> bool {
    [
        "BOIL_ACCOUNT",
        "BOIL_PASSWORD",
        "BOIL_ROUTER_ID",
        "BOIL_INTERFACE",
    ]
    .iter()
    .any(|legacy_key| find_var(vars, legacy_key).is_some())
}

fn parse_pairing_code(vars: &[(&str, &str)]) -> anyhow::Result<Option<PairingCode>> {
    find_var(vars, TG_PAIR_CODE_ENV)
        .map(|code| PairingCode::new(code.to_string()))
        .transpose()
}

fn parse_pair_expires_at(vars: &[(&str, &str)]) -> anyhow::Result<Option<u64>> {
    find_var(vars, TG_PAIR_EXPIRES_AT_ENV)
        .map(|value| {
            value
                .trim()
                .parse::<u64>()
                .context("TG_PAIR_EXPIRES_AT 必须是 Unix 时间戳")
        })
        .transpose()
}

fn parse_global_timer(vars: &[(&str, &str)]) -> anyhow::Result<Option<ServerTimerConfig>> {
    let Some(timer_json) = find_var(vars, BOIL_GLOBAL_TIMER_ENV) else {
        return Ok(None);
    };
    anyhow::ensure!(
        !timer_json.trim().is_empty(),
        "BOIL_GLOBAL_TIMER 不能为空；未启用全局定时时请删除该配置项"
    );
    let timer = serde_json::from_str(timer_json)
        .context("BOIL_GLOBAL_TIMER JSON 解析失败，请检查全局定时配置格式")?;
    validate_timer_config(&timer).context("BOIL_GLOBAL_TIMER 配置无效")?;
    Ok(Some(timer))
}

fn parse_change_ip_cooldown(
    vars: &[(&str, &str)],
) -> anyhow::Result<Option<ChangeIpCooldownConfig>> {
    let Some(cooldown_json) = find_var(vars, BOIL_CHANGEIP_COOLDOWN_ENV) else {
        return Ok(None);
    };
    anyhow::ensure!(
        !cooldown_json.trim().is_empty(),
        "BOIL_CHANGEIP_COOLDOWN 不能为空；未学习到 cooldown 时请删除该配置项"
    );
    let cooldown = serde_json::from_str(cooldown_json)
        .context("BOIL_CHANGEIP_COOLDOWN JSON 解析失败，请检查 changeIP cooldown 配置格式")?;
    validate_change_ip_cooldown(&cooldown).context("BOIL_CHANGEIP_COOLDOWN 配置无效")?;
    Ok(Some(cooldown))
}

fn validate_timer_config(timer: &ServerTimerConfig) -> anyhow::Result<()> {
    if let Some(cron) = &timer.cron {
        validate_timer_cron(cron)?;
    }
    Ok(())
}

fn validate_timer_cron(cron: &str) -> anyhow::Result<()> {
    let parts = cron.split_whitespace().collect::<Vec<_>>();
    anyhow::ensure!(parts.len() == 5, "cron 必须是 5 字段格式，例如 30 3 * * *");
    anyhow::ensure!(
        parts.iter().all(|part| !part.trim().is_empty()),
        "cron 字段不能为空"
    );
    Ok(())
}

fn validate_change_ip_cooldown(cooldown: &ChangeIpCooldownConfig) -> anyhow::Result<()> {
    if let Some(seconds) = cooldown.cooldown_seconds {
        anyhow::ensure!(seconds > 0, "cooldown_seconds 必须大于 0");
    }
    Ok(())
}

fn legacy_config_migration_notice() -> &'static str {
    "检测到旧版 Boil 配置（BOIL_ACCOUNT/BOIL_PASSWORD/BOIL_ROUTER_ID/BOIL_INTERFACE）。当前版本已迁移到新版 Token API，不再使用旧账号密码、router_id 或 interface 调用旧 API。请从 Boil 面板获取新版 Token，并为每台 VPS 手动配置 BOIL_SERVERS；不会自动使用旧凭据获取 token。"
}

fn find_var<'a>(vars: &'a [(&str, &str)], key: &str) -> Option<&'a str> {
    vars.iter()
        .find_map(|(candidate, value)| (*candidate == key).then_some(*value))
}

fn config_path() -> PathBuf {
    // 优先级：/etc/boil/ > exe 同目录 > 当前目录
    let candidates = [
        PathBuf::from("/etc/boil/config.env"),
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("config.env")))
            .unwrap_or_else(|| PathBuf::from("config.env")),
        PathBuf::from("config.env"),
    ];
    candidates
        .into_iter()
        .find(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("/etc/boil/config.env"))
}

fn parse_config_env_content(content: &str) -> anyhow::Result<Vec<(String, String)>> {
    let mut vars = Vec::new();
    let mut lines = content.lines().enumerate();

    while let Some((line_index, line)) = lines.next() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let Some(eq_index) = trimmed.find('=') else {
            anyhow::bail!("配置文件第 {} 行格式无效", line_index + 1);
        };
        let key = trimmed[..eq_index].trim();
        anyhow::ensure!(
            !key.is_empty()
                && key
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_'),
            "配置文件第 {} 行变量名无效",
            line_index + 1
        );

        let raw_value = trimmed[eq_index + 1..].trim_start();
        let value = if let Some(mut rest) = raw_value.strip_prefix('\'') {
            let mut value = String::new();
            loop {
                if let Some((before, after)) = split_shell_single_quoted(rest) {
                    value.push_str(before);
                    if let Some(next_rest) = after.strip_prefix("\\''") {
                        value.push('\'');
                        rest = next_rest;
                        continue;
                    }
                    break value;
                }

                value.push_str(rest);
                let Some((_, next_line)) = lines.next() else {
                    anyhow::bail!("配置文件第 {} 行单引号未闭合", line_index + 1);
                };
                value.push('\n');
                rest = next_line;
            }
        } else if raw_value.starts_with('"') && raw_value.ends_with('"') && raw_value.len() >= 2 {
            raw_value[1..raw_value.len() - 1].to_string()
        } else {
            raw_value.trim().to_string()
        };

        vars.push((key.to_string(), value));
    }

    Ok(vars)
}

fn split_shell_single_quoted(value: &str) -> Option<(&str, &str)> {
    value
        .find('\'')
        .map(|quote_index| (&value[..quote_index], &value[quote_index + 1..]))
}

fn skip_multiline_single_quoted_value<'a, I>(line: &str, lines: &mut std::iter::Peekable<I>)
where
    I: Iterator<Item = &'a str>,
{
    let Some(raw_value) = line.split_once('=').map(|(_, value)| value.trim_start()) else {
        return;
    };
    let Some(mut rest) = raw_value.strip_prefix('\'') else {
        return;
    };

    loop {
        if let Some((_, after)) = split_shell_single_quoted(rest) {
            if let Some(next_rest) = after.strip_prefix("\\''") {
                rest = next_rest;
                continue;
            }
            return;
        }

        let Some(next_line) = lines.next() else {
            return;
        };
        rest = next_line;
    }
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// setup 向导写入配置的目标路径（优先写到 /etc/boil/，不存在则写当前目录）
fn setup_save_path() -> PathBuf {
    let etc = PathBuf::from("/etc/boil");
    if etc.exists() || std::fs::create_dir_all(&etc).is_ok() {
        etc.join("config.env")
    } else {
        PathBuf::from("config.env")
    }
}

/// 构建 Telegram 初始化配置：保留已有 BOIL_SERVERS，只写 TG 配置，不写旧账号密码。
struct TgSetupConfig<'a> {
    token: &'a str,
    pair_code: &'a PairingCode,
    pair_expires_at: u64,
}

fn build_tg_config_content(existing: &str, tg: TgSetupConfig<'_>) -> anyhow::Result<String> {
    let vars = parse_config_env_content(existing)?;
    let borrowed = vars
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect::<Vec<_>>();
    let servers_json = find_var(&borrowed, BOIL_SERVERS_ENV).unwrap_or("[]");
    let servers: Vec<ServerConfig> = serde_json::from_str(servers_json)
        .context("已有 BOIL_SERVERS JSON 解析失败，请先修复配置文件")?;
    validate_servers(&servers)?;

    let servers_json = serde_json::to_string_pretty(&servers)?;
    let mut content = format!("BOIL_SERVERS={}\n", shell_single_quote(&servers_json));
    content.push_str(&format!(
        "TG_TOKEN={}\n{TG_PAIR_CODE_ENV}={}\n{TG_PAIR_EXPIRES_AT_ENV}={}\n",
        shell_single_quote(tg.token),
        shell_single_quote(tg.pair_code.expose_secret()),
        tg.pair_expires_at
    ));
    Ok(content)
}

fn generate_pairing_code() -> anyhow::Result<PairingCode> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut bytes = [0_u8; 8];
    OsRng.try_fill_bytes(&mut bytes)?;
    let code = bytes
        .iter()
        .enumerate()
        .map(|(index, byte)| {
            let value = ALPHABET[usize::from(*byte) % ALPHABET.len()] as char;
            if index == 4 {
                format!("-{value}")
            } else {
                value.to_string()
            }
        })
        .collect::<String>();
    PairingCode::new(code)
}

fn pairing_expires_at() -> anyhow::Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + TG_PAIR_TTL_SECONDS)
}

async fn validate_tg_token(token: &str) -> anyhow::Result<String> {
    let me = Bot::new(token)
        .get_me()
        .await
        .context("Bot Token 验证失败")?;
    Ok(me.user.username.unwrap_or(me.user.first_name))
}

pub async fn run_setup_wizard() -> anyhow::Result<()> {
    let save_path = setup_save_path();
    let existing = std::fs::read_to_string(&save_path).unwrap_or_default();
    if !existing.trim().is_empty() && std::env::var_os("BOIL_SETUP_FORCE").is_none() {
        println!("检测到已有配置: {}", save_path.display());
        let keep = Confirm::new()
            .with_prompt("是否保留并继续使用现有配置")
            .default(true)
            .interact()?;
        if keep {
            println!("已保留现有配置。");
            return Ok(());
        }
    }

    println!("----------------------------------------");
    println!("Telegram Bot 配置");
    println!("----------------------------------------\n");
    println!("请打开 Telegram，找到：\n");
    println!("@BotFather\n");
    println!("创建一个机器人：\n");
    println!("/newbot\n");
    println!("按照 BotFather 提示完成创建后，复制 Bot Token 并粘贴到这里。\n");

    let (tg_token, bot_name) = loop {
        let tg_token: String = Input::new()
            .with_prompt("Telegram Bot Token")
            .interact_text()?;
        match validate_tg_token(&tg_token).await {
            Ok(bot_name) => break (tg_token, bot_name),
            Err(error) => {
                println!("❌ Bot Token 验证失败: {error}");
                println!("请重新输入 Telegram Bot Token。\n");
            }
        }
    };

    let pair_code = generate_pairing_code()?;
    let pair_expires_at = pairing_expires_at()?;
    let content = build_tg_config_content(
        &existing,
        TgSetupConfig {
            token: tg_token.as_str(),
            pair_code: &pair_code,
            pair_expires_at,
        },
    )?;
    std::fs::write(&save_path, content)?;
    set_private_file_permissions(&save_path)?;
    println!("\nTelegram Bot 验证成功\n");
    println!("机器人：");
    println!("@{}\n", bot_name.trim_start_matches('@'));
    println!("✅ 配置已保存到 {}\n", save_path.display());

    if std::env::var_os("BOIL_SETUP_SUPPRESS_PAIR").is_none() {
        println!("请在 Telegram Bot 中发送：");
        println!("/pair {}", pair_code.expose_secret());
        println!("并等待配对结果。配对码 5 分钟内有效且只能使用一次。\n");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE_SERVER: &str = r#"[
        {
            "id": "primary",
            "name": "Primary VPS",
            "token": "secret-token-primary",
            "enabled": true
        }
    ]"#;

    const TWO_ENABLED_SERVERS: &str = r#"[
        {
            "id": "hk-01",
            "name": "Hong Kong 01",
            "token": "secret-token-hk",
            "enabled": true
        },
        {
            "id": "jp_02",
            "name": "Japan 02",
            "token": "secret-token-jp",
            "enabled": true
        }
    ]"#;

    const MIXED_SERVERS: &str = r#"[
        {
            "id": "hk-01",
            "name": "Hong Kong 01",
            "token": "secret-token-hk",
            "enabled": true
        },
        {
            "id": "disabled",
            "name": "Disabled VPS",
            "token": "secret-token-disabled",
            "enabled": false
        },
        {
            "id": "jp_02",
            "name": "Japan 02",
            "token": "secret-token-jp",
            "enabled": true
        }
    ]"#;

    fn app_from_servers_json(servers_json: &str) -> anyhow::Result<AppConfig> {
        AppConfig::from_env_vars([("BOIL_SERVERS", servers_json)])
    }

    fn selected_one_id(selection: ResolvedSelection<'_>) -> String {
        match selection {
            ResolvedSelection::One(server) => server.id.clone(),
            ResolvedSelection::All(_) => panic!("expected one selected server"),
        }
    }

    fn tg_setup(token: &str) -> TgSetupConfig<'_> {
        let pair_code = Box::leak(Box::new(PairingCode::new("TEST-CODE".to_string()).unwrap()));
        TgSetupConfig {
            token,
            pair_code,
            pair_expires_at: 1_782_732_942,
        }
    }

    /// 复现并验证修复：重新配置 TG 时不应产生重复的 TG_ 行，且使用配对码而不是 Chat ID。
    #[test]
    fn reconfigure_tg_no_duplicate() {
        let existing = "BOIL_SERVERS='[]'\nTG_TOKEN='oldtoken'\nTG_CHAT_ID='111'\n";
        let out = build_tg_config_content(existing, tg_setup("newtoken")).unwrap();

        assert_eq!(out.matches("TG_TOKEN=").count(), 1, "TG_TOKEN 应只出现一次");
        assert_eq!(
            out.matches("TG_CHAT_ID=").count(),
            0,
            "setup 不应直接写入 TG_CHAT_ID"
        );
        assert_eq!(out.matches("TG_PAIR_CODE=").count(), 1);
        assert_eq!(out.matches("TG_PAIR_EXPIRES_AT=").count(), 1);
        assert!(out.contains("TG_TOKEN='newtoken'"));
        assert!(out.contains("TG_PAIR_CODE='TEST-CODE'"));
        assert!(out.contains("TG_PAIR_EXPIRES_AT=1782732942"));
        assert!(!out.contains("oldtoken"), "旧 token 不应残留");
        assert!(out.contains("BOIL_SERVERS="));
    }

    #[test]
    fn setup_preserves_existing_servers() {
        let existing = format!("BOIL_SERVERS={}\n", shell_single_quote(ONE_SERVER));
        let out = build_tg_config_content(&existing, tg_setup("newtoken")).unwrap();

        assert!(out.contains("Primary VPS"));
        assert!(out.contains("secret-token-primary"));
        assert!(out.contains("TG_TOKEN='newtoken'"));
        assert_eq!(out.matches("TG_TOKEN=").count(), 1);
    }

    #[test]
    fn setup_without_existing_servers_writes_empty_server_list() {
        let existing = "BOIL_SERVERS='[]'\nCHANGE_CRON='0 */6 * * *'\n";
        let out = build_tg_config_content(existing, tg_setup("t")).unwrap();

        assert!(out.contains("BOIL_SERVERS='[]'"));
        assert!(!out.contains("CHANGE_CRON="));
    }

    #[test]
    fn escapes_single_quote_in_tg_token() {
        let out = build_tg_config_content("", tg_setup("to'ken")).unwrap();
        assert!(out.contains(r"to'\''ken"));
    }

    #[test]
    fn one_enabled_server_can_be_selected_implicitly() {
        let app = app_from_servers_json(ONE_SERVER).unwrap();
        let selected = app.resolve_servers(ServerSelection::Unspecified).unwrap();
        assert_eq!(selected_one_id(selected), "primary");
    }

    #[test]
    fn multiple_enabled_servers_require_explicit_selection() {
        let app = app_from_servers_json(TWO_ENABLED_SERVERS).unwrap();
        let err = app
            .resolve_servers(ServerSelection::Unspecified)
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("多台已启用 VPS"));
        assert!(msg.contains("--all"));
        assert!(!msg.contains("secret-token-hk"));
        assert!(!msg.contains("secret-token-jp"));
    }

    #[test]
    fn explicit_server_id_selects_matching_enabled_server() {
        let app = app_from_servers_json(TWO_ENABLED_SERVERS).unwrap();
        let selected = app.resolve_servers(ServerSelection::Id("jp_02")).unwrap();
        assert_eq!(selected_one_id(selected), "jp_02");
    }

    #[test]
    fn unknown_server_id_is_rejected() {
        let app = app_from_servers_json(TWO_ENABLED_SERVERS).unwrap();
        let err = app
            .resolve_servers(ServerSelection::Id("missing"))
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("未找到 server id: missing"));
        assert!(!msg.contains("secret-token"));
    }

    #[test]
    fn disabled_server_id_is_rejected() {
        let app = app_from_servers_json(MIXED_SERVERS).unwrap();
        let err = app
            .resolve_servers(ServerSelection::Id("disabled"))
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("已禁用"));
        assert!(!msg.contains("secret-token-disabled"));
    }

    #[test]
    fn all_selection_returns_only_enabled_servers() {
        let app = app_from_servers_json(MIXED_SERVERS).unwrap();
        let selected = app.resolve_servers(ServerSelection::All).unwrap();
        let ResolvedSelection::All(servers) = selected else {
            panic!("expected all selected servers");
        };
        let ids: Vec<&str> = servers.iter().map(|server| server.id.as_str()).collect();
        assert_eq!(ids, vec!["hk-01", "jp_02"]);
    }

    #[test]
    fn all_selection_preserves_config_order() {
        let servers = r#"[
            {
                "id": "third",
                "name": "Third",
                "token": "secret-token-third",
                "enabled": true
            },
            {
                "id": "first",
                "name": "First",
                "token": "secret-token-first",
                "enabled": true
            },
            {
                "id": "second",
                "name": "Second",
                "token": "secret-token-second",
                "enabled": true
            }
        ]"#;
        let app = app_from_servers_json(servers).unwrap();
        let selected = app.resolve_servers(ServerSelection::All).unwrap();
        let ResolvedSelection::All(servers) = selected else {
            panic!("expected all selected servers");
        };
        let ids: Vec<&str> = servers.iter().map(|server| server.id.as_str()).collect();
        assert_eq!(ids, vec!["third", "first", "second"]);
    }

    #[test]
    fn duplicate_server_id_fails_validation() {
        let servers = r#"[
            {
                "id": "dup",
                "name": "One",
                "token": "secret-token-one",
                "enabled": true
            },
            {
                "id": "dup",
                "name": "Two",
                "token": "secret-token-two",
                "enabled": true
            }
        ]"#;
        let err = app_from_servers_json(servers).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("server id 'dup' 重复"));
        assert!(!msg.contains("secret-token-one"));
        assert!(!msg.contains("secret-token-two"));
    }

    #[test]
    fn illegal_server_id_fails_validation() {
        let servers = r#"[
            {
                "id": "bad.id",
                "name": "Bad",
                "token": "secret-token-bad",
                "enabled": true
            }
        ]"#;
        let err = app_from_servers_json(servers).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("含非法字符"));
        assert!(!msg.contains("secret-token-bad"));
    }

    #[test]
    fn debug_and_errors_do_not_include_server_tokens() {
        let app = app_from_servers_json(TWO_ENABLED_SERVERS).unwrap();
        let debug = format!("{app:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("secret-token-hk"));
        assert!(!debug.contains("secret-token-jp"));

        let err = app
            .resolve_servers(ServerSelection::Unspecified)
            .unwrap_err();
        let error = format!("{err:?}");
        assert!(!error.contains("secret-token-hk"));
        assert!(!error.contains("secret-token-jp"));
    }

    #[test]
    fn legacy_config_gets_migration_prompt_without_using_credentials() {
        let app = AppConfig::from_env_vars([
            ("BOIL_ACCOUNT", "legacy@example.com"),
            ("BOIL_PASSWORD", "legacy-password"),
            ("BOIL_ROUTER_ID", "182"),
            ("BOIL_INTERFACE", "adsl3"),
        ])
        .unwrap();
        assert!(app.servers.is_empty());

        let msg = app.migration_notice.unwrap();
        assert!(msg.contains("旧版 Boil 配置"));
        assert!(msg.contains("当前版本已迁移到新版 Token API"));
        assert!(msg.contains("BOIL_SERVERS"));
        assert!(msg.contains("不会自动使用旧凭据获取 token"));
        assert!(!msg.contains("legacy@example.com"));
        assert!(!msg.contains("legacy-password"));
        assert!(!msg.contains("182"));
        assert!(!msg.contains("adsl3"));
    }

    #[test]
    fn old_boil_servers_config_without_global_timer_still_loads() {
        let app = app_from_servers_json(ONE_SERVER).unwrap();
        assert_eq!(app.servers.len(), 1);
        assert_eq!(app.servers[0].provider, ServerProvider::Boil);
        assert!(app.global_timer.is_none());
    }

    #[test]
    fn fachost_seednet_config_loads_without_boil_token() {
        let servers = r#"[
            {
                "id": "seednet-vds-1",
                "name": "Seednet-VDS-1 Black Friday 2025",
                "provider": "fachost_seednet",
                "enabled": true,
                "fachost_seednet": {
                    "ssh_host": "seednet.example.com",
                    "ssh_port": 22,
                    "ssh_user": "root",
                    "ssh_key_path": "/etc/boil/keys/seednet-vds-1"
                }
            }
        ]"#;
        let app = app_from_servers_json(servers).unwrap();
        let server = &app.servers[0];
        assert_eq!(server.provider, ServerProvider::FachostSeednet);
        assert!(server.token.is_empty());
        assert_eq!(
            server
                .fachost_seednet
                .as_ref()
                .map(|config| config.ssh_port),
            Some(22)
        );
        assert_eq!(
            server
                .fachost_seednet
                .as_ref()
                .and_then(|config| config.known_hosts_path.clone()),
            None
        );
        let serialized = serde_json::to_string(server).unwrap();
        assert!(!serialized.contains("\"token\""));
        assert!(!serialized.contains("known_hosts_path"));
    }

    #[test]
    fn fachost_seednet_pinned_host_key_config_loads_and_validates() {
        let servers = r#"[{
            "id":"seednet-vds-1","name":"Seednet","provider":"fachost_seednet","enabled":true,
            "fachost_seednet":{"ssh_host":"facseednet.example.com","ssh_port":22,"ssh_user":"root",
                "ssh_key_path":"/etc/boil/keys/seednet-vds-1",
                "known_hosts_path":"/etc/boil/keys/seednet-vds-1.known_hosts"}
        }]"#;
        let app = app_from_servers_json(servers).unwrap();
        let fachost = app.servers[0].fachost_seednet.as_ref().unwrap();
        assert_eq!(
            fachost.known_hosts_path.as_deref(),
            Some(std::path::Path::new(
                "/etc/boil/keys/seednet-vds-1.known_hosts"
            ))
        );
        assert_eq!(fachost.host_key_alias(), "facseednet.example.com");
        let serialized = serde_json::to_string(&app.servers[0]).unwrap();
        assert!(serialized.contains("seednet-vds-1.known_hosts"));

        for (bad, expected) in [
            (
                r#""known_hosts_path":"relative.known_hosts""#,
                "known_hosts path 必须是绝对路径",
            ),
            (
                r#""known_hosts_path":"/etc/boil/a b.known_hosts""#,
                "不得包含空白或 %",
            ),
            (r#""host_key_alias":"-oProxyCommand""#, "host_key_alias"),
        ] {
            let json = format!(
                r#"[{{"id":"seednet","name":"Seednet","provider":"fachost_seednet","enabled":true,
                "fachost_seednet":{{"ssh_host":"host","ssh_port":22,"ssh_user":"root","ssh_key_path":"/key",{bad}}}}}]"#
            );
            let error = app_from_servers_json(&json).unwrap_err().to_string();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn fachost_seednet_rejects_boil_token_or_relative_key_path() {
        let with_token = r#"[{
            "id":"seednet","name":"Seednet","provider":"fachost_seednet",
            "token":"must-not-be-used","enabled":true,
            "fachost_seednet":{"ssh_host":"host","ssh_port":22,"ssh_user":"root","ssh_key_path":"/key"}
        }]"#;
        assert!(app_from_servers_json(with_token)
            .unwrap_err()
            .to_string()
            .contains("不得包含 Boil token"));

        let relative_key = r#"[{
            "id":"seednet","name":"Seednet","provider":"fachost_seednet","enabled":true,
            "fachost_seednet":{"ssh_host":"host","ssh_port":22,"ssh_user":"root","ssh_key_path":"relative-key"}
        }]"#;
        assert!(app_from_servers_json(relative_key)
            .unwrap_err()
            .to_string()
            .contains("必须是绝对路径"));
    }

    const TCS_SERVER: &str = r#"[
        {
            "id": "tcs-seednet-1",
            "name": "Tcscloud Seednet",
            "provider": "tcscloud_seednet",
            "enabled": true,
            "address": "tcsseednet.example.com",
            "tcscloud_seednet": {
                "ssh_host": "tcsseednet.example.com",
                "ssh_port": 22,
                "ssh_user": "root",
                "ssh_key_path": "/etc/boil/keys/tcs-seednet-1",
                "known_hosts_path": "/etc/boil/keys/tcs-seednet-1.known_hosts"
            }
        }
    ]"#;

    #[test]
    fn tcscloud_seednet_config_loads_and_round_trips() {
        let app = app_from_servers_json(TCS_SERVER).unwrap();
        let server = &app.servers[0];
        assert_eq!(server.provider, ServerProvider::TcscloudSeednet);
        assert!(server.token.is_empty());
        let tcs = server.tcscloud_seednet.as_ref().unwrap();
        assert_eq!(tcs.ssh_port, 22);
        assert_eq!(tcs.host_key_alias(), "tcsseednet.example.com");
        let serialized = serde_json::to_string(server).unwrap();
        assert!(serialized.contains("\"provider\":\"tcscloud_seednet\""));
        assert!(!serialized.contains("\"token\""));
        assert!(!serialized.contains("host_key_alias"));
        let reparsed: ServerConfig = serde_json::from_str(&serialized).unwrap();
        assert_eq!(&reparsed, server);
    }

    #[test]
    fn tcscloud_seednet_host_key_alias_overrides_host() {
        let servers = TCS_SERVER.replace(
            "\"ssh_port\": 22,",
            "\"ssh_port\": 22, \"host_key_alias\": \"pinned.example.com\",",
        );
        let app = app_from_servers_json(&servers).unwrap();
        let tcs = app.servers[0].tcscloud_seednet.as_ref().unwrap();
        assert_eq!(tcs.host_key_alias(), "pinned.example.com");
    }

    #[test]
    fn tcscloud_seednet_rejects_unsafe_or_incomplete_config() {
        let cases = [
            (
                TCS_SERVER.replace(
                    "\"enabled\": true,",
                    "\"enabled\": true, \"token\": \"must-not-be-used\",",
                ),
                "不得包含 Boil token",
            ),
            (
                TCS_SERVER.replace(
                    "\"/etc/boil/keys/tcs-seednet-1.known_hosts\"",
                    "\"relative.known_hosts\"",
                ),
                "known_hosts path 必须是绝对路径",
            ),
            (
                TCS_SERVER.replace("\"/etc/boil/keys/tcs-seednet-1\",", "\"relative-key\","),
                "SSH key path 必须是绝对路径",
            ),
            (
                TCS_SERVER.replace(
                    "\"/etc/boil/keys/tcs-seednet-1.known_hosts\"",
                    "\"/etc/boil/keys/a b.known_hosts\"",
                ),
                "不得包含空白或 %",
            ),
            (
                TCS_SERVER.replace(
                    "\"/etc/boil/keys/tcs-seednet-1\",",
                    "\"/etc/boil/keys/%h\",",
                ),
                "不得包含空白或 %",
            ),
            (
                TCS_SERVER.replace(
                    "\"ssh_host\": \"tcsseednet.example.com\"",
                    "\"ssh_host\": \"-oProxyCommand\"",
                ),
                "SSH host 为空或含非法字符",
            ),
            (
                TCS_SERVER.replace(
                    "\"ssh_host\": \"tcsseednet.example.com\"",
                    "\"ssh_host\": \"host;reboot\"",
                ),
                "SSH host 为空或含非法字符",
            ),
            (
                TCS_SERVER.replace("\"ssh_user\": \"root\"", "\"ssh_user\": \"-l\""),
                "SSH user 为空或含非法字符",
            ),
            (
                TCS_SERVER.replace(
                    "\"ssh_port\": 22,",
                    "\"ssh_port\": 22, \"host_key_alias\": \"bad alias\",",
                ),
                "host_key_alias 为空或含非法字符",
            ),
            (
                TCS_SERVER.replace(
                    "\"provider\": \"tcscloud_seednet\",",
                    "\"provider\": \"boil\", \"token\": \"boil-secret-value\",",
                ),
                "只有 tcscloud_seednet Provider 可以包含 tcscloud_seednet 配置",
            ),
        ];
        for (servers, expected) in cases {
            let error = app_from_servers_json(&servers).unwrap_err().to_string();
            assert!(error.contains(expected), "{expected}: {error}");
        }

        let missing = r#"[{
            "id":"tcs","name":"Tcs","provider":"tcscloud_seednet","enabled":true
        }]"#;
        assert!(app_from_servers_json(missing)
            .unwrap_err()
            .to_string()
            .contains("缺少 tcscloud_seednet 配置"));
    }

    #[test]
    fn pqs_config_loads_with_redacted_provider_token() {
        let servers = r#"[
            {
                "id": "pqs-13425",
                "name": "PQS TW 动态Hinet 555",
                "provider": "pqs",
                "enabled": true,
                "pqs": {
                    "token": "pqs-secret-token"
                }
            }
        ]"#;
        let app = app_from_servers_json(servers).unwrap();
        let server = &app.servers[0];
        assert_eq!(server.provider, ServerProvider::Pqs);
        assert!(server.token.is_empty());
        assert_eq!(
            server
                .pqs
                .as_ref()
                .map(|config| config.token.expose_secret()),
            Some("pqs-secret-token")
        );
        assert!(!format!("{app:?}").contains("pqs-secret-token"));
        assert!(!format!("{server:?}").contains("pqs-secret-token"));
    }

    #[test]
    fn pqs_rejects_boil_token_and_incomplete_pending_state() {
        let with_boil_token = r#"[{
            "id":"pqs-1","name":"PQS","provider":"pqs",
            "token":"must-not-be-used","enabled":true,
            "pqs":{"token":"pqs-secret-token"}
        }]"#;
        let error = app_from_servers_json(with_boil_token)
            .unwrap_err()
            .to_string();
        assert!(error.contains("不得包含 Boil token"));
        assert!(!error.contains("pqs-secret-token"));

        let incomplete_pending = r#"[{
            "id":"pqs-1","name":"PQS","provider":"pqs","enabled":true,
            "pqs":{"token":"pqs-secret-token","pending_old_ip":"36.232.26.187"}
        }]"#;
        assert!(app_from_servers_json(incomplete_pending)
            .unwrap_err()
            .to_string()
            .contains("pending 状态不完整"));
    }

    #[test]
    fn multiline_config_keeps_tg_fields_after_boil_servers() {
        let content = format!(
            "BOIL_SERVERS={}\nTG_TOKEN='telegram-token'\nTG_CHAT_ID='12345'\n",
            shell_single_quote(ONE_SERVER)
        );
        let vars = parse_config_env_content(&content).unwrap();
        let borrowed = vars
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        let app = AppConfig::from_env_vars(borrowed).unwrap();

        assert_eq!(app.servers.len(), 1);
        assert_eq!(app.tg_token.as_deref(), Some("telegram-token"));
        assert_eq!(app.tg_chat_id.as_deref(), Some("12345"));
    }

    #[test]
    fn empty_global_timer_is_configuration_error() {
        let error =
            AppConfig::from_env_vars([("BOIL_SERVERS", ONE_SERVER), ("BOIL_GLOBAL_TIMER", "")])
                .unwrap_err();
        assert!(error.to_string().contains("BOIL_GLOBAL_TIMER 不能为空"));
    }

    #[test]
    fn invalid_global_timer_json_is_configuration_error() {
        let error = AppConfig::from_env_vars([
            ("BOIL_SERVERS", ONE_SERVER),
            ("BOIL_GLOBAL_TIMER", "not-json"),
        ])
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("BOIL_GLOBAL_TIMER JSON 解析失败"));
    }

    #[test]
    fn invalid_timer_cron_is_configuration_error() {
        let servers = r#"[
            {
                "id": "primary",
                "name": "Primary VPS",
                "token": "secret-token-primary",
                "enabled": true,
                "timer": {
                    "enabled": true,
                    "cron": "bad"
                }
            }
        ]"#;
        let error = app_from_servers_json(servers).unwrap_err();
        assert!(error.to_string().contains("timer 配置无效"));
        assert!(!error.to_string().contains("secret-token-primary"));
    }

    #[test]
    fn save_app_config_replaces_only_boil_servers_line() {
        let dir =
            std::env::temp_dir().join(format!("boilchangeip-config-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.env");
        std::fs::write(
            &path,
            "TG_TOKEN='keep'\nBOIL_SERVERS='[]'\nTG_CHAT_ID='123'\n",
        )
        .unwrap();

        let mut app = app_from_servers_json(ONE_SERVER).unwrap();
        app.global_timer = Some(ServerTimerConfig {
            enabled: true,
            cron: Some("45 4 * * *".to_string()),
        });
        app.servers[0].timer = Some(ServerTimerConfig {
            enabled: true,
            cron: Some("30 3 * * *".to_string()),
        });

        save_app_config_to_path(&app, &path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();

        assert!(saved.contains("BOIL_SERVERS='"));
        assert!(saved.contains("BOIL_GLOBAL_TIMER='"));
        assert!(saved.contains("\"timer\""));
        assert!(saved.contains("30 3 * * *"));
        assert!(saved.contains("45 4 * * *"));
        assert!(saved.contains("TG_TOKEN='keep'"));
        assert!(saved.contains("TG_CHAT_ID='123'"));
        assert_private_permissions(&path);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_app_config_removes_old_multiline_boil_servers_block() {
        let dir = std::env::temp_dir().join(format!(
            "boilchangeip-config-multiline-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.env");
        let original = format!(
            "BOIL_SERVERS={}\nTG_TOKEN='keep'\nTG_CHAT_ID='123'\n",
            shell_single_quote(TWO_ENABLED_SERVERS)
        );
        std::fs::write(&path, original).unwrap();

        let app = app_from_servers_json(ONE_SERVER).unwrap();
        save_app_config_to_path(&app, &path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();

        assert_eq!(saved.matches("BOIL_SERVERS=").count(), 1);
        assert!(!saved.contains("Japan 02"));
        assert!(saved.contains("TG_TOKEN='keep'"));
        assert!(saved.contains("TG_CHAT_ID='123'"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_app_config_preserves_existing_changeip_cooldown_when_not_loaded() {
        let dir = std::env::temp_dir().join(format!(
            "boilchangeip-config-cooldown-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.env");
        let cooldown = r#"{
  "cooldown_seconds": 63,
  "last_changeip_at": 100,
  "next_changeip_available_at": 163
}"#;
        std::fs::write(
            &path,
            format!(
                "BOIL_SERVERS='[]'\nBOIL_CHANGEIP_COOLDOWN={}\nTG_TOKEN='keep'\n",
                shell_single_quote(cooldown)
            ),
        )
        .unwrap();

        let app = app_from_servers_json(ONE_SERVER).unwrap();
        save_app_config_to_path(&app, &path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();

        assert!(saved.contains("BOIL_CHANGEIP_COOLDOWN='"));
        assert!(saved.contains("\"cooldown_seconds\": 63"));
        assert!(saved.contains("TG_TOKEN='keep'"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ordinary_config_save_preserves_pqs_runtime_cooldown_state() {
        let dir = std::env::temp_dir().join(format!(
            "boilchangeip-config-pqs-state-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.env");
        let persisted = r#"[{
            "id":"pqs-13425","name":"Old Name","provider":"pqs","enabled":true,
            "pqs":{
                "token":"pqs-secret-token",
                "last_changeip_at":100,
                "next_changeip_available_at":1903,
                "pending_old_ip":"36.232.26.187",
                "pending_attempts":1
            }
        }]"#;
        std::fs::write(
            &path,
            format!("BOIL_SERVERS={}\n", shell_single_quote(persisted)),
        )
        .unwrap();

        let mut app = app_from_servers_json(
            r#"[{
                "id":"pqs-13425","name":"PQS TW 动态Hinet 555",
                "provider":"pqs","enabled":true,
                "pqs":{"token":"pqs-secret-token"}
            }]"#,
        )
        .unwrap();
        app.servers[0].country = Some("中国台湾".to_string());
        save_app_config_to_path(&app, &path).unwrap();

        let saved = std::fs::read_to_string(&path).unwrap();
        let vars = parse_config_env_content(&saved).unwrap();
        let servers_json = vars
            .iter()
            .find_map(|(key, value)| (key.as_str() == BOIL_SERVERS_ENV).then_some(value))
            .unwrap();
        let servers: Vec<ServerConfig> = serde_json::from_str(servers_json).unwrap();
        let server = &servers[0];
        assert_eq!(server.name, "PQS TW 动态Hinet 555");
        assert_eq!(server.country.as_deref(), Some("中国台湾"));
        let pqs = server.pqs.as_ref().unwrap();
        assert_eq!(pqs.last_changeip_at, Some(100));
        assert_eq!(pqs.next_changeip_available_at, Some(1903));
        assert_eq!(pqs.pending_old_ip, Some("36.232.26.187".parse().unwrap()));
        assert_eq!(pqs.pending_attempts, Some(1));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    fn assert_private_permissions(path: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;

        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(not(unix))]
    fn assert_private_permissions(_path: &std::path::Path) {}

    #[test]
    fn save_app_config_file_permissions_are_private() {
        let dir = std::env::temp_dir().join(format!(
            "boilchangeip-config-permission-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.env");
        std::fs::write(&path, "TG_TOKEN='keep'\nBOIL_SERVERS='[]'\n").unwrap();

        let app = app_from_servers_json(ONE_SERVER).unwrap();
        save_app_config_to_path(&app, &path).unwrap();

        assert_private_permissions(&path);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_app_config_validation_failure_leaves_existing_file_unchanged() {
        let dir = std::env::temp_dir().join(format!(
            "boilchangeip-config-fail-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.env");
        let original = "TG_TOKEN='keep'\nBOIL_SERVERS='[]'\n";
        std::fs::write(&path, original).unwrap();

        let mut app = app_from_servers_json(ONE_SERVER).unwrap();
        app.global_timer = Some(ServerTimerConfig {
            enabled: true,
            cron: Some("bad".to_string()),
        });

        let error = save_app_config_to_path(&app, &path).unwrap_err();
        assert!(error.to_string().contains("BOIL_GLOBAL_TIMER 配置无效"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn hook_config_content() -> String {
        use crate::hooks::tests::{PROD_AFTER_CHANGE, PROD_AFTER_TIMER, PROD_CHECKIP};
        format!(
            "BOIL_SERVERS={}\nTG_CHAT_ID='5746613245'\nBOIL_HOOK_AFTER_TIMER='{PROD_AFTER_TIMER}'\nBOIL_HOOK_AFTER_CHANGE='{PROD_AFTER_CHANGE}'\nBOIL_CHECKIP_COMMAND='{PROD_CHECKIP}'\n",
            shell_single_quote(ONE_SERVER)
        )
    }

    fn success_result(server_id: &str) -> crate::reconnect::ReconnectResult {
        crate::reconnect::ReconnectResult {
            server_id: server_id.to_string(),
            server_name: server_id.to_string(),
            old_ip: None,
            new_ip: None,
            changed: true,
            uses_left: None,
            next_allowed_at: None,
            status: crate::reconnect::ReconnectStatus::Success,
            message: None,
            poll_attempts: 1,
            dial_attempts: 0,
            provider_dial_count: None,
            follow_up: None,
        }
    }

    /// `boil change` (and every other CLI command) loads config via `load_app_config`, which never
    /// carries hooks — so the CLI cannot spawn anything even with all hooks configured. ip-check uses
    /// `boil change` for its re-change; this is what keeps it from recursing.
    #[test]
    fn cli_config_never_carries_hooks_so_cli_change_cannot_spawn() {
        use crate::hooks::{
            after_change_with, after_timer_round_with, start_checkip_with, tests::RecordingSpawner,
        };
        let vars = parse_config_env_content(&hook_config_content()).unwrap();

        let cli = app_config_from_owned_vars(&vars, false).unwrap();
        assert_eq!(cli.hooks, HookConfig::default());
        let spawner = RecordingSpawner::default();
        assert!(!after_change_with(
            &cli,
            &success_result("primary"),
            &spawner
        ));
        assert!(!after_timer_round_with(&cli, &spawner));
        assert_eq!(start_checkip_with(&cli, None, "1", &spawner), None);
        assert!(spawner.argvs().is_empty());

        let daemon = app_config_from_owned_vars(&vars, true).unwrap();
        assert!(daemon.hooks.after_timer.is_some());
        assert!(daemon.hooks.checkip.is_some());
        assert!(after_change_with(
            &daemon,
            &success_result("primary"),
            &spawner
        ));
        let argv = spawner.argvs().remove(0);
        assert_eq!(argv[0], "systemd-run");
        assert_eq!(argv[argv.len() - 2..], ["--server", "primary"]);
    }

    #[test]
    fn saving_config_keeps_hook_lines() {
        let dir = std::env::temp_dir().join(format!(
            "boilchangeip-hook-config-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.env");
        let content = hook_config_content();
        std::fs::write(&path, &content).unwrap();

        let vars = parse_config_env_content(&content).unwrap();
        let mut app = app_config_from_owned_vars(&vars, true).unwrap();
        app.change_ip_cooldown = Some(ChangeIpCooldownConfig {
            cooldown_seconds: Some(46),
            last_changeip_at: Some(1),
            next_changeip_available_at: Some(47),
        });
        save_app_config_to_path(&app, &path).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        for line in content
            .lines()
            .filter(|line| line.starts_with("BOIL_HOOK_") || line.starts_with("BOIL_CHECKIP_"))
        {
            assert!(saved.contains(line), "missing: {line}");
        }
        let reloaded =
            app_config_from_owned_vars(&parse_config_env_content(&saved).unwrap(), true).unwrap();
        assert_eq!(reloaded.hooks, app.hooks);
        assert!(saved.contains("BOIL_CHANGEIP_COOLDOWN="));
    }
}
