use std::net::IpAddr;
use std::sync::{Arc, OnceLock, RwLock};

use async_trait::async_trait;
use chrono::{Duration, Utc};
use sea_orm::*;
use serde_json::Value as JsonValue;

use crate::config::IpQualityConfig;
use crate::entity::ip_risk_cache;
use crate::service::geoip::{GeoIpService, is_private};
use serverbee_common::protocol::IpQualitySnapshotData;

// ---------------------------------------------------------------------------
// ProviderResult — intermediate result from a single risk provider call
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ProviderResult {
    pub risk_score: Option<i32>,
    pub is_proxy: Option<bool>,
    pub is_vpn: Option<bool>,
    pub is_hosting: Option<bool>,
    /// Provider-supplied ip_type (e.g. "datacenter", "residential").
    pub ip_type: Option<String>,
    /// Raw provider JSON response (for the `providers` column).
    pub raw: JsonValue,
    // ipapi.is-derived fields. ip-api fallback leaves these as defaults.
    pub is_tor: bool,
    pub is_abuser: bool,
    pub is_mobile: bool,
    pub asn_abuser_score: Option<i32>,
    pub abuse_email: Option<String>,
}

// ---------------------------------------------------------------------------
// ipapi.is response parser
// ---------------------------------------------------------------------------

/// Extract a numeric risk score from an ipapi.is `abuser_score` string.
/// ipapi.is returns strings like `"0.0039 (Low)"`, `"0.5"`, `"null"`.
/// The numeric portion is a 0..=1 fraction; we round (* 100) into 0..=100.
fn parse_ipapi_is_abuser_score(raw: Option<&str>) -> Option<i32> {
    raw.and_then(|s| s.split_whitespace().next())
        .and_then(|n| n.parse::<f64>().ok())
        .map(|f| (f * 100.0).round().clamp(0.0, 100.0) as i32)
}

pub(crate) fn parse_ipapi_is_response(v: JsonValue) -> ProviderResult {
    let raw = v.clone();

    let company_score = v
        .pointer("/company/abuser_score")
        .and_then(JsonValue::as_str);
    let asn_score = v.pointer("/asn/abuser_score").and_then(JsonValue::as_str);

    let ip_type = v
        .pointer("/company/type")
        .or_else(|| v.pointer("/asn/type"))
        .and_then(JsonValue::as_str)
        .map(str::to_string);

    ProviderResult {
        risk_score: parse_ipapi_is_abuser_score(company_score),
        asn_abuser_score: parse_ipapi_is_abuser_score(asn_score),
        is_proxy: v.get("is_proxy").and_then(JsonValue::as_bool),
        is_vpn: v.get("is_vpn").and_then(JsonValue::as_bool),
        is_hosting: v.get("is_datacenter").and_then(JsonValue::as_bool),
        is_tor: v.get("is_tor").and_then(JsonValue::as_bool).unwrap_or(false),
        is_abuser: v.get("is_abuser").and_then(JsonValue::as_bool).unwrap_or(false),
        is_mobile: v.get("is_mobile").and_then(JsonValue::as_bool).unwrap_or(false),
        abuse_email: v
            .pointer("/abuse/email")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        ip_type,
        raw,
    }
}

// ---------------------------------------------------------------------------
// IpRiskProvider trait
// ---------------------------------------------------------------------------

#[async_trait]
pub trait IpRiskProvider: Send + Sync {
    async fn lookup(&self, ip: &str) -> anyhow::Result<ProviderResult>;
    fn name(&self) -> &'static str;
}

// ---------------------------------------------------------------------------
// GeoIP baseline
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct GeoBaseline {
    pub country: Option<String>,
    pub region: Option<String>,
}

/// Look up baseline GeoIP metadata from the local MMDB.
/// Never makes an external network call. Gracefully returns all-`None` if
/// the MMDB is not configured or the IP is private/loopback.
pub fn lookup_geoip_baseline(
    geoip: &Arc<RwLock<Option<GeoIpService>>>,
    ip: &str,
) -> GeoBaseline {
    let Ok(parsed) = ip.parse::<IpAddr>() else {
        return GeoBaseline::default();
    };

    if parsed.is_loopback() || is_private(&parsed) {
        return GeoBaseline::default();
    }

    let guard = geoip.read().unwrap();
    match guard.as_ref() {
        Some(service) => {
            let geo = service.lookup(parsed);
            // The DB-IP Lite Country database only provides country + region.
            GeoBaseline {
                country: geo.country_code,
                region: geo.region,
            }
        }
        None => GeoBaseline::default(),
    }
}

// ---------------------------------------------------------------------------
// ip_type derivation
// ---------------------------------------------------------------------------

/// Derive an `ip_type` string from ASN ranges / flags.
///
/// Priority (highest wins). The proxy/VPN/hosting flags all map to
/// "datacenter": VPN, proxy, and hosting egress traffic all originates from
/// data-center infrastructure rather than a residential/mobile last mile.
/// 1. `is_hosting` → "datacenter"
/// 2. `is_vpn`     → "datacenter"
/// 3. `is_proxy`   → "datacenter"
/// 4. provider-supplied `ip_type` (pass-through)
/// 5. Fallback: "unknown"
pub fn derive_ip_type(
    is_hosting: bool,
    is_vpn: bool,
    is_proxy: bool,
    provider_ip_type: Option<&str>,
) -> String {
    if is_hosting || is_vpn || is_proxy {
        return "datacenter".to_string();
    }
    if let Some(t) = provider_ip_type.filter(|t| !t.is_empty()) {
        return t.to_string();
    }
    "unknown".to_string()
}

// ---------------------------------------------------------------------------
// Risk level derivation
// ---------------------------------------------------------------------------

