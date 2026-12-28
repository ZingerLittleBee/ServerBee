//! Recover one-shot general alerts independently of subsequent Agent events.
use chrono::{DateTime, Duration, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, NotSet, QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};

use crate::{
    config::AppConfig,
    entity::{alert_event_intent as intent, alert_rule, alert_state, server},
    error::AppError,
    service::{
        alert::{
            AlertRuleItem, AlertService, AlertStateManager, SECURITY_RULE_TYPES, rule_covers_server,
        },
        maintenance::MaintenanceService,
        mobile_alert_push,
    },
};

/// Called BEFORE a producer consumes its event, in that producer's writer
/// transaction. A failed capture must roll back the source update as well.
pub(crate) async fn capture(
    txn: &DatabaseTransaction,
    server_id: &str,
    event_type: &str,
    occurred_at: DateTime<Utc>,
) -> Result<(), AppError> {
    if MaintenanceService::is_in_maintenance(txn, server_id).await? {
        return Ok(());
    }
    let rules = alert_rule::Entity::find()
        .filter(alert_rule::Column::Enabled.eq(true))
        .all(txn)
        .await?;
    for rule in rules {
        let items: Vec<AlertRuleItem> = serde_json::from_str(&rule.rules_json)
            .map_err(|_| AppError::Internal("Invalid persisted event alert rule".into()))?;
        if !items.iter().any(|item| item.rule_type == event_type)
            || items
                .iter()
                .any(|item| SECURITY_RULE_TYPES.contains(&item.rule_type.as_str()))
            || !rule_covers_server(&rule.cover_type, &rule.server_ids_json, server_id)
        {
            continue;
        }
        // Pending events already reserve their original cycle and suppression.
        // Later source events cannot duplicate a failed once-only admission.
        let pending = intent::Entity::find()
            .filter(intent::Column::RuleId.eq(&rule.id))
            .filter(intent::Column::ServerId.eq(server_id))
            .order_by_desc(intent::Column::Id)
            .one(txn)
            .await?;
        let last_notifying_pending = intent::Entity::find()
            .filter(intent::Column::RuleId.eq(&rule.id))
            .filter(intent::Column::ServerId.eq(server_id))
            .filter(intent::Column::ShouldNotify.eq(true))
            .order_by_desc(intent::Column::Id)
            .one(txn)
            .await?;
        let persisted = alert_state::Entity::find()
            .filter(alert_state::Column::RuleId.eq(&rule.id))
            .filter(alert_state::Column::ServerId.eq(server_id))
            .filter(alert_state::Column::EventKey.eq(""))
            .filter(alert_state::Column::Resolved.eq(false))
            .one(txn)
            .await?;
        let (first_triggered_at, count) = pending
            .as_ref()
            .map(|state| (state.first_triggered_at, state.count.saturating_add(1)))
            .or_else(|| {
                persisted
                    .as_ref()
                    .map(|state| (state.first_triggered_at, state.count.saturating_add(1)))
            })
            .unwrap_or((occurred_at, 1));
        let last_notified_at = last_notifying_pending
            .map(|state| state.occurred_at)
            .or_else(|| persisted.as_ref().map(|state| state.last_notified_at))
            .or_else(|| pending.as_ref().map(|state| state.first_triggered_at));
        let should_notify = last_notified_at.is_none_or(|last| {
            rule.trigger_mode != "once" && occurred_at - last >= Duration::minutes(5)
        });
        intent::ActiveModel {
            id: NotSet,
            rule_id: Set(rule.id),
            server_id: Set(server_id.to_string()),
            event_type: Set(event_type.to_string()),
            trigger_mode: Set(rule.trigger_mode),
            first_triggered_at: Set(first_triggered_at),
            occurred_at: Set(occurred_at),
            count: Set(count),
            should_notify: Set(should_notify),
        }
        .insert(txn)
        .await?;
    }
    Ok(())
}

/// Same entry point for immediate dispatch and the production periodic tick.
/// Failed dimensions remain ordered; another dimension can still make progress.
pub(crate) async fn replay(
    db: &DatabaseConnection,
    config: &AppConfig,
    manager: &AlertStateManager,
) -> Result<(), AppError> {
    let pending = intent::Entity::find()
        .order_by_asc(intent::Column::Id)
        .limit(100)
        .all(db)
        .await?;
    let mut failed = std::collections::HashSet::new();
    for item in pending {
        let dimension = (item.rule_id.clone(), item.server_id.clone());
        if failed.contains(&dimension) {
            continue;
        }
        if let Err(error) = replay_one(db, config, manager, item.id).await {
            failed.insert(dimension);
            tracing::warn!("Event alert intent remains pending: {error}");
        }
    }
    Ok(())
}

