//! Global Tailnet / Headscale Control Plane service, runtime configuration
//! persistence (`configs` key `"tailscale_config"`), SSRF-validated upstream
//! device fetching with short-lived caching, device-to-server auto-linking, and
//! local `tailscaled` Unix socket discovery.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use url::Url;

use crate::config::TailscaleConfig;
use crate::entity::server;
use crate::error::AppError;
use crate::service::auth::{AuthInvalidationEvent, notify_auth_invalidated};
use crate::service::config::ConfigService;
use crate::service::server::ServerService;
use serverbee_common::ssrf;
use serverbee_common::tailscale_types::{is_cgnat_ipv4, is_tailscale_ipv6};

pub const CONFIG_KEY_TAILSCALE: &str = "tailscale_config";
const DEVICE_CACHE_TTL: Duration = Duration::from_secs(30);
const LOCAL_HINT_CACHE_TTL: Duration = Duration::from_secs(30);
const EXPIRING_SOON_DAYS: i64 = 14;

// ---------------------------------------------------------------------------
// Stored & Effective Configuration
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct StoredTailscaleConfig {
    pub enabled: Option<bool>,
    pub provider: Option<String>,
    pub api_base_url: Option<String>,
    pub tailnet: Option<String>,
    pub api_key: Option<String>,
    pub preferred_server_url: Option<String>,
    pub auth_enabled: Option<bool>,
    pub auto_provision_role: Option<String>,
    #[serde(default)]
    pub discovery_enabled: Option<bool>,
    #[serde(default)]
    pub ssh_deploy_enabled: Option<bool>,
    #[serde(default)]
    pub ssh_default_user: Option<String>,
    #[serde(default)]
    pub auth_mode: Option<String>,
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    #[serde(default)]
    pub oauth_client_secret: Option<String>,
    #[serde(default)]
    pub bare_metal_default_tags: Option<Vec<String>>,
    #[serde(default)]
    pub headscale_user: Option<String>,
}

impl std::fmt::Debug for StoredTailscaleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredTailscaleConfig")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("api_base_url", &self.api_base_url)
            .field("tailnet", &self.tailnet)
            .field(
                "api_key",
                &self
                    .api_key
                    .as_ref()
                    .map(|k| if k.is_empty() { "" } else { "<redacted>" }),
            )
            .field("preferred_server_url", &self.preferred_server_url)
            .field("auth_enabled", &self.auth_enabled)
            .field("auto_provision_role", &self.auto_provision_role)
            .field("discovery_enabled", &self.discovery_enabled)
            .field("ssh_deploy_enabled", &self.ssh_deploy_enabled)
            .field("ssh_default_user", &self.ssh_default_user)
            .field("auth_mode", &self.auth_mode)
            .field("oauth_client_id", &self.oauth_client_id)
            .field(
                "oauth_client_secret",
                &self
                    .oauth_client_secret
                    .as_ref()
                    .map(|s| if s.is_empty() { "" } else { "<redacted>" }),
            )
            .field("bare_metal_default_tags", &self.bare_metal_default_tags)
            .field("headscale_user", &self.headscale_user)
            .finish()
    }
}

#[derive(Clone)]
pub struct EffectiveTailscaleConfig {
    pub enabled: bool,
    pub provider: String,
    pub api_base_url: String,
    pub tailnet: String,
    pub api_key: String,
    pub preferred_server_url: String,
    pub socket_path: String,
    pub auth_enabled: bool,
    pub auto_provision_role: String,
    pub discovery_enabled: bool,
    pub knock_listen: String,
    pub knock_ttl_secs: u64,
    pub knock_max_pending: usize,
    pub ssh_deploy_enabled: bool,
    pub ssh_default_user: String,
    pub ssh_connect_timeout_secs: u64,
    pub ssh_deploy_timeout_secs: u64,
    pub ssh_install_script_url: String,
    pub auth_mode: String,
    pub oauth_client_id: String,
    pub oauth_client_secret: String,
    pub bare_metal_default_tags: Vec<String>,
    pub headscale_user: String,
}

impl std::fmt::Debug for EffectiveTailscaleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectiveTailscaleConfig")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("api_base_url", &self.api_base_url)
            .field("tailnet", &self.tailnet)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("preferred_server_url", &self.preferred_server_url)
            .field("socket_path", &self.socket_path)
            .field("auth_enabled", &self.auth_enabled)
            .field("auto_provision_role", &self.auto_provision_role)
            .field("discovery_enabled", &self.discovery_enabled)
            .field("knock_listen", &self.knock_listen)
            .field("knock_ttl_secs", &self.knock_ttl_secs)
            .field("knock_max_pending", &self.knock_max_pending)
            .field("ssh_deploy_enabled", &self.ssh_deploy_enabled)
            .field("ssh_default_user", &self.ssh_default_user)
            .field("ssh_connect_timeout_secs", &self.ssh_connect_timeout_secs)
            .field("ssh_deploy_timeout_secs", &self.ssh_deploy_timeout_secs)
            .field("ssh_install_script_url", &self.ssh_install_script_url)
            .field("auth_mode", &self.auth_mode)
            .field("oauth_client_id", &self.oauth_client_id)
            .field(
                "oauth_client_secret",
                &if self.oauth_client_secret.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("bare_metal_default_tags", &self.bare_metal_default_tags)
            .field("headscale_user", &self.headscale_user)
            .finish()
    }
}

impl EffectiveTailscaleConfig {
    pub fn from_layers(base: &TailscaleConfig, stored: Option<&StoredTailscaleConfig>) -> Self {
        let knock_listen = base.knock_listen.trim().to_string();
        let knock_ttl_secs = base.knock_ttl_secs.clamp(60, 3600);
        let knock_max_pending = base.knock_max_pending.clamp(1, 500);
        let ssh_connect_timeout_secs = base.ssh_connect_timeout_secs.clamp(5, 60);
        let ssh_deploy_timeout_secs = base.ssh_deploy_timeout_secs.clamp(30, 600);
        let ssh_install_script_url = base.ssh_install_script_url.trim().to_string();

        let Some(stored) = stored else {
            let provider = normalize_provider_or_default(&base.provider);
            let auth_mode = normalize_auth_mode_for_provider(&base.auth_mode, &provider);
            return Self {
                enabled: base.enabled,
                provider,
                api_base_url: base.api_base_url.trim().to_string(),
                tailnet: normalize_tailnet_or_default(&base.tailnet),
                api_key: base.api_key.clone(),
                preferred_server_url: base.preferred_server_url.trim().to_string(),
                socket_path: base.socket_path.trim().to_string(),
                auth_enabled: base.auth_enabled,
                auto_provision_role: base.auto_provision_role.trim().to_string(),
                discovery_enabled: base.discovery_enabled,
                knock_listen,
                knock_ttl_secs,
                knock_max_pending,
                ssh_deploy_enabled: base.ssh_deploy_enabled,
                ssh_default_user: normalize_ssh_user_or_default(&base.ssh_default_user),
                ssh_connect_timeout_secs,
                ssh_deploy_timeout_secs,
                ssh_install_script_url,
                auth_mode,
                oauth_client_id: base.oauth_client_id.trim().to_string(),
                oauth_client_secret: base.oauth_client_secret.clone(),
                bare_metal_default_tags: sanitize_acl_tags_lossy(&base.bare_metal_default_tags),
                headscale_user: base.headscale_user.trim().to_string(),
            };
        };

        let provider = normalize_provider_or_default(
            stored.provider.as_deref().unwrap_or(&base.provider),
        );
        let auth_mode = normalize_auth_mode_for_provider(
            stored.auth_mode.as_deref().unwrap_or(&base.auth_mode),
            &provider,
        );

        Self {
            enabled: stored.enabled.unwrap_or(base.enabled),
            provider,
            api_base_url: stored
                .api_base_url
                .as_deref()
                .unwrap_or(&base.api_base_url)
                .trim()
                .to_string(),
            tailnet: normalize_tailnet_or_default(
                stored.tailnet.as_deref().unwrap_or(&base.tailnet),
            ),
            api_key: stored
                .api_key
                .clone()
                .unwrap_or_else(|| base.api_key.clone()),
            preferred_server_url: stored
                .preferred_server_url
                .as_deref()
                .unwrap_or(&base.preferred_server_url)
                .trim()
                .to_string(),
            socket_path: base.socket_path.trim().to_string(),
            auth_enabled: stored.auth_enabled.unwrap_or(base.auth_enabled),
            auto_provision_role: stored
                .auto_provision_role
                .as_deref()
                .unwrap_or(&base.auto_provision_role)
                .trim()
                .to_string(),
            discovery_enabled: stored.discovery_enabled.unwrap_or(base.discovery_enabled),
            knock_listen,
            knock_ttl_secs,
            knock_max_pending,
            ssh_deploy_enabled: stored.ssh_deploy_enabled.unwrap_or(base.ssh_deploy_enabled),
            ssh_default_user: normalize_ssh_user_or_default(
                stored
                    .ssh_default_user
                    .as_deref()
                    .unwrap_or(&base.ssh_default_user),
            ),
            ssh_connect_timeout_secs,
            ssh_deploy_timeout_secs,
            ssh_install_script_url,
            auth_mode,
            oauth_client_id: stored
                .oauth_client_id
                .as_deref()
                .unwrap_or(&base.oauth_client_id)
                .trim()
                .to_string(),
            oauth_client_secret: stored
                .oauth_client_secret
                .clone()
                .unwrap_or_else(|| base.oauth_client_secret.clone()),
            bare_metal_default_tags: sanitize_acl_tags_lossy(
                stored
                    .bare_metal_default_tags
                    .as_deref()
                    .unwrap_or(&base.bare_metal_default_tags),
            ),
            headscale_user: stored
                .headscale_user
                .as_deref()
                .unwrap_or(&base.headscale_user)
                .trim()
                .to_string(),
        }
    }

    pub fn is_control_configured(&self) -> bool {
        if !self.enabled || self.api_base_url.trim().is_empty() {
            return false;
        }
        if self.provider == "tailscale" && self.auth_mode == "oauth" {
            !self.oauth_client_id.trim().is_empty() && !self.oauth_client_secret.trim().is_empty()
        } else {
            !self.api_key.trim().is_empty()
        }
    }

