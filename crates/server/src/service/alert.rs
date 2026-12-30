use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use dashmap::DashMap;
use sea_orm::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::entity::{alert_rule, alert_state, network_probe_record, record, server};
use crate::error::AppError;
use crate::service::agent_manager::AgentManager;
use crate::service::maintenance::MaintenanceService;
use crate::service::notification::{NotificationService, NotifyContext};
use crate::service::record::RecordService;
use crate::service::rollup;

/// Rule types that are event-driven (not evaluated on a polling interval).
const EVENT_DRIVEN_RULE_TYPES: &[&str] = &[
    "ip_changed",
    "ssh_brute_force_detected",
    "ssh_new_ip_login",
    "port_scan_detected",
    "capability_grant_detected",
];

/// Security-typed alert rules. They must not be mixed with non-security items
/// (AND semantics across different event types is meaningless) and at most one
/// security item is allowed per rule.
pub const SECURITY_RULE_TYPES: &[&str] = &[
    "ssh_brute_force_detected",
    "ssh_new_ip_login",
    "port_scan_detected",
];

/// Cover-type discriminants shared across alert_rule and block_list.
pub const COVER_TYPE_ALL: &str = "all";
pub const COVER_TYPE_INCLUDE: &str = "include";
pub const COVER_TYPE_EXCLUDE: &str = "exclude";
/// All accepted `cover_type` values for alert_rule and block_list inputs.
pub const VALID_COVER_TYPES: &[&str] = &[COVER_TYPE_ALL, COVER_TYPE_INCLUDE, COVER_TYPE_EXCLUDE];

/// `origin` discriminants for block_list rows.
pub const ORIGIN_MANUAL: &str = "manual";
pub const ORIGIN_AUTO: &str = "auto";

/// Security rule types whose payload carries a `source_ip` and may attach a
/// `block_source_ip` action.
pub const SOURCE_IP_RULE_TYPES: &[&str] = &["ssh_brute_force_detected", "port_scan_detected"];

// ── Alert Rule Types ──

#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AlertRuleItem {
    pub rule_type: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub duration: Option<u32>,
    #[serde(default)]
    pub cycle_interval: Option<String>,
    #[serde(default)]
    pub cycle_limit: Option<i64>,
    /// Parameters for security-typed rules (`ssh_brute_force_detected`,
    /// `ssh_new_ip_login`, `port_scan_detected`). Ignored for metric rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<SecurityRuleParams>,
}

/// Side-effect action attached to an alert rule. Currently only
/// `block_source_ip` is supported, which is restricted to security rules whose
/// payload carries a `source_ip` (`ssh_brute_force_detected` /
/// `port_scan_detected`).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AlertRuleAction {
    /// Auto-block the `source_ip` from the triggering security event.
    /// Only valid on `ssh_brute_force_detected` / `port_scan_detected` rules.
    BlockSourceIp {
        #[serde(default = "default_action_cover_type")]
        cover_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server_ids_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
    },
}

