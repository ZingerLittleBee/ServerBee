use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use sea_orm::{EntityTrait, QueryOrder};
use tokio::sync::broadcast;

use crate::entity::server_tag;
use crate::middleware::auth::{AuthenticatedConnection, resolve_ws_connection_with_peer};
use crate::service::agent_manager::aggregate_disk_io;
use crate::service::server::ServerService;
use crate::state::AppState;
use serverbee_common::constants::MAX_WS_MESSAGE_SIZE;
use serverbee_common::protocol::{BrowserClientMessage, BrowserMessage, ServerMessage};
use serverbee_common::types::{
    AgentAuthorityStateSummary, AgentAuthorityStatus, OutstandingEnrollmentSummary, ServerStatus,
};

const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);
const AGENT_DOCKER_CMD_SEND_TIMEOUT: Duration = Duration::from_millis(250);

async fn recv_optional_docker_frame(
    rx: &mut Option<broadcast::Receiver<(String, Utf8Bytes)>>,
) -> Option<Result<(String, Utf8Bytes), broadcast::error::RecvError>> {
    match rx {
        Some(receiver) => Some(receiver.recv().await),
        None => std::future::pending().await,
    }
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/ws/servers", get(browser_ws_handler))
}

async fn browser_ws_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    // Shared credential policy (precedence, session source, mobile expiry,
    // loopback Tailscale Serve identity) lives in `middleware::auth`; this
    // adapter only maps the verdict onto the browser WS protocol.
    match resolve_ws_connection_with_peer(&headers, Some(addr), &state).await {
        Some(conn) => ws
            .max_message_size(MAX_WS_MESSAGE_SIZE)
            .on_upgrade(move |socket| handle_browser_ws(socket, state, conn)),
        None => axum::http::StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn handle_browser_ws(socket: WebSocket, state: Arc<AppState>, auth: AuthenticatedConnection) {
    let (mut ws_sink, mut ws_stream) = socket.split();
    let mobile_expires = auth.mobile_expires;
    let auth_lease = super::session::auth_lease_invalidated(&state, &auth);
    tokio::pin!(auth_lease);

    let connection_id = uuid::Uuid::new_v4().to_string();

    let full_sync = build_full_sync(&state).await;
    if let Err(e) = send_browser_message(&mut ws_sink, &full_sync).await {
        tracing::error!("Failed to send FullSync to browser: {e}");
        return;
    }

    let mut browser_rx = state.browser_frame_tx.subscribe();
    let mut subscribed_docker_servers: HashSet<String> = HashSet::new();
    let mut docker_rx: Option<broadcast::Receiver<(String, Utf8Bytes)>> = None;
    let mut ping_interval = tokio::time::interval(WS_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping_interval.tick().await;

    tracing::debug!("Browser WS client connected (connection_id={connection_id})");

    loop {
        tokio::select! {
            msg = browser_rx.recv() => {
                match msg {
                    Ok(frame) => {
                        if let Err(e) = send_ws_frame(&mut ws_sink, Message::Text(frame)).await {
                            tracing::debug!("Failed to send to browser WS: {e}");
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("Browser WS lagged by {n} messages, sending full resync");
                        let resync = build_full_sync(&state).await;
                        if let Err(e) = send_browser_message(&mut ws_sink, &resync).await {
                            tracing::debug!("Failed to send resync to browser WS: {e}");
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        break;
                    }
                }
            }
            Some(docker_msg) = recv_optional_docker_frame(&mut docker_rx) => {
                match docker_msg {
                    Ok((server_id, frame)) => {
                        if subscribed_docker_servers.contains(&server_id)
                            && state.docker_viewers.is_viewer(&server_id, &connection_id)
                            && let Err(e) = send_ws_frame(&mut ws_sink, Message::Text(frame)).await
                        {
                            tracing::debug!("Failed to send DockerUpdate to browser WS: {e}");
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!("Browser Docker WS lagged by {n} updates; awaiting next tick");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        docker_rx = None;
                    }
                }
            }
            _ = ping_interval.tick() => {
                if let Err(e) = send_ws_frame(&mut ws_sink, Message::Ping(vec![].into())).await {
                    tracing::debug!("Failed to ping browser WS: {e}");
                    break;
                }
            }
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(client_msg) = serde_json::from_str::<BrowserClientMessage>(&text) {
                            handle_browser_client_message(
                                &state,
                                &connection_id,
                                &mut subscribed_docker_servers,
                                &mut docker_rx,
                                client_msg,
                            )
                            .await;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break;
                    }
                    Some(Ok(Message::Ping(_))) => {
                    }
                    Some(Ok(_)) => {
                    }
                    Some(Err(e)) => {
                        tracing::debug!("Browser WS error: {e}");
                        break;
                    }
                }
            }
            () = super::session::mobile_token_expired(mobile_expires) => {
                tracing::debug!("Mobile WS token expired, closing connection");
                let _ = send_ws_frame(
                    &mut ws_sink,
                    Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 4001,
                        reason: "token expired".into(),
                    })),
                )
                .await;
                break;
            }
            () = &mut auth_lease => {
                tracing::debug!(user_id = %auth.user.user_id, "Browser WS authorization revoked");
                let _ = send_ws_frame(
                    &mut ws_sink,
                    Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 4003,
                        reason: "authorization revoked".into(),
                    })),
                )
                .await;
                break;
            }
        }
    }

    // Cleanup: remove all docker viewer subscriptions for this connection
    let affected = state
        .docker_viewers
        .remove_all_for_connection(&connection_id);
    for (server_id, was_last) in affected {
        if was_last {
            // Last viewer disconnected — tell agent to stop streaming docker data
            state
                .agent_manager
                .send_bounded_or_disconnect(
                    &server_id,
                    ServerMessage::DockerStopStats,
                    AGENT_DOCKER_CMD_SEND_TIMEOUT,
                )
                .await;
            state
                .agent_manager
                .send_bounded_or_disconnect(
                    &server_id,
                    ServerMessage::DockerEventsStop,
                    AGENT_DOCKER_CMD_SEND_TIMEOUT,
                )
                .await;
        }
    }

    tracing::debug!("Browser WS client disconnected (connection_id={connection_id})");
}