    pub fn to_admin_response(&self) -> TailscaleAdminConfigResponse {
        TailscaleAdminConfigResponse {
            enabled: self.enabled,
            provider: self.provider.clone(),
            api_base_url: self.api_base_url.clone(),
            tailnet: self.tailnet.clone(),
            has_api_key: !self.api_key.trim().is_empty(),
            preferred_server_url: self.preferred_server_url.clone(),
            auth_enabled: self.auth_enabled,
            auto_provision_role: self.auto_provision_role.clone(),
            discovery_enabled: self.discovery_enabled,
            ssh_deploy_enabled: self.ssh_deploy_enabled,
            ssh_default_user: self.ssh_default_user.clone(),
            ssh_install_script_custom: !self.ssh_install_script_url.trim().is_empty(),
            auth_mode: self.auth_mode.clone(),
            oauth_client_id: self.oauth_client_id.clone(),
            has_oauth_client_secret: !self.oauth_client_secret.trim().is_empty(),
            bare_metal_default_tags: self.bare_metal_default_tags.clone(),
            headscale_user: self.headscale_user.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TailnetDeviceItem {
    pub id: String,
    pub name: String,
    pub hostname: String,
    pub os: Option<String>,
    pub addresses: Vec<String>,
    pub authorized: bool,
    pub online: bool,
    pub last_seen: Option<String>,
    pub key_expiry_disabled: bool,
    pub expires: Option<String>,
    pub client_version: Option<String>,
    pub tags: Vec<String>,
    pub matched_server_id: Option<String>,
    pub matched_server_name: Option<String>,
    #[serde(default)]
    pub stable_id: Option<String>,
    #[serde(default)]
    pub ssh_ready: bool,
    #[serde(default)]
    pub ssh_host_keys_count: usize,
    #[serde(default)]
    pub pending_knock_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailnetOverviewResponse {
    pub configured: bool,
    pub provider: String,
    pub tailnet: String,
    pub server_tailnet_url: Option<String>,
    pub total_devices: usize,
    pub online_devices: usize,
    pub linked_servers: usize,
    pub expiring_keys_count: usize,
    pub fetched_at: Option<String>,
    pub error: Option<String>,
    pub devices: Vec<TailnetDeviceItem>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub local_socket_detected: bool,
    #[serde(default)]
    pub local_backend_state: Option<String>,
    #[serde(default)]
    pub pending_knocks_count: usize,
    #[serde(default)]
    pub ssh_deploy_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailscaleAdminConfigResponse {
    pub enabled: bool,
    pub provider: String,
    pub api_base_url: String,
    pub tailnet: String,
    pub has_api_key: bool,
    pub preferred_server_url: String,
    pub auth_enabled: bool,
    pub auto_provision_role: String,
    pub discovery_enabled: bool,
    pub ssh_deploy_enabled: bool,
    pub ssh_default_user: String,
    pub ssh_install_script_custom: bool,
    pub auth_mode: String,
    pub oauth_client_id: String,
    pub has_oauth_client_secret: bool,
    pub bare_metal_default_tags: Vec<String>,
    pub headscale_user: String,
}

fn default_tailnet_field() -> String {
    "-".to_string()
}

#[derive(Clone, Deserialize, utoipa::ToSchema)]
pub struct UpdateTailscaleConfigRequest {
    pub enabled: bool,
    pub provider: String,
    pub api_base_url: String,
    #[serde(default = "default_tailnet_field")]
    pub tailnet: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub preferred_server_url: Option<String>,
    #[serde(default)]
    pub auth_enabled: Option<bool>,
    #[serde(default)]
    pub auto_provision_role: Option<String>,
    #[serde(default)]
    pub discovery_enabled: Option<bool>,
    #[serde(default)]
    pub ssh_deploy_enabled: Option<bool>,
    #[serde(default)]
    pub ssh_default_user: Option<String>,
    #[serde(default)]
    pub auth_mode: Option<String>,
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    #[serde(default)]
    pub oauth_client_secret: Option<String>,
    #[serde(default)]
    pub bare_metal_default_tags: Option<Vec<String>>,
    #[serde(default)]
    pub headscale_user: Option<String>,
}

impl std::fmt::Debug for UpdateTailscaleConfigRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateTailscaleConfigRequest")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("api_base_url", &self.api_base_url)
            .field("tailnet", &self.tailnet)
            .field(
                "api_key",
                &self
                    .api_key
                    .as_ref()
                    .map(|k| if k.is_empty() { "" } else { "<redacted>" }),
            )
            .field("preferred_server_url", &self.preferred_server_url)
            .field("auth_enabled", &self.auth_enabled)
            .field("auto_provision_role", &self.auto_provision_role)
            .field("discovery_enabled", &self.discovery_enabled)
            .field("ssh_deploy_enabled", &self.ssh_deploy_enabled)
            .field("ssh_default_user", &self.ssh_default_user)
            .field("auth_mode", &self.auth_mode)
            .field("oauth_client_id", &self.oauth_client_id)
            .field(
                "oauth_client_secret",
                &self
                    .oauth_client_secret
                    .as_ref()
                    .map(|s| if s.is_empty() { "" } else { "<redacted>" }),
            )
            .field("bare_metal_default_tags", &self.bare_metal_default_tags)
            .field("headscale_user", &self.headscale_user)
            .finish()
    }
}

#[derive(Clone, Deserialize, Default, utoipa::ToSchema)]
pub struct TestTailscaleConfigRequest {
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub api_base_url: Option<String>,
    #[serde(default)]
    pub tailnet: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub auth_mode: Option<String>,
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    #[serde(default)]
    pub oauth_client_secret: Option<String>,
    #[serde(default)]
    pub headscale_user: Option<String>,
}

impl std::fmt::Debug for TestTailscaleConfigRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestTailscaleConfigRequest")
            .field("provider", &self.provider)
            .field("api_base_url", &self.api_base_url)
            .field("tailnet", &self.tailnet)
            .field(
                "api_key",
                &self
                    .api_key
                    .as_ref()
                    .map(|k| if k.is_empty() { "" } else { "<redacted>" }),
            )
            .field("auth_mode", &self.auth_mode)
            .field("oauth_client_id", &self.oauth_client_id)
            .field(
                "oauth_client_secret",
                &self
                    .oauth_client_secret
                    .as_ref()
                    .map(|s| if s.is_empty() { "" } else { "<redacted>" }),
            )
            .field("headscale_user", &self.headscale_user)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailscaleConnectionTestResponse {
    pub success: bool,
    pub device_count: usize,
    pub message: String,
    #[serde(default)]
    pub auth_mode: String,
    #[serde(default)]
    pub can_mint_auth_keys: bool,
    #[serde(default)]
    pub resolved_headscale_user: Option<String>,
}

// ---------------------------------------------------------------------------
// Upstream Transport Abstraction (SSRF-enforced in production)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct UpstreamQuery {
    pub provider: String,
    pub base_url: Url,
    pub tailnet: String,
    pub api_key: String,
}

#[derive(Debug, Clone)]
pub struct OAuthTokenResult {
    pub access_token: String,
    pub expires_in: u64,
}

#[derive(Debug, Clone)]
pub struct HeadscaleUserItem {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct MintedAuthKey {
    pub id: Option<String>,
    pub key: String,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpstreamApiError {
    pub status: Option<u16>,
    pub body: String,
    pub message: String,
}

#[async_trait]
pub trait TailscaleUpstreamTransport: Send + Sync {
    async fn fetch_devices(&self, query: &UpstreamQuery) -> Result<Vec<TailnetDeviceItem>, String>;

    async fn exchange_oauth_token(
        &self,
        _base_url: &Url,
        _client_id: &str,
        _client_secret: &str,
    ) -> Result<OAuthTokenResult, UpstreamApiError> {
        Err(UpstreamApiError {
            status: None,
            body: String::new(),
            message: "OAuth token exchange is not supported by this transport".to_string(),
        })
    }

    async fn list_headscale_users(
        &self,
        _base_url: &Url,
        _api_key: &str,
    ) -> Result<Vec<HeadscaleUserItem>, UpstreamApiError> {
        Err(UpstreamApiError {
            status: None,
            body: String::new(),
            message: "Headscale user listing is not supported by this transport".to_string(),
        })
    }

    async fn create_tailscale_auth_key(
        &self,
        _base_url: &Url,
        _tailnet: &str,
        _bearer_token: &str,
        _tags: &[String],
        _expiry_secs: u64,
    ) -> Result<MintedAuthKey, UpstreamApiError> {
        Err(UpstreamApiError {
            status: None,
            body: String::new(),
            message: "Tailscale auth key creation is not supported by this transport".to_string(),
        })
    }

    async fn create_headscale_preauth_key(
        &self,
        _base_url: &Url,
        _api_key: &str,
        _user_id: &str,
        _tags: &[String],
        _expiration_rfc3339: &str,
    ) -> Result<MintedAuthKey, UpstreamApiError> {
        Err(UpstreamApiError {
            status: None,
            body: String::new(),
            message: "Headscale pre-auth key creation is not supported by this transport"
                .to_string(),
        })
    }
}

async fn build_ssrf_validated_client(base_url: &Url) -> Result<reqwest::Client, String> {
    let host = base_url
        .host_str()
        .ok_or_else(|| "API base URL has no host".to_string())?;
    let clean_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = base_url.port_or_known_default().unwrap_or(443);

    let validated_addrs = ssrf::resolve_and_check_monitor_async(&clean_host, port)
        .await
        .map_err(|e| e.to_string())?;

    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .danger_accept_invalid_certs(false)
        .redirect(reqwest::redirect::Policy::none());

    if clean_host.parse::<IpAddr>().is_err() {
        builder = builder.resolve_to_addrs(&clean_host, &validated_addrs);
    }

    builder
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

#[derive(Deserialize)]
struct TailscaleOAuthTokenPayload {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(Serialize)]
struct TailscaleCreateKeyPayload<'a> {
    #[serde(rename = "expirySeconds")]
    expiry_seconds: u64,
    description: &'static str,
    capabilities: TailscaleCreateKeyCapabilities<'a>,
}

#[derive(Serialize)]
struct TailscaleCreateKeyCapabilities<'a> {
    devices: TailscaleCreateKeyDevices<'a>,
}

#[derive(Serialize)]
struct TailscaleCreateKeyDevices<'a> {
    create: TailscaleCreateKeyCreate<'a>,
}

#[derive(Serialize)]
struct TailscaleCreateKeyCreate<'a> {
    reusable: bool,
    ephemeral: bool,
    preauthorized: bool,
    #[serde(skip_serializing_if = "is_empty_slice")]
    tags: &'a [String],
}

fn is_empty_slice(slice: &[String]) -> bool {
    slice.is_empty()
}

#[derive(Deserialize)]
struct TailscaleCreateKeyResponsePayload {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    key: String,
    #[serde(default)]
    expires: Option<String>,
}

#[derive(Deserialize)]
struct HeadscaleUsersEnvelope {
    #[serde(default, deserialize_with = "null_to_default")]
    users: Vec<HeadscaleApiUser>,
}

#[derive(Deserialize)]
struct HeadscaleApiUser {
    #[serde(deserialize_with = "deserialize_string_or_int")]
    id: String,
    #[serde(default, deserialize_with = "null_to_default")]
    name: String,
}

#[derive(Serialize)]
struct HeadscaleCreatePreAuthKeyPayload<'a> {
    user: &'a str,
    reusable: bool,
    ephemeral: bool,
    expiration: &'a str,
    #[serde(rename = "aclTags", skip_serializing_if = "is_empty_slice")]
    acl_tags: &'a [String],
}

#[derive(Deserialize)]
struct HeadscaleCreatePreAuthKeyEnvelope {
    #[serde(default, rename = "preAuthKey", alias = "pre_auth_key")]
    pre_auth_key: Option<HeadscalePreAuthKeyPayload>,
}

#[derive(Deserialize)]
struct HeadscalePreAuthKeyPayload {
    #[serde(default, deserialize_with = "deserialize_optional_string_or_int")]
    id: Option<String>,
    #[serde(default)]
    key: String,
    #[serde(default)]
    expiration: Option<String>,
}

pub struct ReqwestTailscaleTransport;

#[async_trait]
impl TailscaleUpstreamTransport for ReqwestTailscaleTransport {
    async fn fetch_devices(&self, query: &UpstreamQuery) -> Result<Vec<TailnetDeviceItem>, String> {
        let client = build_ssrf_validated_client(&query.base_url).await?;

        let base = query.base_url.as_str().trim_end_matches('/');
        match query.provider.as_str() {
            "tailscale" => {
                let endpoint = format!("{base}/api/v2/tailnet/{}/devices", query.tailnet);
                let resp = client
                    .get(&endpoint)
                    .bearer_auth(&query.api_key)
                    .header(reqwest::header::ACCEPT, "application/json")
                    .send()
                    .await
                    .map_err(|e| format!("Upstream Tailscale request failed: {e}"))?;

                let status = resp.status();
                let body = resp
                    .text()
                    .await
                    .map_err(|e| format!("Failed to read Tailscale response: {e}"))?;

                if !status.is_success() {
                    return Err(format!("Tailscale API returned HTTP {status}"));
                }
                parse_tailscale_devices_json(&body)
            }
            "headscale" => {
                let node_endpoint = format!("{base}/api/v1/node");
                let resp = client
                    .get(&node_endpoint)
                    .bearer_auth(&query.api_key)
                    .header(reqwest::header::ACCEPT, "application/json")
                    .send()
                    .await
                    .map_err(|e| format!("Upstream Headscale request failed: {e}"))?;

                if resp.status() == reqwest::StatusCode::NOT_FOUND {
                    let machine_endpoint = format!("{base}/api/v1/machine");
                    let fallback = client
                        .get(&machine_endpoint)
                        .bearer_auth(&query.api_key)
                        .header(reqwest::header::ACCEPT, "application/json")
                        .send()
                        .await
                        .map_err(|e| format!("Upstream Headscale request failed: {e}"))?;

                    let status = fallback.status();
                    let body = fallback
                        .text()
                        .await
                        .map_err(|e| format!("Failed to read Headscale response: {e}"))?;
                    if !status.is_success() {
                        return Err(format!("Headscale API returned HTTP {status}"));
                    }
                    return parse_headscale_devices_json(&body);
                }

                let status = resp.status();
                let body = resp
                    .text()
                    .await
                    .map_err(|e| format!("Failed to read Headscale response: {e}"))?;
                if !status.is_success() {
                    return Err(format!("Headscale API returned HTTP {status}"));
                }
                parse_headscale_devices_json(&body)
            }
            other => Err(format!("Unsupported provider '{other}'")),
        }
    }

    async fn exchange_oauth_token(
        &self,
        base_url: &Url,
        client_id: &str,
        client_secret: &str,
    ) -> Result<OAuthTokenResult, UpstreamApiError> {
        let client = build_ssrf_validated_client(base_url)
            .await
            .map_err(|message| UpstreamApiError {
                status: None,
                body: String::new(),
                message,
            })?;
        let base = base_url.as_str().trim_end_matches('/');
        let endpoint = format!("{base}/api/v2/oauth/token");
        let resp = client
            .post(&endpoint)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&[
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("grant_type", "client_credentials"),
            ])
            .send()
            .await
            .map_err(|e| UpstreamApiError {
                status: None,
                body: String::new(),
                message: format!("Tailscale OAuth token request failed: {e}"),
            })?;

        let status = resp.status();
        let body = resp.text().await.map_err(|e| UpstreamApiError {
            status: Some(status.as_u16()),
            body: String::new(),
            message: format!("Failed to read Tailscale OAuth token response: {e}"),
        })?;

        if !status.is_success() {
            return Err(UpstreamApiError {
                status: Some(status.as_u16()),
                body: body.clone(),
                message: format!("Tailscale OAuth token exchange failed (HTTP {status})"),
            });
        }

        let parsed: TailscaleOAuthTokenPayload =
            serde_json::from_str(&body).map_err(|e| UpstreamApiError {
                status: Some(status.as_u16()),
                body: body.clone(),
                message: format!("Failed to parse Tailscale OAuth token JSON: {e}"),
            })?;
        let token = parsed.access_token.trim().to_string();
        if token.is_empty() {
            return Err(UpstreamApiError {
                status: Some(status.as_u16()),
                body,
                message: "Tailscale OAuth token response returned empty access_token".to_string(),
            });
        }

        Ok(OAuthTokenResult {
            access_token: token,
            expires_in: parsed.expires_in.unwrap_or(3600),
        })
    }

    async fn list_headscale_users(
        &self,
        base_url: &Url,
        api_key: &str,
    ) -> Result<Vec<HeadscaleUserItem>, UpstreamApiError> {
        let client = build_ssrf_validated_client(base_url)
            .await
            .map_err(|message| UpstreamApiError {
                status: None,
                body: String::new(),
                message,
            })?;
        let base = base_url.as_str().trim_end_matches('/');
        let endpoint = format!("{base}/api/v1/user");
        let resp = client
            .get(&endpoint)
            .bearer_auth(api_key)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| UpstreamApiError {
                status: None,
                body: String::new(),
                message: format!("Upstream Headscale user list request failed: {e}"),
            })?;

        let status = resp.status();
        let body = resp.text().await.map_err(|e| UpstreamApiError {
            status: Some(status.as_u16()),
            body: String::new(),
            message: format!("Failed to read Headscale user list response: {e}"),
        })?;

        if !status.is_success() {
            return Err(UpstreamApiError {
                status: Some(status.as_u16()),
                body: body.clone(),
                message: format!("Headscale user list API returned HTTP {status}"),
            });
        }

        let parsed: HeadscaleUsersEnvelope =
            serde_json::from_str(&body).map_err(|e| UpstreamApiError {
                status: Some(status.as_u16()),
                body,
                message: format!("Failed to parse Headscale users JSON: {e}"),
            })?;

        Ok(parsed
            .users
            .into_iter()
            .filter_map(|u| {
                let id = u.id.trim().to_string();
                let name = u.name.trim().to_string();
                (!id.is_empty()).then_some(HeadscaleUserItem { id, name })
            })
            .collect())
    }

    async fn create_tailscale_auth_key(
        &self,
        base_url: &Url,
        tailnet: &str,
        bearer_token: &str,
        tags: &[String],
        expiry_secs: u64,
    ) -> Result<MintedAuthKey, UpstreamApiError> {
        let client = build_ssrf_validated_client(base_url)
            .await
            .map_err(|message| UpstreamApiError {
                status: None,
                body: String::new(),
                message,
            })?;
        let base = base_url.as_str().trim_end_matches('/');
        let endpoint = format!("{base}/api/v2/tailnet/{tailnet}/keys");
        let payload = TailscaleCreateKeyPayload {
            expiry_seconds: expiry_secs,
            description: "ServerBee bare-metal onboarding (one-time)",
            capabilities: TailscaleCreateKeyCapabilities {
                devices: TailscaleCreateKeyDevices {
                    create: TailscaleCreateKeyCreate {
                        reusable: false,
                        ephemeral: false,
                        preauthorized: true,
                        tags,
                    },
                },
            },
        };

        let resp = client
            .post(&endpoint)
            .bearer_auth(bearer_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(|e| UpstreamApiError {
                status: None,
                body: String::new(),
                message: format!("Tailscale auth key creation request failed: {e}"),
            })?;

        let status = resp.status();
        let body = resp.text().await.map_err(|e| UpstreamApiError {
            status: Some(status.as_u16()),
            body: String::new(),
            message: format!("Failed to read Tailscale auth key response: {e}"),
        })?;

        if !status.is_success() {
            return Err(UpstreamApiError {
                status: Some(status.as_u16()),
                body: body.clone(),
                message: format!("Tailscale auth key API returned HTTP {status}"),
            });
        }

        let parsed: TailscaleCreateKeyResponsePayload =
            serde_json::from_str(&body).map_err(|e| UpstreamApiError {
                status: Some(status.as_u16()),
                body: body.clone(),
                message: format!("Failed to parse Tailscale auth key JSON: {e}"),
            })?;
        let key = parsed.key.trim().to_string();
        if key.is_empty() {
            return Err(UpstreamApiError {
                status: Some(status.as_u16()),
                body,
                message: "Tailscale auth key response returned empty key".to_string(),
            });
        }

        Ok(MintedAuthKey {
            id: parsed.id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            key,
            expires_at: parsed
                .expires
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        })
    }

    async fn create_headscale_preauth_key(
        &self,
        base_url: &Url,
        api_key: &str,
        user_id: &str,
        tags: &[String],
        expiration_rfc3339: &str,
    ) -> Result<MintedAuthKey, UpstreamApiError> {
        let client = build_ssrf_validated_client(base_url)
            .await
            .map_err(|message| UpstreamApiError {
                status: None,
                body: String::new(),
                message,
            })?;
        let base = base_url.as_str().trim_end_matches('/');
        let endpoint = format!("{base}/api/v1/preauthkey");
        let payload = HeadscaleCreatePreAuthKeyPayload {
            user: user_id,
            reusable: false,
            ephemeral: false,
            expiration: expiration_rfc3339,
            acl_tags: tags,
        };

        let resp = client
            .post(&endpoint)
            .bearer_auth(api_key)
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(|e| UpstreamApiError {
                status: None,
                body: String::new(),
                message: format!("Headscale pre-auth key creation request failed: {e}"),
            })?;

        let status = resp.status();
        let body = resp.text().await.map_err(|e| UpstreamApiError {
            status: Some(status.as_u16()),
            body: String::new(),
            message: format!("Failed to read Headscale pre-auth key response: {e}"),
        })?;

        if !status.is_success() {
            return Err(UpstreamApiError {
                status: Some(status.as_u16()),
                body: body.clone(),
                message: format!("Headscale pre-auth key API returned HTTP {status}"),
            });
        }

        let parsed: HeadscaleCreatePreAuthKeyEnvelope =
            serde_json::from_str(&body).map_err(|e| UpstreamApiError {
                status: Some(status.as_u16()),
                body: body.clone(),
                message: format!("Failed to parse Headscale pre-auth key JSON: {e}"),
            })?;
        let pak = parsed.pre_auth_key.ok_or_else(|| UpstreamApiError {
            status: Some(status.as_u16()),
            body: body.clone(),
            message: "Headscale pre-auth key response missing preAuthKey object".to_string(),
        })?;
        let key = pak.key.trim().to_string();
        if key.is_empty() {
            return Err(UpstreamApiError {
                status: Some(status.as_u16()),
                body,
                message: "Headscale pre-auth key response returned empty key".to_string(),
            });
        }

        Ok(MintedAuthKey {
            id: pak.id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            key,
            expires_at: pak
                .expiration
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        })
    }
}