fn default_action_cover_type() -> String {
    COVER_TYPE_ALL.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SecurityRuleParams {
    /// Minimum failed attempts to fire (`ssh_brute_force_detected`).
    #[serde(default)]
    pub min_failed_count: Option<u32>,
    /// Minimum distinct ports scanned to fire (`port_scan_detected`).
    #[serde(default)]
    pub min_distinct_ports: Option<u32>,
    /// Usernames excluded from `ssh_new_ip_login`.
    #[serde(default)]
    pub exclude_users: Vec<String>,
    /// CIDRs excluded from `ssh_new_ip_login`.
    #[serde(default)]
    pub exclude_cidrs: Vec<String>,
    /// Notification dedupe window per (rule, server, source_ip).
    #[serde(default = "default_dedupe_secs")]
    pub dedupe_window_seconds: u32,
}

fn default_dedupe_secs() -> u32 {
    600
}

impl Default for SecurityRuleParams {
    fn default() -> Self {
        Self {
            min_failed_count: None,
            min_distinct_ports: None,
            exclude_users: Vec::new(),
            exclude_cidrs: Vec::new(),
            dedupe_window_seconds: default_dedupe_secs(),
        }
    }
}

/// Validate the shape of `AlertRuleItem`s for create/update paths.
///
/// Security rule types are restricted to one item per rule and may not be
/// mixed with other rule types because `check_server` uses AND semantics
/// across items (`crates/server/src/service/alert.rs`).
pub fn validate_alert_rule_items(items: &[AlertRuleItem]) -> Result<(), AppError> {
    let security_count = items
        .iter()
        .filter(|i| SECURITY_RULE_TYPES.contains(&i.rule_type.as_str()))
        .count();
    let non_security_count = items.len() - security_count;
    if security_count > 0 && non_security_count > 0 {
        return Err(AppError::BadRequest(
            "cannot mix security rule types with other items".to_string(),
        ));
    }
    if security_count > 1 {
        return Err(AppError::BadRequest(
            "only one security item per alert_rule is supported".to_string(),
        ));
    }
    Ok(())
}

/// Validate `AlertRuleAction`s. At most one action per rule. `block_source_ip`
/// is only allowed when every item in the rule is one of
/// `ssh_brute_force_detected` / `port_scan_detected` (i.e. payloads that carry
/// a `source_ip`).
pub fn validate_actions(
    rules: &[AlertRuleItem],
    actions: &[AlertRuleAction],
) -> Result<(), AppError> {
    if actions.is_empty() {
        return Ok(());
    }
    if actions.len() > 1 {
        return Err(AppError::Validation(
            "at most one action per alert_rule".to_string(),
        ));
    }
    for a in actions {
        match a {
            AlertRuleAction::BlockSourceIp { cover_type, .. } => {
                if !VALID_COVER_TYPES.contains(&cover_type.as_str()) {
                    return Err(AppError::Validation(format!(
                        "invalid cover_type '{cover_type}' on action"
                    )));
                }
                if rules.is_empty()
                    || !rules
                        .iter()
                        .all(|r| SOURCE_IP_RULE_TYPES.contains(&r.rule_type.as_str()))
                {
                    return Err(AppError::Validation(
                        "block_source_ip is only allowed on \
                         ssh_brute_force_detected / port_scan_detected rules"
                            .to_string(),
                    ));
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CreateAlertRule {
    pub name: String,
    pub rules: Vec<AlertRuleItem>,
    #[serde(default = "default_trigger_mode")]
    pub trigger_mode: String,
    pub notification_group_id: Option<String>,
    #[serde(default = "default_cover_type")]
    pub cover_type: String,
    pub server_ids: Option<Vec<String>>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<AlertRuleAction>,
}

fn default_trigger_mode() -> String {
    "always".to_string()
}

fn default_cover_type() -> String {
    COVER_TYPE_ALL.to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UpdateAlertRule {
    pub name: Option<String>,
    pub rules: Option<Vec<AlertRuleItem>>,
    pub trigger_mode: Option<String>,
    pub notification_group_id: Option<Option<String>>,
    pub cover_type: Option<String>,
    pub server_ids: Option<Option<Vec<String>>>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub actions: Option<Vec<AlertRuleAction>>,
}

#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AlertStateResponse {
    #[schema(required = false)]
    pub status: String,
    pub server_id: String,
    pub server_name: String,
    pub first_triggered_at: chrono::DateTime<chrono::Utc>,
    pub last_notified_at: chrono::DateTime<chrono::Utc>,
    pub count: i32,
    pub resolved: bool,
    pub resolved_at: Option<chrono::DateTime<chrono::Utc>>,
}

// ── Alert State (hot cache + DB persistence) ──

#[derive(Debug, Clone)]
pub struct TriggeredInfo {
    #[allow(dead_code)]
    pub first_triggered_at: chrono::DateTime<Utc>,
    pub last_notified_at: chrono::DateTime<Utc>,
    pub count: u32,
}

pub struct AlertStateManager {
    triggered: DashMap<(String, String, String), TriggeredInfo>,
    // Keep post-commit cache publication ordered with general-alert admission.
    pub(super) admission_lock: tokio::sync::Mutex<()>,
}

impl Default for AlertStateManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AlertStateManager {
    /// Create an empty `AlertStateManager` with no pre-loaded state.
    pub fn new() -> Self {
        Self {
            triggered: DashMap::new(),
            admission_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub async fn load_from_db(db: &DatabaseConnection) -> Result<Self, AppError> {
        let states = alert_state::Entity::find()
            .filter(alert_state::Column::Resolved.eq(false))
            .all(db)
            .await?;

        let triggered = DashMap::new();
        for s in states {
            triggered.insert(
                (s.rule_id, s.server_id, s.event_key),
                TriggeredInfo {
                    first_triggered_at: s.first_triggered_at,
                    last_notified_at: s.last_notified_at,
                    count: s.count as u32,
                },
            );
        }

        Ok(Self {
            triggered,
            admission_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn is_triggered(&self, rule_id: &str, server_id: &str, event_key: &str) -> bool {
        self.triggered.contains_key(&(
            rule_id.to_string(),
            server_id.to_string(),
            event_key.to_string(),
        ))
    }

    pub fn get_info(
        &self,
        rule_id: &str,
        server_id: &str,
        event_key: &str,
    ) -> Option<TriggeredInfo> {
        self.triggered
            .get(&(
                rule_id.to_string(),
                server_id.to_string(),
                event_key.to_string(),
            ))
            .map(|r| r.clone())
    }

    /// Commit the general alert dimension and its encrypted jobs together.
    /// Failed admission leaves both durable state and the cache unconsumed.
    async fn admit_alert_transition(
        &self,
        db: &DatabaseConnection,
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
        resolved: bool,
    ) -> Result<bool, AppError> {
        let _admission = self.admission_lock.lock().await;
        let txn = db.begin().await?;
        // Take the SQLite writer lock before reading state or choosing a cycle.
        // This also serializes separate evaluator owners sharing one database.
        txn.execute(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "UPDATE alert_states SET updated_at=updated_at WHERE rule_id=? AND server_id=? AND event_key=''",
            [rule.id.clone().into(), server_id.to_string().into()],
        )).await?;
        let existing = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq(&rule.id))
            .filter(alert_state::Column::ServerId.eq(server_id))
            .filter(alert_state::Column::EventKey.eq(""))
            .one(&txn)
            .await?;
        let key = (rule.id.clone(), server_id.to_string(), String::new());
        if resolved && existing.as_ref().is_none_or(|state| state.resolved) {
            txn.commit().await?;
            self.triggered.remove(&key);
            return Ok(false);
        }
        let now = Utc::now();
        let firing = existing.as_ref().filter(|state| !state.resolved);
        let should_notify = resolved
            || match rule.trigger_mode.as_str() {
                "once" => firing.is_none(),
                _ => {
                    firing.is_none_or(|state| now - state.last_notified_at >= Duration::minutes(5))
                }
            };
        let state = if let Some(previous) = existing {
            let count = previous.count;
            let rearm = previous.resolved;
            let mut active: alert_state::ActiveModel = previous.into();
            active.updated_at = Set(now);
            if resolved {
                active.resolved = Set(true);
                active.resolved_at = Set(Some(now));
            } else {
                // Retain the evaluator's bookkeeping even on suppressed polls.
                active.count = Set(if rearm { 1 } else { count.saturating_add(1) });
                if should_notify {
                    active.last_notified_at = Set(now);
                }
                if rearm {
                    active.first_triggered_at = Set(now);
                    active.resolved = Set(false);
                    active.resolved_at = Set(None);
                }
            }
            active.update(&txn).await?
        } else {
            alert_state::ActiveModel {
                id: NotSet,
                rule_id: Set(rule.id.clone()),
                server_id: Set(server_id.to_string()),
                event_key: Set(String::new()),
                first_triggered_at: Set(now),
                last_notified_at: Set(now),
                count: Set(1),
                resolved: Set(false),
                resolved_at: Set(None),
                updated_at: Set(now),
            }
            .insert(&txn)
            .await?
        };
        if should_notify
            && let Err(error) =
                crate::service::mobile_alert_push::enqueue(&txn, rule, &state, server_name).await
        {
            txn.rollback().await?;
            return Err(error);
        }
        txn.commit().await?;
        if should_notify {
            crate::service::mobile_push_outbox::notify_outbox();
        }
        self.publish_state(&state);
        Ok(should_notify)
    }

    // Publish synchronously after commit. Durable eligibility never relies on
    // this display cache, including after cancellation or process restart.
    pub(super) fn publish_adopted_renewal(&self, state: &alert_state::Model) {
        self.triggered.remove(&(
            state.rule_id.clone(),
            state.server_id.clone(),
            String::new(),
        ));
        self.publish_state(state);
    }

    pub(super) fn publish_state(&self, state: &alert_state::Model) {
        let key = (
            state.rule_id.clone(),
            state.server_id.clone(),
            state.event_key.clone(),
        );
        if state.resolved {
            self.triggered.remove(&key);
        } else {
            self.triggered.insert(
                key,
                TriggeredInfo {
                    first_triggered_at: state.first_triggered_at,
                    last_notified_at: state.last_notified_at,
                    count: state.count as u32,
                },
            );
        }
    }

    /// Security admission publishes its cache only after the state and outbox
    /// transaction commits. A late publisher cannot overwrite a newer match.
    pub(crate) fn publish_committed_security_match(&self, row: &alert_state::Model) {
        let key = (
            row.rule_id.clone(),
            row.server_id.clone(),
            row.event_key.clone(),
        );
        let committed = TriggeredInfo {
            first_triggered_at: row.first_triggered_at,
            last_notified_at: row.last_notified_at,
            count: row.count as u32,
        };
        self.triggered
            .entry(key)
            .and_modify(|current| {
                if committed.last_notified_at > current.last_notified_at
                    || (committed.last_notified_at == current.last_notified_at
                        && committed.count >= current.count)
                {
                    *current = committed.clone();
                }
            })
            .or_insert(committed);
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct AlertEventResponse {
    pub alert_key: String,
    pub rule_id: String,
    pub rule_name: String,
    pub server_id: String,
    pub server_name: String,
    /// "firing" or "resolved"
    pub status: String,
    /// first_triggered_at for firing, resolved_at for resolved
    pub event_at: String,
    pub resolved_at: Option<String>,
    pub count: i32,
}

// ── Alert Rule CRUD ──

pub struct AlertService;

impl AlertService {
    pub async fn list(db: &DatabaseConnection) -> Result<Vec<alert_rule::Model>, AppError> {
        Ok(alert_rule::Entity::find().all(db).await?)
    }

    pub async fn get(db: &DatabaseConnection, id: &str) -> Result<alert_rule::Model, AppError> {
        alert_rule::Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("Alert rule {id} not found")))
    }

    pub async fn create(
        db: &DatabaseConnection,
        input: CreateAlertRule,
    ) -> Result<alert_rule::Model, AppError> {
        validate_cover_type(&input.cover_type)?;
        validate_alert_rule_items(&input.rules)?;
        validate_actions(&input.rules, &input.actions)?;
        let rules_json = serde_json::to_string(&input.rules)
            .map_err(|e| AppError::Validation(format!("Invalid rules: {e}")))?;
        let server_ids_json = input
            .server_ids
            .map(|ids| serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_string()));
        let actions_json = if input.actions.is_empty() {
            None
        } else {
            Some(
                serde_json::to_string(&input.actions)
                    .map_err(|e| AppError::Validation(format!("Invalid actions: {e}")))?,
            )
        };
        let now = Utc::now();

        let model = alert_rule::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            name: Set(input.name),
            enabled: Set(input.enabled),
            rules_json: Set(rules_json),
            trigger_mode: Set(input.trigger_mode),
            notification_group_id: Set(input.notification_group_id),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set(input.cover_type),
            server_ids_json: Set(server_ids_json),
            actions_json: Set(actions_json),
            created_at: Set(now),
            updated_at: Set(now),
        };
        Ok(model.insert(db).await?)
    }

    pub async fn update(
        db: &DatabaseConnection,
        id: &str,
        input: UpdateAlertRule,
    ) -> Result<alert_rule::Model, AppError> {
        let existing = Self::get(db, id).await?;
        let existing_rules: Vec<AlertRuleItem> =
            serde_json::from_str(&existing.rules_json).unwrap_or_default();
        let existing_actions_json = existing.actions_json.clone();
        let mut model: alert_rule::ActiveModel = existing.into();

        if let Some(name) = input.name {
            model.name = Set(name);
        }
        let rules_updated = input.rules.is_some();
        let effective_rules: Vec<AlertRuleItem> = if let Some(rules) = input.rules {
            validate_alert_rule_items(&rules)?;
            let rules_json = serde_json::to_string(&rules)
                .map_err(|e| AppError::Validation(format!("Invalid rules: {e}")))?;
            model.rules_json = Set(rules_json);
            rules
        } else {
            existing_rules
        };
        if let Some(trigger_mode) = input.trigger_mode {
            model.trigger_mode = Set(trigger_mode);
        }
        if let Some(notification_group_id) = input.notification_group_id {
            model.notification_group_id = Set(notification_group_id);
        }
        if let Some(cover_type) = input.cover_type {
            validate_cover_type(&cover_type)?;
            model.cover_type = Set(cover_type);
        }
        if let Some(server_ids) = input.server_ids {
            let json = server_ids
                .map(|ids| serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_string()));
            model.server_ids_json = Set(json);
        }
        if let Some(enabled) = input.enabled {
            model.enabled = Set(enabled);
        }
        if let Some(actions) = input.actions {
            validate_actions(&effective_rules, &actions)?;
            let actions_json = if actions.is_empty() {
                None
            } else {
                Some(
                    serde_json::to_string(&actions)
                        .map_err(|e| AppError::Validation(format!("Invalid actions: {e}")))?,
                )
            };
            model.actions_json = Set(actions_json);
        } else if rules_updated && let Some(ref json) = existing_actions_json {
            let existing_actions: Vec<AlertRuleAction> = serde_json::from_str(json)
                .map_err(|e| AppError::Internal(format!("Invalid persisted alert actions: {e}")))?;
            validate_actions(&effective_rules, &existing_actions)?;
        }
        model.updated_at = Set(Utc::now());

        Ok(model.update(db).await?)
    }

    pub async fn list_states(
        db: &DatabaseConnection,
        rule_id: &str,
    ) -> Result<Vec<AlertStateResponse>, AppError> {
        let states = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq(rule_id))
            .order_by_desc(alert_state::Column::UpdatedAt)
            .all(db)
            .await
            .map_err(AppError::from)?;

        let mut server_ids: Vec<&str> = states.iter().map(|s| s.server_id.as_str()).collect();
        server_ids.sort_unstable();
        server_ids.dedup();

        let server_map: std::collections::HashMap<String, String> = if server_ids.is_empty() {
            std::collections::HashMap::new()
        } else {
            server::Entity::find()
                .filter(server::Column::Id.is_in(server_ids))
                .all(db)
                .await
                .map_err(AppError::from)?
                .into_iter()
                .map(|s| (s.id, s.name))
                .collect()
        };

        let result = states
            .into_iter()
            .map(|state| {
                let server_name = server_map
                    .get(&state.server_id)
                    .cloned()
                    .unwrap_or_else(|| "Unknown".to_string());

                AlertStateResponse {
                    status: alert_status(&state).into(),
                    server_id: state.server_id,
                    server_name,
                    first_triggered_at: state.first_triggered_at,
                    last_notified_at: state.last_notified_at,
                    count: state.count,
                    resolved: state.resolved,
                    resolved_at: state.resolved_at,
                }
            })
            .collect();
        Ok(result)
    }

    /// List recent alert events across all rules and servers.
    ///
    /// Joins `alert_state` with `alert_rule` (for rule_name) and `server` (for
    /// server_name). Results are ordered: firing events first, then by event_at
    /// DESC. Capped at `limit`.
    pub async fn list_events(
        db: &DatabaseConnection,
        limit: u64,
    ) -> Result<Vec<AlertEventResponse>, AppError> {
        let states = alert_state::Entity::find()
            .order_by_asc(alert_state::Column::Resolved)
            .order_by_desc(alert_state::Column::UpdatedAt)
            .limit(limit)
            .all(db)
            .await?;

        // Collect unique rule_ids and server_ids for batch lookup
        let rule_ids: Vec<&str> = states.iter().map(|s| s.rule_id.as_str()).collect();
        let server_ids: Vec<&str> = states.iter().map(|s| s.server_id.as_str()).collect();

        let rules = alert_rule::Entity::find()
            .filter(alert_rule::Column::Id.is_in(rule_ids))
            .all(db)
            .await?;
        let rule_map: std::collections::HashMap<String, String> =
            rules.into_iter().map(|r| (r.id, r.name)).collect();

        let servers = server::Entity::find()
            .filter(server::Column::Id.is_in(server_ids))
            .all(db)
            .await?;
        let server_map: std::collections::HashMap<String, String> =
            servers.into_iter().map(|s| (s.id, s.name)).collect();

        let result = states
            .into_iter()
            .map(|s| {
                let status = alert_status(&s);
                let event_at = if s.resolved {
                    s.resolved_at
                        .map(|t| t.to_rfc3339())
                        .unwrap_or_else(|| s.first_triggered_at.to_rfc3339())
                } else {
                    s.first_triggered_at.to_rfc3339()
                };
                let resolved_at = s.resolved_at.map(|t| t.to_rfc3339());
                AlertEventResponse {
                    alert_key: alert_detail_key(&s),
                    rule_id: s.rule_id.clone(),
                    rule_name: rule_map
                        .get(&s.rule_id)
                        .cloned()
                        .unwrap_or_else(|| "Unknown".to_string()),
                    server_id: s.server_id.clone(),
                    server_name: server_map
                        .get(&s.server_id)
                        .cloned()
                        .unwrap_or_else(|| "Unknown".to_string()),
                    status: status.to_string(),
                    event_at,
                    resolved_at,
                    count: s.count,
                }
            })
            .collect();

        Ok(result)
    }

    pub async fn delete(db: &DatabaseConnection, id: &str) -> Result<(), AppError> {
        let result = alert_rule::Entity::delete_by_id(id).exec(db).await?;
        if result.rows_affected == 0 {
            return Err(AppError::NotFound(format!("Alert rule {id} not found")));
        }
        // Clean up alert states for this rule
        alert_state::Entity::delete_many()
            .filter(alert_state::Column::RuleId.eq(id))
            .exec(db)
            .await?;
        Ok(())
    }

    // ── Evaluation ──

    /// Evaluate all enabled alert rules against current data.
    pub async fn evaluate_all(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        agent_manager: &AgentManager,
        state_manager: &AlertStateManager,
    ) -> Result<(), AppError> {
        Self::evaluate_all_at(db, config, agent_manager, state_manager, Utc::now())
            .await
            .map(|_| ())
    }

    pub async fn evaluate_all_at(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        agent_manager: &AgentManager,
        state_manager: &AlertStateManager,
        now: chrono::DateTime<Utc>,
    ) -> Result<Vec<String>, AppError> {
        crate::service::alert_event_intents::replay(db, config, state_manager).await?;
        let rules = alert_rule::Entity::find()
            .filter(alert_rule::Column::Enabled.eq(true))
            .all(db)
            .await?;
        if rules.is_empty() {
            return Ok(Vec::new());
        }

        let pending_intent_rules: HashSet<String> =
            crate::entity::alert_event_intent::Entity::find()
                .all(db)
                .await?
                .into_iter()
                .map(|intent| intent.rule_id)
                .collect();

        let mut active_rules: Vec<(alert_rule::Model, Vec<AlertRuleItem>)> = Vec::new();
        for rule in rules {
            if pending_intent_rules.contains(&rule.id) {
                continue;
            }
            let items: Vec<AlertRuleItem> =
                serde_json::from_str(&rule.rules_json).unwrap_or_default();
            if items.is_empty()
                || items
                    .iter()
                    .all(|i| EVENT_DRIVEN_RULE_TYPES.contains(&i.rule_type.as_str()))
            {
                continue;
            }
            active_rules.push((rule, items));
        }

        if active_rules.is_empty() {
            return Ok(Vec::new());
        }

        let all_servers = server::Entity::find().all(db).await?;
        if all_servers.is_empty() {
            return Ok(Vec::new());
        }

        let unresolved_states = alert_state::Entity::find()
            .filter(alert_state::Column::Resolved.eq(false))
            .all(db)
            .await?;
        let mut active_firing: HashSet<(String, String)> = HashSet::new();
        let mut active_renewal_states: HashSet<(String, String)> = HashSet::new();
        for state in unresolved_states {
            if state.event_key.is_empty() {
                active_firing.insert((state.rule_id, state.server_id));
            } else if state.event_key.starts_with("renewal:") {
                active_renewal_states.insert((state.rule_id, state.server_id));
            }
        }

        let prefetch =
            EvaluationPrefetch::build(db, agent_manager, &active_rules, &all_servers, now).await?;

        let mut changed = Vec::new();
        let mut pending_notifications: Vec<(String, NotifyContext)> = Vec::new();
        for (rule, items) in &active_rules {
            match Self::evaluate_rule_with_context(
                db,
                agent_manager,
                state_manager,
                rule,
                items,
                &all_servers,
                &active_firing,
                &active_renewal_states,
                &prefetch,
                &mut pending_notifications,
                now,
            )
            .await
            {
                Ok(mut servers) => changed.append(&mut servers),
                Err(e) => tracing::error!("Error evaluating alert rule '{}': {e}", rule.name),
            }
        }

        if !pending_notifications.is_empty() {
            NotificationService::send_group_batch(db, config, pending_notifications).await;
        }

        Ok(changed)
    }

    #[cfg(test)]
    async fn evaluate_rule(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        agent_manager: &AgentManager,
        state_manager: &AlertStateManager,
        rule: &alert_rule::Model,
    ) -> Result<(), AppError> {
        let items: Vec<AlertRuleItem> = serde_json::from_str(&rule.rules_json).unwrap_or_default();
        if items.is_empty() {
            return Ok(());
        }
        let all_servers = server::Entity::find().all(db).await?;
        let unresolved_states = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq(&rule.id))
            .filter(alert_state::Column::Resolved.eq(false))
            .all(db)
            .await?;
        let mut active_firing: HashSet<(String, String)> = HashSet::new();
        let mut active_renewal_states: HashSet<(String, String)> = HashSet::new();
        for state in unresolved_states {
            if state.event_key.is_empty() {
                active_firing.insert((state.rule_id, state.server_id));
            } else if state.event_key.starts_with("renewal:") {
                active_renewal_states.insert((state.rule_id, state.server_id));
            }
        }
        let now = Utc::now();
        let active_rules = vec![(rule.clone(), items.clone())];
        let prefetch =
            EvaluationPrefetch::build(db, agent_manager, &active_rules, &all_servers, now).await?;
        let mut pending_notifications = Vec::new();
        Self::evaluate_rule_with_context(
            db,
            agent_manager,
            state_manager,
            rule,
            &items,
            &all_servers,
            &active_firing,
            &active_renewal_states,
            &prefetch,
            &mut pending_notifications,
            now,
        )
        .await?;
        if !pending_notifications.is_empty() {
            NotificationService::send_group_batch(db, config, pending_notifications).await;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn evaluate_rule_with_context(
        db: &DatabaseConnection,
        agent_manager: &AgentManager,
        state_manager: &AlertStateManager,
        rule: &alert_rule::Model,
        items: &[AlertRuleItem],
        all_servers: &[server::Model],
        active_firing: &HashSet<(String, String)>,
        active_renewal_states: &HashSet<(String, String)>,
        prefetch: &EvaluationPrefetch<'_>,
        pending_notifications: &mut Vec<(String, NotifyContext)>,
        now: chrono::DateTime<Utc>,
    ) -> Result<Vec<String>, AppError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let servers = filter_covered_servers(all_servers, &rule.cover_type, &rule.server_ids_json);

        let has_expiration_branch = items.iter().any(|item| item.rule_type == "expiration")
            && !items
                .iter()
                .any(|item| EVENT_DRIVEN_RULE_TYPES.contains(&item.rule_type.as_str()));
        let other_items: Vec<AlertRuleItem> = if has_expiration_branch {
            items
                .iter()
                .filter(|item| item.rule_type != "expiration")
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        let mut changed = Vec::new();
        for srv in servers {
            if has_expiration_branch {
                let matched = Self::check_server_with_prefetch(
                    db,
                    agent_manager,
                    &other_items,
                    &srv.id,
                    Some(prefetch),
                    now,
                )
                .await;
                let has_unresolved_renewal =
                    active_renewal_states.contains(&(rule.id.clone(), srv.id.clone()));
                let outcome_opt = match crate::service::renewal_reminders::prefilter_from_snapshot(
                    srv,
                    items,
                    matched,
                    has_unresolved_renewal,
                    now,
                ) {
                    crate::service::renewal_reminders::PreFilterDecision::LegacyFallback => None,
                    crate::service::renewal_reminders::PreFilterDecision::Silent => {
                        Some(crate::service::renewal_reminders::Outcome::Silent)
                    }
                    crate::service::renewal_reminders::PreFilterDecision::NeedsLocked => {
                        crate::service::renewal_reminders::evaluate_locked(
                            db,
                            state_manager,
                            rule,
                            &srv.id,
                            items,
                            matched,
                            now,
                        )
                        .await?
                    }
                };
                if let Some(outcome) = outcome_opt {
                    if !matches!(outcome, crate::service::renewal_reminders::Outcome::Silent) {
                        changed.push(srv.id.clone());
                    }
                    match outcome {
                        crate::service::renewal_reminders::Outcome::Triggered => {
                            Self::queue_triggered_notification(
                                pending_notifications,
                                rule,
                                &srv.id,
                                &srv.name,
                                now,
                            );
                        }
                        crate::service::renewal_reminders::Outcome::Resolved => {
                            Self::queue_resolved_notification(
                                pending_notifications,
                                rule,
                                &srv.id,
                                &srv.name,
                            );
                        }
                        crate::service::renewal_reminders::Outcome::Silent
                        | crate::service::renewal_reminders::Outcome::Superseded => {}
                    }
                    continue;
                }
            }
            let triggered = Self::check_server_with_prefetch(
                db,
                agent_manager,
                items,
                &srv.id,
                Some(prefetch),
                now,
            )
            .await;

            if triggered {
                if prefetch.in_maintenance.contains(&srv.id) {
                    tracing::debug!(
                        "Skipping alert '{}' for server '{}': in maintenance",
                        rule.name,
                        srv.name
                    );
                    continue;
                }
                let should_notify = state_manager
                    .admit_alert_transition(db, rule, &srv.id, &srv.name, false)
                    .await?;
                if should_notify {
                    Self::queue_triggered_notification(
                        pending_notifications,
                        rule,
                        &srv.id,
                        &srv.name,
                        Utc::now(),
                    );
                }
            } else if (state_manager.is_triggered(&rule.id, &srv.id, "")
                || active_firing.contains(&(rule.id.clone(), srv.id.clone())))
                && state_manager
                    .admit_alert_transition(db, rule, &srv.id, &srv.name, true)
                    .await?
            {
                tracing::info!("Alert '{}' resolved for server '{}'", rule.name, srv.name);
                Self::queue_resolved_notification(pending_notifications, rule, &srv.id, &srv.name);
            }
        }

        Ok(changed)
    }

    #[cfg(test)]
    async fn check_server_at(
        db: &DatabaseConnection,
        agent_manager: &AgentManager,
        items: &[AlertRuleItem],
        server_id: &str,
        recent_records: Option<&HashMap<String, Vec<record::Model>>>,
        now: chrono::DateTime<Utc>,
    ) -> bool {
        if let Some(recs) = recent_records {
            let mut prefetch = EvaluationPrefetch::empty();
            prefetch.recent_records = Some(recs.clone());
            return Self::check_server_with_prefetch(
                db,
                agent_manager,
                items,
                server_id,
                Some(&prefetch),
                now,
            )
            .await;
        }
        Self::check_server_with_prefetch(db, agent_manager, items, server_id, None, now).await
    }

    async fn check_server_with_prefetch(
        db: &DatabaseConnection,
        agent_manager: &AgentManager,
        items: &[AlertRuleItem],
        server_id: &str,
        prefetch: Option<&EvaluationPrefetch<'_>>,
        now: chrono::DateTime<Utc>,
    ) -> bool {
        for item in items {
            let matched = match item.rule_type.as_str() {
                "offline" => {
                    let duration = item.duration.unwrap_or(60) as u64;
                    !agent_manager.is_online(server_id) && {
                        let latest = match prefetch.and_then(|p| p.latest_record_times.as_ref()) {
                            Some(map) => map.get(server_id).copied(),
                            None => RecordService::latest_record_time(db, server_id)
                                .await
                                .ok()
                                .flatten(),
                        };
                        match latest {
                            Some(last) => {
                                let elapsed = (Utc::now() - last).num_seconds().max(0) as u64;
                                elapsed >= duration
                            }
                            None => true,
                        }
                    }
                }
                "transfer_in_cycle" | "transfer_out_cycle" | "transfer_all_cycle" => {
                    if let Some(pref) = prefetch
                        && let Some(matched) = pref.evaluate_transfer_cycle(server_id, item)
                    {
                        matched
                    } else {
                        check_transfer_cycle(db, server_id, item).await
                    }
                }
                "expiration" => {
                    if let Some(pref) = prefetch
                        && let Some(cached_srv) = pref.servers_by_id.get(server_id)
                    {
                        evaluate_expiration_model(cached_srv, item, now)
                    } else {
                        check_expiration_at(db, server_id, item, now).await
                    }
                }
                "network_latency" => {
                    if let Some(map) = prefetch.and_then(|p| p.network_probe_max.as_ref()) {
                        match map.get(server_id).and_then(|(lat, _)| *lat) {
                            Some(worst) => matches_range(worst, item.min, item.max),
                            None => false,
                        }
                    } else {
                        check_network_latency(db, server_id, item).await
                    }
                }
                "network_packet_loss" => {
                    if let Some(map) = prefetch.and_then(|p| p.network_probe_max.as_ref()) {
                        match map.get(server_id) {
                            Some((_, loss)) => matches_range(*loss * 100.0, item.min, item.max),
                            None => false,
                        }
                    } else {
                        check_network_packet_loss(db, server_id, item).await
                    }
                }
                _ => match prefetch.and_then(|p| p.recent_records.as_ref()) {
                    Some(map) => map
                        .get(server_id)
                        .is_some_and(|recs| evaluate_threshold_records(recs, item)),
                    None => check_threshold(db, server_id, item).await,
                },
            };

            if !matched {
                return false;
            }
        }
        true
    }

    fn build_triggered_context(
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
        occurred_at: chrono::DateTime<Utc>,
    ) -> NotifyContext {
        NotifyContext {
            server_name: server_name.to_string(),
            server_id: server_id.to_string(),
            rule_name: rule.name.clone(),
            rule_id: rule.id.clone(),
            event: "triggered".to_string(),
            message: {
                let cond = describe_rule_items(&rule.rules_json);
                if cond.is_empty() {
                    format!("Alert rule '{}' triggered", rule.name)
                } else {
                    format!("Alert rule '{}' triggered ({cond})", rule.name)
                }
            },
            time: occurred_at.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            ..Default::default()
        }
    }

    fn build_resolved_context(
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
    ) -> NotifyContext {
        NotifyContext {
            server_name: server_name.to_string(),
            server_id: server_id.to_string(),
            rule_name: rule.name.clone(),
            rule_id: rule.id.clone(),
            event: "resolved".to_string(),
            message: {
                let cond = describe_rule_items(&rule.rules_json);
                if cond.is_empty() {
                    format!("Alert rule '{}' resolved", rule.name)
                } else {
                    format!("Alert rule '{}' resolved ({cond})", rule.name)
                }
            },
            time: Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            ..Default::default()
        }
    }

    fn queue_triggered_notification(
        pending: &mut Vec<(String, NotifyContext)>,
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
        occurred_at: chrono::DateTime<Utc>,
    ) {
        if let Some(ref group_id) = rule.notification_group_id {
            pending.push((
                group_id.clone(),
                Self::build_triggered_context(rule, server_id, server_name, occurred_at),
            ));
        }
    }

    fn queue_resolved_notification(
        pending: &mut Vec<(String, NotifyContext)>,
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
    ) {
        if let Some(ref group_id) = rule.notification_group_id {
            pending.push((
                group_id.clone(),
                Self::build_resolved_context(rule, server_id, server_name),
            ));
        }
    }

    pub(super) async fn notify_triggered(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
        occurred_at: chrono::DateTime<Utc>,
    ) {
        if let Some(ref group_id) = rule.notification_group_id {
            let ctx = Self::build_triggered_context(rule, server_id, server_name, occurred_at);
            if let Err(e) = NotificationService::send_group(db, config, group_id, &ctx).await {
                tracing::error!("Failed to send alert notification: {e}");
            }
        }
    }

    /// Check event-driven rules (e.g. `ip_changed`) — called from WS handler
    /// when an event occurs for a specific server.
    pub async fn check_event_rules(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        state_manager: &AlertStateManager,
        server_id: &str,
        event_type: &str,
    ) -> Result<(), AppError> {
        let txn = db.begin().await?;
        txn.execute_unprepared("UPDATE alert_states SET updated_at=updated_at WHERE 0")
            .await?;
        crate::service::alert_event_intents::capture(&txn, server_id, event_type, Utc::now())
            .await?;
        txn.commit().await?;
        // Durable capture succeeds independently of job admission. The periodic
        // evaluator retries any failed job write without another source event.
        crate::service::alert_event_intents::replay(db, config, state_manager).await?;

        Ok(())
    }
}

/// Calendar supersession is retained for detail without claiming recovery.
pub fn alert_status(state: &alert_state::Model) -> &'static str {
    if state.resolved && state.resolved_at.is_none() && state.event_key.starts_with("renewal:") {
        "superseded"
    } else if state.resolved {
        "resolved"
    } else {
        "firing"
    }
}

/// Versioned URL-safe identity binds the complete dimension and trigger cycle.
/// An overwritten cycle must return unavailable rather than a newer alert.
pub fn alert_detail_key(state: &alert_state::Model) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let canonical = serde_json::json!([
        state.rule_id,
        state.server_id,
        state.event_key,
        state.first_triggered_at.to_rfc3339()
    ])
    .to_string();
    format!("v1.{}", URL_SAFE_NO_PAD.encode(canonical.as_bytes()))
}

// ── Evaluation Prefetch ──

struct EvaluationPrefetch<'a> {
    servers_by_id: HashMap<&'a str, &'a server::Model>,
    in_maintenance: HashSet<String>,
    recent_records: Option<HashMap<String, Vec<record::Model>>>,
    latest_record_times: Option<HashMap<String, chrono::DateTime<Utc>>>,
    network_probe_max: Option<HashMap<String, (Option<f64>, f64)>>,
    transfer_window_totals: HashMap<&'static str, HashMap<String, (i64, i64)>>,
    transfer_billing_totals: Option<HashMap<String, (i64, i64)>>,
}

impl<'a> EvaluationPrefetch<'a> {
    #[cfg(test)]
    fn empty() -> Self {
        Self {
            servers_by_id: HashMap::new(),
            in_maintenance: HashSet::new(),
            recent_records: None,
            latest_record_times: None,
            network_probe_max: None,
            transfer_window_totals: HashMap::new(),
            transfer_billing_totals: None,
        }
    }

    async fn build(
        db: &DatabaseConnection,
        agent_manager: &AgentManager,
        active_rules: &[(alert_rule::Model, Vec<AlertRuleItem>)],
        all_servers: &'a [server::Model],
        now: chrono::DateTime<Utc>,
    ) -> Result<Self, AppError> {
        let mut needs_recent_records = false;
        let mut needs_offline = false;
        let mut needs_network_probes = false;
        let mut needs_transfer_billing = false;
        let mut transfer_windows: HashSet<&'static str> = HashSet::new();

        for (_, items) in active_rules {
            for item in items {
                match item.rule_type.as_str() {
                    "offline" => needs_offline = true,
                    "network_latency" | "network_packet_loss" => needs_network_probes = true,
                    "transfer_in_cycle" | "transfer_out_cycle" | "transfer_all_cycle" => {
                        let interval = item.cycle_interval.as_deref().unwrap_or("month");
                        if interval == "billing" {
                            needs_transfer_billing = true;
                        } else {
                            transfer_windows.insert(canonical_transfer_window(interval));
                        }
                    }
                    other if is_threshold_rule_type(other) => needs_recent_records = true,
                    _ => {}
                }
            }
        }

        let servers_by_id: HashMap<&'a str, &'a server::Model> =
            all_servers.iter().map(|s| (s.id.as_str(), s)).collect();

        // Pre-fetch active maintenance windows once per tick (single lightweight
        // query covering both general rules and legacy-fallback expiration rows,
        // including rows with `renewal_state: Some(...)` and `occurrence_id: None`).
        let all_server_ids: Vec<String> = all_servers.iter().map(|s| s.id.clone()).collect();
        let in_maintenance = MaintenanceService::get_in_maintenance_set(db, &all_server_ids, now)
            .await
            .unwrap_or_default();

        let recent_records = if needs_recent_records {
            Some(RecordService::query_recent_all(db, Duration::minutes(10)).await?)
        } else {
            None
        };

        let latest_record_times =
            if needs_offline && all_servers.iter().any(|s| !agent_manager.is_online(&s.id)) {
                let rows: Vec<(String, Option<chrono::DateTime<Utc>>)> = record::Entity::find()
                    .select_only()
                    .column(record::Column::ServerId)
                    .column_as(record::Column::Time.max(), "max_time")
                    .group_by(record::Column::ServerId)
                    .into_tuple()
                    .all(db)
                    .await?;
                let map = rows
                    .into_iter()
                    .filter_map(|(sid, ts)| ts.map(|t| (sid, t)))
                    .collect();
                Some(map)
            } else {
                None
            };

        let network_probe_max = if needs_network_probes {
            let ten_min_ago = Utc::now() - Duration::minutes(10);
            let rows: Vec<(String, Option<f64>, Option<f64>)> =
                network_probe_record::Entity::find()
                    .select_only()
                    .column(network_probe_record::Column::ServerId)
                    .column_as(
                        network_probe_record::Column::AvgLatency.max(),
                        "max_latency",
                    )
                    .column_as(network_probe_record::Column::PacketLoss.max(), "max_loss")
                    .filter(network_probe_record::Column::Timestamp.gte(ten_min_ago))
                    .group_by(network_probe_record::Column::ServerId)
                    .into_tuple()
                    .all(db)
                    .await?;
            let map = rows
                .into_iter()
                .map(|(sid, lat, loss)| (sid, (lat, loss.unwrap_or(0.0))))
                .collect();
            Some(map)
        } else {
            None
        };

        let mut transfer_window_totals = HashMap::new();
        if !transfer_windows.is_empty() {
            let wall_now = Utc::now();
            for window in transfer_windows {
                let cycle_start = match window {
                    "hour" => wall_now - Duration::hours(1),
                    "day" => wall_now - Duration::days(1),
                    "week" => wall_now - Duration::weeks(1),
                    "year" => wall_now - Duration::days(365),
                    _ => wall_now - Duration::days(30),
                };
                let start_str = cycle_start.format("%Y-%m-%d %H:%M:%S").to_string();
                let rows = db
                    .query_all(Statement::from_sql_and_values(
                        db.get_database_backend(),
                        "SELECT server_id, COALESCE(SUM(bytes_in), 0), COALESCE(SUM(bytes_out), 0) \
                         FROM traffic_hourly \
                         WHERE hour >= $1 \
                         GROUP BY server_id",
                        [start_str.into()],
                    ))
                    .await?;
                let mut totals = HashMap::with_capacity(rows.len());
                for row in rows {
                    let sid: String = row.try_get_by_index(0).unwrap_or_default();
                    let b_in: i64 = row.try_get_by_index(1).unwrap_or(0);
                    let b_out: i64 = row.try_get_by_index(2).unwrap_or(0);
                    totals.insert(sid, (b_in, b_out));
                }
                transfer_window_totals.insert(window, totals);
            }
        }

        let transfer_billing_totals = if needs_transfer_billing {
            Some(prefetch_billing_cycle_totals(db, all_servers, Utc::now()).await?)
        } else {
            None
        };

        Ok(Self {
            servers_by_id,
            in_maintenance,
            recent_records,
            latest_record_times,
            network_probe_max,
            transfer_window_totals,
            transfer_billing_totals,
        })
    }

    fn evaluate_transfer_cycle(&self, server_id: &str, item: &AlertRuleItem) -> Option<bool> {
        let Some(cycle_limit) = item.cycle_limit else {
            return Some(false);
        };
        let cycle_interval = item.cycle_interval.as_deref().unwrap_or("month");
        let (bytes_in, bytes_out) = if cycle_interval == "billing" {
            let map = self.transfer_billing_totals.as_ref()?;
            if !self.servers_by_id.contains_key(server_id) {
                return Some(false);
            }
            map.get(server_id).copied().unwrap_or((0, 0))
        } else {
            let key = canonical_transfer_window(cycle_interval);
            let map = self.transfer_window_totals.get(key)?;
            map.get(server_id).copied().unwrap_or((0, 0))
        };
        let transfer = match item.rule_type.as_str() {
            "transfer_in_cycle" => bytes_in,
            "transfer_out_cycle" => bytes_out,
            "transfer_all_cycle" => bytes_in + bytes_out,
            _ => 0,
        };
        Some(transfer >= cycle_limit)
    }
}

fn canonical_transfer_window(cycle_interval: &str) -> &'static str {
    match cycle_interval {
        "hour" => "hour",
        "day" => "day",
        "week" => "week",
        "year" => "year",
        _ => "month",
    }
}

async fn prefetch_billing_cycle_totals(
    db: &DatabaseConnection,
    all_servers: &[server::Model],
    wall_now: chrono::DateTime<Utc>,
) -> Result<HashMap<String, (i64, i64)>, AppError> {
    use crate::service::traffic::get_cycle_range;
    use chrono::NaiveDate;

    let today = wall_now.date_naive();
    let mut ranges_by_server: HashMap<&str, (NaiveDate, NaiveDate)> =
        HashMap::with_capacity(all_servers.len());
    let mut servers_by_range: HashMap<(NaiveDate, NaiveDate), Vec<&str>> = HashMap::new();
    let mut any_includes_today = false;
    let mut min_start: Option<NaiveDate> = None;
    let mut max_end: Option<NaiveDate> = None;

    for srv in all_servers {
        let billing_cycle = srv.billing_cycle.as_deref().unwrap_or("monthly");
        let range = get_cycle_range(billing_cycle, srv.billing_start_day, today);
        if range.0 <= today && today <= range.1 {
            any_includes_today = true;
        }
        min_start = Some(min_start.map_or(range.0, |m| m.min(range.0)));
        max_end = Some(max_end.map_or(range.1, |m| m.max(range.1)));
        ranges_by_server.insert(srv.id.as_str(), range);
        servers_by_range
            .entry(range)
            .or_default()
            .push(srv.id.as_str());
    }

    let mut totals: HashMap<String, (i64, i64)> = HashMap::new();

    if servers_by_range.len() <= 4 {
        for ((start, end), sids) in &servers_by_range {
            let start_str = start.format("%Y-%m-%d").to_string();
            let end_str = end.format("%Y-%m-%d").to_string();
            let rows = db
                .query_all(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    "SELECT server_id, COALESCE(SUM(bytes_in), 0), COALESCE(SUM(bytes_out), 0) \
                     FROM traffic_daily \
                     WHERE date >= $1 AND date <= $2 \
                     GROUP BY server_id",
                    [start_str.into(), end_str.into()],
                ))
                .await?;
            let sid_set: HashSet<&str> = sids.iter().copied().collect();
            for row in rows {
                let sid: String = row.try_get_by_index(0).unwrap_or_default();
                if sid_set.contains(sid.as_str()) {
                    let b_in: i64 = row.try_get_by_index(1).unwrap_or(0);
                    let b_out: i64 = row.try_get_by_index(2).unwrap_or(0);
                    totals.insert(sid, (b_in, b_out));
                }
            }
        }
    } else if let (Some(min_s), Some(max_e)) = (min_start, max_end) {
        let start_str = min_s.format("%Y-%m-%d").to_string();
        let end_str = max_e.format("%Y-%m-%d").to_string();
        let rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT server_id, date, bytes_in, bytes_out \
                 FROM traffic_daily \
                 WHERE date >= $1 AND date <= $2",
                [start_str.into(), end_str.into()],
            ))
            .await?;
        for row in rows {
            let sid: String = row.try_get_by_index(0).unwrap_or_default();
            let date_str: String = row.try_get_by_index(1).unwrap_or_default();
            let Ok(date) = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d") else {
                continue;
            };
            if let Some(&(s, e)) = ranges_by_server.get(sid.as_str())
                && date >= s
                && date <= e
            {
                let b_in: i64 = row.try_get_by_index(2).unwrap_or(0);
                let b_out: i64 = row.try_get_by_index(3).unwrap_or(0);
                let entry = totals.entry(sid).or_insert((0, 0));
                entry.0 += b_in;
                entry.1 += b_out;
            }
        }
    }

    if any_includes_today {
        let today_str = today.format("%Y-%m-%d").to_string();
        let tomorrow_str = (today + Duration::days(1)).format("%Y-%m-%d").to_string();
        let rows = db
            .query_all(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT h.server_id, COALESCE(SUM(h.bytes_in), 0), COALESCE(SUM(h.bytes_out), 0) \
                 FROM traffic_hourly h \
                 WHERE h.hour >= $1 AND h.hour < $2 \
                   AND NOT EXISTS (SELECT 1 FROM traffic_daily d WHERE d.server_id = h.server_id AND d.date = $1) \
                 GROUP BY h.server_id",
                [today_str.into(), tomorrow_str.into()],
            ))
            .await?;
        for row in rows {
            let sid: String = row.try_get_by_index(0).unwrap_or_default();
            if let Some(&(s, e)) = ranges_by_server.get(sid.as_str())
                && s <= today
                && today <= e
            {
                let b_in: i64 = row.try_get_by_index(1).unwrap_or(0);
                let b_out: i64 = row.try_get_by_index(2).unwrap_or(0);
                let entry = totals.entry(sid).or_insert((0, 0));
                entry.0 += b_in;
                entry.1 += b_out;
            }
        }
    }

    Ok(totals)
}