async fn handle_browser_client_message(
    state: &Arc<AppState>,
    connection_id: &str,
    subscribed_docker_servers: &mut HashSet<String>,
    docker_rx: &mut Option<broadcast::Receiver<(String, Utf8Bytes)>>,
    msg: BrowserClientMessage,
) {
    match msg {
        BrowserClientMessage::DockerSubscribe { server_id } => {
            // Check that Docker is available for this server
            if !state.agent_manager.has_docker_capability(&server_id)
                || !state.agent_manager.has_feature(&server_id, "docker")
            {
                return;
            }
            subscribed_docker_servers.insert(server_id.clone());
            if docker_rx.is_none() {
                *docker_rx = Some(state.docker_frame_tx.subscribe());
            }
            let is_first = state.docker_viewers.add_viewer(&server_id, connection_id);
            if is_first {
                // First viewer — tell agent to start streaming docker data
                state
                    .agent_manager
                    .send_bounded_or_disconnect(
                        &server_id,
                        ServerMessage::DockerStartStats { interval_secs: 3 },
                        AGENT_DOCKER_CMD_SEND_TIMEOUT,
                    )
                    .await;
                state
                    .agent_manager
                    .send_bounded_or_disconnect(
                        &server_id,
                        ServerMessage::DockerEventsStart,
                        AGENT_DOCKER_CMD_SEND_TIMEOUT,
                    )
                    .await;
            }
        }
        BrowserClientMessage::DockerUnsubscribe { server_id } => {
            subscribed_docker_servers.remove(&server_id);
            if subscribed_docker_servers.is_empty() {
                *docker_rx = None;
            }
            let is_last = state
                .docker_viewers
                .remove_viewer(&server_id, connection_id);
            if is_last {
                // Last viewer — tell agent to stop streaming docker data
                state
                    .agent_manager
                    .send_bounded_or_disconnect(
                        &server_id,
                        ServerMessage::DockerStopStats,
                        AGENT_DOCKER_CMD_SEND_TIMEOUT,
                    )
                    .await;
                state
                    .agent_manager
                    .send_bounded_or_disconnect(
                        &server_id,
                        ServerMessage::DockerEventsStop,
                        AGENT_DOCKER_CMD_SEND_TIMEOUT,
                    )
                    .await;
            }
        }
    }
}