// ---------------------------------------------------------------------------
// Service Implementation
// ---------------------------------------------------------------------------

struct CachedDeviceList {
    cache_key: String,
    fetched_at: DateTime<Utc>,
    cached_instant: Instant,
    devices: Vec<TailnetDeviceItem>,
}

struct CachedOAuthToken {
    cache_key: String,
    access_token: String,
    refresh_after: Instant,
}

struct UpstreamAuthParams<'a> {
    provider: &'a str,
    auth_mode: &'a str,
    base_url: &'a Url,
    api_key: &'a str,
    oauth_client_id: &'a str,
    oauth_client_secret: &'a str,
    use_cache: bool,
}

pub struct TailscaleControlService {
    base_config: TailscaleConfig,
    listen_addr: String,
    transport: Arc<dyn TailscaleUpstreamTransport>,
    devices_cache: RwLock<Option<CachedDeviceList>>,
    local_hint_cache: RwLock<Option<(Instant, Option<String>)>>,
    oauth_token_cache: RwLock<Option<CachedOAuthToken>>,
}

impl TailscaleControlService {
    pub fn new(base_config: TailscaleConfig, listen_addr: String) -> Self {
        Self::with_transport(
            base_config,
            listen_addr,
            Arc::new(ReqwestTailscaleTransport),
        )
    }

    pub fn with_transport(
        base_config: TailscaleConfig,
        listen_addr: String,
        transport: Arc<dyn TailscaleUpstreamTransport>,
    ) -> Self {
        Self {
            base_config,
            listen_addr,
            transport,
            devices_cache: RwLock::new(None),
            local_hint_cache: RwLock::new(None),
            oauth_token_cache: RwLock::new(None),
        }
    }

    pub async fn effective_config(
        &self,
        db: &DatabaseConnection,
    ) -> Result<EffectiveTailscaleConfig, AppError> {
        let stored: Option<StoredTailscaleConfig> =
            ConfigService::get_typed(db, CONFIG_KEY_TAILSCALE).await?;
        Ok(EffectiveTailscaleConfig::from_layers(
            &self.base_config,
            stored.as_ref(),
        ))
    }

    pub async fn get_admin_config(
        &self,
        db: &DatabaseConnection,
    ) -> Result<TailscaleAdminConfigResponse, AppError> {
        Ok(self.effective_config(db).await?.to_admin_response())
    }

