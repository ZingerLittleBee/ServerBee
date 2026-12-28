use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serverbee_common::constants::VERSION;
use serverbee_common::tailscale_types::{
    TailscalePeerInfo, TailscaleStatusReport, is_cgnat_ipv4, is_tailscale_ipv6,
};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::config::AgentConfig;
use crate::register;
use crate::run_token_store;
use crate::tailscale::{SystemTailscaleProbe, TailscaleProbe};

const SAS_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PENDING_KNOCK_MARKER_FILE: &str = ".tailscale-knock-pending";
const TAILSCALE_READY_RETRY_DELAY: Duration = Duration::from_secs(5);
const DISCOVERY_RETRY_DELAY: Duration = Duration::from_secs(10);
const EXPLICIT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const AUTO_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const KNOCK_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const WAIT_LONG_POLL_TIMEOUT_SECS: u64 = 25;
const WAIT_HTTP_TIMEOUT: Duration = Duration::from_secs(40);
const MAX_P2_PEERS: usize = 32;
const MAX_PROBE_CONCURRENCY: usize = 8;
const DEFAULT_RATE_LIMIT_DELAY: Duration = Duration::from_secs(15);
const MAX_RATE_LIMIT_DELAY: Duration = Duration::from_secs(60);
const TRANSIENT_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_CONSECUTIVE_KNOCK_FAILURES: u32 = 3;
const MAX_CONSECUTIVE_WAIT_FAILURES: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WellKnownServerBeeResponse {
    pub service: String,
    pub version: String,
    pub discovery_enabled: bool,
    pub server_url: String,
    pub knock_url: String,
}

#[derive(Debug, Clone, Serialize)]
struct TailscaleKnockRequest<'a> {
    proposed_run_token: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
struct ApiEnvelope<T> {
    data: T,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TailscaleKnockResponse {
    pub knock_id: String,
    pub knock_secret: String,
    pub sas_code: String,
    pub verified_ip: String,
    pub expires_at: String,
    pub poll_interval_secs: u64,
    #[serde(default)]
    pub already_approved: bool,
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub server_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TailscaleKnockWaitResponse {
    pub status: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub server_id: Option<String>,
    #[serde(default)]
    pub server_url: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub server_url: String,
    pub knock_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryOutcome {
    Approved { server_id: String },
}

#[derive(Debug)]
pub enum TailscaleDiscoverError {
    Rejected(Option<String>),
    Persistence(String),
    HttpClient(String),
}

impl std::fmt::Display for TailscaleDiscoverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(Some(reason)) => {
                write!(f, "tailscale discovery request was rejected: {reason}")
            }
            Self::Rejected(None) => write!(f, "tailscale discovery request was rejected"),
            Self::Persistence(message) => write!(f, "persistence failed: {message}"),
            Self::HttpClient(message) => write!(f, "http client initialization failed: {message}"),
        }
    }
}

impl std::error::Error for TailscaleDiscoverError {}

pub fn derive_tailscale_sas(tailscale_ip: &str, proposed_run_token: &str) -> String {
    let ip = tailscale_ip
        .trim()
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(b"serverbee-tailscale-sas-v1:");
    hasher.update(ip.as_bytes());
    hasher.update(b":");
    hasher.update(proposed_run_token.as_bytes());
    let digest = hasher.finalize();

    let bits = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    let mut chars = [0u8; 6];
    for (i, slot) in chars.iter_mut().enumerate() {
        let shift = 27 - (i * 5);
        let idx = ((bits >> shift) & 0x1f) as usize;
        *slot = SAS_ALPHABET[idx];
    }
    format!(
        "{}{}{}-{}{}{}",
        chars[0] as char,
        chars[1] as char,
        chars[2] as char,
        chars[3] as char,
        chars[4] as char,
        chars[5] as char,
    )
}

fn strip_cidr(raw: &str) -> &str {
    raw.trim().split('/').next().unwrap_or("").trim()
}

pub(crate) fn select_canonical_tailscale_ip(ips: &[String]) -> Option<String> {
    for raw in ips {
        let candidate = strip_cidr(raw);
        if let Ok(v4) = candidate.parse::<Ipv4Addr>()
            && is_cgnat_ipv4(v4)
        {
            return Some(v4.to_string());
        }
    }
    for raw in ips {
        let candidate = strip_cidr(raw);
        if let Ok(v6) = candidate.parse::<Ipv6Addr>()
            && is_tailscale_ipv6(v6)
        {
            return Some(v6.to_string());
        }
    }
    None
}

fn normalize_http_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        trimmed.to_string()
    }
}