fn matches_range(value: f64, min: Option<f64>, max: Option<f64>) -> bool {
    match (min, max) {
        (Some(min), Some(max)) => value >= min && value <= max,
        (Some(min), None) => value >= min,
        (None, Some(max)) => value >= max,
        (None, None) => false,
    }
}

fn evaluate_expiration_model(
    srv: &server::Model,
    item: &AlertRuleItem,
    now: chrono::DateTime<Utc>,
) -> bool {
    let Some(expired_at) = srv.expired_at else {
        return false;
    };
    let days_threshold = item.duration.unwrap_or(7) as i64;
    let deadline = now + Duration::days(days_threshold);
    expired_at <= deadline
}

// ── Helpers ──

/// Check if a rule's cover_type/server_ids covers a specific server (pure, no DB).
pub(crate) fn rule_covers_server(
    cover_type: &str,
    server_ids_json: &Option<String>,
    server_id: &str,
) -> bool {
    match cover_type {
        "include" => {
            let ids: Vec<String> = server_ids_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            ids.iter().any(|id| id == server_id)
        }
        "exclude" => {
            let ids: Vec<String> = server_ids_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            !ids.iter().any(|id| id == server_id)
        }
        _ => true, // "all" (default)
    }
}

fn validate_cover_type(cover_type: &str) -> Result<(), AppError> {
    if VALID_COVER_TYPES.contains(&cover_type) {
        Ok(())
    } else {
        Err(AppError::Validation(format!(
            "Invalid cover_type '{cover_type}': must be one of 'all', 'include', 'exclude'"
        )))
    }
}

