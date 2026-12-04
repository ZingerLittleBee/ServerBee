use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use rand::RngCore;
use sea_orm::EntityTrait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, RwLock};
use uuid::Uuid;

use crate::entity::server;
use crate::error::AppError;
use crate::service::agent_authority::{
    Actor, AdmitTailscaleKnock, ClaimError, OfferTtl, PreparedTailscaleKnockToken, RequestSource,
    ServerId, TailscaleServerMetadata,
};
use crate::service::server::ServerService;
use crate::service::server_onboarding::{
    OnboardFromTailscaleKnock, OnboardServer, OnboardingError, OnboardingRequestId,
    OnboardingResult, ServerProfile,
};
use crate::service::server_tag::validate_tags;
use crate::service::tailscale_control::{
    LocalWhoIsError, LocalWhoIsFull, TailscaleControlService, derive_knock_url,
    detect_local_socket, extract_listen_port, fetch_local_whois,
    find_matching_server_by_identity, is_loopback_listen_addr, localapi_request,
    localapi_request_with_headers, probe_local_serve_https_active, probe_local_socket_writable,
    probe_local_tailscaled_full, resolve_local_tailnet_name, self_https_ready,
    validate_api_base_url, validate_preferred_server_url, validate_rfc1123_hostname,
    validate_tailscale_acl_tags,
};
use crate::service::tailscale_ssh_deploy::{
    escape_posix_single_quoted, resolve_install_script_url, validate_capabilities,
};
use crate::state::{AppState, RateLimitEntry};
use serverbee_common::protocol::BrowserMessage;
pub use serverbee_common::tailscale_types::derive_tailscale_sas;
use serverbee_common::tailscale_types::{is_cgnat_ipv4, is_tailscale_ipv6};

const KNOCK_RATE_WINDOW_SECS: i64 = 60;
const KNOCK_RATE_MAX_REQUESTS: u32 = 10;
const KNOCK_POLL_INTERVAL_SECS: u64 = 3;
const KNOCK_WAIT_MAX_TIMEOUT_SECS: u64 = 25;
const TERMINAL_KNOCK_RETENTION_SECS: i64 = 300;
const EXPIRED_KNOCK_RETENTION_SECS: i64 = 300;

static KNOCK_RATE_SWEEP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

pub fn canonical_socket_addr(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(canonical_ip(addr.ip()), addr.port())
}

pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(v4) => is_cgnat_ipv4(v4),
        IpAddr::V6(v6) => is_tailscale_ipv6(v6),
    }
}