    pub async fn update_config(
        &self,
        db: &DatabaseConnection,
        req: UpdateTailscaleConfigRequest,
    ) -> Result<(TailscaleAdminConfigResponse, bool), AppError> {
        let existing_opt: Option<StoredTailscaleConfig> =
            ConfigService::get_typed(db, CONFIG_KEY_TAILSCALE).await?;
        let prev_effective =
            EffectiveTailscaleConfig::from_layers(&self.base_config, existing_opt.as_ref());
        let existing = existing_opt.unwrap_or_default();

        let provider = validate_provider(&req.provider)?;
        let tailnet = validate_tailnet(&req.tailnet)?;

        let raw_base = req.api_base_url.trim();
        let api_base_url = if raw_base.is_empty() {
            if provider == "tailscale" {
                "https://api.tailscale.com".to_string()
            } else if req.enabled {
                return Err(AppError::Validation(
                    "api_base_url is required when Headscale is enabled".to_string(),
                ));
            } else {
                String::new()
            }
        } else {
            let parsed = validate_api_base_url(raw_base)?;
            parsed.as_str().trim_end_matches('/').to_string()
        };

        let preferred_server_url = match req.preferred_server_url {
            Some(url) => Some(validate_preferred_server_url(&url)?),
            None => existing.preferred_server_url,
        };

        let auth_enabled = match req.auth_enabled {
            Some(flag) => Some(flag),
            None => existing.auth_enabled,
        };

        let auto_provision_role = match req.auto_provision_role {
            Some(role) => Some(validate_auto_provision_role(&role)?),
            None => existing.auto_provision_role,
        };

        let discovery_enabled = match req.discovery_enabled {
            Some(flag) => Some(flag),
            None => existing.discovery_enabled,
        };

        let ssh_deploy_enabled = match req.ssh_deploy_enabled {
            Some(flag) => Some(flag),
            None => existing.ssh_deploy_enabled,
        };

        let ssh_default_user = match req.ssh_default_user {
            Some(user) => Some(validate_ssh_user(&user)?),
            None => existing.ssh_default_user,
        };

        let auth_mode = match req.auth_mode {
            Some(raw) => {
                let validated = validate_auth_mode(&raw)?;
                if provider == "headscale" && validated == "oauth" {
                    return Err(AppError::Validation(
                        "auth_mode 'oauth' is only supported for provider 'tailscale'".to_string(),
                    ));
                }
                Some(validated)
            }
            None => {
                if provider == "headscale" && existing.auth_mode.as_deref() == Some("oauth") {
                    Some("api_key".to_string())
                } else {
                    existing.auth_mode
                }
            }
        };

        let effective_auth_mode = normalize_auth_mode_for_provider(
            auth_mode.as_deref().unwrap_or(&self.base_config.auth_mode),
            &provider,
        );
        let origin_changed = !api_base_url.is_empty()
            && url_origins_differ(&api_base_url, &prev_effective.api_base_url);

        let (api_key_slot, api_key_modified, oauth_client_secret_slot, oauth_secret_modified) =
            if origin_changed {
                let uses_oauth = provider == "tailscale" && effective_auth_mode == "oauth";
                if uses_oauth {
                    let secret = req
                        .oauth_client_secret
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            AppError::BadRequest(
                                "oauth_client_secret must be provided explicitly when changing api_base_url origin"
                                    .to_string(),
                            )
                        })?
                        .to_string();
                    let next_api_key = req
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .map(str::to_string)
                        .unwrap_or_default();
                    (Some(next_api_key), true, Some(secret), true)
                } else {
                    let key = req
                        .api_key
                        .as_deref()
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .ok_or_else(|| {
                            AppError::BadRequest(
                                "api_key must be provided explicitly when changing api_base_url origin"
                                    .to_string(),
                            )
                        })?
                        .to_string();
                    let next_oauth_secret = req
                        .oauth_client_secret
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_default();
                    (Some(key), true, Some(next_oauth_secret), true)
                }
            } else {
                let (api_key_slot, api_key_modified) = match req.api_key {
                    None => (existing.api_key, false),
                    Some(ref k) if k.is_empty() => (Some(String::new()), true),
                    Some(k) => (Some(k.trim().to_string()), true),
                };
                let (oauth_client_secret_slot, oauth_secret_modified) =
                    match req.oauth_client_secret {
                        None => (existing.oauth_client_secret, false),
                        Some(ref s) if s.trim().is_empty() => (existing.oauth_client_secret, false),
                        Some(s) => (Some(s.trim().to_string()), true),
                    };
                (
                    api_key_slot,
                    api_key_modified,
                    oauth_client_secret_slot,
                    oauth_secret_modified,
                )
            };

        let oauth_client_id = match req.oauth_client_id {
            Some(id) => Some(id.trim().to_string()),
            None => existing.oauth_client_id,
        };

        let bare_metal_default_tags = match req.bare_metal_default_tags {
            Some(tags) => Some(validate_tailscale_acl_tags(&tags)?),
            None => existing.bare_metal_default_tags,
        };

        let headscale_user = match req.headscale_user {
            Some(user) => Some(validate_headscale_user(&user)?),
            None => existing.headscale_user,
        };

        let updated_stored = StoredTailscaleConfig {
            enabled: Some(req.enabled),
            provider: Some(provider),
            api_base_url: Some(api_base_url),
            tailnet: Some(tailnet),
            api_key: api_key_slot,
            preferred_server_url,
            auth_enabled,
            auto_provision_role,
            discovery_enabled,
            ssh_deploy_enabled,
            ssh_default_user,
            auth_mode,
            oauth_client_id,
            oauth_client_secret: oauth_client_secret_slot,
            bare_metal_default_tags,
            headscale_user,
        };

        ConfigService::set_typed(db, CONFIG_KEY_TAILSCALE, &updated_stored).await?;
        self.invalidate_cache().await;
        notify_auth_invalidated(AuthInvalidationEvent::All);

        let effective =
            EffectiveTailscaleConfig::from_layers(&self.base_config, Some(&updated_stored));
        Ok((
            effective.to_admin_response(),
            api_key_modified || oauth_secret_modified,
        ))
    }

    pub async fn invalidate_cache(&self) {
        *self.devices_cache.write().await = None;
        *self.local_hint_cache.write().await = None;
        *self.oauth_token_cache.write().await = None;
    }

    async fn resolve_upstream_bearer_token(
        &self,
        params: UpstreamAuthParams<'_>,
    ) -> Result<String, UpstreamApiError> {
        if params.provider != "tailscale" || params.auth_mode != "oauth" {
            return Ok(params.api_key.trim().to_string());
        }

        let client_id = params.oauth_client_id.trim();
        let client_secret = params.oauth_client_secret.trim();
        let cache_key = oauth_token_cache_key(params.base_url.as_str(), client_id, client_secret);

        if params.use_cache {
            let guard = self.oauth_token_cache.read().await;
            if let Some(ref cached) = *guard
                && cached.cache_key == cache_key
                && Instant::now() < cached.refresh_after
            {
                return Ok(cached.access_token.clone());
            }
        }

        let exchanged = self
            .transport
            .exchange_oauth_token(params.base_url, client_id, client_secret)
            .await?;

        if params.use_cache {
            let ttl_secs = if exchanged.expires_in <= 300 {
                (exchanged.expires_in / 2).max(1)
            } else {
                exchanged.expires_in - 300
            };
            *self.oauth_token_cache.write().await = Some(CachedOAuthToken {
                cache_key,
                access_token: exchanged.access_token.clone(),
                refresh_after: Instant::now() + Duration::from_secs(ttl_secs),
            });
        }

        Ok(exchanged.access_token)
    }

    pub async fn test_connection(
        &self,
        db: &DatabaseConnection,
        req: TestTailscaleConfigRequest,
    ) -> Result<TailscaleConnectionTestResponse, AppError> {
        let effective = self.effective_config(db).await?;

        let provider_raw = req
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&effective.provider);
        let provider = validate_provider(provider_raw)?;

        let auth_mode = match req
            .auth_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let validated = validate_auth_mode(raw)?;
                if provider == "headscale" && validated == "oauth" {
                    return Err(AppError::Validation(
                        "auth_mode 'oauth' is only supported for provider 'tailscale'".to_string(),
                    ));
                }
                validated
            }
            None => {
                if provider == "headscale" {
                    "api_key".to_string()
                } else {
                    effective.auth_mode.clone()
                }
            }
        };

        let req_base = req
            .api_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let base_raw = req_base.unwrap_or(&effective.api_base_url);
        if base_raw.is_empty() {
            return Err(AppError::Validation(
                "api_base_url is required to test connection".to_string(),
            ));
        }
        let base_url = validate_api_base_url(base_raw)?;
        let origin_changed = req_base.is_some()
            && url_origins_differ(base_url.as_str(), &effective.api_base_url);

        let tailnet_raw = req
            .tailnet
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&effective.tailnet);
        let tailnet = validate_tailnet(tailnet_raw)?;

        let headscale_user = match req.headscale_user.as_deref() {
            Some(raw) => validate_headscale_user(raw)?,
            None => effective.headscale_user.clone(),
        };

        let bearer_token = if provider == "tailscale" && auth_mode == "oauth" {
            let client_id = req
                .oauth_client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(effective.oauth_client_id.trim())
                .to_string();
            let req_secret = req
                .oauth_client_secret
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let client_secret = if origin_changed {
                req_secret
                    .ok_or_else(|| {
                        AppError::BadRequest(
                            "oauth_client_secret must be provided explicitly when testing a different api_base_url origin"
                                .to_string(),
                        )
                    })?
                    .to_string()
            } else {
                req_secret
                    .unwrap_or(effective.oauth_client_secret.trim())
                    .to_string()
            };
            if client_id.is_empty() || client_secret.is_empty() {
                return Err(AppError::Validation(
                    "oauth_client_id and oauth_client_secret are required when auth_mode is 'oauth'"
                        .to_string(),
                ));
            }
            match self
                .resolve_upstream_bearer_token(UpstreamAuthParams {
                    provider: &provider,
                    auth_mode: &auth_mode,
                    base_url: &base_url,
                    api_key: "",
                    oauth_client_id: &client_id,
                    oauth_client_secret: &client_secret,
                    use_cache: false,
                })
                .await
            {
                Ok(token) => token,
                Err(err) => {
                    if err.message.contains("SSRF guard") {
                        return Err(AppError::Validation(err.message));
                    }
                    return Ok(TailscaleConnectionTestResponse {
                        success: false,
                        device_count: 0,
                        message: err.message,
                        auth_mode,
                        can_mint_auth_keys: false,
                        resolved_headscale_user: None,
                    });
                }
            }
        } else {
            let req_api_key = req
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let api_key = if origin_changed {
                req_api_key
                    .ok_or_else(|| {
                        AppError::BadRequest(
                            "api_key must be provided explicitly when testing a different api_base_url origin"
                                .to_string(),
                        )
                    })?
                    .to_string()
            } else {
                req_api_key
                    .unwrap_or(effective.api_key.trim())
                    .to_string()
            };
            if api_key.is_empty() {
                return Err(AppError::Validation(
                    "api_key is required to test connection".to_string(),
                ));
            }
            api_key
        };

        let query = UpstreamQuery {
            provider: provider.clone(),
            base_url: base_url.clone(),
            tailnet,
            api_key: bearer_token.clone(),
        };

        match self.transport.fetch_devices(&query).await {
            Ok(devices) => {
                let count = devices.len();
                if provider == "headscale" {
                    let local_probe = probe_local_tailscaled_full(&effective.socket_path).await;
                    let (can_mint, resolved_user, suffix) = match self
                        .transport
                        .list_headscale_users(&base_url, &bearer_token)
                        .await
                    {
                        Ok(users) => match resolve_headscale_user_from_list(
                            &users,
                            &headscale_user,
                            local_probe.status.as_ref(),
                        ) {
                            Ok(u) => (true, Some(format!("{} ({})", u.name, u.id)), String::new()),
                            Err(err) => (
                                false,
                                None,
                                format!("; bare-metal key minting requires headscale_user ({err})"),
                            ),
                        },
                        Err(_) => (false, None, String::new()),
                    };

                    return Ok(TailscaleConnectionTestResponse {
                        success: true,
                        device_count: count,
                        message: format!("Connected successfully ({count} devices found){suffix}"),
                        auth_mode,
                        can_mint_auth_keys: can_mint,
                        resolved_headscale_user: resolved_user,
                    });
                }

                Ok(TailscaleConnectionTestResponse {
                    success: true,
                    device_count: count,
                    message: format!("Connected successfully ({count} devices found)"),
                    auth_mode,
                    can_mint_auth_keys: true,
                    resolved_headscale_user: None,
                })
            }
            Err(error) => {
                if error.contains("SSRF guard") {
                    return Err(AppError::Validation(error));
                }
                Ok(TailscaleConnectionTestResponse {
                    success: false,
                    device_count: 0,
                    message: error,
                    auth_mode,
                    can_mint_auth_keys: false,
                    resolved_headscale_user: None,
                })
            }
        }
    }

    pub(crate) async fn mint_bare_metal_preauth_key(
        &self,
        effective: &EffectiveTailscaleConfig,
        tags: &[String],
        local_status: Option<&LocalFullStatus>,
    ) -> Result<(MintedAuthKey, String), AppError> {
        let base_url = validate_api_base_url(&effective.api_base_url)?;
        let tailnet = validate_tailnet(&effective.tailnet)?;
        let bearer_token = self
            .resolve_upstream_bearer_token(UpstreamAuthParams {
                provider: &effective.provider,
                auth_mode: &effective.auth_mode,
                base_url: &base_url,
                api_key: &effective.api_key,
                oauth_client_id: &effective.oauth_client_id,
                oauth_client_secret: &effective.oauth_client_secret,
                use_cache: true,
            })
            .await
            .map_err(map_tailscale_mint_error)?;

        let expires_at_default = (Utc::now() + chrono::Duration::seconds(600)).to_rfc3339();

        match effective.provider.as_str() {
            "tailscale" => {
                let minted = self
                    .transport
                    .create_tailscale_auth_key(&base_url, &tailnet, &bearer_token, tags, 600)
                    .await
                    .map_err(map_tailscale_mint_error)?;
                let expires_at = minted
                    .expires_at
                    .clone()
                    .unwrap_or_else(|| expires_at_default.clone());
                Ok((minted, expires_at))
            }
            "headscale" => {
                let users = self
                    .transport
                    .list_headscale_users(&base_url, &bearer_token)
                    .await
                    .map_err(map_headscale_mint_error)?;
                let target_user = resolve_headscale_user_from_list(
                    &users,
                    &effective.headscale_user,
                    local_status,
                )?;
                let minted = self
                    .transport
                    .create_headscale_preauth_key(
                        &base_url,
                        &bearer_token,
                        &target_user.id,
                        tags,
                        &expires_at_default,
                    )
                    .await
                    .map_err(map_headscale_mint_error)?;
                let expires_at = minted
                    .expires_at
                    .clone()
                    .unwrap_or_else(|| expires_at_default.clone());
                Ok((minted, expires_at))
            }
            other => Err(AppError::Validation(format!(
                "Unsupported Tailscale provider '{other}'"
            ))),
        }
    }

    pub async fn get_overview(
        &self,
        db: &DatabaseConnection,
    ) -> Result<TailnetOverviewResponse, AppError> {
        self.get_overview_with_pending(db, 0, &HashMap::new(), &HashMap::new())
            .await
    }

    pub async fn get_overview_with_pending(
        &self,
        db: &DatabaseConnection,
        pending_knocks_count: usize,
        pending_by_stable_id: &HashMap<String, String>,
        pending_by_ip: &HashMap<String, String>,
    ) -> Result<TailnetOverviewResponse, AppError> {
        let effective = self.effective_config(db).await?;
        let local_probe = probe_local_tailscaled_full(&effective.socket_path).await;
        let local_socket_detected = local_probe.socket_path.is_some();
        let local_backend_state = local_probe
            .status
            .as_ref()
            .map(|s| s.backend_state.clone())
            .filter(|s| !s.is_empty());

        let server_tailnet_url = self
            .resolve_server_tailnet_url_with_local(&effective, local_probe.status.as_ref())
            .await;

        if !effective.is_control_configured() {
            if effective.discovery_enabled
                && let Some(ref status) = local_probe.status
                && status.backend_state == "Running"
            {
                let mut raw_devices = build_devices_from_local_status(status);
                apply_pending_knocks(&mut raw_devices, pending_by_stable_id, pending_by_ip);
                let servers = ServerService::list_servers(db).await?;
                let devices = link_devices_to_servers(raw_devices, &servers);

                let now = Utc::now();
                let total_devices = devices.len();
                let online_devices = devices.iter().filter(|d| d.online).count();
                let linked_servers = devices
                    .iter()
                    .filter_map(|d| d.matched_server_id.as_deref())
                    .collect::<HashSet<_>>()
                    .len();
                let expiring_keys_count = devices
                    .iter()
                    .filter(|d| is_key_expiring_soon(d, now))
                    .count();
                let tailnet = resolve_local_tailnet_name(status)
                    .unwrap_or_else(|| "tailnet".to_string());

                return Ok(TailnetOverviewResponse {
                    configured: true,
                    provider: "local".to_string(),
                    tailnet,
                    server_tailnet_url,
                    total_devices,
                    online_devices,
                    linked_servers,
                    expiring_keys_count,
                    fetched_at: Some(now.to_rfc3339()),
                    error: None,
                    devices,
                    source: "localapi".to_string(),
                    local_socket_detected,
                    local_backend_state,
                    pending_knocks_count,
                    ssh_deploy_enabled: effective.ssh_deploy_enabled,
                });
            }

            return Ok(TailnetOverviewResponse {
                configured: false,
                provider: effective.provider,
                tailnet: effective.tailnet,
                server_tailnet_url,
                total_devices: 0,
                online_devices: 0,
                linked_servers: 0,
                expiring_keys_count: 0,
                fetched_at: None,
                error: local_probe.error,
                devices: Vec::new(),
                source: "none".to_string(),
                local_socket_detected,
                local_backend_state,
                pending_knocks_count,
                ssh_deploy_enabled: effective.ssh_deploy_enabled,
            });
        }

        let base_url = match validate_api_base_url(&effective.api_base_url) {
            Ok(url) => url,
            Err(err) => {
                return Ok(TailnetOverviewResponse {
                    configured: true,
                    provider: effective.provider,
                    tailnet: effective.tailnet,
                    server_tailnet_url,
                    total_devices: 0,
                    online_devices: 0,
                    linked_servers: 0,
                    expiring_keys_count: 0,
                    fetched_at: None,
                    error: Some(err.to_string()),
                    devices: Vec::new(),
                    source: "control_api".to_string(),
                    local_socket_detected,
                    local_backend_state,
                    pending_knocks_count,
                    ssh_deploy_enabled: effective.ssh_deploy_enabled,
                });
            }
        };

        let tailnet = match validate_tailnet(&effective.tailnet) {
            Ok(t) => t,
            Err(err) => {
                return Ok(TailnetOverviewResponse {
                    configured: true,
                    provider: effective.provider,
                    tailnet: effective.tailnet,
                    server_tailnet_url,
                    total_devices: 0,
                    online_devices: 0,
                    linked_servers: 0,
                    expiring_keys_count: 0,
                    fetched_at: None,
                    error: Some(err.to_string()),
                    devices: Vec::new(),
                    source: "control_api".to_string(),
                    local_socket_detected,
                    local_backend_state,
                    pending_knocks_count,
                    ssh_deploy_enabled: effective.ssh_deploy_enabled,
                });
            }
        };

        let cache_key = format!(
            "{}|{}|{}|{}|{}",
            effective.provider,
            effective.auth_mode,
            effective.oauth_client_id,
            base_url.as_str(),
            tailnet
        );
        let cached = {
            let guard = self.devices_cache.read().await;
            guard.as_ref().and_then(|entry| {
                (entry.cache_key == cache_key && entry.cached_instant.elapsed() < DEVICE_CACHE_TTL)
                    .then(|| (entry.devices.clone(), entry.fetched_at))
            })
        };

        let (mut raw_devices, fetched_at) = match cached {
            Some(hit) => hit,
            None => {
                let bearer_token = match self
                    .resolve_upstream_bearer_token(UpstreamAuthParams {
                        provider: &effective.provider,
                        auth_mode: &effective.auth_mode,
                        base_url: &base_url,
                        api_key: &effective.api_key,
                        oauth_client_id: &effective.oauth_client_id,
                        oauth_client_secret: &effective.oauth_client_secret,
                        use_cache: true,
                    })
                    .await
                {
                    Ok(token) => token,
                    Err(err) => {
                        return Ok(TailnetOverviewResponse {
                            configured: true,
                            provider: effective.provider,
                            tailnet,
                            server_tailnet_url,
                            total_devices: 0,
                            online_devices: 0,
                            linked_servers: 0,
                            expiring_keys_count: 0,
                            fetched_at: None,
                            error: Some(err.message),
                            devices: Vec::new(),
                            source: "control_api".to_string(),
                            local_socket_detected,
                            local_backend_state,
                            pending_knocks_count,
                            ssh_deploy_enabled: effective.ssh_deploy_enabled,
                        });
                    }
                };
                let query = UpstreamQuery {
                    provider: effective.provider.clone(),
                    base_url,
                    tailnet: tailnet.clone(),
                    api_key: bearer_token,
                };
                match self.transport.fetch_devices(&query).await {
                    Ok(devices) => {
                        let now = Utc::now();
                        *self.devices_cache.write().await = Some(CachedDeviceList {
                            cache_key,
                            fetched_at: now,
                            cached_instant: Instant::now(),
                            devices: devices.clone(),
                        });
                        (devices, now)
                    }
                    Err(err) => {
                        return Ok(TailnetOverviewResponse {
                            configured: true,
                            provider: effective.provider,
                            tailnet,
                            server_tailnet_url,
                            total_devices: 0,
                            online_devices: 0,
                            linked_servers: 0,
                            expiring_keys_count: 0,
                            fetched_at: None,
                            error: Some(err),
                            devices: Vec::new(),
                            source: "control_api".to_string(),
                            local_socket_detected,
                            local_backend_state,
                            pending_knocks_count,
                            ssh_deploy_enabled: effective.ssh_deploy_enabled,
                        });
                    }
                }
            }
        };

        if let Some(ref status) = local_probe.status
            && status.backend_state == "Running"
        {
            enrich_devices_from_local_status(&mut raw_devices, status);
        }
        apply_pending_knocks(&mut raw_devices, pending_by_stable_id, pending_by_ip);

        let servers = ServerService::list_servers(db).await?;
        let devices = link_devices_to_servers(raw_devices, &servers);

        let now = Utc::now();
        let total_devices = devices.len();
        let online_devices = devices.iter().filter(|d| d.online).count();
        let linked_servers = devices
            .iter()
            .filter_map(|d| d.matched_server_id.as_deref())
            .collect::<HashSet<_>>()
            .len();
        let expiring_keys_count = devices
            .iter()
            .filter(|d| is_key_expiring_soon(d, now))
            .count();

        Ok(TailnetOverviewResponse {
            configured: true,
            provider: effective.provider,
            tailnet,
            server_tailnet_url,
            total_devices,
            online_devices,
            linked_servers,
            expiring_keys_count,
            fetched_at: Some(fetched_at.to_rfc3339()),
            error: None,
            devices,
            source: "control_api".to_string(),
            local_socket_detected,
            local_backend_state,
            pending_knocks_count,
            ssh_deploy_enabled: effective.ssh_deploy_enabled,
        })
    }

    pub fn listen_addr(&self) -> &str {
        &self.listen_addr
    }

    pub async fn resolve_server_tailnet_url(
        &self,
        effective: &EffectiveTailscaleConfig,
    ) -> Option<String> {
        let preferred = effective.preferred_server_url.trim();
        if !preferred.is_empty() {
            return Some(preferred.trim_end_matches('/').to_string());
        }

        {
            let guard = self.local_hint_cache.read().await;
            if let Some((instant, ref hint)) = *guard
                && instant.elapsed() < LOCAL_HINT_CACHE_TTL
            {
                return hint.clone();
            }
        }

        let hint = probe_local_tailscaled_url_hint(&effective.socket_path, &self.listen_addr).await;
        *self.local_hint_cache.write().await = Some((Instant::now(), hint.clone()));
        hint
    }

    pub(crate) async fn resolve_server_tailnet_url_with_local(
        &self,
        effective: &EffectiveTailscaleConfig,
        local_status: Option<&LocalFullStatus>,
    ) -> Option<String> {
        let preferred = effective.preferred_server_url.trim();
        if !preferred.is_empty() {
            return Some(preferred.trim_end_matches('/').to_string());
        }
        if let Some(status) = local_status {
            let port = extract_listen_port(&self.listen_addr);
            let serve_active = if let Some(sock) = detect_local_socket(&effective.socket_path) {
                probe_local_serve_https_active(&sock, status, port).await
            } else {
                None
            };
            if let Some(url) = derive_url_from_local_status_with_serve(status, port, serve_active) {
                *self.local_hint_cache.write().await = Some((Instant::now(), Some(url.clone())));
                return Some(url);
            }
        }
        self.resolve_server_tailnet_url(effective).await
    }
}

fn oauth_token_cache_key(base_url: &str, client_id: &str, client_secret: &str) -> String {
    let digest = Sha256::digest(client_secret.as_bytes());
    let mut hex_hash = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex_hash, "{b:02x}");
    }
    format!("{}|{}|{}", base_url.trim_end_matches('/'), client_id, hex_hash)
}

fn normalize_auth_mode_for_provider(raw: &str, provider: &str) -> String {
    if provider == "tailscale" && raw.trim().eq_ignore_ascii_case("oauth") {
        "oauth".to_string()
    } else {
        "api_key".to_string()
    }
}

pub fn validate_auth_mode(raw: &str) -> Result<String, AppError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "api_key" | "oauth" => Ok(normalized),
        _ => Err(AppError::Validation(
            "auth_mode must be 'api_key' or 'oauth'".to_string(),
        )),
    }
}

pub fn is_valid_tailscale_acl_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix("tag:") else {
        return false;
    };
    let bytes = rest.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