fn is_threshold_rule_type(rule_type: &str) -> bool {
    !matches!(
        rule_type,
        "offline"
            | "transfer_in_cycle"
            | "transfer_out_cycle"
            | "transfer_all_cycle"
            | "expiration"
            | "network_latency"
            | "network_packet_loss"
    ) && !EVENT_DRIVEN_RULE_TYPES.contains(&rule_type)
}

fn filter_covered_servers<'a>(
    all_servers: &'a [server::Model],
    cover_type: &str,
    server_ids_json: &Option<String>,
) -> Vec<&'a server::Model> {
    match cover_type {
        "include" => {
            let ids: HashSet<String> = server_ids_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .unwrap_or_default()
                .into_iter()
                .collect();
            if ids.is_empty() {
                return Vec::new();
            }
            all_servers.iter().filter(|s| ids.contains(&s.id)).collect()
        }
        "exclude" => {
            let ids: HashSet<String> = server_ids_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .unwrap_or_default()
                .into_iter()
                .collect();
            if ids.is_empty() {
                return all_servers.iter().collect();
            }
            all_servers
                .iter()
                .filter(|s| !ids.contains(&s.id))
                .collect()
        }
        _ => all_servers.iter().collect(),
    }
}

fn evaluate_threshold_records(records: &[record::Model], item: &AlertRuleItem) -> bool {
    if records.is_empty() {
        return false;
    }

    let mut exceeded_count = 0;
    let total = records.len();

    for rec in records {
        let Some(value) = rollup::alert_metric(rec, &item.rule_type) else {
            continue;
        };
        let exceeds = match (item.min, item.max) {
            (Some(min), Some(max)) => value >= min && value <= max,
            (Some(min), None) => value >= min,
            (None, Some(max)) => value >= max,
            (None, None) => false,
        };
        if exceeds {
            exceeded_count += 1;
        }
    }

    exceeded_count as f64 / total as f64 >= 0.7
}