fn marker_candidate_paths(state_dir: &str, config_path: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let trimmed = state_dir.trim();
    if !trimmed.is_empty() {
        paths.push(PathBuf::from(trimmed).join(PENDING_KNOCK_MARKER_FILE));
    }
    let config_dir = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let fallback = config_dir.join(PENDING_KNOCK_MARKER_FILE);
    if !paths.contains(&fallback) {
        paths.push(fallback);
    }
    paths
}

pub fn has_pending_knock_marker(config: &AgentConfig) -> bool {
    has_pending_knock_marker_at(
        &config.capabilities.state_dir,
        Path::new(AgentConfig::config_path_for_persistence()),
    )
}

fn has_pending_knock_marker_at(state_dir: &str, config_path: &Path) -> bool {
    marker_candidate_paths(state_dir, config_path)
        .into_iter()
        .any(|path| path.exists())
}

fn write_pending_knock_marker_at(state_dir: &str, config_path: &Path) -> anyhow::Result<PathBuf> {
    let mut last_err = None;
    for path in marker_candidate_paths(state_dir, config_path) {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(err) = fs::create_dir_all(parent)
        {
            last_err = Some(err.into());
            continue;
        }
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                if let Err(err) = file.write_all(b"pending\n").and_then(|_| file.sync_all()) {
                    last_err = Some(err.into());
                    continue;
                }
                return Ok(path);
            }
            Err(err) => {
                last_err = Some(err.into());
            }
        }
    }
    Err(last_err
        .unwrap_or_else(|| anyhow::anyhow!("no writable directory for pending knock marker")))
}

fn clear_pending_knock_marker_at(state_dir: &str, config_path: &Path) {
    for path in marker_candidate_paths(state_dir, config_path) {
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "Failed to remove pending Tailscale knock marker"
            );
        }
    }
}

fn is_serverbee_named_peer(peer: &TailscalePeerInfo) -> bool {
    let matches_label = |label: &str| {
        let lower = label.trim().to_ascii_lowercase();
        lower == "serverbee" || lower == "serverbee-server" || lower.starts_with("serverbee-")
    };
    if matches_label(&peer.host_name) {
        return true;
    }
    if let Some(dns) = peer.dns_name.as_deref()
        && let Some(first_label) = dns.trim().trim_end_matches('.').split('.').next()
        && matches_label(first_label)
    {
        return true;
    }
    false
}

fn is_p2_eligible_os(os: Option<&str>) -> bool {
    match os.map(str::trim).filter(|s| !s.is_empty()) {
        None => true,
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            lower == "linux" || lower == "macos"
        }
    }
}

fn partition_discovery_peers(
    peers: &[TailscalePeerInfo],
) -> (
    Vec<TailscalePeerInfo>,
    Vec<TailscalePeerInfo>,
    Vec<TailscalePeerInfo>,
) {
    let mut p0 = Vec::new();
    let mut p1 = Vec::new();
    let mut p2 = Vec::new();

    for peer in peers.iter().filter(|peer| peer.online) {
        if peer
            .tags
            .iter()
            .any(|tag| tag.trim().eq_ignore_ascii_case("tag:serverbee-server"))
        {
            p0.push(peer.clone());
        } else if is_serverbee_named_peer(peer) {
            p1.push(peer.clone());
        } else if is_p2_eligible_os(peer.os.as_deref()) && p2.len() < MAX_P2_PEERS {
            p2.push(peer.clone());
        }
    }

    (p0, p1, p2)
}

fn peer_candidate_urls(peer: &TailscalePeerInfo) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(dns) = peer
        .dns_name
        .as_deref()
        .map(|s| s.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
    {
        urls.push(format!("https://{dns}"));
        urls.push(format!("http://{dns}:9527"));
    }
    if let Some(ipv4) = peer.tailscale_ips.iter().find_map(|raw| {
        let candidate = strip_cidr(raw);
        let addr = candidate.parse::<Ipv4Addr>().ok()?;
        is_cgnat_ipv4(addr).then(|| addr.to_string())
    }) {
        urls.push(format!("http://{ipv4}:9527"));
        urls.push(format!("http://{ipv4}:9528"));
    }
    urls
}