async fn build_full_sync(state: &Arc<AppState>) -> BrowserMessage {
    let servers = match ServerService::list_servers(&state.db).await {
        Ok(servers) => servers,
        Err(e) => {
            tracing::error!("Failed to list servers for FullSync: {e}");
            return BrowserMessage::FullSync {
                servers: Vec::new(),
                upgrades: state.upgrade_tracker.snapshot(),
            };
        }
    };

    let tags_rows = server_tag::Entity::find()
        .order_by_asc(server_tag::Column::ServerId)
        .order_by_asc(server_tag::Column::Tag)
        .all(&state.db)
        .await
        .unwrap_or_default();
    let mut tags_by_server: HashMap<String, Vec<String>> = HashMap::new();
    for row in tags_rows {
        tags_by_server
            .entry(row.server_id)
            .or_default()
            .push(row.tag);
    }

    let mut authority_by_server: HashMap<String, AgentAuthorityStateSummary> =
        match state.agent_authority.states_for_servers(&servers).await {
            Ok(states) => states
                .into_iter()
                .map(|authority| {
                    let server_id = authority.server_id.as_str().to_string();
                    let outstanding_offer =
                        authority
                            .outstanding_offer
                            .map(|offer| OutstandingEnrollmentSummary {
                                id: offer.id.into_inner(),
                                code_prefix: offer.code_prefix,
                                expires_at: offer.expires_at.to_rfc3339(),
                                created_at: offer.created_at.to_rfc3339(),
                            });
                    let status = match authority.authority {
                        crate::service::agent_authority::AuthorityStatus::Claimed => {
                            AgentAuthorityStatus::Claimed
                        }
                        crate::service::agent_authority::AuthorityStatus::Unclaimed => {
                            AgentAuthorityStatus::Unclaimed
                        }
                    };
                    (
                        server_id,
                        AgentAuthorityStateSummary {
                            status,
                            outstanding_offer,
                        },
                    )
                })
                .collect(),
            Err(error) => {
                tracing::error!("Failed to project Agent Authority for FullSync: {error}");
                return BrowserMessage::FullSync {
                    servers: Vec::new(),
                    upgrades: state.upgrade_tracker.snapshot(),
                };
            }
        };

    let statuses: Vec<ServerStatus> = servers
        .into_iter()
        .map(|server| {
            let online = state.agent_manager.is_online(&server.id);
            let report = state.agent_manager.get_latest_report(&server.id);
            let r = report.as_deref();

            let last_active = if online {
                chrono::Utc::now().timestamp()
            } else {
                server.updated_at.timestamp()
            };

            let (disk_read_bytes_per_sec, disk_write_bytes_per_sec) =
                r.map_or((0, 0), aggregate_disk_io);

            let agent_authority = authority_by_server.remove(&server.id).unwrap_or_default();
            let outstanding_enrollment = agent_authority.outstanding_offer.clone();
            let has_token = agent_authority.status == AgentAuthorityStatus::Claimed;

            ServerStatus {
                id: server.id.clone(),
                name: server.name.clone(),
                online,
                last_active,
                uptime: r.map_or(0, |r| r.uptime),
                cpu: r.map_or(0.0, |r| r.cpu),
                mem_used: r.map_or(0, |r| r.mem_used),
                mem_total: server.mem_total.unwrap_or(0),
                swap_used: r.map_or(0, |r| r.swap_used),
                swap_total: server.swap_total.unwrap_or(0),
                disk_used: r.map_or(0, |r| r.disk_used),
                disk_total: server.disk_total.unwrap_or(0),
                net_in_speed: r.map_or(0, |r| r.net_in_speed),
                net_out_speed: r.map_or(0, |r| r.net_out_speed),
                net_in_transfer: r.map_or(0, |r| r.net_in_transfer),
                net_out_transfer: r.map_or(0, |r| r.net_out_transfer),
                load1: r.map_or(0.0, |r| r.load1),
                load5: r.map_or(0.0, |r| r.load5),
                load15: r.map_or(0.0, |r| r.load15),
                tcp_conn: r.map_or(0, |r| r.tcp_conn),
                udp_conn: r.map_or(0, |r| r.udp_conn),
                process_count: r.map_or(0, |r| r.process_count),
                cpu_name: server.cpu_name,
                os: server.os,
                region: server.region,
                country_code: server.country_code,
                group_id: server.group_id,
                features: serde_json::from_str(&server.features).unwrap_or_default(),
                disk_read_bytes_per_sec,
                disk_write_bytes_per_sec,
                tags: tags_by_server.remove(&server.id).unwrap_or_default(),
                cpu_cores: server.cpu_cores,
                has_token,
                agent_authority,
                outstanding_enrollment,
                tailscale_ipv4: server.tailscale_ipv4,
                tailscale_ipv6: server.tailscale_ipv6,
                tailscale_dns_name: server.tailscale_dns_name,
                tailscale_tailnet: server.tailscale_tailnet,
            }
        })
        .collect();

    BrowserMessage::FullSync {
        servers: statuses,
        upgrades: state.upgrade_tracker.snapshot(),
    }
}

async fn send_ws_frame(
    sink: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: Message,
) -> Result<(), axum::Error> {
    tokio::time::timeout(WS_WRITE_TIMEOUT, sink.send(msg))
        .await
        .map_err(|_| {
            axum::Error::new(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "ws send timeout",
            ))
        })?
}

async fn send_browser_message(
    sink: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: &BrowserMessage,
) -> Result<(), axum::Error> {
    let text = serde_json::to_string(msg).map_err(axum::Error::new)?;
    send_ws_frame(sink, Message::Text(Utf8Bytes::from(text))).await
}