async fn check_threshold(db: &DatabaseConnection, server_id: &str, item: &AlertRuleItem) -> bool {
    let records = match RecordService::query_recent(db, server_id, Duration::minutes(10)).await {
        Ok(r) => r,
        Err(_) => return false,
    };

    evaluate_threshold_records(&records, item)
}

/// Check transfer cycle alert: compare cumulative traffic within a time cycle against a limit.
/// Uses traffic_hourly table for time-windowed queries and traffic_daily+hourly for billing cycles.
async fn check_transfer_cycle(
    db: &DatabaseConnection,
    server_id: &str,
    item: &AlertRuleItem,
) -> bool {
    use crate::service::traffic::{TrafficService, get_cycle_range};
    use sea_orm::{ConnectionTrait, Statement};

    let cycle_limit = match item.cycle_limit {
        Some(limit) => limit,
        None => return false,
    };

    let cycle_interval = item.cycle_interval.as_deref().unwrap_or("month");
    let now = Utc::now();

    let (bytes_in, bytes_out) = match cycle_interval {
        "billing" => {
            // Use server's billing config for cycle range
            let srv = server::Entity::find_by_id(server_id)
                .one(db)
                .await
                .ok()
                .flatten();
            let Some(srv) = srv else { return false };
            let billing_cycle = srv.billing_cycle.as_deref().unwrap_or("monthly");
            let today = now.date_naive();
            let (start, end) = get_cycle_range(billing_cycle, srv.billing_start_day, today);
            match TrafficService::query_cycle_traffic(db, server_id, start, end).await {
                Ok(totals) => totals,
                Err(_) => return false,
            }
        }
        _ => {
            // Time-windowed query using traffic_hourly
            let cycle_start = match cycle_interval {
                "hour" => now - Duration::hours(1),
                "day" => now - Duration::days(1),
                "week" => now - Duration::weeks(1),
                "month" => now - Duration::days(30),
                "year" => now - Duration::days(365),
                _ => now - Duration::days(30),
            };
            let start_str = cycle_start.format("%Y-%m-%d %H:%M:%S").to_string();
            let result = db
                .query_one(Statement::from_sql_and_values(
                    db.get_database_backend(),
                    "SELECT COALESCE(SUM(bytes_in), 0), COALESCE(SUM(bytes_out), 0) \
                     FROM traffic_hourly \
                     WHERE server_id = $1 AND hour >= $2",
                    [server_id.into(), start_str.into()],
                ))
                .await
                .ok()
                .flatten();
            match result {
                Some(row) => {
                    let b_in: i64 = row.try_get_by_index(0).unwrap_or(0);
                    let b_out: i64 = row.try_get_by_index(1).unwrap_or(0);
                    (b_in, b_out)
                }
                None => return false,
            }
        }
    };

    let transfer = match item.rule_type.as_str() {
        "transfer_in_cycle" => bytes_in,
        "transfer_out_cycle" => bytes_out,
        "transfer_all_cycle" => bytes_in + bytes_out,
        _ => 0,
    };

    transfer >= cycle_limit
}

async fn check_expiration_at(
    db: &DatabaseConnection,
    server_id: &str,
    item: &AlertRuleItem,
    now: chrono::DateTime<Utc>,
) -> bool {
    let srv = server::Entity::find_by_id(server_id)
        .one(db)
        .await
        .ok()
        .flatten();
    let Some(srv) = srv else {
        return false;
    };
    let Some(expired_at) = srv.expired_at else {
        return false;
    };
    let days_threshold = item.duration.unwrap_or(7) as i64;
    let deadline = now + Duration::days(days_threshold);
    expired_at <= deadline
}

/// Check network latency alert: worst (highest) avg_latency across all probe targets in the last
/// 10 minutes must meet the threshold. NULL latency records are skipped.
async fn check_network_latency(
    db: &DatabaseConnection,
    server_id: &str,
    item: &AlertRuleItem,
) -> bool {
    let ten_min_ago = Utc::now() - Duration::minutes(10);

    let records = match network_probe_record::Entity::find()
        .filter(network_probe_record::Column::ServerId.eq(server_id))
        .filter(network_probe_record::Column::Timestamp.gte(ten_min_ago))
        .all(db)
        .await
    {
        Ok(r) => r,
        Err(_) => return false,
    };

    let latencies: Vec<f64> = records.iter().filter_map(|r| r.avg_latency).collect();

    if latencies.is_empty() {
        return false;
    }

    let worst = latencies.iter().cloned().fold(f64::NEG_INFINITY, f64::max);

    match (item.min, item.max) {
        (Some(min), Some(max)) => worst >= min && worst <= max,
        (Some(min), None) => worst >= min,
        (None, Some(max)) => worst >= max,
        (None, None) => false,
    }
}

/// Check network packet loss alert: worst (highest) packet_loss percentage across all probe
/// targets in the last 10 minutes must meet the threshold (e.g. 10.0 for 10%).
async fn check_network_packet_loss(
    db: &DatabaseConnection,
    server_id: &str,
    item: &AlertRuleItem,
) -> bool {
    let ten_min_ago = Utc::now() - Duration::minutes(10);

    let records = match network_probe_record::Entity::find()
        .filter(network_probe_record::Column::ServerId.eq(server_id))
        .filter(network_probe_record::Column::Timestamp.gte(ten_min_ago))
        .all(db)
        .await
    {
        Ok(r) => r,
        Err(_) => return false,
    };

    if records.is_empty() {
        return false;
    }

    let worst = records
        .iter()
        .map(|r| r.packet_loss * 100.0)
        .fold(f64::NEG_INFINITY, f64::max);

    match (item.min, item.max) {
        (Some(min), Some(max)) => worst >= min && worst <= max,
        (Some(min), None) => worst >= min,
        (None, Some(max)) => worst >= max,
        (None, None) => false,
    }
}