async fn replay_one(
    db: &DatabaseConnection,
    config: &AppConfig,
    manager: &AlertStateManager,
    id: i64,
) -> Result<(), AppError> {
    let admission = manager.admission_lock.lock().await;
    let txn = db.begin().await?;
    txn.execute_unprepared("UPDATE alert_event_intents SET count=count WHERE id=-1")
        .await?;
    let Some(item) = intent::Entity::find_by_id(id).one(&txn).await? else {
        txn.commit().await?;
        return Ok(());
    };
    let rule = alert_rule::Entity::find_by_id(&item.rule_id)
        .one(&txn)
        .await?;
    let srv = server::Entity::find_by_id(&item.server_id)
        .one(&txn)
        .await?;
    let Some((mut rule, srv)) = rule.zip(srv).filter(|(rule, _)| rule.enabled) else {
        intent::Entity::delete_by_id(id).exec(&txn).await?;
        txn.commit().await?;
        return Ok(());
    };
    let existing = alert_state::Entity::find()
        .filter(alert_state::Column::RuleId.eq(&item.rule_id))
        .filter(alert_state::Column::ServerId.eq(&item.server_id))
        .filter(alert_state::Column::EventKey.eq(""))
        .one(&txn)
        .await?;
    let mut active: alert_state::ActiveModel = existing.clone().map(Into::into).unwrap_or_default();
    active.rule_id = Set(item.rule_id);
    active.server_id = Set(item.server_id);
    active.event_key = Set(String::new());
    active.first_triggered_at = Set(item.first_triggered_at);
    if item.should_notify {
        active.last_notified_at = Set(item.occurred_at);
    } else if existing.is_none() {
        active.last_notified_at = Set(item.first_triggered_at);
    }
    active.count = Set(item.count);
    active.resolved = Set(false);
    active.resolved_at = Set(None);
    active.updated_at = Set(item.occurred_at);
    let state = if existing.is_some() {
        active.update(&txn).await?
    } else {
        active.insert(&txn).await?
    };
    // Keep the original trigger mode for logical ID derivation after rule edits.
    rule.trigger_mode = item.trigger_mode;
    let notify = item.should_notify;
    if notify && let Err(error) = mobile_alert_push::enqueue(&txn, &rule, &state, &srv.name).await {
        txn.rollback().await?;
        return Err(error);
    }
    intent::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    if notify {
        crate::service::mobile_push_outbox::notify_outbox();
    }
    manager.publish_state(&state);
    drop(admission);
    // Existing external channels remain best-effort. Only the transaction that
    // consumes this intent makes the attempt; job retries/restarts do not repeat it.
    if notify {
        AlertService::notify_triggered(
            db,
            config,
            &rule,
            &state.server_id,
            &srv.name,
            item.occurred_at,
        )
        .await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::setup_test_db;

    async fn seed_server_and_event_rule(
        db: &DatabaseConnection,
        rule_id: &str,
        server_id: &str,
        trigger_mode: &str,
    ) {
        let now = Utc::now();
        server::ActiveModel {
            id: Set(server_id.to_string()),
            name: Set("Test Server".to_string()),
            weight: Set(0),
            hidden: Set(false),
            capabilities: Set(0),
            protocol_version: Set(1),
            features: Set("[]".to_string()),
            geo_manual: Set(false),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert server");

        alert_rule::ActiveModel {
            id: Set(rule_id.to_string()),
            name: Set("IP Changed".to_string()),
            enabled: Set(true),
            rules_json: Set(r#"[{"rule_type":"ip_changed"}]"#.to_string()),
            trigger_mode: Set(trigger_mode.to_string()),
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
        .expect("insert alert rule");
    }

    async fn capture_at(db: &DatabaseConnection, server_id: &str, at: DateTime<Utc>) {
        let txn = db.begin().await.expect("begin txn");
        capture(&txn, server_id, "ip_changed", at)
            .await
            .expect("capture intent");
        txn.commit().await.expect("commit capture");
    }

    #[tokio::test]
    async fn suppressed_replayed_intent_preserves_last_notified_at_and_does_not_starve() {
        let (db, _tmp) = setup_test_db().await;
        seed_server_and_event_rule(&db, "rule-ip", "srv-1", "always").await;
        let config = AppConfig::default();
        let manager = AlertStateManager::new();

        let t0 = Utc::now() - Duration::minutes(10);
        let t1 = t0 + Duration::minutes(3);
        let t2 = t0 + Duration::minutes(6);

        // Event 1 at t0 notifies and sets last_notified_at = t0.
        capture_at(&db, "srv-1", t0).await;
        replay(&db, &config, &manager).await.expect("replay t0");
        let state0 = alert_state::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(state0.count, 1);
        assert_eq!(state0.last_notified_at, t0);

        // Event 2 at t0 + 3m is suppressed (<5m) and MUST NOT overwrite last_notified_at.
        capture_at(&db, "srv-1", t1).await;
        let pending_t1 = intent::Entity::find().all(&db).await.unwrap();
        assert_eq!(pending_t1.len(), 1);
        assert!(!pending_t1[0].should_notify);
        replay(&db, &config, &manager).await.expect("replay t1");

        let state1 = alert_state::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(state1.count, 2);
        assert_eq!(
            state1.last_notified_at, t0,
            "suppressed event replay must preserve original last_notified_at"
        );
        assert_eq!(
            manager
                .get_info("rule-ip", "srv-1", "")
                .expect("cached state")
                .last_notified_at,
            t0
        );

        // Event 3 at t0 + 6m is >=5m after t0 (even though only 3m after t1) -> must notify.
        capture_at(&db, "srv-1", t2).await;
        let pending_t2 = intent::Entity::find().all(&db).await.unwrap();
        assert_eq!(pending_t2.len(), 1);
        assert!(
            pending_t2[0].should_notify,
            "event 6m after last notification must not be starved by suppressed event at 3m"
        );
        replay(&db, &config, &manager).await.expect("replay t2");

        let state2 = alert_state::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(state2.count, 3);
        assert_eq!(state2.last_notified_at, t2);
    }

    #[tokio::test]
    async fn suppressed_pending_intent_does_not_shift_debounce_window() {
        let (db, _tmp) = setup_test_db().await;
        seed_server_and_event_rule(&db, "rule-ip", "srv-1", "always").await;
        let config = AppConfig::default();
        let manager = AlertStateManager::new();

        let t0 = Utc::now() - Duration::minutes(20);
        let t1 = t0 + Duration::minutes(3);
        let t2 = t0 + Duration::minutes(6);
        let t3 = t0 + Duration::minutes(9);
        let t4 = t0 + Duration::minutes(12);

        // Capture t0 (notify), t1 (suppressed), and t2 (notify) all before any replay.
        capture_at(&db, "srv-1", t0).await;
        capture_at(&db, "srv-1", t1).await;
        capture_at(&db, "srv-1", t2).await;

        let intents = intent::Entity::find()
            .order_by_asc(intent::Column::Id)
            .all(&db)
            .await
            .unwrap();
        assert_eq!(intents.len(), 3);
        assert!(intents[0].should_notify, "t0 must notify");
        assert!(!intents[1].should_notify, "t1 (t0+3m) must be suppressed");
        assert!(
            intents[2].should_notify,
            "t2 (t0+6m) must notify despite pending suppressed intent at t1"
        );
        assert_eq!(intents[2].count, 3);
        assert_eq!(intents[2].first_triggered_at, t0);

        replay(&db, &config, &manager).await.expect("replay batch");
        let state = alert_state::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(state.last_notified_at, t2);
        assert_eq!(state.count, 3);

        // Now t2 is persisted in alert_state. Capture t3 (suppressed, pending) then t4 (t2+6m).
        capture_at(&db, "srv-1", t3).await;
        capture_at(&db, "srv-1", t4).await;
        let next_intents = intent::Entity::find()
            .order_by_asc(intent::Column::Id)
            .all(&db)
            .await
            .unwrap();
        assert_eq!(next_intents.len(), 2);
        assert!(
            !next_intents[0].should_notify,
            "t3 (t2+3m) must be suppressed"
        );
        assert!(
            next_intents[1].should_notify,
            "t4 (t2+6m) must notify using persisted last_notified_at even with suppressed t3 pending"
        );
        assert_eq!(next_intents[1].count, 5);
    }

    #[tokio::test]
    async fn trigger_mode_once_still_suppresses_after_five_minutes() {
        let (db, _tmp) = setup_test_db().await;
        seed_server_and_event_rule(&db, "rule-once", "srv-1", "once").await;

        let t0 = Utc::now() - Duration::minutes(10);
        let t1 = t0 + Duration::minutes(6);

        capture_at(&db, "srv-1", t0).await;
        capture_at(&db, "srv-1", t1).await;

        let intents = intent::Entity::find()
            .order_by_asc(intent::Column::Id)
            .all(&db)
            .await
            .unwrap();
        assert_eq!(intents.len(), 2);
        assert!(intents[0].should_notify);
        assert!(!intents[1].should_notify);
    }
}