fn url_host_matches_peer(parsed: &reqwest::Url, peer: &TailscalePeerInfo) -> bool {
    match parsed.host() {
        Some(url::Host::Ipv4(v4)) => peer.tailscale_ips.iter().any(|raw| {
            strip_cidr(raw)
                .parse::<Ipv4Addr>()
                .is_ok_and(|peer_v4| peer_v4 == v4)
        }),
        Some(url::Host::Ipv6(v6)) => peer.tailscale_ips.iter().any(|raw| {
            strip_cidr(raw)
                .parse::<Ipv6Addr>()
                .is_ok_and(|peer_v6| peer_v6 == v6)
        }),
        Some(url::Host::Domain(domain)) => {
            let normalized_domain = domain.trim().trim_end_matches('.');
            if normalized_domain.is_empty() {
                return false;
            }
            peer.dns_name
                .as_deref()
                .map(|dns| dns.trim().trim_end_matches('.'))
                .filter(|dns| !dns.is_empty())
                .is_some_and(|peer_dns| normalized_domain.eq_ignore_ascii_case(peer_dns))
        }
        None => false,
    }
}

fn validate_discovered_url(raw: &str, peer: Option<&TailscalePeerInfo>) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    if let Some(peer) = peer
        && !url_host_matches_peer(&parsed, peer)
    {
        return None;
    }
    Some(parsed.as_str().trim_end_matches('/').to_string())
}

fn build_discovery_http_client() -> Result<reqwest::Client, TailscaleDiscoverError> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| TailscaleDiscoverError::HttpClient(err.to_string()))
}

fn resolve_discovered_server(
    base_url: &str,
    well_known: WellKnownServerBeeResponse,
    peer: Option<&TailscalePeerInfo>,
) -> Option<DiscoveredServer> {
    if well_known.service != "serverbee-server" || !well_known.discovery_enabled {
        return None;
    }
    if base_url.chars().any(char::is_control)
        || well_known.server_url.chars().any(char::is_control)
        || well_known.knock_url.chars().any(char::is_control)
    {
        return None;
    }
    let normalized_base = normalize_http_url(base_url);
    let validated_base = validate_discovered_url(&normalized_base, peer)?;

    let resolved_knock = if well_known.knock_url.trim().is_empty() {
        validated_base.clone()
    } else {
        validate_discovered_url(&well_known.knock_url, peer)?
    };
    let resolved_server = if well_known.server_url.trim().is_empty() {
        resolved_knock.clone()
    } else {
        validate_discovered_url(&well_known.server_url, peer)?
    };

    Some(DiscoveredServer {
        server_url: resolved_server,
        knock_url: resolved_knock,
    })
}

async fn probe_well_known(
    client: &reqwest::Client,
    base_url: &str,
    timeout: Duration,
    peer: Option<&TailscalePeerInfo>,
) -> Option<DiscoveredServer> {
    let normalized_base = normalize_http_url(base_url);
    let validated_base = validate_discovered_url(&normalized_base, peer)?;
    let url = format!("{validated_base}/.well-known/serverbee");
    let response = client.get(&url).timeout(timeout).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let parsed: WellKnownServerBeeResponse = response.json().await.ok()?;
    resolve_discovered_server(&validated_base, parsed, peer)
}

async fn probe_explicit_server(client: &reqwest::Client, raw_url: &str) -> DiscoveredServer {
    let normalized = normalize_http_url(raw_url);
    if let Some(discovered) =
        probe_well_known(client, &normalized, EXPLICIT_PROBE_TIMEOUT, None).await
    {
        return discovered;
    }
    DiscoveredServer {
        server_url: normalized.clone(),
        knock_url: normalized,
    }
}

async fn probe_peer_tier(
    client: &reqwest::Client,
    peers: Vec<TailscalePeerInfo>,
) -> Option<(DiscoveredServer, TailscalePeerInfo)> {
    if peers.is_empty() {
        return None;
    }
    let semaphore = Arc::new(Semaphore::new(MAX_PROBE_CONCURRENCY));
    let mut join_set = JoinSet::new();

    for peer in peers {
        let candidates = peer_candidate_urls(&peer);
        if candidates.is_empty() {
            continue;
        }
        let client = client.clone();
        let semaphore = Arc::clone(&semaphore);
        join_set.spawn(async move {
            let _permit = semaphore.acquire_owned().await.ok()?;
            for base_url in candidates {
                if let Some(discovered) =
                    probe_well_known(&client, &base_url, AUTO_PROBE_TIMEOUT, Some(&peer)).await
                {
                    return Some((discovered, peer));
                }
            }
            None
        });
    }

    while let Some(result) = join_set.join_next().await {
        if let Ok(Some(discovered)) = result {
            join_set.abort_all();
            return Some(discovered);
        }
    }

    None
}