/// Render a compact human summary of a rule's conditions for notification
/// bodies, e.g. `cpu >= 90 for 60s` or `offline for 120s; load1 >= 4`.
/// Returns an empty string when `rules_json` cannot be parsed, so callers can
/// fall back to the rule name alone.
fn describe_rule_items(rules_json: &str) -> String {
    let Ok(items) = serde_json::from_str::<Vec<AlertRuleItem>>(rules_json) else {
        return String::new();
    };
    items
        .iter()
        .map(|item| {
            let mut desc = match (item.min, item.max) {
                (Some(min), Some(max)) => format!("{} in {min}..{max}", item.rule_type),
                (Some(min), None) => format!("{} >= {min}", item.rule_type),
                (None, Some(max)) => format!("{} >= {max}", item.rule_type),
                (None, None) => item.rule_type.clone(),
            };
            if let Some(d) = item.duration {
                desc.push_str(&format!(" for {d}s"));
            }
            desc
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use sea_orm::prelude::Expr;

    // ── describe_rule_items: notification condition summary ──

    #[test]
    fn test_describe_rule_items_threshold_with_duration() {
        let json = r#"[{"rule_type":"cpu","max":90.0,"duration":60}]"#;
        assert_eq!(describe_rule_items(json), "cpu >= 90 for 60s");
    }

    #[test]
    fn test_describe_rule_items_multiple_and_range() {
        let json =
            r#"[{"rule_type":"cpu","min":10.0,"max":90.0},{"rule_type":"offline","duration":120}]"#;
        assert_eq!(describe_rule_items(json), "cpu in 10..90; offline for 120s");
    }

    #[test]
    fn test_describe_rule_items_invalid_json_is_empty() {
        assert_eq!(describe_rule_items("not json"), "");
    }

    // ── rule_covers_server ──

    #[test]
    fn test_rule_covers_server_all() {
        assert!(rule_covers_server("all", &None, "srv-1"));
        assert!(rule_covers_server("all", &Some("[]".to_string()), "srv-1"));
    }

    #[test]
    fn test_rule_covers_server_include() {
        let ids = Some(serde_json::to_string(&vec!["srv-1", "srv-2"]).unwrap());
        assert!(rule_covers_server("include", &ids, "srv-1"));
        assert!(rule_covers_server("include", &ids, "srv-2"));
        assert!(!rule_covers_server("include", &ids, "srv-3"));
        // Empty include list covers nothing
        assert!(!rule_covers_server(
            "include",
            &Some("[]".to_string()),
            "srv-1"
        ));
    }

    #[test]
    fn test_rule_covers_server_exclude() {
        let ids = Some(serde_json::to_string(&vec!["srv-1"]).unwrap());
        assert!(!rule_covers_server("exclude", &ids, "srv-1"));
        assert!(rule_covers_server("exclude", &ids, "srv-2"));
        // Empty exclude list covers everything
        assert!(rule_covers_server(
            "exclude",
            &Some("[]".to_string()),
            "srv-1"
        ));
    }

    // ── event-driven rule type detection ──

    #[test]
    fn capability_grant_detected_is_event_driven_only() {
        assert!(EVENT_DRIVEN_RULE_TYPES.contains(&"capability_grant_detected"));
        assert!(!SECURITY_RULE_TYPES.contains(&"capability_grant_detected"));
        assert!(!SOURCE_IP_RULE_TYPES.contains(&"capability_grant_detected"));
    }

    // ── list_events ──

    use crate::test_utils::setup_test_db;
    use sea_orm::{ActiveModelTrait, Set};

    /// Helper: insert a test server into the database.
    async fn insert_test_server(db: &DatabaseConnection, id: &str, name: &str) {
        let now = Utc::now();
        server::ActiveModel {
            id: Set(id.to_string()),
            token_hash: Set(Some("hash".to_string())),
            token_prefix: Set(Some("prefix".to_string())),
            name: Set(name.to_string()),
            weight: Set(0),
            hidden: Set(false),
            capabilities: Set(0),
            protocol_version: Set(1),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert test server");
    }

    /// Helper: insert an alert rule into the database.
    async fn insert_test_rule(db: &DatabaseConnection, id: &str, name: &str) {
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set(id.to_string()),
            name: Set(name.to_string()),
            enabled: Set(true),
            rules_json: Set("[]".to_string()),
            trigger_mode: Set("always".to_string()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".to_string()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(db)
        .await
        .expect("insert test rule");
    }

    /// Helper: insert an alert state into the database.
    async fn insert_test_state(
        db: &DatabaseConnection,
        rule_id: &str,
        server_id: &str,
        resolved: bool,
        first_triggered_at: chrono::DateTime<Utc>,
        resolved_at: Option<chrono::DateTime<Utc>>,
        count: i32,
    ) {
        let now = Utc::now();
        alert_state::ActiveModel {
            id: NotSet,
            rule_id: Set(rule_id.to_string()),
            server_id: Set(server_id.to_string()),
            event_key: Set(String::new()),
            first_triggered_at: Set(first_triggered_at),
            last_notified_at: Set(now),
            count: Set(count),
            resolved: Set(resolved),
            resolved_at: Set(resolved_at),
            updated_at: Set(now),
        }
        .insert(db)
        .await
        .expect("insert test state");
    }

    #[tokio::test]
    async fn test_list_events_returns_aggregated_states() {
        let (db, _tmp) = setup_test_db().await;

        // Set up test data
        insert_test_server(&db, "srv-1", "Server Alpha").await;
        insert_test_server(&db, "srv-2", "Server Beta").await;
        insert_test_rule(&db, "rule-1", "CPU Alert").await;
        insert_test_rule(&db, "rule-2", "Memory Alert").await;

        let now = Utc::now();
        let earlier = now - Duration::hours(1);

        // Firing state (resolved=false) should appear first
        insert_test_state(&db, "rule-1", "srv-1", false, earlier, None, 3).await;
        // Resolved state should appear after firing
        insert_test_state(&db, "rule-2", "srv-2", true, earlier, Some(now), 1).await;

        let events = AlertService::list_events(&db, 20).await.unwrap();

        assert_eq!(events.len(), 2);

        // Firing events come first (ordered by resolved ASC)
        assert_eq!(events[0].status, "firing");
        assert_eq!(events[0].rule_name, "CPU Alert");
        assert_eq!(events[0].server_name, "Server Alpha");
        assert_eq!(events[0].count, 3);
        assert!(events[0].resolved_at.is_none());
        // event_at should be first_triggered_at for firing
        assert!(
            events[0]
                .event_at
                .contains(&earlier.format("%Y").to_string())
        );

        assert_eq!(events[1].status, "resolved");
        assert_eq!(events[1].rule_name, "Memory Alert");
        assert_eq!(events[1].server_name, "Server Beta");
        assert_eq!(events[1].count, 1);
        assert!(events[1].resolved_at.is_some());
    }

    #[tokio::test]
    async fn test_list_events_respects_limit() {
        let (db, _tmp) = setup_test_db().await;

        // Create 5 distinct servers and 5 rules to avoid UNIQUE(rule_id, server_id) conflict
        for i in 0..5 {
            insert_test_server(&db, &format!("srv-{i}"), &format!("Server {i}")).await;
            insert_test_rule(&db, &format!("rule-{i}"), &format!("Rule {i}")).await;
        }

        let now = Utc::now();

        // Insert 5 states, each with a different (rule_id, server_id) pair
        for i in 0..5 {
            let t = now - Duration::minutes(i as i64);
            insert_test_state(
                &db,
                &format!("rule-{i}"),
                &format!("srv-{i}"),
                false,
                t,
                None,
                1,
            )
            .await;
        }

        // Request only 3
        let events = AlertService::list_events(&db, 3).await.unwrap();
        assert_eq!(events.len(), 3);

        // Request all
        let events_all = AlertService::list_events(&db, 20).await.unwrap();
        assert_eq!(events_all.len(), 5);
    }

    #[tokio::test]
    async fn test_recovery_dispatches_resolved_notification() {
        use crate::entity::{notification, notification_group};
        use tokio::io::AsyncReadExt;

        let (db, _tmp) = setup_test_db().await;

        // Local webhook sink that captures the first inbound request.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind webhook sink");
        let port = listener.local_addr().unwrap().port();
        let _allow_loopback =
            crate::service::notification::NotificationService::allow_test_loopback_port(port);
        let (tx, rx) = tokio::sync::oneshot::channel::<String>();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                // Loopback delivers the small request in one or two reads.
                for _ in 0..8 {
                    match tokio::time::timeout(
                        std::time::Duration::from_millis(300),
                        socket.read(&mut chunk),
                    )
                    .await
                    {
                        Ok(Ok(0)) => break,
                        Ok(Ok(n)) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                let _ = socket.try_write(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            }
        });

        insert_test_server(&db, "srv-1", "Server Alpha").await;

        let now = Utc::now();
        notification::ActiveModel {
            id: Set("notif-1".to_string()),
            name: Set("Hook".to_string()),
            notify_type: Set("webhook".to_string()),
            config_json: Set(format!(
                r#"{{"url":"http://127.0.0.1:{port}/","method":"POST"}}"#
            )),
            enabled: Set(true),
            created_at: Set(now),
        }
        .insert(&db)
        .await
        .expect("insert notification");

        notification_group::ActiveModel {
            id: Set("grp-1".to_string()),
            name: Set("Group".to_string()),
            notification_ids_json: Set(r#"["notif-1"]"#.to_string()),
            created_at: Set(now),
        }
        .insert(&db)
        .await
        .expect("insert notification group");

        // Rule with a CPU threshold that cannot match (no records exist),
        // so check_server() is false and the recovery branch is taken.
        let rule = alert_rule::ActiveModel {
            id: Set("rule-1".to_string()),
            name: Set("CPU Alert".to_string()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"cpu","max":90.0}]"#.to_string()),
            trigger_mode: Set("always".to_string()),
            notification_group_id: Set(Some("grp-1".to_string())),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".to_string()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .expect("insert rule");

        // Seed the state as already triggered so evaluate_rule sees a
        // triggered→recovered transition.
        let state_manager = AlertStateManager::new();
        state_manager
            .admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
            .await
            .expect("seed triggered state");

        let (browser_tx, _) = tokio::sync::broadcast::channel(16);
        let agent_manager = AgentManager::new(browser_tx);
        let config = crate::config::AppConfig::default();

        AlertService::evaluate_rule(&db, &config, &agent_manager, &state_manager, &rule)
            .await
            .expect("evaluate_rule");

        let payload = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
            .await
            .expect("recovery notification was not dispatched within timeout")
            .expect("webhook sink dropped");

        assert!(
            payload.contains("resolved"),
            "recovery webhook payload should carry the resolved event, got: {payload}"
        );
        assert!(
            !state_manager.is_triggered("rule-1", "srv-1", ""),
            "state should be cleared after recovery"
        );
    }

    #[tokio::test]
    async fn test_alert_rearms_after_resolve_cycle() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "Server Alpha").await;
        insert_test_rule(&db, "rule-1", "CPU Alert").await;
        let rule = alert_rule::Entity::find_by_id("rule-1")
            .one(&db)
            .await
            .unwrap()
            .unwrap();

        let mgr = AlertStateManager::new();

        // First fire.
        mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
            .await
            .expect("first trigger");
        assert!(mgr.is_triggered("rule-1", "srv-1", ""));

        // Recover.
        mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", true)
            .await
            .expect("resolve");
        assert!(!mgr.is_triggered("rule-1", "srv-1", ""));

        // Re-arm: triggering again must NOT fail on the
        // UNIQUE(rule_id, server_id, event_key) constraint left by the resolved row.
        mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
            .await
            .expect("re-trigger after resolve must succeed");
        assert!(mgr.is_triggered("rule-1", "srv-1", ""));

        // Exactly one row, flipped back to firing.
        let rows = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq("rule-1"))
            .filter(alert_state::Column::ServerId.eq("srv-1"))
            .all(&db)
            .await
            .expect("query states");
        assert_eq!(rows.len(), 1, "no duplicate alert_state rows");
        assert!(!rows[0].resolved, "re-armed row should be firing again");
        assert!(
            rows[0].resolved_at.is_none(),
            "resolved_at cleared on re-arm"
        );
        assert_eq!(rows[0].count, 1, "count reset on re-arm");
    }

    // ── AlertRuleAction validator ──

    // ── validate_cover_type ──

    // ── AlertRuleAction serde round-trip ──

    // ── AlertService CRUD (DB-backed) ──

    #[tokio::test]
    async fn test_create_get_list_alert_rule() {
        let (db, _tmp) = setup_test_db().await;

        // Create a rule with metric items and an explicit server include list.
        let input = CreateAlertRule {
            name: "CPU".into(),
            rules: vec![AlertRuleItem {
                rule_type: "cpu".into(),
                min: Some(80.0),
                ..Default::default()
            }],
            trigger_mode: "always".into(),
            notification_group_id: None,
            cover_type: "include".into(),
            server_ids: Some(vec!["srv-1".into(), "srv-2".into()]),
            enabled: true,
            actions: vec![],
        };
        let created = AlertService::create(&db, input).await.expect("create");
        assert_eq!(created.name, "CPU");
        assert_eq!(created.cover_type, "include");
        assert!(created.actions_json.is_none());
        assert_eq!(
            created.server_ids_json.as_deref(),
            Some(r#"["srv-1","srv-2"]"#)
        );

        // get() returns the same row.
        let fetched = AlertService::get(&db, &created.id).await.expect("get");
        assert_eq!(fetched.id, created.id);

        // list() returns exactly one rule.
        let all = AlertService::list(&db).await.expect("list");
        assert_eq!(all.len(), 1);
    }

    #[tokio::test]
    async fn test_create_with_action_persists_actions_json() {
        let (db, _tmp) = setup_test_db().await;
        // A security rule plus a valid block_source_ip action serializes actions_json.
        let input = CreateAlertRule {
            name: "Brute".into(),
            rules: vec![AlertRuleItem {
                rule_type: "ssh_brute_force_detected".into(),
                ..Default::default()
            }],
            trigger_mode: "always".into(),
            notification_group_id: None,
            cover_type: "all".into(),
            server_ids: None,
            enabled: true,
            actions: vec![AlertRuleAction::BlockSourceIp {
                cover_type: "all".into(),
                server_ids_json: None,
                comment: None,
            }],
        };
        let created = AlertService::create(&db, input).await.expect("create");
        assert!(created.actions_json.is_some());
        assert!(created.actions_json.unwrap().contains("block_source_ip"));
    }

    #[tokio::test]
    async fn test_create_rejects_invalid_cover_type() {
        let (db, _tmp) = setup_test_db().await;
        // create() validates cover_type before touching the DB.
        let input = CreateAlertRule {
            name: "Bad".into(),
            rules: vec![],
            trigger_mode: "always".into(),
            notification_group_id: None,
            cover_type: "nope".into(),
            server_ids: None,
            enabled: true,
            actions: vec![],
        };
        let err = AlertService::create(&db, input)
            .await
            .expect_err("should reject");
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[tokio::test]
    async fn test_create_rejects_mixed_security_items() {
        let (db, _tmp) = setup_test_db().await;
        // Mixing a security rule with a metric rule is rejected by validate_alert_rule_items.
        let input = CreateAlertRule {
            name: "Mixed".into(),
            rules: vec![
                AlertRuleItem {
                    rule_type: "ssh_brute_force_detected".into(),
                    ..Default::default()
                },
                AlertRuleItem {
                    rule_type: "cpu".into(),
                    min: Some(50.0),
                    ..Default::default()
                },
            ],
            trigger_mode: "always".into(),
            notification_group_id: None,
            cover_type: "all".into(),
            server_ids: None,
            enabled: true,
            actions: vec![],
        };
        let err = AlertService::create(&db, input)
            .await
            .expect_err("should reject");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn test_get_not_found() {
        let (db, _tmp) = setup_test_db().await;
        // get() of a missing id maps to NotFound.
        let err = AlertService::get(&db, "missing")
            .await
            .expect_err("should be not found");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn test_update_all_fields() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_rule(&db, "rule-1", "Original").await;

        // Update every mutable field at once.
        let input = UpdateAlertRule {
            name: Some("Renamed".into()),
            rules: Some(vec![AlertRuleItem {
                rule_type: "memory".into(),
                min: Some(1000.0),
                ..Default::default()
            }]),
            trigger_mode: Some("once".into()),
            notification_group_id: Some(Some("grp-9".into())),
            cover_type: Some("exclude".into()),
            server_ids: Some(Some(vec!["srv-x".into()])),
            enabled: Some(false),
            actions: Some(vec![]),
        };
        let updated = AlertService::update(&db, "rule-1", input)
            .await
            .expect("update");
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.trigger_mode, "once");
        assert_eq!(updated.notification_group_id.as_deref(), Some("grp-9"));
        assert_eq!(updated.cover_type, "exclude");
        assert_eq!(updated.server_ids_json.as_deref(), Some(r#"["srv-x"]"#));
        assert!(!updated.enabled);
        assert!(updated.rules_json.contains("memory"));
        // Empty actions vector clears actions_json.
        assert!(updated.actions_json.is_none());
    }

    #[tokio::test]
    async fn test_update_clears_notification_group_and_server_ids() {
        let (db, _tmp) = setup_test_db().await;
        // Seed a rule that already has a group + include list.
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set("rule-1".into()),
            name: Set("R".into()),
            enabled: Set(true),
            rules_json: Set("[]".into()),
            trigger_mode: Set("always".into()),
            notification_group_id: Set(Some("grp".into())),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("include".into()),
            server_ids_json: Set(Some(r#"["a"]"#.into())),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        // Passing Some(None) clears nullable fields back to NULL.
        let input = UpdateAlertRule {
            name: None,
            rules: None,
            trigger_mode: None,
            notification_group_id: Some(None),
            cover_type: None,
            server_ids: Some(None),
            enabled: None,
            actions: None,
        };
        let updated = AlertService::update(&db, "rule-1", input)
            .await
            .expect("update");
        assert!(updated.notification_group_id.is_none());
        assert!(updated.server_ids_json.is_none());
    }

    #[tokio::test]
    async fn test_update_actions_validated_against_existing_rules() {
        let (db, _tmp) = setup_test_db().await;
        // Existing rule is a metric rule; adding block_source_ip must fail validation.
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set("rule-1".into()),
            name: Set("R".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"cpu","min":80.0}]"#.into()),
            trigger_mode: Set("always".into()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".into()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let input = UpdateAlertRule {
            name: None,
            rules: None,
            trigger_mode: None,
            notification_group_id: None,
            cover_type: None,
            server_ids: None,
            enabled: None,
            actions: Some(vec![AlertRuleAction::BlockSourceIp {
                cover_type: "all".into(),
                server_ids_json: None,
                comment: None,
            }]),
        };
        let err = AlertService::update(&db, "rule-1", input)
            .await
            .expect_err("should reject");
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[tokio::test]
    async fn test_update_rules_revalidates_existing_actions_when_actions_omitted() {
        let (db, _tmp) = setup_test_db().await;
        // Create a valid ssh_brute_force_detected rule with BlockSourceIp action.
        let created = AlertService::create(
            &db,
            CreateAlertRule {
                name: "SSH Brute Force".into(),
                rules: vec![AlertRuleItem {
                    rule_type: "ssh_brute_force_detected".into(),
                    ..Default::default()
                }],
                trigger_mode: "always".into(),
                notification_group_id: None,
                cover_type: "all".into(),
                server_ids: None,
                enabled: true,
                actions: vec![AlertRuleAction::BlockSourceIp {
                    cover_type: "all".into(),
                    server_ids_json: None,
                    comment: None,
                }],
            },
        )
        .await
        .expect("create rule");

        // Mutating rules to a metric rule (`cpu`) without specifying actions must fail.
        let cpu_err = AlertService::update(
            &db,
            &created.id,
            UpdateAlertRule {
                name: None,
                rules: Some(vec![AlertRuleItem {
                    rule_type: "cpu".into(),
                    min: Some(90.0),
                    ..Default::default()
                }]),
                trigger_mode: None,
                notification_group_id: None,
                cover_type: None,
                server_ids: None,
                enabled: None,
                actions: None,
            },
        )
        .await
        .expect_err("cpu rule with existing block_source_ip action must be rejected");
        assert!(matches!(cpu_err, AppError::Validation(_)));

        // Mutating rules to `ssh_new_ip_login` without specifying actions must also fail.
        let new_ip_err = AlertService::update(
            &db,
            &created.id,
            UpdateAlertRule {
                name: None,
                rules: Some(vec![AlertRuleItem {
                    rule_type: "ssh_new_ip_login".into(),
                    ..Default::default()
                }]),
                trigger_mode: None,
                notification_group_id: None,
                cover_type: None,
                server_ids: None,
                enabled: None,
                actions: None,
            },
        )
        .await
        .expect_err("ssh_new_ip_login rule with existing block_source_ip action must be rejected");
        assert!(matches!(new_ip_err, AppError::Validation(_)));

        // Mutating to another source-IP rule (`port_scan_detected`) while omitting actions succeeds.
        let updated = AlertService::update(
            &db,
            &created.id,
            UpdateAlertRule {
                name: None,
                rules: Some(vec![AlertRuleItem {
                    rule_type: "port_scan_detected".into(),
                    ..Default::default()
                }]),
                trigger_mode: None,
                notification_group_id: None,
                cover_type: None,
                server_ids: None,
                enabled: None,
                actions: None,
            },
        )
        .await
        .expect("port_scan_detected remains compatible with existing block_source_ip");
        assert!(updated.rules_json.contains("port_scan_detected"));
        assert!(updated.actions_json.is_some());

        // Mutating to `cpu` while explicitly clearing actions (`Some(vec![])`) succeeds.
        let cleared = AlertService::update(
            &db,
            &created.id,
            UpdateAlertRule {
                name: None,
                rules: Some(vec![AlertRuleItem {
                    rule_type: "cpu".into(),
                    min: Some(90.0),
                    ..Default::default()
                }]),
                trigger_mode: None,
                notification_group_id: None,
                cover_type: None,
                server_ids: None,
                enabled: None,
                actions: Some(vec![]),
            },
        )
        .await
        .expect("clearing actions allows switching to cpu");
        assert!(cleared.rules_json.contains("cpu"));
        assert!(cleared.actions_json.is_none());
    }

    #[tokio::test]
    async fn test_update_not_found() {
        let (db, _tmp) = setup_test_db().await;
        // Updating a missing rule surfaces NotFound from get().
        let input = UpdateAlertRule {
            name: Some("X".into()),
            rules: None,
            trigger_mode: None,
            notification_group_id: None,
            cover_type: None,
            server_ids: None,
            enabled: None,
            actions: None,
        };
        let err = AlertService::update(&db, "missing", input)
            .await
            .expect_err("should be not found");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn test_delete_removes_rule_and_states() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_rule(&db, "rule-1", "R").await;
        insert_test_server(&db, "srv-1", "S").await;
        let now = Utc::now();
        insert_test_state(&db, "rule-1", "srv-1", false, now, None, 1).await;

        AlertService::delete(&db, "rule-1").await.expect("delete");

        // Rule is gone.
        assert!(AlertService::get(&db, "rule-1").await.is_err());
        // Associated states are cleaned up.
        let remaining = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq("rule-1"))
            .all(&db)
            .await
            .unwrap();
        assert!(remaining.is_empty());
    }

    #[tokio::test]
    async fn test_delete_not_found() {
        let (db, _tmp) = setup_test_db().await;
        // Deleting a missing rule yields NotFound (rows_affected == 0).
        let err = AlertService::delete(&db, "missing")
            .await
            .expect_err("should be not found");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    // ── list_states ──

    #[tokio::test]
    async fn test_list_states_resolves_server_name_and_unknown() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_rule(&db, "rule-1", "R").await;
        insert_test_server(&db, "srv-known", "Known Server").await;
        let t = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
        // One state for a known server, one for a server that no longer exists.
        insert_test_state(&db, "rule-1", "srv-known", false, t, None, 2).await;
        insert_test_state(&db, "rule-1", "srv-gone", true, t, Some(t), 5).await;

        let states = AlertService::list_states(&db, "rule-1")
            .await
            .expect("list_states");
        assert_eq!(states.len(), 2);
        let known = states
            .iter()
            .find(|s| s.server_id == "srv-known")
            .expect("known present");
        assert_eq!(known.server_name, "Known Server");
        assert_eq!(known.count, 2);
        assert!(!known.resolved);
        let gone = states
            .iter()
            .find(|s| s.server_id == "srv-gone")
            .expect("gone present");
        // Missing server falls back to the "Unknown" placeholder.
        assert_eq!(gone.server_name, "Unknown");
        assert!(gone.resolved);
        assert!(gone.resolved_at.is_some());
    }

    #[tokio::test]
    async fn test_list_events_empty() {
        let (db, _tmp) = setup_test_db().await;
        // No alert_state rows yields an empty event list.
        let events = AlertService::list_events(&db, 10).await.expect("list");
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn test_list_events_unknown_rule_and_server_names() {
        let (db, _tmp) = setup_test_db().await;
        // A state whose rule/server rows are absent falls back to "Unknown".
        let t = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        insert_test_state(&db, "ghost-rule", "ghost-srv", false, t, None, 1).await;
        let events = AlertService::list_events(&db, 10).await.expect("list");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].rule_name, "Unknown");
        assert_eq!(events[0].server_name, "Unknown");
        assert_eq!(events[0].status, "firing");
    }

    #[tokio::test]
    async fn test_list_events_resolved_without_resolved_at_falls_back() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_rule(&db, "rule-1", "R").await;
        insert_test_server(&db, "srv-1", "S").await;
        let first = Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap();
        // resolved=true but resolved_at=None => event_at uses first_triggered_at.
        insert_test_state(&db, "rule-1", "srv-1", true, first, None, 1).await;
        let events = AlertService::list_events(&db, 10).await.expect("list");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, "resolved");
        assert!(events[0].resolved_at.is_none());
        assert!(events[0].event_at.starts_with("2026-03-04"));
    }

    // ── rule_covers_server: invalid cover_type defaults to all ──

    #[test]
    fn test_rule_covers_server_unknown_type_defaults_all() {
        // An unrecognized cover_type falls through to the "all" arm.
        assert!(rule_covers_server("garbage", &None, "srv-1"));
    }

    // ── latest_record_time (shared RecordService reader) ──

    // ── check_threshold (DB-backed) ──

    // ── check_expiration ──

    // ── check_network_latency ──

    // ── check_network_packet_loss ──

    // ── check_transfer_cycle (deterministic branches) ──

    // ── check_server (AND semantics + offline) ──

    #[tokio::test]
    async fn test_check_server_and_logic_short_circuits() {
        let (db, _tmp) = setup_test_db().await;
        let (browser_tx, _) = tokio::sync::broadcast::channel(8);
        let agent_manager = AgentManager::new(browser_tx);
        // First item (cpu) cannot match (no records) so AND logic returns false
        // even though the offline item would match.
        let items = vec![
            AlertRuleItem {
                rule_type: "cpu".into(),
                min: Some(80.0),
                ..Default::default()
            },
            AlertRuleItem {
                rule_type: "offline".into(),
                duration: Some(1),
                ..Default::default()
            },
        ];
        assert!(
            !AlertService::check_server_at(&db, &agent_manager, &items, "srv-1", None, Utc::now())
                .await
        );
    }

    // ── AlertStateManager: load_from_db / transactional admission ──

    #[tokio::test]
    async fn test_load_from_db_only_unresolved() {
        let (db, _tmp) = setup_test_db().await;
        let t = Utc.with_ymd_and_hms(2026, 2, 2, 2, 2, 2).unwrap();
        // One firing, one resolved row. Only the firing one is loaded into cache.
        insert_test_state(&db, "rule-1", "srv-1", false, t, None, 3).await;
        insert_test_state(&db, "rule-2", "srv-2", true, t, Some(t), 1).await;

        let mgr = AlertStateManager::load_from_db(&db).await.expect("load");
        assert!(mgr.is_triggered("rule-1", "srv-1", ""));
        assert!(!mgr.is_triggered("rule-2", "srv-2", ""));
        let info = mgr.get_info("rule-1", "srv-1", "").expect("info");
        assert_eq!(info.count, 3);
    }

    #[tokio::test]
    async fn test_admission_increments_existing() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "Server Alpha").await;
        insert_test_rule(&db, "rule-1", "CPU Alert").await;
        let rule = alert_rule::Entity::find_by_id("rule-1")
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let mgr = AlertStateManager::new();
        // First trigger inserts count=1.
        mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
            .await
            .expect("first");
        // Second trigger increments the existing cache entry and DB row.
        mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
            .await
            .expect("second");

        let info = mgr.get_info("rule-1", "srv-1", "").expect("info");
        assert_eq!(info.count, 2);
        let row = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq("rule-1"))
            .filter(alert_state::Column::ServerId.eq("srv-1"))
            .one(&db)
            .await
            .unwrap()
            .expect("row");
        assert_eq!(row.count, 2);
        assert!(!row.resolved);
    }

    #[tokio::test]
    async fn test_suppressed_alert_poll_preserves_notification_deadline() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "Server Alpha").await;
        insert_test_rule(&db, "rule-1", "CPU Alert").await;
        let rule = alert_rule::Entity::find_by_id("rule-1")
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let last_notification = Utc::now() - Duration::minutes(4);
        insert_test_state(&db, "rule-1", "srv-1", false, last_notification, None, 1).await;
        alert_state::Entity::update_many()
            .col_expr(
                alert_state::Column::LastNotifiedAt,
                Expr::value(last_notification),
            )
            .exec(&db)
            .await
            .unwrap();
        let mgr = AlertStateManager::load_from_db(&db).await.unwrap();

        assert!(
            !mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
                .await
                .unwrap(),
            "a poll within five minutes must remain suppressed"
        );
        let row = alert_state::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(
            row.count, 2,
            "suppressed polls retain evaluation bookkeeping"
        );
        assert_eq!(
            row.last_notified_at, last_notification,
            "suppressed polls must not postpone the next notification"
        );
        assert_eq!(
            mgr.get_info("rule-1", "srv-1", "")
                .unwrap()
                .last_notified_at,
            last_notification,
            "the cache must retain the same notification deadline"
        );

        // Advance the persisted deadline without waiting five real minutes.
        let expired_notification = Utc::now() - Duration::minutes(6);
        alert_state::Entity::update_many()
            .col_expr(
                alert_state::Column::LastNotifiedAt,
                Expr::value(expired_notification),
            )
            .exec(&db)
            .await
            .unwrap();
        assert!(
            mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
                .await
                .unwrap(),
            "a persistent condition becomes eligible after the original debounce window"
        );
        let row = alert_state::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(row.count, 3);
        assert!(row.last_notified_at > expired_notification);
        assert_eq!(
            mgr.get_info("rule-1", "srv-1", "")
                .unwrap()
                .last_notified_at,
            row.last_notified_at
        );
    }

    #[tokio::test]
    async fn test_resolution_admission_persists_and_clears_cache() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "Server Alpha").await;
        insert_test_rule(&db, "rule-1", "CPU Alert").await;
        let rule = alert_rule::Entity::find_by_id("rule-1")
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let mgr = AlertStateManager::new();
        mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", false)
            .await
            .expect("trigger");
        mgr.admit_alert_transition(&db, &rule, "srv-1", "Server Alpha", true)
            .await
            .expect("resolve");

        // Cache cleared.
        assert!(!mgr.is_triggered("rule-1", "srv-1", ""));
        // DB row flipped to resolved with resolved_at populated.
        let row = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq("rule-1"))
            .filter(alert_state::Column::ServerId.eq("srv-1"))
            .one(&db)
            .await
            .unwrap()
            .expect("row");
        assert!(row.resolved);
        assert!(row.resolved_at.is_some());
    }

    // ── evaluate_all: skips fully event-driven rules ──

    #[tokio::test]
    async fn test_evaluate_all_skips_event_driven_rules() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "S").await;
        // A rule whose only item is ip_changed must NOT be evaluated by the poller,
        // so no alert_state row is created for it.
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set("rule-ev".into()),
            name: Set("IP".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"ip_changed"}]"#.into()),
            trigger_mode: Set("always".into()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".into()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let (browser_tx, _) = tokio::sync::broadcast::channel(8);
        let agent_manager = AgentManager::new(browser_tx);
        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();

        AlertService::evaluate_all(&db, &config, &agent_manager, &state_manager)
            .await
            .expect("evaluate_all");
        assert!(!state_manager.is_triggered("rule-ev", "srv-1", ""));
        let states = alert_state::Entity::find().all(&db).await.unwrap();
        assert!(states.is_empty());
    }

    #[tokio::test]
    async fn test_evaluate_all_fires_offline_rule() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "S").await;
        // An offline rule (no notification group) over an offline server with no
        // records should fire and create a triggered alert_state.
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set("rule-off".into()),
            name: Set("Offline".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"offline","duration":1}]"#.into()),
            trigger_mode: Set("always".into()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".into()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let (browser_tx, _) = tokio::sync::broadcast::channel(8);
        let agent_manager = AgentManager::new(browser_tx);
        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();

        AlertService::evaluate_all(&db, &config, &agent_manager, &state_manager)
            .await
            .expect("evaluate_all");
        // Server is not connected => offline => triggered.
        assert!(state_manager.is_triggered("rule-off", "srv-1", ""));
    }

    // ── check_event_rules ──

    #[tokio::test]
    async fn test_check_event_rules_no_matching_event() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "S").await;
        // Rule listens for ip_changed; firing a different event must not trigger it.
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set("rule-ip".into()),
            name: Set("IP".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"ip_changed"}]"#.into()),
            trigger_mode: Set("always".into()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".into()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();
        AlertService::check_event_rules(&db, &config, &state_manager, "srv-1", "ssh_new_ip_login")
            .await
            .expect("check_event_rules");
        assert!(!state_manager.is_triggered("rule-ip", "srv-1", ""));
    }

    #[tokio::test]
    async fn test_check_event_rules_matching_event_fires() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "S").await;
        // Rule listens for ip_changed and covers all servers; firing ip_changed triggers it.
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set("rule-ip".into()),
            name: Set("IP".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"ip_changed"}]"#.into()),
            trigger_mode: Set("always".into()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".into()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();
        AlertService::check_event_rules(&db, &config, &state_manager, "srv-1", "ip_changed")
            .await
            .expect("check_event_rules");
        assert!(state_manager.is_triggered("rule-ip", "srv-1", ""));
    }

    #[tokio::test]
    async fn test_check_event_rules_skips_uncovered_server() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "S").await;
        // Rule only covers srv-other via include; an event for srv-1 must be skipped.
        let now = Utc::now();
        alert_rule::ActiveModel {
            id: Set("rule-ip".into()),
            name: Set("IP".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"ip_changed"}]"#.into()),
            trigger_mode: Set("always".into()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("include".into()),
            server_ids_json: Set(Some(r#"["srv-other"]"#.into())),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();
        AlertService::check_event_rules(&db, &config, &state_manager, "srv-1", "ip_changed")
            .await
            .expect("check_event_rules");
        assert!(!state_manager.is_triggered("rule-ip", "srv-1", ""));
    }

    #[tokio::test]
    async fn test_batched_prefetch_parity_across_all_metric_types() {
        use crate::entity::maintenance;

        let (db, _tmp) = setup_test_db().await;
        let now = Utc::now();

        // Seed 4 servers with distinct states:
        // - srv-fire: triggers offline (stale record), latency, packet_loss, monthly transfer, billing transfer, legacy expiration
        // - srv-ok: healthy across all metrics (recent record, low latency/loss, low traffic, far expiry)
        // - srv-maint: would trigger all metrics, but suppressed by active maintenance window
        // - srv-null-lat: only NULL avg_latency probe rows -> latency must NOT fire, packet_loss fires if >= threshold
        for (id, name, exp_days) in [
            ("srv-fire", "Fire", 2i64),
            ("srv-ok", "Ok", 60i64),
            ("srv-maint", "Maint", 2i64),
            ("srv-null-lat", "NullLat", 60i64),
        ] {
            server::ActiveModel {
                id: Set(id.to_string()),
                token_hash: Set(Some("hash".to_string())),
                token_prefix: Set(Some("pfx".to_string())),
                name: Set(name.to_string()),
                weight: Set(0),
                hidden: Set(false),
                capabilities: Set(0),
                protocol_version: Set(1),
                billing_cycle: Set(Some("monthly".to_string())),
                expired_at: Set(Some(now + Duration::days(exp_days))),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
        }

        // Active maintenance window covering srv-maint only
        maintenance::ActiveModel {
            id: Set("m-1".into()),
            title: Set("Maint".into()),
            description: Set(None),
            start_at: Set(now - Duration::hours(1)),
            end_at: Set(now + Duration::hours(1)),
            server_ids_json: Set(Some(r#"["srv-maint"]"#.into())),
            is_public: Set(false),
            active: Set(true),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        // Records: srv-fire and srv-maint stale (10m ago), srv-ok and srv-null-lat fresh (10s ago)
        for (sid, ts) in [
            ("srv-fire", now - Duration::minutes(10)),
            ("srv-maint", now - Duration::minutes(10)),
            ("srv-ok", now - Duration::seconds(10)),
            ("srv-null-lat", now - Duration::seconds(10)),
        ] {
            record::ActiveModel {
                server_id: Set(sid.into()),
                time: Set(ts),
                cpu: Set(10.0),
                mem_used: Set(100),
                swap_used: Set(0),
                disk_used: Set(100),
                net_in_speed: Set(0),
                net_out_speed: Set(0),
                net_in_transfer: Set(0),
                net_out_transfer: Set(0),
                load1: Set(0.1),
                load5: Set(0.1),
                load15: Set(0.1),
                tcp_conn: Set(1),
                udp_conn: Set(1),
                process_count: Set(10),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
        }

        // Network probes within last 10m
        for (sid, avg_lat, loss) in [
            ("srv-fire", Some(250.0), 0.25),
            ("srv-maint", Some(250.0), 0.25),
            ("srv-ok", Some(20.0), 0.0),
            ("srv-null-lat", None, 0.30),
        ] {
            network_probe_record::ActiveModel {
                server_id: Set(sid.into()),
                target_id: Set("tgt-1".into()),
                avg_latency: Set(avg_lat),
                min_latency: Set(avg_lat),
                max_latency: Set(avg_lat),
                packet_loss: Set(loss),
                packet_sent: Set(10),
                packet_received: Set(10),
                timestamp: Set(now - Duration::minutes(1)),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
        }

        // Traffic: today hourly + yesterday daily
        let hour_str = now.format("%Y-%m-%d %H:00:00").to_string();
        for (sid, bytes) in [
            ("srv-fire", 600_000i64),
            ("srv-maint", 600_000i64),
            ("srv-ok", 10_000i64),
        ] {
            db.execute(Statement::from_sql_and_values(
                DatabaseBackend::Sqlite,
                "INSERT INTO traffic_hourly (server_id, hour, bytes_in, bytes_out) VALUES (?, ?, ?, ?)",
                [sid.into(), hour_str.clone().into(), bytes.into(), bytes.into()],
            ))
            .await
            .unwrap();
        }

        for (id, rules_json) in [
            ("r-off", r#"[{"rule_type":"offline","duration":300}]"#),
            ("r-lat", r#"[{"rule_type":"network_latency","min":200.0}]"#),
            (
                "r-loss",
                r#"[{"rule_type":"network_packet_loss","min":20.0}]"#,
            ),
            (
                "r-tx-month",
                r#"[{"rule_type":"transfer_all_cycle","cycle_interval":"month","cycle_limit":1000000}]"#,
            ),
            (
                "r-tx-bill",
                r#"[{"rule_type":"transfer_all_cycle","cycle_interval":"billing","cycle_limit":1000000}]"#,
            ),
            ("r-exp", r#"[{"rule_type":"expiration","duration":7}]"#),
        ] {
            alert_rule::ActiveModel {
                id: Set(id.into()),
                name: Set(id.into()),
                enabled: Set(true),
                rules_json: Set(rules_json.into()),
                trigger_mode: Set("once".into()),
                notification_group_id: Set(None),
                fail_trigger_tasks: Set(None),
                recover_trigger_tasks: Set(None),
                cover_type: Set("all".into()),
                server_ids_json: Set(None),
                actions_json: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
            }
            .insert(&db)
            .await
            .unwrap();
        }

        let (browser_tx, _) = tokio::sync::broadcast::channel(16);
        let agent_manager = AgentManager::new(browser_tx);
        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();

        AlertService::evaluate_all_at(&db, &config, &agent_manager, &state_manager, now)
            .await
            .expect("evaluate_all_at");

        // srv-fire triggers all 6 rules
        for r in [
            "r-off",
            "r-lat",
            "r-loss",
            "r-tx-month",
            "r-tx-bill",
            "r-exp",
        ] {
            assert!(
                state_manager.is_triggered(r, "srv-fire", ""),
                "expected {r} to trigger for srv-fire"
            );
            assert!(
                !state_manager.is_triggered(r, "srv-ok", ""),
                "expected {r} NOT to trigger for srv-ok"
            );
            assert!(
                !state_manager.is_triggered(r, "srv-maint", ""),
                "expected {r} suppressed by maintenance for srv-maint"
            );
        }
        // srv-null-lat has NULL avg_latency (must not fire r-lat) and 30% packet_loss (must fire r-loss)
        assert!(!state_manager.is_triggered("r-lat", "srv-null-lat", ""));
        assert!(state_manager.is_triggered("r-loss", "srv-null-lat", ""));
    }

    #[tokio::test]
    async fn test_batched_alert_notifications_dispatch_concurrently() {
        use axum::{Router, routing::post};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (db, _tmp) = setup_test_db().await;
        let now = Utc::now();

        let delivered = Arc::new(AtomicUsize::new(0));
        let delivered_c = Arc::clone(&delivered);
        let app = Router::new().route(
            "/hook",
            post(move |_body: String| {
                let c = Arc::clone(&delivered_c);
                async move {
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    c.fetch_add(1, Ordering::Relaxed);
                    "ok"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _guard = NotificationService::allow_test_loopback_port(port);
        let srv_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        for i in 0..2 {
            crate::entity::notification::ActiveModel {
                id: Set(format!("n-{i}")),
                name: Set(format!("Hook {i}")),
                notify_type: Set("webhook".into()),
                config_json: Set(format!(
                    r#"{{"url":"http://127.0.0.1:{port}/hook","method":"POST"}}"#
                )),
                enabled: Set(true),
                created_at: Set(now),
            }
            .insert(&db)
            .await
            .unwrap();
        }
        crate::entity::notification_group::ActiveModel {
            id: Set("grp-conc".into()),
            name: Set("Conc Group".into()),
            notification_ids_json: Set(r#"["n-0","n-1"]"#.into()),
            created_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        for i in 0..8 {
            insert_test_server(&db, &format!("srv-{i}"), &format!("S{i}")).await;
        }
        alert_rule::ActiveModel {
            id: Set("rule-conc".into()),
            name: Set("Offline".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"offline","duration":60}]"#.into()),
            trigger_mode: Set("once".into()),
            notification_group_id: Set(Some("grp-conc".into())),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".into()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let (browser_tx, _) = tokio::sync::broadcast::channel(16);
        let agent_manager = AgentManager::new(browser_tx);
        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();

        let t0 = std::time::Instant::now();
        AlertService::evaluate_all_at(&db, &config, &agent_manager, &state_manager, now)
            .await
            .expect("evaluate_all_at");
        let elapsed = t0.elapsed();

        srv_handle.abort();
        assert_eq!(delivered.load(Ordering::Relaxed), 16);
        // Sequential would take >= 16 * 150ms = 2400ms; concurrent batch finishes in ~150-300ms.
        assert!(
            elapsed < std::time::Duration::from_millis(1200),
            "expected concurrent notification fan-out, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn test_expiration_only_rule_with_some_renewal_state_no_occurrence_respects_maintenance()
    {
        use crate::entity::maintenance;

        let (db, _tmp) = setup_test_db().await;
        let now = Utc::now();

        // Server initialized via renewal::apply_initial (renewal_state: Some(...), occurrence_id: None)
        // takes the LegacyFallback path even though renewal_state is Some.
        let legacy_renewal_json = serde_json::json!({
            "enabled": false,
            "deadline_origin": "confirmed",
            "anchor_day": null,
            "occurrence_id": null,
            "billing_timezone": "UTC",
            "confirmed_expired_at": (now + Duration::days(2)).to_rfc3339(),
        })
        .to_string();

        for (id, name) in [("srv-maint-exp", "MaintExp"), ("srv-fire-exp", "FireExp")] {
            server::ActiveModel {
                id: Set(id.to_string()),
                token_hash: Set(Some("hash".to_string())),
                token_prefix: Set(Some("pfx".to_string())),
                name: Set(name.to_string()),
                weight: Set(0),
                hidden: Set(false),
                capabilities: Set(0),
                protocol_version: Set(1),
                expired_at: Set(Some(now + Duration::days(2))),
                renewal_state: Set(Some(legacy_renewal_json.clone())),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(&db)
            .await
            .unwrap();
        }

        // Active maintenance window covering srv-maint-exp only.
        maintenance::ActiveModel {
            id: Set("m-exp".into()),
            title: Set("Exp Maint".into()),
            description: Set(None),
            start_at: Set(now - Duration::hours(1)),
            end_at: Set(now + Duration::hours(1)),
            server_ids_json: Set(Some(r#"["srv-maint-exp"]"#.into())),
            is_public: Set(false),
            active: Set(true),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        // ONLY an expiration rule is enabled.
        alert_rule::ActiveModel {
            id: Set("r-exp-only".into()),
            name: Set("Exp Only".into()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"expiration","duration":7}]"#.into()),
            trigger_mode: Set("once".into()),
            notification_group_id: Set(None),
            fail_trigger_tasks: Set(None),
            recover_trigger_tasks: Set(None),
            cover_type: Set("all".into()),
            server_ids_json: Set(None),
            actions_json: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db)
        .await
        .unwrap();

        let (browser_tx, _) = tokio::sync::broadcast::channel(16);
        let agent_manager = AgentManager::new(browser_tx);
        let state_manager = AlertStateManager::new();
        let config = crate::config::AppConfig::default();

        AlertService::evaluate_all_at(&db, &config, &agent_manager, &state_manager, now)
            .await
            .expect("evaluate_all_at");

        assert!(
            !state_manager.is_triggered("r-exp-only", "srv-maint-exp", ""),
            "legacy-fallback expiration server in maintenance must be suppressed even when renewal_state is Some with occurrence_id=None"
        );
        assert!(
            state_manager.is_triggered("r-exp-only", "srv-fire-exp", ""),
            "non-maintenance legacy-fallback expiration server must still trigger"
        );
    }
}
