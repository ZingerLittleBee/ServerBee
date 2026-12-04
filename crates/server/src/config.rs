use figment::{
    Figment,
    providers::{Env, Format, Toml},
};
use ipnet::IpNet;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct AppConfig {
    #[serde(default = "default_server")]
    pub server: ServerConfig,
    #[serde(default)]
    pub database: DatabaseConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub retention: RetentionConfig,
    #[serde(default)]
    pub rate_limit: RateLimitConfig,
    #[serde(default)]
    pub oauth: OAuthConfig,
    #[serde(default)]
    pub geoip: GeoIpConfig,
    #[serde(default)]
    pub asn: AsnConfig,
    #[serde(default)]
    pub log: LogConfig,
    #[serde(default)]
    pub scheduler: SchedulerConfig,
    #[serde(default)]
    pub upgrade: UpgradeConfig,
    #[serde(default)]
    pub file: FileConfig,
    #[serde(default)]
    pub mobile: MobileConfig,
    #[serde(default)]
    pub push_relay: PushRelayConfig,
    #[serde(default)]
    pub resend: ResendConfig,
    #[serde(default)]
    pub dev: DevConfig,
    #[serde(default)]
    pub firewall: FirewallConfig,
    #[serde(default)]
    pub ip_quality: IpQualityConfig,
    #[serde(default)]
    pub network_probe: NetworkProbeConfig,
    #[serde(default)]
    pub tailscale: TailscaleConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            server: default_server(),
            database: DatabaseConfig::default(),
            auth: AuthConfig::default(),
            retention: RetentionConfig::default(),
            rate_limit: RateLimitConfig::default(),
            oauth: OAuthConfig::default(),
            geoip: GeoIpConfig::default(),
            asn: AsnConfig::default(),
            log: LogConfig::default(),
            scheduler: SchedulerConfig::default(),
            upgrade: UpgradeConfig::default(),
            file: FileConfig::default(),
            mobile: MobileConfig::default(),
            push_relay: PushRelayConfig::default(),
            resend: ResendConfig::default(),
            dev: DevConfig::default(),
            firewall: FirewallConfig::default(),
            ip_quality: IpQualityConfig::default(),
            network_probe: NetworkProbeConfig::default(),
            tailscale: TailscaleConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
    #[serde(default = "default_trusted_proxies")]
    pub trusted_proxies: Vec<IpNet>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatabaseConfig {
    #[serde(default = "default_db_path")]
    pub path: String,
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            path: default_db_path(),
            max_connections: default_max_connections(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthConfig {
    #[serde(default = "default_session_ttl")]
    pub session_ttl: i64,
    /// Whether to set the Secure flag on session cookies.
    /// Defaults to true. Set to false only for development without HTTPS.
    #[serde(default = "default_true")]
    pub secure_cookie: bool,
    /// Maximum number of servers allowed (0 = no limit, best-effort soft cap).
    #[serde(default)]
    pub max_servers: u32,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            session_ttl: default_session_ttl(),
            secure_cookie: true,
            max_servers: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RetentionConfig {
    #[serde(default = "default_7")]
    pub records_days: u32,
    #[serde(default = "default_90")]
    pub records_hourly_days: u32,
    #[serde(default = "default_7")]
    pub gpu_records_days: u32,
    #[serde(default = "default_7")]
    pub ping_records_days: u32,
    #[serde(default = "default_180")]
    pub audit_logs_days: u32,
    #[serde(default = "default_7")]
    pub network_probe_days: u32,
    #[serde(default = "default_90")]
    pub network_probe_hourly_days: u32,
    #[serde(default = "default_7")]
    pub traffic_hourly_days: u32,
    #[serde(default = "default_400")]
    pub traffic_daily_days: u32,
    #[serde(default = "default_7")]
    pub task_results_days: u32,
    #[serde(default = "default_7")]
    pub docker_events_days: u32,
    #[serde(default = "default_30")]
    pub service_monitor_days: u32,
    #[serde(default = "default_30")]
    pub security_event_days: u32,
    #[serde(default = "default_90")]
    pub ip_quality_event_days: u32,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            records_days: 7,
            records_hourly_days: 90,
            gpu_records_days: 7,
            ping_records_days: 7,
            audit_logs_days: 180,
            network_probe_days: 7,
            network_probe_hourly_days: 90,
            traffic_hourly_days: 7,
            traffic_daily_days: 400,
            task_results_days: 7,
            docker_events_days: 7,
            service_monitor_days: 30,
            security_event_days: 30,
            ip_quality_event_days: 90,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct RateLimitConfig {
    #[serde(default = "default_5")]
    pub login_max: u32,
    #[serde(default = "default_10")]
    pub register_max: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            login_max: default_5(),
            register_max: default_10(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct OAuthConfig {
    #[serde(default)]
    pub github: Option<OAuthProviderConfig>,
    #[serde(default)]
    pub google: Option<OAuthProviderConfig>,
    #[serde(default)]
    pub oidc: Option<OIDCProviderConfig>,
    /// Base URL of the ServerBee server (e.g. "https://serverbee.example.com").
    /// Used to construct OAuth callback URLs.
    #[serde(default)]
    pub base_url: String,
    /// Whether to allow automatic user creation on first OAuth login.
    /// Defaults to false. When false, OAuth login only works for existing linked accounts.
    #[serde(default)]
    pub allow_registration: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OAuthProviderConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OIDCProviderConfig {
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret: String,
    #[serde(default = "default_oidc_scopes")]
    pub scopes: Vec<String>,
}

fn default_oidc_scopes() -> Vec<String> {
    vec![
        "openid".to_string(),
        "email".to_string(),
        "profile".to_string(),
    ]
}

#[derive(Debug, Clone, Deserialize, Default)]
#[allow(dead_code)]
pub struct GeoIpConfig {
    #[serde(default)]
    pub mmdb_path: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[allow(dead_code)]
pub struct AsnConfig {
    #[serde(default)]
    pub mmdb_path: String,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct LogConfig {
    #[serde(default = "default_log_level")]
    pub level: String,
    #[serde(default)]
    pub file: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: default_log_level(),
            file: String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SchedulerConfig {
    #[serde(default = "default_utc")]
    pub timezone: String,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            timezone: default_utc(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpgradeChannel {
    #[default]
    Stable,
    Beta,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpgradeConfig {
    #[serde(default = "default_release_base_url")]
    pub release_base_url: String,
    #[serde(default)]
    pub latest_version_url: String,
    #[serde(default)]
    pub channel: UpgradeChannel,
}

fn default_release_base_url() -> String {
    "https://github.com/ZingerLittleBee/ServerBee/releases".to_string()
}

impl Default for UpgradeConfig {
    fn default() -> Self {
        Self {
            release_base_url: default_release_base_url(),
            latest_version_url: String::new(),
            channel: UpgradeChannel::Stable,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct FileConfig {
    /// Maximum file upload size in bytes. Default: 100 MB.
    #[serde(default = "default_max_upload_size")]
    pub max_upload_size: u64,
}

fn default_max_upload_size() -> u64 {
    104_857_600 // 100 MB
}

impl Default for FileConfig {
    fn default() -> Self {
        Self {
            max_upload_size: default_max_upload_size(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MobileConfig {
    #[serde(default = "default_mobile_access_ttl")]
    pub access_ttl: i64,
    #[serde(default = "default_mobile_refresh_ttl")]
    pub refresh_ttl: i64,
}

impl Default for MobileConfig {
    fn default() -> Self {
        Self {
            access_ttl: default_mobile_access_ttl(),
            refresh_ttl: default_mobile_refresh_ttl(),
        }
    }
}

fn default_mobile_access_ttl() -> i64 {
    900
}

fn default_mobile_refresh_ttl() -> i64 {
    2_592_000
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ResendConfig {
    #[serde(default)]
    pub api_key: String,
}

/// Firewall guardrail configuration. The `allow_list` is "tier 2" of the
/// server-side block guardrail: any CIDR or bare IP that overlaps an entry
/// here will be refused by `POST /api/firewall/blocks`. Tier 1 (hard-coded
/// loopback / RFC1918 / link-local / multicast / IPv6 site-local) lives in
/// `service::firewall`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct FirewallConfig {
    /// CIDRs and bare IPs the server refuses to enqueue into any `block_list`.
    /// Accepts a TOML array, or a comma-separated string when loaded from an
    /// environment variable. See
    /// `docs/superpowers/specs/2026-05-21-firewall-blocklist-design.md` § 4.2.
    #[serde(default, deserialize_with = "deserialize_csv_or_seq")]
    pub allow_list: Vec<String>,
}

/// API key for a single IP risk provider.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct RiskProviderKey {
    pub api_key: String,
    /// Optional provider-specific endpoint override. Currently used by
    /// Scamalytics, whose API subdomain (`api1`/`api11`/...) is account-bound.
    /// Empty means "use the provider default".
    #[serde(default)]
    pub endpoint: String,
}

/// Configuration for the `[ip_quality]` section.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct IpQualityConfig {
    /// Primary risk provider. Default: `ipapi_is`. Accepted: `none`, `ipapi_is`, `ip-api`.
    #[serde(default = "default_risk_provider")]
    pub risk_provider: String,

    /// Fallback provider triggered when the primary fails. Default: `ip-api`.
    /// Set to `none` to disable fallback. Accepted: same as `risk_provider`.
    #[serde(default = "default_risk_provider_fallback")]
    pub risk_provider_fallback: String,

    /// Optional API key + endpoint override for ipapi.is. When omitted, the provider
    /// calls `https://api.ipapi.is` anonymously (1000/day per source IP).
    #[serde(default)]
    pub ipapi_is: Option<RiskProviderKey>,
}

impl IpQualityConfig {
    /// Returns warnings for misconfigured provider names. Should be called once
    /// at startup; results are intended for `tracing::warn!`.
    pub fn validate_warnings(&self) -> Vec<String> {
        const VALID: &[&str] = &["none", "ipapi_is", "ip-api"];
        let mut warnings = Vec::new();

        if !VALID.contains(&self.risk_provider.as_str()) {
            warnings.push(format!(
                "unknown risk_provider '{}', no provider will be used",
                self.risk_provider
            ));
        }
        if !VALID.contains(&self.risk_provider_fallback.as_str()) {
            warnings.push(format!(
                "unknown risk_provider_fallback '{}', no fallback will be used",
                self.risk_provider_fallback
            ));
        }
        if self.risk_provider_fallback != "none"
            && self.risk_provider_fallback == self.risk_provider
        {
            warnings.push(
                "risk_provider_fallback matches risk_provider, ignoring fallback".to_string(),
            );
        }

        warnings
    }
}

fn default_risk_provider() -> String {
    "ipapi_is".to_string()
}

fn default_risk_provider_fallback() -> String {
    "ip-api".to_string()
}

/// Accept either a TOML sequence (`["a", "b"]`) or a comma-separated string
/// (`"a,b"`). Comma-separated form is what Figment hands us when the value
/// comes from an environment variable like `SERVERBEE_FIREWALL__ALLOW_LIST`.
fn deserialize_csv_or_seq<'de, D>(de: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::{Error, Visitor};
    use std::fmt;

    struct CsvOrSeq;
    impl<'de> Visitor<'de> for CsvOrSeq {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a sequence of strings or a comma-separated string")
        }
        fn visit_str<E: Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect())
        }
        fn visit_string<E: Error>(self, v: String) -> Result<Self::Value, E> {
            self.visit_str(&v)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(item) = seq.next_element::<String>()? {
                out.push(item);
            }
            Ok(out)
        }
    }
    de.deserialize_any(CsvOrSeq)
}

/// Network probe anomaly classification thresholds. Records with
/// `avg_latency > high_latency_ms` are labelled `high_latency`; records with
/// `avg_latency > very_high_latency_ms` are labelled `very_high_latency`.
#[derive(Debug, Clone, Deserialize)]
pub struct NetworkProbeConfig {
    #[serde(default = "default_high_latency_ms")]
    pub high_latency_ms: f64,
    #[serde(default = "default_very_high_latency_ms")]
    pub very_high_latency_ms: f64,
}

impl Default for NetworkProbeConfig {
    fn default() -> Self {
        Self {
            high_latency_ms: default_high_latency_ms(),
            very_high_latency_ms: default_very_high_latency_ms(),
        }
    }
}

fn default_high_latency_ms() -> f64 {
    500.0
}

fn default_very_high_latency_ms() -> f64 {
    800.0
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct DevConfig {
    #[serde(default)]
    pub demo_data: bool,
}

#[derive(Clone, Deserialize)]
pub struct TailscaleConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_tailscale_provider")]
    pub provider: String,
    #[serde(default = "default_tailscale_api_base_url")]
    pub api_base_url: String,
    #[serde(default = "default_tailscale_tailnet")]
    pub tailnet: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub preferred_server_url: String,
    #[serde(default)]
    pub socket_path: String,
    #[serde(default)]
    pub auth_enabled: bool,
    #[serde(default)]
    pub auto_provision_role: String,
    #[serde(default = "default_true")]
    pub discovery_enabled: bool,
    #[serde(default)]
    pub knock_listen: String,
    #[serde(default = "default_tailscale_knock_ttl_secs")]
    pub knock_ttl_secs: u64,
    #[serde(default = "default_tailscale_knock_max_pending")]
    pub knock_max_pending: usize,
    #[serde(default)]
    pub ssh_deploy_enabled: bool,
    #[serde(default = "default_tailscale_ssh_user")]
    pub ssh_default_user: String,
    #[serde(default = "default_tailscale_ssh_connect_timeout_secs")]
    pub ssh_connect_timeout_secs: u64,
    #[serde(default = "default_tailscale_ssh_deploy_timeout_secs")]
    pub ssh_deploy_timeout_secs: u64,
    #[serde(default)]
    pub ssh_install_script_url: String,
    #[serde(default = "default_tailscale_auth_mode")]
    pub auth_mode: String,
    #[serde(default)]
    pub oauth_client_id: String,
    #[serde(default)]
    pub oauth_client_secret: String,
    #[serde(default, deserialize_with = "deserialize_csv_or_seq")]
    pub bare_metal_default_tags: Vec<String>,
    #[serde(default)]
    pub headscale_user: String,
}

impl std::fmt::Debug for TailscaleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TailscaleConfig")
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

impl Default for TailscaleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: default_tailscale_provider(),
            api_base_url: default_tailscale_api_base_url(),
            tailnet: default_tailscale_tailnet(),
            api_key: String::new(),
            preferred_server_url: String::new(),
            socket_path: String::new(),
            auth_enabled: false,
            auto_provision_role: String::new(),
            discovery_enabled: true,
            knock_listen: String::new(),
            knock_ttl_secs: default_tailscale_knock_ttl_secs(),
            knock_max_pending: default_tailscale_knock_max_pending(),
            ssh_deploy_enabled: false,
            ssh_default_user: default_tailscale_ssh_user(),
            ssh_connect_timeout_secs: default_tailscale_ssh_connect_timeout_secs(),
            ssh_deploy_timeout_secs: default_tailscale_ssh_deploy_timeout_secs(),
            ssh_install_script_url: String::new(),
            auth_mode: default_tailscale_auth_mode(),
            oauth_client_id: String::new(),
            oauth_client_secret: String::new(),
            bare_metal_default_tags: Vec::new(),
            headscale_user: String::new(),
        }
    }
}

fn default_tailscale_auth_mode() -> String {
    "api_key".to_string()
}

fn default_tailscale_ssh_user() -> String {
    "root".to_string()
}

fn default_tailscale_ssh_connect_timeout_secs() -> u64 {
    15
}

fn default_tailscale_ssh_deploy_timeout_secs() -> u64 {
    180
}

fn default_tailscale_knock_ttl_secs() -> u64 {
    600
}

fn default_tailscale_knock_max_pending() -> usize {
    100
}

fn default_tailscale_provider() -> String {
    "tailscale".to_string()
}

fn default_tailscale_api_base_url() -> String {
    "https://api.tailscale.com".to_string()
}

fn default_tailscale_tailnet() -> String {
    "-".to_string()
}

fn default_utc() -> String {
    "UTC".to_string()
}

// Default functions
fn default_trusted_proxies() -> Vec<IpNet> {
    // Trust private/loopback/CGNAT IPs by default so XFF works out-of-the-box
    // behind Docker, Nginx, Caddy, Kubernetes, Tailscale proxies, etc.
    [
        "127.0.0.0/8",
        "::1/128",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "100.64.0.0/10",
        "fc00::/7",
        "fe80::/10",
    ]
    .iter()
    .filter_map(|s| s.parse().ok())
    .collect()
}

fn default_server() -> ServerConfig {
    ServerConfig {
        listen: default_listen(),
        data_dir: default_data_dir(),
        trusted_proxies: default_trusted_proxies(),
    }
}

fn default_listen() -> String {
    "0.0.0.0:9527".to_string()
}

fn default_data_dir() -> String {
    "./data".to_string()
}

fn default_db_path() -> String {
    "serverbee.db".to_string()
}

fn default_max_connections() -> u32 {
    10
}

fn default_session_ttl() -> i64 {
    86400
}

fn default_log_level() -> String {
    "info".to_string()
}

fn default_7() -> u32 {
    7
}

fn default_90() -> u32 {
    90
}

fn default_180() -> u32 {
    180
}

fn default_true() -> bool {
    true
}

fn default_5() -> u32 {
    5
}

fn default_10() -> u32 {
    10
}

fn default_30() -> u32 {
    30
}

fn default_400() -> u32 {
    400
}

impl AppConfig {
    pub fn load() -> anyhow::Result<Self> {
        let config: AppConfig = Figment::new()
            .merge(Toml::file("/etc/serverbee/server.toml"))
            .merge(Toml::file("/opt/serverbee/etc/server.toml"))
            .merge(Toml::file("server.toml"))
            .merge(Env::prefixed("SERVERBEE_").split("__"))
            .extract()?;
        Ok(config)
    }
}

#[cfg(test)]
// `figment::Jail::expect_with` closures must return `Result<(), figment::Error>`;
// figment's `Error` is a large enum, so `result_large_err` fires on every jail
// test. The closure signature is fixed by figment's API and cannot be changed.
#[allow(clippy::result_large_err)]
mod tests {
    use super::*;

    #[test]
    fn test_timezone_parsing() {
        use chrono_tz::Tz;
        assert!("UTC".parse::<Tz>().is_ok());
        assert!("Asia/Shanghai".parse::<Tz>().is_ok());
        assert!("Invalid/Zone".parse::<Tz>().is_err());
    }

    #[test]
    fn test_default_trusted_proxies_includes_private_ranges() {
        let proxies = default_trusted_proxies();
        assert_eq!(proxies.len(), 8);
        // Verify Docker bridge network is covered
        let docker_ip: std::net::IpAddr = "172.17.0.1".parse().unwrap();
        assert!(proxies.iter().any(|net| net.contains(&docker_ip)));
        // Verify localhost is covered
        let localhost: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        assert!(proxies.iter().any(|net| net.contains(&localhost)));
        // Verify RFC 6598 / Tailscale CGNAT is covered
        let tailscale_ip: std::net::IpAddr = "100.100.10.20".parse().unwrap();
        assert!(proxies.iter().any(|net| net.contains(&tailscale_ip)));
        let outside_cgnat: std::net::IpAddr = "100.63.255.255".parse().unwrap();
        assert!(!proxies.iter().any(|net| net.contains(&outside_cgnat)));
        // Verify public IP is NOT covered
        let public_ip: std::net::IpAddr = "8.8.8.8".parse().unwrap();
        assert!(!proxies.iter().any(|net| net.contains(&public_ip)));
    }

    #[test]
    fn tailscale_config_defaults_and_env_overrides() {
        let cfg = AppConfig::default();
        assert!(!cfg.tailscale.enabled);
        assert_eq!(cfg.tailscale.provider, "tailscale");
        assert_eq!(cfg.tailscale.api_base_url, "https://api.tailscale.com");
        assert_eq!(cfg.tailscale.tailnet, "-");
        assert_eq!(cfg.tailscale.api_key, "");
        assert_eq!(cfg.tailscale.preferred_server_url, "");
        assert_eq!(cfg.tailscale.socket_path, "");
        assert!(!cfg.tailscale.auth_enabled);
        assert_eq!(cfg.tailscale.auto_provision_role, "");

        figment::Jail::expect_with(|jail| {
            jail.set_env("SERVERBEE_TAILSCALE__ENABLED", "true");
            jail.set_env("SERVERBEE_TAILSCALE__PROVIDER", "headscale");
            jail.set_env(
                "SERVERBEE_TAILSCALE__API_BASE_URL",
                "https://hs.internal:8080",
            );
            jail.set_env("SERVERBEE_TAILSCALE__TAILNET", "corp");
            jail.set_env("SERVERBEE_TAILSCALE__API_KEY", "hskey-secret");
            jail.set_env(
                "SERVERBEE_TAILSCALE__PREFERRED_SERVER_URL",
                "https://bee.corp.ts.net",
            );
            jail.set_env(
                "SERVERBEE_TAILSCALE__SOCKET_PATH",
                "/var/run/tailscale/tailscaled.sock",
            );
            jail.set_env("SERVERBEE_TAILSCALE__AUTH_ENABLED", "true");
            jail.set_env("SERVERBEE_TAILSCALE__AUTO_PROVISION_ROLE", "member");

            let loaded: AppConfig = figment::Figment::new()
                .merge(figment::providers::Env::prefixed("SERVERBEE_").split("__"))
                .extract()?;
            assert!(loaded.tailscale.enabled);
            assert_eq!(loaded.tailscale.provider, "headscale");
            assert_eq!(loaded.tailscale.api_base_url, "https://hs.internal:8080");
            assert_eq!(loaded.tailscale.tailnet, "corp");
            assert_eq!(loaded.tailscale.api_key, "hskey-secret");
            assert_eq!(
                loaded.tailscale.preferred_server_url,
                "https://bee.corp.ts.net"
            );
            assert_eq!(
                loaded.tailscale.socket_path,
                "/var/run/tailscale/tailscaled.sock"
            );
            assert!(loaded.tailscale.auth_enabled);
            assert_eq!(loaded.tailscale.auto_provision_role, "member");
            assert!(!format!("{:?}", loaded.tailscale).contains("hskey-secret"));
            Ok(())
        });
    }

    #[test]
    fn test_resend_config_default_is_empty() {
        let cfg = ResendConfig::default();
        assert_eq!(cfg.api_key, "");
    }

    #[test]
    fn test_resend_config_reads_env_var() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("SERVERBEE_RESEND__API_KEY", "re_test_abc123");
            let cfg: AppConfig = figment::Figment::new()
                .merge(figment::providers::Env::prefixed("SERVERBEE_").split("__"))
                .extract()
                .expect("resend api key should deserialize from env");
            assert_eq!(cfg.resend.api_key, "re_test_abc123");
            Ok(())
        });
    }

    #[test]
    fn test_app_config_default_has_empty_resend() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.resend.api_key, "");
    }

    #[test]
    fn upgrade_channel_defaults_to_stable_and_accepts_beta() {
        assert_eq!(UpgradeConfig::default().channel, UpgradeChannel::Stable);

        let config: UpgradeConfig = toml::from_str("channel = \"beta\"").unwrap();
        assert_eq!(config.channel, UpgradeChannel::Beta);
        assert!(toml::from_str::<UpgradeConfig>("channel = \"nightly\"").is_err());
    }

    #[test]
    fn app_config_load_rejects_invalid_explicit_values() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("SERVERBEE_DATABASE__MAX_CONNECTIONS", "not-a-number");
            assert!(AppConfig::load().is_err());
            Ok(())
        });
    }

    #[test]
    fn dev_demo_data_defaults_to_disabled_and_reads_env_var() {
        let cfg = AppConfig::default();
        assert!(!cfg.dev.demo_data);

        figment::Jail::expect_with(|jail| {
            jail.set_env("SERVERBEE_DEV__DEMO_DATA", "true");
            let cfg: AppConfig = figment::Figment::new()
                .merge(figment::providers::Env::prefixed("SERVERBEE_").split("__"))
                .extract()
                .expect("dev demo flag should deserialize from env");
            assert!(cfg.dev.demo_data);
            Ok(())
        });
    }

    #[test]
    fn firewall_allow_list_from_env() {
        figment::Jail::expect_with(|jail| {
            jail.set_env(
                "SERVERBEE_FIREWALL__ALLOW_LIST",
                "203.0.113.0/24,198.51.100.5",
            );
            let cfg: AppConfig = figment::Figment::new()
                .merge(figment::providers::Env::prefixed("SERVERBEE_").split("__"))
                .extract()?;
            assert_eq!(
                cfg.firewall.allow_list,
                vec!["203.0.113.0/24", "198.51.100.5"]
            );
            Ok(())
        });
    }

    #[test]
    fn ip_quality_default_provider_is_ipapi_is() {
        // Default config (no env vars, empty TOML) should pick ipapi_is + ip-api fallback.
        // Default::default() leaves Strings empty, so we exercise the serde defaults:
        let cfg: IpQualityConfig = toml::from_str("").unwrap();
        assert_eq!(cfg.risk_provider, "ipapi_is");
        assert_eq!(cfg.risk_provider_fallback, "ip-api");
    }

    #[test]
    fn ip_quality_config_from_env_with_ipapi_is_key() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("SERVERBEE_IP_QUALITY__IPAPI_IS__API_KEY", "test-key-xyz");
            let cfg: AppConfig = figment::Figment::new()
                .merge(figment::providers::Toml::string(""))
                .merge(figment::providers::Env::prefixed("SERVERBEE_").split("__"))
                .extract()
                .unwrap();
            let key = cfg.ip_quality.ipapi_is.expect("ipapi_is config present");
            assert_eq!(key.api_key, "test-key-xyz");
            Ok(())
        });
    }

    #[test]
    fn ip_quality_legacy_provider_env_vars_silently_ignored() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("SERVERBEE_IP_QUALITY__SCAMALYTICS__API_KEY", "ignored");
            jail.set_env("SERVERBEE_IP_QUALITY__ABUSEIPDB__API_KEY", "ignored");
            let cfg: AppConfig = figment::Figment::new()
                .merge(figment::providers::Toml::string(""))
                .merge(figment::providers::Env::prefixed("SERVERBEE_").split("__"))
                .extract()
                .unwrap();
            assert_eq!(cfg.ip_quality.risk_provider, "ipapi_is");
            Ok(())
        });
    }

    #[test]
    fn ip_quality_event_retention_default() {
        assert_eq!(RetentionConfig::default().ip_quality_event_days, 90);
    }

    #[test]
    fn network_probe_thresholds_default_to_500_and_800() {
        let cfg = NetworkProbeConfig::default();
        assert!((cfg.high_latency_ms - 500.0).abs() < f64::EPSILON);
        assert!((cfg.very_high_latency_ms - 800.0).abs() < f64::EPSILON);
    }

    #[test]
    fn network_probe_thresholds_from_env() {
        figment::Jail::expect_with(|jail| {
            jail.set_env("SERVERBEE_NETWORK_PROBE__HIGH_LATENCY_MS", "350");
            jail.set_env("SERVERBEE_NETWORK_PROBE__VERY_HIGH_LATENCY_MS", "600");
            let cfg: AppConfig = figment::Figment::new()
                .merge(figment::providers::Env::prefixed("SERVERBEE_").split("__"))
                .extract()?;
            assert!((cfg.network_probe.high_latency_ms - 350.0).abs() < f64::EPSILON);
            assert!((cfg.network_probe.very_high_latency_ms - 600.0).abs() < f64::EPSILON);
            Ok(())
        });
    }

    #[test]
    fn validate_warnings_clean_for_defaults() {
        let cfg = IpQualityConfig {
            risk_provider: "ipapi_is".to_string(),
            risk_provider_fallback: "ip-api".to_string(),
            ipapi_is: None,
        };
        assert!(cfg.validate_warnings().is_empty());
    }

    #[test]
    fn validate_warnings_unknown_primary() {
        let cfg = IpQualityConfig {
            risk_provider: "scamalytics".to_string(),
            risk_provider_fallback: "ip-api".to_string(),
            ipapi_is: None,
        };
        let warnings = cfg.validate_warnings();
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("unknown risk_provider 'scamalytics'"))
        );
    }

    #[test]
    fn validate_warnings_duplicate_fallback() {
        let cfg = IpQualityConfig {
            risk_provider: "ipapi_is".to_string(),
            risk_provider_fallback: "ipapi_is".to_string(),
            ipapi_is: None,
        };
        let warnings = cfg.validate_warnings();
        assert!(warnings.iter().any(|w| w.contains("matches risk_provider")));
    }

    #[test]
    fn validate_warnings_fallback_none_does_not_trigger_duplicate_check() {
        // risk_provider = "none" AND risk_provider_fallback = "none" should NOT
        // warn about duplicate — both being "none" is the legitimate "fully off" mode.
        let cfg = IpQualityConfig {
            risk_provider: "none".to_string(),
            risk_provider_fallback: "none".to_string(),
            ipapi_is: None,
        };
        let warnings = cfg.validate_warnings();
        assert!(!warnings.iter().any(|w| w.contains("matches risk_provider")));
    }
}