async fn discover_server_from_peers(
    client: &reqwest::Client,
    peers: &[TailscalePeerInfo],
) -> Option<(DiscoveredServer, TailscalePeerInfo)> {
    let (p0, p1, p2) = partition_discovery_peers(peers);
    if let Some(found) = probe_peer_tier(client, p0).await {
        return Some(found);
    }
    if let Some(found) = probe_peer_tier(client, p1).await {
        return Some(found);
    }
    probe_peer_tier(client, p2).await
}

async fn wait_for_ready_tailscale(config: &AgentConfig) -> (TailscaleStatusReport, String) {
    let probe = SystemTailscaleProbe::from_config(&config.tailscale);
    loop {
        match probe.fetch_status().await {
            Ok(report) => {
                if report.summary.backend_state == "Running"
                    && let Some(self_ip) =
                        select_canonical_tailscale_ip(&report.summary.tailscale_ips)
                {
                    return (report, self_ip);
                }
                tracing::warn!(
                    backend_state = %report.summary.backend_state,
                    "Tailscale is not ready for discovery; waiting {}s before retrying",
                    TAILSCALE_READY_RETRY_DELAY.as_secs()
                );
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "Unable to query local tailscaled status; waiting {}s before retrying",
                    TAILSCALE_READY_RETRY_DELAY.as_secs()
                );
            }
        }
        tokio::time::sleep(TAILSCALE_READY_RETRY_DELAY).await;
    }
}

fn parse_retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

fn print_discovery_banner(server_url: &str, sas_code: &str) {
    println!("[TAILSCALE DISCOVERY] Knock sent to {server_url}");
    println!("[TAILSCALE DISCOVERY] Verification Code (SAS): {sas_code}");
    println!(
        "[TAILSCALE DISCOVERY] Open ServerBee -> Add Server -> Tailscale Discovery to approve this node."
    );
    let _ = std::io::stdout().flush();
}

enum KnockAttempt {
    Success(TailscaleKnockResponse),
    RetryAfter(Duration),
    TransientError,
}

async fn send_knock(
    client: &reqwest::Client,
    knock_url: &str,
    proposed_run_token: &str,
    local_capabilities: u32,
) -> KnockAttempt {
    let url = format!("{}/api/agent/tailscale-knock", knock_url.trim_end_matches('/'));
    let payload = TailscaleKnockRequest {
        proposed_run_token,
        os: Some(std::env::consts::OS.to_string()),
        arch: Some(std::env::consts::ARCH.to_string()),
        agent_version: Some(VERSION.to_string()),
        capabilities: Some(local_capabilities),
    };

    let response = match client
        .post(&url)
        .timeout(KNOCK_REQUEST_TIMEOUT)
        .json(&payload)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            tracing::warn!(url = %url, error = %err, "Tailscale discovery knock request failed");
            return KnockAttempt::TransientError;
        }
    };

    let status = response.status();
    if status.is_success() {
        match response.json::<ApiEnvelope<TailscaleKnockResponse>>().await {
            Ok(envelope) => return KnockAttempt::Success(envelope.data),
            Err(err) => {
                tracing::warn!(error = %err, "Failed to decode Tailscale knock response");
                return KnockAttempt::TransientError;
            }
        }
    }

    let retry_after = parse_retry_after(&response);
    let body = response.text().await.unwrap_or_default();
    if status == StatusCode::TOO_MANY_REQUESTS {
        let delay = retry_after
            .unwrap_or(DEFAULT_RATE_LIMIT_DELAY)
            .min(MAX_RATE_LIMIT_DELAY);
        tracing::warn!(
            status = %status,
            retry_after_secs = delay.as_secs(),
            body = %body.trim(),
            "Tailscale discovery knock rate-limited"
        );
        return KnockAttempt::RetryAfter(delay);
    }

    tracing::warn!(
        status = %status,
        body = %body.trim(),
        "Tailscale discovery knock returned non-success status"
    );
    KnockAttempt::TransientError
}

#[derive(Debug, PartialEq, Eq)]
enum WaitOutcome {
    Approved {
        server_id: String,
        server_url: Option<String>,
    },
    Rejected(Option<String>),
    ReKnock,
}

async fn wait_for_knock_decision(
    client: &reqwest::Client,
    knock_url: &str,
    knock: &TailscaleKnockResponse,
) -> WaitOutcome {
    let poll_floor = Duration::from_secs(knock.poll_interval_secs.clamp(1, 10));
    wait_for_knock_decision_with_poll_floor(client, knock_url, knock, poll_floor).await
}