pub fn validate_tailscale_acl_tags(raw: &[String]) -> Result<Vec<String>, AppError> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !is_valid_tailscale_acl_tag(trimmed) {
            return Err(AppError::Validation(format!(
                "Invalid Tailscale ACL tag '{trimmed}': must match ^tag:[A-Za-z0-9][A-Za-z0-9_-]{{0,63}}$"
            )));
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn sanitize_acl_tags_lossy(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if is_valid_tailscale_acl_tag(trimmed)
            && !out.iter().any(|existing: &String| existing == trimmed)
        {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub fn validate_rfc1123_hostname(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 63
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-');
    if !valid {
        return Err(AppError::Validation(
            "hostname must match RFC-1123 ^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$"
                .to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_headscale_user(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        return Err(AppError::Validation(
            "headscale_user must be 1-128 non-control characters".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn extract_local_login_name(status: &LocalFullStatus) -> Option<String> {
    let uid = status.self_node.as_ref()?.user_id.as_deref()?;
    let profile = status.user.get(uid)?;
    let login = profile.login_name.trim();
    (!login.is_empty()).then(|| login.to_string())
}

fn resolve_headscale_user_from_list(
    users: &[HeadscaleUserItem],
    configured_user: &str,
    local_status: Option<&LocalFullStatus>,
) -> Result<HeadscaleUserItem, AppError> {
    let configured = configured_user.trim();
    if !configured.is_empty() {
        if let Some(found) = users
            .iter()
            .find(|u| u.id == configured || u.name.eq_ignore_ascii_case(configured))
        {
            return Ok(found.clone());
        }
        return Err(AppError::Validation(format!(
            "headscale_user_not_found: Headscale user '{configured}' was not found"
        )));
    }

    if users.is_empty() {
        return Err(AppError::Validation(
            "headscale_user_not_found: No users exist in Headscale control plane".to_string(),
        ));
    }

    if users.len() == 1 {
        return Ok(users[0].clone());
    }

    if let Some(local_login) = local_status.and_then(extract_local_login_name) {
        let exact: Vec<&HeadscaleUserItem> = users
            .iter()
            .filter(|u| u.name.eq_ignore_ascii_case(&local_login))
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0].clone());
        }
        if let Some((prefix, _)) = local_login.split_once('@') {
            let prefix_matches: Vec<&HeadscaleUserItem> = users
                .iter()
                .filter(|u| u.name.eq_ignore_ascii_case(prefix))
                .collect();
            if prefix_matches.len() == 1 {
                return Ok(prefix_matches[0].clone());
            }
        }
    }

    let names: Vec<String> = users
        .iter()
        .take(5)
        .map(|u| format!("{} ({})", u.name, u.id))
        .collect();
    Err(AppError::Validation(format!(
        "headscale_user_ambiguous: Multiple Headscale users exist ({}); set tailscale.headscale_user in Settings -> Tailscale",
        names.join(", ")
    )))
}

fn map_tailscale_mint_error(err: UpstreamApiError) -> AppError {
    if err.message.contains("SSRF guard") {
        return AppError::Validation(err.message);
    }
    let combined = format!("{} {}", err.message, err.body).to_ascii_lowercase();
    if matches!(err.status, Some(401 | 403))
        || combined.contains("auth_keys")
        || combined.contains("missing required scope")
        || combined.contains("insufficient scope")
    {
        return AppError::Forbidden(format!(
            "oauth_scope_missing: {} (ensure OAuth client includes devices:core:read and auth_keys:write scopes)",
            err.message
        ));
    }
    if combined.contains("tagowners")
        || combined.contains("requested tags")
        || combined.contains("invalid or not permitted")
        || combined.contains("not a valid tag")
        || combined.contains("tags are required")
    {
        return AppError::Validation(format!(
            "tag_owners_required: {} (configure tagOwners in your Tailscale ACL policy)",
            err.message
        ));
    }
    AppError::BadGateway(err.message)
}

fn map_headscale_mint_error(err: UpstreamApiError) -> AppError {
    if err.message.contains("SSRF guard") {
        return AppError::Validation(err.message);
    }
    let combined = format!("{} {}", err.message, err.body).to_ascii_lowercase();
    if combined.contains("tagowners")
        || combined.contains("requested tags")
        || combined.contains("invalid or not permitted")
        || combined.contains("invalid tag")
        || combined.contains("acltag")
    {
        return AppError::Validation(format!(
            "tag_owners_required: {} (configure tagOwners in your Headscale ACL policy)",
            err.message
        ));
    }
    if combined.contains("user not found") || combined.contains("failed to find user") {
        return AppError::Validation(format!("headscale_user_not_found: {}", err.message));
    }
    AppError::BadGateway(err.message)
}

// ---------------------------------------------------------------------------
// Validation Helpers
// ---------------------------------------------------------------------------

fn normalize_provider_or_default(raw: &str) -> String {
    let p = raw.trim().to_ascii_lowercase();
    if p == "headscale" {
        "headscale".to_string()
    } else {
        "tailscale".to_string()
    }
}

fn normalize_tailnet_or_default(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        "-".to_string()
    } else {
        t.to_string()
    }
}

pub fn validate_provider(raw: &str) -> Result<String, AppError> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "tailscale" | "headscale" => Ok(normalized),
        _ => Err(AppError::Validation(
            "provider must be 'tailscale' or 'headscale'".to_string(),
        )),
    }
}

pub fn validate_tailnet(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok("-".to_string());
    }
    if trimmed.len() > 128
        || trimmed.chars().any(|c| {
            matches!(c, '/' | '?' | '#' | '\\' | '%') || c.is_whitespace() || c.is_control()
        })
    {
        return Err(AppError::Validation(
            "tailnet contains invalid URL path characters".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_auto_provision_role(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    match trimmed {
        "" | "member" => Ok(trimmed.to_string()),
        _ => Err(AppError::Validation(
            "auto_provision_role must be empty or 'member'".to_string(),
        )),
    }
}

pub fn validate_ssh_user(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 32
        && matches!(bytes[0], b'a'..=b'z' | b'_')
        && bytes[1..]
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
    if !valid {
        return Err(AppError::Validation(
            "ssh_user must match ^[a-z_][a-z0-9_-]{0,31}$".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_ssh_user_or_default(raw: &str) -> String {
    validate_ssh_user(raw).unwrap_or_else(|_| "root".to_string())
}

pub fn validate_preferred_server_url(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| AppError::Validation(format!("Invalid preferred_server_url: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::Validation(
            "preferred_server_url must use http or https".to_string(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(AppError::Validation(
            "preferred_server_url must contain a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::Validation(
            "preferred_server_url must not contain embedded credentials".to_string(),
        ));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

pub fn validate_api_base_url(raw: &str) -> Result<Url, AppError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url =
        ssrf::validate_monitor_url(trimmed).map_err(|e| AppError::Validation(e.to_string()))?;
    let host = url
        .host_str()
        .ok_or_else(|| AppError::Validation("api_base_url has no host".to_string()))?
        .trim_start_matches('[')
        .trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return Err(AppError::Validation(
            "SSRF guard: target 'localhost' is blocked (loopback not allowed)".to_string(),
        ));
    }
    ssrf::reject_literal_unsafe_target(trimmed).map_err(|e| AppError::Validation(e.to_string()))?;
    Ok(url)
}

fn canonical_url_origin(raw: &str) -> Option<(String, String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let port = parsed.port_or_known_default()?;
    Some((scheme, host, port))
}

fn url_origins_differ(requested: &str, existing: &str) -> bool {
    match (
        canonical_url_origin(requested),
        canonical_url_origin(existing),
    ) {
        (Some(a), Some(b)) => a != b,
        (Some(_), None) => true,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Upstream JSON Parsers (Tailscale v2 & Headscale v1)
// ---------------------------------------------------------------------------

fn null_to_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct TailscaleDevicesEnvelope {
    #[serde(default, deserialize_with = "null_to_default")]
    devices: Vec<TailscaleApiDevice>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TailscaleApiDevice {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    node_id: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    name: String,
    #[serde(default, deserialize_with = "null_to_default")]
    hostname: String,
    #[serde(default)]
    os: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    addresses: Vec<String>,
    #[serde(default)]
    authorized: Option<bool>,
    #[serde(default)]
    connected_to_control: Option<bool>,
    #[serde(default)]
    last_seen: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    key_expiry_disabled: bool,
    #[serde(default)]
    expires: Option<String>,
    #[serde(default)]
    client_version: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    tags: Vec<String>,
}

pub fn parse_tailscale_devices_json(body: &str) -> Result<Vec<TailnetDeviceItem>, String> {
    let envelope: TailscaleDevicesEnvelope = serde_json::from_str(body)
        .map_err(|e| format!("Failed to parse Tailscale devices JSON: {e}"))?;
    let now = Utc::now();

    Ok(envelope
        .devices
        .into_iter()
        .map(|d| {
            let stable_id = d.node_id.clone().or_else(|| d.id.clone());
            let id = d.id.or(d.node_id).unwrap_or_else(|| d.name.clone());
            let clean_name = d.name.trim().trim_end_matches('.').to_string();
            let hostname = if d.hostname.trim().is_empty() {
                first_dns_label(&clean_name).to_string()
            } else {
                d.hostname.trim().to_string()
            };
            let online = d
                .connected_to_control
                .unwrap_or_else(|| is_recently_seen(d.last_seen.as_deref(), now));
            let expires = normalize_expiry(d.expires, d.key_expiry_disabled);
            TailnetDeviceItem {
                id,
                name: clean_name,
                hostname,
                os: d.os,
                addresses: d.addresses,
                authorized: d.authorized.unwrap_or(true),
                online,
                last_seen: normalize_go_timestamp(d.last_seen),
                key_expiry_disabled: d.key_expiry_disabled,
                expires,
                client_version: d.client_version,
                tags: d.tags,
                matched_server_id: None,
                matched_server_name: None,
                stable_id,
                ssh_ready: false,
                ssh_host_keys_count: 0,
                pending_knock_id: None,
            }
        })
        .collect())
}

#[derive(Deserialize)]
struct HeadscaleEnvelope {
    #[serde(default)]
    nodes: Option<Vec<HeadscaleNode>>,
    #[serde(default)]
    machines: Option<Vec<HeadscaleNode>>,
}

fn deserialize_string_or_int<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrInt {
        Str(String),
        Int(u64),
    }
    match StringOrInt::deserialize(deserializer)? {
        StringOrInt::Str(s) => Ok(s),
        StringOrInt::Int(n) => Ok(n.to_string()),
    }
}

#[derive(Deserialize)]
struct HeadscaleNode {
    #[serde(deserialize_with = "deserialize_string_or_int")]
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, alias = "givenName")]
    given_name: Option<String>,
    #[serde(default, alias = "ipAddresses", deserialize_with = "null_to_default")]
    ip_addresses: Vec<String>,
    #[serde(default)]
    online: Option<bool>,
    #[serde(default, alias = "lastSeen")]
    last_seen: Option<String>,
    #[serde(default)]
    expiry: Option<String>,
    #[serde(default, deserialize_with = "null_to_default")]
    tags: Vec<String>,
    #[serde(default, alias = "forcedTags", deserialize_with = "null_to_default")]
    forced_tags: Vec<String>,
    #[serde(default, alias = "validTags", deserialize_with = "null_to_default")]
    valid_tags: Vec<String>,
}

pub fn parse_headscale_devices_json(body: &str) -> Result<Vec<TailnetDeviceItem>, String> {
    let envelope: HeadscaleEnvelope = serde_json::from_str(body)
        .map_err(|e| format!("Failed to parse Headscale nodes JSON: {e}"))?;
    let list = envelope.nodes.or(envelope.machines).unwrap_or_default();

    Ok(list
        .into_iter()
        .map(|node| {
            let given = node
                .given_name
                .as_deref()
                .map(|s| s.trim().trim_end_matches('.'))
                .filter(|s| !s.is_empty());
            let raw_name = node
                .name
                .as_deref()
                .map(|s| s.trim().trim_end_matches('.'))
                .filter(|s| !s.is_empty());

            let display_name = given.or(raw_name).unwrap_or(&node.id).to_string();
            let hostname = raw_name.or(given).unwrap_or(&node.id).to_string();

            let is_zero_expiry = node
                .expiry
                .as_deref()
                .is_none_or(|exp| exp.trim().is_empty() || exp.starts_with("0001-01-01"));
            let (key_expiry_disabled, expires) = if is_zero_expiry {
                (true, None)
            } else {
                (false, node.expiry)
            };

            let mut tags = Vec::new();
            for tag in node
                .tags
                .into_iter()
                .chain(node.forced_tags)
                .chain(node.valid_tags)
            {
                let trimmed = tag.trim();
                if !trimmed.is_empty() && !tags.iter().any(|existing| existing == trimmed) {
                    tags.push(trimmed.to_string());
                }
            }

            let stable_id = Some(node.id.clone());
            TailnetDeviceItem {
                id: node.id,
                name: display_name,
                hostname,
                os: None,
                addresses: node.ip_addresses,
                authorized: true,
                online: node.online.unwrap_or(false),
                last_seen: normalize_go_timestamp(node.last_seen),
                key_expiry_disabled,
                expires,
                client_version: None,
                tags,
                matched_server_id: None,
                matched_server_name: None,
                stable_id,
                ssh_ready: false,
                ssh_host_keys_count: 0,
                pending_knock_id: None,
            }
        })
        .collect())
}

fn normalize_go_timestamp(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.starts_with("0001-01-01"))
}

fn normalize_expiry(expires: Option<String>, disabled: bool) -> Option<String> {
    if disabled {
        return None;
    }
    normalize_go_timestamp(expires)
}

fn is_recently_seen(last_seen: Option<&str>, now: DateTime<Utc>) -> bool {
    let Some(raw) = last_seen else {
        return false;
    };
    let Ok(parsed) = DateTime::parse_from_rfc3339(raw) else {
        return false;
    };
    let seen_utc = parsed.with_timezone(&Utc);
    now.signed_duration_since(seen_utc) <= chrono::Duration::minutes(5)
}

pub fn is_key_expiring_soon(device: &TailnetDeviceItem, now: DateTime<Utc>) -> bool {
    if device.key_expiry_disabled {
        return false;
    }
    let Some(ref raw) = device.expires else {
        return false;
    };
    let Ok(parsed) = DateTime::parse_from_rfc3339(raw) else {
        return false;
    };
    parsed.with_timezone(&Utc) <= now + chrono::Duration::days(EXPIRING_SOON_DAYS)
}

// ---------------------------------------------------------------------------
// Device -> Server Auto-Linking
// ---------------------------------------------------------------------------

pub fn link_devices_to_servers(
    mut devices: Vec<TailnetDeviceItem>,
    servers: &[server::Model],
) -> Vec<TailnetDeviceItem> {
    for device in &mut devices {
        if let Some(matched) = find_matching_server(device, servers) {
            device.matched_server_id = Some(matched.id.clone());
            device.matched_server_name = Some(matched.name.clone());
        }
    }
    devices
}

pub fn find_matching_server_by_identity<'a>(
    tailscale_ipv4: Option<&str>,
    tailscale_ipv6: Option<&str>,
    dns_name: Option<&str>,
    hostname: &str,
    servers: &'a [server::Model],
) -> Option<&'a server::Model> {
    let mut addresses = Vec::new();
    if let Some(v4) = tailscale_ipv4 {
        addresses.push(v4.to_string());
    }
    if let Some(v6) = tailscale_ipv6 {
        addresses.push(v6.to_string());
    }
    let synthetic = TailnetDeviceItem {
        id: String::new(),
        name: dns_name.unwrap_or_default().to_string(),
        hostname: hostname.to_string(),
        os: None,
        addresses,
        authorized: true,
        online: true,
        last_seen: None,
        key_expiry_disabled: true,
        expires: None,
        client_version: None,
        tags: Vec::new(),
        matched_server_id: None,
        matched_server_name: None,
        stable_id: None,
        ssh_ready: false,
        ssh_host_keys_count: 0,
        pending_knock_id: None,
    };
    find_matching_server(&synthetic, servers)
}

fn find_matching_server<'a>(
    device: &TailnetDeviceItem,
    servers: &'a [server::Model],
) -> Option<&'a server::Model> {
    let device_ips: Vec<IpAddr> = device
        .addresses
        .iter()
        .filter_map(|a| a.trim().parse::<IpAddr>().ok())
        .collect();

    // Priority 1: IP address match against tailscale_ipv4, tailscale_ipv6, ipv4, or ipv6.
    if !device_ips.is_empty() {
        for srv in servers {
            let candidates = [
                srv.tailscale_ipv4.as_deref(),
                srv.tailscale_ipv6.as_deref(),
                srv.ipv4.as_deref(),
                srv.ipv6.as_deref(),
            ];
            for cand in candidates.into_iter().flatten() {
                if let Ok(srv_ip) = cand.trim().parse::<IpAddr>()
                    && device_ips.contains(&srv_ip)
                {
                    return Some(srv);
                }
            }
        }
    }

    let dev_dns = normalize_dns(&device.name);
    let dev_host = normalize_dns(&device.hostname);
    let dev_short = first_dns_label(&dev_dns);

    // Priority 2: Full MagicDNS match against server.tailscale_dns_name.
    if !dev_dns.is_empty() {
        for srv in servers {
            if let Some(ref srv_dns) = srv.tailscale_dns_name
                && normalize_dns(srv_dns) == dev_dns
            {
                return Some(srv);
            }
        }
    }

    // Priority 3: Hostname / short DNS label match against server.tailscale_dns_name or server.name.
    for srv in servers {
        let srv_name = normalize_dns(&srv.name);
        let srv_dns_short = srv
            .tailscale_dns_name
            .as_deref()
            .map(|d| first_dns_label(&normalize_dns(d)).to_string());

        let matches_host = (!dev_host.is_empty()
            && (srv_name == dev_host || srv_dns_short.as_deref() == Some(dev_host.as_str())))
            || (!dev_short.is_empty()
                && (srv_name == dev_short || srv_dns_short.as_deref() == Some(dev_short)));

        if matches_host {
            return Some(srv);
        }
    }

    None
}

fn normalize_dns(s: &str) -> String {
    s.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn first_dns_label(s: &str) -> &str {
    s.split('.').next().unwrap_or(s)
}

// ---------------------------------------------------------------------------
// Local `tailscaled` Unix Socket Helpers (Status Hint & WhoIs Cross-Check)
// ---------------------------------------------------------------------------

const DEFAULT_TAILSCALED_SOCKETS: &[&str] = &[
    "/var/run/tailscale/tailscaled.sock",
    "/run/tailscale/tailscaled.sock",
    "/var/run/tailscaled.socket",
];

pub(crate) fn extract_listen_port(listen_addr: &str) -> u16 {
    listen_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(9527)
}

pub(crate) fn is_loopback_listen_addr(listen_addr: &str) -> bool {
    let trimmed = listen_addr.trim();
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return sock.ip().is_loopback();
    }
    if let Some((host, _)) = trimmed.rsplit_once(':') {
        let clean = host.trim_start_matches('[').trim_end_matches(']');
        if clean.eq_ignore_ascii_case("localhost") {
            return true;
        }
        if let Ok(ip) = clean.parse::<IpAddr>() {
            return ip.is_loopback();
        }
    }
    false
}

pub(crate) fn detect_local_socket(configured_socket: &str) -> Option<String> {
    let trimmed = configured_socket.trim();
    if !trimmed.is_empty() {
        return std::path::Path::new(trimmed)
            .exists()
            .then(|| trimmed.to_string());
    }
    for sock in DEFAULT_TAILSCALED_SOCKETS {
        if std::path::Path::new(sock).exists() {
            return Some((*sock).to_string());
        }
    }
    None
}

#[cfg(unix)]
pub(crate) async fn localapi_request_with_headers(
    socket_path: &str,
    method: &str,
    path_and_query: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
) -> Option<(u16, HashMap<String, String>, String)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let fut = async {
        let mut stream = tokio::net::UnixStream::connect(socket_path).await.ok()?;
        let mut req = format!(
            "{method} {path_and_query} HTTP/1.1\r\nHost: local-tailscaled.sock\r\n"
        );
        for (name, value) in extra_headers {
            req.push_str(name);
            req.push_str(": ");
            req.push_str(value);
            req.push_str("\r\n");
        }
        match body {
            Some(payload) => {
                req.push_str("Content-Type: application/json\r\n");
                req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
                req.push_str("Connection: close\r\n\r\n");
                req.push_str(payload);
            }
            None if matches!(method, "POST" | "PATCH" | "PUT") => {
                req.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
            }
            None => {
                req.push_str("Connection: close\r\n\r\n");
            }
        }
        stream.write_all(req.as_bytes()).await.ok()?;

        let mut buf = Vec::with_capacity(8192);
        stream.read_to_end(&mut buf).await.ok()?;
        parse_raw_http_response_with_headers(&buf)
    };

    tokio::time::timeout(timeout, fut).await.ok().flatten()
}

#[cfg(not(unix))]
pub(crate) async fn localapi_request_with_headers(
    _socket_path: &str,
    _method: &str,
    _path_and_query: &str,
    _extra_headers: &[(&str, &str)],
    _body: Option<&str>,
    _timeout: Duration,
) -> Option<(u16, HashMap<String, String>, String)> {
    None
}

pub(crate) async fn localapi_request(
    socket_path: &str,
    method: &str,
    path_and_query: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Option<(u16, String)> {
    localapi_request_with_headers(socket_path, method, path_and_query, &[], body, timeout)
        .await
        .map(|(status, _, body)| (status, body))
}

async fn localapi_get(socket_path: &str, path_and_query: &str) -> Option<(u16, String)> {
    localapi_request(
        socket_path,
        "GET",
        path_and_query,
        None,
        Duration::from_millis(800),
    )
    .await
}

fn deserialize_optional_string_or_int<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OptStringOrInt {
        Str(String),
        Uint(u64),
        Int(i64),
    }
    match Option::<OptStringOrInt>::deserialize(deserializer)? {
        None => Ok(None),
        Some(OptStringOrInt::Str(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(OptStringOrInt::Uint(n)) => Ok(Some(n.to_string())),
        Some(OptStringOrInt::Int(n)) => Ok(Some(n.to_string())),
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct LocalFullStatus {
    #[serde(default, rename = "BackendState", deserialize_with = "null_to_default")]
    pub backend_state: String,
    #[serde(default, rename = "AuthURL", deserialize_with = "null_to_default")]
    pub auth_url: String,
    #[serde(default, rename = "TailscaleIPs", deserialize_with = "null_to_default")]
    pub tailscale_ips: Vec<String>,
    #[serde(default, rename = "CertDomains", deserialize_with = "null_to_default")]
    pub cert_domains: Vec<String>,
    #[serde(default, rename = "MagicDNSSuffix", deserialize_with = "null_to_default")]
    pub magic_dns_suffix: String,
    #[serde(default, rename = "CurrentTailnet")]
    pub current_tailnet: Option<LocalCurrentTailnet>,
    #[serde(default, rename = "Self")]
    pub self_node: Option<LocalPeerStatus>,
    #[serde(default, rename = "Peer", deserialize_with = "null_to_default")]
    pub peer: HashMap<String, LocalPeerStatus>,
    #[serde(default, rename = "User", deserialize_with = "null_to_default")]
    pub user: HashMap<String, LocalStatusUserProfile>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct LocalStatusUserProfile {
    #[serde(default, rename = "LoginName", deserialize_with = "null_to_default")]
    pub login_name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct LocalCurrentTailnet {
    #[serde(default, rename = "Name", deserialize_with = "null_to_default")]
    pub name: String,
    #[serde(default, rename = "MagicDNSSuffix", deserialize_with = "null_to_default")]
    pub magic_dns_suffix: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct LocalPeerStatus {
    #[serde(default, rename = "ID", deserialize_with = "null_to_default")]
    pub id: String,
    #[serde(
        default,
        rename = "UserID",
        deserialize_with = "deserialize_optional_string_or_int"
    )]
    pub user_id: Option<String>,
    #[serde(default, rename = "PublicKey", deserialize_with = "null_to_default")]
    pub public_key: String,
    #[serde(default, rename = "HostName", deserialize_with = "null_to_default")]
    pub host_name: String,
    #[serde(default, rename = "DNSName", deserialize_with = "null_to_default")]
    pub dns_name: String,
    #[serde(default, rename = "OS", deserialize_with = "null_to_default")]
    pub os: String,
    #[serde(default, rename = "TailscaleIPs", deserialize_with = "null_to_default")]
    pub tailscale_ips: Vec<String>,
    #[serde(default, rename = "Tags", deserialize_with = "null_to_default")]
    pub tags: Vec<String>,
    #[serde(default, rename = "Online", deserialize_with = "null_to_default")]
    pub online: bool,
    #[serde(default, rename = "LastSeen")]
    pub last_seen: Option<String>,
    #[serde(default, rename = "KeyExpiry")]
    pub key_expiry: Option<String>,
    #[serde(
        default,
        rename = "sshHostKeys",
        alias = "SSH_HostKeys",
        deserialize_with = "null_to_default"
    )]
    pub ssh_host_keys: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalTailscaledProbe {
    pub socket_path: Option<String>,
    pub status: Option<LocalFullStatus>,
    pub error: Option<String>,
}

pub(crate) async fn probe_local_tailscaled_full(configured_socket: &str) -> LocalTailscaledProbe {
    let Some(socket_path) = detect_local_socket(configured_socket) else {
        return LocalTailscaledProbe {
            socket_path: None,
            status: None,
            error: None,
        };
    };

    match localapi_request(
        &socket_path,
        "GET",
        "/localapi/v0/status",
        None,
        Duration::from_millis(1200),
    )
    .await
    {
        Some((200, body)) => match serde_json::from_str::<LocalFullStatus>(&body) {
            Ok(status) => LocalTailscaledProbe {
                socket_path: Some(socket_path),
                status: Some(status),
                error: None,
            },
            Err(err) => LocalTailscaledProbe {
                socket_path: Some(socket_path),
                status: None,
                error: Some(format!("Failed to parse local tailscaled status: {err}")),
            },
        },
        Some((code, _)) => LocalTailscaledProbe {
            socket_path: Some(socket_path),
            status: None,
            error: Some(format!("tailscaled LocalAPI returned HTTP {code}")),
        },
        None => LocalTailscaledProbe {
            socket_path: Some(socket_path),
            status: None,
            error: Some("Unable to connect to local tailscaled socket".to_string()),
        },
    }
}

pub(crate) async fn probe_local_socket_writable(socket_path: &str) -> bool {
    matches!(
        localapi_request(
            socket_path,
            "GET",
            "/localapi/v0/prefs",
            None,
            Duration::from_millis(1000),
        )
        .await,
        Some((200, _))
    )
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct LocalWhoIsFull {
    #[serde(default, rename = "Node")]
    pub node: Option<LocalWhoIsNode>,
    #[serde(default, rename = "UserProfile")]
    pub user_profile: Option<LocalWhoIsUserProfile>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct LocalWhoIsNode {
    #[serde(
        default,
        rename = "ID",
        deserialize_with = "deserialize_optional_string_or_int"
    )]
    pub id: Option<String>,
    #[serde(default, rename = "StableID", deserialize_with = "null_to_default")]
    pub stable_id: String,
    #[serde(default, rename = "Name", deserialize_with = "null_to_default")]
    pub name: String,
    #[serde(default, rename = "Key", deserialize_with = "null_to_default")]
    pub key: String,
    #[serde(default, rename = "Addresses", deserialize_with = "null_to_default")]
    pub addresses: Vec<String>,
    #[serde(default, rename = "ComputedName", deserialize_with = "null_to_default")]
    pub computed_name: String,
    #[serde(default, rename = "Hostinfo")]
    pub hostinfo: Option<LocalWhoIsHostinfo>,
    #[serde(default, rename = "Tags", deserialize_with = "null_to_default")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct LocalWhoIsHostinfo {
    #[serde(default, rename = "Hostname", deserialize_with = "null_to_default")]
    pub hostname: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(crate) struct LocalWhoIsUserProfile {
    #[serde(default, rename = "LoginName", deserialize_with = "null_to_default")]
    pub login_name: String,
    #[serde(default, rename = "DisplayName", deserialize_with = "null_to_default")]
    pub display_name: String,
}

pub(crate) enum LocalWhoIsError {
    SocketUnavailable(String),
    VerificationFailed(String),
}

fn localapi_whois_path(peer_addr: SocketAddr) -> String {
    if peer_addr.is_ipv4() {
        format!("/localapi/v0/whois?addr={peer_addr}")
    } else {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        ser.append_pair("addr", &peer_addr.to_string());
        format!("/localapi/v0/whois?{}", ser.finish())
    }
}

pub(crate) async fn fetch_local_whois(
    configured_socket: &str,
    peer_addr: SocketAddr,
) -> Result<LocalWhoIsFull, LocalWhoIsError> {
    let Some(socket_path) = detect_local_socket(configured_socket) else {
        return Err(LocalWhoIsError::SocketUnavailable(
            "Local tailscaled socket not found".to_string(),
        ));
    };

    let path = localapi_whois_path(peer_addr);

    let Some((status, body)) = localapi_request(
        &socket_path,
        "GET",
        &path,
        None,
        Duration::from_secs(2),
    )
    .await
    else {
        return Err(LocalWhoIsError::SocketUnavailable(
            "Local tailscaled socket is unreachable".to_string(),
        ));
    };

    if status != 200 {
        return Err(LocalWhoIsError::VerificationFailed(
            "Tailscale WhoIs verification failed".to_string(),
        ));
    }

    let parsed = serde_json::from_str::<LocalWhoIsFull>(&body).map_err(|_| {
        LocalWhoIsError::VerificationFailed("Tailscale WhoIs verification failed".to_string())
    })?;

    if parsed.node.is_none() {
        return Err(LocalWhoIsError::VerificationFailed(
            "Tailscale WhoIs verification failed".to_string(),
        ));
    }

    Ok(parsed)
}

pub(crate) fn resolve_local_tailnet_name(status: &LocalFullStatus) -> Option<String> {
    if let Some(ref ct) = status.current_tailnet {
        let name = ct.name.trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
        let suffix = ct.magic_dns_suffix.trim().trim_end_matches('.');
        if !suffix.is_empty() {
            return Some(suffix.to_string());
        }
    }
    let suffix = status.magic_dns_suffix.trim().trim_end_matches('.');
    if !suffix.is_empty() {
        return Some(suffix.to_string());
    }
    None
}

pub(crate) fn self_https_ready(status: &LocalFullStatus) -> bool {
    let Some(dns) = status
        .self_node
        .as_ref()
        .map(|s| s.dns_name.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    status
        .cert_domains
        .iter()
        .any(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(dns))
}

pub(crate) fn is_serve_https_active(
    serve_cfg: &serde_json::Value,
    cert_domains: &[String],
    self_dns: Option<&str>,
    listen_port: u16,
) -> bool {
    let tcp_https = serve_cfg
        .get("TCP")
        .and_then(|v| v.as_object())
        .and_then(|tcp| tcp.get("443"))
        .and_then(|v| v.as_object())
        .and_then(|p| p.get("HTTPS"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !tcp_https {
        return false;
    }

    let Some(web) = serve_cfg.get("Web").and_then(|v| v.as_object()) else {
        return false;
    };

    let mut host_keys: Vec<String> = cert_domains
        .iter()
        .map(|d| d.trim().trim_end_matches('.'))
        .filter(|d| !d.is_empty())
        .map(|d| format!("{d}:443"))
        .collect();
    if let Some(dns) = self_dns
        .map(|d| d.trim().trim_end_matches('.'))
        .filter(|d| !d.is_empty())
    {
        let key = format!("{dns}:443");
        if !host_keys.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
            host_keys.push(key);
        }
    }

    let expected_targets = [
        format!("http://127.0.0.1:{listen_port}"),
        format!("http://localhost:{listen_port}"),
        format!("http://[::1]:{listen_port}"),
    ];

    for (web_key, web_val) in web {
        let key_matches = if host_keys.is_empty() {
            web_key.ends_with(":443")
        } else {
            host_keys.iter().any(|k| k.eq_ignore_ascii_case(web_key))
        };
        if !key_matches {
            continue;
        }
        let Some(proxy) = web_val
            .get("Handlers")
            .and_then(|h| h.as_object())
            .and_then(|h| h.get("/"))
            .and_then(|r| r.as_object())
            .and_then(|r| r.get("Proxy"))
            .and_then(|p| p.as_str())
        else {
            continue;
        };
        let normalized = proxy.trim().trim_end_matches('/');
        if expected_targets
            .iter()
            .any(|t| normalized.eq_ignore_ascii_case(t))
        {
            return true;
        }
    }

    false
}

pub(crate) async fn probe_local_serve_https_active(
    socket_path: &str,
    status: &LocalFullStatus,
    listen_port: u16,
) -> Option<bool> {
    if status.backend_state != "Running" {
        return Some(false);
    }
    let (code, body) = localapi_request(
        socket_path,
        "GET",
        "/localapi/v0/serve-config",
        None,
        Duration::from_millis(1000),
    )
    .await?;
    if code != 200 {
        return None;
    }
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Some(false);
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let self_dns = status
        .self_node
        .as_ref()
        .map(|s| s.dns_name.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty());
    Some(is_serve_https_active(
        &parsed,
        &status.cert_domains,
        self_dns,
        listen_port,
    ))
}

pub(crate) fn derive_url_from_local_status_with_serve(
    status: &LocalFullStatus,
    port: u16,
    serve_https_active: Option<bool>,
) -> Option<String> {
    if !status.backend_state.is_empty() && status.backend_state != "Running" {
        return None;
    }
    if let Some(dns) = status
        .self_node
        .as_ref()
        .map(|s| s.dns_name.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
    {
        let use_https = match serve_https_active {
            Some(active) => active && self_https_ready(status),
            None => self_https_ready(status),
        };
        if use_https {
            return Some(format!("https://{dns}"));
        }
        return Some(format!("http://{dns}:{port}"));
    }
    let ip_candidates = if !status.tailscale_ips.is_empty() {
        &status.tailscale_ips
    } else if let Some(ref me) = status.self_node {
        &me.tailscale_ips
    } else {
        &status.tailscale_ips
    };
    if let Some(ip) = ip_candidates
        .iter()
        .filter_map(|s| s.trim().parse::<Ipv4Addr>().ok())
        .find(|v4| is_cgnat_ipv4(*v4))
    {
        return Some(format!("http://{ip}:{port}"));
    }
    if let Some(ip) = ip_candidates
        .iter()
        .filter_map(|s| s.trim().parse::<Ipv6Addr>().ok())
        .find(|v6| is_tailscale_ipv6(*v6))
    {
        return Some(format!("http://[{ip}]:{port}"));
    }
    None
}

#[allow(dead_code)]
pub(crate) fn derive_url_from_local_status(status: &LocalFullStatus, port: u16) -> Option<String> {
    derive_url_from_local_status_with_serve(status, port, None)
}

pub(crate) fn derive_knock_url(
    status: Option<&LocalFullStatus>,
    listen_addr: &str,
    knock_listen: &str,
    fallback_server_url: Option<&str>,
) -> Option<String> {
    let ips: &[String] = match status {
        Some(s) if s.backend_state.is_empty() || s.backend_state == "Running" => {
            if !s.tailscale_ips.is_empty() {
                &s.tailscale_ips
            } else if let Some(ref me) = s.self_node {
                &me.tailscale_ips
            } else {
                &[]
            }
        }
        _ => &[],
    };

    let self_v4 = ips
        .iter()
        .filter_map(|s| s.trim().split('/').next()?.parse::<Ipv4Addr>().ok())
        .find(|v4| is_cgnat_ipv4(*v4));
    let self_v6 = ips
        .iter()
        .filter_map(|s| s.trim().split('/').next()?.parse::<Ipv6Addr>().ok())
        .find(|v6| is_tailscale_ipv6(*v6));

    let knock_listen = knock_listen.trim();
    if !knock_listen.is_empty() {
        let port = extract_listen_port(knock_listen);
        if let Some(v4) = self_v4 {
            return Some(format!("http://{v4}:{port}"));
        }
        if let Some(v6) = self_v6 {
            return Some(format!("http://[{v6}]:{port}"));
        }
    } else if !is_loopback_listen_addr(listen_addr) {
        let port = extract_listen_port(listen_addr);
        if let Some(v4) = self_v4 {
            return Some(format!("http://{v4}:{port}"));
        }
        if let Some(v6) = self_v6 {
            return Some(format!("http://[{v6}]:{port}"));
        }
    }

    fallback_server_url.map(str::to_string)
}

fn build_devices_from_local_status(status: &LocalFullStatus) -> Vec<TailnetDeviceItem> {
    let mut devices: Vec<TailnetDeviceItem> = status
        .peer
        .values()
        .map(|peer| {
            let clean_dns = peer.dns_name.trim().trim_end_matches('.').to_string();
            let raw_host = peer.host_name.trim().to_string();
            let name = if !clean_dns.is_empty() {
                clean_dns.clone()
            } else {
                raw_host.clone()
            };
            let hostname = if !raw_host.is_empty() {
                raw_host
            } else {
                first_dns_label(&clean_dns).to_string()
            };
            let stable_id = if !peer.id.trim().is_empty() {
                Some(peer.id.trim().to_string())
            } else if !peer.public_key.trim().is_empty() {
                Some(peer.public_key.trim().to_string())
            } else {
                None
            };
            let id = stable_id.clone().unwrap_or_else(|| name.clone());
            let is_zero_expiry = peer
                .key_expiry
                .as_deref()
                .is_none_or(|exp| exp.trim().is_empty() || exp.starts_with("0001-01-01"));
            let (key_expiry_disabled, expires) = if is_zero_expiry {
                (true, None)
            } else {
                (false, normalize_go_timestamp(peer.key_expiry.clone()))
            };
            let os = {
                let trimmed = peer.os.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            };
            TailnetDeviceItem {
                id,
                name,
                hostname,
                os,
                addresses: peer.tailscale_ips.clone(),
                authorized: true,
                online: peer.online,
                last_seen: normalize_go_timestamp(peer.last_seen.clone()),
                key_expiry_disabled,
                expires,
                client_version: None,
                tags: peer.tags.clone(),
                matched_server_id: None,
                matched_server_name: None,
                stable_id,
                ssh_ready: !peer.ssh_host_keys.is_empty(),
                ssh_host_keys_count: peer.ssh_host_keys.len(),
                pending_knock_id: None,
            }
        })
        .collect();

    devices.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.hostname.to_ascii_lowercase().cmp(&b.hostname.to_ascii_lowercase()))
    });
    devices
}

fn enrich_devices_from_local_status(devices: &mut [TailnetDeviceItem], status: &LocalFullStatus) {
    let peers: Vec<&LocalPeerStatus> = status.peer.values().collect();
    for device in devices.iter_mut() {
        let dev_dns = normalize_dns(&device.name);
        let dev_ips: Vec<IpAddr> = device
            .addresses
            .iter()
            .filter_map(|a| a.trim().split('/').next()?.parse::<IpAddr>().ok())
            .collect();

        let matched = peers.iter().copied().find(|peer| {
            if let Some(ref sid) = device.stable_id
                && !peer.id.is_empty()
                && peer.id == *sid
            {
                return true;
            }
            if !dev_ips.is_empty() {
                for addr in &peer.tailscale_ips {
                    if let Some(ip_str) = addr.trim().split('/').next()
                        && let Ok(ip) = ip_str.parse::<IpAddr>()
                        && dev_ips.contains(&ip)
                    {
                        return true;
                    }
                }
            }
            let peer_dns = normalize_dns(&peer.dns_name);
            !dev_dns.is_empty() && !peer_dns.is_empty() && peer_dns == dev_dns
        });

        if let Some(peer) = matched {
            if !peer.ssh_host_keys.is_empty() {
                device.ssh_ready = true;
                device.ssh_host_keys_count = peer.ssh_host_keys.len();
            }
            if !peer.id.trim().is_empty() {
                device.stable_id = Some(peer.id.trim().to_string());
            }
            if device.os.as_deref().is_none_or(|o| o.trim().is_empty()) {
                let peer_os = peer.os.trim();
                if !peer_os.is_empty() {
                    device.os = Some(peer_os.to_string());
                }
            }
        }
    }
}

fn apply_pending_knocks(
    devices: &mut [TailnetDeviceItem],
    pending_by_stable_id: &HashMap<String, String>,
    pending_by_ip: &HashMap<String, String>,
) {
    if pending_by_stable_id.is_empty() && pending_by_ip.is_empty() {
        return;
    }
    for device in devices.iter_mut() {
        if let Some(ref sid) = device.stable_id
            && let Some(knock_id) = pending_by_stable_id.get(sid)
        {
            device.pending_knock_id = Some(knock_id.clone());
            continue;
        }
        for addr in &device.addresses {
            let clean = addr.trim().split('/').next().unwrap_or("").to_ascii_lowercase();
            if let Some(knock_id) = pending_by_ip.get(&clean) {
                device.pending_knock_id = Some(knock_id.clone());
                break;
            }
        }
    }
}

fn parse_raw_http_response_with_headers(raw: &[u8]) -> Option<(u16, HashMap<String, String>, String)> {
    let split_pos = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_str = std::str::from_utf8(&raw[..split_pos]).ok()?;
    let body_bytes = &raw[split_pos + 4..];

    let status_line = header_str.lines().next()?;
    let status_code: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;

    let mut headers = HashMap::new();
    for line in header_str.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let decoded = if is_chunked {
        decode_chunked_body(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    Some((
        status_code,
        headers,
        String::from_utf8_lossy(&decoded).into_owned(),
    ))
}

#[allow(dead_code)]
fn parse_raw_http_response(raw: &[u8]) -> Option<(u16, String)> {
    parse_raw_http_response_with_headers(raw).map(|(code, _, body)| (code, body))
}

fn decode_chunked_body(mut input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = input.windows(2).position(|w| w == b"\r\n")?;
        let size_str = std::str::from_utf8(&input[..line_end])
            .ok()?
            .split(';')
            .next()?
            .trim();
        let chunk_len = usize::from_str_radix(size_str, 16).ok()?;
        input = &input[line_end + 2..];
        if chunk_len == 0 {
            break;
        }
        if input.len() < chunk_len + 2 {
            return None;
        }
        out.extend_from_slice(&input[..chunk_len]);
        input = &input[chunk_len + 2..];
    }
    Some(out)
}

#[derive(Deserialize)]
struct LocalStatusSnippet {
    #[serde(default, rename = "BackendState", deserialize_with = "null_to_default")]
    backend_state: String,
    #[serde(default, rename = "TailscaleIPs", deserialize_with = "null_to_default")]
    tailscale_ips: Vec<String>,
    #[serde(default, rename = "CertDomains", deserialize_with = "null_to_default")]
    cert_domains: Vec<String>,
    #[serde(default, rename = "Self")]
    self_node: Option<LocalSelfNode>,
}

#[derive(Deserialize)]
struct LocalSelfNode {
    #[serde(default, rename = "DNSName", deserialize_with = "null_to_default")]
    dns_name: String,
    #[serde(default, rename = "TailscaleIPs", deserialize_with = "null_to_default")]
    tailscale_ips: Vec<String>,
}

fn parse_local_tailscaled_url_hint(body: &str, port: u16) -> Option<String> {
    let parsed = serde_json::from_str::<LocalStatusSnippet>(body).ok()?;
    if !parsed.backend_state.is_empty() && parsed.backend_state != "Running" {
        return None;
    }
    if let Some(dns) = parsed
        .self_node
        .as_ref()
        .map(|s| s.dns_name.trim().trim_end_matches('.'))
        .filter(|s| !s.is_empty())
    {
        let has_https_cert = parsed
            .cert_domains
            .iter()
            .any(|d| d.trim().trim_end_matches('.').eq_ignore_ascii_case(dns));
        if has_https_cert {
            return Some(format!("https://{dns}"));
        }
        return Some(format!("http://{dns}:{port}"));
    }
    let ip_candidates = if !parsed.tailscale_ips.is_empty() {
        &parsed.tailscale_ips
    } else if let Some(ref me) = parsed.self_node {
        &me.tailscale_ips
    } else {
        &parsed.tailscale_ips
    };
    if let Some(ip) = ip_candidates
        .iter()
        .filter_map(|s| s.trim().parse::<std::net::Ipv4Addr>().ok())
        .find(|v4| is_cgnat_ipv4(*v4))
    {
        return Some(format!("http://{ip}:{port}"));
    }
    None
}

pub async fn probe_local_tailscaled_url_hint(
    configured_socket: &str,
    listen_addr: &str,
) -> Option<String> {
    let candidates: Vec<&str> = if !configured_socket.trim().is_empty() {
        vec![configured_socket.trim()]
    } else {
        DEFAULT_TAILSCALED_SOCKETS.to_vec()
    };

    let port = extract_listen_port(listen_addr);
    for sock in candidates {
        if !std::path::Path::new(sock).exists() {
            continue;
        }
        let Some((200, body)) = localapi_get(sock, "/localapi/v0/status").await else {
            continue;
        };
        if let Ok(full_status) = serde_json::from_str::<LocalFullStatus>(&body) {
            let serve_active = probe_local_serve_https_active(sock, &full_status, port).await;
            if let Some(url) =
                derive_url_from_local_status_with_serve(&full_status, port, serve_active)
            {
                return Some(url);
            }
        }
        if let Some(url) = parse_local_tailscaled_url_hint(&body, port) {
            return Some(url);
        }
    }
    None
}

#[derive(Deserialize)]
struct LocalWhoIsSnippet {
    #[serde(default, rename = "UserProfile")]
    user_profile: Option<LocalUserProfile>,
}

#[derive(Deserialize)]
struct LocalUserProfile {
    #[serde(default, rename = "LoginName", deserialize_with = "null_to_default")]
    login_name: String,
}

/// Optional LocalAPI `/localapi/v0/whois?addr={peer}` cross-check when an
/// explicit `socket_path` is configured and reachable.
///
/// Returns:
/// - `Ok(true)` if no explicit socket is configured/reachable, or if `whois`
///   confirms `expected_login`.
/// - `Ok(false)` if `socket_path` is reachable and `tailscaled` rejects the
///   socket address or reports a different `LoginName`.
pub async fn verify_tailscale_whois_if_configured(
    socket_path: &str,
    peer: SocketAddr,
    expected_login: &str,
) -> bool {
    let sock = socket_path.trim();
    if sock.is_empty() || !std::path::Path::new(sock).exists() {
        return true;
    }
    let path = localapi_whois_path(peer);
    let Some((status, body)) = localapi_get(sock, &path).await else {
        // Socket exists on filesystem but could not be connected (e.g. permission).
        return true;
    };
    if status != 200 {
        return false;
    }
    let Ok(whois) = serde_json::from_str::<LocalWhoIsSnippet>(&body) else {
        return false;
    };
    let Some(profile) = whois.user_profile else {
        return false;
    };
    let actual = profile.login_name.trim();
    !actual.is_empty() && actual.eq_ignore_ascii_case(expected_login.trim())
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::setup_test_db;
    use chrono::Duration as ChronoDuration;

    fn make_server_model(
        id: &str,
        name: &str,
        ipv4: Option<&str>,
        ts_ipv4: Option<&str>,
        ts_dns: Option<&str>,
    ) -> server::Model {
        let now = Utc::now();
        server::Model {
            id: id.to_string(),
            token_hash: None,
            token_prefix: None,
            name: name.to_string(),
            cpu_name: None,
            cpu_cores: None,
            cpu_arch: None,
            os: None,
            kernel_version: None,
            mem_total: None,
            swap_total: None,
            disk_total: None,
            ipv4: ipv4.map(str::to_string),
            ipv6: None,
            region: None,
            country_code: None,
            geo_manual: false,
            virtualization: None,
            agent_version: None,
            group_id: None,
            weight: 0,
            hidden: false,
            remark: None,
            public_remark: None,
            price: None,
            billing_cycle: None,
            currency: None,
            expired_at: None,
            renewal_state: None,
            traffic_limit: None,
            traffic_limit_type: None,
            billing_start_day: None,
            capabilities: 0,
            protocol_version: 1,
            features: "[]".to_string(),
            last_remote_addr: None,
            tailscale_ipv4: ts_ipv4.map(str::to_string),
            tailscale_ipv6: None,
            tailscale_dns_name: ts_dns.map(str::to_string),
            tailscale_tailnet: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn parses_tailscale_v2_devices_and_links_servers() {
        let json = r#"{
            "devices": [
                {
                    "id": "12345",
                    "name": "prod-tokyo.tail1234.ts.net.",
                    "hostname": "prod-tokyo",
                    "os": "linux",
                    "addresses": ["100.88.1.10", "fd7a:115c:a1e0::10"],
                    "authorized": true,
                    "connectedToControl": true,
                    "lastSeen": "2026-11-21T03:00:00Z",
                    "keyExpiryDisabled": false,
                    "expires": "2026-11-25T00:00:00Z",
                    "clientVersion": "1.76.1",
                    "tags": ["tag:prod"]
                },
                {
                    "nodeId": "n999",
                    "name": "db-box.tail1234.ts.net",
                    "hostname": "db-box",
                    "addresses": ["100.88.1.20"],
                    "connectedToControl": false,
                    "keyExpiryDisabled": true,
                    "expires": "2026-11-22T00:00:00Z"
                }
            ]
        }"#;

        let parsed = parse_tailscale_devices_json(json).expect("parse tailscale json");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "prod-tokyo.tail1234.ts.net");
        assert!(parsed[0].online);
        assert!(!parsed[1].online);
        assert!(parsed[1].key_expiry_disabled);
        assert!(parsed[1].expires.is_none());

        let servers = vec![
            make_server_model("srv-1", "Tokyo Edge", None, Some("100.88.1.10"), None),
            make_server_model("srv-2", "db-box", None, None, None),
        ];
        let linked = link_devices_to_servers(parsed, &servers);
        assert_eq!(linked[0].matched_server_id.as_deref(), Some("srv-1"));
        assert_eq!(linked[0].matched_server_name.as_deref(), Some("Tokyo Edge"));
        assert_eq!(linked[1].matched_server_id.as_deref(), Some("srv-2"));
        assert_eq!(linked[1].matched_server_name.as_deref(), Some("db-box"));
    }

    #[test]
    fn parses_headscale_nodes_and_zero_expiry() {
        let json = r#"{
            "nodes": [
                {
                    "id": 1,
                    "name": "hs-node-1",
                    "givenName": "hs-node-1.ts.local",
                    "ipAddresses": ["100.64.0.1"],
                    "online": true,
                    "expiry": "0001-01-01T00:00:00Z",
                    "forcedTags": ["tag:hs"],
                    "validTags": ["tag:hs", "tag:extra"]
                }
            ]
        }"#;
        let parsed = parse_headscale_devices_json(json).expect("parse headscale json");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "1");
        assert_eq!(parsed[0].name, "hs-node-1.ts.local");
        assert_eq!(parsed[0].hostname, "hs-node-1");
        assert!(parsed[0].key_expiry_disabled);
        assert!(parsed[0].expires.is_none());
        assert_eq!(parsed[0].tags, vec!["tag:hs", "tag:extra"]);
    }

    #[test]
    fn parses_headscale_v029_tags_and_go_null_slices() {
        // Real payload from Headscale v0.29.7 GET /api/v1/node after `headscale nodes tag -i 1 -t tag:hub`,
        // plus a second node exercising explicit Go `null` slices on ipAddresses/tags/forcedTags/validTags.
        let hs_json = r#"{
            "nodes": [
                {
                    "id": "1",
                    "name": "sb-ts-hub",
                    "givenName": "sb-ts-hub",
                    "ipAddresses": ["100.64.0.1", "fd7a:115c:a1e0::1"],
                    "online": true,
                    "lastSeen": "2026-11-21T05:30:00.635496004Z",
                    "expiry": null,
                    "tags": ["tag:hub"],
                    "forcedTags": ["tag:hub", "tag:forced"],
                    "validTags": null
                },
                {
                    "id": "2",
                    "name": "sb-ts-nulls",
                    "ipAddresses": null,
                    "online": false,
                    "lastSeen": "0001-01-01T00:00:00Z",
                    "expiry": null,
                    "tags": null,
                    "forcedTags": null,
                    "validTags": null
                }
            ]
        }"#;
        let hs_parsed = parse_headscale_devices_json(hs_json).expect("parse headscale v0.29 json");
        assert_eq!(hs_parsed.len(), 2);
        assert_eq!(hs_parsed[0].id, "1");
        assert_eq!(hs_parsed[0].name, "sb-ts-hub");
        assert_eq!(
            hs_parsed[0].addresses,
            vec!["100.64.0.1", "fd7a:115c:a1e0::1"]
        );
        assert!(hs_parsed[0].online);
        assert!(hs_parsed[0].key_expiry_disabled);
        assert!(hs_parsed[0].expires.is_none());
        assert_eq!(hs_parsed[0].tags, vec!["tag:hub", "tag:forced"]);

        assert_eq!(hs_parsed[1].id, "2");
        assert!(hs_parsed[1].addresses.is_empty());
        assert!(hs_parsed[1].tags.is_empty());
        assert!(hs_parsed[1].last_seen.is_none());

        // Also verify Tailscale v2 envelope/device handles Go `null` slices and fields cleanly.
        let ts_null_envelope = r#"{"devices": null}"#;
        assert!(
            parse_tailscale_devices_json(ts_null_envelope)
                .expect("null devices envelope")
                .is_empty()
        );

        let ts_null_fields = r#"{
            "devices": [
                {
                    "id": "n-null",
                    "name": "null-node.tail.ts.net.",
                    "hostname": null,
                    "addresses": null,
                    "authorized": null,
                    "keyExpiryDisabled": null,
                    "tags": null
                }
            ]
        }"#;
        let ts_parsed =
            parse_tailscale_devices_json(ts_null_fields).expect("null slice fields in device");
        assert_eq!(ts_parsed.len(), 1);
        assert_eq!(ts_parsed[0].hostname, "null-node");
        assert!(ts_parsed[0].addresses.is_empty());
        assert!(ts_parsed[0].authorized);
        assert!(!ts_parsed[0].key_expiry_disabled);
        assert!(ts_parsed[0].tags.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_local_tailscaled_url_hint_accepts_go_null_cert_domains_and_ips() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Live payload captured from tailscaled 1.104.7 `/localapi/v0/status` (`"CertDomains": null`).
        let live_body = r#"{"BackendState":"Running","TailscaleIPs":["100.64.0.1","fd7a:115c:a1e0::1"],"CertDomains":null,"Self":{"DNSName":"sb-ts-hub.tailtest.internal."}}"#;
        assert_eq!(
            parse_local_tailscaled_url_hint(live_body, 9527).as_deref(),
            Some("http://sb-ts-hub.tailtest.internal:9527")
        );

        // Fallback when DNSName is absent/null and top-level TailscaleIPs is null, using Self.TailscaleIPs.
        let self_ip_fallback = r#"{"BackendState":"Running","TailscaleIPs":null,"CertDomains":null,"Self":{"DNSName":null,"TailscaleIPs":["100.64.0.1"]}}"#;
        assert_eq!(
            parse_local_tailscaled_url_hint(self_ip_fallback, 8080).as_deref(),
            Some("http://100.64.0.1:8080")
        );

        // End-to-end over a Unix domain socket via `probe_local_tailscaled_url_hint`.
        let sock_path = std::env::temp_dir().join(format!(
            "sb-ts-hint-{}.sock",
            &uuid::Uuid::new_v4().to_string()[..8]
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener =
            tokio::net::UnixListener::bind(&sock_path).expect("bind mock tailscaled status sock");

        let body_owned = live_body.to_string();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body_owned.len(),
                    body_owned
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let sock_str = sock_path.to_string_lossy().to_string();
        let resolved = probe_local_tailscaled_url_hint(&sock_str, "0.0.0.0:9527").await;
        let _ = std::fs::remove_file(&sock_path);
        assert_eq!(
            resolved.as_deref(),
            Some("http://sb-ts-hub.tailtest.internal:9527")
        );
    }

    #[test]
    fn ssrf_validator_allows_lan_and_tailnet_but_blocks_loopback_and_metadata() {
        assert!(validate_api_base_url("https://api.tailscale.com").is_ok());
        assert!(validate_api_base_url("http://10.0.0.50:8080").is_ok());
        assert!(validate_api_base_url("http://100.64.0.10:8080").is_ok());
        assert!(validate_api_base_url("http://[fd7a:115c:a1e0::1]:8080").is_ok());

        assert!(validate_api_base_url("http://127.0.0.1:8080").is_err());
        assert!(validate_api_base_url("http://[::1]:8080").is_err());
        assert!(validate_api_base_url("http://localhost:8080").is_err());
        assert!(validate_api_base_url("http://169.254.169.254").is_err());
        assert!(validate_api_base_url("ftp://api.tailscale.com").is_err());
        assert!(validate_api_base_url("https://user:secret@api.tailscale.com").is_err());
    }

    #[test]
    fn expiring_key_detection_checks_14_day_window() {
        let now = Utc::now();
        let mut dev = TailnetDeviceItem {
            id: "1".into(),
            name: "n".into(),
            hostname: "n".into(),
            os: None,
            addresses: vec![],
            authorized: true,
            online: true,
            last_seen: None,
            key_expiry_disabled: false,
            expires: Some((now + ChronoDuration::days(5)).to_rfc3339()),
            client_version: None,
            tags: vec![],
            matched_server_id: None,
            matched_server_name: None,
            stable_id: None,
            ssh_ready: false,
            ssh_host_keys_count: 0,
            pending_knock_id: None,
        };
        assert!(is_key_expiring_soon(&dev, now));

        dev.key_expiry_disabled = true;
        assert!(!is_key_expiring_soon(&dev, now));

        dev.key_expiry_disabled = false;
        dev.expires = Some((now + ChronoDuration::days(30)).to_rfc3339());
        assert!(!is_key_expiring_soon(&dev, now));
    }

    #[test]
    fn debug_impls_redact_api_key() {
        let eff = EffectiveTailscaleConfig {
            enabled: true,
            provider: "tailscale".into(),
            api_base_url: "https://api.tailscale.com".into(),
            tailnet: "-".into(),
            api_key: "tskey-api-SUPERSECRET".into(),
            preferred_server_url: String::new(),
            socket_path: String::new(),
            auth_enabled: false,
            auto_provision_role: String::new(),
            discovery_enabled: true,
            knock_listen: String::new(),
            knock_ttl_secs: 600,
            knock_max_pending: 100,
            ssh_deploy_enabled: false,
            ssh_default_user: "root".into(),
            ssh_connect_timeout_secs: 15,
            ssh_deploy_timeout_secs: 180,
            ssh_install_script_url: String::new(),
            auth_mode: "api_key".into(),
            oauth_client_id: String::new(),
            oauth_client_secret: String::new(),
            bare_metal_default_tags: Vec::new(),
            headscale_user: String::new(),
        };
        let formatted = format!("{eff:?}");
        assert!(!formatted.contains("SUPERSECRET"));
        assert!(formatted.contains("<redacted>"));
    }

    #[test]
    fn chunked_http_decoder_reassembles_chunks() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"ok\":t\r\n4\r\nrue}\r\n0\r\n\r\n";
        let (status, body) = parse_raw_http_response(raw).expect("decode chunked");
        assert_eq!(status, 200);
        assert_eq!(body, "{\"ok\":true}");
    }

    #[tokio::test]
    async fn update_config_preserves_clears_and_updates_api_key_without_leaking() {
        let (db, _tmp) = setup_test_db().await;
        let base = TailscaleConfig {
            api_key: "tskey-from-env".to_string(),
            ..TailscaleConfig::default()
        };
        let svc = TailscaleControlService::new(base, "0.0.0.0:9527".to_string());

        // Initially inherits env key.
        let initial = svc.get_admin_config(&db).await.unwrap();
        assert!(initial.has_api_key);

        let (after_none, modified) = svc
            .update_config(
                &db,
                UpdateTailscaleConfigRequest {
                    enabled: true,
                    provider: "tailscale".into(),
                    api_base_url: "https://api.tailscale.com".into(),
                    tailnet: "example.com".into(),
                    api_key: None,
                    preferred_server_url: Some("https://bee.tail.ts.net".into()),
                    auth_enabled: Some(true),
                    auto_provision_role: Some("member".into()),
                    discovery_enabled: None,
                    ssh_deploy_enabled: None,
                    ssh_default_user: None,
                    auth_mode: None,
                    oauth_client_id: None,
                    oauth_client_secret: None,
                    bare_metal_default_tags: None,
                    headscale_user: None,
                },
            )
            .await
            .unwrap();
        assert!(!modified);
        assert!(after_none.has_api_key);
        assert_eq!(
            svc.effective_config(&db).await.unwrap().api_key,
            "tskey-from-env"
        );

        let (after_set, modified) = svc
            .update_config(
                &db,
                UpdateTailscaleConfigRequest {
                    enabled: true,
                    provider: "tailscale".into(),
                    api_base_url: "https://api.tailscale.com".into(),
                    tailnet: "example.com".into(),
                    api_key: Some("tskey-new".into()),
                    preferred_server_url: None,
                    auth_enabled: None,
                    auto_provision_role: None,
                    discovery_enabled: None,
                    ssh_deploy_enabled: None,
                    ssh_default_user: None,
                    auth_mode: None,
                    oauth_client_id: None,
                    oauth_client_secret: None,
                    bare_metal_default_tags: None,
                    headscale_user: None,
                },
            )
            .await
            .unwrap();
        assert!(modified);
        assert!(after_set.has_api_key);
        assert_eq!(
            svc.effective_config(&db).await.unwrap().api_key,
            "tskey-new"
        );

        let (after_clear, modified) = svc
            .update_config(
                &db,
                UpdateTailscaleConfigRequest {
                    enabled: false,
                    provider: "tailscale".into(),
                    api_base_url: "https://api.tailscale.com".into(),
                    tailnet: "-".into(),
                    api_key: Some(String::new()),
                    preferred_server_url: None,
                    auth_enabled: None,
                    auto_provision_role: None,
                    discovery_enabled: None,
                    ssh_deploy_enabled: None,
                    ssh_default_user: None,
                    auth_mode: None,
                    oauth_client_id: None,
                    oauth_client_secret: None,
                    bare_metal_default_tags: None,
                    headscale_user: None,
                },
            )
            .await
            .unwrap();
        assert!(modified);
        assert!(!after_clear.has_api_key);
        assert_eq!(svc.effective_config(&db).await.unwrap().api_key, "");

        let bad_role = svc
            .update_config(
                &db,
                UpdateTailscaleConfigRequest {
                    enabled: false,
                    provider: "tailscale".into(),
                    api_base_url: "https://api.tailscale.com".into(),
                    tailnet: "-".into(),
                    api_key: None,
                    preferred_server_url: None,
                    auth_enabled: Some(true),
                    auto_provision_role: Some("admin".into()),
                    discovery_enabled: None,
                    ssh_deploy_enabled: None,
                    ssh_default_user: None,
                    auth_mode: None,
                    oauth_client_id: None,
                    oauth_client_secret: None,
                    bare_metal_default_tags: None,
                    headscale_user: None,
                },
            )
            .await;
        assert!(matches!(bad_role, Err(AppError::Validation(_))));
    }

    #[test]
    fn localapi_whois_path_encodes_ipv6_socket_addr() {
        let v4: SocketAddr = "100.64.0.1:41234".parse().unwrap();
        assert_eq!(localapi_whois_path(v4), "/localapi/v0/whois?addr=100.64.0.1:41234");

        let v6: SocketAddr = "[fd7a:115c:a1e0::1]:54321".parse().unwrap();
        let path = localapi_whois_path(v6);
        assert_eq!(
            path,
            "/localapi/v0/whois?addr=%5Bfd7a%3A115c%3Aa1e0%3A%3A1%5D%3A54321"
        );
        assert!(!path.contains('[') && !path.contains(']'));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verify_tailscale_whois_if_configured_url_encodes_ipv6_peer() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("tailscaled.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let request_line = req.lines().next().unwrap_or("");
            // Emulate Go net/http rejecting unencoded '[' / ']' in the request target.
            let response = if request_line.contains('[') || request_line.contains(']') {
                "HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\nConnection: close\r\n\r\nBad Request"
            } else if request_line
                == "GET /localapi/v0/whois?addr=%5Bfd7a%3A115c%3Aa1e0%3A%3A1%5D%3A54321 HTTP/1.1"
            {
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"UserProfile\":{\"LoginName\":\"alice@example.com\"}}"
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
            request_line.to_string()
        });

        let peer: SocketAddr = "[fd7a:115c:a1e0::1]:54321".parse().unwrap();
        let ok = verify_tailscale_whois_if_configured(
            sock_path.to_str().unwrap(),
            peer,
            "alice@example.com",
        )
        .await;
        let seen_line = server.await.unwrap();
        assert!(ok, "IPv6 WhoIs check should succeed; request line was: {seen_line}");
    }
}
