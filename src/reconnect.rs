use std::{
    collections::HashMap,
    future::Future,
    net::IpAddr,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{
    boil::{BoilApiError, BoilClient},
    config::{
        AppConfig, ChangeIpCooldownConfig, ResolvedSelection, ServerConfig, ServerProvider,
        ServerSelection,
    },
    fachost::{FacHostReconnectOutcome, FacHostReconnectPolicy, FacHostSeednetClient},
    pqs::PqsError,
    provider::ProviderClients,
    tcscloud::{TcscloudReconnectOutcome, TcscloudReconnectPolicy},
};

static SERVER_LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();
static CHANGE_IP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static CHANGE_IP_COOLDOWN: OnceLock<Mutex<ChangeIpCooldownState>> = OnceLock::new();
static PQS_RECONNECT_STATES: OnceLock<Mutex<HashMap<String, PqsReconnectEntry>>> = OnceLock::new();
/// Latest FACHost reconnect generation per server; an older pending follow-up is superseded.
static FACHOST_GENERATIONS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
static FACHOST_GENERATION_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

const SUCCESS_MESSAGE: &str = "换 IP 已完成";
const UNCONFIRMED_MESSAGE: &str =
    "换 IP 请求已被接受，Boil 后端仍在切换，请稍后使用 boil status 或 Telegram /status 查看。";
const CHANGE_RESPONSE_UNCONFIRMED_MESSAGE: &str =
    "换 IP 请求已发出，但 Boil API 响应暂时无法确认，正在查询最终 IP。";
const CHANGE_IP_COOLDOWN_SAFETY_MARGIN: Duration = Duration::from_secs(3);
/// Waits after rate-limit rejections whose "next available time" is already past; once
/// these run out, a background change stops with `RateLimited` (rejections use no quota).
#[cfg(not(test))]
const STALE_RATE_LIMIT_BACKOFF: [Duration; 5] = [
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(300),
    Duration::from_secs(600),
];
#[cfg(test)]
const STALE_RATE_LIMIT_BACKOFF: [Duration; 5] = [Duration::ZERO; 5];
const PQS_CHANGE_INTERVAL_WITH_MARGIN: Duration = Duration::from_secs(30 * 60 + 3);

#[derive(Clone, Debug, PartialEq, Eq)]
struct PqsReconnectPolicy {
    confirmation_delays: [Duration; 3],
}

impl Default for PqsReconnectPolicy {
    fn default() -> Self {
        Self {
            confirmation_delays: [
                Duration::from_secs(5),
                Duration::from_secs(10),
                Duration::from_secs(15),
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PqsReconnectState {
    last_changeip_at: Option<i64>,
    next_changeip_available_at: Option<i64>,
    pending_old_ip: Option<IpAddr>,
    pending_attempts: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PqsReconnectEntry {
    token: crate::config::SecretToken,
    state: PqsReconnectState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub initial_delay: Duration,
    pub poll_interval: Duration,
    pub max_poll_attempts: usize,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_secs(2),
            poll_interval: Duration::from_secs(2),
            max_poll_attempts: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconnectStatus {
    Success,
    Disabled,
    PreflightFailed,
    RateLimited,
    ApiRejected,
    ChangeAcceptedButUnconfirmed,
    InvalidResponse,
    ProviderFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconnectResult {
    pub server_id: String,
    pub server_name: String,
    pub old_ip: Option<IpAddr>,
    pub new_ip: Option<IpAddr>,
    pub changed: bool,
    pub uses_left: Option<u32>,
    pub next_allowed_at: Option<i64>,
    pub status: ReconnectStatus,
    pub message: Option<String>,
    pub poll_attempts: usize,
    pub dial_attempts: usize,
    pub provider_dial_count: Option<u32>,
    /// Background follow-up the caller must run (FACHost late check / second redial). The
    /// immediate result is "unconfirmed" and the follow-up result is reported separately.
    pub follow_up: Option<ProviderFollowUp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderFollowUp {
    outcome: FacHostReconnectOutcome,
    generation: u64,
}

#[cfg(test)]
impl ProviderFollowUp {
    pub(crate) fn for_test(outcome: FacHostReconnectOutcome) -> Self {
        Self {
            outcome,
            generation: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectProgress {
    VerifyingNewIp { old_ip: IpAddr },
    ProviderConfirmedRedial { old_ip: IpAddr, new_ip: IpAddr },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeIpCooldownMode {
    FailFast,
    Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectCooldown {
    pub remaining: Duration,
    pub available_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatchReconnectResult {
    pub results: Vec<ReconnectResult>,
}

impl BatchReconnectResult {
    pub fn success_count(&self) -> usize {
        self.results
            .iter()
            .filter(|result| result.status == ReconnectStatus::Success)
            .count()
    }

    pub fn unconfirmed_count(&self) -> usize {
        self.results
            .iter()
            .filter(|result| result.status == ReconnectStatus::ChangeAcceptedButUnconfirmed)
            .count()
    }

    pub fn failure_count(&self) -> usize {
        self.results.len() - self.success_count() - self.unconfirmed_count()
    }
}

#[cfg(test)]
pub async fn reconnect_one(
    client: &BoilClient,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
) -> ReconnectResult {
    reconnect_one_with_current_ip(client, server, policy, None).await
}

#[cfg(test)]
pub async fn reconnect_one_with_current_ip(
    client: &BoilClient,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
    current_ip: Option<IpAddr>,
) -> ReconnectResult {
    reconnect_one_with_current_ip_and_progress(client, server, policy, current_ip, |_| async {})
        .await
}

#[cfg(test)]
pub async fn reconnect_one_with_current_ip_and_progress<F, Fut>(
    client: &BoilClient,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
    current_ip: Option<IpAddr>,
    on_progress: F,
) -> ReconnectResult
where
    F: FnMut(ReconnectProgress) -> Fut,
    Fut: Future<Output = ()>,
{
    reconnect_one_with_current_ip_progress_and_cooldown(
        client,
        server,
        policy,
        current_ip,
        ChangeIpCooldownMode::FailFast,
        on_progress,
    )
    .await
}

#[cfg(test)]
pub async fn reconnect_one_with_current_ip_progress_and_cooldown<F, Fut>(
    client: &BoilClient,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
    current_ip: Option<IpAddr>,
    cooldown_mode: ChangeIpCooldownMode,
    on_progress: F,
) -> ReconnectResult
where
    F: FnMut(ReconnectProgress) -> Fut,
    Fut: Future<Output = ()>,
{
    reconnect_one_with_current_ip_progress_cooldown_notify(
        client,
        server,
        policy,
        current_ip,
        cooldown_mode,
        on_progress,
        |_| async {},
    )
    .await
}

pub async fn reconnect_one_with_current_ip_progress_cooldown_notify<F, Fut, C, CFut>(
    client: &BoilClient,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
    current_ip: Option<IpAddr>,
    cooldown_mode: ChangeIpCooldownMode,
    on_progress: F,
    on_cooldown: C,
) -> ReconnectResult
where
    F: FnMut(ReconnectProgress) -> Fut,
    Fut: Future<Output = ()>,
    C: FnMut(ReconnectCooldown) -> CFut,
    CFut: Future<Output = ()>,
{
    if !server.enabled {
        return base_result(
            server,
            ReconnectStatus::Disabled,
            Some("server is disabled"),
        );
    }

    let lock = server_lock(&server.id);
    let _guard = lock.lock().await;
    reconnect_one_locked(
        client,
        server,
        policy,
        current_ip,
        cooldown_mode,
        on_progress,
        on_cooldown,
    )
    .await
}

#[cfg(test)]
pub async fn reconnect_selected(
    client: &BoilClient,
    config: &AppConfig,
    selection: ServerSelection<'_>,
    policy: &ReconnectPolicy,
) -> anyhow::Result<BatchReconnectResult> {
    let selected = config.resolve_servers(selection)?;
    let mut results = Vec::new();

    match selected {
        ResolvedSelection::One(server) => {
            results.push(reconnect_one(client, server, policy).await);
        }
        ResolvedSelection::All(servers) => {
            for server in servers {
                results.push(reconnect_one(client, server, policy).await);
            }
        }
    }

    Ok(BatchReconnectResult { results })
}

pub async fn reconnect_provider_one_with_current_ip_and_progress<F, Fut>(
    clients: &ProviderClients,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
    current_ip: Option<IpAddr>,
    on_progress: F,
) -> ReconnectResult
where
    F: FnMut(ReconnectProgress) -> Fut,
    Fut: Future<Output = ()>,
{
    reconnect_provider_one_with_current_ip_progress_cooldown_notify(
        clients,
        server,
        policy,
        current_ip,
        ChangeIpCooldownMode::FailFast,
        on_progress,
        |_| async {},
    )
    .await
}

pub async fn reconnect_provider_one_with_current_ip_progress_cooldown_notify<F, Fut, C, CFut>(
    clients: &ProviderClients,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
    current_ip: Option<IpAddr>,
    cooldown_mode: ChangeIpCooldownMode,
    mut on_progress: F,
    on_cooldown: C,
) -> ReconnectResult
where
    F: FnMut(ReconnectProgress) -> Fut,
    Fut: Future<Output = ()>,
    C: FnMut(ReconnectCooldown) -> CFut,
    CFut: Future<Output = ()>,
{
    match server.provider {
        ServerProvider::Boil => {
            reconnect_one_with_current_ip_progress_cooldown_notify(
                clients.boil(),
                server,
                policy,
                current_ip,
                cooldown_mode,
                on_progress,
                on_cooldown,
            )
            .await
        }
        ServerProvider::FachostSeednet => {
            if !server.enabled {
                return base_result(
                    server,
                    ReconnectStatus::Disabled,
                    Some("server is disabled"),
                );
            }
            let config = match server.fachost_seednet.as_ref() {
                Some(config) => config,
                None => {
                    return base_result(
                        server,
                        ReconnectStatus::InvalidResponse,
                        Some("缺少 fachost_seednet Provider 配置"),
                    )
                }
            };
            let old_ip = match current_ip {
                Some(ip) => ip,
                None => match clients.get_ip(server).await {
                    Ok(ip) => ip,
                    Err(error) => {
                        return base_result(
                            server,
                            ReconnectStatus::PreflightFailed,
                            Some(&error.to_string()),
                        )
                    }
                },
            };

            let lock = server_lock(&server.id);
            let _server_guard = lock.lock().await;
            // Any new change supersedes a still-pending follow-up of this server.
            let generation = next_fachost_generation(&server.id);
            on_progress(ReconnectProgress::VerifyingNewIp { old_ip }).await;
            // CHANGE_IP_LOCK is held only while /re-pppoe is sent, not for the confirmation
            // window; a late check / second redial runs later as a background follow-up.
            let outcome = clients
                .fachost_seednet()
                .reconnect(
                    config,
                    &server.id,
                    &server.name,
                    old_ip,
                    &FacHostReconnectPolicy::default(),
                    &CHANGE_IP_LOCK,
                    |old_ip, new_ip| {
                        on_progress(ReconnectProgress::ProviderConfirmedRedial { old_ip, new_ip })
                    },
                )
                .await;
            let mut result = fachost_result(server, &outcome);
            if outcome.follow_up.is_some() {
                result.follow_up = Some(ProviderFollowUp {
                    outcome,
                    generation,
                });
            }
            result
        }
        ServerProvider::TcscloudSeednet => {
            if !server.enabled {
                return base_result(
                    server,
                    ReconnectStatus::Disabled,
                    Some("server is disabled"),
                );
            }
            let config = match server.tcscloud_seednet.as_ref() {
                Some(config) => config,
                None => {
                    return base_result(
                        server,
                        ReconnectStatus::InvalidResponse,
                        Some("缺少 tcscloud_seednet Provider 配置"),
                    )
                }
            };
            let old_ip = match current_ip {
                Some(ip) => ip,
                None => match clients.get_ip(server).await {
                    Ok(ip) => ip,
                    Err(error) => {
                        return base_result(
                            server,
                            ReconnectStatus::PreflightFailed,
                            Some(&error.to_string()),
                        )
                    }
                },
            };

            let lock = server_lock(&server.id);
            let _server_guard = lock.lock().await;
            on_progress(ReconnectProgress::VerifyingNewIp { old_ip }).await;
            // CHANGE_IP_LOCK is held only while the change is started, not for the 5-minute
            // confirmation window, so other servers are not blocked.
            let outcome = clients
                .tcscloud_seednet()
                .reconnect(
                    config,
                    &server.id,
                    &server.name,
                    old_ip,
                    &TcscloudReconnectPolicy::default(),
                    &CHANGE_IP_LOCK,
                )
                .await;
            let mut result = base_result(
                server,
                tcscloud_reconnect_status(&outcome),
                Some(&outcome.message),
            );
            result.old_ip = Some(outcome.old_ip);
            result.new_ip = outcome.new_ip;
            result.changed = outcome.changed;
            result.poll_attempts = outcome.poll_attempts;
            result.dial_attempts = outcome.dial_attempts;
            result
        }
        ServerProvider::Pqs => {
            reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
                clients,
                server,
                current_ip,
                cooldown_mode,
                &PqsReconnectPolicy::default(),
                on_progress,
                on_cooldown,
            )
            .await
        }
    }
}

async fn reconnect_pqs_one_with_current_ip_progress_cooldown_notify<F, Fut, C, CFut>(
    clients: &ProviderClients,
    server: &ServerConfig,
    current_ip: Option<IpAddr>,
    cooldown_mode: ChangeIpCooldownMode,
    policy: &PqsReconnectPolicy,
    mut on_progress: F,
    mut on_cooldown: C,
) -> ReconnectResult
where
    F: FnMut(ReconnectProgress) -> Fut,
    Fut: Future<Output = ()>,
    C: FnMut(ReconnectCooldown) -> CFut,
    CFut: Future<Output = ()>,
{
    if !server.enabled {
        return base_result(
            server,
            ReconnectStatus::Disabled,
            Some("server is disabled"),
        );
    }
    if server.pqs.is_none() {
        return base_result(
            server,
            ReconnectStatus::InvalidResponse,
            Some("缺少 pqs Provider 配置"),
        );
    }

    let lock = server_lock(&server.id);
    let _server_guard = lock.lock().await;
    let mut observed_ip = match current_ip {
        Some(ip) => ip,
        None => match clients.get_ip(server).await {
            Ok(ip) => ip,
            Err(error) => {
                return base_result(
                    server,
                    ReconnectStatus::PreflightFailed,
                    Some(&error.to_string()),
                )
            }
        },
    };

    loop {
        let state = pqs_reconnect_state(server);
        if let Some(previous_old_ip) = state.pending_old_ip {
            if observed_ip != previous_old_ip {
                clear_pqs_pending_state(server);
                let mut result = base_result(
                    server,
                    ReconnectStatus::Success,
                    Some("已确认上一次 PQS 换 IP 请求生效，本次未重复提交"),
                );
                result.old_ip = Some(previous_old_ip);
                result.new_ip = Some(observed_ip);
                result.changed = true;
                result.next_allowed_at = state.next_changeip_available_at;
                return result;
            }
        }

        let now = unix_now();
        let Some(available_at) = state
            .next_changeip_available_at
            .filter(|available_at| *available_at > now)
        else {
            break;
        };
        let cooldown = ReconnectCooldown {
            remaining: Duration::from_secs(available_at.saturating_sub(now) as u64),
            available_at,
        };
        match cooldown_mode {
            ChangeIpCooldownMode::FailFast => {
                let mut result = base_result(
                    server,
                    ReconnectStatus::RateLimited,
                    Some(&manual_cooldown_message(cooldown.remaining)),
                );
                result.old_ip = Some(observed_ip);
                result.next_allowed_at = Some(available_at);
                return result;
            }
            ChangeIpCooldownMode::Wait => {
                on_cooldown(cooldown).await;
                tokio::time::sleep(cooldown.remaining).await;
                observed_ip = match clients.get_ip(server).await {
                    Ok(ip) => ip,
                    Err(error) => {
                        let mut result = base_result(
                            server,
                            ReconnectStatus::PreflightFailed,
                            Some(&error.to_string()),
                        );
                        result.old_ip = Some(observed_ip);
                        return result;
                    }
                };
            }
        }
    }

    let previous_state = pqs_reconnect_state(server);
    let attempt_number = if previous_state.pending_old_ip == Some(observed_ip) {
        previous_state
            .pending_attempts
            .unwrap_or(1)
            .saturating_add(1)
            .min(2)
    } else {
        1
    };

    let _change_guard = CHANGE_IP_LOCK.lock().await;
    let request_at = unix_now();
    let next_allowed_at =
        request_at.saturating_add(duration_secs_i64(PQS_CHANGE_INTERVAL_WITH_MARGIN));
    if let Err(error) = record_pqs_change_attempt(
        server,
        request_at,
        next_allowed_at,
        observed_ip,
        attempt_number,
    ) {
        let mut result = base_result(
            server,
            ReconnectStatus::ProviderFailed,
            Some(&format!(
                "无法安全保存 PQS 冷却状态，未发送换 IP 请求: {error}"
            )),
        );
        result.old_ip = Some(observed_ip);
        return result;
    }

    let change_result = clients.pqs().change_ip(server.pqs.as_ref().unwrap()).await;
    drop(_change_guard);

    let mut result = base_result(
        server,
        ReconnectStatus::ChangeAcceptedButUnconfirmed,
        Some("PQS 换 IP 请求已提交，正在确认新的公网 IPv4"),
    );
    result.old_ip = Some(observed_ip);
    result.next_allowed_at = Some(next_allowed_at);
    result.dial_attempts = 1;

    if let Err(error) = change_result {
        if error.is_definite_rejection() {
            clear_pqs_pending_state(server);
            result.status = match error {
                PqsError::RateLimited => ReconnectStatus::RateLimited,
                _ => ReconnectStatus::ApiRejected,
            };
            result.message = Some(error.to_string());
            return result;
        }
        result.message =
            Some("PQS 更换接口响应无法确认；请求可能已经生效，仅查询结果且不重复提交".to_string());
    }

    on_progress(ReconnectProgress::VerifyingNewIp {
        old_ip: observed_ip,
    })
    .await;

    for (index, delay) in policy.confirmation_delays.iter().enumerate() {
        tokio::time::sleep(*delay).await;
        result.poll_attempts = index + 1;
        match clients.get_ip(server).await {
            Ok(ip) if ip != observed_ip => {
                clear_pqs_pending_state(server);
                result.new_ip = Some(ip);
                result.changed = true;
                result.status = ReconnectStatus::Success;
                result.message = Some(SUCCESS_MESSAGE.to_string());
                return result;
            }
            Ok(_) => {}
            Err(error) => {
                log::debug!(
                    "PQS 换 IP 后验证暂时失败: server_id={} attempt={}: {}",
                    result.server_id,
                    index + 1,
                    redact_for_result(&error.to_string(), server)
                );
            }
        }
    }

    if attempt_number >= 2 {
        clear_pqs_pending_state(server);
        result.status = ReconnectStatus::ProviderFailed;
        result.message = Some("PQS 第二次换 IP 后仍未确认新 IP，已停止自动重试".to_string());
    } else {
        result.message = Some(
            "PQS 换 IP 已提交但暂未确认；30 分钟后再次触发时会先查询，确认未变化才允许第二次提交"
                .to_string(),
        );
    }
    result
}

fn tcscloud_reconnect_status(outcome: &TcscloudReconnectOutcome) -> ReconnectStatus {
    if outcome.changed {
        ReconnectStatus::Success
    } else if outcome.change_requested && !outcome.ip_unchanged {
        ReconnectStatus::ChangeAcceptedButUnconfirmed
    } else {
        ReconnectStatus::ProviderFailed
    }
}

fn fachost_reconnect_status(outcome: &FacHostReconnectOutcome) -> ReconnectStatus {
    if outcome.changed {
        ReconnectStatus::Success
    } else if outcome.follow_up.is_some() {
        ReconnectStatus::ChangeAcceptedButUnconfirmed
    } else if outcome.ip_unchanged {
        ReconnectStatus::ProviderFailed
    } else if outcome.change_requested || outcome.provider_confirmed_success {
        ReconnectStatus::ChangeAcceptedButUnconfirmed
    } else {
        ReconnectStatus::ProviderFailed
    }
}

fn fachost_result(server: &ServerConfig, outcome: &FacHostReconnectOutcome) -> ReconnectResult {
    let mut result = base_result(
        server,
        fachost_reconnect_status(outcome),
        Some(&outcome.message),
    );
    result.old_ip = Some(outcome.old_ip);
    result.new_ip = outcome.new_ip;
    result.changed = outcome.changed;
    result.poll_attempts = outcome.poll_attempts;
    result.dial_attempts = outcome.dial_attempts;
    result.provider_dial_count = outcome.provider_dial_count;
    result
}

fn fachost_generations() -> std::sync::MutexGuard<'static, HashMap<String, u64>> {
    FACHOST_GENERATIONS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn next_fachost_generation(server_id: &str) -> u64 {
    let generation =
        FACHOST_GENERATION_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    fachost_generations().insert(server_id.to_string(), generation);
    generation
}

fn fachost_generation_is_current(server_id: &str, generation: u64) -> bool {
    fachost_generations().get(server_id) == Some(&generation)
}

/// Runs a pending follow-up to completion (waits first). `None` = superseded by a newer change of
/// the same server, or the server is no longer a FACHost server; nothing to report then.
pub async fn run_provider_follow_up(
    server: &ServerConfig,
    follow_up: ProviderFollowUp,
) -> Option<ReconnectResult> {
    let config = server.fachost_seednet.as_ref()?;
    let server_id = server.id.clone();
    let generation = follow_up.generation;
    let lock = server_lock(&server.id);
    let outcome = FacHostSeednetClient
        .follow_up(
            config,
            &server.id,
            &server.name,
            follow_up.outcome,
            &FacHostReconnectPolicy::default(),
            &CHANGE_IP_LOCK,
            &lock,
            || fachost_generation_is_current(&server_id, generation),
        )
        .await?;
    let result = fachost_result(server, &outcome);
    log::warn!(
        "FACHost follow-up finished: server_id={} status={:?} changed={} dial_attempts={} new_ip={:?}",
        server.id,
        result.status,
        result.changed,
        result.dial_attempts,
        result.new_ip,
    );
    Some(result)
}

/// Spawns `run_provider_follow_up` in the background and hands its result to `notify`.
pub fn spawn_provider_follow_up<N, NFut>(
    server: ServerConfig,
    follow_up: ProviderFollowUp,
    notify: N,
) where
    N: FnOnce(ReconnectResult) -> NFut + Send + 'static,
    NFut: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        if let Some(result) = run_provider_follow_up(&server, follow_up).await {
            notify(result).await;
        }
    });
}

pub async fn reconnect_provider_selected(
    clients: &ProviderClients,
    config: &AppConfig,
    selection: ServerSelection<'_>,
    policy: &ReconnectPolicy,
) -> anyhow::Result<BatchReconnectResult> {
    let selected = config.resolve_servers(selection)?;
    let mut results = Vec::new();
    match selected {
        ResolvedSelection::One(server) => {
            results.push(
                reconnect_provider_one_with_current_ip_and_progress(
                    clients,
                    server,
                    policy,
                    None,
                    |_| async {},
                )
                .await,
            );
        }
        ResolvedSelection::All(servers) => {
            for server in servers {
                results.push(
                    reconnect_provider_one_with_current_ip_and_progress(
                        clients,
                        server,
                        policy,
                        None,
                        |_| async {},
                    )
                    .await,
                );
            }
        }
    }
    Ok(BatchReconnectResult { results })
}

async fn reconnect_one_locked<F, Fut, C, CFut>(
    client: &BoilClient,
    server: &ServerConfig,
    policy: &ReconnectPolicy,
    current_ip: Option<IpAddr>,
    cooldown_mode: ChangeIpCooldownMode,
    mut on_progress: F,
    on_cooldown: C,
) -> ReconnectResult
where
    F: FnMut(ReconnectProgress) -> Fut,
    Fut: Future<Output = ()>,
    C: FnMut(ReconnectCooldown) -> CFut,
    CFut: Future<Output = ()>,
{
    let old_ip = match current_ip {
        Some(ip) => ip,
        None => match client.get_ip(&server.token).await {
            Ok(response) => response.ip,
            Err(error) => {
                let status = preflight_error_status(&error);
                return base_result(server, status, Some(&error.to_string()));
            }
        },
    };

    let change = change_ip_with_cooldown(client, server, cooldown_mode, on_cooldown).await;
    let mut result = match change {
        Ok(response) => {
            let mut result = base_result(
                server,
                ReconnectStatus::ChangeAcceptedButUnconfirmed,
                Some(UNCONFIRMED_MESSAGE),
            );
            result.old_ip = Some(old_ip);
            result.uses_left = response.uses_left;
            result.next_allowed_at = response.next_allowed_at.filter(|timestamp| *timestamp >= 0);
            result
        }
        Err(ChangeIpAttemptError::Cooldown(cooldown)) => {
            let mut result = base_result(
                server,
                ReconnectStatus::RateLimited,
                Some(&manual_cooldown_message(cooldown.remaining)),
            );
            result.old_ip = Some(old_ip);
            result.next_allowed_at = Some(cooldown.available_at);
            return result;
        }
        Err(ChangeIpAttemptError::Api(error)) => {
            let status = change_error_status(&error);
            if status == ReconnectStatus::ChangeAcceptedButUnconfirmed {
                let mut result =
                    base_result(server, status, Some(CHANGE_RESPONSE_UNCONFIRMED_MESSAGE));
                result.old_ip = Some(old_ip);
                result
            } else {
                let mut result = base_result(server, status, Some(&error.to_string()));
                result.old_ip = Some(old_ip);
                return result;
            }
        }
    };

    on_progress(ReconnectProgress::VerifyingNewIp { old_ip }).await;

    tokio::time::sleep(policy.initial_delay).await;

    for attempt in 1..=policy.max_poll_attempts {
        result.poll_attempts = attempt;
        match client.get_ip(&server.token).await {
            Ok(response) if response.ip != old_ip => {
                result.new_ip = Some(response.ip);
                result.changed = true;
                result.status = ReconnectStatus::Success;
                result.message = Some(SUCCESS_MESSAGE.to_string());
                return result;
            }
            Ok(_) => {}
            Err(error) => {
                log::debug!(
                    "换 IP 后验证暂时失败: server_id={} attempt={attempt}: {}",
                    result.server_id,
                    redact_for_result(&error.to_string(), server)
                );
            }
        }

        if attempt < policy.max_poll_attempts {
            tokio::time::sleep(policy.poll_interval).await;
        }
    }

    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChangeIpCooldownHit {
    remaining: Duration,
    available_at: i64,
}

impl From<ChangeIpCooldownHit> for ReconnectCooldown {
    fn from(hit: ChangeIpCooldownHit) -> Self {
        Self {
            remaining: hit.remaining,
            available_at: hit.available_at,
        }
    }
}

#[derive(Debug)]
enum ChangeIpAttemptError {
    Api(BoilApiError),
    Cooldown(ChangeIpCooldownHit),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ChangeIpCooldownState {
    cooldown: Option<Duration>,
    last_changeip_at: Option<i64>,
    next_changeip_available_at: Option<i64>,
}

impl From<&ChangeIpCooldownConfig> for ChangeIpCooldownState {
    fn from(config: &ChangeIpCooldownConfig) -> Self {
        Self {
            cooldown: config.cooldown_seconds.map(Duration::from_secs),
            last_changeip_at: config.last_changeip_at,
            next_changeip_available_at: config.next_changeip_available_at,
        }
    }
}

impl ChangeIpCooldownState {
    #[cfg(not(test))]
    fn to_config(&self) -> Option<ChangeIpCooldownConfig> {
        (self.cooldown.is_some()
            || self.last_changeip_at.is_some()
            || self.next_changeip_available_at.is_some())
        .then(|| ChangeIpCooldownConfig {
            cooldown_seconds: self.cooldown.map(|duration| duration.as_secs()),
            last_changeip_at: self.last_changeip_at,
            next_changeip_available_at: self.next_changeip_available_at,
        })
    }

    fn cooldown_hit_at(&self, now: i64) -> Option<ChangeIpCooldownHit> {
        let available_at = self.next_changeip_available_at?;
        let remaining_seconds = available_at.saturating_sub(now);
        (remaining_seconds > 0).then(|| ChangeIpCooldownHit {
            remaining: Duration::from_secs(remaining_seconds as u64),
            available_at,
        })
    }

    fn record_success(&mut self, request_at: i64, next_allowed_at: Option<i64>) {
        self.last_changeip_at = Some(request_at);

        if let Some(next_allowed_at) =
            next_allowed_at.filter(|timestamp| is_unix_timestamp(*timestamp))
        {
            self.record_next_available_at(request_at, next_allowed_at);
        }

        // Boil may answer with a next_allowed_at that is not in the future (seen since
        // 2026-12-07), so the learned cooldown is the floor for the next changeIP.
        if let Some(cooldown) = self.cooldown {
            let floor = request_at.saturating_add(duration_secs_i64(cooldown));
            self.next_changeip_available_at = Some(
                self.next_changeip_available_at
                    .map_or(floor, |available_at| available_at.max(floor)),
            );
        }
    }

    /// `available_at` already includes the safety margin (see `rate_limit_cooldown_hit`).
    fn record_rate_limit(&mut self, request_at: i64, available_at: i64) {
        let base_at = self.last_changeip_at.unwrap_or(request_at);
        self.record_available_at(base_at, available_at);
    }

    fn record_next_available_at(&mut self, base_at: i64, api_next_available_at: i64) {
        let adjusted_available_at = api_next_available_at
            .saturating_add(duration_secs_i64(CHANGE_IP_COOLDOWN_SAFETY_MARGIN));
        self.record_available_at(base_at, adjusted_available_at);
    }

    fn record_available_at(&mut self, base_at: i64, available_at: i64) {
        let observed_seconds = available_at.saturating_sub(base_at);
        let observed = Duration::from_secs(observed_seconds.max(1) as u64);
        let previous = self.cooldown.unwrap_or_default();
        if observed > previous {
            log::info!(
                "changeIP cooldown 修正: previous={}s observed={}s available_at={available_at}",
                previous.as_secs(),
                observed.as_secs()
            );
            self.cooldown = Some(observed);
        }
        self.next_changeip_available_at = Some(available_at);
    }
}

async fn change_ip_with_cooldown<F, Fut>(
    client: &BoilClient,
    server: &ServerConfig,
    mode: ChangeIpCooldownMode,
    mut on_cooldown: F,
) -> Result<crate::boil::ChangeIpResponse, ChangeIpAttemptError>
where
    F: FnMut(ReconnectCooldown) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut rate_limit_hits = 0;
    loop {
        let request_at = unix_now();
        let wait = {
            let _change_guard = CHANGE_IP_LOCK.lock().await;
            let state = change_ip_cooldown_state();
            let state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.cooldown_hit_at(request_at)
        };

        if let Some(cooldown) = wait {
            log::info!(
                "changeIP cooldown active: server_id={} cooldown_wait={}s next_available_at={}",
                server.id,
                cooldown.remaining.as_secs(),
                cooldown.available_at
            );
            match mode {
                ChangeIpCooldownMode::FailFast => {
                    return Err(ChangeIpAttemptError::Cooldown(cooldown));
                }
                ChangeIpCooldownMode::Wait => {
                    on_cooldown(cooldown.into()).await;
                    tokio::time::sleep(cooldown.remaining).await;
                    continue;
                }
            }
        }

        let _change_guard = CHANGE_IP_LOCK.lock().await;
        let request_at = unix_now();
        log::info!(
            "changeIP request: server_id={} cooldown={}s last_changeip_at={:?} next_available_at={:?}",
            server.id,
            current_cooldown_seconds(),
            current_last_changeip_at(),
            current_next_changeip_available_at()
        );
        match client.change_ip(&server.token).await {
            Ok(response) => {
                update_change_ip_cooldown(|state| {
                    state.record_success(request_at, response.next_allowed_at)
                });
                return Ok(response);
            }
            Err(error) => {
                if is_rate_limit_error(&error) {
                    rate_limit_hits += 1;
                    let api_next_available_at = parse_rate_limit_next_available_at(&error);
                    let cooldown = {
                        let state = change_ip_cooldown_state();
                        let state = state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        rate_limit_cooldown_hit(
                            &state,
                            unix_now(),
                            api_next_available_at,
                            rate_limit_hits,
                            &STALE_RATE_LIMIT_BACKOFF,
                        )
                    };
                    update_change_ip_cooldown(|state| {
                        state.record_rate_limit(request_at, cooldown.available_at)
                    });
                    log::warn!(
                        "changeIP rate limited: server_id={} hit={rate_limit_hits} api_next_available_at={:?} wait={}s",
                        server.id,
                        api_next_available_at,
                        cooldown.remaining.as_secs()
                    );
                    match mode {
                        ChangeIpCooldownMode::FailFast => {
                            return Err(ChangeIpAttemptError::Cooldown(cooldown));
                        }
                        ChangeIpCooldownMode::Wait
                            if rate_limit_hits > STALE_RATE_LIMIT_BACKOFF.len() =>
                        {
                            return Err(ChangeIpAttemptError::Cooldown(cooldown));
                        }
                        ChangeIpCooldownMode::Wait => {
                            if cooldown.remaining > Duration::ZERO {
                                on_cooldown(cooldown.into()).await;
                                tokio::time::sleep(cooldown.remaining).await;
                            }
                            continue;
                        }
                    }
                }
                return Err(ChangeIpAttemptError::Api(error));
            }
        }
    }
}

fn pqs_reconnect_states() -> &'static Mutex<HashMap<String, PqsReconnectEntry>> {
    PQS_RECONNECT_STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pqs_reconnect_state(server: &ServerConfig) -> PqsReconnectState {
    let Some(pqs) = server.pqs.as_ref() else {
        return PqsReconnectState::default();
    };
    let configured = PqsReconnectState {
        last_changeip_at: pqs.last_changeip_at,
        next_changeip_available_at: pqs.next_changeip_available_at,
        pending_old_ip: pqs.pending_old_ip,
        pending_attempts: pqs.pending_attempts,
    };
    let mut states = pqs_reconnect_states()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = states
        .entry(server.id.clone())
        .or_insert_with(|| PqsReconnectEntry {
            token: pqs.token.clone(),
            state: configured,
        });
    if entry.token != pqs.token {
        *entry = PqsReconnectEntry {
            token: pqs.token.clone(),
            state: configured,
        };
    }
    entry.state
}

fn record_pqs_change_attempt(
    server: &ServerConfig,
    request_at: i64,
    next_allowed_at: i64,
    old_ip: IpAddr,
    attempt_number: u8,
) -> anyhow::Result<()> {
    let state = PqsReconnectState {
        last_changeip_at: Some(request_at),
        next_changeip_available_at: Some(next_allowed_at),
        pending_old_ip: Some(old_ip),
        pending_attempts: Some(attempt_number),
    };
    persist_pqs_reconnect_state(server, state)?;
    pqs_reconnect_states()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            server.id.clone(),
            PqsReconnectEntry {
                token: server.pqs.as_ref().unwrap().token.clone(),
                state,
            },
        );
    Ok(())
}

fn clear_pqs_pending_state(server: &ServerConfig) {
    let mut state = pqs_reconnect_state(server);
    state.pending_old_ip = None;
    state.pending_attempts = None;
    if let Err(error) = persist_pqs_reconnect_state(server, state) {
        log::warn!(
            "PQS reconnect state persistence failed: server_id={}: {error}",
            server.id
        );
    }
    pqs_reconnect_states()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            server.id.clone(),
            PqsReconnectEntry {
                token: server.pqs.as_ref().unwrap().token.clone(),
                state,
            },
        );
}

#[cfg(not(test))]
fn persist_pqs_reconnect_state(
    server: &ServerConfig,
    state: PqsReconnectState,
) -> anyhow::Result<()> {
    crate::config::persist_pqs_reconnect_state(
        &server.id,
        state.last_changeip_at,
        state.next_changeip_available_at,
        state.pending_old_ip,
        state.pending_attempts,
    )
}

#[cfg(test)]
fn persist_pqs_reconnect_state(
    _server: &ServerConfig,
    _state: PqsReconnectState,
) -> anyhow::Result<()> {
    Ok(())
}

fn base_result(
    server: &ServerConfig,
    status: ReconnectStatus,
    message: Option<&str>,
) -> ReconnectResult {
    ReconnectResult {
        server_id: redact_for_result(&server.id, server),
        server_name: redact_for_result(&server.name, server),
        old_ip: None,
        new_ip: None,
        changed: false,
        uses_left: None,
        next_allowed_at: None,
        status,
        message: message.map(|value| redact_for_result(value, server)),
        poll_attempts: 0,
        dial_attempts: 0,
        provider_dial_count: None,
        follow_up: None,
    }
}

fn redact_for_result(value: &str, server: &ServerConfig) -> String {
    let mut redacted = value.to_string();
    for token in [
        server.token.expose_secret(),
        server
            .pqs
            .as_ref()
            .map(|config| config.token.expose_secret())
            .unwrap_or_default(),
    ] {
        if !token.is_empty() {
            redacted = redacted.replace(token, "<redacted>");
        }
    }
    redacted
}

fn preflight_error_status(error: &BoilApiError) -> ReconnectStatus {
    match error {
        BoilApiError::InvalidJson { .. } | BoilApiError::InvalidResponse(_) => {
            ReconnectStatus::InvalidResponse
        }
        BoilApiError::Transport(_) | BoilApiError::HttpStatus { .. } => {
            ReconnectStatus::PreflightFailed
        }
        BoilApiError::ApiRejected { .. } => ReconnectStatus::ApiRejected,
    }
}

fn change_error_status(error: &BoilApiError) -> ReconnectStatus {
    match error {
        BoilApiError::ApiRejected { .. } => ReconnectStatus::ApiRejected,
        BoilApiError::InvalidJson { .. } | BoilApiError::InvalidResponse(_) => {
            ReconnectStatus::InvalidResponse
        }
        BoilApiError::Transport(_) | BoilApiError::HttpStatus { .. } => {
            ReconnectStatus::ChangeAcceptedButUnconfirmed
        }
    }
}

#[cfg(test)]
async fn with_change_ip_lock<F, R>(future: F) -> R
where
    F: std::future::Future<Output = R>,
{
    let _change_guard = CHANGE_IP_LOCK.lock().await;
    future.await
}

fn change_ip_cooldown_state() -> &'static Mutex<ChangeIpCooldownState> {
    CHANGE_IP_COOLDOWN.get_or_init(|| Mutex::new(load_persisted_change_ip_cooldown()))
}

#[cfg(not(test))]
fn load_persisted_change_ip_cooldown() -> ChangeIpCooldownState {
    crate::config::load_app_config()
        .ok()
        .and_then(|config| config.change_ip_cooldown)
        .as_ref()
        .map(ChangeIpCooldownState::from)
        .unwrap_or_default()
}

#[cfg(test)]
fn load_persisted_change_ip_cooldown() -> ChangeIpCooldownState {
    ChangeIpCooldownState::default()
}

#[cfg(not(test))]
fn update_change_ip_cooldown(update: impl FnOnce(&mut ChangeIpCooldownState)) {
    let snapshot = {
        let state = change_ip_cooldown_state();
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        update(&mut state);
        state.clone()
    };

    if let Some(config) = snapshot.to_config() {
        if let Err(error) = crate::config::persist_change_ip_cooldown(&config) {
            log::warn!("changeIP cooldown 持久化失败: {error}");
        }
    }
}

#[cfg(test)]
fn update_change_ip_cooldown(_update: impl FnOnce(&mut ChangeIpCooldownState)) {}

fn current_cooldown_seconds() -> u64 {
    let state = change_ip_cooldown_state();
    let state = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state
        .cooldown
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn current_last_changeip_at() -> Option<i64> {
    let state = change_ip_cooldown_state();
    let state = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.last_changeip_at
}

fn current_next_changeip_available_at() -> Option<i64> {
    let state = change_ip_cooldown_state();
    let state = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.next_changeip_available_at
}

fn parse_rate_limit_next_available_at(error: &BoilApiError) -> Option<i64> {
    let BoilApiError::ApiRejected { message, .. } = error else {
        return None;
    };
    if !is_rate_limit_message(message) {
        return None;
    }
    last_integer_in_text(message).filter(|timestamp| is_unix_timestamp(*timestamp))
}

fn is_rate_limit_error(error: &BoilApiError) -> bool {
    match error {
        BoilApiError::ApiRejected { status, message } => {
            *status == Some(reqwest::StatusCode::TOO_MANY_REQUESTS)
                || is_rate_limit_message(message)
        }
        BoilApiError::HttpStatus { status } => *status == reqwest::StatusCode::TOO_MANY_REQUESTS,
        _ => false,
    }
}

fn is_rate_limit_message(message: &str) -> bool {
    message.contains("频率限制")
        || message.contains("頻率限制")
        || message.to_ascii_lowercase().contains("rate limit")
}

fn is_unix_timestamp(timestamp: i64) -> bool {
    timestamp >= 1_000_000_000
}

fn last_integer_in_text(text: &str) -> Option<i64> {
    text.split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<i64>().ok())
        .next_back()
}

/// When to try changeIP again after a rate-limit rejection (`hit_number` starts at 1).
///
/// A future "next available time" from Boil is trusted. Since 2026-12-07 Boil answers with
/// the time of the last accepted change instead, which is already past; then the learned
/// cooldown is used if it still lies ahead, otherwise `stale_backoff` grows per hit.
fn rate_limit_cooldown_hit(
    state: &ChangeIpCooldownState,
    now: i64,
    api_next_available_at: Option<i64>,
    hit_number: usize,
    stale_backoff: &[Duration],
) -> ChangeIpCooldownHit {
    let api_available_at = api_next_available_at
        .map(|timestamp| {
            timestamp.saturating_add(duration_secs_i64(CHANGE_IP_COOLDOWN_SAFETY_MARGIN))
        })
        .filter(|available_at| *available_at > now);
    let learned_available_at = state
        .last_changeip_at
        .zip(state.cooldown)
        .map(|(last_at, cooldown)| last_at.saturating_add(duration_secs_i64(cooldown)))
        .filter(|available_at| *available_at > now);
    let available_at = api_available_at
        .or(learned_available_at)
        .unwrap_or_else(|| {
            let step = hit_number.clamp(1, stale_backoff.len().max(1)) - 1;
            let backoff = stale_backoff.get(step).copied().unwrap_or_default();
            now.saturating_add(duration_secs_i64(backoff))
        });
    ChangeIpCooldownHit {
        remaining: Duration::from_secs(available_at.saturating_sub(now).max(0) as u64),
        available_at,
    }
}

fn manual_cooldown_message(remaining: Duration) -> String {
    format!(
        "⏳ 换 IP 频率限制中\n\n预计 {}后可再次换 IP",
        format_wait_duration(remaining)
    )
}

fn format_wait_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds < 60 {
        format!("{seconds} 秒")
    } else if seconds < 3600 {
        format!("{} 分钟", seconds.div_ceil(60))
    } else {
        let hours = seconds / 3600;
        let minutes = (seconds % 3600).div_ceil(60);
        if minutes == 0 {
            format!("{hours} 小时")
        } else {
            format!("{hours} 小时 {minutes} 分钟")
        }
    }
}

fn duration_secs_i64(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
        .try_into()
        .unwrap_or(i64::MAX)
}

fn server_lock(server_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let locks = SERVER_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(
        locks
            .entry(server_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PqsConfig, SecretToken, ServerProvider};
    use std::{
        collections::VecDeque,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    #[derive(Clone)]
    struct MockResponse {
        status: u16,
        body: &'static str,
        delay: Duration,
        disconnect: bool,
    }

    struct MockServer {
        base_url: String,
        records: Arc<Mutex<Vec<String>>>,
        request_count: Arc<AtomicUsize>,
        max_active_changes: Arc<AtomicUsize>,
    }

    impl MockServer {
        async fn start(responses: Vec<MockResponse>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let responses = Arc::new(Mutex::new(VecDeque::from(responses)));
            let records = Arc::new(Mutex::new(Vec::new()));
            let request_count = Arc::new(AtomicUsize::new(0));
            let active_changes = Arc::new(AtomicUsize::new(0));
            let max_active_changes = Arc::new(AtomicUsize::new(0));

            tokio::spawn({
                let responses = Arc::clone(&responses);
                let records = Arc::clone(&records);
                let request_count = Arc::clone(&request_count);
                let active_changes = Arc::clone(&active_changes);
                let max_active_changes = Arc::clone(&max_active_changes);
                async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        request_count.fetch_add(1, Ordering::SeqCst);
                        let response = responses.lock().unwrap().pop_front();
                        let Some(response) = response else { break };
                        tokio::spawn(handle_connection(
                            stream,
                            response,
                            Arc::clone(&records),
                            Arc::clone(&active_changes),
                            Arc::clone(&max_active_changes),
                        ));
                    }
                }
            });

            Self {
                base_url: format!("http://{addr}"),
                records,
                request_count,
                max_active_changes,
            }
        }

        fn records(&self) -> Vec<String> {
            self.records.lock().unwrap().clone()
        }

        fn change_count(&self) -> usize {
            self.records()
                .iter()
                .filter(|path| path.as_str() == "/api/v1/changeIP/")
                .count()
        }

        fn request_count(&self) -> usize {
            self.request_count.load(Ordering::SeqCst)
        }

        fn max_active_changes(&self) -> usize {
            self.max_active_changes.load(Ordering::SeqCst)
        }
    }

    async fn handle_connection(
        mut stream: TcpStream,
        response: MockResponse,
        records: Arc<Mutex<Vec<String>>>,
        active_changes: Arc<AtomicUsize>,
        max_active_changes: Arc<AtomicUsize>,
    ) {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = stream.read(&mut chunk).await.unwrap_or(0);
            if read == 0 {
                return;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }

        let request = String::from_utf8_lossy(&buffer);
        let path = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or_default()
            .to_string();
        records.lock().unwrap().push(path.clone());

        let is_change = path == "/api/v1/changeIP/";
        if is_change {
            let active = active_changes.fetch_add(1, Ordering::SeqCst) + 1;
            max_active_changes.fetch_max(active, Ordering::SeqCst);
        }
        tokio::time::sleep(response.delay).await;

        if response.disconnect {
            if is_change {
                active_changes.fetch_sub(1, Ordering::SeqCst);
            }
            return;
        }

        let status = match response.status {
            200 => "200 OK",
            400 => "400 Bad Request",
            429 => "429 Too Many Requests",
            500 => "500 Internal Server Error",
            _ => "418 Unknown",
        };
        let wire = format!(
            concat!(
                "HTTP/1.1 {}\r\n",
                "content-type: application/json\r\n",
                "content-length: {}\r\n",
                "connection: close\r\n\r\n{}"
            ),
            status,
            response.body.len(),
            response.body
        );
        let _ = stream.write_all(wire.as_bytes()).await;
        if is_change {
            active_changes.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn response(status: u16, body: &'static str) -> MockResponse {
        MockResponse {
            status,
            body,
            delay: Duration::ZERO,
            disconnect: false,
        }
    }

    fn delayed_response(status: u16, body: &'static str) -> MockResponse {
        MockResponse {
            status,
            body,
            delay: Duration::from_millis(30),
            disconnect: false,
        }
    }

    fn disconnect() -> MockResponse {
        MockResponse {
            status: 200,
            body: "",
            delay: Duration::ZERO,
            disconnect: true,
        }
    }

    fn ip(ip: &'static str) -> MockResponse {
        response(200, ip)
    }

    fn accepted() -> MockResponse {
        response(
            200,
            r#"{"ok":true,"message":"accepted","uses_left":2,"next_allowed_at":1782732942}"#,
        )
    }

    fn server(id: &str, enabled: bool) -> ServerConfig {
        ServerConfig {
            id: id.to_string(),
            name: format!("Server {id}"),
            provider: ServerProvider::Boil,
            token: SecretToken::from_test_value(&test_credential()),
            fachost_seednet: None,
            tcscloud_seednet: None,
            pqs: None,
            enabled,
            address: None,
            country: None,
            flag: None,
            resolved_ip: None,
            timer: None,
        }
    }

    fn pqs_server(id: &str) -> ServerConfig {
        ServerConfig {
            id: id.to_string(),
            name: "PQS TW 动态Hinet 555".to_string(),
            provider: ServerProvider::Pqs,
            token: SecretToken::default(),
            fachost_seednet: None,
            tcscloud_seednet: None,
            pqs: Some(PqsConfig {
                token: SecretToken::from_test_value("pqs-hidden-token"),
                last_changeip_at: None,
                next_changeip_available_at: None,
                pending_old_ip: None,
                pending_attempts: None,
            }),
            enabled: true,
            address: None,
            country: Some("中国台湾".to_string()),
            flag: Some("🇹🇼".to_string()),
            resolved_ip: None,
            timer: None,
        }
    }

    fn config(servers: Vec<ServerConfig>) -> AppConfig {
        AppConfig {
            servers,
            global_timer: None,
            change_ip_cooldown: None,
            tg_token: None,
            tg_chat_id: None,
            tg_pair_code: None,
            tg_pair_expires_at: None,
            migration_notice: None,
            hooks: Default::default(),
        }
    }

    fn policy(attempts: usize) -> ReconnectPolicy {
        ReconnectPolicy {
            initial_delay: Duration::ZERO,
            poll_interval: Duration::ZERO,
            max_poll_attempts: attempts,
        }
    }

    fn pqs_policy() -> PqsReconnectPolicy {
        PqsReconnectPolicy {
            confirmation_delays: [Duration::ZERO; 3],
        }
    }

    fn pqs_change_count(mock: &MockServer) -> usize {
        mock.records()
            .iter()
            .filter(|path| path.starts_with("/ipch/"))
            .count()
    }

    fn test_credential() -> String {
        ["phase", "three", "credential"].join("-")
    }

    fn rate_limited_traditional(next_available_at: i64) -> MockResponse {
        response(
            400,
            Box::leak(
                format!(r#"{{"error":"頻率限制中，下次可用時間: {next_available_at}"}}"#)
                    .into_boxed_str(),
            ),
        )
    }

    #[test]
    fn rate_limit_parser_extracts_simplified_next_available_timestamp() {
        let error = BoilApiError::ApiRejected {
            status: Some(reqwest::StatusCode::BAD_REQUEST),
            message: "频率限制中，下次可用时间: 1785704991".to_string(),
        };

        assert_eq!(parse_rate_limit_next_available_at(&error), Some(1785704991));
    }

    #[test]
    fn rate_limit_parser_extracts_traditional_next_available_timestamp() {
        let error = BoilApiError::ApiRejected {
            status: Some(reqwest::StatusCode::BAD_REQUEST),
            message: "频率限制中，下次可用時間: 1785790838".to_string(),
        };

        assert_eq!(parse_rate_limit_next_available_at(&error), Some(1785790838));
    }

    #[test]
    fn rate_limit_parser_extracts_fully_traditional_next_available_timestamp() {
        let error = BoilApiError::ApiRejected {
            status: Some(reqwest::StatusCode::BAD_REQUEST),
            message: "頻率限制中，下次可用時間: 1785877240".to_string(),
        };

        assert_eq!(parse_rate_limit_next_available_at(&error), Some(1785877240));
    }

    #[test]
    fn ordinary_http_400_is_not_treated_as_rate_limit() {
        let error = BoilApiError::ApiRejected {
            status: Some(reqwest::StatusCode::BAD_REQUEST),
            message: "Bad Request: invalid token format 400".to_string(),
        };

        assert_eq!(parse_rate_limit_next_available_at(&error), None);
    }

    #[test]
    fn rate_limit_without_unix_timestamp_is_not_treated_as_cooldown() {
        let error = BoilApiError::ApiRejected {
            status: Some(reqwest::StatusCode::BAD_REQUEST),
            message: "频率限制中，请稍后重试，错误码 400".to_string(),
        };

        assert_eq!(parse_rate_limit_next_available_at(&error), None);
    }

    #[test]
    fn cooldown_state_only_increases_when_api_proves_it_is_too_short() {
        let mut state = ChangeIpCooldownState {
            cooldown: Some(Duration::from_secs(30)),
            last_changeip_at: Some(100),
            next_changeip_available_at: None,
        };

        state.record_rate_limit(130, 123);
        assert_eq!(state.cooldown, Some(Duration::from_secs(30)));

        state.record_rate_limit(130, 163);
        assert_eq!(state.cooldown, Some(Duration::from_secs(63)));
        assert_eq!(state.next_changeip_available_at, Some(163));
    }

    fn rate_limited_english(next_available_at: i64) -> MockResponse {
        response(
            400,
            Box::leak(
                format!(r#"{{"error":"Rate limited; next available time: {next_available_at}"}}"#)
                    .into_boxed_str(),
            ),
        )
    }

    const TEST_BACKOFF: [Duration; 3] = [
        Duration::from_secs(30),
        Duration::from_secs(60),
        Duration::from_secs(120),
    ];

    #[test]
    fn rate_limit_parser_extracts_english_next_available_timestamp() {
        let error = BoilApiError::ApiRejected {
            status: Some(reqwest::StatusCode::BAD_REQUEST),
            message: "Rate limited; next available time: 1796673602".to_string(),
        };

        assert!(is_rate_limit_error(&error));
        assert_eq!(parse_rate_limit_next_available_at(&error), Some(1796673602));
    }

    #[test]
    fn http_429_is_rate_limit_without_timestamp() {
        let error = BoilApiError::HttpStatus {
            status: reqwest::StatusCode::TOO_MANY_REQUESTS,
        };

        assert!(is_rate_limit_error(&error));
        assert_eq!(parse_rate_limit_next_available_at(&error), None);
        assert!(!is_rate_limit_error(&BoilApiError::ApiRejected {
            status: Some(reqwest::StatusCode::BAD_REQUEST),
            message: "Bad Request: invalid token format 400".to_string(),
        }));
    }

    #[test]
    fn future_api_next_available_time_is_trusted() {
        let state = ChangeIpCooldownState::default();

        let hit = rate_limit_cooldown_hit(&state, 1000, Some(1040), 1, &TEST_BACKOFF);

        assert_eq!(hit.available_at, 1043);
        assert_eq!(hit.remaining, Duration::from_secs(43));
    }

    #[test]
    fn past_api_next_available_time_waits_for_learned_cooldown() {
        // 2026-12-08: first change at 04:00:02, next server rejected at 04:00:10 with
        // "next available time" = 04:00:02.
        let state = ChangeIpCooldownState {
            cooldown: Some(Duration::from_secs(46)),
            last_changeip_at: Some(1796673602),
            next_changeip_available_at: Some(1796673604),
        };

        let hit = rate_limit_cooldown_hit(&state, 1796673610, Some(1796673602), 1, &TEST_BACKOFF);

        assert_eq!(hit.available_at, 1796673648);
        assert_eq!(hit.remaining, Duration::from_secs(38));
    }

    #[test]
    fn past_api_next_available_time_backs_off_once_learned_cooldown_is_over() {
        let state = ChangeIpCooldownState {
            cooldown: Some(Duration::from_secs(46)),
            last_changeip_at: Some(1000),
            next_changeip_available_at: Some(1046),
        };

        let first = rate_limit_cooldown_hit(&state, 1050, Some(1000), 1, &TEST_BACKOFF);
        let second = rate_limit_cooldown_hit(&state, 1050, Some(1000), 2, &TEST_BACKOFF);
        let beyond = rate_limit_cooldown_hit(&state, 1050, None, 9, &TEST_BACKOFF);

        assert_eq!(first.available_at, 1080);
        assert_eq!(second.available_at, 1110);
        assert_eq!(beyond.available_at, 1170);
    }

    #[test]
    fn stale_rate_limit_raises_learned_cooldown() {
        let mut state = ChangeIpCooldownState {
            cooldown: Some(Duration::from_secs(46)),
            last_changeip_at: Some(1000),
            next_changeip_available_at: Some(1046),
        };

        let hit = rate_limit_cooldown_hit(&state, 1050, Some(1000), 1, &TEST_BACKOFF);
        state.record_rate_limit(1050, hit.available_at);

        assert_eq!(state.cooldown, Some(Duration::from_secs(80)));
        assert_eq!(state.next_changeip_available_at, Some(1080));
    }

    #[test]
    fn successful_change_with_past_next_allowed_at_keeps_learned_cooldown() {
        let mut state = ChangeIpCooldownState {
            cooldown: Some(Duration::from_secs(46)),
            last_changeip_at: None,
            next_changeip_available_at: None,
        };

        state.record_success(1796673602, Some(1796673601));

        assert_eq!(state.cooldown, Some(Duration::from_secs(46)));
        assert_eq!(state.next_changeip_available_at, Some(1796673648));
        assert_eq!(
            state.cooldown_hit_at(1796673610).unwrap().remaining,
            Duration::from_secs(38)
        );
    }

    #[test]
    fn successful_change_sets_next_available_when_cooldown_is_known() {
        let mut state = ChangeIpCooldownState {
            cooldown: Some(Duration::from_secs(60)),
            last_changeip_at: None,
            next_changeip_available_at: None,
        };

        state.record_success(1000, None);

        assert_eq!(state.last_changeip_at, Some(1000));
        assert_eq!(state.next_changeip_available_at, Some(1060));
    }

    #[test]
    fn successful_change_learns_cooldown_from_next_allowed_at() {
        let mut state = ChangeIpCooldownState::default();

        state.record_success(1785877206, Some(1785877240));

        assert_eq!(state.last_changeip_at, Some(1785877206));
        assert_eq!(state.cooldown, Some(Duration::from_secs(37)));
        assert_eq!(state.next_changeip_available_at, Some(1785877243));
        let hit = state.cooldown_hit_at(1785877207).unwrap();
        assert_eq!(hit.remaining, Duration::from_secs(36));
        assert_eq!(hit.available_at, 1785877243);
    }

    #[test]
    fn unconfirmed_change_still_keeps_successful_submission_cooldown() {
        let mut state = ChangeIpCooldownState::default();

        state.record_success(1785877206, Some(1785877240));

        assert_eq!(
            state.cooldown_hit_at(1785877207).unwrap().available_at,
            1785877243
        );
    }

    #[test]
    fn known_cooldown_can_be_reported_without_requesting_api() {
        let state = ChangeIpCooldownState {
            cooldown: Some(Duration::from_secs(60)),
            last_changeip_at: Some(1000),
            next_changeip_available_at: Some(1060),
        };

        let hit = state.cooldown_hit_at(1001).unwrap();

        assert_eq!(hit.remaining, Duration::from_secs(59));
        assert_eq!(
            manual_cooldown_message(hit.remaining),
            "⏳ 换 IP 频率限制中\n\n预计 59 秒后可再次换 IP"
        );
    }

    #[tokio::test]
    async fn pqs_submits_once_and_confirms_with_three_read_only_queries() {
        let mock = MockServer::start(vec![
            ip("36.232.26.187"),
            response(200, "Success"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            ip("36.232.26.188"),
        ])
        .await;
        let clients = ProviderClients::with_pqs_api_base_url(&mock.base_url).unwrap();
        let server = pqs_server("pqs-success");

        let result = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            None,
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert_eq!(result.old_ip, Some("36.232.26.187".parse().unwrap()));
        assert_eq!(result.new_ip, Some("36.232.26.188".parse().unwrap()));
        assert_eq!(result.poll_attempts, 3);
        assert_eq!(result.dial_attempts, 1);
        assert_eq!(pqs_change_count(&mock), 1);
        assert_eq!(mock.records().len(), 5);
    }

    #[tokio::test]
    async fn pqs_unconfirmed_first_attempt_is_cooled_down_without_immediate_redial() {
        let mock = MockServer::start(vec![
            ip("36.232.26.187"),
            response(200, "Success"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
        ])
        .await;
        let clients = ProviderClients::with_pqs_api_base_url(&mock.base_url).unwrap();
        let server = pqs_server("pqs-cooldown");

        let first = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            None,
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;
        let second = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            Some("36.232.26.187".parse().unwrap()),
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;

        assert_eq!(first.status, ReconnectStatus::ChangeAcceptedButUnconfirmed);
        assert_eq!(first.poll_attempts, 3);
        assert_eq!(second.status, ReconnectStatus::RateLimited);
        assert_eq!(pqs_change_count(&mock), 1);
        assert_eq!(mock.records().len(), 5);
        assert!(second.next_allowed_at.is_some());
    }

    #[tokio::test]
    async fn pqs_late_change_is_detected_before_delayed_second_attempt() {
        let mock = MockServer::start(vec![
            ip("36.232.26.187"),
            response(200, "Success"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            ip("36.232.26.188"),
        ])
        .await;
        let clients = ProviderClients::with_pqs_api_base_url(&mock.base_url).unwrap();
        let server = pqs_server("pqs-late-success");

        let first = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            None,
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;
        {
            let mut states = pqs_reconnect_states()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            states
                .get_mut(&server.id)
                .unwrap()
                .state
                .next_changeip_available_at = Some(unix_now().saturating_sub(1));
        }
        let second = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            None,
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;

        assert_eq!(first.status, ReconnectStatus::ChangeAcceptedButUnconfirmed);
        assert_eq!(second.status, ReconnectStatus::Success);
        assert_eq!(second.dial_attempts, 0);
        assert_eq!(second.old_ip, Some("36.232.26.187".parse().unwrap()));
        assert_eq!(second.new_ip, Some("36.232.26.188".parse().unwrap()));
        assert_eq!(pqs_change_count(&mock), 1);
        assert_eq!(mock.records().len(), 6);
    }

    #[tokio::test]
    async fn pqs_second_attempt_waits_for_cooldown_and_then_stops() {
        let mock = MockServer::start(vec![
            ip("36.232.26.187"),
            response(200, "Success"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            response(200, "Success"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
            ip("36.232.26.187"),
        ])
        .await;
        let clients = ProviderClients::with_pqs_api_base_url(&mock.base_url).unwrap();
        let server = pqs_server("pqs-second-attempt");

        let first = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            None,
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;
        {
            let mut states = pqs_reconnect_states()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            states
                .get_mut(&server.id)
                .unwrap()
                .state
                .next_changeip_available_at = Some(unix_now().saturating_sub(1));
        }
        let second = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            None,
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;

        assert_eq!(first.status, ReconnectStatus::ChangeAcceptedButUnconfirmed);
        assert_eq!(second.status, ReconnectStatus::ProviderFailed);
        assert_eq!(second.dial_attempts, 1);
        assert_eq!(pqs_change_count(&mock), 2);
        assert_eq!(mock.records().len(), 10);
    }

    #[tokio::test]
    async fn pqs_ambiguous_change_response_is_polled_without_repeat_submission() {
        let mock =
            MockServer::start(vec![ip("36.232.26.187"), disconnect(), ip("36.232.26.188")]).await;
        let clients = ProviderClients::with_pqs_api_base_url(&mock.base_url).unwrap();
        let server = pqs_server("pqs-ambiguous");

        let result = reconnect_pqs_one_with_current_ip_progress_cooldown_notify(
            &clients,
            &server,
            None,
            ChangeIpCooldownMode::FailFast,
            &pqs_policy(),
            |_| async {},
            |_| async {},
        )
        .await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert_eq!(pqs_change_count(&mock), 1);
        assert_eq!(mock.records().len(), 3);
        assert!(!format!("{result:?}").contains("pqs-hidden-token"));
    }

    #[tokio::test]
    async fn reconnect_succeeds_with_one_change_request() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("success", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert!(result.changed);
        assert_eq!(result.poll_attempts, 1);
        assert_eq!(result.uses_left, Some(2));
        assert_eq!(result.message.as_deref(), Some(SUCCESS_MESSAGE));
        assert_eq!(mock.change_count(), 1);
    }

    #[tokio::test]
    async fn reconnect_polls_without_repeating_change() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("poll", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert_eq!(result.poll_attempts, 3);
        assert_eq!(mock.change_count(), 1);
    }

    #[tokio::test]
    async fn unchanged_ip_is_unconfirmed_without_second_change() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("unchanged", true), &policy(2)).await;

        assert_eq!(result.status, ReconnectStatus::ChangeAcceptedButUnconfirmed);
        assert_eq!(result.poll_attempts, 2);
        assert_eq!(mock.change_count(), 1);
    }

    #[tokio::test]
    async fn transient_http_400_then_new_ip_succeeds_without_second_change() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            response(400, r#"{"error":"temporary backend error"}"#),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("http-400", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert!(result.changed);
        assert_eq!(result.poll_attempts, 2);
        assert_eq!(mock.change_count(), 1);
    }

    #[tokio::test]
    async fn three_http_400_responses_are_unconfirmed_without_second_change() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            response(400, r#"{"error":"temporary backend error"}"#),
            response(400, r#"{"error":"temporary backend error"}"#),
            response(400, r#"{"error":"temporary backend error"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("http-400", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::ChangeAcceptedButUnconfirmed);
        assert_eq!(result.poll_attempts, 3);
        assert_eq!(mock.change_count(), 1);
        assert_eq!(mock.request_count(), 5);
        assert_eq!(result.message.as_deref(), Some(UNCONFIRMED_MESSAGE));
    }

    #[tokio::test]
    async fn preflight_failure_never_calls_change() {
        let mock = MockServer::start(vec![response(500, "server unavailable")]).await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("preflight", true), &policy(1)).await;

        assert_eq!(result.status, ReconnectStatus::PreflightFailed);
        assert_eq!(mock.change_count(), 0);
    }

    #[tokio::test]
    async fn rejected_change_is_not_retried_or_polled() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            response(400, r#"{"error":"quota exhausted"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("rejected", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::ApiRejected);
        assert_eq!(result.poll_attempts, 0);
        assert_eq!(mock.change_count(), 1);
        assert_eq!(mock.records().len(), 2);
        assert!(result
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("quota exhausted"));
    }

    #[tokio::test]
    async fn background_change_waits_and_retries_current_server_after_rate_limit() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            rate_limited_traditional(unix_now().saturating_sub(2)),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();
        let cooldown_events = Arc::new(Mutex::new(Vec::new()));

        let result = reconnect_one_with_current_ip_progress_cooldown_notify(
            &client,
            &server("rate-limit", true),
            &policy(3),
            None,
            ChangeIpCooldownMode::Wait,
            |_| async {},
            |cooldown| {
                let cooldown_events = Arc::clone(&cooldown_events);
                let change_count_before_wait = mock.change_count();
                async move {
                    cooldown_events
                        .lock()
                        .unwrap()
                        .push((cooldown.remaining, change_count_before_wait));
                }
            },
        )
        .await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert_eq!(mock.change_count(), 2);
        let cooldown_events = cooldown_events.lock().unwrap();
        assert_eq!(cooldown_events.len(), 1);
        assert!(cooldown_events[0].0 > Duration::ZERO);
        assert_eq!(cooldown_events[0].1, 1);
        assert_eq!(
            mock.records(),
            vec![
                "/api/v1/getIP",
                "/api/v1/changeIP/",
                "/api/v1/changeIP/",
                "/api/v1/getIP",
            ]
        );
    }

    #[tokio::test]
    async fn background_change_retries_after_english_rate_limit_with_past_timestamp() {
        let past = unix_now().saturating_sub(60);
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            rate_limited_english(past),
            rate_limited_english(past),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one_with_current_ip_progress_cooldown_notify(
            &client,
            &server("english-rate-limit", true),
            &policy(3),
            None,
            ChangeIpCooldownMode::Wait,
            |_| async {},
            |_| async {},
        )
        .await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert_eq!(mock.change_count(), 3);
    }

    #[tokio::test]
    async fn background_change_stops_after_repeated_rate_limits() {
        let past = unix_now().saturating_sub(60);
        let mut responses = vec![ip(r#"{"ok":true,"ip":"42.1.1.1"}"#)];
        responses.extend((0..=STALE_RATE_LIMIT_BACKOFF.len()).map(|_| rate_limited_english(past)));
        let mock = MockServer::start(responses).await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one_with_current_ip_progress_cooldown_notify(
            &client,
            &server("rate-limit-exhausted", true),
            &policy(3),
            None,
            ChangeIpCooldownMode::Wait,
            |_| async {},
            |_| async {},
        )
        .await;

        assert_eq!(result.status, ReconnectStatus::RateLimited);
        assert_eq!(result.poll_attempts, 0);
        assert_eq!(mock.change_count(), STALE_RATE_LIMIT_BACKOFF.len() + 1);
    }

    #[tokio::test]
    async fn http_429_change_is_rate_limited_not_unconfirmed() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            response(429, "Too Many Requests"),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("http-429", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::RateLimited);
        assert_eq!(mock.change_count(), 1);
        assert_eq!(mock.records().len(), 2);
    }

    #[tokio::test]
    async fn uncertain_change_response_polls_and_can_confirm_success() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            disconnect(),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("uncertain-change", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert!(result.changed);
        assert_eq!(
            result.old_ip.map(|ip| ip.to_string()).as_deref(),
            Some("42.1.1.1")
        );
        assert_eq!(
            result.new_ip.map(|ip| ip.to_string()).as_deref(),
            Some("42.1.1.2")
        );
        assert_eq!(result.poll_attempts, 1);
        assert_eq!(mock.change_count(), 1);
        assert_eq!(mock.request_count(), 3);
    }

    #[tokio::test]
    async fn provided_current_ip_skips_duplicate_preflight_get_ip() {
        let mock = MockServer::start(vec![accepted(), ip(r#"{"ok":true,"ip":"42.1.1.2"}"#)]).await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one_with_current_ip(
            &client,
            &server("prefetched", true),
            &policy(3),
            Some("42.1.1.1".parse().unwrap()),
        )
        .await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert_eq!(
            mock.records(),
            vec!["/api/v1/changeIP/".to_string(), "/api/v1/getIP".to_string()]
        );
    }

    #[tokio::test]
    async fn accepted_change_with_invalid_poll_is_unconfirmed() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            response(200, "not-json"),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("unconfirmed", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::ChangeAcceptedButUnconfirmed);
        assert_eq!(result.poll_attempts, 3);
        assert_eq!(mock.change_count(), 1);
    }

    #[tokio::test]
    async fn accepted_change_with_network_failure_is_unconfirmed() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            disconnect(),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("network", true), &policy(3)).await;

        assert_eq!(result.status, ReconnectStatus::ChangeAcceptedButUnconfirmed);
        assert_eq!(result.poll_attempts, 3);
        assert_eq!(mock.change_count(), 1);
    }

    #[tokio::test]
    async fn invalid_preflight_ip_has_explicit_status_and_no_change() {
        let mock = MockServer::start(vec![ip(r#"{"ok":true,"ip":"invalid"}"#)]).await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("invalid", true), &policy(1)).await;

        assert_eq!(result.status, ReconnectStatus::InvalidResponse);
        assert_eq!(mock.change_count(), 0);
        assert!(!format!("{result:?}").contains(&test_credential()));
    }

    #[tokio::test]
    async fn disabled_server_makes_no_http_request() {
        let mock = MockServer::start(Vec::new()).await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("disabled", false), &policy(1)).await;

        assert_eq!(result.status, ReconnectStatus::Disabled);
        assert_eq!(mock.request_count(), 0);
    }

    #[tokio::test]
    async fn unspecified_multiple_servers_fail_before_http() {
        let mock = MockServer::start(Vec::new()).await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();
        let config = config(vec![server("a", true), server("b", true)]);

        let error = reconnect_selected(&client, &config, ServerSelection::Unspecified, &policy(1))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("必须明确指定"));
        assert_eq!(mock.request_count(), 0);
    }

    #[tokio::test]
    async fn all_with_no_enabled_servers_fails_before_http() {
        let mock = MockServer::start(Vec::new()).await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();
        let config = config(vec![
            server("disabled-a", false),
            server("disabled-b", false),
        ]);

        let error = reconnect_selected(&client, &config, ServerSelection::All, &policy(1))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("没有已启用"));
        assert_eq!(mock.request_count(), 0);
    }

    #[tokio::test]
    async fn all_runs_in_configuration_order() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
            ip(r#"{"ok":true,"ip":"42.2.2.1"}"#),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.2.2.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();
        let config = config(vec![
            server("a", true),
            server("ignored", false),
            server("b", true),
        ]);

        let batch = reconnect_selected(&client, &config, ServerSelection::All, &policy(1))
            .await
            .unwrap();

        assert_eq!(
            batch
                .results
                .iter()
                .map(|result| result.server_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert_eq!(batch.success_count(), 2);
        assert_eq!(
            mock.records(),
            vec![
                "/api/v1/getIP",
                "/api/v1/changeIP/",
                "/api/v1/getIP",
                "/api/v1/getIP",
                "/api/v1/changeIP/",
                "/api/v1/getIP",
            ]
        );
    }

    #[tokio::test]
    async fn batch_continues_after_partial_failure() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
            ip(r#"{"ok":true,"ip":"42.2.2.1"}"#),
            response(400, r#"{"error":"denied"}"#),
            ip(r#"{"ok":true,"ip":"42.3.3.1"}"#),
            accepted(),
            ip(r#"{"ok":true,"ip":"42.3.3.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();
        let config = config(vec![
            server("a", true),
            server("b", true),
            server("c", true),
        ]);

        let batch = reconnect_selected(&client, &config, ServerSelection::All, &policy(1))
            .await
            .unwrap();

        assert_eq!(batch.results.len(), 3);
        assert_eq!(batch.results[0].status, ReconnectStatus::Success);
        assert_eq!(batch.results[1].status, ReconnectStatus::ApiRejected);
        assert_eq!(batch.results[2].status, ReconnectStatus::Success);
        assert_eq!(batch.success_count(), 2);
        assert_eq!(batch.failure_count(), 1);
    }

    #[tokio::test]
    async fn same_server_reconnects_do_not_overlap_change_requests() {
        let mut delayed = accepted();
        delayed.delay = Duration::from_millis(30);
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            delayed,
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
            delayed_response(200, r#"{"ok":true,"message":"accepted"}"#),
            ip(r#"{"ok":true,"ip":"42.1.1.3"}"#),
        ])
        .await;
        let client = Arc::new(BoilClient::with_api_base_url(&mock.base_url).unwrap());
        let server = Arc::new(server("concurrency", true));
        let policy = Arc::new(policy(1));

        let first = tokio::spawn({
            let client = Arc::clone(&client);
            let server = Arc::clone(&server);
            let policy = Arc::clone(&policy);
            async move { reconnect_one(&client, &server, &policy).await }
        });
        let second = tokio::spawn({
            let client = Arc::clone(&client);
            let server = Arc::clone(&server);
            let policy = Arc::clone(&policy);
            async move { reconnect_one(&client, &server, &policy).await }
        });

        let (first, second) = tokio::join!(first, second);
        assert_eq!(first.unwrap().status, ReconnectStatus::Success);
        assert_eq!(second.unwrap().status, ReconnectStatus::Success);
        assert_eq!(mock.change_count(), 2);
        assert_eq!(mock.max_active_changes(), 1);
    }

    #[tokio::test]
    async fn change_ip_lock_prevents_overlap_across_different_tasks() {
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));

        let first = {
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            tokio::spawn(async move {
                with_change_ip_lock(async {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                })
                .await;
            })
        };
        let second = {
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            tokio::spawn(async move {
                with_change_ip_lock(async {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(current, Ordering::SeqCst);
                    active.fetch_sub(1, Ordering::SeqCst);
                })
                .await;
            })
        };

        first.await.unwrap();
        second.await.unwrap();

        assert_eq!(max_active.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn result_and_messages_do_not_expose_token() {
        let leaked: &'static str =
            Box::leak(format!(r#"{{"error":"{} denied"}}"#, test_credential()).into_boxed_str());
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            response(400, leaked),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("redacted", true), &policy(1)).await;
        let rendered = format!(
            "{result:?} {}",
            result.message.as_deref().unwrap_or_default()
        );

        assert!(!rendered.contains(&test_credential()));
        assert!(rendered.contains("<redacted>"));
    }

    #[tokio::test]
    async fn negative_next_allowed_timestamp_is_discarded() {
        let mock = MockServer::start(vec![
            ip(r#"{"ok":true,"ip":"42.1.1.1"}"#),
            response(
                200,
                r#"{"ok":true,"message":"accepted","next_allowed_at":-1}"#,
            ),
            ip(r#"{"ok":true,"ip":"42.1.1.2"}"#),
        ])
        .await;
        let client = BoilClient::with_api_base_url(&mock.base_url).unwrap();

        let result = reconnect_one(&client, &server("timestamp", true), &policy(1)).await;

        assert_eq!(result.status, ReconnectStatus::Success);
        assert_eq!(result.next_allowed_at, None);
    }

    #[test]
    fn fachost_provider_confirmation_is_unconfirmed_instead_of_failed() {
        let base = FacHostReconnectOutcome {
            old_ip: "8.8.8.8".parse().unwrap(),
            new_ip: None,
            changed: false,
            provider_confirmed_success: false,
            change_requested: true,
            ip_unchanged: false,
            dial_attempts: 1,
            poll_attempts: 30,
            provider_dial_count: None,
            follow_up: None,
            message: String::new(),
        };
        let status = |patch: fn(&mut FacHostReconnectOutcome)| {
            let mut outcome = base.clone();
            patch(&mut outcome);
            fachost_reconnect_status(&outcome)
        };
        assert_eq!(
            status(|o| o.provider_confirmed_success = true),
            ReconnectStatus::ChangeAcceptedButUnconfirmed
        );
        // Redial sent, outcome unknown (never reachable) = unconfirmed, not failed.
        assert_eq!(
            status(|_| {}),
            ReconnectStatus::ChangeAcceptedButUnconfirmed
        );
        // Pending follow-up (late check or second redial) = unconfirmed for now.
        assert_eq!(
            status(|o| {
                o.ip_unchanged = true;
                o.follow_up = Some(crate::fachost::FacHostFollowUpKind::Redial);
            }),
            ReconnectStatus::ChangeAcceptedButUnconfirmed
        );
        // Confirmed still on the old IP after all rounds = failed.
        assert_eq!(
            status(|o| {
                o.ip_unchanged = true;
                o.dial_attempts = 2;
            }),
            ReconnectStatus::ProviderFailed
        );
        // Redial could not be started = failed.
        assert_eq!(
            status(|o| o.change_requested = false),
            ReconnectStatus::ProviderFailed
        );
        assert_eq!(status(|o| o.changed = true), ReconnectStatus::Success);
    }

    #[test]
    fn newer_fachost_change_supersedes_pending_follow_up() {
        let first = next_fachost_generation("fachost-gen-test");
        assert!(fachost_generation_is_current("fachost-gen-test", first));
        let second = next_fachost_generation("fachost-gen-test");
        assert!(!fachost_generation_is_current("fachost-gen-test", first));
        assert!(fachost_generation_is_current("fachost-gen-test", second));
        assert!(!fachost_generation_is_current("other-server", second));
    }

    fn tcscloud_outcome(
        changed: bool,
        change_requested: bool,
        ip_unchanged: bool,
    ) -> crate::tcscloud::TcscloudReconnectOutcome {
        crate::tcscloud::TcscloudReconnectOutcome {
            old_ip: "175.182.177.190".parse().unwrap(),
            new_ip: None,
            changed,
            change_requested,
            ip_unchanged,
            dial_attempts: 1,
            poll_attempts: 1,
            message: String::new(),
        }
    }

    #[test]
    fn tcscloud_status_distinguishes_unconfirmed_from_failed() {
        assert_eq!(
            tcscloud_reconnect_status(&tcscloud_outcome(true, true, false)),
            ReconnectStatus::Success
        );
        assert_eq!(
            tcscloud_reconnect_status(&tcscloud_outcome(false, true, false)),
            ReconnectStatus::ChangeAcceptedButUnconfirmed
        );
        assert_eq!(
            tcscloud_reconnect_status(&tcscloud_outcome(false, true, true)),
            ReconnectStatus::ProviderFailed
        );
        assert_eq!(
            tcscloud_reconnect_status(&tcscloud_outcome(false, false, false)),
            ReconnectStatus::ProviderFailed
        );
    }

    #[tokio::test]
    async fn tcscloud_disabled_or_unconfigured_server_never_reaches_ssh() {
        let clients = ProviderClients::new().unwrap();
        let mut server = server("tcs-seednet-1", true);
        server.name = "Tcscloud Seednet".to_string();
        server.token = SecretToken::default();
        server.provider = ServerProvider::TcscloudSeednet;
        server.enabled = false;
        let result = reconnect_provider_one_with_current_ip_and_progress(
            &clients,
            &server,
            &ReconnectPolicy::default(),
            Some("175.182.177.190".parse().unwrap()),
            |_| async {},
        )
        .await;
        assert_eq!(result.status, ReconnectStatus::Disabled);

        server.enabled = true;
        let result = reconnect_provider_one_with_current_ip_and_progress(
            &clients,
            &server,
            &ReconnectPolicy::default(),
            Some("175.182.177.190".parse().unwrap()),
            |_| async {},
        )
        .await;
        assert_eq!(result.status, ReconnectStatus::InvalidResponse);
        assert_eq!(result.dial_attempts, 0);
    }
}