async fn wait_for_knock_decision_with_poll_floor(
    client: &reqwest::Client,
    knock_url: &str,
    knock: &TailscaleKnockResponse,
    poll_floor: Duration,
) -> WaitOutcome {
    let url = format!(
        "{}/api/agent/tailscale-knock/{}/wait?timeout_secs={}",
        knock_url.trim_end_matches('/'),
        knock.knock_id,
        WAIT_LONG_POLL_TIMEOUT_SECS
    );
    let mut consecutive_errors: u32 = 0;

    loop {
        let started = Instant::now();
        let response = match client
            .get(&url)
            .bearer_auth(&knock.knock_secret)
            .timeout(WAIT_HTTP_TIMEOUT)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                consecutive_errors += 1;
                tracing::warn!(
                    error = %err,
                    attempt = consecutive_errors,
                    "Tailscale discovery wait request failed"
                );
                if consecutive_errors >= MAX_CONSECUTIVE_WAIT_FAILURES {
                    return WaitOutcome::ReKnock;
                }
                tokio::time::sleep(poll_floor).await;
                continue;
            }
        };

        let status = response.status();
        if status.is_success() {
            let wait_resp = match response
                .json::<ApiEnvelope<TailscaleKnockWaitResponse>>()
                .await
            {
                Ok(envelope) => envelope.data,
                Err(err) => {
                    consecutive_errors += 1;
                    tracing::warn!(
                        error = %err,
                        attempt = consecutive_errors,
                        "Failed to decode Tailscale wait response"
                    );
                    if consecutive_errors >= MAX_CONSECUTIVE_WAIT_FAILURES {
                        return WaitOutcome::ReKnock;
                    }
                    tokio::time::sleep(poll_floor).await;
                    continue;
                }
            };

            match wait_resp.status.as_str() {
                "approved" => {
                    return WaitOutcome::Approved {
                        server_id: wait_resp
                            .server_id
                            .unwrap_or_else(|| "unknown".to_string()),
                        server_url: wait_resp.server_url,
                    };
                }
                "rejected" => return WaitOutcome::Rejected(wait_resp.reason),
                "expired" => {
                    tracing::info!(
                        "Tailscale discovery knock expired; re-sending knock with staged token"
                    );
                    return WaitOutcome::ReKnock;
                }
                "pending" => {
                    consecutive_errors = 0;
                    if started.elapsed() < Duration::from_secs(1) {
                        tokio::time::sleep(poll_floor).await;
                    }
                }
                other => {
                    consecutive_errors += 1;
                    tracing::warn!(
                        status = %other,
                        attempt = consecutive_errors,
                        "Unexpected Tailscale wait status"
                    );
                    if consecutive_errors >= MAX_CONSECUTIVE_WAIT_FAILURES {
                        return WaitOutcome::ReKnock;
                    }
                    tokio::time::sleep(poll_floor).await;
                }
            }
            continue;
        }

        if matches!(
            status,
            StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::GONE
        ) {
            tracing::warn!(
                status = %status,
                "Tailscale discovery wait session invalidated; re-sending knock"
            );
            return WaitOutcome::ReKnock;
        }

        consecutive_errors += 1;
        let body = response.text().await.unwrap_or_default();
        tracing::warn!(
            status = %status,
            body = %body.trim(),
            attempt = consecutive_errors,
            "Tailscale discovery wait returned error"
        );
        if consecutive_errors >= MAX_CONSECUTIVE_WAIT_FAILURES {
            return WaitOutcome::ReKnock;
        }
        tokio::time::sleep(poll_floor).await;
    }
}

fn persist_updated_server_url(
    config: &mut AgentConfig,
    config_path: &Path,
    new_url: Option<String>,
    peer: Option<&TailscalePeerInfo>,
) -> Result<(), TailscaleDiscoverError> {
    if let Some(raw_url) = new_url {
        let Some(validated) = validate_discovered_url(&raw_url, peer) else {
            tracing::warn!(
                "Ignoring invalid or unverified server_url returned after Tailscale approval"
            );
            return Ok(());
        };
        if validated != config.server_url {
            run_token_store::persist_server_url(config_path, &validated)
                .map_err(|err| TailscaleDiscoverError::Persistence(err.to_string()))?;
            config.server_url = validated;
        }
    }
    Ok(())
}

