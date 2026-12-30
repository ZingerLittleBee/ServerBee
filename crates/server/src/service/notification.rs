use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderName, HeaderValue};
use sea_orm::*;
use serde::{Deserialize, Serialize};
use serverbee_common::ssrf;
use uuid::Uuid;

use crate::entity::{notification, notification_group};
use crate::error::AppError;

const MAX_CONCURRENT_GROUP_CHANNELS: usize = 16;
const MAX_CONCURRENT_BATCH_DELIVERIES: usize = 32;

pub struct NotificationService;

const FORBIDDEN_WEBHOOK_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
];

static TEST_LOOPBACK_PORTS: LazyLock<Mutex<HashMap<u16, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Scoped guard that permits outbound webhook/Bark requests to `127.0.0.1:<port>`
/// while alive. Only used by unit/integration tests spinning up ephemeral local
/// mock HTTP servers; never called in production, so production always enforces
/// full SSRF blocking on loopback addresses.
#[doc(hidden)]
pub struct TestLoopbackPortGuard {
    port: u16,
}

impl Drop for TestLoopbackPortGuard {
    fn drop(&mut self) {
        if let Ok(mut ports) = TEST_LOOPBACK_PORTS.lock()
            && let Some(count) = ports.get_mut(&self.port)
        {
            if *count <= 1 {
                ports.remove(&self.port);
            } else {
                *count -= 1;
            }
        }
    }
}

fn is_test_loopback_port_allowed(port: u16) -> bool {
    TEST_LOOPBACK_PORTS
        .lock()
        .map(|ports| ports.contains_key(&port))
        .unwrap_or(false)
}

struct SsrfNotificationDnsResolver;

impl Resolve for SsrfNotificationDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = ssrf::resolve_and_check_monitor_async(&host, 0)
                .await
                .map_err(|e| {
                    Box::new(std::io::Error::other(e.to_string())) as Box<dyn Error + Send + Sync>
                })?;
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// Shared HTTP client for user-supplied notification targets (Webhook, Bark).
/// Enforces SSRF DNS checks and disables automatic redirects.
fn user_supplied_notification_http_client() -> Result<&'static reqwest::Client, AppError> {
    static NOTIFICATION_HTTP_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    NOTIFICATION_HTTP_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .dns_resolver(Arc::new(SsrfNotificationDnsResolver))
                .build()
                .map_err(|e| format!("HTTP client error: {e}"))
        })
        .as_ref()
        .map_err(|e| AppError::Internal(e.clone()))
}

/// Shared HTTP client for hardcoded first-party endpoints (`api.telegram.org`,
/// `api.resend.com`). Uses the default DNS resolver so local proxy settings
/// such as `HTTPS_PROXY=http://localhost:7890` are not blocked by the SSRF
/// resolver.
fn first_party_notification_http_client() -> Result<&'static reqwest::Client, AppError> {
    static FIRST_PARTY_NOTIFICATION_HTTP_CLIENT: OnceLock<Result<reqwest::Client, String>> =
        OnceLock::new();
    FIRST_PARTY_NOTIFICATION_HTTP_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| format!("HTTP client error: {e}"))
        })
        .as_ref()
        .map_err(|e| AppError::Internal(e.clone()))
}

fn find_ssrf_error(err: &(dyn Error + 'static)) -> Option<String> {
    let mut current: Option<&(dyn Error + 'static)> = Some(err);
    while let Some(e) = current {
        let msg = e.to_string();
        if msg.contains("SSRF guard") {
            return Some(msg);
        }
        current = e.source();
    }
    None
}

fn validate_notification_url(raw: &str) -> Result<reqwest::Url, AppError> {
    let url =
        ssrf::validate_monitor_url(raw.trim()).map_err(|e| AppError::Validation(e.to_string()))?;
    let host = url
        .host_str()
        .ok_or_else(|| AppError::Validation("Notification URL has no host".to_string()))?;
    let clean_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');

    if clean_host.is_empty() {
        return Err(AppError::Validation(
            "Notification URL has no host".to_string(),
        ));
    }

    if clean_host.eq_ignore_ascii_case("localhost")
        || clean_host.to_ascii_lowercase().ends_with(".localhost")
    {
        return Err(AppError::Validation(format!(
            "SSRF guard: target '{clean_host}' is blocked (loopback not allowed)"
        )));
    }

    if let Ok(ip) = clean_host.parse::<IpAddr>() {
        let allowed_test_loopback = ip == IpAddr::V4(Ipv4Addr::LOCALHOST)
            && url.port().is_some_and(is_test_loopback_port_allowed);
        if !allowed_test_loopback && !ssrf::is_monitor_safe_addr(ip) {
            return Err(AppError::Validation(format!(
                "SSRF guard: target address '{clean_host}' is blocked (loopback/link-local/metadata not allowed)"
            )));
        }
    }

    Ok(url)
}

fn validate_webhook_headers(
    headers: &HashMap<String, String>,
) -> Result<Vec<(HeaderName, HeaderValue)>, AppError> {
    let mut validated = Vec::with_capacity(headers.len());
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes())
            .map_err(|_| AppError::Validation(format!("Invalid webhook header name: '{k}'")))?;
        if FORBIDDEN_WEBHOOK_HEADERS.contains(&name.as_str()) {
            return Err(AppError::Validation(format!(
                "Webhook header '{k}' is not allowed"
            )));
        }
        let value = HeaderValue::from_str(v)
            .map_err(|_| AppError::Validation(format!("Invalid value for webhook header '{k}'")))?;
        validated.push((name, value));
    }
    Ok(validated)
}

fn truncate_for_log(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn render_telegram_html(ctx: &NotifyContext) -> String {
    html_escape::encode_text(&ctx.render(DEFAULT_TEMPLATE)).into_owned()
}

/// Channel-specific configuration stored as JSON in `config_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChannelConfig {
    Webhook {
        url: String,
        #[serde(default = "default_method")]
        method: String,
        #[serde(default)]
        headers: HashMap<String, String>,
        #[serde(default)]
        body_template: Option<String>,
    },
    Telegram {
        bot_token: String,
        chat_id: String,
    },
    Bark {
        server_url: String,
        device_key: String,
    },
    Email {
        from: String,
        to: Vec<String>,
    },
    Apns {
        key_id: String,
        team_id: String,
        private_key: String,
        bundle_id: String,
        #[serde(default)]
        sandbox: bool,
    },
}

fn default_method() -> String {
    "POST".to_string()
}

/// Template context for notification messages.
#[derive(Debug, Clone, Default)]
pub struct NotifyContext {
    pub server_name: String,
    pub server_id: String,
    pub rule_name: String,
    pub rule_id: String,
    pub event: String,
    pub message: String,
    pub time: String,
    pub cpu: String,
    pub memory: String,
}

impl NotifyContext {
    fn render(&self, template: &str) -> String {
        template
            .replace("{{server_name}}", &self.server_name)
            .replace("{{server_id}}", &self.server_id)
            .replace("{{rule_name}}", &self.rule_name)
            .replace("{{event}}", &self.event)
            .replace("{{message}}", &self.message)
            .replace("{{time}}", &self.time)
            .replace("{{cpu}}", &self.cpu)
            .replace("{{memory}}", &self.memory)
    }
}

const DEFAULT_TEMPLATE: &str = "[ServerBee] {{server_name}} {{event}}\n{{message}}\n时间: {{time}}";

const EMAIL_TEXT_TEMPLATE: &str =
    "[ServerBee] {{server_name}} {{event}}\n{{message}}\nTime: {{time}}";

fn is_plausible_email(s: &str) -> bool {
    let (local, domain) = match s.split_once('@') {
        Some(pair) => pair,
        None => return false,
    };
    !local.is_empty() && !domain.is_empty() && domain.contains('.')
}

