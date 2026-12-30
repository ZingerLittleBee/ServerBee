use std::sync::Arc;

use crate::service::alert::AlertService;
use crate::state::AppState;

/// Runs every 60 seconds to evaluate all enabled alert rules.
pub async fn run(state: Arc<AppState>) {
    tracing::info!("Alert evaluator started");

    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        interval.tick().await;

        if let Err(error) = evaluate_once(&state).await {
            tracing::error!("Renewal/alert evaluation error: {error}");
        }
    }
}

/// One production scheduler iteration, also used with a controlled renewal clock.
pub async fn evaluate_once(state: &AppState) -> Result<(), crate::error::AppError> {
    let now = state.renewal_clock.now();
    let mut changed = crate::service::renewal::advance_all(&state.db, now).await?;
    let evaluated = AlertService::evaluate_all_at(
        &state.db,
        &state.config,
        &state.agent_manager,
        &state.alert_state_manager,
        now,
    )
    .await;
    if let Ok(servers) = &evaluated {
        changed.extend(servers.iter().cloned());
    }
    changed.sort();
    changed.dedup();
    if !changed.is_empty() {
        let _ = state.browser_tx.send(
            serverbee_common::protocol::BrowserMessage::ServerCatalogChanged {
                server_ids: changed,
            },
        );
    }
    evaluated.map(|_| ())
}