pub async fn discover_and_enroll(
    config: &mut AgentConfig,
    local_capabilities: u32,
    explicit_server_url_override: bool,
) -> Result<DiscoveryOutcome, TailscaleDiscoverError> {
    let client = build_discovery_http_client()?;

    let config_path = PathBuf::from(AgentConfig::config_path_for_persistence());
    let mut use_configured_server_url = !config.server_url.trim().is_empty();

    loop {
        let (report, self_tailscale_ip) = wait_for_ready_tailscale(config).await;

        let (discovered, discovered_peer) =
            if use_configured_server_url && !config.server_url.trim().is_empty() {
                (probe_explicit_server(&client, &config.server_url).await, None)
            } else {
                match discover_server_from_peers(&client, &report.peers).await {
                    Some((found, peer)) => (found, Some(peer)),
                    None => {
                        tracing::warn!(
                            peer_count = report.peers.len(),
                            "No ServerBee server discovered on Tailnet; retrying in {}s",
                            DISCOVERY_RETRY_DELAY.as_secs()
                        );
                        tokio::time::sleep(DISCOVERY_RETRY_DELAY).await;
                        continue;
                    }
                }
            };

        write_pending_knock_marker_at(&config.capabilities.state_dir, &config_path)
            .map_err(|err| TailscaleDiscoverError::Persistence(err.to_string()))?;

        register::stage_run_token(config)
            .map_err(|err| TailscaleDiscoverError::Persistence(err.to_string()))?;

        run_token_store::persist_server_url(&config_path, &discovered.server_url)
            .map_err(|err| TailscaleDiscoverError::Persistence(err.to_string()))?;
        config.server_url = discovered.server_url.clone();

        let local_sas = derive_tailscale_sas(&self_tailscale_ip, &config.token);
        let mut consecutive_knock_failures: u32 = 0;

        loop {
            let knock = match send_knock(
                &client,
                &discovered.knock_url,
                &config.token,
                local_capabilities,
            )
            .await
            {
                KnockAttempt::Success(resp) => {
                    consecutive_knock_failures = 0;
                    resp
                }
                KnockAttempt::RetryAfter(delay) => {
                    tokio::time::sleep(delay).await;
                    continue;
                }
                KnockAttempt::TransientError => {
                    consecutive_knock_failures += 1;
                    if consecutive_knock_failures >= MAX_CONSECUTIVE_KNOCK_FAILURES {
                        if !explicit_server_url_override {
                            use_configured_server_url = false;
                        }
                        tokio::time::sleep(TRANSIENT_RETRY_DELAY).await;
                        break;
                    }
                    tokio::time::sleep(TRANSIENT_RETRY_DELAY).await;
                    continue;
                }
            };

            if knock.sas_code != local_sas {
                tracing::warn!(
                    local_sas = %local_sas,
                    server_sas = %knock.sas_code,
                    verified_ip = %knock.verified_ip,
                    "SAS verification code mismatch between local agent and server"
                );
            }

            if knock.already_approved {
                persist_updated_server_url(
                    config,
                    &config_path,
                    knock.server_url,
                    discovered_peer.as_ref(),
                )?;
                clear_pending_knock_marker_at(&config.capabilities.state_dir, &config_path);
                let server_id = knock.server_id.unwrap_or_else(|| "unknown".to_string());
                println!("Tailscale discovery approved (server_id={server_id})");
                let _ = std::io::stdout().flush();
                return Ok(DiscoveryOutcome::Approved { server_id });
            }

            let banner_server_url = knock
                .server_url
                .as_deref()
                .and_then(|raw| validate_discovered_url(raw, discovered_peer.as_ref()))
                .unwrap_or_else(|| config.server_url.clone());
            print_discovery_banner(&banner_server_url, &local_sas);

            match wait_for_knock_decision(&client, &discovered.knock_url, &knock).await {
                WaitOutcome::Approved {
                    server_id,
                    server_url,
                } => {
                    persist_updated_server_url(
                        config,
                        &config_path,
                        server_url,
                        discovered_peer.as_ref(),
                    )?;
                    clear_pending_knock_marker_at(&config.capabilities.state_dir, &config_path);
                    println!("Tailscale discovery approved (server_id={server_id})");
                    let _ = std::io::stdout().flush();
                    return Ok(DiscoveryOutcome::Approved { server_id });
                }
                WaitOutcome::Rejected(reason) => {
                    clear_pending_knock_marker_at(&config.capabilities.state_dir, &config_path);
                    if !AgentConfig::token_env_override_present() {
                        let _ = run_token_store::persist_run_token(&config_path, "");
                        config.token.clear();
                    }
                    return Err(TailscaleDiscoverError::Rejected(reason));
                }
                WaitOutcome::ReKnock => {
                    continue;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_peer(
        id: &str,
        host_name: &str,
        dns_name: Option<&str>,
        os: Option<&str>,
        ips: &[&str],
        online: bool,
        tags: &[&str],
    ) -> TailscalePeerInfo {
        TailscalePeerInfo {
            id: id.to_string(),
            host_name: host_name.to_string(),
            dns_name: dns_name.map(ToOwned::to_owned),
            os: os.map(ToOwned::to_owned),
            tailscale_ips: ips.iter().map(|s| (*s).to_string()).collect(),
            online,
            active: online,
            connection_mode: "direct".to_string(),
            cur_addr: None,
            relay: None,
            rx_bytes: 0,
            tx_bytes: 0,
            last_handshake: None,
            last_seen: None,
            exit_node: false,
            exit_node_option: false,
            tags: tags.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn derive_tailscale_sas_matches_contract_golden_vector_and_cidr_normalization() {
        let token = "test-run-token-0123456789abcdefghijklmno";
        let sas_plain = derive_tailscale_sas("100.64.0.5", token);
        let sas_cidr = derive_tailscale_sas("100.64.0.5/32", token);
        let sas_trimmed = derive_tailscale_sas("  100.64.0.5/32  ", token);

        assert_eq!(sas_plain, sas_cidr);
        assert_eq!(sas_plain, sas_trimmed);
        assert_eq!(sas_plain.len(), 7);
        assert_eq!(sas_plain.as_bytes()[3], b'-');
        for (idx, b) in sas_plain.bytes().enumerate() {
            if idx == 3 {
                assert_eq!(b, b'-');
            } else {
                assert!(SAS_ALPHABET.contains(&b));
            }
        }

        let sas_v6_upper = derive_tailscale_sas("FD7A:115C:A1E0::5/128", token);
        let sas_v6_lower = derive_tailscale_sas("fd7a:115c:a1e0::5", token);
        assert_eq!(sas_v6_upper, sas_v6_lower);
        assert_ne!(sas_plain, sas_v6_lower);
    }

    #[test]
    fn select_canonical_tailscale_ip_prefers_cgnat_v4_then_ts_v6() {
        assert_eq!(
            select_canonical_tailscale_ip(&[
                "192.168.1.5".to_string(),
                "fd7a:115c:a1e0::10/128".to_string(),
                "100.64.1.2/32".to_string(),
            ]),
            Some("100.64.1.2".to_string())
        );
        assert_eq!(
            select_canonical_tailscale_ip(&["fd7a:115c:a1e0::10/128".to_string()]),
            Some("fd7a:115c:a1e0::10".to_string())
        );
        assert_eq!(
            select_canonical_tailscale_ip(&["192.168.1.5".to_string()]),
            None
        );
    }

    #[test]
    fn partition_discovery_peers_orders_tiers_and_caps_p2() {
        let mut peers = vec![
            sample_peer(
                "offline",
                "serverbee",
                Some("serverbee.tail.ts.net"),
                Some("linux"),
                &["100.64.0.2"],
                false,
                &["tag:serverbee-server"],
            ),
            sample_peer(
                "p0",
                "hub",
                Some("hub.tail.ts.net"),
                Some("linux"),
                &["100.64.0.3"],
                true,
                &["tag:serverbee-server"],
            ),
            sample_peer(
                "p1-host",
                "serverbee-prod",
                Some("prod.tail.ts.net"),
                Some("linux"),
                &["100.64.0.4"],
                true,
                &[],
            ),
            sample_peer(
                "p1-dns",
                "box",
                Some("serverbee.tail.ts.net"),
                Some("linux"),
                &["100.64.0.5"],
                true,
                &[],
            ),
            sample_peer(
                "skip-ios",
                "iphone",
                Some("iphone.tail.ts.net"),
                Some("iOS"),
                &["100.64.0.6"],
                true,
                &[],
            ),
        ];

        for i in 0..40 {
            peers.push(sample_peer(
                &format!("p2-{i}"),
                &format!("node-{i}"),
                Some(&format!("node-{i}.tail.ts.net")),
                Some(if i % 2 == 0 { "linux" } else { "macOS" }),
                &["100.64.1.1"],
                true,
                &[],
            ));
        }

        let (p0, p1, p2) = partition_discovery_peers(&peers);
        assert_eq!(p0.len(), 1);
        assert_eq!(p0[0].id, "p0");
        assert_eq!(p1.len(), 2);
        assert_eq!(p2.len(), MAX_P2_PEERS);
    }

    #[test]
    fn peer_candidate_urls_follows_contract_priority() {
        let peer = sample_peer(
            "n1",
            "serverbee",
            Some("serverbee.tail99.ts.net."),
            Some("linux"),
            &["fd7a:115c:a1e0::1", "100.64.0.10/32"],
            true,
            &[],
        );
        assert_eq!(
            peer_candidate_urls(&peer),
            vec![
                "https://serverbee.tail99.ts.net".to_string(),
                "http://serverbee.tail99.ts.net:9527".to_string(),
                "http://100.64.0.10:9527".to_string(),
                "http://100.64.0.10:9528".to_string(),
            ]
        );
    }

    #[test]
    fn pending_knock_marker_lifecycle() {
        let temp = TempDir::new().expect("tempdir");
        let state_dir = temp.path().join("state");
        let config_path = temp.path().join("agent.toml");

        assert!(!has_pending_knock_marker_at(
            state_dir.to_str().unwrap(),
            &config_path
        ));

        let created =
            write_pending_knock_marker_at(state_dir.to_str().unwrap(), &config_path).unwrap();
        assert!(created.exists());
        assert!(has_pending_knock_marker_at(
            state_dir.to_str().unwrap(),
            &config_path
        ));

        clear_pending_knock_marker_at(state_dir.to_str().unwrap(), &config_path);
        assert!(!has_pending_knock_marker_at(
            state_dir.to_str().unwrap(),
            &config_path
        ));
    }

    fn sample_knock() -> TailscaleKnockResponse {
        TailscaleKnockResponse {
            knock_id: "knock-1".to_string(),
            knock_secret: "secret-1".to_string(),
            sas_code: "ABC-123".to_string(),
            verified_ip: "100.64.0.10".to_string(),
            expires_at: "2099-01-01T00:00:00Z".to_string(),
            poll_interval_secs: 1,
            already_approved: false,
            server_id: None,
            server_url: None,
        }
    }

    async fn spawn_wait_server(
        bodies: Vec<&'static str>,
    ) -> (String, tokio::task::JoinHandle<usize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let mut served = 0usize;
            for body in bodies {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                served += 1;
            }
            served
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn wait_for_knock_decision_reknocks_after_repeated_malformed_json() {
        let (url, server) = spawn_wait_server(vec![
            "not-json",
            "{broken",
            "still-not-json",
            "should-not-be-reached",
        ])
        .await;
        let client = build_discovery_http_client().unwrap();
        let knock = sample_knock();

        let outcome = tokio::time::timeout(
            Duration::from_secs(3),
            wait_for_knock_decision_with_poll_floor(
                &client,
                &url,
                &knock,
                Duration::from_millis(5),
            ),
        )
        .await
        .expect("must not loop infinitely on malformed JSON");

        assert_eq!(outcome, WaitOutcome::ReKnock);
        server.abort();
    }

    #[tokio::test]
    async fn wait_for_knock_decision_reknocks_after_repeated_unexpected_status() {
        let (url, server) = spawn_wait_server(vec![
            r#"{"data":{"status":"mystery"}}"#,
            r#"{"data":{"status":"unknown_state"}}"#,
            r#"{"data":{"status":"bogus"}}"#,
            r#"{"data":{"status":"approved","server_id":"unreachable"}}"#,
        ])
        .await;
        let client = build_discovery_http_client().unwrap();
        let knock = sample_knock();

        let outcome = tokio::time::timeout(
            Duration::from_secs(3),
            wait_for_knock_decision_with_poll_floor(
                &client,
                &url,
                &knock,
                Duration::from_millis(5),
            ),
        )
        .await
        .expect("must not loop infinitely on unexpected wait status");

        assert_eq!(outcome, WaitOutcome::ReKnock);
        server.abort();
    }

    #[tokio::test]
    async fn wait_for_knock_decision_resets_error_counter_on_pending_and_accepts_approval() {
        let (url, server) = spawn_wait_server(vec![
            "bad-json-1",
            "bad-json-2",
            r#"{"data":{"status":"pending"}}"#,
            r#"{"data":{"status":"weird"}}"#,
            r#"{"data":{"status":"approved","server_id":"srv-42","server_url":"https://ts.example"}}"#,
        ])
        .await;
        let client = build_discovery_http_client().unwrap();
        let knock = sample_knock();

        let outcome = tokio::time::timeout(
            Duration::from_secs(3),
            wait_for_knock_decision_with_poll_floor(
                &client,
                &url,
                &knock,
                Duration::from_millis(5),
            ),
        )
        .await
        .expect("should reach approval after transient errors reset on pending");

        assert_eq!(
            outcome,
            WaitOutcome::Approved {
                server_id: "srv-42".to_string(),
                server_url: Some("https://ts.example".to_string()),
            }
        );
        assert_eq!(server.await.unwrap(), 5);
    }
}