fn email_header_color(event: &str) -> &'static str {
    match event {
        "triggered" => "#ea580c",
        "resolved" | "recovered" => "#16a34a",
        _ => "#6b7280",
    }
}

fn render_html(ctx: &NotifyContext) -> String {
    let color = email_header_color(&ctx.event);
    let title = format!(
        "[ServerBee] {} {}",
        html_escape::encode_text(&ctx.server_name),
        html_escape::encode_text(&ctx.event),
    );

    let mut rows = String::new();
    let mut add_row = |label: &str, value: &str| {
        if value.is_empty() {
            return;
        }
        rows.push_str(&format!(
            "<tr><td style=\"padding:6px 12px;color:#6b7280;font-size:13px;width:110px\">{}</td>\
             <td style=\"padding:6px 12px;font-size:14px\">{}</td></tr>",
            label,
            html_escape::encode_text(value),
        ));
    };
    add_row("Server", &ctx.server_name);
    add_row("Rule", &ctx.rule_name);
    add_row("Event", &ctx.event);
    add_row("Time", &ctx.time);
    add_row("CPU", &ctx.cpu);
    add_row("Memory", &ctx.memory);
    add_row("Message", &ctx.message);

    format!(
        r#"<!DOCTYPE html>
<html><body style="margin:0;padding:24px;background:#f3f4f6;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif">
<table style="max-width:600px;margin:0 auto;background:#ffffff;border-radius:8px;overflow:hidden;border-collapse:collapse;width:100%">
<tr><td style="background:{color};color:#ffffff;padding:16px 20px;font-size:16px;font-weight:600">{title}</td></tr>
<tr><td style="padding:12px 8px"><table style="width:100%;border-collapse:collapse">{rows}</table></td></tr>
<tr><td style="padding:12px 20px;color:#9ca3af;font-size:12px;text-align:center">Sent by ServerBee</td></tr>
</table>
</body></html>"#,
        color = color,
        title = title,
        rows = rows,
    )
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CreateNotification {
    pub name: String,
    pub notify_type: String,
    pub config_json: serde_json::Value,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UpdateNotification {
    pub name: Option<String>,
    pub notify_type: Option<String>,
    pub config_json: Option<serde_json::Value>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CreateNotificationGroup {
    pub name: String,
    pub notification_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UpdateNotificationGroup {
    pub name: Option<String>,
    pub notification_ids: Option<Vec<String>>,
}

impl NotificationService {
    // ── Notification CRUD ──

    pub async fn list(db: &DatabaseConnection) -> Result<Vec<notification::Model>, AppError> {
        Ok(notification::Entity::find().all(db).await?)
    }

    pub async fn get(db: &DatabaseConnection, id: &str) -> Result<notification::Model, AppError> {
        notification::Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("Notification {id} not found")))
    }

    pub async fn create(
        db: &DatabaseConnection,
        input: CreateNotification,
    ) -> Result<notification::Model, AppError> {
        // Validate config
        let config_str = serde_json::to_string(&input.config_json)
            .map_err(|e| AppError::Validation(format!("Invalid config: {e}")))?;
        Self::parse_config(&input.notify_type, &config_str)?;

        let model = notification::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            name: Set(input.name),
            notify_type: Set(input.notify_type),
            config_json: Set(config_str),
            enabled: Set(input.enabled),
            created_at: Set(Utc::now()),
        };
        Ok(model.insert(db).await?)
    }

    pub async fn update(
        db: &DatabaseConnection,
        id: &str,
        input: UpdateNotification,
    ) -> Result<notification::Model, AppError> {
        let existing = Self::get(db, id).await?;

        let candidate_type = input
            .notify_type
            .clone()
            .unwrap_or_else(|| existing.notify_type.clone());
        let candidate_json = match &input.config_json {
            Some(cj) => serde_json::to_string(cj)
                .map_err(|e| AppError::Validation(format!("Invalid config: {e}")))?,
            None => existing.config_json.clone(),
        };
        Self::parse_config(&candidate_type, &candidate_json)?;

        let mut model: notification::ActiveModel = existing.into();
        if let Some(name) = input.name {
            model.name = Set(name);
        }
        if let Some(notify_type) = input.notify_type {
            model.notify_type = Set(notify_type);
        }
        if input.config_json.is_some() {
            model.config_json = Set(candidate_json);
        }
        if let Some(enabled) = input.enabled {
            model.enabled = Set(enabled);
        }

        Ok(model.update(db).await?)
    }

    pub async fn delete(db: &DatabaseConnection, id: &str) -> Result<(), AppError> {
        let result = notification::Entity::delete_by_id(id).exec(db).await?;
        if result.rows_affected == 0 {
            return Err(AppError::NotFound(format!("Notification {id} not found")));
        }
        Ok(())
    }

    // ── Notification Group CRUD ──

    pub async fn list_groups(
        db: &DatabaseConnection,
    ) -> Result<Vec<notification_group::Model>, AppError> {
        Ok(notification_group::Entity::find().all(db).await?)
    }

    pub async fn get_group(
        db: &DatabaseConnection,
        id: &str,
    ) -> Result<notification_group::Model, AppError> {
        notification_group::Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("Notification group {id} not found")))
    }

    pub async fn create_group(
        db: &DatabaseConnection,
        input: CreateNotificationGroup,
    ) -> Result<notification_group::Model, AppError> {
        let ids_json = serde_json::to_string(&input.notification_ids)
            .map_err(|e| AppError::Validation(format!("Invalid notification_ids: {e}")))?;

        let model = notification_group::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            name: Set(input.name),
            notification_ids_json: Set(ids_json),
            created_at: Set(Utc::now()),
        };
        Ok(model.insert(db).await?)
    }

    pub async fn update_group(
        db: &DatabaseConnection,
        id: &str,
        input: UpdateNotificationGroup,
    ) -> Result<notification_group::Model, AppError> {
        let existing = Self::get_group(db, id).await?;
        let mut model: notification_group::ActiveModel = existing.into();

        if let Some(name) = input.name {
            model.name = Set(name);
        }
        if let Some(notification_ids) = input.notification_ids {
            let ids_json = serde_json::to_string(&notification_ids)
                .map_err(|e| AppError::Validation(format!("Invalid notification_ids: {e}")))?;
            model.notification_ids_json = Set(ids_json);
        }

        Ok(model.update(db).await?)
    }

    pub async fn delete_group(db: &DatabaseConnection, id: &str) -> Result<(), AppError> {
        let result = notification_group::Entity::delete_by_id(id)
            .exec(db)
            .await?;
        if result.rows_affected == 0 {
            return Err(AppError::NotFound(format!(
                "Notification group {id} not found"
            )));
        }
        Ok(())
    }

    // ── Dispatch ──

    /// Send notifications for a group, given a template context.
    pub async fn send_group(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        group_id: &str,
        ctx: &NotifyContext,
    ) -> Result<(), AppError> {
        let group = Self::get_group(db, group_id).await?;
        let ids: Vec<String> =
            serde_json::from_str(&group.notification_ids_json).unwrap_or_default();
        if ids.is_empty() {
            return Ok(());
        }

        let unique_ids: HashSet<String> = ids.iter().cloned().collect();
        let channels_by_id: HashMap<String, notification::Model> = notification::Entity::find()
            .filter(notification::Column::Id.is_in(unique_ids))
            .filter(notification::Column::Enabled.eq(true))
            .all(db)
            .await?
            .into_iter()
            .map(|n| (n.id.clone(), n))
            .collect();

        let targets: Vec<notification::Model> = ids
            .into_iter()
            .filter_map(|nid| channels_by_id.get(&nid).cloned())
            .collect();

        stream::iter(targets)
            .for_each_concurrent(MAX_CONCURRENT_GROUP_CHANNELS, |n| async move {
                if let Err(e) = Self::dispatch(db, config, &n, ctx).await {
                    tracing::error!(
                        "Failed to send notification {} ({}): {e}",
                        n.name,
                        n.notify_type
                    );
                }
            })
            .await;
        Ok(())
    }

    /// Batch-resolve notification groups and fan out all channel deliveries with
    /// bounded concurrency. Errors are logged per group/channel so one flaky
    /// endpoint cannot block or fail unrelated alerts.
    pub(crate) async fn send_group_batch(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        items: Vec<(String, NotifyContext)>,
    ) {
        if items.is_empty() {
            return;
        }

        let unique_group_ids: HashSet<String> = items.iter().map(|(gid, _)| gid.clone()).collect();
        let groups: HashMap<String, Vec<String>> = match notification_group::Entity::find()
            .filter(notification_group::Column::Id.is_in(unique_group_ids))
            .all(db)
            .await
        {
            Ok(rows) => rows
                .into_iter()
                .map(|g| {
                    let ids: Vec<String> =
                        serde_json::from_str(&g.notification_ids_json).unwrap_or_default();
                    (g.id, ids)
                })
                .collect(),
            Err(e) => {
                tracing::error!("Failed to batch-load notification groups: {e}");
                return;
            }
        };

        let unique_channel_ids: HashSet<String> = groups
            .values()
            .flat_map(|ids| ids.iter().cloned())
            .collect();
        if unique_channel_ids.is_empty() {
            return;
        }

        let channels_by_id: HashMap<String, notification::Model> =
            match notification::Entity::find()
                .filter(notification::Column::Id.is_in(unique_channel_ids))
                .filter(notification::Column::Enabled.eq(true))
                .all(db)
                .await
            {
                Ok(rows) => rows.into_iter().map(|n| (n.id.clone(), n)).collect(),
                Err(e) => {
                    tracing::error!("Failed to batch-load notification channels: {e}");
                    return;
                }
            };

        let mut deliveries: Vec<(notification::Model, Arc<NotifyContext>)> = Vec::new();
        for (group_id, ctx) in items {
            let Some(ids) = groups.get(&group_id) else {
                tracing::error!(
                    "Failed to send alert notification: Notification group {group_id} not found"
                );
                continue;
            };
            let shared_ctx = Arc::new(ctx);
            for nid in ids {
                if let Some(channel) = channels_by_id.get(nid) {
                    deliveries.push((channel.clone(), Arc::clone(&shared_ctx)));
                }
            }
        }

        stream::iter(deliveries)
            .for_each_concurrent(MAX_CONCURRENT_BATCH_DELIVERIES, |(n, ctx)| async move {
                if let Err(e) = Self::dispatch(db, config, &n, &ctx).await {
                    tracing::error!(
                        "Failed to send notification {} ({}): {e}",
                        n.name,
                        n.notify_type
                    );
                }
            })
            .await;
    }

    /// Send a single notification (used for testing).
    pub async fn test_notification(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        id: &str,
    ) -> Result<(), AppError> {
        let n = Self::get(db, id).await?;
        let ctx = NotifyContext {
            server_name: "Test Server".to_string(),
            server_id: "test-server-id".to_string(),
            rule_id: "test-rule-id".to_string(),
            rule_name: "Test Rule".to_string(),
            event: "triggered".to_string(),
            message: "This is a test notification from ServerBee.".to_string(),
            time: Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            cpu: "50.0%".to_string(),
            memory: "60.0%".to_string(),
        };
        Self::dispatch(db, config, &n, &ctx).await
    }

    #[doc(hidden)]
    pub fn allow_test_loopback_port(port: u16) -> TestLoopbackPortGuard {
        let mut ports = TEST_LOOPBACK_PORTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *ports.entry(port).or_insert(0) += 1;
        TestLoopbackPortGuard { port }
    }

    async fn dispatch(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        n: &notification::Model,
        ctx: &NotifyContext,
    ) -> Result<(), AppError> {
        let channel_config = Self::parse_config(&n.notify_type, &n.config_json)?;

        match channel_config {
            ChannelConfig::Webhook {
                url,
                method,
                headers,
                body_template,
            } => {
                let client = user_supplied_notification_http_client()?;
                let parsed_url = validate_notification_url(&url)?;
                let validated_headers = validate_webhook_headers(&headers)?;
                let template = body_template.as_deref().unwrap_or(DEFAULT_TEMPLATE);
                let body = ctx.render(template);

                let mut req = match method.to_ascii_uppercase().as_str() {
                    "GET" => client.get(parsed_url),
                    "PUT" => client.put(parsed_url),
                    _ => client.post(parsed_url),
                };

                let mut has_content_type = false;
                for (name, value) in validated_headers {
                    if name == reqwest::header::CONTENT_TYPE {
                        has_content_type = true;
                    }
                    req = req.header(name, value);
                }

                // If no content-type header, default to application/json
                if !has_content_type {
                    req = req.header("Content-Type", "application/json");
                }

                let resp = req.body(body).send().await.map_err(|e| {
                    if let Some(ssrf_msg) = find_ssrf_error(&e) {
                        return AppError::Validation(ssrf_msg);
                    }
                    AppError::BadGateway(format!("Webhook request failed: {}", e.without_url()))
                })?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    tracing::warn!(
                        notification_name = %n.name,
                        status = status.as_u16(),
                        body = %truncate_for_log(&text, 256),
                        "Webhook returned non-success status"
                    );
                    return Err(AppError::BadGateway(format!(
                        "Webhook returned HTTP {}",
                        status.as_u16()
                    )));
                }
            }
            ChannelConfig::Telegram { bot_token, chat_id } => {
                let client = first_party_notification_http_client()?;
                let text = render_telegram_html(ctx);
                let url = format!("https://api.telegram.org/bot{bot_token}/sendMessage");
                let resp = client
                    .post(&url)
                    .json(&serde_json::json!({
                        "chat_id": chat_id,
                        "text": text,
                        "parse_mode": "HTML",
                    }))
                    .send()
                    .await
                    .map_err(|e| {
                        AppError::BadGateway(format!(
                            "Telegram request failed: {}",
                            e.without_url()
                        ))
                    })?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    tracing::warn!(
                        notification_name = %n.name,
                        status = status.as_u16(),
                        body = %truncate_for_log(&text, 256),
                        "Telegram API returned non-success status"
                    );
                    return Err(AppError::BadGateway(format!(
                        "Telegram API returned HTTP {}",
                        status.as_u16()
                    )));
                }
            }
            ChannelConfig::Bark {
                server_url,
                device_key,
            } => {
                let client = user_supplied_notification_http_client()?;
                let validated_base = validate_notification_url(&server_url)?;
                let title = format!("[ServerBee] {} {}", ctx.server_name, ctx.event);
                let body = ctx.render("{{message}}\n时间: {{time}}");
                let url = format!(
                    "{}/{}/{}/{}",
                    validated_base.as_str().trim_end_matches('/'),
                    urlencoding(device_key.trim()),
                    urlencoding(&title),
                    urlencoding(&body),
                );
                let parsed_url = validate_notification_url(&url)?;
                let resp = client.get(parsed_url).send().await.map_err(|e| {
                    if let Some(ssrf_msg) = find_ssrf_error(&e) {
                        return AppError::Validation(ssrf_msg);
                    }
                    AppError::BadGateway(format!("Bark request failed: {}", e.without_url()))
                })?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    tracing::warn!(
                        notification_name = %n.name,
                        status = status.as_u16(),
                        body = %truncate_for_log(&text, 256),
                        "Bark returned non-success status"
                    );
                    return Err(AppError::BadGateway(format!(
                        "Bark returned HTTP {}",
                        status.as_u16()
                    )));
                }
            }
            ChannelConfig::Email { from, to } => {
                let client = first_party_notification_http_client()?;
                let api_key = config.resend.api_key.trim();
                if api_key.is_empty() {
                    return Err(AppError::Validation(
                        "Resend API key not configured (set SERVERBEE_RESEND__API_KEY)".to_string(),
                    ));
                }

                let subject = format!("[ServerBee] {} {}", ctx.server_name, ctx.event);
                let html_body = render_html(ctx);
                let text_body = ctx.render(EMAIL_TEXT_TEMPLATE);

                let body = serde_json::json!({
                    "from": from,
                    "to": to,
                    "subject": subject,
                    "html": html_body,
                    "text": text_body,
                });

                let resp = client
                    .post("https://api.resend.com/emails")
                    .bearer_auth(api_key)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|e| AppError::BadGateway(format!("Resend request failed: {e}")))?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let raw = resp.text().await.unwrap_or_default();
                    let message = serde_json::from_str::<serde_json::Value>(&raw)
                        .ok()
                        .and_then(|v| {
                            v.get("message")
                                .and_then(|m| m.as_str())
                                .map(|s| s.to_string())
                        })
                        .unwrap_or_else(|| raw.clone());
                    return Err(AppError::BadGateway(format!(
                        "Resend API error ({status}): {message}"
                    )));
                }
            }
            ChannelConfig::Apns {
                key_id,
                team_id,
                private_key,
                bundle_id,
                sandbox,
            } => {
                let title = format!("[ServerBee] {} {}", ctx.server_name, ctx.event);
                let body = ctx.render("{{message}}\nTime: {{time}}");

                let apns_config = crate::service::apns::ApnsConfig {
                    key_id: &key_id,
                    team_id: &team_id,
                    private_key: &private_key,
                    bundle_id: &bundle_id,
                    sandbox,
                };
                crate::service::apns::ApnsService::send_push(
                    db,
                    &apns_config,
                    &title,
                    &body,
                    Some(&ctx.server_id),
                    Some(&ctx.rule_id),
                )
                .await?;
            }
        }

        tracing::info!("Notification sent: {} ({})", n.name, n.notify_type);
        Ok(())
    }

    fn parse_config(notify_type: &str, config_json: &str) -> Result<ChannelConfig, AppError> {
        // Prepend the type tag so serde can deserialize the tagged enum
        let mut val: serde_json::Value = serde_json::from_str(config_json)
            .map_err(|e| AppError::Validation(format!("Invalid config JSON: {e}")))?;

        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "type".to_string(),
                serde_json::Value::String(notify_type.to_string()),
            );
        }

        let config: ChannelConfig = serde_json::from_value(val)
            .map_err(|e| AppError::Validation(format!("Invalid {notify_type} config: {e}")))?;

        match &config {
            ChannelConfig::Webhook {
                url,
                method,
                headers,
                ..
            } => {
                validate_notification_url(url)?;
                let upper = method.to_ascii_uppercase();
                if !matches!(upper.as_str(), "GET" | "POST" | "PUT") {
                    return Err(AppError::Validation(format!(
                        "Unsupported webhook HTTP method: '{method}'"
                    )));
                }
                validate_webhook_headers(headers)?;
            }
            ChannelConfig::Bark {
                server_url,
                device_key,
            } => {
                validate_notification_url(server_url)?;
                if device_key.trim().is_empty() {
                    return Err(AppError::Validation(
                        "Bark notification requires a non-empty 'device_key'".to_string(),
                    ));
                }
            }
            ChannelConfig::Email { from, to } => {
                if to.is_empty() {
                    return Err(AppError::Validation(
                        "Email notification requires at least one 'to' address".to_string(),
                    ));
                }
                if !is_plausible_email(from) {
                    return Err(AppError::Validation(format!(
                        "Invalid 'from' address: {from}"
                    )));
                }
                for addr in to {
                    if !is_plausible_email(addr) {
                        return Err(AppError::Validation(format!(
                            "Invalid 'to' address: {addr}"
                        )));
                    }
                }
            }
            ChannelConfig::Telegram { .. } | ChannelConfig::Apns { .. } => {}
        }

        Ok(config)
    }
}