/// Derive a `risk_level` string from an optional 0-100 risk score.
///
/// - `None`       → "unknown"
/// - 0–33         → "low"
/// - 34–66        → "medium"
/// - 67+          → "high"
pub fn derive_risk_level(score: Option<i32>) -> String {
    match score {
        None => "unknown".to_string(),
        Some(s) if s < 34 => "low".to_string(),
        Some(s) if s < 67 => "medium".to_string(),
        _ => "high".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Fallback-orchestration helpers
// ---------------------------------------------------------------------------

async fn try_provider(
    p: &Option<Box<dyn IpRiskProvider>>,
    ip: &str,
) -> Option<(&'static str, ProviderResult)> {
    let provider = p.as_ref()?;
    let name = provider.name();
    match tokio::time::timeout(std::time::Duration::from_secs(15), provider.lookup(ip)).await {
        Ok(Ok(r)) => {
            tracing::debug!("provider {name} succeeded for {ip}");
            Some((name, r))
        }
        Ok(Err(e)) => {
            tracing::warn!("provider {name} failed for {ip}: {e}");
            None
        }
        Err(_) => {
            tracing::warn!("provider {name} timed out for {ip}");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// IpRiskService
// ---------------------------------------------------------------------------

fn parse_valid_ip(ip: &str) -> Option<IpAddr> {
    ip.trim().parse::<IpAddr>().ok()
}

pub struct IpRiskService {
    pub config: IpQualityConfig,
}

impl IpRiskService {
    pub fn new(config: IpQualityConfig) -> Self {
        Self { config }
    }

    /// Score an IP address:
    /// 1. Validate `ip` as an [`IpAddr`]; invalid/empty values return `None`
    ///    without touching the cache or calling external providers.
    /// 2. Check `ip_risk_cache` — if fresh (< 24h), return the cached snapshot
    ///    before constructing any provider instances.
    /// 3. On cache miss / expired: look up GeoIP baseline + call primary provider,
    ///    then fallback if primary fails.
    /// 4. Upsert `ip_risk_cache`.
    /// 5. Return the `IpQualitySnapshotData`.
    ///
    /// Provider failures are non-fatal: the snapshot is returned with
    /// GeoIP-baseline data and `risk_score = None`.
    pub async fn score_ip(
        &self,
        db: &DatabaseConnection,
        geoip: &Arc<RwLock<Option<GeoIpService>>>,
        ip: &str,
    ) -> Option<IpQualitySnapshotData> {
        let Some(parsed_ip) = parse_valid_ip(ip) else {
            tracing::debug!("score_ip: skipping invalid or empty egress IP");
            return None;
        };
        let canonical_ip = parsed_ip.to_string();

        if let Some(snapshot) = self.read_cache(db, &canonical_ip).await {
            return Some(snapshot);
        }

        let primary = provider_for_config(&self.config, &self.config.risk_provider);
        let fallback = if self.config.risk_provider != "none"
            && self.config.risk_provider_fallback != "none"
            && self.config.risk_provider_fallback != self.config.risk_provider
        {
            provider_for_config(&self.config, &self.config.risk_provider_fallback)
        } else {
            None
        };
        self.score_ip_uncached(db, geoip, &canonical_ip, primary, fallback)
            .await
    }

    /// Score an IP using explicitly provided primary and fallback risk providers.
    ///
    /// Tests inject mock providers directly. Cache and validation logic are
    /// identical to [`Self::score_ip`].
    ///
    /// Returns `None` immediately — without touching the cache — when `ip` is
    /// empty, blank, or not a valid [`IpAddr`].
    pub async fn score_ip_with(
        &self,
        db: &DatabaseConnection,
        geoip: &Arc<RwLock<Option<GeoIpService>>>,
        ip: &str,
        primary: Option<Box<dyn IpRiskProvider>>,
        fallback: Option<Box<dyn IpRiskProvider>>,
    ) -> Option<IpQualitySnapshotData> {
        let Some(parsed_ip) = parse_valid_ip(ip) else {
            tracing::debug!("score_ip_with: skipping invalid or empty egress IP");
            return None;
        };
        let canonical_ip = parsed_ip.to_string();

        if let Some(snapshot) = self.read_cache(db, &canonical_ip).await {
            return Some(snapshot);
        }

        self.score_ip_uncached(db, geoip, &canonical_ip, primary, fallback)
            .await
    }

    async fn score_ip_uncached(
        &self,
        db: &DatabaseConnection,
        geoip: &Arc<RwLock<Option<GeoIpService>>>,
        ip: &str,
        primary: Option<Box<dyn IpRiskProvider>>,
        fallback: Option<Box<dyn IpRiskProvider>>,
    ) -> Option<IpQualitySnapshotData> {
        let baseline = lookup_geoip_baseline(geoip, ip);

        // Try primary, then fallback. Both can be None (no scoring).
        let provider_result = match try_provider(&primary, ip).await {
            Some(hit) => Some(hit),
            None => {
                if primary.is_some() && fallback.is_some() {
                    tracing::info!("primary failed for {ip}, attempting fallback");
                }
                try_provider(&fallback, ip).await
            }
        };

        let (
            risk_score,
            is_proxy,
            is_vpn,
            is_hosting,
            provider_ip_type,
            providers_json,
            is_tor,
            is_abuser,
            is_mobile,
            asn_abuser_score,
            abuse_email,
        ) = match &provider_result {
            Some((name, r)) => {
                let providers_json = serde_json::json!({ *name: r.raw });
                (
                    r.risk_score,
                    r.is_proxy.unwrap_or(false),
                    r.is_vpn.unwrap_or(false),
                    r.is_hosting.unwrap_or(false),
                    r.ip_type.clone(),
                    providers_json,
                    r.is_tor,
                    r.is_abuser,
                    r.is_mobile,
                    r.asn_abuser_score,
                    r.abuse_email.clone(),
                )
            }
            None => {
                if primary.is_some() || fallback.is_some() {
                    tracing::warn!(
                        "both providers failed for {ip}, returning geo-only snapshot"
                    );
                }
                (
                    None,
                    false,
                    false,
                    false,
                    None,
                    serde_json::json!({}),
                    false,
                    false,
                    false,
                    None,
                    None,
                )
            }
        };

        let ip_type = derive_ip_type(is_hosting, is_vpn, is_proxy, provider_ip_type.as_deref());
        let risk_level = derive_risk_level(risk_score);

        let now = Utc::now();
        let snapshot = IpQualitySnapshotData {
            ip: ip.to_string(),
            asn: None,
            as_org: None,
            country: baseline.country,
            region: baseline.region,
            city: None,
            ip_type,
            is_proxy,
            is_vpn,
            is_hosting,
            risk_score,
            risk_level,
            is_tor,
            is_abuser,
            is_mobile,
            asn_abuser_score,
            abuse_email,
            checked_at: now,
        };

        if provider_result.is_some() {
            self.write_cache(db, &snapshot, &providers_json).await;
        }

        Some(snapshot)
    }

    // -----------------------------------------------------------------------
    // Cache helpers
    // -----------------------------------------------------------------------

    /// Read a cache row if it exists and is fresher than 24 hours.
    async fn read_cache(
        &self,
        db: &DatabaseConnection,
        ip: &str,
    ) -> Option<IpQualitySnapshotData> {
        let row = ip_risk_cache::Entity::find_by_id(ip)
            .one(db)
            .await
            .ok()
            .flatten()?;

        let age = Utc::now() - row.checked_at;
        if age > Duration::hours(24) {
            return None;
        }

        Some(IpQualitySnapshotData {
            ip: row.ip,
            asn: row.asn,
            as_org: row.as_org,
            country: row.country,
            region: row.region,
            city: row.city,
            ip_type: row.ip_type,
            is_proxy: row.is_proxy,
            is_vpn: row.is_vpn,
            is_hosting: row.is_hosting,
            risk_score: row.risk_score,
            risk_level: row.risk_level,
            is_tor: row.is_tor,
            is_abuser: row.is_abuser,
            is_mobile: row.is_mobile,
            asn_abuser_score: row.asn_abuser_score,
            abuse_email: row.abuse_email,
            checked_at: row.checked_at,
        })
    }

    /// Upsert a scored result into `ip_risk_cache`.
    async fn write_cache(
        &self,
        db: &DatabaseConnection,
        snapshot: &IpQualitySnapshotData,
        providers_json: &JsonValue,
    ) {
        let providers_str = providers_json.to_string();

        let sql = "INSERT OR REPLACE INTO ip_risk_cache \
            (ip, asn, as_org, country, region, city, ip_type, is_proxy, is_vpn, is_hosting, \
             risk_score, risk_level, is_tor, is_abuser, is_mobile, asn_abuser_score, abuse_email, \
             providers, checked_at) \
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";

        let opt_str = |s: &Option<String>| -> sea_orm::Value {
            match s {
                Some(v) => sea_orm::Value::String(Some(Box::new(v.clone()))),
                None => sea_orm::Value::String(None),
            }
        };
        let opt_int = |v: Option<i32>| -> sea_orm::Value {
            match v {
                Some(n) => sea_orm::Value::Int(Some(n)),
                None => sea_orm::Value::Int(None),
            }
        };

        let result = db
            .execute(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                sql,
                vec![
                    sea_orm::Value::String(Some(Box::new(snapshot.ip.clone()))),
                    opt_str(&snapshot.asn),
                    opt_str(&snapshot.as_org),
                    opt_str(&snapshot.country),
                    opt_str(&snapshot.region),
                    opt_str(&snapshot.city),
                    sea_orm::Value::String(Some(Box::new(snapshot.ip_type.clone()))),
                    sea_orm::Value::Int(Some(snapshot.is_proxy as i32)),
                    sea_orm::Value::Int(Some(snapshot.is_vpn as i32)),
                    sea_orm::Value::Int(Some(snapshot.is_hosting as i32)),
                    opt_int(snapshot.risk_score),
                    sea_orm::Value::String(Some(Box::new(snapshot.risk_level.clone()))),
                    sea_orm::Value::Int(Some(snapshot.is_tor as i32)),
                    sea_orm::Value::Int(Some(snapshot.is_abuser as i32)),
                    sea_orm::Value::Int(Some(snapshot.is_mobile as i32)),
                    opt_int(snapshot.asn_abuser_score),
                    opt_str(&snapshot.abuse_email),
                    sea_orm::Value::String(Some(Box::new(providers_str))),
                    sea_orm::Value::String(Some(Box::new(snapshot.checked_at.to_rfc3339()))),
                ],
            ))
            .await;

        if let Err(e) = result {
            tracing::warn!("Failed to upsert ip_risk_cache: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Provider factory
// ---------------------------------------------------------------------------

static PROVIDER_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// Return the shared `reqwest::Client` with connect and total timeouts.
/// Cloning `reqwest::Client` is an O(1) `Arc` clone that reuses the connection
/// pool and TLS state across all providers and `IpRiskService` invocations.
fn shared_provider_client() -> reqwest::Client {
    PROVIDER_HTTP_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(5))
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

pub fn provider_for_config(
    config: &IpQualityConfig,
    provider_name: &str,
) -> Option<Box<dyn IpRiskProvider>> {
    match provider_name {
        "ipapi_is" => Some(Box::new(IpApiIsProvider::from_config(
            config.ipapi_is.as_ref(),
        )) as Box<dyn IpRiskProvider>),
        "ip-api" => Some(Box::new(IpApiProvider::new()) as Box<dyn IpRiskProvider>),
        "vpndetection" => Some(Box::new(VpnDetectionProvider::new()) as Box<dyn IpRiskProvider>),
        _ => None, // "none" or unknown
    }
}

// ---------------------------------------------------------------------------
// Provider: ip-api.com
//
// NOTE: ip-api.com's free JSON endpoint is HTTP-only (not HTTPS). It also
// prohibits commercial use on the free tier. Enable only for non-commercial
// deployments and ensure you understand the license terms at https://ip-api.com/docs/legal.
// ---------------------------------------------------------------------------

pub const IP_API_DEFAULT_ENDPOINT: &str = "http://ip-api.com";

pub struct IpApiProvider {
    endpoint: String,
    client: reqwest::Client,
}

impl Default for IpApiProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl IpApiProvider {
    pub fn new() -> Self {
        Self::with_endpoint(IP_API_DEFAULT_ENDPOINT)
    }

    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            client: shared_provider_client(),
        }
    }

    pub fn parse_response(json: &str) -> anyhow::Result<ProviderResult> {
        let v: JsonValue = serde_json::from_str(json)?;

        let status = v.get("status").and_then(JsonValue::as_str);
        if status != Some("success") {
            let message = v
                .get("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown error");
            anyhow::bail!(
                "ip-api lookup failed (status={}): {message}",
                status.unwrap_or("missing")
            );
        }

        // ip-api.com does not provide a fraud/risk score.
        // It does provide proxy/hosting info in the pro tier, but the free
        // endpoint does not. We map available fields conservatively.
        let is_hosting = v.get("hosting").and_then(|b| b.as_bool());
        let is_proxy = v.get("proxy").and_then(|b| b.as_bool());

        let ip_type = if is_hosting.unwrap_or(false) || is_proxy.unwrap_or(false) {
            Some("datacenter".to_string())
        } else {
            v.get("org")
                .and_then(|s| s.as_str())
                .map(|_| "isp".to_string())
        };

        Ok(ProviderResult {
            risk_score: None,
            is_proxy,
            is_vpn: None,
            is_hosting,
            ip_type,
            raw: v,
            ..Default::default()
        })
    }
}

#[async_trait]
impl IpRiskProvider for IpApiProvider {
    async fn lookup(&self, ip: &str) -> anyhow::Result<ProviderResult> {
        let parsed: IpAddr = ip
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid IP address for ip-api lookup"))?;
        // NOTE: HTTP only — ip-api.com does not support HTTPS on the free tier.
        let url = format!(
            "{}/json/{parsed}?fields=status,message,country,countryCode,region,regionName,city,zip,lat,lon,timezone,isp,org,as,hosting,proxy,query",
            self.endpoint.trim_end_matches('/')
        );
        let resp = self.client.get(&url).send().await?.error_for_status()?;
        let body = resp.text().await?;
        Self::parse_response(&body)
    }

    fn name(&self) -> &'static str {
        "ip-api"
    }
}

// ---------------------------------------------------------------------------
// Provider: ipapi.is
// ---------------------------------------------------------------------------

pub const IPAPI_IS_DEFAULT_ENDPOINT: &str = "https://api.ipapi.is";

pub struct IpApiIsProvider {
    pub api_key: Option<String>,
    pub endpoint: String,
    client: reqwest::Client,
}

impl IpApiIsProvider {
    pub fn from_config(key: Option<&crate::config::RiskProviderKey>) -> Self {
        let (api_key, endpoint) = match key {
            Some(k) => (
                (!k.api_key.is_empty()).then(|| k.api_key.clone()),
                if k.endpoint.is_empty() {
                    IPAPI_IS_DEFAULT_ENDPOINT.to_string()
                } else {
                    k.endpoint.clone()
                },
            ),
            None => (None, IPAPI_IS_DEFAULT_ENDPOINT.to_string()),
        };
        Self {
            api_key,
            endpoint,
            client: shared_provider_client(),
        }
    }
}

#[async_trait]
impl IpRiskProvider for IpApiIsProvider {
    fn name(&self) -> &'static str {
        "ipapi_is"
    }

    async fn lookup(&self, ip: &str) -> anyhow::Result<ProviderResult> {
        let parsed: IpAddr = ip
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid IP address for ipapi.is lookup"))?;
        let canonical_ip = parsed.to_string();
        let mut params: Vec<(&str, &str)> = vec![("q", canonical_ip.as_str())];
        if let Some(k) = &self.api_key {
            params.push(("key", k.as_str()));
        }
        let base_url = format!("{}/", self.endpoint.trim_end_matches('/'));

        let resp = self
            .client
            .get(&base_url)
            .query(&params)
            .send()
            .await?
            .error_for_status()?
            .json::<JsonValue>()
            .await?;

        Ok(parse_ipapi_is_response(resp))
    }
}

// ---------------------------------------------------------------------------
// Provider: vpndetection.io
//
// No API key. VPN, Tor and relay flags, and the network type (`isp`,
// `hosting`, `business`, `education`, `government`) when the answer has it;
// no numeric risk score.
// ---------------------------------------------------------------------------

pub const VPNDETECTION_ENDPOINT: &str = "https://api.vpndetection.io";

pub(crate) fn parse_vpndetection_response(v: JsonValue) -> ProviderResult {
    let raw = v.clone();

    // Unknown networks are sent with an empty type.
    let ip_type = v
        .pointer("/asn/type")
        .and_then(JsonValue::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string);

    ProviderResult {
        risk_score: None,
        is_vpn: v.get("is_vpn").and_then(JsonValue::as_bool),
        // Relays such as iCloud Private Relay are proxies.
        is_proxy: v.get("is_relay").and_then(JsonValue::as_bool),
        is_hosting: ip_type.as_deref().map(|t| t == "hosting"),
        is_tor: v
            .get("is_tor")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        ip_type,
        raw,
        ..Default::default()
    }
}

pub struct VpnDetectionProvider {
    client: reqwest::Client,
}

impl Default for VpnDetectionProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl VpnDetectionProvider {
    pub fn new() -> Self {
        Self {
            client: shared_provider_client(),
        }
    }
}

#[async_trait]
impl IpRiskProvider for VpnDetectionProvider {
    fn name(&self) -> &'static str {
        "vpndetection"
    }

    async fn lookup(&self, ip: &str) -> anyhow::Result<ProviderResult> {
        let parsed: IpAddr = ip
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid IP address for VPNDetection lookup"))?;
        let resp = self
            .client
            .get(format!("{VPNDETECTION_ENDPOINT}/{parsed}"))
            .send()
            .await?
            .error_for_status()?
            .json::<JsonValue>()
            .await?;

        Ok(parse_vpndetection_response(resp))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::IpQualityConfig;
    use crate::entity::ip_risk_cache;
    use crate::test_utils::setup_test_db;

    // -----------------------------------------------------------------------
    // Task 10 tests: derive_ip_type, trait dispatch, score_ip with "none"
    // -----------------------------------------------------------------------

    #[test]
    fn derive_ip_type_hosting_wins() {
        assert_eq!(derive_ip_type(true, false, false, None), "datacenter");
    }

    #[test]
    fn derive_ip_type_vpn_maps_to_datacenter() {
        assert_eq!(derive_ip_type(false, true, false, None), "datacenter");
    }

    #[test]
    fn derive_ip_type_proxy_maps_to_datacenter() {
        assert_eq!(derive_ip_type(false, false, true, None), "datacenter");
    }

    #[test]
    fn derive_ip_type_provider_passthrough() {
        assert_eq!(
            derive_ip_type(false, false, false, Some("residential")),
            "residential"
        );
    }

    #[test]
    fn derive_ip_type_fallback_unknown() {
        assert_eq!(derive_ip_type(false, false, false, None), "unknown");
    }

    #[test]
    fn derive_ip_type_multiple_flags_datacenter() {
        // hosting + vpn flags both resolve to "datacenter"
        assert_eq!(derive_ip_type(true, true, false, None), "datacenter");
    }

    #[test]
    fn derive_risk_level_none_is_unknown() {
        assert_eq!(derive_risk_level(None), "unknown");
    }

    #[test]
    fn derive_risk_level_thresholds() {
        assert_eq!(derive_risk_level(Some(0)), "low");
        assert_eq!(derive_risk_level(Some(33)), "low");
        assert_eq!(derive_risk_level(Some(34)), "medium");
        assert_eq!(derive_risk_level(Some(66)), "medium");
        assert_eq!(derive_risk_level(Some(67)), "high");
        assert_eq!(derive_risk_level(Some(100)), "high");
    }

    // provider_for_config returns None when provider_name is "none"
    #[test]
    fn provider_for_config_none() {
        let cfg = IpQualityConfig::default();
        assert!(provider_for_config(&cfg, "none").is_none());
    }

    // provider_for_config returns Some(IpApiProvider) for "ip-api"
    #[test]
    fn provider_for_config_ip_api() {
        let cfg = IpQualityConfig {
            risk_provider: "ip-api".to_string(),
            ..Default::default()
        };
        let provider = provider_for_config(&cfg, "ip-api");
        assert!(provider.is_some());
        assert_eq!(provider.unwrap().name(), "ip-api");
    }

    #[tokio::test]
    async fn score_ip_no_provider_returns_geoip_baseline() {
        let (db, _tmp) = setup_test_db().await;
        let cfg = IpQualityConfig {
            risk_provider: "none".to_string(),
            risk_provider_fallback: "none".to_string(),
            ipapi_is: None,
        };
        let service = IpRiskService::new(cfg);
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));

        let result = service.score_ip(&db, &geoip, "1.2.3.4").await
            .expect("non-empty IP should return Some");

        assert_eq!(result.ip, "1.2.3.4");
        assert!(result.risk_score.is_none());
        assert_eq!(result.risk_level, "unknown");
        // GeoIP fields are None when MMDB is not configured
        assert!(result.country.is_none());
        assert!(result.asn.is_none());
    }

    // -----------------------------------------------------------------------
    // Task 11 tests: cache read-through + provider parse fixtures
    // -----------------------------------------------------------------------

    struct MockProvider {
        pub call_count: Arc<std::sync::atomic::AtomicUsize>,
        pub result: ProviderResult,
    }

    impl MockProvider {
        fn new(result: ProviderResult) -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let provider = Self {
                call_count: count.clone(),
                result,
            };
            (provider, count)
        }
    }

    #[async_trait]
    impl IpRiskProvider for MockProvider {
        async fn lookup(&self, _ip: &str) -> anyhow::Result<ProviderResult> {
            self.call_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.result.clone())
        }

        fn name(&self) -> &'static str {
            "mock"
        }
    }

    /// Insert a cache row with a given `checked_at` timestamp.
    async fn insert_cache_row(db: &DatabaseConnection, ip: &str, checked_at: chrono::DateTime<Utc>) {
        let sql = "INSERT OR REPLACE INTO ip_risk_cache \
            (ip, asn, as_org, country, region, city, ip_type, is_proxy, is_vpn, is_hosting, \
             risk_score, risk_level, is_tor, is_abuser, is_mobile, asn_abuser_score, abuse_email, \
             providers, checked_at) \
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";
        db.execute(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            sql,
            vec![
                ip.into(),
                sea_orm::Value::String(None),
                sea_orm::Value::String(None),
                sea_orm::Value::String(None),
                sea_orm::Value::String(None),
                sea_orm::Value::String(None),
                "unknown".into(),
                0i32.into(),
                0i32.into(),
                0i32.into(),
                sea_orm::Value::Int(None),
                "unknown".into(),
                0i32.into(),
                0i32.into(),
                0i32.into(),
                sea_orm::Value::Int(None),
                sea_orm::Value::String(None),
                "{}".into(),
                checked_at.to_rfc3339().into(),
            ],
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cache_hit_skips_provider_call() {
        let (db, _tmp) = setup_test_db().await;
        let service = IpRiskService::new(IpQualityConfig::default());
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));

        let fresh_time = Utc::now() - Duration::hours(1); // 1h ago — fresh
        insert_cache_row(&db, "5.6.7.8", fresh_time).await;

        let (mock, call_count) = MockProvider::new(ProviderResult::default());

        let _result = service
            .score_ip_with(&db, &geoip, "5.6.7.8", Some(Box::new(mock)), None)
            .await;

        assert_eq!(
            call_count.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "provider should not be called on cache hit"
        );
    }

    #[tokio::test]
    async fn cache_miss_calls_provider_and_upserts() {
        let (db, _tmp) = setup_test_db().await;
        let service = IpRiskService::new(IpQualityConfig::default());
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));

        let (mock, call_count) = MockProvider::new(ProviderResult {
            risk_score: Some(42),
            ..Default::default()
        });

        let result = service
            .score_ip_with(&db, &geoip, "9.10.11.12", Some(Box::new(mock)), None)
            .await
            .expect("non-empty IP should return Some");

        assert_eq!(
            call_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "provider should be called on cache miss"
        );
        assert_eq!(result.risk_score, Some(42));

        // Second call — should hit the cache
        let (mock2, call_count2) = MockProvider::new(ProviderResult::default());
        let _result2 = service
            .score_ip_with(&db, &geoip, "9.10.11.12", Some(Box::new(mock2)), None)
            .await;
        assert_eq!(
            call_count2.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "provider should not be called on cache hit after upsert"
        );
    }

    #[tokio::test]
    async fn expired_cache_calls_provider() {
        let (db, _tmp) = setup_test_db().await;
        let service = IpRiskService::new(IpQualityConfig::default());
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));

        // Insert a row that is 25 hours old (expired)
        let expired_time = Utc::now() - Duration::hours(25);
        insert_cache_row(&db, "13.14.15.16", expired_time).await;

        let (mock, call_count) = MockProvider::new(ProviderResult {
            risk_score: Some(77),
            ..Default::default()
        });

        let result = service
            .score_ip_with(&db, &geoip, "13.14.15.16", Some(Box::new(mock)), None)
            .await
            .expect("non-empty IP should return Some");

        assert_eq!(
            call_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "provider should be called when cache is expired"
        );
        assert_eq!(result.risk_score, Some(77));
    }

    // -----------------------------------------------------------------------
    // FIX 1: empty IP must not touch ip_risk_cache
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn score_ip_whitespace_only_returns_none_and_no_cache_row() {
        let (db, _tmp) = setup_test_db().await;
        let service = IpRiskService::new(IpQualityConfig::default());
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));

        let result = service.score_ip(&db, &geoip, "   ").await;
        assert!(result.is_none(), "whitespace-only IP must return None");

        let rows: Vec<ip_risk_cache::Model> = ip_risk_cache::Entity::find()
            .all(&db)
            .await
            .unwrap();
        assert!(
            rows.is_empty(),
            "whitespace IP must not create an ip_risk_cache row"
        );
    }

    // -----------------------------------------------------------------------
    // Provider parse tests using recorded fixture JSON (no live network)
    // -----------------------------------------------------------------------

    #[test]
    fn ipapi_parse_hosting() {
        let json = r#"{
            "status": "success",
            "country": "United States",
            "countryCode": "US",
            "hosting": true,
            "proxy": false,
            "org": "AS14061 DigitalOcean",
            "query": "1.2.3.4"
        }"#;
        let result = IpApiProvider::parse_response(json).expect("valid ip-api response");
        assert_eq!(result.is_hosting, Some(true));
        assert_eq!(result.ip_type, Some("datacenter".to_string()));
    }

    #[test]
    fn ipapi_parse_residential() {
        let json = r#"{
            "status": "success",
            "country": "Germany",
            "countryCode": "DE",
            "hosting": false,
            "proxy": false,
            "org": "AS1234 Deutsche Telekom",
            "query": "5.6.7.8"
        }"#;
        let result = IpApiProvider::parse_response(json).expect("valid ip-api response");
        assert_eq!(result.is_hosting, Some(false));
        assert_eq!(result.ip_type, Some("isp".to_string()));
    }

    #[test]
    fn ipapi_parse_rejects_fail_status_and_invalid_json() {
        let fail_json = r#"{"status":"fail","message":"private range","query":"127.0.0.1"}"#;
        assert!(
            IpApiProvider::parse_response(fail_json).is_err(),
            "status=fail must return Err so fallback runs"
        );
        assert!(
            IpApiProvider::parse_response("<html>502 Bad Gateway</html>").is_err(),
            "malformed JSON must return Err"
        );
        assert!(
            IpApiProvider::parse_response("{}").is_err(),
            "missing status field must return Err"
        );
    }

    #[test]
    fn parse_ipapi_is_full_response_8888() {
        let json = serde_json::json!({
            "ip": "8.8.8.8",
            "is_datacenter": true,
            "is_proxy": false,
            "is_vpn": false,
            "is_tor": false,
            "is_abuser": false,
            "is_mobile": false,
            "company": {
                "name": "Google LLC",
                "abuser_score": "0.0039 (Low)",
                "type": "hosting"
            },
            "asn": {
                "abuser_score": "0.001 (Low)",
                "type": "hosting"
            },
            "abuse": { "email": "network-abuse@google.com" }
        });

        let r = super::parse_ipapi_is_response(json);

        assert_eq!(r.risk_score, Some(0));
        assert_eq!(r.asn_abuser_score, Some(0));
        assert_eq!(r.is_proxy, Some(false));
        assert_eq!(r.is_vpn, Some(false));
        assert_eq!(r.is_hosting, Some(true));
        assert!(!r.is_tor);
        assert!(!r.is_abuser);
        assert!(!r.is_mobile);
        assert_eq!(r.ip_type.as_deref(), Some("hosting"));
        assert_eq!(r.abuse_email.as_deref(), Some("network-abuse@google.com"));
    }

    #[test]
    fn parse_ipapi_is_abuser_score_formats() {
        let cases = vec![
            ("0.0039 (Low)", Some(0)),
            ("0.005", Some(1)),       // 0.005 * 100 = 0.5 → round() = 1 (Rust rounds half away from zero)
            ("0.5 (Medium)", Some(50)),
            ("1.0 (Very High)", Some(100)),
            ("null", None),
            ("garbage", None),
            ("", None),
            ("1.5 (Out of range)", Some(100)),  // clamped from 150
            ("-0.5", Some(0)),                   // clamped from -50
        ];
        for (raw, want) in cases {
            let json = serde_json::json!({
                "company": { "abuser_score": raw }
            });
            let r = super::parse_ipapi_is_response(json);
            assert_eq!(r.risk_score, want, "input was {raw:?}");
        }
    }

    #[test]
    fn parse_ipapi_is_tor_exit_node() {
        let json = serde_json::json!({
            "is_tor": true,
            "is_abuser": true,
            "company": { "abuser_score": "0.85 (Very High)", "type": "isp" }
        });
        let r = super::parse_ipapi_is_response(json);
        assert!(r.is_tor);
        assert!(r.is_abuser);
        assert_eq!(r.risk_score, Some(85));
        assert_eq!(super::derive_risk_level(r.risk_score), "high");
    }

    #[test]
    fn ipapi_is_provider_from_config_no_key() {
        let p = super::IpApiIsProvider::from_config(None);
        assert!(p.api_key.is_none());
        assert_eq!(p.endpoint, super::IPAPI_IS_DEFAULT_ENDPOINT);
    }

    #[test]
    fn ipapi_is_provider_from_config_with_key() {
        let key = crate::config::RiskProviderKey {
            api_key: "abc123".to_string(),
            endpoint: String::new(),
        };
        let p = super::IpApiIsProvider::from_config(Some(&key));
        assert_eq!(p.api_key.as_deref(), Some("abc123"));
        assert_eq!(p.endpoint, super::IPAPI_IS_DEFAULT_ENDPOINT);
    }

    #[test]
    fn ipapi_is_provider_name() {
        let p = super::IpApiIsProvider::from_config(None);
        assert_eq!((&p as &dyn super::IpRiskProvider).name(), "ipapi_is");
    }

    #[test]
    fn provider_for_config_ipapi_is_returns_provider() {
        let cfg = crate::config::IpQualityConfig {
            risk_provider: "ipapi_is".to_string(),
            risk_provider_fallback: "ip-api".to_string(),
            ipapi_is: None,
        };
        let p = super::provider_for_config(&cfg, "ipapi_is");
        assert!(p.is_some());
        assert_eq!(p.unwrap().name(), "ipapi_is");
    }

    #[test]
    fn provider_for_config_unknown_legacy_returns_none() {
        // Legacy provider names (deleted in this refactor) should resolve to None,
        // not panic — this preserves graceful degradation for users still on old config.
        let cfg = crate::config::IpQualityConfig::default();
        assert!(super::provider_for_config(&cfg, "scamalytics").is_none());
        assert!(super::provider_for_config(&cfg, "abuseipdb").is_none());
        assert!(super::provider_for_config(&cfg, "ipqs").is_none());
        assert!(super::provider_for_config(&cfg, "proxycheck").is_none());
    }

    // -----------------------------------------------------------------------
    // Task 10 tests: fallback orchestration
    // -----------------------------------------------------------------------

    use anyhow::anyhow;

    struct AlwaysFailProvider;
    #[async_trait]
    impl IpRiskProvider for AlwaysFailProvider {
        fn name(&self) -> &'static str { "always_fail" }
        async fn lookup(&self, _ip: &str) -> anyhow::Result<ProviderResult> {
            Err(anyhow!("intentional test failure"))
        }
    }

    struct FixedScoreProvider {
        name: &'static str,
        score: i32,
    }
    #[async_trait]
    impl IpRiskProvider for FixedScoreProvider {
        fn name(&self) -> &'static str { self.name }
        async fn lookup(&self, _ip: &str) -> anyhow::Result<ProviderResult> {
            Ok(ProviderResult {
                risk_score: Some(self.score),
                ..Default::default()
            })
        }
    }

    #[tokio::test]
    async fn fallback_invoked_when_primary_fails() {
        let (db, _tmp) = setup_test_db().await;
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));
        let svc = IpRiskService::new(IpQualityConfig::default());
        let result = svc.score_ip_with(
            &db,
            &geoip,
            "5.6.7.8",
            Some(Box::new(AlwaysFailProvider)),
            Some(Box::new(FixedScoreProvider { name: "fb", score: 42 })),
        ).await.expect("snapshot");
        assert_eq!(result.risk_score, Some(42));
    }

    #[tokio::test]
    async fn both_providers_fail_returns_geo_only_snapshot() {
        let (db, _tmp) = setup_test_db().await;
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));
        let svc = IpRiskService::new(IpQualityConfig::default());
        let result = svc.score_ip_with(
            &db,
            &geoip,
            "9.9.9.9",
            Some(Box::new(AlwaysFailProvider)),
            Some(Box::new(AlwaysFailProvider)),
        ).await.expect("snapshot");
        assert!(result.risk_score.is_none());
        assert_eq!(result.risk_level, "unknown");
    }

    #[tokio::test]
    async fn total_provider_failure_is_not_cached_and_retries_on_next_call() {
        let (db, _tmp) = setup_test_db().await;
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));
        let svc = IpRiskService::new(IpQualityConfig::default());

        // First call: both providers fail -> returns geo-only snapshot, does NOT cache.
        let failed = svc
            .score_ip_with(
                &db,
                &geoip,
                "9.9.9.9",
                Some(Box::new(AlwaysFailProvider)),
                Some(Box::new(AlwaysFailProvider)),
            )
            .await
            .expect("geo-only snapshot");
        assert!(failed.risk_score.is_none());
        assert!(
            ip_risk_cache::Entity::find_by_id("9.9.9.9")
                .one(&db)
                .await
                .unwrap()
                .is_none(),
            "total provider failure must not write a 24h cache row"
        );

        // Second call after outage recovers: provider is called and result is cached.
        let (mock, call_count) = MockProvider::new(ProviderResult {
            risk_score: Some(65),
            ..Default::default()
        });
        let recovered = svc
            .score_ip_with(&db, &geoip, "9.9.9.9", Some(Box::new(mock)), None)
            .await
            .expect("recovered snapshot");
        assert_eq!(call_count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(recovered.risk_score, Some(65));
        assert!(
            ip_risk_cache::Entity::find_by_id("9.9.9.9")
                .one(&db)
                .await
                .unwrap()
                .is_some(),
            "successful provider result must be cached"
        );
    }

    async fn spawn_single_http_response(status_line: &'static str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local mock server");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn ipapi_http_429_5xx_and_api_fail_errors_trigger_fallback_without_poisoning_cache() {
        let (db, _tmp) = setup_test_db().await;
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));
        let svc = IpRiskService::new(IpQualityConfig::default());

        let cases = [
            ("198.51.100.1", "429 Too Many Requests", "rate limited"),
            ("198.51.100.2", "503 Service Unavailable", "upstream error"),
            (
                "198.51.100.3",
                "200 OK",
                r#"{"status":"fail","message":"reserved range","query":"198.51.100.3"}"#,
            ),
            ("198.51.100.4", "200 OK", "not-json"),
        ];

        for (ip, status_line, body) in cases {
            let endpoint = spawn_single_http_response(status_line, body).await;
            let primary = IpApiProvider::with_endpoint(endpoint);
            let snapshot = svc
                .score_ip_with(
                    &db,
                    &geoip,
                    ip,
                    Some(Box::new(primary)),
                    Some(Box::new(FixedScoreProvider {
                        name: "fb",
                        score: 88,
                    })),
                )
                .await
                .expect("fallback snapshot");
            assert_eq!(
                snapshot.risk_score,
                Some(88),
                "case ({status_line}, {body}) must fail primary and fall back to secondary provider"
            );
        }

        // Also verify HTTP 429 without fallback does NOT poison ip_risk_cache.
        let endpoint = spawn_single_http_response("429 Too Many Requests", "rate limited").await;
        let primary = IpApiProvider::with_endpoint(endpoint);
        let degraded = svc
            .score_ip_with(&db, &geoip, "198.51.100.5", Some(Box::new(primary)), None)
            .await
            .expect("geo-only snapshot");
        assert!(degraded.risk_score.is_none());
        assert!(
            ip_risk_cache::Entity::find_by_id("198.51.100.5")
                .one(&db)
                .await
                .unwrap()
                .is_none(),
            "HTTP 429 from ip-api without fallback must not poison ip_risk_cache"
        );
    }

    // -----------------------------------------------------------------------
    // RSS2-BUG-015: IP validation prevents URL / query injection
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn score_ip_and_score_ip_with_reject_malformed_or_injected_ip_strings() {
        let (db, _tmp) = setup_test_db().await;
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));
        let svc = IpRiskService::new(IpQualityConfig::default());

        let invalid_inputs = [
            "1.2.3.4&key=stolen",
            "1.2.3.4?fields=all",
            "1.2.3.4/../../admin",
            "1.2.3.4#frag",
            "evil.example.com",
            "not-an-ip",
            "",
            "   ",
        ];

        for bad in invalid_inputs {
            let (mock, call_count) = MockProvider::new(ProviderResult {
                risk_score: Some(50),
                ..Default::default()
            });
            assert!(
                svc.score_ip_with(&db, &geoip, bad, Some(Box::new(mock)), None)
                    .await
                    .is_none(),
                "score_ip_with must return None for invalid IP {bad:?}"
            );
            assert_eq!(
                call_count.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "provider must never be called for invalid IP {bad:?}"
            );
            assert!(
                svc.score_ip(&db, &geoip, bad).await.is_none(),
                "score_ip must return None for invalid IP {bad:?}"
            );
        }

        let rows: Vec<ip_risk_cache::Model> = ip_risk_cache::Entity::find().all(&db).await.unwrap();
        assert!(
            rows.is_empty(),
            "invalid IP strings must never create ip_risk_cache rows"
        );
    }

    #[tokio::test]
    async fn providers_reject_invalid_ip_before_making_http_request() {
        let ip_api = IpApiProvider::with_endpoint("http://127.0.0.1:1");
        let err = ip_api
            .lookup("1.2.3.4/../../secret?foo=bar")
            .await
            .expect_err("IpApiProvider must reject non-IP string");
        assert!(
            err.to_string().contains("invalid IP address"),
            "unexpected error: {err}"
        );

        let key = crate::config::RiskProviderKey {
            api_key: "secret-key".to_string(),
            endpoint: "http://127.0.0.1:1".to_string(),
        };
        let ipapi_is = IpApiIsProvider::from_config(Some(&key));
        let err = ipapi_is
            .lookup("8.8.8.8&redirect=http://evil.test")
            .await
            .expect_err("IpApiIsProvider must reject non-IP string");
        assert!(
            err.to_string().contains("invalid IP address"),
            "unexpected error: {err}"
        );
    }

    // -----------------------------------------------------------------------
    // RSS2-BUG-016: Cache hit short-circuits before provider construction & shared client
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn score_ip_cache_hit_returns_cached_snapshot_without_calling_provider() {
        let (db, _tmp) = setup_test_db().await;
        let geoip: Arc<RwLock<Option<GeoIpService>>> = Arc::new(RwLock::new(None));
        // Point ipapi_is at an unreachable local port; a cache hit must never touch it.
        let cfg = IpQualityConfig {
            risk_provider: "ipapi_is".to_string(),
            risk_provider_fallback: "ip-api".to_string(),
            ipapi_is: Some(crate::config::RiskProviderKey {
                api_key: "k".to_string(),
                endpoint: "http://127.0.0.1:1".to_string(),
            }),
        };
        let svc = IpRiskService::new(cfg);

        insert_cache_row(&db, "203.0.113.10", Utc::now() - Duration::minutes(5)).await;

        let snapshot = svc
            .score_ip(&db, &geoip, " 203.0.113.10 ")
            .await
            .expect("fresh cache entry should be returned");
        assert_eq!(snapshot.ip, "203.0.113.10");
        // Verify the shared client singleton is initialized at most once across providers.
        let p1 = IpApiProvider::new();
        let p2 = IpApiIsProvider::from_config(None);
        assert!(PROVIDER_HTTP_CLIENT.get().is_some());
        drop((p1, p2));
    }

    #[test]
    fn provider_for_config_vpndetection() {
        let cfg = IpQualityConfig::default();
        let provider = provider_for_config(&cfg, "vpndetection");
        assert!(provider.is_some());
        assert_eq!(provider.unwrap().name(), "vpndetection");
    }

    #[test]
    fn parse_vpndetection_vpn() {
        let json = serde_json::json!({
            "ip": "185.65.135.230",
            "is_bogon": false,
            "is_vpn": true,
            "is_relay": false,
            "is_tor": false,
            "location": { "country": "SE", "country_name": "Sweden" },
            "asn": { "asn": 39351, "name": "31173 Services AB", "type": "isp" }
        });
        let r = super::parse_vpndetection_response(json);
        assert_eq!(r.is_vpn, Some(true));
        assert_eq!(r.is_proxy, Some(false));
        assert_eq!(r.is_hosting, Some(false));
        assert!(!r.is_tor);
        assert_eq!(r.ip_type.as_deref(), Some("isp"));
        assert_eq!(r.risk_score, None);
        assert_eq!(
            super::derive_ip_type(false, true, false, r.ip_type.as_deref()),
            "datacenter"
        );
    }

    #[test]
    fn parse_vpndetection_relay_and_hosting() {
        let json = serde_json::json!({
            "is_vpn": false,
            "is_relay": true,
            "is_tor": true,
            "asn": { "asn": 13335, "name": "Cloudflare, Inc.", "type": "hosting" }
        });
        let r = super::parse_vpndetection_response(json);
        assert_eq!(r.is_proxy, Some(true));
        assert_eq!(r.is_hosting, Some(true));
        assert!(r.is_tor);
    }

    #[test]
    fn parse_vpndetection_unknown_network() {
        let json = serde_json::json!({
            "ip": "10.0.0.1",
            "is_bogon": true,
            "is_vpn": false,
            "is_relay": false,
            "is_tor": false,
            "asn": { "asn": 0, "name": "", "type": "" }
        });
        let r = super::parse_vpndetection_response(json);
        assert_eq!(r.ip_type, None);
        assert_eq!(r.is_hosting, None);
        assert_eq!(r.is_vpn, Some(false));
    }
}