pub fn is_tailscale_or_loopback(ip: IpAddr) -> bool {
    let ip = canonical_ip(ip);
    is_tailscale_ip(ip) || ip.is_loopback()
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LocalTailscaleSelfNode {
    pub stable_id: Option<String>,
    pub hostname: String,
    pub dns_name: Option<String>,
    pub tailscale_ips: Vec<String>,
    pub tailnet_name: Option<String>,
    pub tags: Vec<String>,
    pub online: bool,
    pub https_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LocalTailscaleStatusResponse {
    pub socket_detected: bool,
    pub socket_path: Option<String>,
    pub socket_writable: bool,
    pub backend_state: String,
    pub auth_url: Option<String>,
    pub self_node: Option<LocalTailscaleSelfNode>,
    pub server_tailnet_url: Option<String>,
    pub knock_url: Option<String>,
    pub discovery_enabled: bool,
    pub peer_count: usize,
    pub online_peer_count: usize,
    pub pending_knocks_count: usize,
    #[serde(default)]
    pub ssh_deploy_enabled: bool,
    #[serde(default)]
    pub cert_domains: Vec<String>,
    #[serde(default)]
    pub serve_https_active: bool,
    #[serde(default)]
    pub serve_can_configure: bool,
    #[serde(default)]
    pub serve_fallback_command: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct ConfigureLocalTailscaleServeRequest {
    pub enable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ConfigureLocalTailscaleServeResponse {
    pub serve_https_active: bool,
    pub server_tailnet_url: Option<String>,
    pub cert_domain: Option<String>,
    pub fallback_command: String,
    pub message: String,
}

fn default_bare_metal_mode() -> String {
    "knock".to_string()
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct GenerateBareMetalScriptRequest {
    #[serde(default = "default_bare_metal_mode")]
    pub onboarding_mode: String,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub server_tags: Vec<String>,
    #[serde(default)]
    pub remark: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct GenerateBareMetalScriptResponse {
    pub command: String,
    pub expires_at: String,
    pub onboarding_mode: String,
    pub provider: String,
    pub server_id: Option<String>,
    pub tailnet_server_url: String,
    pub auth_key_id: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailscaleCompanionPairingResponse {
    pub code: String,
    pub expires_in_secs: i64,
    pub server_url: String,
    pub qr_payload: String,
    pub https_ready: bool,
    pub ats_warning: Option<String>,
    pub tailnet_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, utoipa::ToSchema)]
pub struct LocalTailscaleLoginRequest {
    #[serde(default)]
    pub control_url: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct LocalTailscaleLoginResponse {
    pub backend_state: String,
    pub auth_url: Option<String>,
    pub already_running: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WellKnownServerBeeResponse {
    pub service: String,
    pub version: String,
    pub discovery_enabled: bool,
    pub server_url: String,
    pub knock_url: String,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct TailscaleKnockRequest {
    pub proposed_run_token: String,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub agent_version: Option<String>,
    #[serde(default)]
    pub capabilities: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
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

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
pub struct TailscaleKnockWaitQuery {
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailscaleKnockWaitResponse {
    pub status: String,
    pub expires_at: Option<String>,
    pub server_id: Option<String>,
    pub server_url: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailscaleDiscoveryItem {
    pub knock_id: String,
    pub stable_id: String,
    pub hostname: String,
    pub dns_name: Option<String>,
    pub tailscale_ipv4: Option<String>,
    pub tailscale_ipv6: Option<String>,
    pub remote_addr: String,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub agent_version: Option<String>,
    pub capabilities: Option<u32>,
    pub tags: Vec<String>,
    pub user_login: Option<String>,
    pub user_display_name: Option<String>,
    pub sas_code: String,
    pub created_at: String,
    pub expires_at: String,
    pub conflict_server_id: Option<String>,
    pub conflict_server_name: Option<String>,
    pub conflict_server_online: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailscaleDiscoveryListResponse {
    pub discovery_enabled: bool,
    pub items: Vec<TailscaleDiscoveryItem>,
}

fn default_approve_mode() -> String {
    "create_new".to_string()
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct ApproveTailscaleKnockRequest {
    #[serde(default = "default_approve_mode")]
    pub mode: String,
    #[serde(default)]
    pub target_server_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub remark: Option<String>,
    #[serde(default)]
    pub expected_sas_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ApproveTailscaleKnockResponse {
    pub knock_id: String,
    pub server_id: String,
    pub server_name: String,
    pub mode: String,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct BatchApproveTailscaleKnocksRequest {
    pub knock_ids: Vec<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct BatchApproveFailure {
    pub knock_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct BatchApproveTailscaleKnocksResponse {
    pub approved: Vec<ApproveTailscaleKnockResponse>,
    pub failed: Vec<BatchApproveFailure>,
}

#[derive(Debug, Clone, Deserialize, Default, utoipa::ToSchema)]
pub struct RejectTailscaleKnockRequest {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct RejectTailscaleKnockResponse {
    pub knock_id: String,
    pub rejected: bool,
}

pub enum KnockHttpError {
    RateLimited { retry_after: u64, message: String },
    App(AppError),
}

impl From<AppError> for KnockHttpError {
    fn from(value: AppError) -> Self {
        Self::App(value)
    }
}

#[derive(Clone)]
enum KnockState {
    Pending,
    Approving,
    Approved {
        server_id: String,
        server_url: Option<String>,
        decided_at: DateTime<Utc>,
    },
    Rejected {
        reason: Option<String>,
        decided_at: DateTime<Utc>,
    },
}

struct StoredKnock {
    knock_id: String,
    stable_id: String,
    hostname: String,
    dns_name: Option<String>,
    tailscale_ipv4: Option<String>,
    tailscale_ipv6: Option<String>,
    tailscale_tailnet: Option<String>,
    remote_addr: String,
    os: Option<String>,
    arch: Option<String>,
    agent_version: Option<String>,
    capabilities: Option<u32>,
    tags: Vec<String>,
    user_login: Option<String>,
    user_display_name: Option<String>,
    prepared_token: PreparedTailscaleKnockToken,
    sas_code: String,
    knock_secret_sha256: [u8; 32],
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    conflict_server_id: Option<String>,
    conflict_server_name: Option<String>,
    state: KnockState,
    notify: Arc<Notify>,
}

struct VerifiedWhoIsIdentity {
    stable_id: String,
    hostname: String,
    dns_name: Option<String>,
    tailscale_ipv4: Option<String>,
    tailscale_ipv6: Option<String>,
    verified_ip: String,
    tags: Vec<String>,
    user_login: Option<String>,
    user_display_name: Option<String>,
}

pub struct TailscaleDiscoveryService {
    knocks: RwLock<HashMap<String, StoredKnock>>,
    knock_rate_limit: DashMap<String, RateLimitEntry>,
}

impl Default for TailscaleDiscoveryService {
    fn default() -> Self {
        Self::new()
    }
}

impl TailscaleDiscoveryService {
    pub fn new() -> Self {
        Self {
            knocks: RwLock::new(HashMap::new()),
            knock_rate_limit: DashMap::new(),
        }
    }

    pub async fn pending_count(&self) -> usize {
        let now = Utc::now();
        let guard = self.knocks.read().await;
        guard
            .values()
            .filter(|entry| matches!(entry.state, KnockState::Pending) && now < entry.expires_at)
            .count()
    }

    pub async fn pending_knock_maps(
        &self,
    ) -> (usize, HashMap<String, String>, HashMap<String, String>) {
        let now = Utc::now();
        let guard = self.knocks.read().await;
        let mut by_stable = HashMap::new();
        let mut by_ip = HashMap::new();
        let mut count = 0usize;
        for entry in guard.values() {
            if matches!(entry.state, KnockState::Pending) && now < entry.expires_at {
                count += 1;
                by_stable.insert(entry.stable_id.clone(), entry.knock_id.clone());
                if let Some(ref v4) = entry.tailscale_ipv4 {
                    by_ip.insert(v4.to_ascii_lowercase(), entry.knock_id.clone());
                }
                if let Some(ref v6) = entry.tailscale_ipv6 {
                    by_ip.insert(v6.to_ascii_lowercase(), entry.knock_id.clone());
                }
            }
        }
        (count, by_stable, by_ip)
    }

    fn check_knock_rate(&self, ip: &str) -> Result<(), u64> {
        let count = KNOCK_RATE_SWEEP_COUNTER.fetch_add(1, Ordering::Relaxed);
        if count.is_multiple_of(100) {
            let cutoff = Utc::now() - chrono::Duration::seconds(KNOCK_RATE_WINDOW_SECS * 2);
            self.knock_rate_limit
                .retain(|_, entry| entry.window_start > cutoff);
        }

        let now = Utc::now();
        let window = chrono::Duration::seconds(KNOCK_RATE_WINDOW_SECS);
        let mut entry = self
            .knock_rate_limit
            .entry(ip.to_string())
            .or_insert_with(|| RateLimitEntry {
                count: 0,
                window_start: now,
            });

        let elapsed = now - entry.window_start;
        if elapsed >= window {
            entry.count = 1;
            entry.window_start = now;
            return Ok(());
        }

        if entry.count >= KNOCK_RATE_MAX_REQUESTS {
            let remaining = (window - elapsed).num_seconds().clamp(1, KNOCK_RATE_WINDOW_SECS);
            return Err(remaining as u64);
        }

        entry.count += 1;
        Ok(())
    }

    pub async fn local_status(
        &self,
        db: &sea_orm::DatabaseConnection,
        control: &TailscaleControlService,
        is_admin: bool,
    ) -> Result<LocalTailscaleStatusResponse, AppError> {
        let resp = self.local_status_inner(db, control).await?;
        Ok(redact_local_status_for_role(resp, is_admin))
    }

    async fn local_status_inner(
        &self,
        db: &sea_orm::DatabaseConnection,
        control: &TailscaleControlService,
    ) -> Result<LocalTailscaleStatusResponse, AppError> {
        let effective = control.effective_config(db).await?;
        let probe = probe_local_tailscaled_full(&effective.socket_path).await;
        let pending_knocks_count = self.pending_count().await;
        let listen_port = extract_listen_port(control.listen_addr());
        let serve_fallback_command = Some(format!(
            "tailscale serve --bg http://127.0.0.1:{listen_port}"
        ));

        let Some(socket_path) = probe.socket_path else {
            let server_tailnet_url = control
                .resolve_server_tailnet_url_with_local(&effective, None)
                .await;
            return Ok(LocalTailscaleStatusResponse {
                socket_detected: false,
                socket_path: None,
                socket_writable: false,
                backend_state: "Unavailable".to_string(),
                auth_url: None,
                self_node: None,
                server_tailnet_url: server_tailnet_url.clone(),
                knock_url: derive_knock_url(
                    None,
                    control.listen_addr(),
                    &effective.knock_listen,
                    server_tailnet_url.as_deref(),
                ),
                discovery_enabled: effective.discovery_enabled,
                peer_count: 0,
                online_peer_count: 0,
                pending_knocks_count,
                ssh_deploy_enabled: effective.ssh_deploy_enabled,
                cert_domains: Vec::new(),
                serve_https_active: false,
                serve_can_configure: false,
                serve_fallback_command,
                error: probe.error,
            });
        };

        let socket_writable = probe_local_socket_writable(&socket_path).await;
        let server_tailnet_url = control
            .resolve_server_tailnet_url_with_local(&effective, probe.status.as_ref())
            .await;
        let knock_url = derive_knock_url(
            probe.status.as_ref(),
            control.listen_addr(),
            &effective.knock_listen,
            server_tailnet_url.as_deref(),
        );

        let Some(status) = probe.status else {
            return Ok(LocalTailscaleStatusResponse {
                socket_detected: true,
                socket_path: Some(socket_path),
                socket_writable,
                backend_state: "Unavailable".to_string(),
                auth_url: None,
                self_node: None,
                server_tailnet_url,
                knock_url,
                discovery_enabled: effective.discovery_enabled,
                peer_count: 0,
                online_peer_count: 0,
                pending_knocks_count,
                ssh_deploy_enabled: effective.ssh_deploy_enabled,
                cert_domains: Vec::new(),
                serve_https_active: false,
                serve_can_configure: false,
                serve_fallback_command,
                error: probe.error,
            });
        };

        let backend_state = if status.backend_state.trim().is_empty() {
            "NoState".to_string()
        } else {
            status.backend_state.clone()
        };
        let auth_url = {
            let trimmed = status.auth_url.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let tailnet_name = resolve_local_tailnet_name(&status);
        let https_ready = self_https_ready(&status);
        let cert_domains = normalize_cert_domains(&status.cert_domains);
        let serve_https_active = if backend_state == "Running" {
            probe_local_serve_https_active(&socket_path, &status, listen_port)
                .await
                .unwrap_or(false)
        } else {
            false
        };
        let serve_can_configure =
            socket_writable && backend_state == "Running" && !cert_domains.is_empty();
        let self_node = status.self_node.as_ref().map(|me| {
            let dns_name = {
                let d = me.dns_name.trim().trim_end_matches('.');
                (!d.is_empty()).then(|| d.to_string())
            };
            let hostname = if !me.host_name.trim().is_empty() {
                me.host_name.trim().to_string()
            } else {
                dns_name
                    .as_deref()
                    .and_then(|d| d.split('.').next())
                    .unwrap_or("")
                    .to_string()
            };
            let stable_id = if !me.id.trim().is_empty() {
                Some(me.id.trim().to_string())
            } else if !me.public_key.trim().is_empty() {
                Some(me.public_key.trim().to_string())
            } else {
                None
            };
            let ips = if !me.tailscale_ips.is_empty() {
                me.tailscale_ips.clone()
            } else {
                status.tailscale_ips.clone()
            };
            LocalTailscaleSelfNode {
                stable_id,
                hostname,
                dns_name,
                tailscale_ips: ips,
                tailnet_name,
                tags: me.tags.clone(),
                online: me.online,
                https_ready,
            }
        });
        let peer_count = status.peer.len();
        let online_peer_count = status.peer.values().filter(|p| p.online).count();
        let mut error = probe.error;
        if error.is_none()
            && backend_state == "Running"
            && is_loopback_listen_addr(control.listen_addr())
            && effective.knock_listen.trim().is_empty()
        {
            error = Some(
                "Server is bound to loopback without tailscale.knock_listen; configure SERVERBEE_TAILSCALE__KNOCK_LISTEN for direct Tailnet knock verification."
                    .to_string(),
            );
        }

        Ok(LocalTailscaleStatusResponse {
            socket_detected: true,
            socket_path: Some(socket_path),
            socket_writable,
            backend_state,
            auth_url,
            self_node,
            server_tailnet_url,
            knock_url,
            discovery_enabled: effective.discovery_enabled,
            peer_count,
            online_peer_count,
            pending_knocks_count,
            ssh_deploy_enabled: effective.ssh_deploy_enabled,
            cert_domains,
            serve_https_active,
            serve_can_configure,
            serve_fallback_command,
            error,
        })
    }

    pub async fn start_local_login(
        &self,
        db: &sea_orm::DatabaseConnection,
        control: &TailscaleControlService,
        req: LocalTailscaleLoginRequest,
    ) -> Result<LocalTailscaleLoginResponse, AppError> {
        let effective = control.effective_config(db).await?;
        let Some(socket_path) = detect_local_socket(&effective.socket_path) else {
            return Err(AppError::BadRequest(
                "tailscaled socket not found".to_string(),
            ));
        };

        let validated_control_url = match req.control_url.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => {
                let parsed = validate_api_base_url(raw)?;
                Some(parsed)
            }
            _ => None,
        };
        let control_url_str = validated_control_url
            .as_ref()
            .map(|u| u.as_str().trim_end_matches('/').to_string());
        let expected_control_host = validated_control_url.as_ref().and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase())
        });

        let validated_hostname = match req.hostname.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => {
                if raw.len() > 63
                    || !raw
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-')
                {
                    return Err(AppError::Validation(
                        "hostname must be 1-63 ASCII alphanumeric or hyphen characters".to_string(),
                    ));
                }
                Some(raw.to_string())
            }
            _ => None,
        };

        let initial_probe = probe_local_tailscaled_full(&socket_path).await;
        if let Some(ref st) = initial_probe.status
            && st.backend_state == "Running"
            && control_url_str.is_none()
        {
            return Ok(LocalTailscaleLoginResponse {
                backend_state: "Running".to_string(),
                auth_url: None,
                already_running: true,
                message: Some("Tailscale is already connected".to_string()),
            });
        }
        let prev_auth_url = initial_probe
            .status
            .as_ref()
            .map(|s| s.auth_url.trim().to_string())
            .unwrap_or_default();

        if let Some(ref url) = control_url_str {
            let current_prefs_body = match localapi_request(
                &socket_path,
                "GET",
                "/localapi/v0/prefs",
                None,
                Duration::from_secs(3),
            )
            .await
            {
                Some((code, body)) if (200..300).contains(&code) => body,
                Some((401 | 403, _)) => {
                    return Err(AppError::Forbidden(
                        "Insufficient permissions on tailscaled.sock; remove ':ro' from Docker volume mount or run 'sudo tailscale set --operator=<user>'"
                            .to_string(),
                    ));
                }
                Some((code, body)) => {
                    return Err(AppError::BadGateway(format!(
                        "tailscaled prefs read failed (HTTP {code}): {}",
                        body.trim()
                    )));
                }
                None => {
                    return Err(AppError::BadGateway(
                        "Unable to communicate with local tailscaled socket".to_string(),
                    ));
                }
            };

            let mut merged_prefs = serde_json::from_str::<serde_json::Value>(&current_prefs_body)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            merged_prefs.insert("WantRunning".to_string(), serde_json::Value::Bool(true));
            merged_prefs.insert(
                "ControlURL".to_string(),
                serde_json::Value::String(url.clone()),
            );
            if let Some(ref host) = validated_hostname {
                merged_prefs.insert(
                    "Hostname".to_string(),
                    serde_json::Value::String(host.clone()),
                );
            }
            let start_body = serde_json::json!({
                "UpdatePrefs": serde_json::Value::Object(merged_prefs),
            })
            .to_string();

            match localapi_request(
                &socket_path,
                "POST",
                "/localapi/v0/start",
                Some(&start_body),
                Duration::from_secs(5),
            )
            .await
            {
                Some((code, _)) if (200..300).contains(&code) => {}
                Some((401 | 403, _)) => {
                    return Err(AppError::Forbidden(
                        "Insufficient permissions on tailscaled.sock; remove ':ro' from Docker volume mount or run 'sudo tailscale set --operator=<user>'"
                            .to_string(),
                    ));
                }
                Some((code, body)) => {
                    return Err(AppError::BadGateway(format!(
                        "tailscaled start failed (HTTP {code}): {}",
                        body.trim()
                    )));
                }
                None => {
                    return Err(AppError::BadGateway(
                        "Unable to communicate with local tailscaled socket".to_string(),
                    ));
                }
            }
        } else {
            let mut prefs = serde_json::Map::new();
            prefs.insert("WantRunning".to_string(), serde_json::Value::Bool(true));
            prefs.insert("WantRunningSet".to_string(), serde_json::Value::Bool(true));
            if let Some(ref host) = validated_hostname {
                prefs.insert(
                    "Hostname".to_string(),
                    serde_json::Value::String(host.clone()),
                );
                prefs.insert("HostnameSet".to_string(), serde_json::Value::Bool(true));
            }
            let prefs_body = serde_json::Value::Object(prefs).to_string();

            match localapi_request(
                &socket_path,
                "PATCH",
                "/localapi/v0/prefs",
                Some(&prefs_body),
                Duration::from_secs(3),
            )
            .await
            {
                Some((code, _)) if (200..300).contains(&code) => {}
                Some((401 | 403, _)) => {
                    return Err(AppError::Forbidden(
                        "Insufficient permissions on tailscaled.sock; remove ':ro' from Docker volume mount or run 'sudo tailscale set --operator=<user>'"
                            .to_string(),
                    ));
                }
                Some((code, body)) => {
                    return Err(AppError::BadGateway(format!(
                        "tailscaled prefs update failed (HTTP {code}): {}",
                        body.trim()
                    )));
                }
                None => {
                    return Err(AppError::BadGateway(
                        "Unable to communicate with local tailscaled socket".to_string(),
                    ));
                }
            }
        }

        match localapi_request(
            &socket_path,
            "POST",
            "/localapi/v0/login-interactive",
            None,
            Duration::from_secs(3),
        )
        .await
        {
            Some((code, _)) if (200..300).contains(&code) => {}
            Some((401 | 403, _)) => {
                return Err(AppError::Forbidden(
                    "Insufficient permissions on tailscaled.sock; remove ':ro' from Docker volume mount or run 'sudo tailscale set --operator=<user>'"
                        .to_string(),
                ));
            }
            Some((code, body)) => {
                return Err(AppError::BadGateway(format!(
                    "tailscaled login-interactive failed (HTTP {code}): {}",
                    body.trim()
                )));
            }
            None => {
                return Err(AppError::BadGateway(
                    "Unable to communicate with local tailscaled socket".to_string(),
                ));
            }
        }

        control.invalidate_cache().await;

        let mut last_state = "NeedsLogin".to_string();
        for attempt in 0..24 {
            let poll = probe_local_tailscaled_full(&socket_path).await;
            if let Some(st) = poll.status {
                if !st.backend_state.trim().is_empty() {
                    last_state = st.backend_state.clone();
                }
                if st.backend_state == "Running" {
                    return Ok(LocalTailscaleLoginResponse {
                        backend_state: "Running".to_string(),
                        auth_url: None,
                        already_running: true,
                        message: Some("Tailscale connected".to_string()),
                    });
                }
                let url = st.auth_url.trim();
                if !url.is_empty() {
                    if let Some(ref expected_host) = expected_control_host {
                        let is_tailscale_default = expected_host == "controlplane.tailscale.com"
                            || expected_host == "login.tailscale.com";
                        if !is_tailscale_default {
                            let actual_host = url::Url::parse(url).ok().and_then(|u| {
                                u.host_str().map(|h| {
                                    h.trim_start_matches('[')
                                        .trim_end_matches(']')
                                        .to_ascii_lowercase()
                                })
                            });
                            if actual_host.as_deref() != Some(expected_host.as_str()) {
                                tokio::time::sleep(Duration::from_millis(250)).await;
                                continue;
                            }
                        }
                    }
                    let stale_same_url = control_url_str.is_some()
                        && !prev_auth_url.is_empty()
                        && url == prev_auth_url
                        && attempt < 4;
                    if !stale_same_url {
                        return Ok(LocalTailscaleLoginResponse {
                            backend_state: last_state,
                            auth_url: Some(url.to_string()),
                            already_running: false,
                            message: None,
                        });
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        Ok(LocalTailscaleLoginResponse {
            backend_state: last_state,
            auth_url: None,
            already_running: false,
            message: Some(
                "Interactive login started; waiting for authentication URL from tailscaled"
                    .to_string(),
            ),
        })
    }

    pub async fn well_known(
        &self,
        db: &sea_orm::DatabaseConnection,
        control: &TailscaleControlService,
        peer_addr: SocketAddr,
        headers: &HeaderMap,
    ) -> Result<WellKnownServerBeeResponse, AppError> {
        let effective = control.effective_config(db).await?;
        if !effective.discovery_enabled {
            return Err(AppError::NotFound("Not found".to_string()));
        }
        let peer_ip = canonical_ip(peer_addr.ip());
        if !is_tailscale_or_loopback(peer_ip) {
            return Err(AppError::NotFound("Not found".to_string()));
        }
        if peer_ip.is_loopback()
            && (headers.contains_key("x-forwarded-for") || headers.contains_key("forwarded"))
        {
            return Err(AppError::NotFound("Not found".to_string()));
        }

        let probe = probe_local_tailscaled_full(&effective.socket_path).await;
        let server_url = control
            .resolve_server_tailnet_url_with_local(&effective, probe.status.as_ref())
            .await;
        let knock_url = derive_knock_url(
            probe.status.as_ref(),
            control.listen_addr(),
            &effective.knock_listen,
            server_url.as_deref(),
        );

        let Some(final_server_url) = server_url.or_else(|| knock_url.clone()) else {
            return Err(AppError::NotFound("Not found".to_string()));
        };
        let final_knock_url = knock_url.unwrap_or_else(|| final_server_url.clone());

        Ok(WellKnownServerBeeResponse {
            service: "serverbee-server".to_string(),
            version: serverbee_common::constants::VERSION.to_string(),
            discovery_enabled: true,
            server_url: final_server_url,
            knock_url: final_knock_url,
        })
    }

    pub async fn handle_knock(
        &self,
        state: &AppState,
        peer_addr: SocketAddr,
        req: TailscaleKnockRequest,
    ) -> Result<TailscaleKnockResponse, KnockHttpError> {
        let effective = state.tailscale_control.effective_config(&state.db).await?;
        if !effective.discovery_enabled {
            return Err(AppError::NotFound("Tailscale discovery is disabled".to_string()).into());
        }

        let peer = canonical_socket_addr(peer_addr);
        if !is_tailscale_ip(peer.ip()) {
            return Err(AppError::Forbidden(
                "Tailscale knock requires a direct Tailnet connection".to_string(),
            )
            .into());
        }

        let source_ip = peer.ip().to_string();
        if let Err(retry_after) = self.check_knock_rate(&source_ip) {
            return Err(KnockHttpError::RateLimited {
                retry_after,
                message: format!(
                    "Tailscale knock rate limit exceeded ({KNOCK_RATE_MAX_REQUESTS} requests per {KNOCK_RATE_WINDOW_SECS}s)"
                ),
            });
        }

        let whois = fetch_local_whois(&effective.socket_path, peer)
            .await
            .map_err(map_whois_error)?;
        let identity = extract_verified_identity(&whois, peer)?;

        let prepared_token = state
            .agent_authority
            .prepare_tailscale_knock_token(&req.proposed_run_token)
            .await?;
        let sas_code = derive_tailscale_sas(&identity.verified_ip, &req.proposed_run_token);
        let TailscaleKnockRequest {
            proposed_run_token,
            os,
            arch,
            agent_version,
            capabilities,
        } = req;
        drop(proposed_run_token);
        let probe = probe_local_tailscaled_full(&effective.socket_path).await;
        let server_url = state
            .tailscale_control
            .resolve_server_tailnet_url_with_local(&effective, probe.status.as_ref())
            .await;

        if let Some(matched_server_id) = prepared_token.already_approved_server_id() {
            return Ok(TailscaleKnockResponse {
                knock_id: String::new(),
                knock_secret: String::new(),
                sas_code,
                verified_ip: identity.verified_ip,
                expires_at: Utc::now().to_rfc3339(),
                poll_interval_secs: KNOCK_POLL_INTERVAL_SECS,
                already_approved: true,
                server_id: Some(matched_server_id.as_str().to_string()),
                server_url,
            });
        }

        let servers = ServerService::list_servers(&state.db).await?;
        let conflict = find_matching_server_by_identity(
            identity.tailscale_ipv4.as_deref(),
            identity.tailscale_ipv6.as_deref(),
            identity.dns_name.as_deref(),
            &identity.hostname,
            &servers,
        );
        let conflict_server_id = conflict.map(|s| s.id.clone());
        let conflict_server_name = conflict.map(|s| s.name.clone());

        let tailscale_tailnet = probe
            .status
            .as_ref()
            .and_then(resolve_local_tailnet_name)
            .or_else(|| {
                identity
                    .dns_name
                    .as_deref()
                    .and_then(|d| d.split_once('.').map(|(_, rest)| rest.to_string()))
            });

        let knock_secret = generate_knock_secret();
        let knock_secret_sha256: [u8; 32] = Sha256::digest(knock_secret.as_bytes()).into();
        let now = Utc::now();
        let expires_at = now + chrono::Duration::seconds(effective.knock_ttl_secs as i64);

        let (knock_id, pending_count, replaced_notify) = {
            let mut guard = self.knocks.write().await;
            prune_knocks(&mut guard, now);

            let existing_id = guard
                .values()
                .find(|entry| {
                    entry.stable_id == identity.stable_id
                        && matches!(entry.state, KnockState::Pending)
                        && now < entry.expires_at
                })
                .map(|entry| entry.knock_id.clone());

            let same_existing = existing_id.as_ref().is_some_and(|id| {
                guard.get(id).is_some_and(|entry| {
                    entry.prepared_token.same_token(&prepared_token)
                        && entry.sas_code == sas_code
                })
            });

            let mut replaced_notify: Option<Arc<Notify>> = None;
            let knock_id = if same_existing {
                let existing_id = existing_id.expect("checked above");
                if let Some(entry) = guard.get_mut(&existing_id) {
                    entry.hostname = identity.hostname;
                    entry.dns_name = identity.dns_name;
                    entry.tailscale_ipv4 = identity.tailscale_ipv4;
                    entry.tailscale_ipv6 = identity.tailscale_ipv6;
                    entry.tailscale_tailnet = tailscale_tailnet;
                    entry.remote_addr = source_ip;
                    entry.os = clean_opt(os);
                    entry.arch = clean_opt(arch);
                    entry.agent_version = clean_opt(agent_version);
                    entry.capabilities = capabilities;
                    entry.tags = identity.tags;
                    entry.user_login = identity.user_login;
                    entry.user_display_name = identity.user_display_name;
                    entry.knock_secret_sha256 = knock_secret_sha256;
                    entry.expires_at = expires_at;
                    entry.conflict_server_id = conflict_server_id;
                    entry.conflict_server_name = conflict_server_name;
                }
                existing_id
            } else {
                if let Some(old_id) = existing_id
                    && let Some(old_entry) = guard.remove(&old_id)
                {
                    replaced_notify = Some(old_entry.notify);
                }
                let active_pending = guard
                    .values()
                    .filter(|e| matches!(e.state, KnockState::Pending) && now < e.expires_at)
                    .count();
                if active_pending >= effective.knock_max_pending {
                    return Err(AppError::TooManyRequests(
                        "Tailscale discovery inbox is full; try again later".to_string(),
                    )
                    .into());
                }
                let new_id = Uuid::new_v4().to_string();
                guard.insert(
                    new_id.clone(),
                    StoredKnock {
                        knock_id: new_id.clone(),
                        stable_id: identity.stable_id,
                        hostname: identity.hostname,
                        dns_name: identity.dns_name,
                        tailscale_ipv4: identity.tailscale_ipv4,
                        tailscale_ipv6: identity.tailscale_ipv6,
                        tailscale_tailnet,
                        remote_addr: source_ip,
                        os: clean_opt(os),
                        arch: clean_opt(arch),
                        agent_version: clean_opt(agent_version),
                        capabilities,
                        tags: identity.tags,
                        user_login: identity.user_login,
                        user_display_name: identity.user_display_name,
                        prepared_token,
                        sas_code: sas_code.clone(),
                        knock_secret_sha256,
                        created_at: now,
                        expires_at,
                        conflict_server_id,
                        conflict_server_name,
                        state: KnockState::Pending,
                        notify: Arc::new(Notify::new()),
                    },
                );
                new_id
            };

            let pending_count = guard
                .values()
                .filter(|e| matches!(e.state, KnockState::Pending) && now < e.expires_at)
                .count();
            (knock_id, pending_count, replaced_notify)
        };

        if let Some(old_notify) = replaced_notify {
            old_notify.notify_waiters();
        }

        let _ = state
            .browser_tx
            .send(BrowserMessage::TailscaleDiscoveryChanged { pending_count });

        Ok(TailscaleKnockResponse {
            knock_id,
            knock_secret,
            sas_code,
            verified_ip: identity.verified_ip,
            expires_at: expires_at.to_rfc3339(),
            poll_interval_secs: KNOCK_POLL_INTERVAL_SECS,
            already_approved: false,
            server_id: None,
            server_url,
        })
    }

    pub async fn wait_for_knock(
        &self,
        state: &AppState,
        peer_addr: SocketAddr,
        knock_id: &str,
        bearer_secret: &str,
        timeout_secs: u64,
    ) -> Result<TailscaleKnockWaitResponse, AppError> {
        let effective = state.tailscale_control.effective_config(&state.db).await?;
        if !effective.discovery_enabled {
            return Err(AppError::NotFound("Tailscale discovery is disabled".to_string()));
        }

        let peer = canonical_socket_addr(peer_addr);
        if !is_tailscale_ip(peer.ip()) {
            return Err(AppError::Forbidden(
                "Tailscale knock wait requires a direct Tailnet connection".to_string(),
            ));
        }

        let whois = fetch_local_whois(&effective.socket_path, peer)
            .await
            .map_err(map_whois_error)?;
        let identity = extract_verified_identity(&whois, peer)?;
        let secret_hash: [u8; 32] = Sha256::digest(bearer_secret.as_bytes()).into();

        let (notify, expires_at) = {
            let guard = self.knocks.read().await;
            let entry = guard
                .get(knock_id)
                .ok_or_else(|| AppError::NotFound("Tailscale knock not found".to_string()))?;

            if entry.stable_id != identity.stable_id {
                return Err(AppError::Forbidden(
                    "Tailscale WhoIs identity does not match knock".to_string(),
                ));
            }
            if !constant_time_eq_32(&secret_hash, &entry.knock_secret_sha256) {
                return Err(AppError::Unauthorized);
            }

            if let Some(immediate) = project_wait_response(entry, Utc::now()) {
                return Ok(immediate);
            }
            (entry.notify.clone(), entry.expires_at)
        };

        let clamped_secs = timeout_secs.min(KNOCK_WAIT_MAX_TIMEOUT_SECS);
        if clamped_secs > 0 {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let guard = self.knocks.read().await;
                if let Some(entry) = guard.get(knock_id)
                    && let Some(immediate) = project_wait_response(entry, Utc::now())
                {
                    return Ok(immediate);
                }
            }

            let now = Utc::now();
            if now < expires_at {
                let remaining = (expires_at - now)
                    .to_std()
                    .unwrap_or_else(|_| Duration::from_secs(0));
                let wait_dur = Duration::from_secs(clamped_secs).min(remaining);
                let _ = tokio::time::timeout(wait_dur, notified).await;
            }
        }

        let guard = self.knocks.read().await;
        let entry = guard
            .get(knock_id)
            .ok_or_else(|| AppError::NotFound("Tailscale knock not found".to_string()))?;
        Ok(
            project_wait_response(entry, Utc::now()).unwrap_or(TailscaleKnockWaitResponse {
                status: "pending".to_string(),
                expires_at: Some(entry.expires_at.to_rfc3339()),
                server_id: None,
                server_url: None,
                reason: None,
            }),
        )
    }

    pub async fn list_discoveries(
        &self,
        state: &AppState,
    ) -> Result<TailscaleDiscoveryListResponse, AppError> {
        let effective = state.tailscale_control.effective_config(&state.db).await?;
        let now = Utc::now();
        let mut items: Vec<(DateTime<Utc>, TailscaleDiscoveryItem)> = {
            let mut guard = self.knocks.write().await;
            prune_knocks(&mut guard, now);
            guard
                .values()
                .filter(|entry| {
                    matches!(entry.state, KnockState::Pending) && now < entry.expires_at
                })
                .map(|entry| {
                    let conflict_server_online = entry
                        .conflict_server_id
                        .as_deref()
                        .is_some_and(|id| state.agent_manager.is_online(id));
                    (
                        entry.created_at,
                        TailscaleDiscoveryItem {
                            knock_id: entry.knock_id.clone(),
                            stable_id: entry.stable_id.clone(),
                            hostname: entry.hostname.clone(),
                            dns_name: entry.dns_name.clone(),
                            tailscale_ipv4: entry.tailscale_ipv4.clone(),
                            tailscale_ipv6: entry.tailscale_ipv6.clone(),
                            remote_addr: entry.remote_addr.clone(),
                            os: entry.os.clone(),
                            arch: entry.arch.clone(),
                            agent_version: entry.agent_version.clone(),
                            capabilities: entry.capabilities,
                            tags: entry.tags.clone(),
                            user_login: entry.user_login.clone(),
                            user_display_name: entry.user_display_name.clone(),
                            sas_code: entry.sas_code.clone(),
                            created_at: entry.created_at.to_rfc3339(),
                            expires_at: entry.expires_at.to_rfc3339(),
                            conflict_server_id: entry.conflict_server_id.clone(),
                            conflict_server_name: entry.conflict_server_name.clone(),
                            conflict_server_online,
                        },
                    )
                })
                .collect()
        };

        items.sort_by_key(|a| std::cmp::Reverse(a.0));

        Ok(TailscaleDiscoveryListResponse {
            discovery_enabled: effective.discovery_enabled,
            items: items.into_iter().map(|(_, item)| item).collect(),
        })
    }

    pub async fn approve_knock(
        &self,
        state: &AppState,
        actor_id: &str,
        knock_id: &str,
        req: ApproveTailscaleKnockRequest,
        reject_on_conflict: bool,
    ) -> Result<ApproveTailscaleKnockResponse, AppError> {
        let mode = req.mode.trim().to_string();
        if mode != "create_new" && mode != "re_enroll" {
            return Err(AppError::Validation(
                "mode must be 'create_new' or 're_enroll'".to_string(),
            ));
        }

        let target_server_id = if mode == "re_enroll" {
            let raw = req
                .target_server_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::Validation(
                        "target_server_id is required when mode is 're_enroll'".to_string(),
                    )
                })?;
            Some(ServerId::parse(raw).map_err(AppError::Validation)?)
        } else {
            None
        };

        let snapshot = {
            let now = Utc::now();
            let mut guard = self.knocks.write().await;
            prune_knocks(&mut guard, now);
            let entry = guard
                .get_mut(knock_id)
                .ok_or_else(|| AppError::NotFound("Tailscale discovery knock not found".to_string()))?;

            match entry.state {
                KnockState::Approved { .. } | KnockState::Rejected { .. } => {
                    return Err(AppError::Domain {
                        status: StatusCode::GONE,
                        code: "KNOCK_ALREADY_DECIDED",
                        message: "Tailscale discovery knock was already decided".to_string(),
                        details: None,
                    });
                }
                KnockState::Approving => {
                    return Err(AppError::Conflict(
                        "Tailscale discovery knock is currently being processed".to_string(),
                    ));
                }
                KnockState::Pending => {
                    if now >= entry.expires_at {
                        return Err(AppError::Domain {
                            status: StatusCode::GONE,
                            code: "KNOCK_EXPIRED",
                            message: "Tailscale discovery knock has expired".to_string(),
                            details: None,
                        });
                    }
                    if reject_on_conflict && entry.conflict_server_id.is_some() {
                        return Err(AppError::Conflict(
                            "conflict_requires_explicit_choice".to_string(),
                        ));
                    }
                    if let Some(expected_sas) = req
                        .expected_sas_code
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && !entry.sas_code.eq_ignore_ascii_case(expected_sas)
                    {
                        return Err(AppError::Conflict(
                            "Tailscale discovery knock SAS verification code does not match"
                                .to_string(),
                        ));
                    }
                    entry.state = KnockState::Approving;
                }
            }

            (
                entry.stable_id.clone(),
                entry.hostname.clone(),
                entry.dns_name.clone(),
                entry.tailscale_ipv4.clone(),
                entry.tailscale_ipv6.clone(),
                entry.tailscale_tailnet.clone(),
                entry.remote_addr.clone(),
                entry.prepared_token.clone(),
                entry.expires_at,
                entry.notify.clone(),
            )
        };

        let (
            stable_id,
            hostname,
            dns_name,
            tailscale_ipv4,
            tailscale_ipv6,
            tailscale_tailnet,
            remote_addr,
            prepared_token,
            expires_at,
            notify,
        ) = snapshot;

        let metadata = TailscaleServerMetadata {
            tailscale_ipv4,
            tailscale_ipv6,
            tailscale_dns_name: dns_name,
            tailscale_tailnet,
            remote_addr: Some(remote_addr),
        };

        let outcome: Result<(String, String), AppError> = async {
            if mode == "create_new" {
                let server_name = req
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&hostname)
                    .to_string();
                let source_str = truncate_source(&format!("tailscale:knock:{stable_id}"));
                let source = RequestSource::parse(source_str)
                    .map_err(|e| AppError::Internal(format!("invalid request source: {e}")))?;

                state
                    .server_onboarding
                    .onboard_from_tailscale_knock(OnboardFromTailscaleKnock {
                        actor_id: actor_id.to_string(),
                        source,
                        profile: ServerProfile {
                            renewal: None,
                            name: server_name,
                            group_id: req.group_id,
                            tags: req.tags,
                            remark: req.remark,
                            public_remark: None,
                            price: None,
                            currency: None,
                            billing_cycle: None,
                            billing_start_day: None,
                            expired_at: None,
                            traffic_limit: None,
                            traffic_limit_type: None,
                        },
                        prepared_token,
                        metadata,
                        knock_id: knock_id.to_string(),
                        expires_at,
                    })
                    .await
                    .map(|(id, name)| (id.into_inner(), name))
                    .map_err(map_onboarding_error)
            } else {
                let server_id = target_server_id.expect("validated above");
                let source_str = truncate_source(&format!("tailscale:knock-reenroll:{stable_id}"));
                let source = RequestSource::parse(source_str)
                    .map_err(|e| AppError::Internal(format!("invalid request source: {e}")))?;
                let receipt = state
                    .agent_authority
                    .admit_verified_tailscale_knock_reenroll(AdmitTailscaleKnock {
                        server_id: server_id.clone(),
                        prepared_token,
                        metadata,
                        actor: Actor::User {
                            id: actor_id.to_string(),
                        },
                        source,
                        knock_id: knock_id.to_string(),
                        expires_at,
                    })
                    .await
                    .map_err(|err| match err {
                        ClaimError::Rejected => {
                            AppError::Conflict("Tailscale knock re-enrollment rejected".to_string())
                        }
                        ClaimError::Store(e) => e,
                    })?;

                let server_name = server::Entity::find_by_id(receipt.server_id.as_str())
                    .one(&state.db)
                    .await
                    .ok()
                    .flatten()
                    .map(|s| s.name)
                    .unwrap_or_else(|| hostname.clone());
                Ok((receipt.server_id.into_inner(), server_name))
            }
        }
        .await;

        let (server_id, server_name) = match outcome {
            Ok(pair) => pair,
            Err(err) => {
                let mut guard = self.knocks.write().await;
                if let Some(entry) = guard.get_mut(knock_id)
                    && matches!(entry.state, KnockState::Approving)
                {
                    entry.state = KnockState::Pending;
                }
                return Err(err);
            }
        };

        let server_url = match state.tailscale_control.effective_config(&state.db).await {
            Ok(effective) => {
                state
                    .tailscale_control
                    .resolve_server_tailnet_url(&effective)
                    .await
            }
            Err(err) => {
                tracing::warn!(
                    knock_id = %knock_id,
                    server_id = %server_id,
                    error = %err,
                    "Failed to resolve Tailscale server URL after knock approval commit"
                );
                None
            }
        };

        let pending_count = {
            let now = Utc::now();
            let mut guard = self.knocks.write().await;
            if let Some(entry) = guard.get_mut(knock_id) {
                entry.state = KnockState::Approved {
                    server_id: server_id.clone(),
                    server_url,
                    decided_at: now,
                };
            }
            guard
                .values()
                .filter(|e| matches!(e.state, KnockState::Pending) && now < e.expires_at)
                .count()
        };

        notify.notify_waiters();
        let _ = state.browser_tx.send(BrowserMessage::ServerCatalogChanged {
            server_ids: vec![server_id.clone()],
        });
        let _ = state
            .browser_tx
            .send(BrowserMessage::TailscaleDiscoveryChanged { pending_count });

        Ok(ApproveTailscaleKnockResponse {
            knock_id: knock_id.to_string(),
            server_id,
            server_name,
            mode,
        })
    }

    pub async fn batch_approve_knocks(
        &self,
        state: &AppState,
        actor_id: &str,
        req: BatchApproveTailscaleKnocksRequest,
    ) -> Result<BatchApproveTailscaleKnocksResponse, AppError> {
        let mut approved = Vec::new();
        let mut failed = Vec::new();

        for knock_id in req.knock_ids {
            let single = ApproveTailscaleKnockRequest {
                mode: "create_new".to_string(),
                target_server_id: None,
                name: None,
                group_id: req.group_id.clone(),
                tags: req.tags.clone(),
                remark: None,
                expected_sas_code: None,
            };
            match self
                .approve_knock(state, actor_id, &knock_id, single, true)
                .await
            {
                Ok(res) => approved.push(res),
                Err(err) => {
                    let reason = err
                        .audit_reason()
                        .unwrap_or("approval_failed")
                        .to_string();
                    failed.push(BatchApproveFailure { knock_id, reason });
                }
            }
        }

        Ok(BatchApproveTailscaleKnocksResponse { approved, failed })
    }

    pub async fn reject_knock(
        &self,
        state: &AppState,
        knock_id: &str,
        req: RejectTailscaleKnockRequest,
    ) -> Result<RejectTailscaleKnockResponse, AppError> {
        let reason = clean_opt(req.reason);
        let (notify, pending_count) = {
            let now = Utc::now();
            let mut guard = self.knocks.write().await;
            prune_knocks(&mut guard, now);
            let entry = guard
                .get_mut(knock_id)
                .ok_or_else(|| AppError::NotFound("Tailscale discovery knock not found".to_string()))?;

            match entry.state {
                KnockState::Approved { .. } | KnockState::Rejected { .. } => {
                    return Err(AppError::Domain {
                        status: StatusCode::GONE,
                        code: "KNOCK_ALREADY_DECIDED",
                        message: "Tailscale discovery knock was already decided".to_string(),
                        details: None,
                    });
                }
                KnockState::Approving => {
                    return Err(AppError::Conflict(
                        "Tailscale discovery knock is currently being processed".to_string(),
                    ));
                }
                KnockState::Pending => {
                    if now >= entry.expires_at {
                        return Err(AppError::Domain {
                            status: StatusCode::GONE,
                            code: "KNOCK_EXPIRED",
                            message: "Tailscale discovery knock has expired".to_string(),
                            details: None,
                        });
                    }
                    entry.state = KnockState::Rejected {
                        reason,
                        decided_at: now,
                    };
                }
            }

            let notify = entry.notify.clone();
            let pending_count = guard
                .values()
                .filter(|e| matches!(e.state, KnockState::Pending) && now < e.expires_at)
                .count();
            (notify, pending_count)
        };

        notify.notify_waiters();
        let _ = state
            .browser_tx
            .send(BrowserMessage::TailscaleDiscoveryChanged { pending_count });

        Ok(RejectTailscaleKnockResponse {
            knock_id: knock_id.to_string(),
            rejected: true,
        })
    }

    pub async fn configure_local_serve(
        &self,
        db: &sea_orm::DatabaseConnection,
        control: &TailscaleControlService,
        req: ConfigureLocalTailscaleServeRequest,
    ) -> Result<ConfigureLocalTailscaleServeResponse, AppError> {
        let effective = control.effective_config(db).await?;
        let listen_port = extract_listen_port(control.listen_addr());
        let fallback_command = format!("tailscale serve --bg http://127.0.0.1:{listen_port}");

        let Some(socket_path) = detect_local_socket(&effective.socket_path) else {
            return Err(AppError::BadRequest(
                "tailscaled socket not found".to_string(),
            ));
        };

        if !probe_local_socket_writable(&socket_path).await {
            return Err(AppError::Forbidden(
                "Insufficient permissions on tailscaled.sock; remove ':ro' from Docker volume mount or run 'sudo tailscale set --operator=<user>'"
                    .to_string(),
            ));
        }

        let probe = probe_local_tailscaled_full(&socket_path).await;
        let Some(status) = probe.status.as_ref() else {
            return Err(AppError::BadGateway(
                probe
                    .error
                    .unwrap_or_else(|| "Unable to read local tailscaled status".to_string()),
            ));
        };
        if status.backend_state != "Running" {
            return Err(AppError::Validation(format!(
                "Local tailscaled is not running (state: {})",
                status.backend_state
            )));
        }

        let cert_domains = normalize_cert_domains(&status.cert_domains);
        if cert_domains.is_empty() {
            return Err(AppError::Validation(
                "https_certs_unavailable: Enable MagicDNS and HTTPS Certificates in Tailscale Admin Console -> DNS"
                    .to_string(),
            ));
        }

        let self_dns = status
            .self_node
            .as_ref()
            .map(|s| s.dns_name.trim().trim_end_matches('.'))
            .filter(|s| !s.is_empty());
        let cert_domain = self_dns
            .and_then(|dns| {
                cert_domains
                    .iter()
                    .find(|d| d.eq_ignore_ascii_case(dns))
                    .cloned()
            })
            .unwrap_or_else(|| cert_domains[0].clone());

        let host_key = format!("{cert_domain}:443");
        let proxy_target = format!("http://127.0.0.1:{listen_port}");

        let mut updated = false;
        for attempt in 0..2 {
            let Some((get_code, get_headers, get_body)) = localapi_request_with_headers(
                &socket_path,
                "GET",
                "/localapi/v0/serve-config",
                &[],
                None,
                Duration::from_secs(3),
            )
            .await
            else {
                return Err(AppError::BadGateway(
                    "Unable to communicate with local tailscaled socket".to_string(),
                ));
            };

            match get_code {
                200..=299 => {}
                401 | 403 => {
                    return Err(AppError::Forbidden(
                        "Insufficient permissions on tailscaled.sock; remove ':ro' from Docker volume mount or run 'sudo tailscale set --operator=<user>'"
                            .to_string(),
                    ));
                }
                code => {
                    return Err(AppError::BadGateway(format!(
                        "tailscaled serve-config read failed (HTTP {code}): {}",
                        get_body.trim()
                    )));
                }
            }

            let etag = get_headers.get("etag").cloned();
            let mut serve_cfg = parse_serve_config_object(&get_body)?;
            apply_serve_https_rmw(
                &mut serve_cfg,
                &host_key,
                &proxy_target,
                listen_port,
                req.enable,
            )?;
            let serialized = serde_json::to_string(&serve_cfg).map_err(|e| {
                AppError::Internal(format!("Failed to serialize Tailscale serve config: {e}"))
            })?;

            let extra_headers: Vec<(&str, &str)> = match etag.as_deref() {
                Some(tag) if !tag.is_empty() => vec![("If-Match", tag)],
                _ => Vec::new(),
            };

            let Some((post_code, _, post_body)) = localapi_request_with_headers(
                &socket_path,
                "POST",
                "/localapi/v0/serve-config",
                &extra_headers,
                Some(&serialized),
                Duration::from_secs(5),
            )
            .await
            else {
                return Err(AppError::BadGateway(
                    "Unable to communicate with local tailscaled socket".to_string(),
                ));
            };

            match post_code {
                200..=299 => {
                    updated = true;
                    break;
                }
                401 | 403 => {
                    return Err(AppError::Forbidden(
                        "Insufficient permissions on tailscaled.sock; remove ':ro' from Docker volume mount or run 'sudo tailscale set --operator=<user>'"
                            .to_string(),
                    ));
                }
                412 if attempt == 0 => {
                    continue;
                }
                412 => {
                    return Err(AppError::Conflict(
                        "Tailscale serve config changed concurrently; please retry".to_string(),
                    ));
                }
                code => {
                    return Err(AppError::BadGateway(format!(
                        "tailscaled serve-config update failed (HTTP {code}): {}",
                        post_body.trim()
                    )));
                }
            }
        }

        if !updated {
            return Err(AppError::BadGateway(
                "tailscaled serve-config update did not complete".to_string(),
            ));
        }

        control.invalidate_cache().await;
        let refreshed_probe = probe_local_tailscaled_full(&socket_path).await;
        let server_tailnet_url = control
            .resolve_server_tailnet_url_with_local(&effective, refreshed_probe.status.as_ref())
            .await;

        let message = if req.enable {
            format!("Tailscale HTTPS Serve enabled at https://{cert_domain}")
        } else {
            format!("Tailscale HTTPS Serve disabled for {cert_domain}")
        };

        Ok(ConfigureLocalTailscaleServeResponse {
            serve_https_active: req.enable,
            server_tailnet_url,
            cert_domain: Some(cert_domain),
            fallback_command,
            message,
        })
    }

    pub async fn generate_bare_metal_script(
        &self,
        state: &AppState,
        actor_id: &str,
        req: GenerateBareMetalScriptRequest,
    ) -> Result<GenerateBareMetalScriptResponse, AppError> {
        let effective = state.tailscale_control.effective_config(&state.db).await?;
        if !effective.is_control_configured() {
            return Err(AppError::Validation(
                "control_api_not_configured: Configure Tailscale or Headscale control plane credentials in Settings -> Tailscale first"
                    .to_string(),
            ));
        }

        let probe = probe_local_tailscaled_full(&effective.socket_path).await;
        let tailnet_server_url_raw = state
            .tailscale_control
            .resolve_server_tailnet_url_with_local(&effective, probe.status.as_ref())
            .await
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| {
                AppError::Validation(
                    "No Tailnet server URL available; set preferred_server_url in Settings -> Tailscale or ensure local tailscaled is running"
                        .to_string(),
                )
            })?;
        let tailnet_server_url = validate_preferred_server_url(&tailnet_server_url_raw)?;
        if tailnet_server_url.is_empty() {
            return Err(AppError::Validation(
                "No Tailnet server URL available; set preferred_server_url in Settings -> Tailscale or ensure local tailscaled is running"
                    .to_string(),
            ));
        }

        let install_script_url = resolve_install_script_url(&effective.ssh_install_script_url)?;

        let onboarding_mode = req.onboarding_mode.trim().to_ascii_lowercase();
        if onboarding_mode != "knock" && onboarding_mode != "offer" {
            return Err(AppError::Validation(
                "onboarding_mode must be 'knock' or 'offer'".to_string(),
            ));
        }

        let hostname = match req.hostname.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => Some(validate_rfc1123_hostname(raw)?),
            _ => None,
        };

        let requested_tags = validate_tailscale_acl_tags(&req.tags)?;
        let tags = if requested_tags.is_empty() {
            validate_tailscale_acl_tags(&effective.bare_metal_default_tags)?
        } else {
            requested_tags
        };

        if effective.provider == "tailscale" && effective.auth_mode == "oauth" && tags.is_empty() {
            return Err(AppError::Validation(
                "tag_owners_required: Tailscale OAuth clients require at least one ACL tag (e.g. tag:serverbee-agent)"
                    .to_string(),
            ));
        }

        let capabilities = validate_capabilities(req.capabilities.as_deref())?;

        let offer_plan = if onboarding_mode == "offer" {
            let server_name = req
                .server_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| hostname.clone())
                .ok_or_else(|| {
                    AppError::Validation(
                        "server_name or hostname is required when onboarding_mode is 'offer'"
                            .to_string(),
                    )
                })?;
            if server_name.len() > 128 || server_name.chars().any(char::is_control) {
                return Err(AppError::Validation(
                    "server_name must be 1-128 non-control characters".to_string(),
                ));
            }
            let server_tags = validate_tags(&req.server_tags)?;
            let servers = ServerService::list_servers(&state.db).await?;
            if state.config.auth.max_servers > 0
                && servers.len() >= state.config.auth.max_servers as usize
            {
                return Err(AppError::Conflict(format!(
                    "Server limit reached ({}). Delete unused servers or increase max_servers in config.",
                    state.config.auth.max_servers
                )));
            }
            Some((
                server_name,
                clean_opt(req.group_id),
                server_tags,
                clean_opt(req.remark),
            ))
        } else {
            None
        };

        let (minted, expires_at) = state
            .tailscale_control
            .mint_bare_metal_preauth_key(&effective, &tags, probe.status.as_ref())
            .await?;

        let (server_id, enrollment_code) = if let Some((server_name, group_id, server_tags, remark)) =
            offer_plan
        {
            let request_id =
                OnboardingRequestId::parse(format!("ts-bare-metal-{}", Uuid::new_v4()))
                    .map_err(AppError::BadRequest)?;
            let source = RequestSource::parse("tailscale:bare-metal".to_string())
                .map_err(|e| AppError::Internal(format!("invalid request source: {e}")))?;
            let input = OnboardServer {
                actor_id: actor_id.to_string(),
                request_id,
                source,
                profile: ServerProfile {
                    renewal: None,
                    name: server_name,
                    group_id,
                    tags: server_tags,
                    remark,
                    public_remark: None,
                    price: None,
                    currency: None,
                    billing_cycle: None,
                    billing_start_day: None,
                    expired_at: None,
                    traffic_limit: None,
                    traffic_limit_type: None,
                },
                offer_ttl: OfferTtl::default_ttl(),
            };
            match state
                .server_onboarding
                .onboard(input)
                .await
                .map_err(map_onboarding_error)?
            {
                OnboardingResult::Created {
                    server_id,
                    enrollment,
                } => {
                    let sid = server_id.into_inner();
                    let _ = state.browser_tx.send(BrowserMessage::ServerCatalogChanged {
                        server_ids: vec![sid.clone()],
                    });
                    (Some(sid), Some(enrollment.code.expose().to_string()))
                }
                OnboardingResult::Replayed { .. } => {
                    return Err(AppError::Conflict(
                        "onboarding_request_id was already used with different input".to_string(),
                    ));
                }
            }
        } else {
            (None, None)
        };

        let login_server = if effective.provider == "headscale" {
            Some(effective.api_base_url.trim().trim_end_matches('/'))
        } else {
            None
        };

        let command = build_bare_metal_command(
            &minted.key,
            login_server,
            hostname.as_deref(),
            &install_script_url,
            &tailnet_server_url,
            enrollment_code.as_deref(),
            &capabilities,
        );

        Ok(GenerateBareMetalScriptResponse {
            command,
            expires_at,
            onboarding_mode,
            provider: effective.provider,
            server_id,
            tailnet_server_url,
            auth_key_id: minted.id,
            tags,
        })
    }

    pub async fn create_companion_pairing(
        &self,
        state: &AppState,
        user_id: &str,
    ) -> Result<TailscaleCompanionPairingResponse, AppError> {
        let effective = state.tailscale_control.effective_config(&state.db).await?;
        let probe = probe_local_tailscaled_full(&effective.socket_path).await;
        let server_url = state
            .tailscale_control
            .resolve_server_tailnet_url_with_local(&effective, probe.status.as_ref())
            .await
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| AppError::Validation("No Tailnet server URL available".to_string()))?;

        let tailnet_name = probe
            .status
            .as_ref()
            .and_then(resolve_local_tailnet_name)
            .or_else(|| {
                let t = effective.tailnet.trim();
                (!t.is_empty() && t != "-").then(|| t.to_string())
            });

        let (code, expires_in_secs) =
            crate::router::api::mobile::issue_mobile_pair_code(state, user_id).await?;

        #[derive(Serialize)]
        struct CompanionQrPayload<'a> {
            r#type: &'static str,
            server_url: &'a str,
            code: &'a str,
        }

        let qr_payload = serde_json::to_string(&CompanionQrPayload {
            r#type: "serverbee_pair",
            server_url: &server_url,
            code: &code,
        })
        .map_err(|e| AppError::Internal(format!("Failed to serialize pairing QR payload: {e}")))?;

        let https_ready = server_url.to_ascii_lowercase().starts_with("https://");
        let ats_warning = (!https_ready).then(|| "http_only_ats_blocked".to_string());

        Ok(TailscaleCompanionPairingResponse {
            code,
            expires_in_secs,
            server_url,
            qr_payload,
            https_ready,
            ats_warning,
            tailnet_name,
        })
    }
}

fn normalize_cert_domains(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let cleaned = item.trim().trim_end_matches('.');
        if !cleaned.is_empty() && !out.iter().any(|d: &String| d.eq_ignore_ascii_case(cleaned)) {
            out.push(cleaned.to_string());
        }
    }
    out
}

fn parse_serve_config_object(
    body: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, AppError> {
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Object(map)) => Ok(map),
        Ok(serde_json::Value::Null) => Ok(serde_json::Map::new()),
        Ok(_) => Err(AppError::BadGateway(
            "tailscaled serve-config returned unexpected JSON shape".to_string(),
        )),
        Err(e) => Err(AppError::BadGateway(format!(
            "Failed to parse tailscaled serve-config JSON: {e}"
        ))),
    }
}

fn redact_local_status_for_role(
    mut resp: LocalTailscaleStatusResponse,
    is_admin: bool,
) -> LocalTailscaleStatusResponse {
    if !is_admin {
        resp.auth_url = None;
        resp.socket_path = None;
        resp.serve_can_configure = false;
        resp.serve_fallback_command = None;
    }
    resp
}

fn generate_knock_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(64);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn normalize_serve_host_key(key: &str) -> String {
    let trimmed = key.trim();
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        format!("{}:{}", host.trim_end_matches('.').to_ascii_lowercase(), port)
    } else {
        trimmed.trim_end_matches('.').to_ascii_lowercase()
    }
}

fn is_serverbee_local_proxy(proxy: &str, listen_port: u16) -> bool {
    let normalized = proxy.trim().trim_end_matches('/');
    let expected = [
        format!("http://127.0.0.1:{listen_port}"),
        format!("http://localhost:{listen_port}"),
        format!("http://[::1]:{listen_port}"),
        format!("127.0.0.1:{listen_port}"),
        format!("localhost:{listen_port}"),
        format!("[::1]:{listen_port}"),
    ];
    expected
        .iter()
        .any(|target| normalized.eq_ignore_ascii_case(target))
}

fn apply_serve_https_rmw(
    root: &mut serde_json::Map<String, serde_json::Value>,
    host_key: &str,
    proxy_target: &str,
    listen_port: u16,
    enable: bool,
) -> Result<(), AppError> {
    let target_norm = normalize_serve_host_key(host_key);
    if enable {
        if let Some(serde_json::Value::Object(allow_funnel)) = root.get("AllowFunnel") {
            let funnel_active = allow_funnel.iter().any(|(k, v)| {
                normalize_serve_host_key(k) == target_norm && v.as_bool() == Some(true)
            });
            if funnel_active {
                return Err(AppError::Conflict(format!(
                    "Tailscale Funnel is active on {host_key}; ServerBee refuses to enable HTTPS Serve while Funnel would expose this server publicly. Disable Funnel first."
                )));
            }
        }

        if !matches!(root.get("TCP"), Some(serde_json::Value::Object(_))) {
            root.insert(
                "TCP".to_string(),
                serde_json::Value::Object(serde_json::Map::new()),
            );
        }
        if let Some(serde_json::Value::Object(tcp)) = root.get_mut("TCP") {
            tcp.insert("443".to_string(), serde_json::json!({ "HTTPS": true }));
        }

        if !matches!(root.get("Web"), Some(serde_json::Value::Object(_))) {
            root.insert(
                "Web".to_string(),
                serde_json::Value::Object(serde_json::Map::new()),
            );
        }
        if let Some(serde_json::Value::Object(web)) = root.get_mut("Web") {
            let target_key = web
                .keys()
                .find(|k| normalize_serve_host_key(k) == target_norm)
                .cloned()
                .unwrap_or_else(|| host_key.to_string());
            if !matches!(web.get(&target_key), Some(serde_json::Value::Object(_))) {
                web.insert(
                    target_key.clone(),
                    serde_json::Value::Object(serde_json::Map::new()),
                );
            }
            if let Some(serde_json::Value::Object(host_obj)) = web.get_mut(&target_key) {
                if !matches!(host_obj.get("Handlers"), Some(serde_json::Value::Object(_))) {
                    host_obj.insert(
                        "Handlers".to_string(),
                        serde_json::Value::Object(serde_json::Map::new()),
                    );
                }
                if let Some(serde_json::Value::Object(handlers)) = host_obj.get_mut("Handlers") {
                    handlers.insert(
                        "/".to_string(),
                        serde_json::json!({ "Proxy": proxy_target }),
                    );
                }
            }
        }
    } else {
        let mut any_443_left = false;
        if let Some(serde_json::Value::Object(web)) = root.get_mut("Web") {
            let existing_key = web
                .keys()
                .find(|k| normalize_serve_host_key(k) == target_norm)
                .cloned();
            if let Some(key) = existing_key {
                let mut remove_host = false;
                if let Some(serde_json::Value::Object(host_obj)) = web.get_mut(&key)
                    && let Some(serde_json::Value::Object(handlers)) = host_obj.get_mut("Handlers")
                    && let Some(root_handler) = handlers.get("/")
                {
                    let owned_by_serverbee = root_handler
                        .as_object()
                        .and_then(|obj| obj.get("Proxy"))
                        .and_then(|v| v.as_str())
                        .is_some_and(|proxy| is_serverbee_local_proxy(proxy, listen_port));
                    if !owned_by_serverbee {
                        return Err(AppError::Conflict(format!(
                            "Tailscale Serve root handler '/' on {host_key} does not target ServerBee's local port ({listen_port}) and will not be removed"
                        )));
                    }
                    handlers.remove("/");
                    if handlers.is_empty() {
                        remove_host = true;
                    }
                }
                if remove_host {
                    web.remove(&key);
                }
            }
            any_443_left = web.keys().any(|k| k.ends_with(":443"));
        }

        if !any_443_left
            && let Some(serde_json::Value::Object(tcp)) = root.get_mut("TCP")
        {
            tcp.remove("443");
        }
    }
    Ok(())
}

fn build_bare_metal_command(
    pre_auth_key: &str,
    login_server: Option<&str>,
    hostname: Option<&str>,
    install_script_url: &str,
    tailnet_server_url: &str,
    enrollment_code: Option<&str>,
    capabilities: &[String],
) -> String {
    let mut ts_cmd = format!(
        "(command -v tailscale >/dev/null 2>&1 || curl -fsSL https://tailscale.com/install.sh | sudo sh) && sudo tailscale up --authkey={}",
        escape_posix_single_quoted(pre_auth_key)
    );
    if let Some(server) = login_server
        && !server.is_empty()
    {
        ts_cmd.push_str(&format!(
            " --login-server={}",
            escape_posix_single_quoted(server)
        ));
    }
    if let Some(host) = hostname
        && !host.is_empty()
    {
        ts_cmd.push_str(&format!(" --hostname={}", escape_posix_single_quoted(host)));
    }

    let caps_flag = if capabilities.is_empty() {
        String::new()
    } else {
        format!(
            " --caps {}",
            escape_posix_single_quoted(&capabilities.join(","))
        )
    };

    let agent_cmd = match enrollment_code {
        Some(code) => format!(
            "curl -fsSL {} | sudo sh -s -- agent -y --server-url {} --enrollment-code {}{}",
            escape_posix_single_quoted(install_script_url),
            escape_posix_single_quoted(tailnet_server_url),
            escape_posix_single_quoted(code),
            caps_flag,
        ),
        None => format!(
            "curl -fsSL {} | sudo sh -s -- agent -y --tailscale --server-url {}{}",
            escape_posix_single_quoted(install_script_url),
            escape_posix_single_quoted(tailnet_server_url),
            caps_flag,
        ),
    };

    format!("{ts_cmd} && {agent_cmd}")
}

fn project_wait_response(
    entry: &StoredKnock,
    now: DateTime<Utc>,
) -> Option<TailscaleKnockWaitResponse> {
    match &entry.state {
        KnockState::Approved {
            server_id,
            server_url,
            ..
        } => Some(TailscaleKnockWaitResponse {
            status: "approved".to_string(),
            expires_at: None,
            server_id: Some(server_id.clone()),
            server_url: server_url.clone(),
            reason: None,
        }),
        KnockState::Rejected { reason, .. } => Some(TailscaleKnockWaitResponse {
            status: "rejected".to_string(),
            expires_at: None,
            server_id: None,
            server_url: None,
            reason: reason.clone(),
        }),
        KnockState::Pending | KnockState::Approving => {
            if now >= entry.expires_at {
                Some(TailscaleKnockWaitResponse {
                    status: "expired".to_string(),
                    expires_at: Some(entry.expires_at.to_rfc3339()),
                    server_id: None,
                    server_url: None,
                    reason: None,
                })
            } else {
                None
            }
        }
    }
}

fn prune_knocks(map: &mut HashMap<String, StoredKnock>, now: DateTime<Utc>) {
    map.retain(|_, entry| match &entry.state {
        KnockState::Pending | KnockState::Approving => {
            now - entry.expires_at < chrono::Duration::seconds(EXPIRED_KNOCK_RETENTION_SECS)
        }
        KnockState::Approved { decided_at, .. } | KnockState::Rejected { decided_at, .. } => {
            now - *decided_at < chrono::Duration::seconds(TERMINAL_KNOCK_RETENTION_SECS)
        }
    });
}

fn map_whois_error(err: LocalWhoIsError) -> AppError {
    match err {
        LocalWhoIsError::SocketUnavailable(message) => AppError::Domain {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "SERVICE_UNAVAILABLE",
            message,
            details: None,
        },
        LocalWhoIsError::VerificationFailed(message) => AppError::Forbidden(message),
    }
}

fn map_onboarding_error(error: OnboardingError) -> AppError {
    match error {
        OnboardingError::Invalid(message) => AppError::BadRequest(message),
        OnboardingError::Validation(message) => AppError::Validation(message),
        OnboardingError::LimitReached(limit) => AppError::Conflict(format!(
            "Server limit reached ({limit}). Delete unused servers or increase max_servers in config."
        )),
        OnboardingError::IdempotencyConflict => AppError::Conflict(
            "onboarding_request_id was already used with different input".to_string(),
        ),
        OnboardingError::Store(error) => error,
    }
}

fn extract_verified_identity(
    whois: &LocalWhoIsFull,
    peer: SocketAddr,
) -> Result<VerifiedWhoIsIdentity, AppError> {
    let node = whois
        .node
        .as_ref()
        .ok_or_else(|| AppError::Forbidden("Tailscale WhoIs verification failed".to_string()))?;

    let stable_id = if !node.stable_id.trim().is_empty() {
        node.stable_id.trim().to_string()
    } else if let Some(ref id) = node.id
        && !id.trim().is_empty()
    {
        id.trim().to_string()
    } else if !node.key.trim().is_empty() {
        node.key.trim().to_string()
    } else {
        return Err(AppError::Forbidden(
            "Tailscale WhoIs returned no stable node identity".to_string(),
        ));
    };

    let mut ipv4: Option<String> = None;
    let mut ipv6: Option<String> = None;
    for raw_addr in &node.addresses {
        let bare = raw_addr.trim().split('/').next().unwrap_or("");
        if ipv4.is_none()
            && let Ok(v4) = bare.parse::<Ipv4Addr>()
            && is_cgnat_ipv4(v4)
        {
            ipv4 = Some(v4.to_string());
        }
        if ipv6.is_none()
            && let Ok(v6) = bare.parse::<Ipv6Addr>()
            && is_tailscale_ipv6(v6)
        {
            ipv6 = Some(v6.to_string());
        }
    }

    match peer.ip() {
        IpAddr::V4(v4) if ipv4.is_none() && is_cgnat_ipv4(v4) => ipv4 = Some(v4.to_string()),
        IpAddr::V6(v6) if ipv6.is_none() && is_tailscale_ipv6(v6) => ipv6 = Some(v6.to_string()),
        _ => {}
    }

    let verified_ip = ipv4
        .clone()
        .unwrap_or_else(|| peer.ip().to_string());

    let dns_name = {
        let cleaned = node.name.trim().trim_end_matches('.');
        (!cleaned.is_empty()).then(|| cleaned.to_string())
    };

    let hostname = if !node.computed_name.trim().is_empty() {
        node.computed_name.trim().to_string()
    } else if let Some(ref hi) = node.hostinfo
        && !hi.hostname.trim().is_empty()
    {
        hi.hostname.trim().to_string()
    } else if let Some(ref dns) = dns_name {
        dns.split('.').next().unwrap_or(dns).to_string()
    } else {
        verified_ip.clone()
    };

    let user_login = whois
        .user_profile
        .as_ref()
        .map(|u| u.login_name.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let user_display_name = whois
        .user_profile
        .as_ref()
        .map(|u| u.display_name.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok(VerifiedWhoIsIdentity {
        stable_id,
        hostname,
        dns_name,
        tailscale_ipv4: ipv4,
        tailscale_ipv6: ipv6,
        verified_ip,
        tags: node.tags.clone(),
        user_login,
        user_display_name,
    })
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    std::hint::black_box(diff) == 0
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

fn truncate_source(raw: &str) -> String {
    if raw.len() <= 256 {
        raw.to_string()
    } else {
        raw.chars().take(256).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sas_code_is_deterministic_and_strips_cidr_prefix() {
        let alphabet = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
        let token = "test-run-token-0123456789abcdefghijklmno";
        let sas_plain = derive_tailscale_sas("100.64.0.5", token);
        let sas_cidr = derive_tailscale_sas("100.64.0.5/32", token);
        assert_eq!(sas_plain, sas_cidr);
        assert_eq!(sas_plain.len(), 7);
        assert_eq!(sas_plain.as_bytes()[3], b'-');
        for (idx, b) in sas_plain.bytes().enumerate() {
            if idx == 3 {
                assert_eq!(b, b'-');
            } else {
                assert!(alphabet.contains(&b));
            }
        }
    }
}