fn urlencoding(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                String::from(b as char)
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── T3-1: Template substitution ──

    #[test]
    fn test_template_substitution_all_variables() {
        let ctx = NotifyContext {
            server_name: "web-01".to_string(),
            server_id: "srv-abc-123".to_string(),
            rule_name: "High CPU".to_string(),
            rule_id: "rule-abc-123".to_string(),
            event: "triggered".to_string(),
            message: "CPU exceeded 90%".to_string(),
            time: "2026-03-13 12:00:00 UTC".to_string(),
            cpu: "92.5%".to_string(),
            memory: "78.3%".to_string(),
        };

        let template = "Server: {{server_name}} ({{server_id}}), Rule: {{rule_name}}, Event: {{event}}, Msg: {{message}}, Time: {{time}}, CPU: {{cpu}}, Mem: {{memory}}";
        let rendered = ctx.render(template);

        assert_eq!(
            rendered,
            "Server: web-01 (srv-abc-123), Rule: High CPU, Event: triggered, Msg: CPU exceeded 90%, Time: 2026-03-13 12:00:00 UTC, CPU: 92.5%, Mem: 78.3%"
        );
    }

    #[test]
    fn test_template_substitution_no_placeholders() {
        let ctx = NotifyContext::default();
        let template = "Static text with no variables.";
        let rendered = ctx.render(template);
        assert_eq!(rendered, "Static text with no variables.");
    }

    #[test]
    fn test_template_substitution_empty_context() {
        let ctx = NotifyContext::default();
        let rendered = ctx.render("Name: {{server_name}}, ID: {{server_id}}");
        assert_eq!(rendered, "Name: , ID: ");
    }

    // ── T3-2: Webhook payload format (parse_config) ──

    #[test]
    fn test_parse_config_webhook() {
        let config_json = r#"{"url": "https://example.com/hook", "method": "POST"}"#;
        let config =
            NotificationService::parse_config("webhook", config_json).expect("should parse");

        match config {
            ChannelConfig::Webhook { url, method, .. } => {
                assert_eq!(url, "https://example.com/hook");
                assert_eq!(method, "POST");
            }
            _ => panic!("expected Webhook variant"),
        }
    }

    #[test]
    fn test_parse_config_webhook_with_body_template() {
        let config_json = r#"{
            "url": "https://hooks.slack.com/services/xxx",
            "body_template": "{\"text\": \"{{server_name}} {{event}}\"}"
        }"#;
        let config =
            NotificationService::parse_config("webhook", config_json).expect("should parse");

        match config {
            ChannelConfig::Webhook {
                body_template, url, ..
            } => {
                assert_eq!(url, "https://hooks.slack.com/services/xxx");
                assert!(body_template.is_some());
                assert!(body_template.unwrap().contains("{{server_name}}"));
            }
            _ => panic!("expected Webhook variant"),
        }
    }

    #[test]
    fn test_parse_config_bark() {
        let config_json = r#"{"server_url": "https://bark.example.com", "device_key": "mykey"}"#;
        let config = NotificationService::parse_config("bark", config_json).expect("should parse");

        match config {
            ChannelConfig::Bark {
                server_url,
                device_key,
            } => {
                assert_eq!(server_url, "https://bark.example.com");
                assert_eq!(device_key, "mykey");
            }
            _ => panic!("expected Bark variant"),
        }
    }

    #[test]
    fn test_parse_config_email_new_schema() {
        let config_json = r#"{"from":"alerts@example.com","to":["a@x.com","b@y.com"]}"#;
        let config = NotificationService::parse_config("email", config_json).expect("should parse");

        match config {
            ChannelConfig::Email { from, to } => {
                assert_eq!(from, "alerts@example.com");
                assert_eq!(to, vec!["a@x.com".to_string(), "b@y.com".to_string()]);
            }
            _ => panic!("expected Email variant"),
        }
    }

    #[test]
    fn test_parse_config_email_missing_to_rejected() {
        let config_json = r#"{"from":"a@b.com"}"#;
        let result = NotificationService::parse_config("email", config_json);
        assert!(result.is_err(), "missing to should be rejected");
    }

    #[test]
    fn test_parse_config_apns() {
        let config_json = r#"{
            "key_id": "ABC123DEFG",
            "team_id": "TEAM999888",
            "private_key": "-----BEGIN PRIVATE KEY-----\nfake\n-----END PRIVATE KEY-----",
            "bundle_id": "com.example.serverbee",
            "sandbox": true
        }"#;
        let config = NotificationService::parse_config("apns", config_json).expect("should parse");

        match config {
            ChannelConfig::Apns {
                key_id,
                team_id,
                bundle_id,
                sandbox,
                ..
            } => {
                assert_eq!(key_id, "ABC123DEFG");
                assert_eq!(team_id, "TEAM999888");
                assert_eq!(bundle_id, "com.example.serverbee");
                assert!(sandbox);
            }
            _ => panic!("expected Apns variant"),
        }
    }

    #[test]
    fn test_parse_config_invalid_json() {
        let result = NotificationService::parse_config("webhook", "not json");
        assert!(result.is_err(), "invalid JSON should return error");
    }

    #[test]
    fn test_parse_config_missing_required_fields() {
        // Webhook requires `url`
        let result = NotificationService::parse_config("webhook", r#"{"method": "GET"}"#);
        assert!(
            result.is_err(),
            "missing required field should return error"
        );
    }

    #[test]
    fn test_render_html_triggered_color() {
        let ctx = NotifyContext {
            server_name: "web-01".to_string(),
            event: "triggered".to_string(),
            ..Default::default()
        };
        let html = render_html(&ctx);
        assert!(
            html.contains("#ea580c"),
            "triggered header should use orange-600 (#ea580c)"
        );
    }

    #[test]
    fn test_render_html_resolved_color() {
        let ctx = NotifyContext {
            event: "resolved".to_string(),
            ..Default::default()
        };
        let html = render_html(&ctx);
        assert!(
            html.contains("#16a34a"),
            "resolved header should use green-600 (#16a34a)"
        );
    }

    #[test]
    fn test_render_html_neutral_color_for_other_events() {
        let ctx = NotifyContext {
            event: "ip_changed".to_string(),
            ..Default::default()
        };
        let html = render_html(&ctx);
        assert!(html.contains("#6b7280"));
    }

    #[test]
    fn test_render_html_escapes_user_input() {
        let ctx = NotifyContext {
            server_name: "<script>alert(1)</script>".to_string(),
            event: "triggered".to_string(),
            ..Default::default()
        };
        let html = render_html(&ctx);
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "raw script tag must not appear in output"
        );
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn test_email_text_template_is_english() {
        let ctx = NotifyContext {
            server_name: "web-01".to_string(),
            event: "triggered".to_string(),
            message: "boom".to_string(),
            time: "2026-04-16 12:00:00 UTC".to_string(),
            ..Default::default()
        };
        let rendered = ctx.render(EMAIL_TEXT_TEMPLATE);
        assert!(
            rendered.contains("Time:"),
            "english text template should say Time:"
        );
        assert!(
            !rendered.contains("时间"),
            "english text template must not contain Chinese"
        );
    }

    #[test]
    fn test_parse_config_email_invalid_to_entry_rejected() {
        let cj = r#"{"from":"a@x.com","to":["ok@x.com","bogus"]}"#;
        let result = NotificationService::parse_config("email", cj);
        assert!(matches!(result, Err(AppError::Validation(_))));
    }

    // ── Notification CRUD (DB-backed) ──

    fn email_config_value() -> serde_json::Value {
        serde_json::json!({ "from": "alerts@example.com", "to": ["ops@example.com"] })
    }

    // create() should persist a valid notification and echo the input fields back.
    #[tokio::test]
    async fn test_create_persists_notification() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let created = NotificationService::create(
            &db,
            CreateNotification {
                name: "Ops Email".to_string(),
                notify_type: "email".to_string(),
                config_json: email_config_value(),
                enabled: true,
            },
        )
        .await
        .expect("create should succeed");

        assert_eq!(created.name, "Ops Email");
        assert_eq!(created.notify_type, "email");
        assert!(created.enabled);
        // The row is queryable by its generated id.
        let fetched = NotificationService::get(&db, &created.id).await.unwrap();
        assert_eq!(fetched.id, created.id);
    }

    // create() must reject input whose config fails validation (empty 'to').
    #[tokio::test]
    async fn test_create_rejects_invalid_config() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let result = NotificationService::create(
            &db,
            CreateNotification {
                name: "bad".to_string(),
                notify_type: "email".to_string(),
                config_json: serde_json::json!({ "from": "a@b.com", "to": [] }),
                enabled: true,
            },
        )
        .await;
        assert!(matches!(result, Err(AppError::Validation(_))));
        // Nothing was persisted on the validation failure path.
        assert!(NotificationService::list(&db).await.unwrap().is_empty());
    }

    // list() should return every created notification.
    #[tokio::test]
    async fn test_list_returns_all_notifications() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        assert!(NotificationService::list(&db).await.unwrap().is_empty());

        for i in 0..3 {
            NotificationService::create(
                &db,
                CreateNotification {
                    name: format!("ch-{i}"),
                    notify_type: "email".to_string(),
                    config_json: email_config_value(),
                    enabled: true,
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(NotificationService::list(&db).await.unwrap().len(), 3);
    }

    // get() should return NotFound for an unknown id.
    #[tokio::test]
    async fn test_get_missing_returns_not_found() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let result = NotificationService::get(&db, "does-not-exist").await;
        match result {
            Err(AppError::NotFound(msg)) => assert!(msg.contains("does-not-exist")),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    // update() should accept a new type+config pair that validates together.
    #[tokio::test]
    async fn test_update_changes_type_and_config() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let created = NotificationService::create(
            &db,
            CreateNotification {
                name: "ch".to_string(),
                notify_type: "email".to_string(),
                config_json: email_config_value(),
                enabled: true,
            },
        )
        .await
        .unwrap();

        let updated = NotificationService::update(
            &db,
            &created.id,
            UpdateNotification {
                name: None,
                notify_type: Some("telegram".to_string()),
                config_json: Some(serde_json::json!({ "bot_token": "1:abc", "chat_id": "42" })),
                enabled: None,
            },
        )
        .await
        .expect("update should succeed");

        assert_eq!(updated.notify_type, "telegram");
        assert!(updated.config_json.contains("1:abc"));
    }

    // update() must reject changing notify_type to one incompatible with the kept config.
    #[tokio::test]
    async fn test_update_type_change_without_config_rejected() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let created = NotificationService::create(
            &db,
            CreateNotification {
                name: "ch".to_string(),
                notify_type: "email".to_string(),
                config_json: email_config_value(),
                enabled: true,
            },
        )
        .await
        .unwrap();

        // Switching to telegram while keeping the email config must fail validation.
        let result = NotificationService::update(
            &db,
            &created.id,
            UpdateNotification {
                name: None,
                notify_type: Some("telegram".to_string()),
                config_json: None,
                enabled: None,
            },
        )
        .await;
        assert!(result.is_err(), "incompatible type change must be rejected");
        // The stored row remains the original email type.
        assert_eq!(
            NotificationService::get(&db, &created.id)
                .await
                .unwrap()
                .notify_type,
            "email"
        );
    }

    // delete() should remove the row and return Ok.
    #[tokio::test]
    async fn test_delete_existing_notification() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let created = NotificationService::create(
            &db,
            CreateNotification {
                name: "ch".to_string(),
                notify_type: "email".to_string(),
                config_json: email_config_value(),
                enabled: true,
            },
        )
        .await
        .unwrap();

        NotificationService::delete(&db, &created.id)
            .await
            .expect("delete should succeed");
        assert!(NotificationService::get(&db, &created.id).await.is_err());
    }

    // delete() on a non-existent id should return NotFound (rows_affected == 0).
    #[tokio::test]
    async fn test_delete_missing_returns_not_found() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let result = NotificationService::delete(&db, "nope").await;
        match result {
            Err(AppError::NotFound(msg)) => assert!(msg.contains("nope")),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    // ── Notification Group CRUD (DB-backed) ──

    // create_group() should persist the ids as a JSON array and be retrievable.
    #[tokio::test]
    async fn test_create_and_get_group() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let group = NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "Critical".to_string(),
                notification_ids: vec!["a".to_string(), "b".to_string()],
            },
        )
        .await
        .expect("create_group should succeed");

        assert_eq!(group.name, "Critical");
        let parsed: Vec<String> = serde_json::from_str(&group.notification_ids_json).unwrap();
        assert_eq!(parsed, vec!["a".to_string(), "b".to_string()]);

        let fetched = NotificationService::get_group(&db, &group.id)
            .await
            .unwrap();
        assert_eq!(fetched.id, group.id);
    }

    // list_groups() should return every created group.
    #[tokio::test]
    async fn test_list_groups_returns_all() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        assert!(
            NotificationService::list_groups(&db)
                .await
                .unwrap()
                .is_empty()
        );

        NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "g1".to_string(),
                notification_ids: vec![],
            },
        )
        .await
        .unwrap();
        NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "g2".to_string(),
                notification_ids: vec![],
            },
        )
        .await
        .unwrap();

        assert_eq!(
            NotificationService::list_groups(&db).await.unwrap().len(),
            2
        );
    }

    // get_group() should return NotFound for an unknown id.
    #[tokio::test]
    async fn test_get_group_missing_returns_not_found() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let result = NotificationService::get_group(&db, "ghost").await;
        match result {
            Err(AppError::NotFound(msg)) => assert!(msg.contains("ghost")),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    // update_group() should rename and replace the id list.
    #[tokio::test]
    async fn test_update_group_name_and_ids() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let group = NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "orig".to_string(),
                notification_ids: vec!["x".to_string()],
            },
        )
        .await
        .unwrap();

        let updated = NotificationService::update_group(
            &db,
            &group.id,
            UpdateNotificationGroup {
                name: Some("renamed".to_string()),
                notification_ids: Some(vec!["y".to_string(), "z".to_string()]),
            },
        )
        .await
        .expect("update_group should succeed");

        assert_eq!(updated.name, "renamed");
        let parsed: Vec<String> = serde_json::from_str(&updated.notification_ids_json).unwrap();
        assert_eq!(parsed, vec!["y".to_string(), "z".to_string()]);
    }

    // update_group() should error NotFound when the group id is unknown.
    #[tokio::test]
    async fn test_update_group_missing_returns_not_found() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let result = NotificationService::update_group(
            &db,
            "missing",
            UpdateNotificationGroup {
                name: Some("x".to_string()),
                notification_ids: None,
            },
        )
        .await;
        assert!(matches!(result, Err(AppError::NotFound(_))));
    }

    // delete_group() should remove an existing group.
    #[tokio::test]
    async fn test_delete_group_existing() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let group = NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "g".to_string(),
                notification_ids: vec![],
            },
        )
        .await
        .unwrap();

        NotificationService::delete_group(&db, &group.id)
            .await
            .expect("delete_group should succeed");
        assert!(
            NotificationService::get_group(&db, &group.id)
                .await
                .is_err()
        );
    }

    // delete_group() on a missing id should return NotFound.
    #[tokio::test]
    async fn test_delete_group_missing_returns_not_found() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let result = NotificationService::delete_group(&db, "nope").await;
        match result {
            Err(AppError::NotFound(msg)) => assert!(msg.contains("nope")),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    // ── Dispatch routing (no-network branches) ──

    // dispatch() for APNs returns Ok early when no device tokens are registered,
    // exercising the Apns arm without any real APNs/network call.
    #[tokio::test]
    async fn test_dispatch_apns_no_devices_is_ok() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();

        let n = notification::Model {
            id: "apns-1".to_string(),
            name: "apns".to_string(),
            notify_type: "apns".to_string(),
            config_json: r#"{"key_id":"K","team_id":"T","private_key":"-----BEGIN PRIVATE KEY-----\nfake\n-----END PRIVATE KEY-----","bundle_id":"com.example.app","sandbox":true}"#.to_string(),
            created_at: chrono::Utc::now(),
            enabled: true,
        };
        let ctx = NotifyContext {
            server_name: "web-01".to_string(),
            server_id: "srv-1".to_string(),
            rule_id: "rule-1".to_string(),
            event: "triggered".to_string(),
            ..Default::default()
        };

        // With an empty device_token table, send_push short-circuits to Ok(()).
        NotificationService::dispatch(&db, &cfg, &n, &ctx)
            .await
            .expect("apns dispatch with no devices should be Ok");
    }

    // send_group() returns Ok for an empty / non-existent member list (no dispatch attempted).
    #[tokio::test]
    async fn test_send_group_with_empty_members() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();
        let group = NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "empty".to_string(),
                notification_ids: vec![],
            },
        )
        .await
        .unwrap();

        let ctx = NotifyContext::default();
        NotificationService::send_group(&db, &cfg, &group.id, &ctx)
            .await
            .expect("send_group over no members should be Ok");
    }

    // send_group() skips disabled channels: a disabled member is never dispatched, so Ok.
    #[tokio::test]
    async fn test_send_group_skips_disabled_member() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();

        // A disabled email channel would otherwise fail (no Resend key);
        // because it is disabled, send_group skips it and returns Ok.
        let disabled = NotificationService::create(
            &db,
            CreateNotification {
                name: "disabled-email".to_string(),
                notify_type: "email".to_string(),
                config_json: email_config_value(),
                enabled: false,
            },
        )
        .await
        .unwrap();

        let group = NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "grp".to_string(),
                notification_ids: vec![disabled.id.clone()],
            },
        )
        .await
        .unwrap();

        let ctx = NotifyContext::default();
        NotificationService::send_group(&db, &cfg, &group.id, &ctx)
            .await
            .expect("disabled member should be skipped");
    }

    // send_group() swallows per-channel dispatch errors and still returns Ok overall.
    #[tokio::test]
    async fn test_send_group_swallows_dispatch_errors() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default(); // empty Resend key → email dispatch errors

        // Enabled email channel; dispatch will fail (missing API key) but is logged, not propagated.
        let enabled = NotificationService::create(
            &db,
            CreateNotification {
                name: "enabled-email".to_string(),
                notify_type: "email".to_string(),
                config_json: email_config_value(),
                enabled: true,
            },
        )
        .await
        .unwrap();

        let group = NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "grp".to_string(),
                notification_ids: vec![enabled.id.clone()],
            },
        )
        .await
        .unwrap();

        let ctx = NotifyContext::default();
        // The internal dispatch error is logged; send_group still resolves to Ok.
        NotificationService::send_group(&db, &cfg, &group.id, &ctx)
            .await
            .expect("send_group should swallow per-channel errors");
    }

    // send_group() returns NotFound when the group itself is missing.
    #[tokio::test]
    async fn test_send_group_missing_group_not_found() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();
        let ctx = NotifyContext::default();
        let result = NotificationService::send_group(&db, &cfg, "no-group", &ctx).await;
        assert!(matches!(result, Err(AppError::NotFound(_))));
    }

    // ── parse_config: per-type missing-field error arms ──

    // Webhook config with custom headers should parse and preserve them, and `method`
    // defaults are kept untouched.
    #[test]
    fn test_parse_config_webhook_with_headers() {
        let cj =
            r#"{"url":"https://x.test","headers":{"X-Token":"abc","Content-Type":"text/plain"}}"#;
        let config = NotificationService::parse_config("webhook", cj).expect("should parse");
        match config {
            ChannelConfig::Webhook { headers, .. } => {
                assert_eq!(headers.get("X-Token").map(String::as_str), Some("abc"));
                assert_eq!(
                    headers.get("Content-Type").map(String::as_str),
                    Some("text/plain")
                );
            }
            _ => panic!("expected Webhook variant"),
        }
    }

    // Telegram config missing `chat_id` must fail validation (missing required field).
    #[test]
    fn test_parse_config_telegram_missing_field_rejected() {
        let result = NotificationService::parse_config("telegram", r#"{"bot_token":"123:ABC"}"#);
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "telegram without chat_id must be rejected"
        );
    }

    // Bark config missing `device_key` must fail validation.
    #[test]
    fn test_parse_config_bark_missing_field_rejected() {
        let result =
            NotificationService::parse_config("bark", r#"{"server_url":"https://bark.test"}"#);
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "bark without device_key must be rejected"
        );
    }

    // Apns config missing `private_key` must fail validation.
    #[test]
    fn test_parse_config_apns_missing_field_rejected() {
        let cj = r#"{"key_id":"K","team_id":"T","bundle_id":"com.example.app"}"#;
        let result = NotificationService::parse_config("apns", cj);
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "apns without private_key must be rejected"
        );
    }

    // When config JSON is valid but NOT an object (e.g. an array), the type tag cannot be
    // injected, so deserialization into the tagged enum still fails with Validation.
    #[test]
    fn test_parse_config_non_object_json_rejected() {
        let result = NotificationService::parse_config("webhook", r#"["not","an","object"]"#);
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "non-object JSON must be rejected"
        );
    }

    // ── is_plausible_email: extra boundary branches ──

    // ── render_html: full-field rendering ──

    // render_html() should emit a row for every non-empty field including Rule and Message.
    #[test]
    fn test_render_html_renders_all_rows() {
        let ctx = NotifyContext {
            server_name: "web-01".to_string(),
            rule_name: "High CPU".to_string(),
            event: "triggered".to_string(),
            message: "boom".to_string(),
            time: "2026-04-16 12:00:00 UTC".to_string(),
            cpu: "92%".to_string(),
            memory: "70%".to_string(),
            ..Default::default()
        };
        let html = render_html(&ctx);
        // Each populated field renders its label cell.
        for label in [
            "Server", "Rule", "Event", "Time", "CPU", "Memory", "Message",
        ] {
            assert!(html.contains(label), "html should contain {label} row");
        }
        // The footer attribution is always present.
        assert!(html.contains("Sent by ServerBee"));
    }

    // ── send_group: member-resolution branches (no network) ──

    // send_group() tolerates a corrupt notification_ids_json (unwrap_or_default -> empty vec)
    // and returns Ok without iterating any members.
    #[tokio::test]
    async fn test_send_group_corrupt_ids_json_is_ok() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();

        // Insert a group row directly with malformed ids JSON to exercise unwrap_or_default().
        let model = notification_group::ActiveModel {
            id: Set("corrupt-grp".to_string()),
            name: Set("corrupt".to_string()),
            notification_ids_json: Set("{not valid json".to_string()),
            created_at: Set(Utc::now()),
        };
        model.insert(&db).await.unwrap();

        let ctx = NotifyContext::default();
        NotificationService::send_group(&db, &cfg, "corrupt-grp", &ctx)
            .await
            .expect("corrupt ids json should degrade to empty member list");
    }

    // ── update_group: id replacement with empty list ──

    // update_group() can replace the membership with an empty list (clears the group).
    #[tokio::test]
    async fn test_update_group_to_empty_membership() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let group = NotificationService::create_group(
            &db,
            CreateNotificationGroup {
                name: "g".to_string(),
                notification_ids: vec!["a".to_string(), "b".to_string()],
            },
        )
        .await
        .unwrap();

        let updated = NotificationService::update_group(
            &db,
            &group.id,
            UpdateNotificationGroup {
                name: None,
                notification_ids: Some(vec![]),
            },
        )
        .await
        .expect("update_group should succeed");
        let parsed: Vec<String> = serde_json::from_str(&updated.notification_ids_json).unwrap();
        assert!(parsed.is_empty(), "membership should now be empty");
    }

    // ── RS3-BUG-002: SSRF, redirect blocking, header validation, error sanitization ──

    #[test]
    fn test_parse_config_webhook_blocks_ssrf_urls() {
        let blocked_urls = [
            "http://127.0.0.1/hook",
            "http://127.0.0.1:8080/hook",
            "http://localhost:8080/hook",
            "http://[::1]:8080/hook",
            "http://[::ffff:127.0.0.1]/hook",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
            "http://0.0.0.0/hook",
            "file:///etc/passwd",
            "gopher://example.com/",
            "https://user:pass@example.com/hook",
        ];
        for url in blocked_urls {
            let cj = serde_json::json!({ "url": url }).to_string();
            let err = NotificationService::parse_config("webhook", &cj)
                .expect_err(&format!("webhook URL {url} must be rejected"));
            assert!(
                matches!(err, AppError::Validation(_)),
                "expected Validation error for {url}, got {err:?}"
            );
        }
    }

    #[test]
    fn test_parse_config_bark_blocks_ssrf_urls_and_empty_device_key() {
        for url in [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://169.254.169.254",
            "file:///etc/passwd",
        ] {
            let cj = serde_json::json!({ "server_url": url, "device_key": "abc" }).to_string();
            let err = NotificationService::parse_config("bark", &cj)
                .expect_err(&format!("bark server_url {url} must be rejected"));
            assert!(matches!(err, AppError::Validation(_)));
        }

        let empty_key =
            serde_json::json!({ "server_url": "https://bark.example.com", "device_key": "   " })
                .to_string();
        assert!(matches!(
            NotificationService::parse_config("bark", &empty_key),
            Err(AppError::Validation(_))
        ));
    }

    #[test]
    fn test_parse_config_webhook_rejects_forbidden_and_malformed_headers() {
        for forbidden in [
            "Host",
            "host",
            "Transfer-Encoding",
            "Content-Length",
            "Connection",
            "Proxy-Authorization",
            "Upgrade",
        ] {
            let cj = serde_json::json!({
                "url": "https://example.com/hook",
                "headers": { forbidden: "evil" }
            })
            .to_string();
            assert!(
                matches!(
                    NotificationService::parse_config("webhook", &cj),
                    Err(AppError::Validation(_))
                ),
                "forbidden header {forbidden} must be rejected"
            );
        }

        // CRLF in header value must be rejected.
        let crlf = serde_json::json!({
            "url": "https://example.com/hook",
            "headers": { "X-Test": "ok\r\nX-Injected: bad" }
        })
        .to_string();
        assert!(matches!(
            NotificationService::parse_config("webhook", &crlf),
            Err(AppError::Validation(_))
        ));
    }

    async fn spawn_raw_http_once(raw_response: &'static [u8]) -> (u16, TestLoopbackPortGuard) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let guard = NotificationService::allow_test_loopback_port(port);
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(raw_response).await;
            }
        });
        (port, guard)
    }

    #[tokio::test]
    async fn test_dispatch_webhook_does_not_follow_redirects_or_reflect_body() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();

        // 1. 302 redirect to metadata endpoint must NOT be followed and must fail with HTTP 302.
        let (redir_port, _redir_guard) = spawn_raw_http_once(
            b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 18\r\nConnection: close\r\n\r\nREDIRECT_SECRET_99",
        )
        .await;
        let n_redir = notification::Model {
            id: "wh-redir".to_string(),
            name: "wh-redir".to_string(),
            notify_type: "webhook".to_string(),
            config_json: format!(r#"{{"url":"http://127.0.0.1:{redir_port}/hook"}}"#),
            created_at: Utc::now(),
            enabled: true,
        };
        let err = NotificationService::dispatch(&db, &cfg, &n_redir, &NotifyContext::default())
            .await
            .expect_err("redirect must not be followed");
        let msg = err.to_string();
        assert!(msg.contains("302"), "expected status 302 in error: {msg}");
        assert!(
            !msg.contains("REDIRECT_SECRET_99"),
            "error must not reflect upstream body: {msg}"
        );

        // 2. Non-2xx error body must NOT be reflected to caller.
        let (err_port, _err_guard) = spawn_raw_http_once(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 24\r\nConnection: close\r\n\r\nSENSITIVE_INTERNAL_TOKEN",
        )
        .await;
        let n_err = notification::Model {
            id: "wh-err".to_string(),
            name: "wh-err".to_string(),
            notify_type: "webhook".to_string(),
            config_json: format!(r#"{{"url":"http://127.0.0.1:{err_port}/hook"}}"#),
            created_at: Utc::now(),
            enabled: true,
        };
        let err = NotificationService::dispatch(&db, &cfg, &n_err, &NotifyContext::default())
            .await
            .expect_err("500 must return error");
        let msg = err.to_string();
        assert!(msg.contains("500"), "expected status 500 in error: {msg}");
        assert!(
            !msg.contains("SENSITIVE_INTERNAL_TOKEN"),
            "webhook error must not reflect upstream response body: {msg}"
        );
    }

    #[tokio::test]
    async fn test_dispatch_bark_does_not_reflect_upstream_body() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();

        let (err_port, _err_guard) = spawn_raw_http_once(
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 20\r\nConnection: close\r\n\r\nBARK_INTERNAL_SECRET",
        )
        .await;
        let n_bark = notification::Model {
            id: "bark-err".to_string(),
            name: "bark-err".to_string(),
            notify_type: "bark".to_string(),
            config_json: format!(
                r#"{{"server_url":"http://127.0.0.1:{err_port}","device_key":"devkey"}}"#
            ),
            created_at: Utc::now(),
            enabled: true,
        };
        let err = NotificationService::dispatch(&db, &cfg, &n_bark, &NotifyContext::default())
            .await
            .expect_err("502 must return error");
        let msg = err.to_string();
        assert!(msg.contains("502"), "expected status 502 in error: {msg}");
        assert!(
            !msg.contains("BARK_INTERNAL_SECRET"),
            "bark error must not reflect upstream response body: {msg}"
        );
    }

    #[tokio::test]
    async fn test_dispatch_blocks_unregistered_loopback_webhook() {
        let (db, _tmp) = crate::test_utils::setup_test_db().await;
        let cfg = crate::config::AppConfig::default();
        let n = notification::Model {
            id: "wh-ssrf".to_string(),
            name: "wh-ssrf".to_string(),
            notify_type: "webhook".to_string(),
            config_json: r#"{"url":"http://127.0.0.1:9/hook"}"#.to_string(),
            created_at: Utc::now(),
            enabled: true,
        };
        let err = NotificationService::dispatch(&db, &cfg, &n, &NotifyContext::default())
            .await
            .expect_err("unregistered loopback webhook must be blocked");
        assert!(matches!(err, AppError::Validation(_)));
    }

    // ── RS3-BUG-003: Telegram HTML escaping ──

    #[test]
    fn test_render_telegram_html_escapes_special_characters() {
        let ctx = NotifyContext {
            server_name: "prod-<eu>&1".to_string(),
            event: "triggered".to_string(),
            message: "CPU > 90% && load < 5 <script>".to_string(),
            time: "2026-06-01 00:00:00 UTC".to_string(),
            ..Default::default()
        };
        let escaped = render_telegram_html(&ctx);
        assert!(
            !escaped.contains('<') && !escaped.contains('>'),
            "Telegram HTML payload must not contain unescaped angle brackets: {escaped}"
        );
        assert!(escaped.contains("prod-&lt;eu&gt;&amp;1"));
        assert!(escaped.contains("CPU &gt; 90% &amp;&amp; load &lt; 5 &lt;script&gt;"));
    }

    #[test]
    fn test_validate_notification_url_blocks_localhost_trailing_dot_and_subdomains() {
        let blocked_urls = [
            "http://localhost./hook",
            "http://localhost../hook",
            "http://LOCALHOST./hook",
            "http://sub.localhost/hook",
            "http://a.b.localhost./hook",
            "http://FOO.LOCALHOST:8080/hook",
            "http://127.0.0.1./hook",
            "http://./hook",
        ];
        for url in blocked_urls {
            assert!(
                matches!(validate_notification_url(url), Err(AppError::Validation(_))),
                "URL {url} must be rejected at save time"
            );

            let webhook_json = serde_json::json!({ "url": url }).to_string();
            assert!(
                matches!(
                    NotificationService::parse_config("webhook", &webhook_json),
                    Err(AppError::Validation(_))
                ),
                "webhook config for {url} must be rejected"
            );

            let bark_json =
                serde_json::json!({ "server_url": url, "device_key": "devkey" }).to_string();
            assert!(
                matches!(
                    NotificationService::parse_config("bark", &bark_json),
                    Err(AppError::Validation(_))
                ),
                "bark config for {url} must be rejected"
            );
        }

        // Non-localhost domains merely containing "localhost" must still be allowed.
        assert!(validate_notification_url("https://mylocalhost.example.com/hook").is_ok());
        assert!(validate_notification_url("https://notlocalhost/hook").is_ok());
    }

    #[tokio::test]
    async fn test_notification_http_clients_split_ssrf_resolver() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let user_client =
            user_supplied_notification_http_client().expect("user-supplied HTTP client builds");
        let first_party_client =
            first_party_notification_http_client().expect("first-party HTTP client builds");
        assert!(
            !std::ptr::eq(user_client, first_party_client),
            "user-supplied and first-party notification clients must be distinct instances"
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });

        let localhost_url = format!("http://localhost:{port}/ping");

        // User-supplied client resolves `localhost` through SsrfNotificationDnsResolver and blocks it.
        let user_err = user_client
            .get(&localhost_url)
            .send()
            .await
            .expect_err("user-supplied client must reject localhost via SSRF DNS resolver");
        assert!(
            find_ssrf_error(&user_err).is_some(),
            "expected SSRF guard error from user-supplied client, got: {user_err}"
        );

        // First-party client uses the default resolver so localhost (e.g. local proxy) is not SSRF-blocked.
        if let Err(err) = first_party_client.get(&localhost_url).send().await {
            assert!(
                find_ssrf_error(&err).is_none(),
                "first-party client must not invoke SsrfNotificationDnsResolver: {err}"
            );
        }

        server.abort();
    }
}
