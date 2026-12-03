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
        let mut model: alert_rule::ActiveModel = existing.into();

        if let Some(name) = input.name {
            model.name = Set(name);
        }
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
        let mut needs_recent_records = false;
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
            if !needs_recent_records
                && items
                    .iter()
                    .any(|item| is_threshold_rule_type(&item.rule_type))
            {
                needs_recent_records = true;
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

        let active_firing: HashSet<(String, String)> = alert_state::Entity::find()
            .filter(alert_state::Column::Resolved.eq(false))
            .filter(alert_state::Column::EventKey.eq(""))
            .all(db)
            .await?
            .into_iter()
            .map(|state| (state.rule_id, state.server_id))
            .collect();

        let recent_records = if needs_recent_records {
            Some(RecordService::query_recent_all(db, Duration::minutes(10)).await?)
        } else {
            None
        };

        let mut changed = Vec::new();
        for (rule, items) in &active_rules {
            match Self::evaluate_rule_with_context(
                db,
                config,
                agent_manager,
                state_manager,
                rule,
                items,
                &all_servers,
                &active_firing,
                recent_records.as_ref(),
                now,
            )
            .await
            {
                Ok(mut servers) => changed.append(&mut servers),
                Err(e) => tracing::error!("Error evaluating alert rule '{}': {e}", rule.name),
            }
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
        let active_firing: HashSet<(String, String)> = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq(&rule.id))
            .filter(alert_state::Column::Resolved.eq(false))
            .filter(alert_state::Column::EventKey.eq(""))
            .all(db)
            .await?
            .into_iter()
            .map(|state| (state.rule_id, state.server_id))
            .collect();
        let recent_records = if items
            .iter()
            .any(|item| is_threshold_rule_type(&item.rule_type))
        {
            Some(RecordService::query_recent_all(db, Duration::minutes(10)).await?)
        } else {
            None
        };
        Self::evaluate_rule_with_context(
            db,
            config,
            agent_manager,
            state_manager,
            rule,
            &items,
            &all_servers,
            &active_firing,
            recent_records.as_ref(),
            Utc::now(),
        )
        .await
        .map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    async fn evaluate_rule_with_context(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        agent_manager: &AgentManager,
        state_manager: &AlertStateManager,
        rule: &alert_rule::Model,
        items: &[AlertRuleItem],
        all_servers: &[server::Model],
        active_firing: &HashSet<(String, String)>,
        recent_records: Option<&HashMap<String, Vec<record::Model>>>,
        now: chrono::DateTime<Utc>,
    ) -> Result<Vec<String>, AppError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let servers = filter_covered_servers(all_servers, &rule.cover_type, &rule.server_ids_json);

        let mut changed = Vec::new();
        for srv in servers {
            if items.iter().any(|item| item.rule_type == "expiration")
                && !items
                    .iter()
                    .any(|item| EVENT_DRIVEN_RULE_TYPES.contains(&item.rule_type.as_str()))
            {
                let other: Vec<_> = items
                    .iter()
                    .filter(|item| item.rule_type != "expiration")
                    .cloned()
                    .collect();
                let matched =
                    Self::check_server_at(db, agent_manager, &other, &srv.id, recent_records, now)
                        .await;
                if let Some(outcome) = crate::service::renewal_reminders::evaluate(
                    db,
                    state_manager,
                    rule,
                    &srv.id,
                    items,
                    matched,
                    now,
                )
                .await?
                {
                    if !matches!(outcome, crate::service::renewal_reminders::Outcome::Silent) {
                        changed.push(srv.id.clone());
                    }
                    match outcome {
                        crate::service::renewal_reminders::Outcome::Triggered => {
                            Self::notify_triggered(db, config, rule, &srv.id, &srv.name, now).await
                        }
                        crate::service::renewal_reminders::Outcome::Resolved => {
                            Self::handle_resolved(db, config, rule, &srv.id, &srv.name).await
                        }
                        crate::service::renewal_reminders::Outcome::Silent
                        | crate::service::renewal_reminders::Outcome::Superseded => {}
                    }
                    continue;
                }
            }
            let triggered =
                Self::check_server_at(db, agent_manager, items, &srv.id, recent_records, now).await;

            if triggered {
                if MaintenanceService::is_in_maintenance(db, &srv.id)
                    .await
                    .unwrap_or(false)
                {
                    tracing::debug!(
                        "Skipping alert '{}' for server '{}': in maintenance",
                        rule.name,
                        srv.name
                    );
                    continue;
                }
                Self::handle_triggered(db, config, state_manager, rule, &srv.id, &srv.name).await?;
            } else if (state_manager.is_triggered(&rule.id, &srv.id, "")
                || active_firing.contains(&(rule.id.clone(), srv.id.clone())))
                && state_manager
                    .admit_alert_transition(db, rule, &srv.id, &srv.name, true)
                    .await?
            {
                tracing::info!("Alert '{}' resolved for server '{}'", rule.name, srv.name);
                Self::handle_resolved(db, config, rule, &srv.id, &srv.name).await;
            }
        }

        Ok(changed)
    }

    #[cfg(test)]
    async fn check_server(
        db: &DatabaseConnection,
        agent_manager: &AgentManager,
        items: &[AlertRuleItem],
        server_id: &str,
    ) -> bool {
        Self::check_server_at(db, agent_manager, items, server_id, None, Utc::now()).await
    }

    async fn check_server_at(
        db: &DatabaseConnection,
        agent_manager: &AgentManager,
        items: &[AlertRuleItem],
        server_id: &str,
        recent_records: Option<&HashMap<String, Vec<record::Model>>>,
        now: chrono::DateTime<Utc>,
    ) -> bool {
        for item in items {
            let matched = match item.rule_type.as_str() {
                "offline" => {
                    let duration = item.duration.unwrap_or(60) as u64;
                    !agent_manager.is_online(server_id) && {
                        match RecordService::latest_record_time(db, server_id)
                            .await
                            .ok()
                            .flatten()
                        {
                            Some(last) => {
                                let elapsed = (Utc::now() - last).num_seconds().max(0) as u64;
                                elapsed >= duration
                            }
                            None => true,
                        }
                    }
                }
                "transfer_in_cycle" | "transfer_out_cycle" | "transfer_all_cycle" => {
                    check_transfer_cycle(db, server_id, item).await
                }
                "expiration" => check_expiration_at(db, server_id, item, now).await,
                "network_latency" => check_network_latency(db, server_id, item).await,
                "network_packet_loss" => check_network_packet_loss(db, server_id, item).await,
                _ => match recent_records {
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

    async fn handle_triggered(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        state_manager: &AlertStateManager,
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
    ) -> Result<(), AppError> {
        let should_notify = state_manager
            .admit_alert_transition(db, rule, server_id, server_name, false)
            .await?;
        if should_notify {
            Self::notify_triggered(db, config, rule, server_id, server_name, Utc::now()).await;
        }
        Ok(())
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
            let ctx = NotifyContext {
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
            };
            if let Err(e) = NotificationService::send_group(db, config, group_id, &ctx).await {
                tracing::error!("Failed to send alert notification: {e}");
            }
        }
    }

    /// Send a recovery notification when an alert transitions back to normal.
    ///
    /// This branch is edge-triggered: `evaluate_rule` only reaches it on the
    /// committed triggered→recovered transition (atomic admission clears the state),
    /// so no debounce is needed. Notification failures are logged, never
    /// propagated, so a flaky channel cannot block alert-state bookkeeping.
    async fn handle_resolved(
        db: &DatabaseConnection,
        config: &crate::config::AppConfig,
        rule: &alert_rule::Model,
        server_id: &str,
        server_name: &str,
    ) {
        let Some(ref group_id) = rule.notification_group_id else {
            return;
        };
        let ctx = NotifyContext {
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
        };
        if let Err(e) = NotificationService::send_group(db, config, group_id, &ctx).await {
            tracing::error!("Failed to send alert recovery notification: {e}");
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

#[cfg(test)]
async fn resolve_servers(
    db: &DatabaseConnection,
    cover_type: &str,
    server_ids_json: &Option<String>,
) -> Result<Vec<server::Model>, AppError> {
    match cover_type {
        "include" => {
            let ids: Vec<String> = server_ids_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            if ids.is_empty() {
                return Ok(vec![]);
            }
            Ok(server::Entity::find()
                .filter(server::Column::Id.is_in(ids))
                .all(db)
                .await?)
        }
        "exclude" => {
            let ids: Vec<String> = server_ids_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            if ids.is_empty() {
                return Ok(server::Entity::find().all(db).await?);
            }
            Ok(server::Entity::find()
                .filter(server::Column::Id.is_not_in(ids))
                .all(db)
                .await?)
        }
        _ => Ok(server::Entity::find().all(db).await?),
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

/// Check if a server's `expired_at` is within N days of now (or already expired).
/// `item.duration` = days threshold (default 7). Triggers if expired_at is set and
/// expires within that many days.
#[cfg(test)]
async fn check_expiration(db: &DatabaseConnection, server_id: &str, item: &AlertRuleItem) -> bool {
    check_expiration_at(db, server_id, item, Utc::now()).await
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
/// Pure helper: evaluate whether a single metric value exceeds the threshold
/// defined by `min` and `max` bounds, using the same logic as `check_threshold`.
/// Returns `true` when the value falls within the alerting range.
fn evaluate_threshold(value: f64, min: Option<f64>, max: Option<f64>) -> bool {
    match (min, max) {
        (Some(min), Some(max)) => value >= min && value <= max,
        (Some(min), None) => value >= min,
        (None, Some(max)) => value >= max,
        (None, None) => false,
    }
}

#[cfg(test)]
/// Pure helper: given `exceeded_count` out of `total` samples, return whether
/// the 70 % majority threshold is met (same rule used in `check_threshold`).
fn majority_exceeded(exceeded_count: usize, total: usize) -> bool {
    if total == 0 {
        return false;
    }
    exceeded_count as f64 / total as f64 >= 0.7
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::record;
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

    // ── T2-1: threshold above ──

    #[test]
    fn test_threshold_above() {
        // min = Some(80.0), max = None  =>  triggers when value >= 80
        assert!(
            evaluate_threshold(90.0, Some(80.0), None),
            "90 >= 80 should trigger"
        );
        assert!(
            evaluate_threshold(80.0, Some(80.0), None),
            "80 >= 80 should trigger (boundary)"
        );
        assert!(
            !evaluate_threshold(79.9, Some(80.0), None),
            "79.9 < 80 should NOT trigger"
        );
    }

    // ── T2-2: threshold below ──

    #[test]
    fn test_threshold_below() {
        // min = None, max = Some(20.0)  =>  triggers when value >= 20
        // NOTE: in the codebase, (None, Some(max)) means value >= max,
        // which is "above max". This test verifies that exact semantic.
        assert!(
            evaluate_threshold(25.0, None, Some(20.0)),
            "25 >= 20 should trigger"
        );
        assert!(
            evaluate_threshold(20.0, None, Some(20.0)),
            "20 >= 20 should trigger (boundary)"
        );
        assert!(
            !evaluate_threshold(19.0, None, Some(20.0)),
            "19 < 20 should NOT trigger"
        );
    }

    #[test]
    fn test_threshold_range() {
        // Both min and max set  =>  triggers when min <= value <= max
        assert!(
            evaluate_threshold(50.0, Some(40.0), Some(60.0)),
            "50 in [40, 60] should trigger"
        );
        assert!(
            evaluate_threshold(40.0, Some(40.0), Some(60.0)),
            "40 at lower boundary should trigger"
        );
        assert!(
            evaluate_threshold(60.0, Some(40.0), Some(60.0)),
            "60 at upper boundary should trigger"
        );
        assert!(
            !evaluate_threshold(39.0, Some(40.0), Some(60.0)),
            "39 below range should NOT trigger"
        );
        assert!(
            !evaluate_threshold(61.0, Some(40.0), Some(60.0)),
            "61 above range should NOT trigger"
        );
    }

    #[test]
    fn test_threshold_no_bounds() {
        // Neither min nor max  =>  never triggers
        assert!(
            !evaluate_threshold(50.0, None, None),
            "no bounds should never trigger"
        );
    }

    // ── T2-3: majority calculation ──

    #[test]
    fn test_majority_exceeded() {
        assert!(majority_exceeded(7, 10), "7/10 = 70% should meet threshold");
        assert!(majority_exceeded(8, 10), "8/10 = 80% should meet threshold");
        assert!(
            !majority_exceeded(6, 10),
            "6/10 = 60% should NOT meet threshold"
        );
        assert!(!majority_exceeded(0, 10), "0/10 should NOT meet threshold");
        assert!(
            !majority_exceeded(0, 0),
            "0/0 (no samples) should NOT meet threshold"
        );
        assert!(majority_exceeded(1, 1), "1/1 = 100% should meet threshold");
    }

    // ── T2-5: AlertRuleItem serialization round-trip ──

    #[test]
    fn test_alert_rule_item_serialization() {
        let item = AlertRuleItem {
            rule_type: "cpu".to_string(),
            min: Some(80.0),
            max: None,
            duration: Some(300),
            cycle_interval: None,
            cycle_limit: None,
            security: None,
        };

        let json = serde_json::to_string(&item).expect("serialize");
        let parsed: AlertRuleItem = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(parsed.rule_type, "cpu");
        assert_eq!(parsed.min, Some(80.0));
        assert_eq!(parsed.max, None);
        assert_eq!(parsed.duration, Some(300));
    }

    // ── T2-6: default helper functions ──

    #[test]
    fn test_default_trigger_mode() {
        assert_eq!(default_trigger_mode(), "always");
    }

    #[test]
    fn test_default_cover_type() {
        assert_eq!(default_cover_type(), "all");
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
    fn test_event_driven_rule_types() {
        assert!(EVENT_DRIVEN_RULE_TYPES.contains(&"ip_changed"));
        assert!(EVENT_DRIVEN_RULE_TYPES.contains(&"ssh_brute_force_detected"));
        assert!(EVENT_DRIVEN_RULE_TYPES.contains(&"ssh_new_ip_login"));
        assert!(EVENT_DRIVEN_RULE_TYPES.contains(&"port_scan_detected"));
        assert!(!EVENT_DRIVEN_RULE_TYPES.contains(&"cpu"));
        assert!(!EVENT_DRIVEN_RULE_TYPES.contains(&"offline"));
    }

    #[test]
    fn capability_grant_detected_is_event_driven_only() {
        assert!(EVENT_DRIVEN_RULE_TYPES.contains(&"capability_grant_detected"));
        assert!(!SECURITY_RULE_TYPES.contains(&"capability_grant_detected"));
        assert!(!SOURCE_IP_RULE_TYPES.contains(&"capability_grant_detected"));
    }

    // ── validate_alert_rule_items ──

    fn item(rule_type: &str) -> AlertRuleItem {
        AlertRuleItem {
            rule_type: rule_type.to_string(),
            min: None,
            max: None,
            duration: None,
            cycle_interval: None,
            cycle_limit: None,
            security: None,
        }
    }

    #[test]
    fn test_validate_rejects_mixing_security_and_metric() {
        let items = vec![item("ssh_brute_force_detected"), item("cpu")];
        let err = validate_alert_rule_items(&items).expect_err("should reject mix");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[test]
    fn test_validate_rejects_multiple_security_items() {
        let items = vec![item("ssh_brute_force_detected"), item("ssh_new_ip_login")];
        let err = validate_alert_rule_items(&items).expect_err("should reject multi-security");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[test]
    fn test_validate_accepts_single_security_item() {
        let items = vec![item("port_scan_detected")];
        validate_alert_rule_items(&items).expect("single security item is valid");
    }

    #[test]
    fn test_validate_accepts_all_metric_items() {
        let items = vec![item("cpu"), item("memory"), item("offline")];
        validate_alert_rule_items(&items).expect("metric-only is valid");
    }

    #[test]
    fn test_validate_accepts_empty() {
        validate_alert_rule_items(&[]).expect("empty list is valid");
    }

    #[test]
    fn test_security_rule_params_default_dedupe() {
        let json = r#"{"min_failed_count": 10}"#;
        let p: SecurityRuleParams = serde_json::from_str(json).expect("parse");
        assert_eq!(p.dedupe_window_seconds, 600);
    }

    #[test]
    fn test_alert_state_manager_new() {
        let mgr = AlertStateManager::new();
        assert!(!mgr.is_triggered("any-rule", "any-server", ""));
        assert!(mgr.get_info("any-rule", "any-server", "").is_none());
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

    #[test]
    fn validate_actions_forbids_with_metric_rule() {
        let rules = vec![AlertRuleItem {
            rule_type: "cpu".into(),
            min: Some(80.0),
            ..Default::default()
        }];
        let actions = vec![AlertRuleAction::BlockSourceIp {
            cover_type: "all".into(),
            server_ids_json: None,
            comment: None,
        }];
        let err = validate_actions(&rules, &actions).unwrap_err();
        assert!(format!("{err}").contains("ssh_brute_force_detected"));
    }

    #[test]
    fn validate_actions_forbids_ssh_new_ip_login() {
        let rules = vec![AlertRuleItem {
            rule_type: "ssh_new_ip_login".into(),
            ..Default::default()
        }];
        let actions = vec![AlertRuleAction::BlockSourceIp {
            cover_type: "all".into(),
            server_ids_json: None,
            comment: None,
        }];
        assert!(validate_actions(&rules, &actions).is_err());
    }

    #[test]
    fn validate_actions_allows_brute_force() {
        let rules = vec![AlertRuleItem {
            rule_type: "ssh_brute_force_detected".into(),
            ..Default::default()
        }];
        let actions = vec![AlertRuleAction::BlockSourceIp {
            cover_type: "all".into(),
            server_ids_json: None,
            comment: None,
        }];
        assert!(validate_actions(&rules, &actions).is_ok());
    }

    #[test]
    fn validate_actions_rejects_more_than_one() {
        let rules = vec![AlertRuleItem {
            rule_type: "ssh_brute_force_detected".into(),
            ..Default::default()
        }];
        let actions = vec![
            AlertRuleAction::BlockSourceIp {
                cover_type: "all".into(),
                server_ids_json: None,
                comment: None,
            },
            AlertRuleAction::BlockSourceIp {
                cover_type: "all".into(),
                server_ids_json: None,
                comment: None,
            },
        ];
        assert!(validate_actions(&rules, &actions).is_err());
    }

    #[test]
    fn validate_actions_empty_actions_is_ok() {
        // No actions should always validate, regardless of rules — including
        // empty rules (the early-return branch must not require security rules
        // just to allow zero actions).
        assert!(validate_actions(&[], &[]).is_ok());
        let rules = vec![AlertRuleItem {
            rule_type: "cpu".into(),
            min: Some(80.0),
            ..Default::default()
        }];
        assert!(validate_actions(&rules, &[]).is_ok());
    }

    #[test]
    fn validate_actions_rejects_invalid_cover_type() {
        let rules = vec![AlertRuleItem {
            rule_type: "ssh_brute_force_detected".into(),
            ..Default::default()
        }];
        let actions = vec![AlertRuleAction::BlockSourceIp {
            cover_type: "everyone".into(),
            server_ids_json: None,
            comment: None,
        }];
        let err = validate_actions(&rules, &actions).unwrap_err();
        assert!(format!("{err}").contains("invalid cover_type"));
    }

    #[test]
    fn validate_actions_forbids_empty_rules_with_action() {
        // block_source_ip with zero rules must be rejected (rules.is_empty() branch).
        let actions = vec![AlertRuleAction::BlockSourceIp {
            cover_type: "all".into(),
            server_ids_json: None,
            comment: None,
        }];
        assert!(validate_actions(&[], &actions).is_err());
    }

    #[test]
    fn validate_actions_allows_port_scan_detected() {
        // port_scan_detected is the other SOURCE_IP rule type that permits the action.
        let rules = vec![AlertRuleItem {
            rule_type: "port_scan_detected".into(),
            ..Default::default()
        }];
        let actions = vec![AlertRuleAction::BlockSourceIp {
            cover_type: "include".into(),
            server_ids_json: Some(r#"["srv-1"]"#.to_string()),
            comment: Some("auto block".into()),
        }];
        assert!(validate_actions(&rules, &actions).is_ok());
    }

    // ── validate_cover_type ──

    #[test]
    fn test_validate_cover_type_accepts_all_valid() {
        // Every value in VALID_COVER_TYPES must pass validation.
        validate_cover_type("all").expect("all is valid");
        validate_cover_type("include").expect("include is valid");
        validate_cover_type("exclude").expect("exclude is valid");
    }

    #[test]
    fn test_validate_cover_type_rejects_invalid() {
        // An unknown cover_type yields a Validation error mentioning the value.
        let err = validate_cover_type("bogus").expect_err("should reject");
        assert!(matches!(err, AppError::Validation(_)));
        assert!(format!("{err}").contains("bogus"));
    }

    // ── default helpers ──

    #[test]
    fn test_default_action_cover_type_and_dedupe() {
        // Serde defaults used by AlertRuleAction / SecurityRuleParams.
        assert_eq!(default_action_cover_type(), "all");
        assert_eq!(default_dedupe_secs(), 600);
        assert!(default_true());
    }

    #[test]
    fn test_security_rule_params_default_struct() {
        // The Default impl mirrors the serde-default dedupe window.
        let p = SecurityRuleParams::default();
        assert_eq!(p.dedupe_window_seconds, 600);
        assert_eq!(p.min_failed_count, None);
        assert_eq!(p.min_distinct_ports, None);
        assert!(p.exclude_users.is_empty());
        assert!(p.exclude_cidrs.is_empty());
    }

    // ── AlertRuleAction serde round-trip ──

    #[test]
    fn test_alert_rule_action_serde_roundtrip() {
        // The tagged enum serializes with a snake_case "type" discriminant.
        let action = AlertRuleAction::BlockSourceIp {
            cover_type: "exclude".into(),
            server_ids_json: Some(r#"["a","b"]"#.into()),
            comment: Some("note".into()),
        };
        let json = serde_json::to_string(&action).expect("serialize");
        assert!(json.contains("\"type\":\"block_source_ip\""));
        let parsed: AlertRuleAction = serde_json::from_str(&json).expect("deserialize");
        match parsed {
            AlertRuleAction::BlockSourceIp {
                cover_type,
                server_ids_json,
                comment,
            } => {
                assert_eq!(cover_type, "exclude");
                assert_eq!(server_ids_json.as_deref(), Some(r#"["a","b"]"#));
                assert_eq!(comment.as_deref(), Some("note"));
            }
        }
    }

    #[test]
    fn test_alert_rule_action_defaults_on_deserialize() {
        // Only the discriminant is provided; cover_type falls back to "all".
        let parsed: AlertRuleAction =
            serde_json::from_str(r#"{"type":"block_source_ip"}"#).expect("deserialize");
        match parsed {
            AlertRuleAction::BlockSourceIp {
                cover_type,
                server_ids_json,
                comment,
            } => {
                assert_eq!(cover_type, "all");
                assert!(server_ids_json.is_none());
                assert!(comment.is_none());
            }
        }
    }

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

    // ── resolve_servers (DB-backed) ──

    #[tokio::test]
    async fn test_resolve_servers_all() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "A").await;
        insert_test_server(&db, "srv-2", "B").await;
        // "all" returns every server regardless of server_ids_json.
        let servers = resolve_servers(&db, "all", &None).await.expect("resolve");
        assert_eq!(servers.len(), 2);
    }

    #[tokio::test]
    async fn test_resolve_servers_include_and_empty() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "A").await;
        insert_test_server(&db, "srv-2", "B").await;
        // include with a list filters to the matching ids.
        let servers = resolve_servers(&db, "include", &Some(r#"["srv-1"]"#.into()))
            .await
            .expect("resolve");
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].id, "srv-1");
        // include with an empty list resolves to no servers.
        let none = resolve_servers(&db, "include", &Some("[]".into()))
            .await
            .expect("resolve");
        assert!(none.is_empty());
    }

    #[tokio::test]
    async fn test_resolve_servers_exclude_and_empty() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "A").await;
        insert_test_server(&db, "srv-2", "B").await;
        // exclude with a list drops the matching ids.
        let servers = resolve_servers(&db, "exclude", &Some(r#"["srv-1"]"#.into()))
            .await
            .expect("resolve");
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].id, "srv-2");
        // exclude with an empty list returns everyone.
        let all = resolve_servers(&db, "exclude", &Some("[]".into()))
            .await
            .expect("resolve");
        assert_eq!(all.len(), 2);
    }

    // ── latest_record_time (shared RecordService reader) ──

    #[tokio::test]
    async fn test_latest_record_time_picks_latest_and_none() {
        let (db, _tmp) = setup_test_db().await;
        // No records => None.
        assert!(
            RecordService::latest_record_time(&db, "srv-1")
                .await
                .expect("query should succeed")
                .is_none()
        );

        let older = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let newer = Utc.with_ymd_and_hms(2026, 1, 1, 1, 0, 0).unwrap();
        insert_record(&db, "srv-1", older, 10.0).await;
        insert_record(&db, "srv-1", newer, 20.0).await;

        // Returns the most recent record's time.
        let last = RecordService::latest_record_time(&db, "srv-1")
            .await
            .expect("query should succeed")
            .expect("some");
        assert_eq!(last, newer);
    }

    // ── check_threshold (DB-backed) ──

    #[tokio::test]
    async fn test_check_threshold_empty_records() {
        let (db, _tmp) = setup_test_db().await;
        // No records in the last 10 minutes => never triggers.
        let item = AlertRuleItem {
            rule_type: "cpu".into(),
            min: Some(50.0),
            ..Default::default()
        };
        assert!(!check_threshold(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_threshold_majority_exceeds() {
        let (db, _tmp) = setup_test_db().await;
        // 8 of 10 recent records exceed 80 => 80% >= 70% threshold => triggers.
        let now = Utc::now();
        for i in 0..10 {
            let cpu = if i < 8 { 90.0 } else { 10.0 };
            insert_record(&db, "srv-1", now - Duration::seconds(i as i64), cpu).await;
        }
        let item = AlertRuleItem {
            rule_type: "cpu".into(),
            min: Some(80.0),
            ..Default::default()
        };
        assert!(check_threshold(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_threshold_minority_does_not_trigger() {
        let (db, _tmp) = setup_test_db().await;
        // Only 5 of 10 exceed => 50% < 70% => does not trigger.
        let now = Utc::now();
        for i in 0..10 {
            let cpu = if i < 5 { 90.0 } else { 10.0 };
            insert_record(&db, "srv-1", now - Duration::seconds(i as i64), cpu).await;
        }
        let item = AlertRuleItem {
            rule_type: "cpu".into(),
            min: Some(80.0),
            ..Default::default()
        };
        assert!(!check_threshold(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_threshold_ignores_old_records() {
        let (db, _tmp) = setup_test_db().await;
        // Records older than 10 minutes are excluded from the window.
        let old = Utc::now() - Duration::minutes(30);
        insert_record(&db, "srv-1", old, 99.0).await;
        let item = AlertRuleItem {
            rule_type: "cpu".into(),
            min: Some(80.0),
            ..Default::default()
        };
        assert!(!check_threshold(&db, "srv-1", &item).await);
    }

    // ── check_expiration ──

    #[tokio::test]
    async fn test_check_expiration_no_server() {
        let (db, _tmp) = setup_test_db().await;
        // Missing server => false.
        let item = AlertRuleItem {
            rule_type: "expiration".into(),
            ..Default::default()
        };
        assert!(!check_expiration(&db, "missing", &item).await);
    }

    #[tokio::test]
    async fn test_check_expiration_no_expired_at() {
        let (db, _tmp) = setup_test_db().await;
        insert_test_server(&db, "srv-1", "S").await;
        // Server without expired_at => false.
        let item = AlertRuleItem {
            rule_type: "expiration".into(),
            ..Default::default()
        };
        assert!(!check_expiration(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_expiration_within_threshold() {
        let (db, _tmp) = setup_test_db().await;
        insert_server_with_expiry(&db, "srv-1", Some(Utc::now() + Duration::days(3))).await;
        // Expires in 3 days, default threshold is 7 => triggers.
        let item = AlertRuleItem {
            rule_type: "expiration".into(),
            ..Default::default()
        };
        assert!(check_expiration(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_expiration_outside_threshold() {
        let (db, _tmp) = setup_test_db().await;
        insert_server_with_expiry(&db, "srv-1", Some(Utc::now() + Duration::days(30))).await;
        // Expires in 30 days with a 7-day duration => does not trigger.
        let item = AlertRuleItem {
            rule_type: "expiration".into(),
            duration: Some(7),
            ..Default::default()
        };
        assert!(!check_expiration(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_expiration_already_expired() {
        let (db, _tmp) = setup_test_db().await;
        insert_server_with_expiry(&db, "srv-1", Some(Utc::now() - Duration::days(1))).await;
        // Already expired => triggers (expired_at <= deadline).
        let item = AlertRuleItem {
            rule_type: "expiration".into(),
            duration: Some(1),
            ..Default::default()
        };
        assert!(check_expiration(&db, "srv-1", &item).await);
    }

    // ── check_network_latency ──

    #[tokio::test]
    async fn test_check_network_latency_empty_and_null() {
        let (db, _tmp) = setup_test_db().await;
        // Probe records FK to servers(id), so the parent server must exist first.
        insert_server_with_expiry(&db, "srv-1", None).await;
        let item = AlertRuleItem {
            rule_type: "network_latency".into(),
            min: Some(100.0),
            ..Default::default()
        };
        // No probe records => false.
        assert!(!check_network_latency(&db, "srv-1", &item).await);

        // A record whose avg_latency is NULL is skipped => still false.
        insert_probe(&db, "srv-1", None, 0.0).await;
        assert!(!check_network_latency(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_network_latency_worst_exceeds() {
        let (db, _tmp) = setup_test_db().await;
        // Probe records FK to servers(id), so the parent server must exist first.
        insert_server_with_expiry(&db, "srv-1", None).await;
        // Worst (highest) avg_latency across targets is compared to the threshold.
        insert_probe(&db, "srv-1", Some(50.0), 0.0).await;
        insert_probe(&db, "srv-1", Some(250.0), 0.0).await;
        let item = AlertRuleItem {
            rule_type: "network_latency".into(),
            min: Some(200.0),
            ..Default::default()
        };
        assert!(check_network_latency(&db, "srv-1", &item).await);

        // Threshold above the worst value => false.
        let high = AlertRuleItem {
            rule_type: "network_latency".into(),
            min: Some(300.0),
            ..Default::default()
        };
        assert!(!check_network_latency(&db, "srv-1", &high).await);
    }

    // ── check_network_packet_loss ──

    #[tokio::test]
    async fn test_check_network_packet_loss_empty_and_threshold() {
        let (db, _tmp) = setup_test_db().await;
        // Probe records FK to servers(id), so the parent server must exist first.
        insert_server_with_expiry(&db, "srv-1", None).await;
        let item = AlertRuleItem {
            rule_type: "network_packet_loss".into(),
            min: Some(10.0),
            ..Default::default()
        };
        // No records => false.
        assert!(!check_network_packet_loss(&db, "srv-1", &item).await);

        // Worst packet_loss of 25% exceeds a 10% threshold => triggers.
        insert_probe(&db, "srv-1", Some(20.0), 0.05).await;
        insert_probe(&db, "srv-1", Some(20.0), 0.25).await;
        assert!(check_network_packet_loss(&db, "srv-1", &item).await);

        // A 30% threshold is above the worst 25% => false.
        let high = AlertRuleItem {
            rule_type: "network_packet_loss".into(),
            min: Some(30.0),
            ..Default::default()
        };
        assert!(!check_network_packet_loss(&db, "srv-1", &high).await);
    }

    // ── check_transfer_cycle (deterministic branches) ──

    #[tokio::test]
    async fn test_check_transfer_cycle_no_limit() {
        let (db, _tmp) = setup_test_db().await;
        // No cycle_limit set => always false (early return).
        let item = AlertRuleItem {
            rule_type: "transfer_in_cycle".into(),
            ..Default::default()
        };
        assert!(!check_transfer_cycle(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_transfer_cycle_no_traffic_rows() {
        let (db, _tmp) = setup_test_db().await;
        // Time-windowed path with no traffic_hourly rows => sum is 0 < limit => false.
        let item = AlertRuleItem {
            rule_type: "transfer_all_cycle".into(),
            cycle_interval: Some("month".into()),
            cycle_limit: Some(1),
            ..Default::default()
        };
        assert!(!check_transfer_cycle(&db, "srv-1", &item).await);
    }

    #[tokio::test]
    async fn test_check_transfer_cycle_billing_no_server() {
        let (db, _tmp) = setup_test_db().await;
        // Billing path with a missing server => false.
        let item = AlertRuleItem {
            rule_type: "transfer_out_cycle".into(),
            cycle_interval: Some("billing".into()),
            cycle_limit: Some(1),
            ..Default::default()
        };
        assert!(!check_transfer_cycle(&db, "missing", &item).await);
    }

    // ── check_server (AND semantics + offline) ──

    #[tokio::test]
    async fn test_check_server_offline_no_records() {
        let (db, _tmp) = setup_test_db().await;
        let (browser_tx, _) = tokio::sync::broadcast::channel(8);
        let agent_manager = AgentManager::new(browser_tx);
        // Offline rule: agent is not online and there is no last record => triggers.
        let items = vec![AlertRuleItem {
            rule_type: "offline".into(),
            duration: Some(60),
            ..Default::default()
        }];
        assert!(AlertService::check_server(&db, &agent_manager, &items, "srv-1").await);
    }

    #[tokio::test]
    async fn test_check_server_offline_recent_record_not_long_enough() {
        let (db, _tmp) = setup_test_db().await;
        let (browser_tx, _) = tokio::sync::broadcast::channel(8);
        let agent_manager = AgentManager::new(browser_tx);
        // A very recent record means elapsed < duration => offline does not match.
        insert_record(&db, "srv-1", Utc::now(), 10.0).await;
        let items = vec![AlertRuleItem {
            rule_type: "offline".into(),
            duration: Some(3600),
            ..Default::default()
        }];
        assert!(!AlertService::check_server(&db, &agent_manager, &items, "srv-1").await);
    }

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
        assert!(!AlertService::check_server(&db, &agent_manager, &items, "srv-1").await);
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

    // ── shared helpers for DB-backed tests ──

    /// Helper: insert a single metric record for a server at a given time.
    async fn insert_record(
        db: &DatabaseConnection,
        server_id: &str,
        time: chrono::DateTime<Utc>,
        cpu: f64,
    ) {
        record::ActiveModel {
            id: NotSet,
            server_id: Set(server_id.to_string()),
            time: Set(time),
            cpu: Set(cpu),
            mem_used: Set(0),
            swap_used: Set(0),
            disk_used: Set(0),
            net_in_speed: Set(0),
            net_out_speed: Set(0),
            net_in_transfer: Set(0),
            net_out_transfer: Set(0),
            load1: Set(0.0),
            load5: Set(0.0),
            load15: Set(0.0),
            tcp_conn: Set(0),
            udp_conn: Set(0),
            process_count: Set(0),
            temperature: Set(None),
            gpu_usage: Set(None),
            disk_io_json: Set(None),
        }
        .insert(db)
        .await
        .expect("insert record");
    }

    /// Helper: insert a network probe record with optional latency.
    async fn insert_probe(
        db: &DatabaseConnection,
        server_id: &str,
        avg_latency: Option<f64>,
        packet_loss: f64,
    ) {
        network_probe_record::ActiveModel {
            id: NotSet,
            server_id: Set(server_id.to_string()),
            target_id: Set("tgt".to_string()),
            avg_latency: Set(avg_latency),
            min_latency: Set(avg_latency),
            max_latency: Set(avg_latency),
            packet_loss: Set(packet_loss),
            packet_sent: Set(10),
            packet_received: Set(10),
            timestamp: Set(Utc::now()),
        }
        .insert(db)
        .await
        .expect("insert probe");
    }

    /// Helper: insert a server with a specific `expired_at` value.
    async fn insert_server_with_expiry(
        db: &DatabaseConnection,
        id: &str,
        expired_at: Option<chrono::DateTime<Utc>>,
    ) {
        let now = Utc::now();
        server::ActiveModel {
            id: Set(id.to_string()),
            token_hash: Set(Some("hash".to_string())),
            token_prefix: Set(Some("prefix".to_string())),
            name: Set("S".to_string()),
            weight: Set(0),
            hidden: Set(false),
            capabilities: Set(0),
            protocol_version: Set(1),
            renewal_state: Set(None),
            expired_at: Set(expired_at),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert server with expiry");
    }
}