/// The Server sends device targets and encrypted envelopes, never Apple signing credentials.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct PushRelayConfig {
    #[serde(default)]
    pub url: String,
}

impl PushRelayConfig {
    /// A configured base URL permits delivery; reachability is handled by the
    /// durable outbox. Plain HTTP is reserved for loopback integration fixtures.
    pub fn is_configured(&self) -> bool {
        self.url == self.url.trim()
            && url::Url::parse(&self.url).is_ok_and(|url| {
                url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && (url.scheme() == "https"
                        || (url.scheme() == "http"
                            && url.host_str() == Some("127.0.0.1")
                            && url.port().is_some()))
            })
    }
}

#[cfg(test)]
mod push_relay_config_tests {
    use super::PushRelayConfig;

    #[test]
    fn only_valid_https_or_loopback_fixture_base_urls_enable_relay() {
        assert!(!PushRelayConfig::default().is_configured());
        for value in [
            "https://push.serverbee.test",
            "https://push.serverbee.test/prefix/",
            "http://127.0.0.1:12345",
        ] {
            assert!(
                PushRelayConfig { url: value.into() }.is_configured(),
                "{value}"
            );
        }
        for value in [
            "",
            "https://",
            "https:///",
            "http://push.serverbee.test",
            "http://127.0.0.1.evil.test:12345",
            "http://127.0.0.1:invalid",
            "https://user:secret@push.serverbee.test",
            "https://push.serverbee.test?key=secret",
            "https://push.serverbee.test#fragment",
            " https://push.serverbee.test",
        ] {
            assert!(
                !PushRelayConfig { url: value.into() }.is_configured(),
                "{value}"
            );
        }
    }
}
